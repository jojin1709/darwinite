# Changelog

All notable changes to **darwinite** are documented in this file.

## [0.3.2] - 2026-12-05

### Added
- Automatic OpenCore EFI + Kexts (`Lilu.kext` & `VirtualSMC.kext`) + `MacPro7,1` `config.plist` generator in `engine/wsm-vm` using QEMU's native `fat:rw:` virtual drive.
- Persistent `VmHardwareConfig` (`%USERPROFILE%\.darwinite\vm_config.json`) with **CPU Cores (2–16)**, **RAM (4–32 GB)**, and **WHPX Acceleration** controls in `darwinite-gui` (with automatic TCG fallback).
- Automatic hardened `wsm-webdav` server startup alongside QEMU in `start_wsm()` and clean shutdown in `cmd_stop()`.

## [0.3.0] - 2026-12-05

### Added
- Unified all 6 pure-Rust WSM engine crates (`engine/wsm-proto`, `engine/wsm-security`, `engine/wsm-webdav`, `engine/wsm-vm`, `engine/wsm-daemon`, `engine/wsm-bridge`) into the single 10-crate root Cargo workspace.
- Integrated hardened `wsm-daemon.exe` (bearer-token auth, strict `Host` validation, zero wildcard CORS) into `darwinite-host` (`start_wsm` / `check_wsm_api_exposure`), `darwinite-gui` (**WSM Security Shield**), `scripts/install-host.ps1`, `scripts/darwinite.iss`, and `.github/workflows/build.yml`.

## [0.2.2] - 2026-12-04

### Added
- Built-in **Darwinite Self-Updater** in `darwinite-gui` checking `jojin1709/darwinite` GitHub Releases with one-click **Download & Update** (`darwinite-Setup.exe`).
- Bottom footer and tabbed **About Darwinite** modal in `darwinite-gui` with **Credits & Thanks**, **Privacy**, **Terms**, and **Security**.
- Added `PRIVACY.md` and `TERMS.md` repository policy files.

### Fixed
- Suppressed Windows console window popups (`CREATE_NO_WINDOW`) on background `netsh`, `reg`, `icacls`, `powershell`, and `vulkaninfo` calls.
- Rearranged `darwinite-gui` cards to full-width with a 2-column middle row so the **GPU & Activity Console** is spacious and visible, and replaced unsupported emoji glyphs with crisp labels.

## [0.2.1] - 2026-12-04

### Security
- Added 32-byte CSPRNG token authentication (`%USERPROFILE%\.darwinite\ipc\auth.token`) and constant-time validation in `darwinited` via `GuestEnvelope`.
- Added strict input sanitization in `darwinited` for `OpenApp` (rejecting `-` flags, `..`, and disallowed characters) and `OpenPath` (rejecting null/control bytes, `..`, and escapes outside `~/Windows` or `$HOME`).
- Added **WSM Security Shield** in `darwinite-host` and `darwinite-gui` to detect active `wsmd.exe` (`127.0.0.1:17421`) exposure with one-click **Stop WSM When Idle** and **Lock Down IPC Permissions** (`icacls`).

## [0.2.0] - 2026-12-04

### Added
- Procedurally generated **Ferris + Finder** multi-resolution app icon (`darwinite.ico` / `darwinite.png`) embedded in `darwinite-gui.exe` and window titlebar.
- Non-blocking per-button task state with top-bar spinner and **Cancel / Reset** button.
- **macOS Runtime Provisioner** card with live `0%–100%` streaming `WSM-Setup-*.exe` download progress, cancellation, macOS disk image progress, and `--auto-init` support in `darwinite-Setup.exe`.
- Full-height color-coded **GPU & Activity Console** with **Copy Log** / **Clear** buttons and **Open Guest Folder** shortcut.

## [0.1.2] - 2026-12-04

### Added
- Native Windows desktop GUI (`darwinite-gui.exe`) built with `eframe` / `egui` and `rfd`.
- Refactored `darwinite-host` into a shared library (`lib.rs`) + CLI (`main.rs`) with `darwinite init`, `darwinite start`, `darwinite stop`, and `darwinite gpu`.

## [0.1.1] - 2026-12-04

### Added
- Inno Setup installer (`darwinite-Setup.exe`) in GitHub Releases.

## [0.1.0] - 2026-12-04

### Added
- Initial pure-Rust workspace (`darwinite-proto`, `darwinite-host`, `darwinite-guest`) with dual-transport IPC (TCP + Shared Folder fallback), `darwinite update-wsm`, and macOS `install-guest.command` LaunchAgent bundle.
