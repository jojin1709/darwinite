<p align="center">
  <img src="assets/darwinite.png" width="120" height="120" alt="darwinite Logo" />
</p>

<h1 align="center">darwinite</h1>

<p align="center"><em>100% standalone pure-Rust macOS runtime, desktop control center, and hardened host-to-guest bridge for Windows.</em></p>

<p align="center"><em>Provisions QEMU, OpenCore UEFI (<code>Lilu</code> + <code>VirtualSMC</code>), and official Apple macOS Recovery directly in pure Rust—zero external WSM <code>.exe</code> installers, zero Electron/WebView2 overhead.</em></p>

<p align="center">
  <a href="https://github.com/jojin1709/darwinite/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/jojin1709/darwinite/build.yml?branch=main&style=flat-square&label=build" alt="Build"></a>
  <a href="https://github.com/jojin1709/darwinite/releases/latest"><img src="https://img.shields.io/github/v/release/jojin1709/darwinite?style=flat-square&color=5aa2ff" alt="Latest Release"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Made%20with-Rust-dea584?style=flat-square&logo=rust&logoColor=white" alt="Made with Rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Source--Available-30363d?style=flat-square" alt="License"></a>
  <br>
  <a href="https://github.com/jojin1709/darwinite"><img src="https://img.shields.io/github/stars/jojin1709/darwinite?style=social" alt="GitHub stars"></a>
  <a href="https://github.com/sponsors/jojin1709"><img src="https://img.shields.io/github/sponsors/jojin1709?style=social&label=Sponsor" alt="GitHub Sponsors"></a>
</p>

<p align="center">Pure Rust · Zero External WSM .exe · Dual-Transport IPC (TCP + Shared Folder) · WHPX Accelerated</p>

<p align="center">
  <a href="https://github.com/jojin1709/darwinite/actions/workflows/build.yml">Builds</a> ·
  <a href="https://github.com/jojin1709/darwinite/issues">Issues</a> ·
  <a href="https://github.com/sponsors/jojin1709">Sponsor</a> ·
  <a href="https://www.linkedin.com/in/jojin-john/">LinkedIn</a>
</p>

<p align="center">Made in India 🇮🇳 by <a href="https://github.com/jojin1709">JOJIN JOHN</a> · <a href="https://github.com/sponsors/jojin1709">❤️ Sponsor me</a> · <a href="https://www.linkedin.com/in/jojin-john/">LinkedIn</a></p>

---

## Why darwinite

- **100% Standalone Pure-Rust Runtime** — Provisions QEMU, OpenCore (`fat:rw:` virtual drive + `Lilu.kext` + `VirtualSMC.kext` + `MacPro7,1` `config.plist`), EDK2 UEFI firmware, and official Apple `osrecovery` macOS images directly into `%LOCALAPPDATA%\darwinite\runtime\`, with configurable **CPU Cores (2–16)**, **RAM (4–32 GB)**, **WHPX** acceleration, and auto-started `wsm-webdav`.
- **Dual-Transport IPC (`auto`)** — Tries TCP (`127.0.0.1:49221`, `300ms` timeout) first and automatically falls back to zero-config shared-folder file-drop IPC (`%USERPROFILE%\.darwinite\ipc\` ↔ `~/Windows/C/Users/*/.darwinite/ipc/`) when port forwarding isn't configured.
- **Solves WSM's Missing Menu Bar** — Inspects the active macOS app's top menu bar (`darwinite menu`) and triggers any menu item (`darwinite click-menu`) using native `osascript` System Events.
- **Seamless Windows ↔ macOS File Bridge** — Converts Windows paths (including `\\?\` extended-length prefixes) into `~/Windows/<Drive>/...` and opens Windows files directly in their default macOS apps.
- **WSM Security Shield (`wsm-daemon.exe`)** — Replaces unauthenticated local APIs with a token-locked `127.0.0.1` HTTP daemon (zero wildcard CORS, strict `Host` validation, NTFS ACL lockdown via `icacls`) and token-authenticated TCP IPC.
- **VM Hardware Settings** — Configure **CPU Cores (2–16)**, **RAM (4–32 GB)**, and **WHPX Hardware Acceleration** (with automatic TCG fallback) directly in `darwinite-gui` (`%USERPROFILE%\.darwinite\vm_config.json`).
- **Native Desktop GUI (`darwinite-gui.exe`)** — Modern dark-slate `eframe`/`egui` control center with live runtime/guest status badges, quick app launcher, menu bar mirror, GPU console, `0%–100%` streaming **macOS Runtime Provisioner** (`--auto-init`), built-in **Darwinite Self-Updater**, and **Credits / Privacy / Terms / Security** views.
- **One-Click Installers** — `darwinite-Setup.exe` (Inno Setup with optional post-install `--auto-init`), [install-host.ps1](scripts/install-host.ps1) for Windows, and [install-guest.command](scripts/install-guest.command) LaunchAgent bundle for macOS.

---

## Architecture

```mermaid
flowchart LR
    CLI["darwinite-host (Windows CLI)"] -->|"TCP 127.0.0.1:49221 (300ms)"| DAEMON["darwinite-guest (darwinited)"]
    CLI -.->|"Fallback: Shared Folder IPC"| DAEMON
    PROTO["darwinite-proto (JSON Protocol)"] --> CLI
    PROTO --> DAEMON
    DAEMON -->|"open / zsh / osascript"| MAC["macOS Guest (QEMU + OpenCore)"]
```

| Crate | Responsibility |
| --- | --- |
| [`darwinite-proto`](darwinite-proto) | Shared newline-delimited JSON protocol (`GuestCommand`, `GuestEnvelope`, `GuestResponse`) and constant-time token helpers. |
| [`darwinite-host`](darwinite-host) | Shared Windows host library + `darwinite.exe` CLI (`clap` v4, `sysinfo`, path translation, dual-transport IPC, GPU diagnostics, and `ureq` updater). |
| [`darwinite-gui`](darwinite-gui) | Pure-Rust native Windows desktop GUI (`darwinite-gui.exe`) built with `eframe` / `egui` and `rfd` sharing `darwinite-host` directly. |
| [`darwinite-guest`](darwinite-guest) | Lightweight macOS daemon (`darwinited`) running a token-authenticated TCP listener (`0.0.0.0:49221`) and background shared-folder IPC watcher. |
| [`engine/wsm-proto`](engine/wsm-proto) | Core WSM configuration, VM profiles, and protocol definitions. |
| [`engine/wsm-security`](engine/wsm-security) | Path traversal prevention, Windows DOS device filtering, bundle-ID sanitization, safe URL decoding, and constant-time auth. |
| [`engine/wsm-webdav`](engine/wsm-webdav) | Hardened pure-Rust WebDAV server for Windows ↔ macOS shared folder mounting. |
| [`engine/wsm-vm`](engine/wsm-vm) | QEMU / AppleHV VM lifecycle, safe `argv` builder, QMP client, and standalone `provisioner` (QEMU + OpenCore + Apple `osrecovery`). |
| [`engine/wsm-daemon`](engine/wsm-daemon) | Hardened HTTP control daemon (`wsm-daemon.exe`) with bearer-token auth, strict `Host` validation, and zero wildcard CORS. |
| [`engine/wsm-bridge`](engine/wsm-bridge) | Host-guest app & clipboard bridge primitives. |

---

## Quick Setup (100% Standalone Workflow)

### 1. Install `darwinite` on Windows (Host)

Download **`darwinite-Setup.exe`** (Inno Setup installer — includes `darwinite-gui.exe`, `darwinite.exe`, `wsm-daemon.exe`, and optional post-install `--auto-init`) or **`darwinite-windows-x86_64.zip`** from **[GitHub Releases](https://github.com/jojin1709/darwinite/releases/latest)**.

Or build from source with the one-click PowerShell installer:

```powershell
.\scripts\install-host.ps1
```

### 2. Provision & Control macOS with `darwinite`

In **`darwinite-gui.exe`**, click **Download & Install macOS Runtime** (runs `[1/3] QEMU`, `[2/3] OpenCore + Lilu/VirtualSMC UEFI`, `[3/3] Official Apple macOS Recovery`), select your **CPU Cores**, **RAM**, and **WHPX Acceleration**, and click **Start Runtime**. Or use the CLI:

```powershell
# 1. Provision QEMU + OpenCore + Apple macOS Recovery into %LOCALAPPDATA%\darwinite\runtime\
darwinite init

# 2. Boot QEMU (WHPX) + wsm-daemon + wsm-webdav and wait until darwinited responds
darwinite start

# 3. Gracefully stop QEMU, wsm-daemon, and WebDAV to free RAM when done
darwinite stop
```

### 3. Activate `darwinited` on macOS (First Time Only)

1. Download the **`darwinite-macos-universal`** bundle from [GitHub Releases](https://github.com/jojin1709/darwinite/releases/latest) (containing `darwinited`, `install-guest.command`, and `com.darwinite.guest.plist`) and extract it to a Windows folder (e.g., `C:\Users\<YourName>\Downloads\darwinite-macos-universal`).
2. Inside macOS **Finder**, navigate to the shared folder under `~/Windows/C/Users/<YourName>/Downloads/darwinite-macos-universal` and **double-click `install-guest.command`**.
   - Installs `darwinited` to `/usr/local/bin/darwinited`, installs `com.darwinite.guest.plist` into `~/Library/LaunchAgents/`, and starts the service via `launchctl bootstrap`.
3. Open **System Settings → Privacy & Security → Accessibility** and grant Accessibility permission to `/usr/local/bin/darwinited` so `darwinite menu` and `darwinite click-menu` work.

---

## CLI Reference

| Command | Description | Example |
| --- | --- | --- |
| `init` | Provision standalone QEMU + OpenCore + Apple macOS Recovery into `%LOCALAPPDATA%\darwinite\runtime\`, initialize IPC, and check `darwinited` | `darwinite init` |
| `start` | Boot standalone QEMU (WHPX) + `wsm-daemon` + `wsm-webdav` and poll `darwinited` | `darwinite start` |
| `stop` | Gracefully terminate running QEMU, `wsm-daemon`, and WebDAV processes to free RAM | `darwinite stop` |
| `status` | Inspect running VM/daemon processes (`sysinfo`), ping `darwinited`, and show active transport | `darwinite status` |
| `path` | Translate a Windows path (stripping `\\?\`) to `~/Windows/<Drive>/...` | `darwinite path C:\Users\Name\file.txt` |
| `run` | Launch a macOS application by name (`open -a`) | `darwinite run Safari` |
| `open` | Open a Windows file in its default macOS application | `darwinite open C:\Users\Name\doc.pdf` |
| `exec` | Run a shell command inside macOS via `/bin/zsh -c` | `darwinite exec "sw_vers && uname -a"` |
| `menu` | Display the active macOS application's top menu bar items | `darwinite menu` |
| `click-menu` | Trigger a menu bar item on the active macOS application | `darwinite click-menu File "New Window"` |
| `gpu` | Inspect Windows Vulkan GPU and macOS guest Metal capabilities | `darwinite gpu` |
| `update-wsm` | Check GitHub for the latest `WSM-Setup-*.exe` release (`--install` downloads & runs it) | `darwinite update-wsm --install` |

Global options: `--transport <auto|tcp|fs>` (`DARWINITE_TRANSPORT`), `--addr <HOST:PORT>` (`DARWINITE_ADDR`, default `127.0.0.1:49221`).

---

## Prebuilt Artifacts (GitHub Actions)

Every push and pull request runs [.github/workflows/build.yml](.github/workflows/build.yml) and uploads:

- **`darwinite-windows-x86_64`**: `darwinite-Setup.exe` (Inno Setup installer), `darwinite-gui.exe`, `darwinite.exe`, `wsm-daemon.exe`, and `darwinite-windows-x86_64.zip` built on `windows-latest`.
- **`darwinite-macos-universal`**: Ready-to-install bundle (`darwinited` universal binary for `x86_64` + `aarch64` via `lipo`, `install-guest.command`, and `com.darwinite.guest.plist`) built on `macos-latest`.

---

## Sponsors

<p align="center">
  <strong>darwinite</strong> is free for personal use (source-available). If it improved your WSM workflow or saved you time, please consider sponsoring development.<br>
  Your support helps cover testing hardware, code-signing, and new features.
</p>

<p align="center">
  <a href="https://github.com/sponsors/jojin1709"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-%E2%9D%A4-db61a2?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor on GitHub"></a>
  <a href="https://buymeacoffee.com/jojin1709"><img src="https://img.shields.io/badge/Buy_me_a_coffee-%E2%98%95-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" alt="Buy me a coffee"></a>
</p>

---

## License

**darwinite** is **source-available** under the **[darwinite Source-Available License v1.0](LICENSE)** (*All Rights Reserved — You may download and run it for personal use only. Copying, reusing, modifying, or redistributing the code is strictly prohibited and may result in DMCA takedowns, platform bans, and legal action.*).

- [LICENSE](LICENSE) · [TERMS.md](TERMS.md) · [PRIVACY.md](PRIVACY.md) · [SECURITY.md](SECURITY.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) · [CHANGELOG.md](CHANGELOG.md)

<p align="center">
  <sub>Developed by <strong>JOJIN JOHN</strong> · <a href="mailto:jojinn1709@gmail.com">jojinn1709@gmail.com</a> · <a href="https://www.linkedin.com/in/jojin-john/">LinkedIn</a></sub>
</p>
