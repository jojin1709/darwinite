# darwinite

A 100% pure-Rust Cargo workspace acting as a high-performance CLI and host-to-guest bridge for **WSM (Windows Subsystem for macOS)** (tested for WSM 0.2.4).

## Workspace Structure

- **`darwinite-proto`**: Shared newline-delimited JSON protocol (`GuestCommand` and `GuestResponse`).
- **`darwinite-host`**: Windows CLI binary (`darwinite`) using `clap` v4 and `sysinfo` to inspect WSM/QEMU processes, translate Windows paths, and control the macOS guest.
- **`darwinite-guest`**: Lightweight macOS guest daemon (`darwinited`) running both a TCP server (`0.0.0.0:49221`) and a zero-config shared-folder IPC watcher, executing commands and querying/clicking macOS menu bar items via native `osascript`.
- **`scripts/`**: One-click installers for Windows ([install-host.ps1](scripts/install-host.ps1)) and macOS ([install-guest.command](scripts/install-guest.command)).

## Dual-Transport IPC (`auto` = TCP + Shared Folder Fallback)

`darwinite` works out-of-the-box with WSM without requiring manual TCP port forwarding:

- **`auto` (default)**: Attempts TCP (`127.0.0.1:49221`) with a `300ms` connect timeout. If TCP is unreachable or times out, it automatically falls back to shared-folder file-drop IPC:
  - **Host (`darwinite`)** writes `req_<id>.json` to `%USERPROFILE%\.darwinite\ipc\inbox\` and polls `%USERPROFILE%\.darwinite\ipc\outbox\res_<id>.json` (10s timeout, cleaning up processed files).
  - **Guest (`darwinited`)** watches `~/Windows/C/Users/*/.darwinite/ipc/inbox/` in a background thread, executes the same `GuestCommand` handler, and writes `res_<id>.json` to the matching `outbox/` directory.
- **`--transport <auto|tcp|fs>`** (or `DARWINITE_TRANSPORT`): Explicitly force `tcp` or `fs` when needed.

## WSM 0.2.4 Quick Setup

### 1. Install `darwinite` on Windows (Host)

Run the one-click PowerShell installer to build `darwinite.exe` in release mode, install it to `%USERPROFILE%\.darwinite\bin\darwinite.exe`, and add it to your User `PATH`:

```powershell
.\scripts\install-host.ps1
```

Or download `darwinite.exe` from the **`darwinite-windows-x86_64`** GitHub Actions artifact.

### 2. Install `darwinited` on macOS (Guest)

1. Download the **`darwinite-macos-universal`** bundle from GitHub Actions (containing `darwinited`, `install-guest.command`, and `com.darwinite.guest.plist`) and extract it to a Windows folder (e.g. `C:\Users\<YourName>\Downloads\darwinite-macos-universal`).
2. Inside WSM 0.2.4, open **System Apps → Finder**, navigate to `~/Windows/C/Users/<YourName>/Downloads/darwinite-macos-universal`, and **double-click `install-guest.command`**.
   - This installs `darwinited` to `/usr/local/bin/darwinited`, installs `com.darwinite.guest.plist` into `~/Library/LaunchAgents/`, and immediately starts the daemon via `launchctl bootstrap`.
3. Open **System Apps → System Settings → Privacy & Security → Accessibility** and grant Accessibility permission to `/usr/local/bin/darwinited` so `darwinite menu` and `darwinite click-menu` can inspect and click macOS menu bar items.

## Prebuilt Artifacts (GitHub Actions)

Every push and pull request runs [.github/workflows/build.yml](.github/workflows/build.yml) and uploads:

- **`darwinite-windows-x86_64`**: `darwinite.exe` built on `windows-latest`.
- **`darwinite-macos-universal`**: Ready-to-install bundle (`darwinited` universal binary for `x86_64` + `aarch64`, `install-guest.command`, and `com.darwinite.guest.plist`) built on `macos-latest`.

## Usage (`darwinite` on Windows)

```powershell
# Check WSM/QEMU host processes, ping darwinited, and report active transport
darwinite status

# Force shared-folder IPC or TCP explicitly
darwinite --transport fs status
darwinite --transport tcp status

# Translate a Windows path to WSM's macOS shared path
darwinite path C:\Users\Name\file.txt
# -> ~/Windows/C/Users/Name/file.txt

# Launch a macOS application
darwinite run Safari

# Open a Windows file in its default macOS application
darwinite open C:\Users\Name\document.pdf

# Run a shell command inside macOS (/bin/zsh -c)
darwinite exec "sw_vers && uname -a"

# Inspect the active macOS app's top menu bar
darwinite menu

# Click a menu bar item on the active macOS app
darwinite click-menu File "New Window"

# Check GitHub for a newer WSM release
darwinite update-wsm

# Download WSM-Setup-*.exe to Downloads and launch the installer
darwinite update-wsm --install
```

You can override the target guest address (`127.0.0.1:49221`) with `--addr` or `DARWINITE_ADDR`, and the guest bind address (`0.0.0.0:49221`) with `--bind` or `DARWINITE_BIND`.

## Developer

- **JOJIN JOHN**
