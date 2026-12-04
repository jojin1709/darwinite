use crate::ipc::{send_command, TransportMode};
use darwinite_proto::{GuestCommand, GuestResponse};
use std::process::Command;

/// Combined Windows host GPU/Vulkan and macOS guest Metal diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDiagnostics {
    pub windows_gpu: String,
    pub macos_metal: String,
}

/// Collect GPU/Vulkan info on Windows and Metal info from the macOS guest.
pub fn collect_gpu_diagnostics(addr: &str, transport: TransportMode) -> GpuDiagnostics {
    GpuDiagnostics {
        windows_gpu: check_windows_vulkan(),
        macos_metal: check_macos_metal(addr, transport),
    }
}

/// Inspect Windows Vulkan support (`vulkaninfo --summary`) and GPU adapter name.
pub fn check_windows_vulkan() -> String {
    let mut vulkan_cmd = Command::new("vulkaninfo");
    vulkan_cmd.arg("--summary");
    crate::configure_background_command(&mut vulkan_cmd);
    if let Ok(out) = vulkan_cmd.output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| l.contains("deviceName") || l.contains("apiVersion"))
                .take(4)
                .collect();
            if !lines.is_empty() {
                return lines.join(" | ");
            }
        }
    }

    let mut ps_cmd = Command::new("powershell");
    ps_cmd.args([
        "-NoProfile",
        "-Command",
        "Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name",
    ]);
    crate::configure_background_command(&mut ps_cmd);
    if let Ok(out) = ps_cmd.output() {
        if out.status.success() {
            let gpus: Vec<&str> = std::str::from_utf8(&out.stdout)
                .unwrap_or("")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if !gpus.is_empty() {
                return format!("Adapters: {} (vulkaninfo not in PATH)", gpus.join(", "));
            }
        }
    }

    "Unknown Windows GPU".to_string()
}

/// Query macOS Metal / display capabilities via `darwinited`.
pub fn check_macos_metal(addr: &str, transport: TransportMode) -> String {
    let cmd = GuestCommand::RunShell {
        command: "system_profiler SPDisplaysDataType 2>/dev/null | grep -E 'Chipset Model|Metal|Displays' | sed 's/^[[:space:]]*//' | head -n 6".to_string(),
    };

    match send_command(addr, transport, &cmd) {
        Ok((GuestResponse::Ok { stdout, stderr }, _)) => {
            let trimmed = stdout.trim();
            if !trimmed.is_empty() {
                trimmed.lines().collect::<Vec<_>>().join(" | ")
            } else if !stderr.trim().is_empty() {
                format!("Metal query error: {}", stderr.trim())
            } else {
                "No Metal display info returned".to_string()
            }
        }
        Ok((GuestResponse::Error { message }, _)) => format!("Guest error: {message}"),
        Ok((other, _)) => format!("Unexpected response: {other:?}"),
        Err(_) => "Guest offline (cannot query macOS Metal)".to_string(),
    }
}
