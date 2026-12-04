use crate::ipc::{
    auth_token_path, ensure_auth_token, ensure_ipc_dirs, send_command, TransportMode, TransportUsed,
};
use crate::updater;
use anyhow::{Context, Result};
use darwinite_proto::{GuestCommand, GuestResponse};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, RefreshKind, System};

const START_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
const START_POLL_INTERVAL: Duration = Duration::from_secs(1);
const EXPECTED_MACOS_IMAGE_BYTES: u64 = 21_152_710_656; // ~19.7 GB macOS runtime image

/// Information about a running WSM/QEMU host process.
#[derive(Debug, Clone, PartialEq)]
pub struct WsmProcessInfo {
    pub pid: u32,
    pub name: String,
    pub ram_mb: f64,
}

/// Reachability state of `darwinited` inside the macOS guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestStatus {
    Online {
        macos_version: String,
        hostname: String,
        transport: String,
    },
    Offline {
        reason: String,
    },
}

/// Combined host + guest status snapshot for CLI and GUI.
#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    pub processes: Vec<WsmProcessInfo>,
    pub total_ram_mb: f64,
    pub guest: GuestStatus,
}

/// Local WSM API exposure and IPC hardening status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsmSecurityStatus {
    pub hardened_daemon_running: bool,
    pub wsmd_running: bool,
    pub wsmd_port_exposed: bool,
    pub ipc_token_present: bool,
    pub firewall_blocking_browser: Option<bool>,
}

/// Check whether our hardened Rust `wsm-daemon` is active, or whether WSM's
/// unauthenticated `127.0.0.1:17421` (`wsmd.exe`) local API is exposed.
pub fn check_wsm_api_exposure() -> WsmSecurityStatus {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let hardened_daemon_running = sys.processes().values().any(|p| {
        p.name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("wsm-daemon")
    });

    let wsmd_running = sys.processes().values().any(|p| {
        p.name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("wsmd")
    });

    let wsmd_port_exposed = "127.0.0.1:17421"
        .parse::<SocketAddr>()
        .ok()
        .and_then(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(120)).ok())
        .is_some();

    let ipc_token_present = auth_token_path().map(|p| p.is_file()).unwrap_or(false);

    let mut netsh_cmd = Command::new("netsh");
    netsh_cmd.args([
        "advfirewall",
        "firewall",
        "show",
        "rule",
        "name=Block-WSM-Local-API",
    ]);
    crate::configure_background_command(&mut netsh_cmd);
    let firewall_blocking_browser = netsh_cmd
        .output()
        .ok()
        .map(|out| out.status.success());

    WsmSecurityStatus {
        hardened_daemon_running,
        wsmd_running,
        wsmd_port_exposed,
        ipc_token_present,
        firewall_blocking_browser,
    }
}

/// Ensure `%USERPROFILE%\.darwinite\ipc` and `auth.token` exist and restrict NTFS ACLs
/// to the current Windows user only.
pub fn lock_down_ipc_permissions() -> Result<String> {
    let (inbox, _) = ensure_ipc_dirs()?;
    let ipc_dir = inbox
        .parent()
        .context("IPC inbox has no parent directory")?
        .to_path_buf();
    let _token = ensure_auth_token()?;

    if let Some(username) = env::var_os("USERNAME") {
        let user_str = username.to_string_lossy();
        let grant_arg = format!("{user_str}:(OI)(CI)F");
        let mut icacls_cmd = Command::new("icacls");
        icacls_cmd
            .arg(&ipc_dir)
            .args(["/inheritance:r", "/grant:r", &grant_arg]);
        crate::configure_background_command(&mut icacls_cmd);
        let out = icacls_cmd
            .output()
            .with_context(|| format!("failed to run icacls on {}", ipc_dir.display()))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            anyhow::bail!("icacls failed: {}", stderr.trim());
        }
    }

    Ok(format!(
        "IPC token generated & NTFS permissions locked down to current user on {}",
        ipc_dir.display()
    ))
}

/// Collect a live snapshot of WSM/QEMU processes and `darwinited` connectivity.
pub fn get_status_snapshot(addr: &str, transport: TransportMode) -> StatusSnapshot {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
    );
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let mut processes: Vec<WsmProcessInfo> = sys
        .processes()
        .iter()
        .filter(|(_, proc_info)| {
            let name = proc_info.name().to_string_lossy().to_ascii_lowercase();
            name.contains("wsm") || name.contains("qemu")
        })
        .map(|(pid, proc_info)| WsmProcessInfo {
            pid: pid.as_u32(),
            name: proc_info.name().to_string_lossy().into_owned(),
            ram_mb: proc_info.memory() as f64 / (1024.0 * 1024.0),
        })
        .collect();
    processes.sort_by_key(|p| p.pid);

    let total_ram_mb = processes.iter().map(|p| p.ram_mb).sum();

    let guest = match send_command(addr, transport, &GuestCommand::Ping) {
        Ok((
            GuestResponse::Pong {
                macos_version,
                hostname,
            },
            used,
        )) => {
            let transport_label = match used {
                TransportUsed::Tcp => format!("TCP ({addr})"),
                TransportUsed::Fs(dir) => format!("Shared Folder ({})", dir.display()),
            };
            GuestStatus::Online {
                macos_version,
                hostname,
                transport: transport_label,
            }
        }
        Ok((GuestResponse::Error { message }, _)) => GuestStatus::Offline { reason: message },
        Ok((other, _)) => GuestStatus::Offline {
            reason: format!("unexpected response: {other:?}"),
        },
        Err(err) => GuestStatus::Offline {
            reason: format!("{err:#}"),
        },
    };

    StatusSnapshot {
        processes,
        total_ram_mb,
        guest,
    }
}

/// Initialize WSM and darwinite IPC directories (`darwinite init`).
pub fn cmd_init(addr: &str, transport: TransportMode) -> Result<()> {
    println!("=== Step 1: Checking WSM Installation ===");
    if let Some(exe) = find_wsm_executable() {
        println!("WSM found: {}", exe.display());
    } else {
        println!("WSM is not installed on this machine.");
        println!("Downloading and launching the latest WSM installer...");
        updater::run_update_wsm(true)?;
    }

    println!();
    println!("=== Step 2: Initializing Shared-Folder IPC ===");
    let (inbox, outbox) = ensure_ipc_dirs()?;
    println!("IPC Inbox:  {}", inbox.display());
    println!("IPC Outbox: {}", outbox.display());

    println!();
    println!("=== Step 3: Checking macOS Guest Daemon (darwinited) ===");
    match send_command(addr, transport, &GuestCommand::Ping) {
        Ok((
            GuestResponse::Pong {
                macos_version,
                hostname,
            },
            used,
        )) => {
            println!("darwinited is active and reachable!");
            match used {
                TransportUsed::Tcp => println!("Transport: TCP ({addr})"),
                TransportUsed::Fs(dir) => println!("Transport: Shared Folder ({})", dir.display()),
            }
            println!("Hostname:  {hostname}");
            println!("macOS:     {macos_version}");
        }
        Ok((other, _)) => {
            println!("Received unexpected response from darwinited: {other:?}");
        }
        Err(_) => {
            println!("darwinited is not responding yet.");
            println!();
            println!("To activate the macOS guest daemon:");
            println!("  1. Run `darwinite start` (or open WSM) to boot macOS.");
            println!("  2. Extract `darwinite-macos-universal` to a Windows folder.");
            println!("  3. In WSM System Apps -> Finder, open that folder under ~/Windows/C/Users/...");
            println!("  4. Double-click `install-guest.command` to install & start darwinited.");
            println!("  5. Grant Accessibility permission to `/usr/local/bin/darwinited` in");
            println!("     System Settings -> Privacy & Security -> Accessibility.");
        }
    }

    Ok(())
}

/// Launch the hardened Rust `wsm-daemon` (preferred if installed alongside `darwinite.exe`)
/// or the installed WSM executable in the background, then wait up to 6s for `darwinited`.
pub fn start_wsm(addr: &str, transport: TransportMode) -> Result<String> {
    let existing = find_running_wsm_processes();
    if existing.is_empty() {
        if let Some(daemon_exe) = find_hardened_wsm_daemon() {
            let token = ensure_auth_token()?;
            let wsm_root = env::var_os("LOCALAPPDATA")
                .map(|la| PathBuf::from(la).join("WSM"))
                .unwrap_or_else(|| PathBuf::from("."));
            println!("Starting hardened Rust wsm-daemon: {}", daemon_exe.display());
            let mut cmd = Command::new(&daemon_exe);
            cmd.env("WSM_DAEMON_TOKEN", &token)
                .env("WSM_ROOT", &wsm_root)
                .env("WSM_DAEMON_PORT", "17421")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            crate::configure_background_command(&mut cmd);
            cmd.spawn()
                .with_context(|| format!("failed to launch wsm-daemon: {}", daemon_exe.display()))?;
        } else {
            let exe = find_wsm_executable().context(
                "WSM installation not found under %LOCALAPPDATA%\\Programs\\WSM\\. Run `darwinite init` first.",
            )?;
            println!("Starting WSM in the background: {}", exe.display());
            Command::new(&exe)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .with_context(|| format!("failed to launch WSM executable: {}", exe.display()))?;
        }
    } else {
        println!(
            "WSM is already running ({} process(es) active).",
            existing.len()
        );
    }

    let _ = ensure_ipc_dirs();

    print!("Waiting up to {}s for darwinited...", START_WAIT_TIMEOUT.as_secs());
    let _ = io::stdout().flush();

    let deadline = Instant::now() + START_WAIT_TIMEOUT;
    loop {
        if let Ok((
            GuestResponse::Pong {
                macos_version,
                hostname,
            },
            used,
        )) = send_command(addr, transport, &GuestCommand::Ping)
        {
            println!(" ready!");
            let via = match used {
                TransportUsed::Tcp => format!("TCP ({addr})"),
                TransportUsed::Fs(dir) => format!("Shared Folder ({})", dir.display()),
            };
            return Ok(format!(
                "WSM started — darwinited connected (macOS {macos_version} · {hostname}) via {via}"
            ));
        }

        if Instant::now() >= deadline {
            println!();
            return Ok(
                "WSM launched. darwinited did not respond within 6s — macOS may still be booting, or run `install-guest.command` inside WSM Finder if not yet installed."
                    .to_string(),
            );
        }

        print!(".");
        let _ = io::stdout().flush();
        thread::sleep(START_POLL_INTERVAL);
    }
}

/// Launch WSM in the background if not already running and wait for `darwinited` (`darwinite start`).
pub fn cmd_start(addr: &str, transport: TransportMode) -> Result<()> {
    let msg = start_wsm(addr, transport)?;
    println!("{msg}");
    Ok(())
}

/// Gracefully terminate running WSM/QEMU processes to free RAM (`darwinite stop`).
pub fn cmd_stop() -> Result<()> {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
    );
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let mut stopped_count = 0usize;
    let mut freed_bytes: u64 = 0;

    for (pid, proc_info) in sys.processes() {
        let name = proc_info.name().to_string_lossy().to_ascii_lowercase();
        if name.contains("wsm") || name.contains("qemu") {
            let mem = proc_info.memory();
            let proc_name = proc_info.name().to_string_lossy().into_owned();
            if proc_info.kill() {
                stopped_count += 1;
                freed_bytes = freed_bytes.saturating_add(mem);
                println!(
                    "Stopped PID {} ({}) — {:.1} MB",
                    pid.as_u32(),
                    proc_name,
                    mem as f64 / (1024.0 * 1024.0)
                );
            } else {
                eprintln!("Failed to stop PID {} ({})", pid.as_u32(), proc_name);
            }
        }
    }

    if stopped_count == 0 {
        println!("No running WSM or QEMU processes found.");
    } else {
        println!(
            "Stopped {stopped_count} process(es), freeing ~{:.1} MB of RAM.",
            freed_bytes as f64 / (1024.0 * 1024.0)
        );
    }

    Ok(())
}

/// Scan `%LOCALAPPDATA%\WSM` and `%LOCALAPPDATA%\Programs\WSM` for `.img`, `.qcow2`, or `.dmg`
/// runtime files and return `(current_bytes, expected_bytes, percent)`.
pub fn get_macos_runtime_progress() -> Option<(u64, u64, f32)> {
    let local_app_data = env::var_os("LOCALAPPDATA")?;
    let base = PathBuf::from(local_app_data);
    let dirs = [base.join("WSM"), base.join("Programs").join("WSM")];
    get_macos_runtime_progress_in_dirs(&dirs)
}

fn get_macos_runtime_progress_in_dirs(dirs: &[PathBuf]) -> Option<(u64, u64, f32)> {
    let mut largest: Option<u64> = None;
    for dir in dirs {
        if let Some(size) = find_largest_runtime_image(dir, 3) {
            largest = Some(largest.map_or(size, |prev| prev.max(size)));
        }
    }
    let bytes = largest?;
    let pct = ((bytes as f64 / EXPECTED_MACOS_IMAGE_BYTES as f64) * 100.0).clamp(0.0, 100.0) as f32;
    Some((bytes, EXPECTED_MACOS_IMAGE_BYTES, pct))
}

fn find_largest_runtime_image(dir: &Path, depth: u8) -> Option<u64> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    let mut best: Option<u64> = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(sub) = find_largest_runtime_image(&path, depth - 1) {
                best = Some(best.map_or(sub, |prev| prev.max(sub)));
            }
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("img" | "qcow2" | "dmg")) {
                if let Ok(meta) = entry.metadata() {
                    let len = meta.len();
                    if len > 0 {
                        best = Some(best.map_or(len, |prev| prev.max(len)));
                    }
                }
            }
        }
    }
    best
}
/// Locate the hardened Rust `wsm-daemon.exe` installed alongside `darwinite.exe`
/// or in `%USERPROFILE%\.darwinite\bin\wsm-daemon.exe`.
pub fn find_hardened_wsm_daemon() -> Option<PathBuf> {
    let daemon_name = if cfg!(windows) {
        "wsm-daemon.exe"
    } else {
        "wsm-daemon"
    };

    if let Ok(cur) = env::current_exe() {
        if let Some(dir) = cur.parent() {
            let candidate = dir.join(daemon_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let candidate = PathBuf::from(home)
            .join(".darwinite")
            .join("bin")
            .join(daemon_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Locate the installed WSM executable via `%LOCALAPPDATA%\Programs\WSM\` or Uninstall registry keys.
pub fn find_wsm_executable() -> Option<PathBuf> {
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let default_dir = PathBuf::from(local_app_data).join("Programs").join("WSM");
        if let Some(exe) = find_exe_in_dir(&default_dir) {
            return Some(exe);
        }
    }

    find_wsm_in_uninstall_registry()
}

fn find_exe_in_dir(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let exact = dir.join("WSM.exe");
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".exe") && !name.starts_with("unins") && name.contains("wsm") {
            return Some(path);
        }
    }
    None
}

fn find_wsm_in_uninstall_registry() -> Option<PathBuf> {
    let keys = [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];

    for root_key in keys {
        let mut reg_cmd = Command::new("reg");
        reg_cmd.args(["query", root_key, "/s", "/f", "WSM", "/d"]);
        crate::configure_background_command(&mut reg_cmd);
        let output = reg_cmd.output().ok()?;
        if !output.status.success() {
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("InstallLocation") || trimmed.starts_with("DisplayIcon") {
                if let Some(val) = trimmed.split("REG_SZ").nth(1) {
                    let candidate = val.trim().trim_matches('"');
                    let path = PathBuf::from(candidate);
                    if path.is_file() && candidate.to_ascii_lowercase().ends_with(".exe") {
                        return Some(path);
                    }
                    if let Some(exe) = find_exe_in_dir(&path) {
                        return Some(exe);
                    }
                }
            }
        }
    }

    None
}

fn find_running_wsm_processes() -> Vec<u32> {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    sys.processes()
        .iter()
        .filter(|(_, proc_info)| {
            let name = proc_info.name().to_string_lossy().to_ascii_lowercase();
            name.contains("wsm") || name.contains("qemu")
        })
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_wsm_exe_in_directory_and_ignores_uninstaller() {
        let base = env::temp_dir().join(format!("darwinite_wsm_find_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        fs::write(base.join("unins000.exe"), b"uninstaller").unwrap();
        assert!(find_exe_in_dir(&base).is_none());

        let wsm_exe = base.join("WSM.exe");
        fs::write(&wsm_exe, b"binary").unwrap();
        assert_eq!(find_exe_in_dir(&base), Some(wsm_exe));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn computes_macos_runtime_image_progress() {
        let base = env::temp_dir().join(format!("darwinite_img_prog_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        assert!(get_macos_runtime_progress_in_dirs(&[base.clone()]).is_none());

        let img = base.join("macOS.img");
        fs::write(&img, vec![0u8; 1024 * 1024]).unwrap();
        let (bytes, total, pct) = get_macos_runtime_progress_in_dirs(&[base.clone()]).unwrap();
        assert_eq!(bytes, 1024 * 1024);
        assert_eq!(total, EXPECTED_MACOS_IMAGE_BYTES);
        assert!(pct > 0.0 && pct < 1.0);

        let _ = fs::remove_dir_all(&base);
    }
}
