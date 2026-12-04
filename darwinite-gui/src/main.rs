#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use darwinite_host::gpu::{self, GpuDiagnostics};
use darwinite_host::ipc::{send_command, TransportMode};
use darwinite_host::path::translate_win_to_mac_path;
use darwinite_host::updater;
use darwinite_host::wsm::{self, GuestStatus, StatusSnapshot};
use darwinite_proto::{GuestCommand, GuestResponse, DEFAULT_HOST_ADDR};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const QUICK_APPS: &[&str] = &[
    "Safari",
    "Finder",
    "Terminal",
    "System Settings",
    "Notes",
    "App Store",
];

enum AppEvent {
    StatusUpdated(StatusSnapshot),
    Log(String),
    GpuUpdated(GpuDiagnostics),
    MenuBarUpdated { app_name: String, menus: Vec<String> },
    TaskFinished,
}

struct DarwiniteApp {
    addr: String,
    transport: TransportMode,
    status: Option<StatusSnapshot>,
    status_in_flight: bool,
    last_refresh: Instant,
    busy: bool,

    custom_app: String,
    active_app_name: String,
    active_menus: Vec<String>,
    menu_input: String,
    menu_item_input: String,

    gpu_diag: Option<GpuDiagnostics>,
    logs: Vec<String>,

    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
}

impl DarwiniteApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            addr: DEFAULT_HOST_ADDR.to_string(),
            transport: TransportMode::Auto,
            status: None,
            status_in_flight: false,
            last_refresh: Instant::now() - AUTO_REFRESH_INTERVAL,
            busy: false,
            custom_app: String::new(),
            active_app_name: String::new(),
            active_menus: Vec::new(),
            menu_input: String::new(),
            menu_item_input: String::new(),
            gpu_diag: None,
            logs: vec!["Darwinite GUI ready.".to_string()],
            tx,
            rx,
        };
        app.trigger_status_refresh(&cc.egui_ctx);
        app
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        self.logs.push(msg.into());
        if self.logs.len() > 250 {
            let excess = self.logs.len() - 250;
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
            let _ = tx.send(AppEvent::StatusUpdated(snap));
            ctx.request_repaint();
        });
    }

    fn spawn_task<F>(&mut self, ctx: &egui::Context, label: &str, f: F)
    where
        F: FnOnce(&Sender<AppEvent>) + Send + 'static,
    {
        self.busy = true;
        self.push_log(format!("> {label}"));
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        thread::spawn(move || {
            f(&tx);
            let _ = tx.send(AppEvent::TaskFinished);
            ctx.request_repaint();
        });
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::StatusUpdated(snap) => {
                    self.status = Some(snap);
                    self.status_in_flight = false;
                }
                AppEvent::Log(line) => self.push_log(line),
                AppEvent::GpuUpdated(diag) => self.gpu_diag = Some(diag),
                AppEvent::MenuBarUpdated { app_name, menus } => {
                    self.active_app_name = app_name;
                    self.active_menus = menus;
                }
                AppEvent::TaskFinished => {
                    self.busy = false;
                }
            }
        }
    }

    fn launch_app(&mut self, ctx: &egui::Context, app_name: String) {
        let addr = self.addr.clone();
        let transport = self.transport;
        let name_for_log = app_name.clone();
        self.spawn_task(ctx, &format!("Launching {name_for_log}..."), move |tx| {
            match send_command(&addr, transport, &GuestCommand::OpenApp { name: app_name }) {
                Ok((GuestResponse::Ok { .. }, _)) => {
                    let _ = tx.send(AppEvent::Log(format!("Launched macOS app: {name_for_log}")));
                }
                Ok((GuestResponse::Error { message }, _)) => {
                    let _ = tx.send(AppEvent::Log(format!("Error launching {name_for_log}: {message}")));
                }
                Ok((other, _)) => {
                    let _ = tx.send(AppEvent::Log(format!("Unexpected response: {other:?}")));
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::Log(format!("Failed to launch {name_for_log}: {err:#}")));
                }
            }
        });
    }
}

impl eframe::App for DarwiniteApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();

        if self.last_refresh.elapsed() >= AUTO_REFRESH_INTERVAL {
            self.trigger_status_refresh(ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("darwinite");
                ui.label(egui::RichText::new("WSM Host-to-Guest Bridge").weak());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.trigger_status_refresh(ctx);
                    }
                    egui::ComboBox::from_id_salt("transport_select")
                        .selected_text(match self.transport {
                            TransportMode::Auto => "Transport: Auto",
                            TransportMode::Tcp => "Transport: TCP",
                            TransportMode::Fs => "Transport: Shared Folder",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.transport, TransportMode::Auto, "Auto (TCP + FS)");
                            ui.selectable_value(&mut self.transport, TransportMode::Tcp, "TCP Only");
                            ui.selectable_value(&mut self.transport, TransportMode::Fs, "Shared Folder Only");
                        });
                });
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(snap) = &self.status {
                    if snap.processes.is_empty() {
                        badge(ui, "WSM Runtime: Stopped", egui::Color32::from_rgb(180, 75, 75));
                    } else {
                        let first = &snap.processes[0];
                        badge(
                            ui,
                            &format!(
                                "WSM Runtime: Running (PID {}, {:.0} MB)",
                                first.pid, snap.total_ram_mb
                            ),
                            egui::Color32::from_rgb(46, 145, 92),
                        );
                    }

                    match &snap.guest {
                        GuestStatus::Online {
                            macos_version,
                            hostname,
                            transport,
                        } => {
                            badge(
                                ui,
                                &format!("macOS Guest: Connected (macOS {macos_version} · {hostname})"),
                                egui::Color32::from_rgb(46, 145, 92),
                            );
                            ui.label(egui::RichText::new(format!("via {transport}")).small().weak());
                        }
                        GuestStatus::Offline { .. } => {
                            badge(ui, "macOS Guest: Offline", egui::Color32::from_rgb(175, 115, 40));
                        }
                    }
                } else {
                    badge(ui, "Checking status...", egui::Color32::from_rgb(90, 100, 115));
                }
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                // 1. Runtime Control Bar
                ui.group(|ui| {
                    ui.label(egui::RichText::new("Runtime Controls").strong());
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(!self.busy, egui::Button::new("Init / Setup WSM")).clicked() {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            self.spawn_task(ctx, "Running darwinite init...", move |tx| {
                                match wsm::cmd_init(&addr, transport) {
                                    Ok(()) => {
                                        let _ = tx.send(AppEvent::Log("WSM init completed.".to_string()));
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!("Init failed: {err:#}")));
                                    }
                                }
                            });
                        }

                        if ui.add_enabled(!self.busy, egui::Button::new("Start Runtime")).clicked() {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            self.spawn_task(ctx, "Starting WSM runtime...", move |tx| {
                                match wsm::cmd_start(&addr, transport) {
                                    Ok(()) => {
                                        let _ = tx.send(AppEvent::Log("WSM runtime is up and darwinited responded.".to_string()));
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!("Start failed: {err:#}")));
                                    }
                                }
                            });
                        }

                        if ui.add_enabled(!self.busy, egui::Button::new("Stop Runtime")).clicked() {
                            self.spawn_task(ctx, "Stopping WSM/QEMU processes...", move |tx| {
                                match wsm::cmd_stop() {
                                    Ok(()) => {
                                        let _ = tx.send(AppEvent::Log("Stop command completed.".to_string()));
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!("Stop failed: {err:#}")));
                                    }
                                }
                            });
                        }

                        if ui.add_enabled(!self.busy, egui::Button::new("Check GPU (Vulkan/Metal)")).clicked() {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            self.spawn_task(ctx, "Checking Windows Vulkan & macOS Metal...", move |tx| {
                                let diag = gpu::collect_gpu_diagnostics(&addr, transport);
                                let _ = tx.send(AppEvent::Log(format!(
                                    "GPU Check -> Windows: {} | macOS: {}",
                                    diag.windows_gpu, diag.macos_metal
                                )));
                                let _ = tx.send(AppEvent::GpuUpdated(diag));
                            });
                        }

                        if ui.add_enabled(!self.busy, egui::Button::new("Update WSM")).clicked() {
                            self.spawn_task(ctx, "Checking GitHub for WSM updates...", move |tx| {
                                match updater::run_update_wsm(false) {
                                    Ok(()) => {
                                        if let Some(tag) = updater::check_for_update_notice() {
                                            let _ = tx.send(AppEvent::Log(format!(
                                                "WSM {tag} is available. Run `darwinite update-wsm --install` or re-check."
                                            )));
                                        } else {
                                            let _ = tx.send(AppEvent::Log("WSM update check finished.".to_string()));
                                        }
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!("Update check failed: {err:#}")));
                                    }
                                }
                            });
                        }
                    });
                });

                ui.add_space(8.0);

                // 2. Quick App Launcher & File Opener
                ui.group(|ui| {
                    ui.label(egui::RichText::new("Quick macOS App Launcher & File Opener").strong());
                    ui.horizontal_wrapped(|ui| {
                        for &app_name in QUICK_APPS {
                            if ui.add_enabled(!self.busy, egui::Button::new(app_name)).clicked() {
                                self.launch_app(ctx, app_name.to_string());
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Custom App:");
                        ui.text_edit_singleline(&mut self.custom_app);
                        if ui
                            .add_enabled(
                                !self.busy && !self.custom_app.trim().is_empty(),
                                egui::Button::new("Launch"),
                            )
                            .clicked()
                        {
                            let app_name = self.custom_app.trim().to_string();
                            self.launch_app(ctx, app_name);
                        }

                        ui.separator();

                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Open Windows File in macOS..."))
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
                                            &format!("Opening {mac_path} on macOS..."),
                                            move |tx| match send_command(
                                                &addr,
                                                transport,
                                                &GuestCommand::OpenPath {
                                                    mac_path: mac_path.clone(),
                                                },
                                            ) {
                                                Ok((GuestResponse::Ok { .. }, _)) => {
                                                    let _ = tx.send(AppEvent::Log(format!(
                                                        "Opened on macOS: {mac_path}"
                                                    )));
                                                }
                                                Ok((GuestResponse::Error { message }, _)) => {
                                                    let _ = tx.send(AppEvent::Log(format!(
                                                        "Failed to open {mac_path}: {message}"
                                                    )));
                                                }
                                                Ok((other, _)) => {
                                                    let _ = tx.send(AppEvent::Log(format!(
                                                        "Unexpected response: {other:?}"
                                                    )));
                                                }
                                                Err(err) => {
                                                    let _ = tx.send(AppEvent::Log(format!(
                                                        "Error opening file: {err:#}"
                                                    )));
                                                }
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        self.push_log(format!("Path translation error: {err:#}"));
                                    }
                                }
                            }
                        }
                    });
                });

                ui.add_space(8.0);

                // 3. Live macOS Top Menu Bar Mirror
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("macOS Top Menu Bar Mirror").strong());
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Refresh Active App Menus"))
                            .clicked()
                        {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            self.spawn_task(ctx, "Fetching active macOS menu bar...", move |tx| {
                                match send_command(&addr, transport, &GuestCommand::GetActiveMenuBar) {
                                    Ok((GuestResponse::MenuBar { app_name, menus }, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!(
                                            "Active app '{app_name}' menus: {}",
                                            menus.join(", ")
                                        )));
                                        let _ = tx.send(AppEvent::MenuBarUpdated { app_name, menus });
                                    }
                                    Ok((GuestResponse::Error { message }, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!("Menu error: {message}")));
                                    }
                                    Ok((other, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!("Unexpected response: {other:?}")));
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!("Menu fetch failed: {err:#}")));
                                    }
                                }
                            });
                        }
                    });

                    if !self.active_app_name.is_empty() {
                        ui.label(format!("Active App: {}", self.active_app_name));
                        ui.horizontal_wrapped(|ui| {
                            for menu in &self.active_menus {
                                if ui.button(menu).clicked() {
                                    self.menu_input = menu.clone();
                                }
                            }
                        });
                    } else {
                        ui.label(
                            egui::RichText::new("Click 'Refresh Active App Menus' to inspect the frontmost macOS app.")
                                .weak(),
                        );
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Menu:");
                        ui.add(egui::TextEdit::singleline(&mut self.menu_input).desired_width(120.0));
                        ui.label("Item:");
                        ui.add(egui::TextEdit::singleline(&mut self.menu_item_input).desired_width(160.0));
                        if ui
                            .add_enabled(
                                !self.busy
                                    && !self.menu_input.trim().is_empty()
                                    && !self.menu_item_input.trim().is_empty(),
                                egui::Button::new("Trigger Menu Item"),
                            )
                            .clicked()
                        {
                            let addr = self.addr.clone();
                            let transport = self.transport;
                            let menu = self.menu_input.trim().to_string();
                            let item = self.menu_item_input.trim().to_string();
                            self.spawn_task(
                                ctx,
                                &format!("Clicking '{menu} -> {item}'..."),
                                move |tx| match send_command(
                                    &addr,
                                    transport,
                                    &GuestCommand::TriggerMenuItem {
                                        menu: menu.clone(),
                                        item: item.clone(),
                                    },
                                ) {
                                    Ok((GuestResponse::Ok { .. }, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!(
                                            "Triggered menu item: {menu} -> {item}"
                                        )));
                                    }
                                    Ok((GuestResponse::Error { message }, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!(
                                            "Menu trigger error: {message}"
                                        )));
                                    }
                                    Ok((other, _)) => {
                                        let _ = tx.send(AppEvent::Log(format!(
                                            "Unexpected response: {other:?}"
                                        )));
                                    }
                                    Err(err) => {
                                        let _ = tx.send(AppEvent::Log(format!(
                                            "Failed to trigger menu item: {err:#}"
                                        )));
                                    }
                                },
                            );
                        }
                    });
                });

                ui.add_space(8.0);

                // 4. GPU & Diagnostics Console
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("GPU & Diagnostics Console").strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Clear Log").clicked() {
                                self.logs.clear();
                            }
                        });
                    });

                    if let Some(diag) = &self.gpu_diag {
                        ui.label(format!("Windows GPU / Vulkan: {}", diag.windows_gpu));
                        ui.label(format!("macOS Metal:          {}", diag.macos_metal));
                        ui.separator();
                    }

                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.logs {
                                ui.monospace(line);
                            }
                        });
                });
            });
        });
    }
}

fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::none()
        .fill(color)
        .rounding(6.0)
        .inner_margin(egui::Margin::symmetric(8.0, 4.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(egui::Color32::WHITE).strong());
        });
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 720.0])
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Darwinite — WSM Control Center",
        options,
        Box::new(|cc| Ok(Box::new(DarwiniteApp::new(cc)))),
    )
}
