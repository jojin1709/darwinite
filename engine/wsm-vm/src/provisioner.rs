//! Standalone pure-Rust Native Runtime Provisioner for `darwinite`.
//!
//! Provisions QEMU, OpenCore/EDK2 UEFI firmware, and official Apple macOS Recovery
//! images directly into `%LOCALAPPDATA%\darwinite\runtime\` with zero dependency
//! on external WSM installers or C++ binaries.

use crate::{VmConfig, VmHardwareConfig};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use zip::ZipArchive;

const USER_AGENT: &str = "darwinite-cli";
const QEMU_W64_INDEX_URL: &str = "https://qemu.weilnetz.de/w64/";
const OPENCORE_LATEST_URL: &str =
    "https://api.github.com/repos/acidanthera/OpenCorePkg/releases/latest";
const LILU_LATEST_URL: &str = "https://api.github.com/repos/acidanthera/Lilu/releases/latest";
const VIRTUALSMC_LATEST_URL: &str =
    "https://api.github.com/repos/acidanthera/VirtualSMC/releases/latest";
const APPLE_OSRECOVERY_HOME: &str = "http://osrecovery.apple.com/";
const APPLE_OSRECOVERY_POST: &str =
    "http://osrecovery.apple.com/InstallationPayload/RecoveryImage";

/// Directory layout under `%LOCALAPPDATA%\darwinite\runtime\`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub root: PathBuf,
    pub qemu_dir: PathBuf,
    pub firmware_dir: PathBuf,
    pub images_dir: PathBuf,
}

impl RuntimePaths {
    /// Construct `RuntimePaths` rooted at `%LOCALAPPDATA%\darwinite\runtime\`
    /// (falling back to `$HOME/.darwinite/runtime`).
    pub fn default_paths() -> Result<Self> {
        let base = env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
            .context("neither LOCALAPPDATA nor HOME is set")?;
        Ok(Self::for_root(base.join("darwinite").join("runtime")))
    }

    /// Construct `RuntimePaths` for an explicit root directory (useful for tests).
    pub fn for_root(root: PathBuf) -> Self {
        Self {
            qemu_dir: root.join("qemu"),
            firmware_dir: root.join("firmware"),
            images_dir: root.join("images"),
            root,
        }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.qemu_dir)?;
        fs::create_dir_all(&self.firmware_dir)?;
        fs::create_dir_all(&self.images_dir)?;
        Ok(())
    }

    pub fn qemu_exe(&self) -> PathBuf {
        let direct = self.qemu_dir.join("qemu-system-x86_64.exe");
        if direct.is_file() && self.qemu_dir.join("libssl-3-x64.dll").is_file() {
            return direct;
        }
        if let Some(sys) = find_complete_system_qemu("qemu-system-x86_64.exe") {
            return sys;
        }
        if direct.is_file() {
            return direct;
        }
        find_file_recursive(&self.qemu_dir, "qemu-system-x86_64.exe", 3).unwrap_or(direct)
    }

    pub fn qemu_img_exe(&self) -> PathBuf {
        let direct = self.qemu_dir.join("qemu-img.exe");
        if direct.is_file() && self.qemu_dir.join("libssl-3-x64.dll").is_file() {
            return direct;
        }
        if let Some(sys) = find_complete_system_qemu("qemu-img.exe") {
            return sys;
        }
        if direct.is_file() {
            return direct;
        }
        find_file_recursive(&self.qemu_dir, "qemu-img.exe", 3).unwrap_or(direct)
    }

    /// Flatten any `.dll` files from subdirectories of `qemu_dir` into `qemu_exe().parent()`
    /// if they are missing next to `qemu-system-x86_64.exe`. If `libssl-3-x64.dll` is still
    /// missing from `qemu_dir`, run the elevated NSIS installer or remove the partial exe so
    /// a complete system QEMU install (`C:\Program Files\qemu`) is used instead.
    pub fn ensure_qemu_dlls(&self) {
        let local_exe = self.qemu_dir.join("qemu-system-x86_64.exe");
        if local_exe.is_file() {
            let _ = flatten_missing_qemu_dlls(&self.qemu_dir, &self.qemu_dir, 3);
            if !self.qemu_dir.join("libssl-3-x64.dll").is_file() {
                if let Some(cached) = find_cached_qemu_installer(&self.qemu_dir) {
                    let _ = run_elevated_qemu_installer(&cached, &self.qemu_dir);
                    let _ = flatten_missing_qemu_dlls(&self.qemu_dir, &self.qemu_dir, 3);
                }
                // If still incomplete, remove partial exe so `qemu_exe()` resolves system QEMU cleanly.
                if !self.qemu_dir.join("libssl-3-x64.dll").is_file() {
                    let _ = fs::remove_file(&local_exe);
                }
            }
        }
    }

    pub fn ovmf_code(&self) -> PathBuf {
        self.firmware_dir.join("OVMF_CODE.fd")
    }

    pub fn ovmf_vars(&self) -> PathBuf {
        self.firmware_dir.join("OVMF_VARS.fd")
    }

    pub fn opencore_qcow2(&self) -> PathBuf {
        self.firmware_dir.join("OpenCore.qcow2")
    }

    pub fn opencore_efi_dir(&self) -> PathBuf {
        self.firmware_dir.join("opencore-efi")
    }

    pub fn opencore_efi_root(&self) -> PathBuf {
        self.opencore_efi_dir().join("EFI")
    }

    pub fn macos_qcow2(&self) -> PathBuf {
        self.images_dir.join("macOS.qcow2")
    }

    pub fn recovery_dmg(&self) -> PathBuf {
        self.images_dir.join("BaseSystem.dmg")
    }

    pub fn recovery_chunklist(&self) -> PathBuf {
        self.images_dir.join("BaseSystem.chunklist")
    }

    /// Returns `true` when all required runtime binaries, firmware, and virtual disk exist.
    pub fn is_ready(&self) -> bool {
        let has_oc = self.opencore_efi_root().join("OC").join("OpenCore.efi").is_file()
            || self.opencore_qcow2().is_file();
        self.qemu_exe().is_file()
            && self.qemu_img_exe().is_file()
            && self.ovmf_code().is_file()
            && has_oc
            && self.macos_qcow2().is_file()
    }

    /// Build a `VmConfig` ready to boot with `crate::spawn_qemu` using default hardware.
    pub fn to_vm_config(&self) -> VmConfig {
        self.to_vm_config_with_hw(&VmHardwareConfig::default())
    }

    /// Build a `VmConfig` applying user-selected CPU, RAM, and WHPX settings.
    pub fn to_vm_config_with_hw(&self, hw: &VmHardwareConfig) -> VmConfig {
        let efi_dir = if self.opencore_efi_root().join("OC").join("OpenCore.efi").is_file() {
            Some(self.opencore_efi_dir())
        } else {
            None
        };
        let recovery = if self.recovery_dmg().is_file() {
            Some(self.recovery_dmg())
        } else {
            None
        };
        VmConfig {
            qemu_binary: self.qemu_exe(),
            name: "darwinite-macos".to_string(),
            memory_mb: hw.ram_gb.max(2) * 1024,
            cpu_cores: hw.cpu_cores.max(1),
            enable_whpx: hw.enable_whpx,
            ovmf_code_path: self.ovmf_code(),
            ovmf_vars_path: self.ovmf_vars(),
            opencore_disk: self.opencore_qcow2(),
            opencore_efi_dir: efi_dir,
            system_disk: self.macos_qcow2(),
            recovery_dmg: recovery,
            qmp_port: 4444,
            ssh_port: 2222,
            vnc_port: Some(5900),
            headless: false,
        }
    }
}

/// Live progress update emitted during `provision_native_runtime`.
#[derive(Debug, Clone)]
pub struct ProvisionProgress {
    pub step: u8,
    pub total_steps: u8,
    pub stage: &'static str,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub percent: f32,
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoveryPayload {
    dmg_url: String,
    dmg_token: String,
    chunklist_url: Option<String>,
    chunklist_token: Option<String>,
}

/// Provision QEMU, OpenCore/EDK2 UEFI firmware, and Apple macOS Recovery + 64G qcow2 disk
/// into `%LOCALAPPDATA%\darwinite\runtime\`.
pub fn provision_native_runtime<F>(
    cancel_flag: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<RuntimePaths>
where
    F: FnMut(ProvisionProgress),
{
    let paths = RuntimePaths::default_paths()?;
    paths.ensure_dirs()?;

    // Step 1/3: QEMU Engine
    provision_qemu(&paths, cancel_flag, &mut on_progress)?;
    check_cancelled(cancel_flag)?;

    // Step 2/3: OpenCore & EDK2 UEFI
    provision_firmware(&paths, cancel_flag, &mut on_progress)?;
    check_cancelled(cancel_flag)?;

    // Step 3/3: Apple macOS Recovery & Virtual Disk
    provision_macos_recovery(&paths, cancel_flag, &mut on_progress)?;

    on_progress(ProvisionProgress {
        step: 3,
        total_steps: 3,
        stage: "Ready",
        downloaded: 0,
        total: None,
        percent: 100.0,
        message: format!("Native runtime provisioned at {}", paths.root.display()),
    });

    Ok(paths)
}

fn provision_qemu<F>(
    paths: &RuntimePaths,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ProvisionProgress),
{
    if paths.qemu_exe().is_file() && paths.qemu_img_exe().is_file() {
        let exe_dir = paths.qemu_exe().parent().map(Path::to_path_buf);
        if exe_dir
            .as_deref()
            .is_some_and(|d| d.join("libssl-3-x64.dll").is_file())
        {
            on_progress(ProvisionProgress {
                step: 1,
                total_steps: 3,
                stage: "QEMU Engine",
                downloaded: 0,
                total: None,
                percent: 100.0,
                message: "[1/3] QEMU already present".to_string(),
            });
            return Ok(());
        }
    }

    // Reuse an existing system QEMU install if present before downloading.
    if let Some(pf) = env::var_os("ProgramFiles") {
        let sys_qemu = PathBuf::from(pf).join("qemu");
        if sys_qemu.join("qemu-system-x86_64.exe").is_file()
            && sys_qemu.join("qemu-img.exe").is_file()
        {
            copy_dir_flat_and_dlls(&sys_qemu, &paths.qemu_dir)?;
            on_progress(ProvisionProgress {
                step: 1,
                total_steps: 3,
                stage: "QEMU Engine",
                downloaded: 0,
                total: None,
                percent: 100.0,
                message: "[1/3] Copied QEMU from Program Files".to_string(),
            });
            return Ok(());
        }
    }

    // Reuse a previously downloaded qemu-w64-setup-*.exe in qemu_dir if present.
    let installer_path = if let Some(cached) = find_cached_qemu_installer(&paths.qemu_dir) {
        on_progress(ProvisionProgress {
            step: 1,
            total_steps: 3,
            stage: "QEMU Engine",
            downloaded: 0,
            total: None,
            percent: 90.0,
            message: format!(
                "[1/3] Reusing cached {}...",
                cached.file_name().unwrap_or_default().to_string_lossy()
            ),
        });
        cached
    } else {
        on_progress(ProvisionProgress {
            step: 1,
            total_steps: 3,
            stage: "QEMU Engine",
            downloaded: 0,
            total: None,
            percent: 0.0,
            message: "[1/3] Querying latest Windows QEMU release...".to_string(),
        });

        let agent = http_agent(Duration::from_secs(15));
        let html = agent
            .get(QEMU_W64_INDEX_URL)
            .set("User-Agent", USER_AGENT)
            .call()
            .context("failed to query qemu.weilnetz.de/w64/")?
            .into_string()
            .context("failed to read QEMU directory listing")?;

        let exe_name = parse_qemu_directory_latest_exe(&html)
            .context("could not find qemu-w64-setup-*.exe in directory listing")?;
        let download_url = format!("{QEMU_W64_INDEX_URL}{exe_name}");
        let dest = paths.qemu_dir.join(&exe_name);

        stream_download_to_file(
            &download_url,
            &dest,
            None,
            None,
            Some(cancel_flag),
            |downloaded, total, percent| {
                on_progress(ProvisionProgress {
                    step: 1,
                    total_steps: 3,
                    stage: "QEMU Engine",
                    downloaded,
                    total,
                    percent,
                    message: format!("[1/3] Downloading {exe_name}..."),
                });
            },
        )?;
        dest
    };

    on_progress(ProvisionProgress {
        step: 1,
        total_steps: 3,
        stage: "QEMU Engine",
        downloaded: 0,
        total: None,
        percent: 95.0,
        message: "[1/3] Extracting QEMU into runtime/qemu...".to_string(),
    });

    if !try_extract_qemu_with_7zip(&installer_path, &paths.qemu_dir) {
        run_elevated_qemu_installer(&installer_path, &paths.qemu_dir)?;
    }

    if !paths.qemu_exe().is_file() {
        bail!("QEMU installation did not produce {}", paths.qemu_exe().display());
    }
    paths.ensure_qemu_dlls();
    let _ = fs::remove_file(&installer_path);

    Ok(())
}

fn find_file_recursive(dir: &Path, target_name: &str, depth: u8) -> Option<PathBuf> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_file()
            && entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(target_name)
        {
            return Some(path);
        } else if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, target_name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn flatten_missing_qemu_dlls(src_dir: &Path, target_dir: &Path, depth: u8) -> Result<()> {
    if depth == 0 || !src_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(src_dir)?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            flatten_missing_qemu_dlls(&path, target_dir, depth - 1)?;
        } else if path.is_file() {
            let is_dll = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.eq_ignore_ascii_case("dll"))
                .unwrap_or(false);
            if is_dll {
                let dst = target_dir.join(entry.file_name());
                if !dst.exists() {
                    let _ = fs::copy(&path, &dst);
                }
            }
        }
    }
    Ok(())
}

fn find_cached_qemu_installer(qemu_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(qemu_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("qemu-w64-setup-") && name.ends_with(".exe") {
            if let Ok(meta) = entry.metadata() {
                if meta.len() > 10_000_000 {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn try_extract_qemu_with_7zip(installer: &Path, qemu_dir: &Path) -> bool {
    let candidates = [
        PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"),
        PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"),
        PathBuf::from("7z"),
    ];
    for bin in candidates {
        if bin.is_absolute() && !bin.is_file() {
            continue;
        }
        let mut cmd = Command::new(&bin);
        cmd.arg("x")
            .arg(installer)
            .arg(format!("-o{}", qemu_dir.display()))
            .arg("-y");
        hide_console_window(&mut cmd);
        if let Ok(status) = cmd.status() {
            if status.success() {
                let _ = flatten_missing_qemu_dlls(qemu_dir, qemu_dir, 3);
                if qemu_dir.join("qemu-system-x86_64.exe").is_file()
                    && qemu_dir.join("libssl-3-x64.dll").is_file()
                {
                    return true;
                }
                // Remove partial 7z extract so NSIS installer or system QEMU takes over cleanly.
                let _ = fs::remove_file(qemu_dir.join("qemu-system-x86_64.exe"));
            }
        }
    }
    false
}

fn find_complete_system_qemu(exe_name: &str) -> Option<PathBuf> {
    let candidates = [
        PathBuf::from(r"C:\Program Files\qemu"),
        PathBuf::from(r"C:\Program Files (x86)\qemu"),
    ];
    for dir in candidates {
        let exe = dir.join(exe_name);
        if exe.is_file() && dir.join("libssl-3-x64.dll").is_file() {
            return Some(exe);
        }
    }
    None
}

fn run_elevated_qemu_installer(installer: &Path, qemu_dir: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

        fn to_wide(s: &OsStr) -> Vec<u16> {
            s.encode_wide().chain(std::iter::once(0)).collect()
        }

        let verb = to_wide(OsStr::new("runas"));
        let file = to_wide(installer.as_os_str());
        let params_str = format!("/S /D={}", qemu_dir.display());
        let params = to_wide(OsStr::new(&params_str));

        let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.nShow = 0; // SW_HIDE

        let ok = unsafe { ShellExecuteExW(&mut sei) };
        if ok == 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("failed to elevate QEMU installer {}", installer.display()));
        }

        if !sei.hProcess.is_null() {
            unsafe {
                WaitForSingleObject(sei.hProcess, INFINITE);
                CloseHandle(sei.hProcess);
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = (installer, qemu_dir);
        bail!("Windows QEMU installer can only run on Windows")
    }
}

fn provision_firmware<F>(
    paths: &RuntimePaths,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ProvisionProgress),
{
    let oc_efi = paths.opencore_efi_root().join("OC").join("OpenCore.efi");
    let oc_plist = paths.opencore_efi_root().join("OC").join("config.plist");
    if paths.ovmf_code().is_file() && oc_efi.is_file() && oc_plist.is_file() {
        on_progress(ProvisionProgress {
            step: 2,
            total_steps: 3,
            stage: "OpenCore UEFI",
            downloaded: 0,
            total: None,
            percent: 100.0,
            message: "[2/3] OpenCore EFI, Kexts & EDK2 firmware already present".to_string(),
        });
        return Ok(());
    }

    on_progress(ProvisionProgress {
        step: 2,
        total_steps: 3,
        stage: "OpenCore UEFI",
        downloaded: 0,
        total: None,
        percent: 0.0,
        message: "[2/3] Querying latest acidanthera/OpenCorePkg release...".to_string(),
    });

    let agent = http_agent(Duration::from_secs(15));
    let gh: GithubRelease = agent
        .get(OPENCORE_LATEST_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .context("failed to query acidanthera/OpenCorePkg latest release")?
        .into_json()
        .context("failed to parse OpenCorePkg release JSON")?;

    let asset = gh
        .assets
        .into_iter()
        .find(|a| a.name.starts_with("OpenCore-") && a.name.ends_with("-RELEASE.zip"))
        .context("no OpenCore-*-RELEASE.zip asset found")?;

    let zip_path = paths.firmware_dir.join(&asset.name);
    stream_download_to_file(
        &asset.browser_download_url,
        &zip_path,
        None,
        None,
        Some(cancel_flag),
        |downloaded, total, percent| {
            on_progress(ProvisionProgress {
                step: 2,
                total_steps: 3,
                stage: "OpenCore UEFI",
                downloaded,
                total,
                percent,
                message: format!("[2/3] Downloading {} ({})...", asset.name, gh.tag_name),
            });
        },
    )?;

    let oc_base = paths.opencore_efi_dir();
    extract_opencore_assets(&zip_path, &oc_base)?;
    let _ = fs::remove_file(&zip_path);

    let kexts_dir = paths.opencore_efi_root().join("OC").join("Kexts");
    fs::create_dir_all(&kexts_dir)?;

    download_and_extract_kext(
        LILU_LATEST_URL,
        "Lilu",
        "Lilu.kext",
        &kexts_dir,
        cancel_flag,
        on_progress,
    )?;
    download_and_extract_kext(
        VIRTUALSMC_LATEST_URL,
        "VirtualSMC",
        "VirtualSMC.kext",
        &kexts_dir,
        cancel_flag,
        on_progress,
    )?;

    fs::write(&oc_plist, generate_opencore_config_plist())
        .with_context(|| format!("failed to write {}", oc_plist.display()))?;

    // Copy EDK2 OVMF firmware bundled with QEMU if OVMF_CODE.fd is not yet present.
    if !paths.ovmf_code().is_file() {
        copy_qemu_edk2_firmware(&paths.qemu_dir, &paths.firmware_dir)?;
    }

    Ok(())
}

fn provision_macos_recovery<F>(
    paths: &RuntimePaths,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ProvisionProgress),
{
    if !paths.recovery_dmg().is_file() {
        on_progress(ProvisionProgress {
            step: 3,
            total_steps: 3,
            stage: "Apple macOS Recovery",
            downloaded: 0,
            total: None,
            percent: 0.0,
            message: "[3/3] Negotiating Apple osrecovery session...".to_string(),
        });

        let payload = fetch_apple_recovery_payload()?;

        stream_download_to_file(
            &payload.dmg_url,
            &paths.recovery_dmg(),
            Some(&format!("AssetToken={}", payload.dmg_token)),
            Some("InternetRecovery/1.0"),
            Some(cancel_flag),
            |downloaded, total, percent| {
                on_progress(ProvisionProgress {
                    step: 3,
                    total_steps: 3,
                    stage: "Apple macOS Recovery",
                    downloaded,
                    total,
                    percent,
                    message: "[3/3] Downloading BaseSystem.dmg from Apple...".to_string(),
                });
            },
        )?;

        if let (Some(cl_url), Some(cl_tok)) = (payload.chunklist_url, payload.chunklist_token) {
            let _ = stream_download_to_file(
                &cl_url,
                &paths.recovery_chunklist(),
                Some(&format!("AssetToken={cl_tok}")),
                Some("InternetRecovery/1.0"),
                Some(cancel_flag),
                |_, _, _| {},
            );
        }
    }

    if !paths.macos_qcow2().is_file() {
        on_progress(ProvisionProgress {
            step: 3,
            total_steps: 3,
            stage: "Apple macOS Recovery",
            downloaded: 0,
            total: None,
            percent: 98.0,
            message: "[3/3] Creating 64G macOS.qcow2 virtual disk...".to_string(),
        });
        create_qcow2_disk(&paths.qemu_img_exe(), &paths.macos_qcow2(), "64G")?;
    }

    Ok(())
}

fn fetch_apple_recovery_payload() -> Result<RecoveryPayload> {
    let agent = http_agent(Duration::from_secs(20));
    let home_resp = agent
        .get(APPLE_OSRECOVERY_HOME)
        .set("User-Agent", "InternetRecovery/1.0")
        .call()
        .context("failed to reach osrecovery.apple.com")?;

    let session_cookie = home_resp
        .all("Set-Cookie")
        .into_iter()
        .find_map(|c| {
            let part = c.split(';').next()?.trim();
            if part.starts_with("session=") {
                Some(part.to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();

    let board_candidates = [
        "Mac-937A206F2EE63C01", // macOS Sequoia
        "Mac-827FAC58A8FDFA22", // macOS Sonoma
        "Mac-B4831CEBD52A0C4C", // macOS Ventura
    ];

    let mut last_err: Option<anyhow::Error> = None;
    for bid in board_candidates {
        let body = build_osrecovery_body(bid);
        let mut req = agent
            .post(APPLE_OSRECOVERY_POST)
            .set("User-Agent", "InternetRecovery/1.0")
            .set("Content-Type", "text/plain");
        if !session_cookie.is_empty() {
            req = req.set("Cookie", &session_cookie);
        }

        match req.send_string(&body) {
            Ok(resp) => {
                let text = resp
                    .into_string()
                    .context("failed to read Apple RecoveryImage response")?;
                return parse_osrecovery_response(&text);
            }
            Err(err) => {
                last_err = Some(anyhow::anyhow!("board {bid} failed: {err}"));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("all Apple osrecovery board IDs failed")))
}

fn build_osrecovery_body(board_id: &str) -> String {
    format!(
        "cid=3076CEEC6D286B11\nsn=C027492009NJG361M\nbid={board_id}\nk=4D1EDE051A36D10396600B224B96E0764E27CA00A1B2C3D4E5F60718293A4B5C\nfg=B2E68F110A9C4D3E7F819203A4B5C6D7E8F90123456789ABCDEF0123456789AB\nos=latest\n"
    )
}

fn parse_osrecovery_response(text: &str) -> Result<RecoveryPayload> {
    let mut kv: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            kv.insert(k.trim(), v.trim());
        }
    }

    let dmg_url = kv
        .get("AU")
        .filter(|s| !s.is_empty())
        .context("Apple osrecovery response missing AU (BaseSystem.dmg URL)")?
        .to_string();
    let dmg_token = kv
        .get("AT")
        .filter(|s| !s.is_empty())
        .context("Apple osrecovery response missing AT (AssetToken)")?
        .to_string();

    Ok(RecoveryPayload {
        dmg_url,
        dmg_token,
        chunklist_url: kv.get("CU").map(|s| (*s).to_string()),
        chunklist_token: kv.get("CT").map(|s| (*s).to_string()),
    })
}

fn parse_qemu_directory_latest_exe(html: &str) -> Option<String> {
    let mut best: Option<String> = None;
    for part in html.split("href=\"") {
        if let Some(name) = part.split('"').next() {
            if name.starts_with("qemu-w64-setup-")
                && name.ends_with(".exe")
                && !name.contains("rc")
            {
                best = Some(best.map_or_else(
                    || name.to_string(),
                    |prev| if name > prev.as_str() { name.to_string() } else { prev },
                ));
            }
        }
    }
    best
}

fn download_and_extract_kext<F>(
    release_api_url: &str,
    prefix: &str,
    kext_bundle: &str,
    kexts_dir: &Path,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ProvisionProgress),
{
    if kexts_dir.join(kext_bundle).is_dir() {
        return Ok(());
    }

    on_progress(ProvisionProgress {
        step: 2,
        total_steps: 3,
        stage: "OpenCore UEFI",
        downloaded: 0,
        total: None,
        percent: 50.0,
        message: format!("[2/3] Fetching {kext_bundle}..."),
    });

    let agent = http_agent(Duration::from_secs(15));
    let gh: GithubRelease = agent
        .get(release_api_url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("failed to query {prefix} latest release"))?
        .into_json()
        .with_context(|| format!("failed to parse {prefix} release JSON"))?;

    let asset = gh
        .assets
        .into_iter()
        .find(|a| a.name.starts_with(prefix) && a.name.ends_with("-RELEASE.zip"))
        .with_context(|| format!("no {prefix}-*-RELEASE.zip asset found"))?;

    let zip_path = kexts_dir.join(&asset.name);
    stream_download_to_file(
        &asset.browser_download_url,
        &zip_path,
        None,
        None,
        Some(cancel_flag),
        |downloaded, total, percent| {
            on_progress(ProvisionProgress {
                step: 2,
                total_steps: 3,
                stage: "OpenCore UEFI",
                downloaded,
                total,
                percent,
                message: format!("[2/3] Downloading {kext_bundle} ({})...", gh.tag_name),
            });
        },
    )?;

    let file = File::open(&zip_path)?;
    let mut archive = ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Some(pos) = rel_str.find(kext_bundle) {
            let sub_rel = &rel_str[pos..];
            let out_path = kexts_dir.join(sub_rel);
            if entry.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out_file = File::create(&out_path)?;
                io::copy(&mut entry, &mut out_file)?;
            }
        }
    }
    let _ = fs::remove_file(&zip_path);
    Ok(())
}

/// Generate a QEMU-compatible OpenCore `config.plist` (`MacPro7,1`, `Lilu.kext`,
/// `VirtualSMC.kext`, `AppleXcpmCfgLock`, `PanicNoKextDump`, verbose `-v`).
pub fn generate_opencore_config_plist() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Kernel</key>
    <dict>
        <key>Add</key>
        <array>
            <dict>
                <key>BundlePath</key>
                <string>Lilu.kext</string>
                <key>Enabled</key>
                <true/>
                <key>ExecutablePath</key>
                <string>Contents/MacOS/Lilu</string>
                <key>PlistPath</key>
                <string>Contents/Info.plist</string>
            </dict>
            <dict>
                <key>BundlePath</key>
                <string>VirtualSMC.kext</string>
                <key>Enabled</key>
                <true/>
                <key>ExecutablePath</key>
                <string>Contents/MacOS/VirtualSMC</string>
                <key>PlistPath</key>
                <string>Contents/Info.plist</string>
            </dict>
        </array>
        <key>Quirks</key>
        <dict>
            <key>AppleXcpmCfgLock</key>
            <true/>
            <key>PanicNoKextDump</key>
            <true/>
            <key>PowerTimeoutKernelPanic</key>
            <true/>
        </dict>
    </dict>
    <key>Misc</key>
    <dict>
        <key>Boot</key>
        <dict>
            <key>HideAuxiliary</key>
            <false/>
            <key>ShowPicker</key>
            <true/>
            <key>Timeout</key>
            <integer>3</integer>
        </dict>
        <key>Security</key>
        <dict>
            <key>ScanPolicy</key>
            <integer>0</integer>
            <key>Vault</key>
            <string>Optional</string>
        </dict>
    </dict>
    <key>NVRAM</key>
    <dict>
        <key>Add</key>
        <dict>
            <key>7C436110-AB2A-4BBB-A880-FE41995C9F82</key>
            <dict>
                <key>boot-args</key>
                <string>-v keepsyms=1 debug=0x100</string>
            </dict>
        </dict>
    </dict>
    <key>PlatformInfo</key>
    <dict>
        <key>Automatic</key>
        <true/>
        <key>Generic</key>
        <dict>
            <key>SystemProductName</key>
            <string>MacPro7,1</string>
        </dict>
    </dict>
    <key>UEFI</key>
    <dict>
        <key>ConnectDrivers</key>
        <true/>
        <key>Drivers</key>
        <array>
            <dict>
                <key>Enabled</key>
                <true/>
                <key>Path</key>
                <string>OpenRuntime.efi</string>
            </dict>
        </array>
    </dict>
</dict>
</plist>
"#
}

fn extract_opencore_assets(zip_path: &Path, firmware_dir: &Path) -> Result<()> {
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)?;
    let oc_dir = firmware_dir.join("EFI");
    fs::create_dir_all(&oc_dir)?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let rel_str = rel_path.to_string_lossy();
        if !rel_str.starts_with("X64/EFI") && !rel_str.starts_with("X64\\EFI") {
            continue;
        }
        let out_path = firmware_dir.join(rel_path.strip_prefix("X64").unwrap_or(&rel_path));
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            io::copy(&mut entry, &mut out_file)?;
        }
    }
    Ok(())
}

fn copy_qemu_edk2_firmware(qemu_dir: &Path, firmware_dir: &Path) -> Result<()> {
    let share_dir = qemu_dir.join("share");
    let code_candidates = ["edk2-x86_64-code.fd", "OVMF_CODE.fd"];
    let vars_candidates = ["edk2-i386-vars.fd", "OVMF_VARS.fd"];

    for name in code_candidates {
        let src = share_dir.join(name);
        if src.is_file() {
            fs::copy(&src, firmware_dir.join("OVMF_CODE.fd"))?;
            break;
        }
    }
    for name in vars_candidates {
        let src = share_dir.join(name);
        if src.is_file() {
            fs::copy(&src, firmware_dir.join("OVMF_VARS.fd"))?;
            break;
        }
    }
    Ok(())
}

fn create_qcow2_disk(qemu_img: &Path, dest: &Path, size_arg: &str) -> Result<()> {
    let mut cmd = Command::new(qemu_img);
    cmd.args(["create", "-f", "qcow2"])
        .arg(dest)
        .arg(size_arg);
    hide_console_window(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {}", qemu_img.display()))?;
    if !out.status.success() {
        bail!(
            "qemu-img create failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn copy_dir_flat_and_dlls(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    fs::create_dir_all(dst_dir)?;
    for entry in fs::read_dir(src_dir)?.flatten() {
        let path = entry.path();
        let dst = dst_dir.join(entry.file_name());
        if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("exe" | "dll")) {
                fs::copy(&path, &dst)?;
            }
        } else if path.is_dir() && entry.file_name().to_string_lossy().eq_ignore_ascii_case("share") {
            let dst_share = dst_dir.join("share");
            fs::create_dir_all(&dst_share)?;
            for sub in fs::read_dir(&path)?.flatten() {
                if sub.path().is_file() {
                    let _ = fs::copy(sub.path(), dst_share.join(sub.file_name()));
                }
            }
        }
    }
    Ok(())
}

fn stream_download_to_file<F>(
    url: &str,
    dest: &Path,
    cookie: Option<&str>,
    user_agent: Option<&str>,
    cancel_flag: Option<&Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>, f32),
{
    let agent = http_agent(Duration::from_secs(30));
    let mut req = agent
        .get(url)
        .set("User-Agent", user_agent.unwrap_or(USER_AGENT));
    if let Some(c) = cookie {
        req = req.set("Cookie", c);
    }
    let resp = req
        .call()
        .with_context(|| format!("failed to download {url}"))?;

    let total_bytes: Option<u64> = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_reader();
    let mut file = File::create(dest)?;
    let mut buf = [0u8; 16 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        if let Some(flag) = cancel_flag {
            if flag.load(Ordering::Relaxed) {
                drop(file);
                let _ = fs::remove_file(dest);
                bail!("provisioning cancelled by user");
            }
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        let pct = match total_bytes {
            Some(t) if t > 0 => ((downloaded as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as f32,
            _ => 0.0,
        };
        on_progress(downloaded, total_bytes, pct);
    }
    file.flush()?;
    Ok(())
}

fn check_cancelled(cancel_flag: &Arc<AtomicBool>) -> Result<()> {
    if cancel_flag.load(Ordering::Relaxed) {
        bail!("provisioning cancelled by user");
    }
    Ok(())
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn hide_console_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_paths_is_ready_requires_all_five_artifacts() {
        let base = env::temp_dir().join(format!("darwinite_rt_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let paths = RuntimePaths::for_root(base.clone());
        paths.ensure_dirs().unwrap();

        assert!(!paths.is_ready());
        fs::write(paths.qemu_exe(), b"q").unwrap();
        fs::write(paths.qemu_img_exe(), b"qi").unwrap();
        fs::write(paths.ovmf_code(), b"ovmf").unwrap();
        fs::write(paths.opencore_qcow2(), b"oc").unwrap();
        assert!(!paths.is_ready());

        fs::write(paths.macos_qcow2(), b"mac").unwrap();
        assert!(paths.is_ready());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_apple_osrecovery_response() {
        let raw = "\
AP: 001\n\
AU: http://oscdn.apple.com/content/downloads/BaseSystem.dmg\n\
AT: token-dmg-123\n\
CU: http://oscdn.apple.com/content/downloads/BaseSystem.chunklist\n\
CT: token-cl-456\n";
        let payload = parse_osrecovery_response(raw).unwrap();
        assert_eq!(
            payload.dmg_url,
            "http://oscdn.apple.com/content/downloads/BaseSystem.dmg"
        );
        assert_eq!(payload.dmg_token, "token-dmg-123");
        assert_eq!(
            payload.chunklist_url.as_deref(),
            Some("http://oscdn.apple.com/content/downloads/BaseSystem.chunklist")
        );
        assert_eq!(payload.chunklist_token.as_deref(), Some("token-cl-456"));
    }

    #[test]
    fn parses_latest_qemu_setup_from_directory_html() {
        let html = r#"
            <a href="qemu-w64-setup-20241220.exe">qemu-w64-setup-20241220.exe</a>
            <a href="qemu-w64-setup-20250211.exe">qemu-w64-setup-20250211.exe</a>
            <a href="qemu-w64-setup-20250301rc1.exe">qemu-w64-setup-20250301rc1.exe</a>
        "#;
        assert_eq!(
            parse_qemu_directory_latest_exe(html).as_deref(),
            Some("qemu-w64-setup-20250211.exe")
        );
    }

    #[test]
    fn generates_valid_opencore_config_plist() {
        let plist = generate_opencore_config_plist();
        assert!(plist.contains("<string>MacPro7,1</string>"));
        assert!(plist.contains("<key>AppleXcpmCfgLock</key>"));
        assert!(plist.contains("<key>PanicNoKextDump</key>"));
        assert!(plist.contains("<string>Lilu.kext</string>"));
        assert!(plist.contains("<string>VirtualSMC.kext</string>"));
        assert!(plist.contains("-v keepsyms=1"));
    }

    #[test]
    fn builds_valid_osrecovery_body_with_64_char_hex_keys() {
        let body = build_osrecovery_body("Mac-937A206F2EE63C01");
        assert!(!body.contains('\r'));
        let lines: Vec<&str> = body.lines().collect();
        assert!(lines.iter().any(|l| l.starts_with("cid=") && l.len() == 20));
        assert!(lines.iter().any(|l| l.starts_with("k=") && l.len() == 66));
        assert!(lines.iter().any(|l| l.starts_with("fg=") && l.len() == 67));
        assert!(lines.contains(&"bid=Mac-937A206F2EE63C01"));
        assert!(lines.contains(&"os=latest"));
    }

    #[test]
    fn flattens_nested_qemu_dlls_into_exe_dir() {
        let base = env::temp_dir().join(format!("darwinite_dll_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let paths = RuntimePaths::for_root(base.clone());
        paths.ensure_dirs().unwrap();

        let nested = paths.qemu_dir.join("bin");
        fs::create_dir_all(&nested).unwrap();
        fs::write(paths.qemu_dir.join("qemu-system-x86_64.exe"), b"exe").unwrap();
        fs::write(nested.join("libssl-3-x64.dll"), b"ssl").unwrap();

        paths.ensure_qemu_dlls();
        assert!(paths.qemu_dir.join("libssl-3-x64.dll").is_file());

        let _ = fs::remove_dir_all(&base);
    }
}
