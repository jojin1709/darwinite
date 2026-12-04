mod ipc;
mod path;
mod updater;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use darwinite_proto::{GuestCommand, GuestResponse, DEFAULT_HOST_ADDR};
use ipc::{send_command, TransportMode, TransportUsed};
use path::translate_win_to_mac_path;
use std::io::{self, Write};
use sysinfo::{ProcessRefreshKind, RefreshKind, System};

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
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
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
    }
}

fn cmd_status(addr: &str, transport: TransportMode) -> Result<()> {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
    );
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let mut matches: Vec<_> = sys
        .processes()
        .iter()
        .filter(|(_, proc_info)| {
            let name = proc_info.name().to_string_lossy().to_ascii_lowercase();
            name.contains("wsm") || name.contains("qemu")
        })
        .map(|(pid, proc_info)| {
            let ram_mb = proc_info.memory() as f64 / (1024.0 * 1024.0);
            (
                pid.as_u32(),
                proc_info.name().to_string_lossy().into_owned(),
                ram_mb,
            )
        })
        .collect();

    matches.sort_by_key(|(pid, _, _)| *pid);

    println!("=== WSM Host Processes ===");
    if matches.is_empty() {
        println!("No running WSM or QEMU processes found.");
    } else {
        println!("{:<10} {:<32} {:>10}", "PID", "NAME", "RAM (MB)");
        for (pid, name, ram_mb) in matches {
            println!("{pid:<10} {name:<32} {ram_mb:>10.1}");
        }
    }

    println!();
    println!("=== macOS Guest Daemon ===");
    match send_command(addr, transport, &GuestCommand::Ping) {
        Ok((
            GuestResponse::Pong {
                macos_version,
                hostname,
            },
            used,
        )) => {
            println!("Status:    reachable");
            match used {
                TransportUsed::Tcp => println!("Transport: TCP ({addr})"),
                TransportUsed::Fs(dir) => println!("Transport: Shared Folder ({})", dir.display()),
            }
            println!("Hostname:  {hostname}");
            println!("macOS:     {macos_version}");
        }
        Ok((GuestResponse::Error { message }, _)) => {
            println!("Status:    error ({message})");
        }
        Ok((other, _)) => {
            println!("Status:    unexpected response ({other:?})");
        }
        Err(err) => {
            println!("Status:    unreachable ({err:#})");
        }
    }

    if let Some(latest_tag) = updater::check_for_update_notice() {
        println!();
        println!("Note: WSM {latest_tag} is available (run `darwinite update-wsm --install` to upgrade).");
    }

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
