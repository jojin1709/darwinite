//! Safe QEMU argument builder and framed QMP client for WSM.
//!
//! Replaces the vulnerable string-concatenated `CreateProcessA` command lines
//! and single-`recv` TCP QMP client in `src/wsm-core/src/vm_manager.cpp` and
//! `src/wsm-core/src/qmp_unix.cpp`.

pub mod provisioner;

use serde::{Deserialize, Serialize};
use std::env;
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmError {
    InvalidConfig(String),
    InvalidTag(String),
    QmpProtocol(String),
    QmpRemoteError(String),
    Io(String),
}

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(s) => write!(f, "invalid VM config: {s}"),
            Self::InvalidTag(s) => write!(f, "invalid QMP/snapshot tag: {s}"),
            Self::QmpProtocol(s) => write!(f, "QMP protocol error: {s}"),
            Self::QmpRemoteError(s) => write!(f, "QMP returned error: {s}"),
            Self::Io(s) => write!(f, "I/O error: {s}"),
        }
    }
}

impl std::error::Error for VmError {}

impl From<std::io::Error> for VmError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Persistent VM hardware configuration stored in `%USERPROFILE%\.darwinite\vm_config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmHardwareConfig {
    pub cpu_cores: u32,
    pub ram_gb: u32,
    pub enable_whpx: bool,
}

impl Default for VmHardwareConfig {
    fn default() -> Self {
        Self {
            cpu_cores: 4,
            ram_gb: 8,
            enable_whpx: true,
        }
    }
}

impl VmHardwareConfig {
    pub fn config_path() -> Option<PathBuf> {
        env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(|h| PathBuf::from(h).join(".darwinite").join("vm_config.json"))
    }

    pub fn load_or_default() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), VmError> {
        let Some(path) = Self::config_path() else {
            return Err(VmError::InvalidConfig(
                "USERPROFILE/HOME is not set".to_string(),
            ));
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| VmError::InvalidConfig(e.to_string()))?;
        fs::write(&path, json)?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct VmConfig {
    pub qemu_binary: PathBuf,
    pub name: String,
    pub memory_mb: u32,
    pub cpu_cores: u32,
    pub enable_whpx: bool,
    pub ovmf_code_path: PathBuf,
    pub ovmf_vars_path: PathBuf,
    pub opencore_disk: PathBuf,
    pub opencore_efi_dir: Option<PathBuf>,
    pub system_disk: PathBuf,
    pub recovery_dmg: Option<PathBuf>,
    pub qmp_port: u16,
    pub ssh_port: u16,
    pub vnc_port: Option<u16>,
    pub headless: bool,
}

/// Validates a snapshot tag or identifier so it cannot inject HMP/JSON commands.
pub fn validate_qmp_tag(tag: &str) -> Result<&str, VmError> {
    if tag.is_empty() || tag.len() > 64 {
        return Err(VmError::InvalidTag("tag must be 1..=64 chars".into()));
    }
    if !tag
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(VmError::InvalidTag("tag contains disallowed characters".into()));
    }
    Ok(tag)
}

/// Escapes a value for QEMU's comma-separated option syntax (`key=val`).
fn qemu_opt_escape(s: &str) -> Result<String, VmError> {
    if s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(VmError::InvalidConfig("path/value contains control chars".into()));
    }
    Ok(s.replace(',', ",,"))
}

/// Builds direct `argv` arguments for QEMU without shell interpolation.
pub fn build_qemu_args(cfg: &VmConfig) -> Result<Vec<String>, VmError> {
    if cfg.memory_mb < 2048 || cfg.cpu_cores == 0 {
        return Err(VmError::InvalidConfig("memory_mb >= 2048 and cpu_cores >= 1 required".into()));
    }
    validate_qmp_tag(&cfg.name)?;

    let ovmf_code = qemu_opt_escape(&cfg.ovmf_code_path.to_string_lossy())?;
    let ovmf_vars = qemu_opt_escape(&cfg.ovmf_vars_path.to_string_lossy())?;
    let sys_disk = qemu_opt_escape(&cfg.system_disk.to_string_lossy())?;

    let oc_drive_spec = if let Some(efi_dir) = &cfg.opencore_efi_dir {
        let escaped_dir = qemu_opt_escape(&efi_dir.to_string_lossy())?;
        format!("id=OpenCoreBoot,if=none,format=raw,media=disk,file=fat:rw:{escaped_dir}")
    } else {
        let oc_disk = qemu_opt_escape(&cfg.opencore_disk.to_string_lossy())?;
        format!("id=OpenCoreBoot,if=none,format=raw,file={oc_disk}")
    };

    let accel_arg = if cfg.enable_whpx {
        "whpx,kernel-irqchip=off"
    } else {
        "tcg"
    };

    let ram_arg = if cfg.memory_mb % 1024 == 0 {
        format!("{}G", cfg.memory_mb / 1024)
    } else {
        cfg.memory_mb.to_string()
    };

    let mut args = vec![
        "-name".to_string(),
        cfg.name.clone(),
        "-machine".to_string(),
        "q35".to_string(),
        "-accel".to_string(),
        accel_arg.to_string(),
        "-cpu".to_string(),
        "Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on".to_string(),
        "-m".to_string(),
        ram_arg,
        "-smp".to_string(),
        cfg.cpu_cores.to_string(),
        "-drive".to_string(),
        format!("if=pflash,format=raw,readonly=on,file={ovmf_code}"),
        "-drive".to_string(),
        format!("if=pflash,format=raw,file={ovmf_vars}"),
        "-device".to_string(),
        "ich9-ahci,id=sata".to_string(),
        "-drive".to_string(),
        oc_drive_spec,
        "-device".to_string(),
        "ide-hd,bus=sata.0,drive=OpenCoreBoot".to_string(),
        "-drive".to_string(),
        format!("id=MacHDD,if=none,format=qcow2,file={sys_disk}"),
        "-device".to_string(),
        "ide-hd,bus=sata.1,drive=MacHDD".to_string(),
        "-netdev".to_string(),
        format!(
            "user,id=net0,hostfwd=tcp:127.0.0.1:{}-:22,hostfwd=tcp:127.0.0.1:49221-:49221",
            cfg.ssh_port
        ),
        "-device".to_string(),
        "virtio-net-pci,netdev=net0".to_string(),
        "-qmp".to_string(),
        format!("tcp:127.0.0.1:{},server,nowait", cfg.qmp_port),
    ];

    if let Some(dmg) = &cfg.recovery_dmg {
        if dmg.is_file() {
            let escaped_dmg = qemu_opt_escape(&dmg.to_string_lossy())?;
            args.push("-drive".to_string());
            args.push(format!(
                "id=MacRecovery,if=none,format=raw,readonly=on,file={escaped_dmg}"
            ));
            args.push("-device".to_string());
            args.push("ide-hd,bus=sata.2,drive=MacRecovery".to_string());
        }
    }

    if cfg.headless {
        args.push("-display".into());
        args.push("none".into());
    }
    if let Some(vnc) = cfg.vnc_port {
        args.push("-vnc".into());
        args.push(format!("127.0.0.1:{vnc}"));
    }

    Ok(args)
}

/// Spawns QEMU directly via `Command::new` (never `cmd.exe` or concatenated strings),
/// setting `current_dir` and prepending QEMU + DLL directories to `PATH` so Windows
/// resolves `libssl-3-x64.dll`, `libcrypto-3-x64.dll`, and `SDL2.dll` cleanly.
pub fn spawn_qemu(cfg: &VmConfig) -> Result<Child, VmError> {
    spawn_qemu_with_log(cfg, None)
}

/// Spawns QEMU and optionally redirects `stderr` to `stderr_log` for diagnostics.
pub fn spawn_qemu_with_log(
    cfg: &VmConfig,
    stderr_log: Option<&std::path::Path>,
) -> Result<Child, VmError> {
    let args = build_qemu_args(cfg)?;
    let mut cmd = Command::new(&cfg.qemu_binary);
    let stderr_stdio = match stderr_log {
        Some(path) => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            Stdio::from(fs::File::create(path)?)
        }
        None => Stdio::piped(),
    };

    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_stdio);

    if let Some(qemu_dir) = cfg.qemu_binary.parent() {
        if qemu_dir.is_dir() {
            cmd.current_dir(qemu_dir);
            if let Some(path_val) = build_qemu_path_env(qemu_dir) {
                cmd.env("PATH", path_val);
            }
        }
    }

    let child = cmd.spawn()?;
    Ok(child)
}

fn build_qemu_path_env(qemu_dir: &std::path::Path) -> Option<std::ffi::OsString> {
    let mut dirs = vec![qemu_dir.to_path_buf()];
    if let Ok(entries) = fs::read_dir(qemu_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if let Some(existing) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&existing));
    }
    env::join_paths(dirs).ok()
}

/// Line-framed QMP client that performs `qmp_capabilities`, skips async `event`
/// lines, and surfaces `{"error": ...}` responses accurately.
pub struct QmpClient<R: Read, W: Write> {
    reader: BufReader<R>,
    writer: W,
}

impl<R: Read, W: Write> QmpClient<R, W> {
    pub fn connect(read: R, write: W) -> Result<Self, VmError> {
        let mut client = Self {
            reader: BufReader::new(read),
            writer: write,
        };
        let greeting = client.read_line_checked()?;
        if !greeting.contains("\"QMP\"") {
            return Err(VmError::QmpProtocol(format!("unexpected greeting: {greeting}")));
        }
        client.execute_raw("{\"execute\":\"qmp_capabilities\"}")?;
        Ok(client)
    }

    pub fn execute_raw(&mut self, json_cmd: &str) -> Result<String, VmError> {
        self.writer.write_all(json_cmd.as_bytes())?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;

        loop {
            let line = self.read_line_checked()?;
            if line.contains("\"event\"") && !line.contains("\"return\"") && !line.contains("\"error\"") {
                continue;
            }
            if line.contains("\"error\"") {
                return Err(VmError::QmpRemoteError(line));
            }
            if line.contains("\"return\"") {
                return Ok(line);
            }
            return Err(VmError::QmpProtocol(format!("unexpected QMP reply: {line}")));
        }
    }

    pub fn save_snapshot(&mut self, tag: &str) -> Result<String, VmError> {
        let safe_tag = validate_qmp_tag(tag)?;
        let cmd = format!(
            "{{\"execute\":\"human-monitor-command\",\"arguments\":{{\"command-line\":\"savevm {safe_tag}\"}}}}"
        );
        self.execute_raw(&cmd)
    }

    pub fn load_snapshot(&mut self, tag: &str) -> Result<String, VmError> {
        let safe_tag = validate_qmp_tag(tag)?;
        let cmd = format!(
            "{{\"execute\":\"human-monitor-command\",\"arguments\":{{\"command-line\":\"loadvm {safe_tag}\"}}}}"
        );
        self.execute_raw(&cmd)
    }

    pub fn system_powerdown(&mut self) -> Result<String, VmError> {
        self.execute_raw("{\"execute\":\"system_powerdown\"}")
    }

    fn read_line_checked(&mut self) -> Result<String, VmError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(VmError::QmpProtocol("EOF from QMP socket".into()));
        }
        if line.len() > 1024 * 1024 {
            return Err(VmError::QmpProtocol("QMP line exceeded 1 MiB".into()));
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rejects_qmp_tag_injection() {
        assert!(validate_qmp_tag("clean-boot_1").is_ok());
        assert!(validate_qmp_tag("foo\"; system_powerdown").is_err());
        assert!(validate_qmp_tag("foo bar").is_err());
    }

    #[test]
    fn qemu_args_escape_commas_without_shell_quoting() {
        let cfg = VmConfig {
            qemu_binary: PathBuf::from("C:\\WSM\\qemu-system-x86_64.exe"),
            name: "wsm-default".into(),
            memory_mb: 8192,
            cpu_cores: 4,
            enable_whpx: true,
            ovmf_code_path: PathBuf::from("C:\\WSM\\OVMF_CODE.fd"),
            ovmf_vars_path: PathBuf::from("C:\\WSM\\OVMF_VARS.fd"),
            opencore_disk: PathBuf::from("C:\\WSM\\OpenCore,v1.img"),
            opencore_efi_dir: None,
            system_disk: PathBuf::from("C:\\WSM\\macOS.qcow2"),
            recovery_dmg: None,
            qmp_port: 4444,
            ssh_port: 2222,
            vnc_port: Some(0),
            headless: true,
        };
        let args = build_qemu_args(&cfg).unwrap();
        assert!(args.iter().any(|a| a.contains("OpenCore,,v1.img")));
        assert!(args.iter().any(|a| a == "whpx,kernel-irqchip=off"));
        assert!(args.iter().any(|a| a == "8G"));
    }

    #[test]
    fn qemu_args_use_fat_rw_for_opencore_efi_dir() {
        let cfg = VmConfig {
            qemu_binary: PathBuf::from("C:\\WSM\\qemu-system-x86_64.exe"),
            name: "darwinite-macos".into(),
            memory_mb: 16384,
            cpu_cores: 8,
            enable_whpx: false,
            ovmf_code_path: PathBuf::from("C:\\WSM\\OVMF_CODE.fd"),
            ovmf_vars_path: PathBuf::from("C:\\WSM\\OVMF_VARS.fd"),
            opencore_disk: PathBuf::from("C:\\WSM\\unused.qcow2"),
            opencore_efi_dir: Some(PathBuf::from("C:\\WSM\\opencore-efi")),
            system_disk: PathBuf::from("C:\\WSM\\macOS.qcow2"),
            recovery_dmg: None,
            qmp_port: 4444,
            ssh_port: 2222,
            vnc_port: None,
            headless: false,
        };
        let args = build_qemu_args(&cfg).unwrap();
        assert!(args
            .iter()
            .any(|a| a.contains("file=fat:rw:C:\\WSM\\opencore-efi")));
        assert!(args.iter().any(|a| a == "tcg"));
        assert!(args.iter().any(|a| a == "16G"));
    }

    #[test]
    fn qmp_client_skips_events_and_surfaces_errors() {
        let server_stream = concat!(
            "{\"QMP\":{\"version\":{\"qemu\":{\"major\":9}}}}\r\n",
            "{\"return\":{}}\r\n",
            "{\"event\":\"RESUME\"}\r\n",
            "{\"return\":{}}\r\n",
            "{\"error\":{\"class\":\"GenericError\",\"desc\":\"Snapshot not found\"}}\r\n"
        );
        let mut written = Vec::new();
        let mut client = QmpClient::connect(Cursor::new(server_stream.as_bytes()), &mut written).unwrap();

        // Next call skips the RESUME event and returns Ok
        assert!(client.system_powerdown().is_ok());
        // Next call catches QMP {"error": ...} instead of returning Ok
        assert!(matches!(client.load_snapshot("missing"), Err(VmError::QmpRemoteError(_))));
    }
}
