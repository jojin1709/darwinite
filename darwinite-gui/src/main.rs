#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use darwinite_host::gpu::{self, GpuDiagnostics};
use darwinite_host::ipc::{send_command, TransportMode};
use darwinite_host::path::translate_win_to_mac_path;
use darwinite_host::updater::{self, DarwiniteRelease};
use darwinite_host::wsm::{self, GuestStatus, StatusSnapshot, VmHardwareConfig, WsmSecurityStatus};
use darwinite_proto::{GuestCommand, GuestResponse, DEFAULT_HOST_ADDR};
use eframe::egui;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const ICON_PNG_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/darwinite.png"));

const QUICK_APPS: &[(&str, &str)] = &[
    ("Safari", "Safari"),
    ("Finder", "Finder"),
    (">_ Terminal", "Terminal"),
    ("System Settings", "System Settings"),
    ("Notes", "Notes"),
    ("App Store", "App Store"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveTask {
    Init,
    Start,
    Stop,
    LockDownIpc,
    CheckGpu,
    UpdateWsm,
    DownloadWsm,
    UpdateDarwinite,
    LaunchApp(String),
    OpenFile,
    RefreshMenus,
    TriggerMenu,
}

impl ActiveTask {
    fn label(&self) -> String {
        match self {
            Self::Init => "Initializing WSM...".to_string(),
            Self::Start => "Starting WSM runtime...".to_string(),
            Self::Stop => "Stopping WSM...".to_string(),
            Self::LockDownIpc => "Locking down IPC permissions...".to_string(),
            Self::CheckGpu => "Checking GPU...".to_string(),
            Self::UpdateWsm => "Checking WSM updates...".to_string(),
            Self::DownloadWsm => "Downloading WSM runtime...".to_string(),
            Self::UpdateDarwinite => "Downloading Darwinite update...".to_string(),
            Self::LaunchApp(app) => format!("Launching {app}..."),
            Self::OpenFile => "Opening file on macOS...".to_string(),
            Self::RefreshMenus => "Refreshing menus...".to_string(),
            Self::TriggerMenu => "Triggering menu...".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
struct LogEntry {
    level: LogLevel,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoModal {
    Credits,
    Privacy,
    Terms,
    Security,
}

enum AppEvent {
    StatusUpdated(StatusSnapshot),
    SecurityUpdated(WsmSecurityStatus),
    DiskProgressUpdated(Option<(u64, u64, f32)>),
    DarwiniteUpdateAvailable(Option<DarwiniteRelease>),
    DownloadProgress {
        gen_id: u64,
        stage: String,
        downloaded: u64,
        total: Option<u64>,
        percent: f32,
    },
    DownloadFinished {
        gen_id: u64,
    },
    Log {
        gen_id: u64,
        level: LogLevel,
        text: String,
    },
    GpuUpdated {
        gen_id: u64,
        diag: GpuDiagnostics,
    },
    MenuBarUpdated {
        gen_id: u64,
        app_name: String,
        menus: Vec<String>,
    },
    TaskFinished {
        gen_id: u64,
    },
}

struct DarwiniteApp {
    addr: String,
    transport: TransportMode,
    status: Option<StatusSnapshot>,
    security_status: Option<WsmSecurityStatus>,
    status_in_flight: bool,
    last_refresh: Instant,

    active_task: Option<ActiveTask>,
    task_generation: u64,

    download_active: bool,
    download_stage: String,
    download_progress: Option<(u64, Option<u64>, f32)>,
    download_cancel: Arc<AtomicBool>,
    macos_disk_progress: Option<(u64, u64, f32)>,
    vm_hw: VmHardwareConfig,

    custom_app: String,
    active_app_name: String,
    active_menus: Vec<String>,
    menu_input: String,
    menu_item_input: String,

    gpu_diag: Option<GpuDiagnostics>,
    logs: Vec<LogEntry>,
    available_update: Option<DarwiniteRelease>,
    open_modal: Option<InfoModal>,

    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
}

impl DarwiniteApp {
    fn new(cc: &eframe::CreationContext<'_>, auto_init: bool) -> Self {
        configure_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            addr: DEFAULT_HOST_ADDR.to_string(),
            transport: TransportMode::Auto,
            status: None,
            security_status: None,
            status_in_flight: false,
            last_refresh: Instant::now() - AUTO_REFRESH_INTERVAL,
            active_task: None,
            task_generation: 0,
            download_active: false,
            download_stage: String::new(),
            download_progress: None,
            download_cancel: Arc::new(AtomicBool::new(false)),
            macos_disk_progress: wsm::get_macos_runtime_progress(),
            vm_hw: VmHardwareConfig::load_or_default(),
            custom_app: String::new(),
            active_app_name: String::new(),
            active_menus: Vec::new(),
            menu_input: String::new(),
            menu_item_input: String::new(),
            gpu_diag: None,
            logs: vec![LogEntry {
                level: LogLevel::Info,
                text: format!("Darwinite GUI v{} ready.", env!("CARGO_PKG_VERSION")),
            }],
            available_update: None,
            open_modal: None,
            tx,
            rx,
        };
        app.trigger_status_refresh(&cc.egui_ctx);
        app.trigger_darwinite_update_check(&cc.egui_ctx);
        if auto_init {
            app.push_log(
                LogLevel::Info,
                "Auto-init requested: starting macOS Runtime Engine download...",
            );
            app.start_wsm_download(&cc.egui_ctx);
        }
        app
    }

    fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        self.logs.push(LogEntry {
            level,
            text: text.into(),
        });
        if self.logs.len() > 300 {
            let excess = self.logs.len() - 300;
            self.logs.drain(0..excess);
        }
    }

    fn trigger_status_refresh(&mut self, ctx: &egui::Context) {
        if self.status_in_flight {
            return;
        }
        self.status_in_flight = true;
        self.last_refresh = Instant::now();
        let tx = self.tx.clone();
        let addr = self.addr.clone();
        let transport = self.transport;
        let ctx = ctx.clone();

        thread::spawn(move || {
            let snap = wsm::get_status_snapshot(&addr, transport);
            let sec = wsm::check_wsm_api_exposure();
            let disk = wsm::get_macos_runtime_progress();
            let _ = tx.send(AppEvent::StatusUpdated(snap));
            let _ = tx.send(AppEvent::SecurityUpdated(sec));
            let _ = tx.send(AppEvent::DiskProgressUpdated(disk));
            ctx.request_repaint();
        });
    }

    fn trigger_darwinite_update_check(&self, ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let rel = updater::check_darwinite_update();
            let _ = tx.send(AppEvent::DarwiniteUpdateAvailable(rel));
            ctx.request_repaint();
        });
    }

    fn start_darwinite_self_update(&mut self, ctx: &egui::Context, rel: DarwiniteRelease) {
        if self.download_active {
            return;
        }
        self.download_active = true;
        self.download_progress = Some((0, None, 0.0));
        self.download_cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = self.download_cancel.clone();
        let ctx_ui = ctx.clone();
        let tag = rel.tag_name.clone();

        self.spawn_task(
            ctx,
            ActiveTask::UpdateDarwinite,
            &format!("Downloading Darwinite {tag} installer..."),
            move |gen_id, tx| {
                let mut last_ui_tick = Instant::now() - Duration::from_millis(100);
                let result = updater::download_darwinite_setup_with_progress(
                    &rel,
                    &cancel_flag,
                    |downloaded, total, percent| {
                        if last_ui_tick.elapsed() >= Duration::from_millis(40) || percent >= 100.0 {
                            last_ui_tick = Instant::now();
                            let _ = tx.send(AppEvent::DownloadProgress {
                                gen_id,
                                stage: "Darwinite Update".to_string(),
                                downloaded,
                                total,
                                percent,
                            });
                            ctx_ui.request_repaint();
                        }
                    },
                );

                match result {
                    Ok(installer_path) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Success,
                            text: format!(
                                "Darwinite {tag} downloaded -> {}. Launching installer...",
                                installer_path.display()
                            ),
                        });
                        if let Err(err) = Command::new(&installer_path).spawn() {
                            let _ = tx.send(AppEvent::Log {
                                gen_id,
                                level: LogLevel::Error,
                                text: format!("Failed to launch installer: {err}"),
                            });
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Error,
                            text: format!("Darwinite update failed: {err:#}"),
                        });
                    }
                }
                let _ = tx.send(AppEvent::DownloadFinished { gen_id });
            },
        );
    }

    fn start_wsm_download(&mut self, ctx: &egui::Context) {
        if self.download_active {
            return;
        }
        self.download_active = true;
        self.download_stage = "[1/3] QEMU Engine".to_string();
        self.download_progress = Some((0, None, 0.0));
        self.download_cancel = Arc::new(AtomicBool::new(false));
        let cancel_flag = self.download_cancel.clone();
        let ctx_ui = ctx.clone();

        self.spawn_task(
            ctx,
            ActiveTask::DownloadWsm,
            "Provisioning standalone QEMU + OpenCore + Apple macOS Recovery...",
            move |gen_id, tx| {
                let mut last_ui_tick = Instant::now() - Duration::from_millis(100);
                let mut last_logged_stage = String::new();
                let result = wsm::provision_native_runtime(&cancel_flag, |prog| {
                    let stage_label = format!("[{}/{}] {}", prog.step, prog.total_steps, prog.stage);
                    if stage_label != last_logged_stage {
                        last_logged_stage = stage_label.clone();
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Info,
                            text: prog.message.clone(),
                        });
                    }
                    if last_ui_tick.elapsed() >= Duration::from_millis(40) || prog.percent >= 100.0 {
                        last_ui_tick = Instant::now();
                        let _ = tx.send(AppEvent::DownloadProgress {
                            gen_id,
                            stage: stage_label,
                            downloaded: prog.downloaded,
                            total: prog.total,
                            percent: prog.percent,
                        });
                        ctx_ui.request_repaint();
                    }
                });

                match result {
                    Ok(paths) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Success,
                            text: format!(
                                "Native macOS runtime provisioned at {}. Click 'Start Runtime' to boot!",
                                paths.root.display()
                            ),
                        });
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        let level = if msg.contains("cancelled") {
                            LogLevel::Warn
                        } else {
                            LogLevel::Error
                        };
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level,
                            text: format!("Runtime provisioning stopped: {msg}"),
                        });
                    }
                }

                let _ = tx.send(AppEvent::DownloadFinished { gen_id });
            },
        );
    }

    fn spawn_task<F>(&mut self, ctx: &egui::Context, task: ActiveTask, start_log: &str, f: F)
    where
        F: FnOnce(u64, &Sender<AppEvent>) + Send + 'static,
    {
        self.task_generation = self.task_generation.wrapping_add(1);
        let gen_id = self.task_generation;
        self.active_task = Some(task);
        self.push_log(LogLevel::Info, format!("> {start_log}"));
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        thread::spawn(move || {
            f(gen_id, &tx);
            let _ = tx.send(AppEvent::TaskFinished { gen_id });
            ctx.request_repaint();
        });
    }

    fn cancel_active_task(&mut self) {
        self.download_cancel.store(true, Ordering::Relaxed);
        self.download_active = false;
        self.download_progress = None;
        if let Some(task) = self.active_task.take() {
            self.task_generation = self.task_generation.wrapping_add(1);
            self.push_log(
                LogLevel::Warn,
                format!("Cancelled / reset UI state for: {}", task.label()),
            );
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::StatusUpdated(snap) => {
                    self.status = Some(snap);
                    self.status_in_flight = false;
                }
                AppEvent::SecurityUpdated(sec) => {
                    self.security_status = Some(sec);
                }
                AppEvent::DiskProgressUpdated(disk) => {
                    self.macos_disk_progress = disk;
                }
                AppEvent::DarwiniteUpdateAvailable(rel) => {
                    if let Some(r) = &rel {
                        self.push_log(
                            LogLevel::Warn,
                            format!(
                                "New Darwinite release {} is available (current: v{}).",
                                r.tag_name,
                                env!("CARGO_PKG_VERSION")
                            ),
                        );
                    }
                    self.available_update = rel;
                }
                AppEvent::DownloadProgress {
                    gen_id,
                    stage,
                    downloaded,
                    total,
                    percent,
                } => {
                    if gen_id == self.task_generation {
                        self.download_stage = stage;
                        self.download_progress = Some((downloaded, total, percent));
                    }
                }
                AppEvent::DownloadFinished { gen_id } => {
                    if gen_id == self.task_generation {
                        self.download_active = false;
                    }
                }
                AppEvent::Log {
                    gen_id,
                    level,
                    text,
                } => {
                    if gen_id == 0 || gen_id == self.task_generation {
                        self.push_log(level, text);
                    }
                }
                AppEvent::GpuUpdated { gen_id, diag } => {
                    if gen_id == self.task_generation {
                        self.gpu_diag = Some(diag);
                    }
                }
                AppEvent::MenuBarUpdated {
                    gen_id,
                    app_name,
                    menus,
                } => {
                    if gen_id == self.task_generation {
                        self.active_app_name = app_name;
                        self.active_menus = menus;
                    }
                }
                AppEvent::TaskFinished { gen_id } => {
                    if gen_id == self.task_generation {
                        self.active_task = None;
                    }
                }
            }
        }
    }

    fn launch_app(&mut self, ctx: &egui::Context, app_name: String) {
        let addr = self.addr.clone();
        let transport = self.transport;
        let name_for_log = app_name.clone();
        self.spawn_task(
            ctx,
            ActiveTask::LaunchApp(app_name.clone()),
            &format!("Launching {name_for_log}..."),
            move |gen_id, tx| {
                match send_command(&addr, transport, &GuestCommand::OpenApp { name: app_name }) {
                    Ok((GuestResponse::Ok { .. }, _)) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Success,
                            text: format!("Launched macOS app: {name_for_log}"),
                        });
                    }
                    Ok((GuestResponse::Error { message }, _)) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Error,
                            text: format!("Error launching {name_for_log}: {message}"),
                        });
                    }
                    Ok((other, _)) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Warn,
                            text: format!("Unexpected response: {other:?}"),
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(AppEvent::Log {
                            gen_id,
                            level: LogLevel::Error,
                            text: format!("Failed to launch {name_for_log}: {err:#}"),
                        });
                    }
                }
            },
        );
    }

    fn open_guest_installer_folder(&mut self) {
        let home = env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from);
        let Some(home_dir) = home else {
            self.push_log(LogLevel::Error, "Could not resolve %USERPROFILE% directory.");
            return;
        };

        let downloads = home_dir.join("Downloads");
        let bundle = downloads.join("darwinite-macos-universal");
        let target_dir = if bundle.is_dir() { bundle } else { downloads };

        match Command::new("explorer").arg(&target_dir).spawn() {
            Ok(_) => self.push_log(
                LogLevel::Success,
                format!("Opened Explorer at: {}", target_dir.display()),
            ),
            Err(err) => self.push_log(
                LogLevel::Error,
                format!("Failed to open Explorer ({}): {err}", target_dir.display()),
            ),
        }
    }
}

impl eframe::App for DarwiniteApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.download_cancel.store(true, Ordering::Relaxed);
        let _ = wsm::stop_wsm();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.download_cancel.store(true, Ordering::Relaxed);
            let _ = wsm::stop_wsm();
        }
        self.drain_events();

        if self.last_refresh.elapsed() >= AUTO_REFRESH_INTERVAL {
            self.trigger_status_refresh(ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(400));

        // Top Header Bar
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(egui::RichText::new("darwinite").strong());
                pill_badge(
                    ui,
                    concat!("v", env!("CARGO_PKG_VERSION")),
                    egui::Color32::from_rgb(38, 84, 124),
                );
                ui.label(egui::RichText::new("Pure-Rust macOS Control Center").weak());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.trigger_status_refresh(ctx);
                        self.trigger_darwinite_update_check(ctx);
                    }
                    egui::ComboBox::from_id_salt("transport_select")
                        .selected_text(match self.transport {
                            TransportMode::Auto => "Transport: Auto",
                            TransportMode::Tcp => "Transport: TCP",
                            TransportMode::Fs => "Transport: Shared Folder",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.transport,
                                TransportMode::Auto,
                                "Auto (TCP + FS)",
                            );
                            ui.selectable_value(&mut self.transport, TransportMode::Tcp, "TCP Only");
                            ui.selectable_value(
                                &mut self.transport,
                                TransportMode::Fs,
                                "Shared Folder Only",
                            );
                        });

                    if let Some(task) = &self.active_task {
                        let label = task.label();
                        if ui.button("Cancel / Reset").clicked() {
                            self.cancel_active_task();
                        }
                        ui.label(egui::RichText::new(label).color(egui::Color32::from_rgb(250, 204, 21)));
                        ui.spinner();
                    }
                });
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(snap) = &self.status {
                    if snap.processes.is_empty() {
                        pill_badge(ui, "WSM Runtime: Stopped", egui::Color32::from_rgb(165, 62, 62));
                    } else {
                        let first = &snap.processes[0];
                        pill_badge(
                            ui,
                            &format!(
                                "WSM Runtime: Running (PID {}, {:.0} MB)",
                                first.pid, snap.total_ram_mb
                            ),
                            egui::Color32::from_rgb(36, 130, 82),
                        );
                    }

                    match &snap.guest {
                        GuestStatus::Online {
                            macos_version,
                            hostname,
                            transport,
                        } => {
                            pill_badge(
                                ui,
                                &format!("macOS Guest: Connected ({macos_version} · {hostname})"),
                                egui::Color32::from_rgb(36, 130, 82),
                            );
                            ui.label(egui::RichText::new(format!("via {transport}")).small().weak());
                        }
                        GuestStatus::Offline { .. } => {
                            pill_badge(
                                ui,
                                "macOS Guest: Offline",
                                egui::Color32::from_rgb(166, 108, 34),
                            );
                        }
                    }
                } else {
                    pill_badge(ui, "Checking status...", egui::Color32::from_rgb(76, 86, 104));
                }
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("footer").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Developed by JOJIN JOHN").small().strong());
                ui.separator();
                ui.hyperlink_to(
                    egui::RichText::new("GitHub").small(),
                    "https://github.com/jojin1709/darwinite",
                );
                ui.hyperlink_to(
                    egui::RichText::new("LinkedIn").small(),
                    "https://www.linkedin.com/in/jojin-john/",
                );
                ui.hyperlink_to(
                    egui::RichText::new("Sponsor").small(),
                    "https://github.com/sponsors/jojin1709",
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Security").clicked() {
                        self.open_modal = Some(InfoModal::Security);
                    }
                    if ui.small_button("Terms").clicked() {
                        self.open_modal = Some(InfoModal::Terms);
                    }
                    if ui.small_button("Privacy").clicked() {
                        self.open_modal = Some(InfoModal::Privacy);
                    }
                    if ui.small_button("Credits & Thanks").clicked() {
                        self.open_modal = Some(InfoModal::Credits);
                    }
                });
            });
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            // 0a. Darwinite App Self-Update Banner
            if let Some(rel) = self.available_update.clone() {
                let banner_width = ui.available_width();
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(20, 48, 74))
                    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(56, 189, 248)))
                    .rounding(8.0)
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.set_min_width((banner_width - 20.0).max(120.0));
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "New Darwinite Update Available: {} (installed: v{})",
                                    rel.tag_name,
                                    env!("CARGO_PKG_VERSION")
                                ))
                                .color(egui::Color32::from_rgb(186, 230, 253))
                                .strong(),
                            );
                            if ui
                                .add_enabled(!self.download_active, egui::Button::new("Download & Update"))
                                .clicked()
                            {
                                self.start_darwinite_self_update(ctx, rel.clone());
                            }
                            ui.hyperlink_to("View Release", &rel.release_url);
                        });
                    });
                ui.add_space(6.0);
            }

            // 0b. WSM Security Shield Banner
            if let Some(sec) = self.security_status.clone() {
                if sec.hardened_daemon_running {
                    let banner_width = ui.available_width();
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(20, 48, 36))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(34, 197, 94)))
                        .rounding(8.0)
                        .inner_margin(12.0)
                        .show(ui, |ui| {
                            ui.set_min_width((banner_width - 24.0).max(120.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "[OK] WSM Security Shield: Hardened Rust Engine Active (Zero CORS / Token-Locked)",
                                    )
                                    .color(egui::Color32::from_rgb(187, 247, 208))
                                    .strong(),
                                );
                                let token_label = if sec.ipc_token_present {
                                    "IPC Token: Present"
                                } else {
                                    "IPC Token: Missing"
                                };
                                ui.label(
                                    egui::RichText::new(token_label)
                                        .small()
                                        .color(egui::Color32::from_rgb(167, 243, 208)),
                                );
                            });
                        });
                    ui.add_space(6.0);
                } else if sec.wsmd_port_exposed || sec.wsmd_running {
                    let banner_width = ui.available_width();
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(56, 28, 28))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(220, 68, 68)))
                        .rounding(8.0)
                        .inner_margin(12.0)
                        .show(ui, |ui| {
                            ui.set_min_width((banner_width - 24.0).max(120.0));
                            ui.label(
                                egui::RichText::new(
                                    "[!] WSM Security Shield: wsmd.exe (127.0.0.1:17421) is active",
                                )
                                .color(egui::Color32::from_rgb(254, 202, 202))
                                .strong(),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Unauthenticated local APIs in WSM <= 0.2.4 are vulnerable to browser drive-by requests. Stop WSM when idle and lock down darwinite IPC permissions.",
                                )
                                .small()
                                .color(egui::Color32::from_rgb(252, 165, 165)),
                            );
                            ui.horizontal_wrapped(|ui| {
                                let is_stop = self.active_task == Some(ActiveTask::Stop);
                                if ui
                                    .add_enabled(!is_stop, egui::Button::new("Stop WSM When Idle"))
                                    .clicked()
                                {
                                    self.spawn_task(
                                        ctx,
                                        ActiveTask::Stop,
                                        "Stopping WSM/QEMU processes...",
                                        move |gen_id, tx| match wsm::cmd_stop() {
                                            Ok(()) => {
                                                let _ = tx.send(AppEvent::Log {
                                                    gen_id,
                                                    level: LogLevel::Success,
                                                    text: "WSM processes stopped.".to_string(),
                                                });
                                            }
                                            Err(err) => {
                                                let _ = tx.send(AppEvent::Log {
                                                    gen_id,
                                                    level: LogLevel::Error,
                                                    text: format!("Stop failed: {err:#}"),
                                                });
                                            }
                                        },
                                    );
                                }

                                let is_lock = self.active_task == Some(ActiveTask::LockDownIpc);
                                if ui
                                    .add_enabled(!is_lock, egui::Button::new("Lock Down IPC Permissions"))
                                    .clicked()
                                {
                                    self.spawn_task(
                                        ctx,
                                        ActiveTask::LockDownIpc,
                                        "Locking down darwinite IPC token & NTFS permissions...",
                                        move |gen_id, tx| match wsm::lock_down_ipc_permissions() {
                                            Ok(msg) => {
                                                let _ = tx.send(AppEvent::Log {
                                                    gen_id,
                                                    level: LogLevel::Success,
                                                    text: msg,
                                                });
                                            }
                                            Err(err) => {
                                                let _ = tx.send(AppEvent::Log {
                                                    gen_id,
                                                    level: LogLevel::Error,
                                                    text: format!("IPC lockdown failed: {err:#}"),
                                                });
                                            }
                                        },
                                    );
                                }

                                let fw_label = match sec.firewall_blocking_browser {
                                    Some(true) => "Firewall Rule: Active",
                                    Some(false) => "Firewall Rule: Not Set",
                                    None => "Firewall Rule: Unknown",
                                };
                                let token_label = if sec.ipc_token_present {
                                    "IPC Token: Present"
                                } else {
                                    "IPC Token: Missing"
                                };
                                ui.label(
                                    egui::RichText::new(format!("{token_label}  |  {fw_label}"))
                                        .small()
                                        .color(egui::Color32::from_rgb(245, 210, 210)),
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            }

            // 1. Runtime Controls Card
            card_frame(ui, |ui| {
                ui.label(egui::RichText::new("Runtime Controls").strong());
                ui.horizontal_wrapped(|ui| {
                    let is_init = self.active_task == Some(ActiveTask::Init);
                    if ui
                        .add_enabled(!is_init, egui::Button::new("Init / Setup WSM"))
                        .clicked()
                    {
                        let addr = self.addr.clone();
                        let transport = self.transport;
                        self.spawn_task(ctx, ActiveTask::Init, "Running darwinite init...", move |gen_id, tx| {
                            match wsm::cmd_init(&addr, transport) {
                                Ok(()) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Success,
                                        text: "WSM init completed.".to_string(),
                                    });
                                }
                                Err(err) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Error,
                                        text: format!("Init failed: {err:#}"),
                                    });
                                }
                            }
                        });
                    }

                    let is_start = self.active_task == Some(ActiveTask::Start);
                    if ui
                        .add_enabled(!is_start, egui::Button::new("Start Runtime"))
                        .clicked()
                    {
                        let addr = self.addr.clone();
                        let transport = self.transport;
                        self.spawn_task(ctx, ActiveTask::Start, "Starting WSM runtime...", move |gen_id, tx| {
                            match wsm::start_wsm(&addr, transport) {
                                Ok(msg) => {
                                    let level = if msg.contains("connected") {
                                        LogLevel::Success
                                    } else {
                                        LogLevel::Warn
                                    };
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level,
                                        text: msg,
                                    });
                                }
                                Err(err) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Error,
                                        text: format!("Start failed: {err:#}"),
                                    });
                                }
                            }
                        });
                    }

                    let is_stop = self.active_task == Some(ActiveTask::Stop);
                    if ui
                        .add_enabled(!is_stop, egui::Button::new("Stop Runtime"))
                        .clicked()
                    {
                        self.spawn_task(ctx, ActiveTask::Stop, "Stopping WSM/QEMU processes...", move |gen_id, tx| {
                            match wsm::cmd_stop() {
                                Ok(()) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Success,
                                        text: "Stop command completed.".to_string(),
                                    });
                                }
                                Err(err) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Error,
                                        text: format!("Stop failed: {err:#}"),
                                    });
                                }
                            }
                        });
                    }

                    let is_gpu = self.active_task == Some(ActiveTask::CheckGpu);
                    if ui
                        .add_enabled(!is_gpu, egui::Button::new("Check GPU"))
                        .clicked()
                    {
                        let addr = self.addr.clone();
                        let transport = self.transport;
                        self.spawn_task(
                            ctx,
                            ActiveTask::CheckGpu,
                            "Checking Windows Vulkan & macOS Metal...",
                            move |gen_id, tx| {
                                let diag = gpu::collect_gpu_diagnostics(&addr, transport);
                                let _ = tx.send(AppEvent::Log {
                                    gen_id,
                                    level: LogLevel::Success,
                                    text: format!(
                                        "GPU Check -> Windows: {} | macOS: {}",
                                        diag.windows_gpu, diag.macos_metal
                                    ),
                                });
                                let _ = tx.send(AppEvent::GpuUpdated { gen_id, diag });
                            },
                        );
                    }

                    let is_update = self.active_task == Some(ActiveTask::UpdateWsm);
                    if ui
                        .add_enabled(!is_update, egui::Button::new("Update WSM"))
                        .clicked()
                    {
                        self.spawn_task(
                            ctx,
                            ActiveTask::UpdateWsm,
                            "Checking GitHub for WSM updates...",
                            move |gen_id, tx| match updater::run_update_wsm(false) {
                                Ok(()) => {
                                    if let Some(tag) = updater::check_for_update_notice() {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Warn,
                                            text: format!(
                                                "WSM {tag} is available! Run `darwinite update-wsm --install` to upgrade."
                                            ),
                                        });
                                    } else {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Success,
                                            text: "WSM is up to date.".to_string(),
                                        });
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(AppEvent::Log {
                                        gen_id,
                                        level: LogLevel::Error,
                                        text: format!("Update check failed: {err:#}"),
                                    });
                                }
                            },
                        );
                    }

                    if ui.button("Open Guest Folder").clicked() {
                        self.open_guest_installer_folder();
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let mut hw_changed = false;
                    ui.label("VM Hardware:");
                    egui::ComboBox::from_id_salt("vm_cpu_select")
                        .selected_text(format!("CPU: {} Cores", self.vm_hw.cpu_cores))
                        .show_ui(ui, |ui| {
                            for cores in [2u32, 4, 6, 8, 12, 16] {
                                if ui
                                    .selectable_value(
                                        &mut self.vm_hw.cpu_cores,
                                        cores,
                                        format!("{cores} Cores"),
                                    )
                                    .changed()
                                {
                                    hw_changed = true;
                                }
                            }
                        });
                    egui::ComboBox::from_id_salt("vm_ram_select")
                        .selected_text(format!("RAM: {} GB", self.vm_hw.ram_gb))
                        .show_ui(ui, |ui| {
                            for gb in [4u32, 8, 16, 24, 32] {
                                if ui
                                    .selectable_value(
                                        &mut self.vm_hw.ram_gb,
                                        gb,
                                        format!("{gb} GB"),
                                    )
                                    .changed()
                                {
                                    hw_changed = true;
                                }
                            }
                        });
                    if ui
                        .checkbox(&mut self.vm_hw.enable_whpx, "WHPX Acceleration")
                        .changed()
                    {
                        hw_changed = true;
                    }
                    if hw_changed {
                        match self.vm_hw.save() {
                            Ok(()) => self.push_log(
                                LogLevel::Info,
                                format!(
                                    "Saved VM hardware config: {} cores, {} GB RAM, WHPX={}",
                                    self.vm_hw.cpu_cores, self.vm_hw.ram_gb, self.vm_hw.enable_whpx
                                ),
                            ),
                            Err(err) => self.push_log(
                                LogLevel::Error,
                                format!("Failed to save VM hardware config: {err}"),
                            ),
                        }
                    }
                });
            });

            // 1b. macOS Runtime Provisioner Card
            card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("macOS Runtime Provisioner").strong());
                    if ui
                        .add_enabled(
                            !self.download_active,
                            egui::Button::new("Download & Install macOS Runtime"),
                        )
                        .clicked()
                    {
                        self.start_wsm_download(ctx);
                    }
                    if ui
                        .add_enabled(self.download_active, egui::Button::new("Cancel"))
                        .clicked()
                    {
                        self.download_cancel.store(true, Ordering::Relaxed);
                        self.push_log(LogLevel::Warn, "Cancelling WSM download...");
                    }
                });

                if let Some((done, total, pct)) = self.download_progress {
                    let prefix = if self.download_stage.is_empty() {
                        String::new()
                    } else {
                        format!("{} - ", self.download_stage)
                    };
                    let label = match total {
                        Some(t) if t > 0 => format!(
                            "{prefix}{pct:.1}% - {:.1} MB / {:.1} MB",
                            done as f64 / 1_048_576.0,
                            t as f64 / 1_048_576.0
                        ),
                        _ if done > 0 => format!(
                            "{prefix}{:.1} MB downloaded...",
                            done as f64 / 1_048_576.0
                        ),
                        _ => format!("{prefix}{pct:.1}%"),
                    };
                    ui.add(
                        egui::ProgressBar::new((pct / 100.0).clamp(0.0, 1.0))
                            .text(label)
                            .animate(self.download_active),
                    );
                } else if let Some((bytes, total, pct)) = self.macos_disk_progress {
                    let label = format!(
                        "macOS Image: {pct:.1}% - {:.2} GB / {:.2} GB",
                        bytes as f64 / 1_073_741_824.0,
                        total as f64 / 1_073_741_824.0
                    );
                    ui.add(egui::ProgressBar::new((pct / 100.0).clamp(0.0, 1.0)).text(label));
                } else {
                    ui.add(
                        egui::ProgressBar::new(0.0)
                            .text("Ready - click 'Download & Install macOS Runtime' to begin"),
                    );
                }
            });

            // 2. Two-column middle row: macOS Apps & File Bridge | macOS Top Menu Bar Mirror
            ui.columns(2, |cols| {
                // Left column: macOS Apps & File Bridge
                card_frame(&mut cols[0], |ui| {
                    ui.label(egui::RichText::new("macOS Apps & File Bridge").strong());

                    egui::Grid::new("apps_grid")
                        .num_columns(3)
                        .spacing([8.0, 8.0])
                        .show(ui, |ui| {
                            for (idx, &(label, app_name)) in QUICK_APPS.iter().enumerate() {
                                let is_launching =
                                    matches!(&self.active_task, Some(ActiveTask::LaunchApp(a)) if a == app_name);
                                if ui
                                    .add_enabled(
                                        !is_launching,
                                        egui::Button::new(label).min_size(egui::vec2(128.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    self.launch_app(ctx, app_name.to_string());
                                }
                                if idx % 3 == 2 {
                                    ui.end_row();
                                }
                            }
                        });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("App:");
                        let custom_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.custom_app)
                                .hint_text("TextEdit, Activity Monitor")
                                .desired_width(145.0),
                        );
                        let enter_pressed = custom_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));

                        let can_launch = !self.custom_app.trim().is_empty();
                        let is_launching = matches!(&self.active_task, Some(ActiveTask::LaunchApp(_)));
                        if ui.add_enabled(can_launch && !is_launching, egui::Button::new("Launch")).clicked()
                            || (enter_pressed && can_launch && !is_launching)
                        {
                            let app_name = self.custom_app.trim().to_string();
                            self.launch_app(ctx, app_name);
                        }

                        let is_opening_file = self.active_task == Some(ActiveTask::OpenFile);
                        if ui
                            .add_enabled(!is_opening_file, egui::Button::new("Open File..."))
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new().pick_file() {
                                let win_str = path.to_string_lossy().into_owned();
                                match translate_win_to_mac_path(&win_str) {
                                    Ok(mac_path) => {
                                        let addr = self.addr.clone();
                                        let transport = self.transport;
                                        self.spawn_task(
                                            ctx,
                                            ActiveTask::OpenFile,
                                            &format!("Opening {mac_path} on macOS..."),
                                            move |gen_id, tx| match send_command(
                                                &addr,
                                                transport,
                                                &GuestCommand::OpenPath {
                                                    mac_path: mac_path.clone(),
                                                },
                                            ) {
                                                Ok((GuestResponse::Ok { .. }, _)) => {
                                                    let _ = tx.send(AppEvent::Log {
                                                        gen_id,
                                                        level: LogLevel::Success,
                                                        text: format!("Opened on macOS: {mac_path}"),
                                                    });
                                                }
                                                Ok((GuestResponse::Error { message }, _)) => {
                                                    let _ = tx.send(AppEvent::Log {
                                                        gen_id,
                                                        level: LogLevel::Error,
                                                        text: format!("Failed to open {mac_path}: {message}"),
                                                    });
                                                }
                                                Ok((other, _)) => {
                                                    let _ = tx.send(AppEvent::Log {
                                                        gen_id,
                                                        level: LogLevel::Warn,
                                                        text: format!("Unexpected response: {other:?}"),
                                                    });
                                                }
                                                Err(err) => {
                                                    let _ = tx.send(AppEvent::Log {
                                                        gen_id,
                                                        level: LogLevel::Error,
                                                        text: format!("Error opening file: {err:#}"),
                                                    });
                                                }
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        self.push_log(LogLevel::Error, format!("Path translation error: {err:#}"));
                                    }
                                }
                            }
                        }
                    });
                });

                // Right column: macOS Top Menu Bar Mirror
                card_frame(&mut cols[1], |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("macOS Top Menu Bar Mirror").strong());
                        if !self.active_app_name.is_empty() {
                            pill_badge(
                                ui,
                                &format!("Active: {}", self.active_app_name),
                                egui::Color32::from_rgb(56, 89, 138),
                            );
                        }
                        let is_refresh_menus = self.active_task == Some(ActiveTask::RefreshMenus);
                        if ui
                            .add_enabled(!is_refresh_menus, egui::Button::new("Refresh Menus"))
                            .clicked()
                        {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            self.spawn_task(
                                ctx,
                                ActiveTask::RefreshMenus,
                                "Fetching active macOS menu bar...",
                                move |gen_id, tx| match send_command(
                                    &addr,
                                    transport,
                                    &GuestCommand::GetActiveMenuBar,
                                ) {
                                    Ok((GuestResponse::MenuBar { app_name, menus }, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Success,
                                            text: format!(
                                                "Active app '{app_name}' menus: {}",
                                                menus.join(", ")
                                            ),
                                        });
                                        let _ = tx.send(AppEvent::MenuBarUpdated {
                                            gen_id,
                                            app_name,
                                            menus,
                                        });
                                    }
                                    Ok((GuestResponse::Error { message }, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Error,
                                            text: format!("Menu error: {message}"),
                                        });
                                    }
                                    Ok((other, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Warn,
                                            text: format!("Unexpected response: {other:?}"),
                                        });
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Error,
                                            text: format!("Menu fetch failed: {err:#}"),
                                        });
                                    }
                                },
                            );
                        }
                    });

                    if !self.active_menus.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for menu in &self.active_menus {
                                let selected = self.menu_input == *menu;
                                if ui.selectable_label(selected, menu).clicked() {
                                    self.menu_input = menu.clone();
                                }
                            }
                        });
                    } else {
                        ui.label(
                            egui::RichText::new("Click 'Refresh Menus' to inspect and click macOS menu items.")
                                .weak(),
                        );
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Menu:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.menu_input)
                                .hint_text("File")
                                .desired_width(100.0),
                        );
                        ui.label("Item:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.menu_item_input)
                                .hint_text("New Window")
                                .desired_width(130.0),
                        );
                        let is_trigger = self.active_task == Some(ActiveTask::TriggerMenu);
                        let can_trigger = !is_trigger
                            && !self.menu_input.trim().is_empty()
                            && !self.menu_item_input.trim().is_empty();
                        if ui.add_enabled(can_trigger, egui::Button::new("Trigger")).clicked() {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            let menu = self.menu_input.trim().to_string();
                            let item = self.menu_item_input.trim().to_string();
                            self.spawn_task(
                                ctx,
                                ActiveTask::TriggerMenu,
                                &format!("Clicking '{menu} -> {item}'..."),
                                move |gen_id, tx| match send_command(
                                    &addr,
                                    transport,
                                    &GuestCommand::TriggerMenuItem {
                                        menu: menu.clone(),
                                        item: item.clone(),
                                    },
                                ) {
                                    Ok((GuestResponse::Ok { .. }, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Success,
                                            text: format!("Triggered menu item: {menu} -> {item}"),
                                        });
                                    }
                                    Ok((GuestResponse::Error { message }, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Error,
                                            text: format!("Menu trigger error: {message}"),
                                        });
                                    }
                                    Ok((other, _)) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Warn,
                                            text: format!("Unexpected response: {other:?}"),
                                        });
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log {
                                            gen_id,
                                            level: LogLevel::Error,
                                            text: format!("Failed to trigger menu item: {err:#}"),
                                        });
                                    }
                                },
                            );
                        }
                    });
                });
            });

            // 4. Full-Height GPU & Activity Console Card
            card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("GPU & Activity Console").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Clear").clicked() {
                            self.logs.clear();
                        }
                        if ui.button("Copy Log").clicked() {
                            let full: String = self
                                .logs
                                .iter()
                                .map(|l| l.text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            ui.ctx().copy_text(full);
                            self.push_log(LogLevel::Info, "Copied activity log to clipboard.");
                        }
                    });
                });

                if let Some(diag) = &self.gpu_diag {
                    ui.label(format!("Windows GPU / Vulkan: {}", diag.windows_gpu));
                    ui.label(format!("macOS Metal:          {}", diag.macos_metal));
                    ui.separator();
                }

                let log_height = ui.available_height().max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(log_height)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.logs {
                            let color = match entry.level {
                                LogLevel::Info => egui::Color32::from_rgb(205, 214, 226),
                                LogLevel::Success => egui::Color32::from_rgb(74, 222, 128),
                                LogLevel::Warn => egui::Color32::from_rgb(250, 204, 21),
                                LogLevel::Error => egui::Color32::from_rgb(248, 113, 113),
                            };
                            ui.label(egui::RichText::new(&entry.text).monospace().color(color));
                        }
                    });
            });
        });

        self.render_info_modal(ctx);
    }
}

impl DarwiniteApp {
    fn render_info_modal(&mut self, ctx: &egui::Context) {
        let Some(mut active_tab) = self.open_modal else {
            return;
        };

        let mut open = true;
        egui::Window::new("About Darwinite")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut active_tab, InfoModal::Credits, "Credits & Thanks");
                    ui.selectable_value(&mut active_tab, InfoModal::Privacy, "Privacy");
                    ui.selectable_value(&mut active_tab, InfoModal::Terms, "Terms");
                    ui.selectable_value(&mut active_tab, InfoModal::Security, "Security");
                });
                ui.separator();

                match active_tab {
                    InfoModal::Credits => {
                        ui.heading("Credits & Thanks");
                        ui.label("Developer: JOJIN JOHN (jojinn1709@gmail.com)");
                        ui.horizontal(|ui| {
                            ui.hyperlink_to("GitHub", "https://github.com/jojin1709");
                            ui.hyperlink_to("LinkedIn", "https://www.linkedin.com/in/jojin-john/");
                            ui.hyperlink_to("Sponsor", "https://github.com/sponsors/jojin1709");
                        });
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new("Special Thanks:").strong());
                        ui.label("- Concept inspired by WSM; independent pure-Rust project by JOJIN JOHN");
                        ui.label("- Rust & Ferris the Crab community, Acidanthera (OpenCore / Lilu / VirtualSMC), and QEMU");
                        ui.label("- Open-source crates: eframe / egui, clap, sysinfo, ureq, rfd, serde, image, getrandom");
                    }
                    InfoModal::Privacy => {
                        ui.heading("Privacy Policy");
                        ui.label("- Darwinite is 100% local-first with zero telemetry, analytics, or tracking.");
                        ui.label("- Network requests are only made to GitHub (api.github.com) when checking for Darwinite or WSM updates.");
                        ui.label("- All host-to-guest IPC stays strictly on your PC (127.0.0.1:49221 or %USERPROFILE%\\.darwinite\\ipc).");
                        ui.label("- Local state is limited to wsm_version.txt and auth.token in %USERPROFILE%\\.darwinite.");
                    }
                    InfoModal::Terms => {
                        ui.heading("Terms of Use (Source-Available License v1.0)");
                        ui.label("Copyright (c) 2026 JOJIN JOHN. All Rights Reserved.");
                        ui.add_space(4.0);
                        ui.label("- You may download, compile, and run Darwinite for personal, non-commercial use.");
                        ui.label("- Copying, reusing, modifying, redistributing, or selling the source code or binaries without written permission is strictly prohibited.");
                        ui.label("- Unauthorized copying or redistribution may result in DMCA takedowns, platform bans, and legal action.");
                    }
                    InfoModal::Security => {
                        ui.heading("Security Architecture");
                        ui.label("- 32-byte CSPRNG IPC Token (%USERPROFILE%\\.darwinite\\ipc\\auth.token) verified in constant time by darwinited.");
                        ui.label("- Strict guest sanitization blocks OpenApp flag injection ('-') and OpenPath traversal ('..', null/control bytes, symlinks).");
                        ui.label("- NTFS ACL lockdown (icacls) restricts IPC folder access to your Windows user.");
                        ui.label("- WSM Security Shield alerts when wsmd.exe (127.0.0.1:17421) is active in WSM <= 0.2.4.");
                    }
                }

                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        self.open_modal = None;
                    }
                });
            });

        if !open {
            self.open_modal = None;
        } else if self.open_modal.is_some() {
            self.open_modal = Some(active_tab);
        }
    }
}

fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.window_fill = egui::Color32::from_rgb(17, 19, 23); // #111317
    style.visuals.panel_fill = egui::Color32::from_rgb(17, 19, 23); // #111317
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(16.0);

    let rounding = egui::Rounding::same(8.0);
    style.visuals.widgets.noninteractive.rounding = rounding;
    style.visuals.widgets.inactive.rounding = rounding;
    style.visuals.widgets.hovered.rounding = rounding;
    style.visuals.widgets.active.rounding = rounding;

    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(14.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(14.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(19.0, egui::FontFamily::Proportional),
    );

    ctx.set_style(style);
}

fn card_frame(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    egui::Frame::none()
        .fill(egui::Color32::from_rgb(24, 27, 32)) // #181B20
        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(38, 43, 51))) // #262B33
        .rounding(8.0)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_min_width((width - 24.0).max(120.0));
            add_contents(ui);
        });
    ui.add_space(6.0);
}

fn pill_badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::none()
        .fill(color)
        .rounding(12.0)
        .inner_margin(egui::Margin::symmetric(10.0, 4.0))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(13.0)
                    .color(egui::Color32::WHITE)
                    .strong(),
            );
        });
}

fn load_app_icon() -> Arc<egui::IconData> {
    let img = image::load_from_memory(ICON_PNG_BYTES)
        .expect("embedded darwinite.png is invalid")
        .into_rgba8();
    let (width, height) = img.dimensions();
    Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let auto_init = env::args().any(|arg| arg == "--auto-init");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 780.0])
            .with_min_inner_size([760.0, 580.0])
            .with_icon(load_app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Darwinite — Pure-Rust macOS Control Center",
        options,
        Box::new(move |cc| Ok(Box::new(DarwiniteApp::new(cc, auto_init)))),
    )
}
