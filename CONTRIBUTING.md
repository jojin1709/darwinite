# Contributing to darwinite

Thank you for your interest in **darwinite**!

## Important License Notice

**darwinite** is **source-available** under the [darwinite Source-Available License v1.0](LICENSE) (**All Rights Reserved**).  
By submitting a pull request or issue, you agree that any accepted contributions become part of the repository under its existing license terms, and that you may not copy, reuse, or redistribute the codebase outside this project.

## How to Contribute

- **Bug Reports & Feature Requests**: Open an issue on [GitHub Issues](https://github.com/jojin1709/darwinite/issues) with your Windows version, WSM version, and steps to reproduce.
- **Pull Requests**:
  1. Keep changes focused and pure-Rust (no Tauri, Electron, WebView2, or JS/HTML).
  2. Run `cargo +stable-x86_64-pc-windows-gnu test --workspace` and ensure all tests pass with zero warnings.
  3. Open a pull request against `main` describing what changed and why.
