use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use darwinite_host::ipc::{send_command, TransportMode};
use darwinite_host::path::translate_win_to_mac_path;
use darwinite_host::wsm::{self, GuestStatus};
use darwinite_host::{gpu, updater};
use darwinite_proto::{GuestCommand, GuestResponse, DEFAULT_HOST_ADDR};
use std::io::{self, Write};

/// High-performance CLI and host-to-guest bridge for WSM (Windows Subsystem for macOS).
#[derive(Debug, Parser)]
#[command(name = "darwinite", version, about)]
struct Cli {
    /// TCP address of the `darwinited` daemon inside the macOS guest.
    #[arg(long, env = "DARWINITE_ADDR", default_value = DEFAULT_HOST_ADDR, global = true)]
    addr: String,

    /// Transport mode for communicating with `darwinited`.
    #[arg(long, value_enum, env = "DARWINITE_TRANSPORT", default_value_t = TransportMode::Auto, global = true)]
    transport: TransportMode,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Bootstrap WSM (installs if missing), initialize IPC folders, and verify guest connectivity.
    Init,
    /// Launch WSM in the background and wait until `darwinited` responds.
    Start,
    /// Gracefully terminate running WSM/QEMU processes to free RAM.
    Stop,
    /// Inspect WSM/QEMU Windows processes and check `darwinited` connectivity.
    Status,
    /// Translate a Windows path into WSM's macOS shared path (`~/Windows/<Drive>/...`).
    Path {
        /// Windows path to translate (e.g. `C:\Users\Name\file.txt`).
        win_path: String,
    },
    /// Launch a macOS application by name (`open -a`).
    Run {
        /// Application name (e.g. `Safari`, `TextEdit`, `Terminal`).
        app_name: String,
    },
    /// Open a Windows file in its default macOS application.
    Open {
        /// Windows path to open on the macOS guest.
        win_path: String,
    },
    /// Execute a shell command inside the macOS guest via `/bin/zsh -c`.
    Exec {
        /// Command string to execute inside macOS.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Fetch and display the active macOS application's top menu bar items.
    Menu,
    /// Trigger a menu bar item on the active macOS application.
    ClickMenu {
        /// Top-level menu name (e.g. `File`).
        menu: String,
        /// Menu item name (e.g. `New Window`).
        item: String,
    },
    /// Check GitHub for the latest WSM release and optionally download & install it.
    UpdateWsm {
        /// Download the `WSM-Setup-*.exe` installer to Downloads and launch it.
        #[arg(long)]
        install: bool,
    },
    /// Inspect Windows Vulkan GPU and macOS guest Metal status.
    Gpu,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init => wsm::cmd_init(&cli.addr, cli.transport),
        Commands::Start => wsm::cmd_start(&cli.addr, cli.transport),
        Commands::Stop => wsm::cmd_stop(),
        Commands::Status => cmd_status(&cli.addr, cli.transport),
        Commands::Path { win_path } => {
            let mac_path = translate_win_to_mac_path(&win_path)?;
            println!("{mac_path}");
            Ok(())
        }
        Commands::Run { app_name } => cmd_run(&cli.addr, cli.transport, app_name),
        Commands::Open { win_path } => cmd_open(&cli.addr, cli.transport, &win_path),
        Commands::Exec { command } => cmd_exec(&cli.addr, cli.transport, command.join(" ")),
        Commands::Menu => cmd_menu(&cli.addr, cli.transport),
        Commands::ClickMenu { menu, item } => cmd_click_menu(&cli.addr, cli.transport, menu, item),
        Commands::UpdateWsm { install } => updater::run_update_wsm(install),
        Commands::Gpu => cmd_gpu(&cli.addr, cli.transport),
    }
}

fn cmd_status(addr: &str, transport: TransportMode) -> Result<()> {
    let snap = wsm::get_status_snapshot(addr, transport);

    println!("=== WSM Host Processes ===");
    if snap.processes.is_empty() {
        println!("No running WSM or QEMU processes found.");
    } else {
        println!("{:<10} {:<32} {:>10}", "PID", "NAME", "RAM (MB)");
        for p in &snap.processes {
            println!("{:<10} {:<32} {:>10.1}", p.pid, p.name, p.ram_mb);
        }
    }

    println!();
    println!("=== macOS Guest Daemon ===");
    match snap.guest {
        GuestStatus::Online {
            macos_version,
            hostname,
            transport,
        } => {
            println!("Status:    reachable");
            println!("Transport: {transport}");
            println!("Hostname:  {hostname}");
            println!("macOS:     {macos_version}");
        }
        GuestStatus::Offline { reason } => {
            println!("Status:    unreachable ({reason})");
        }
    }

    if let Some(latest_tag) = updater::check_for_update_notice() {
        println!();
        println!("Note: WSM {latest_tag} is available (run `darwinite update-wsm --install` to upgrade).");
    }

    Ok(())
}

fn cmd_gpu(addr: &str, transport: TransportMode) -> Result<()> {
    let diag = gpu::collect_gpu_diagnostics(addr, transport);
    println!("Windows GPU / Vulkan: {}", diag.windows_gpu);
    println!("macOS Metal:          {}", diag.macos_metal);
    Ok(())
}

fn cmd_run(addr: &str, transport: TransportMode, name: String) -> Result<()> {
    let (resp, _) = send_command(addr, transport, &GuestCommand::OpenApp { name: name.clone() })?;
    match resp {
        GuestResponse::Ok { stdout, stderr } => {
            print_streams(&stdout, &stderr)?;
            println!("Launched macOS application: {name}");
            Ok(())
        }
        GuestResponse::Error { message } => bail!("failed to launch '{name}': {message}"),
        other => bail!("unexpected response from darwinited: {other:?}"),
    }
}

fn cmd_open(addr: &str, transport: TransportMode, win_path: &str) -> Result<()> {
    let mac_path = translate_win_to_mac_path(win_path)?;
    let (resp, _) = send_command(
        addr,
        transport,
        &GuestCommand::OpenPath {
            mac_path: mac_path.clone(),
        },
    )?;
    match resp {
        GuestResponse::Ok { stdout, stderr } => {
            print_streams(&stdout, &stderr)?;
            println!("Opened '{mac_path}' on macOS");
            Ok(())
        }
        GuestResponse::Error { message } => bail!("failed to open '{mac_path}': {message}"),
        other => bail!("unexpected response from darwinited: {other:?}"),
    }
}

fn cmd_exec(addr: &str, transport: TransportMode, command: String) -> Result<()> {
    let (resp, _) = send_command(addr, transport, &GuestCommand::RunShell { command })?;
    match resp {
        GuestResponse::Ok { stdout, stderr } => {
            print_streams(&stdout, &stderr)?;
            Ok(())
        }
        GuestResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected response from darwinited: {other:?}"),
    }
}

fn cmd_menu(addr: &str, transport: TransportMode) -> Result<()> {
    let (resp, _) = send_command(addr, transport, &GuestCommand::GetActiveMenuBar)?;
    match resp {
        GuestResponse::MenuBar { app_name, menus } => {
            println!("Active App: {app_name}");
            if menus.is_empty() {
                println!("Menus: (none)");
            } else {
                println!("Menus:");
                for menu in menus {
                    println!("  - {menu}");
                }
            }
            Ok(())
        }
        GuestResponse::Error { message } => bail!("failed to query active menu bar: {message}"),
        other => bail!("unexpected response from darwinited: {other:?}"),
    }
}

fn cmd_click_menu(addr: &str, transport: TransportMode, menu: String, item: String) -> Result<()> {
    let (resp, _) = send_command(
        addr,
        transport,
        &GuestCommand::TriggerMenuItem {
            menu: menu.clone(),
            item: item.clone(),
        },
    )?;
    match resp {
        GuestResponse::Ok { stdout, stderr } => {
            print_streams(&stdout, &stderr)?;
            println!("Triggered menu item '{menu} -> {item}'");
            Ok(())
        }
        GuestResponse::Error { message } => {
            bail!("failed to trigger '{menu} -> {item}': {message}")
        }
        other => bail!("unexpected response from darwinited: {other:?}"),
    }
}

fn print_streams(stdout: &str, stderr: &str) -> Result<()> {
    if !stdout.is_empty() {
        let mut out = io::stdout().lock();
        out.write_all(stdout.as_bytes())?;
        if !stdout.ends_with('\n') {
            out.write_all(b"\n")?;
        }
        out.flush()?;
    }
    if !stderr.is_empty() {
        let mut err = io::stderr().lock();
        err.write_all(stderr.as_bytes())?;
        if !stderr.ends_with('\n') {
            err.write_all(b"\n")?;
        }
        err.flush()?;
    }
    Ok(())
}
