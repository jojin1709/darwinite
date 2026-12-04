use crate::ipc::{ensure_ipc_dirs, send_command, TransportMode, TransportUsed};
use crate::updater;
use anyhow::{bail, Context, Result};
use darwinite_proto::{GuestCommand, GuestResponse};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, RefreshKind, System};

const START_WAIT_TIMEOUT: Duration = Duration::from_secs(60);
const START_POLL_INTERVAL: Duration = Duration::from_secs(2);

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

/// Launch WSM in the background if not already running and wait for `darwinited` (`darwinite start`).
pub fn cmd_start(addr: &str, transport: TransportMode) -> Result<()> {
    let existing = find_running_wsm_processes();
    if existing.is_empty() {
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
    } else {
        println!(
            "WSM is already running ({} process(es) active).",
            existing.len()
        );
    }

    let _ = ensure_ipc_dirs();

    print!("Waiting for darwinited to respond...");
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
            match used {
                TransportUsed::Tcp => println!("Transport: TCP ({addr})"),
                TransportUsed::Fs(dir) => println!("Transport: Shared Folder ({})", dir.display()),
            }
            println!("Hostname:  {hostname}");
            println!("macOS:     {macos_version}");
            return Ok(());
        }

        if Instant::now() >= deadline {
            println!();
            bail!(
                "timed out after {}s waiting for darwinited. Ensure WSM booted macOS and `install-guest.command` has been run.",
                START_WAIT_TIMEOUT.as_secs()
            );
        }

        print!(".");
        let _ = io::stdout().flush();
        thread::sleep(START_POLL_INTERVAL);
    }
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
        let output = Command::new("reg")
            .args(["query", root_key, "/s", "/f", "WSM", "/d"])
            .output()
            .ok()?;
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
}
