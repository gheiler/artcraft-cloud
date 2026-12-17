//! The settings window: first-run choice, then the Sync and This computer tabs.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText};

use artcraft_cloud_desktop_core::local::{find_tunnel_tools, tunnel_commands, TunnelTools};
use artcraft_cloud_desktop_core::settings::{AppDirs, Settings};
use artcraft_cloud_desktop_core::sync::SyncStatus;

use crate::controller::{Controller, ServerState};
use crate::tray::Tray;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Welcome,
    Sync,
    Server,
    About,
}

pub struct DesktopApp {
    controller: Arc<Controller>,
    tray: Option<Tray>,
    tab: Tab,
    /// The settings as edited in the window (saved on Save / Start).
    draft: Settings,
    app_password: String,
    remote_folders: Option<Vec<String>>,
    message: Option<(bool, String)>,
    show_admin_password: bool,
    start_hidden: bool,
    tunnels: TunnelTools,
}

impl DesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        controller: Arc<Controller>,
        start_hidden: bool,
        tab: Option<Tab>,
    ) -> Self {
        style(&cc.egui_ctx);
        let tray = crate::tray::start(controller.clone(), cc.egui_ctx.clone());
        let draft = controller.settings();
        let tab = tab.unwrap_or(if !draft.onboarded {
            Tab::Welcome
        } else if draft.use_sync {
            Tab::Sync
        } else {
            Tab::Server
        });
        controller.autostart();
        Self {
            controller,
            tray,
            tab,
            draft,
            app_password: String::new(),
            remote_folders: None,
            message: None,
            show_admin_password: false,
            start_hidden,
            tunnels: find_tunnel_tools(),
        }
    }

    fn save(&mut self) {
        match self.controller.save_settings(self.draft.clone()) {
            Ok(()) => self.message = Some((true, "Saved.".into())),
            Err(e) => self.message = Some((false, format!("Could not save: {e}"))),
        }
    }
}

fn style(ctx: &egui::Context) {
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

fn dot(ui: &mut egui::Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 6.0, color);
        ui.label(RichText::new(text).strong());
    });
}

fn sync_color(s: &SyncStatus) -> Color32 {
    match s {
        SyncStatus::Idle { problems: 0, .. } => Color32::from_rgb(46, 160, 90),
        SyncStatus::Syncing { .. } | SyncStatus::Starting => Color32::from_rgb(52, 120, 220),
        SyncStatus::Error(_) => Color32::from_rgb(210, 60, 60),
        SyncStatus::Stopped => Color32::GRAY,
        _ => Color32::from_rgb(230, 160, 30),
    }
}

fn copy_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.monospace(value);
        if ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(value.to_string());
        }
    });
}

impl eframe::App for DesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(tray) = &self.tray {
            tray.refresh(&self.controller);
        }
        if self.start_hidden && self.controller.tray_ok.load(Ordering::SeqCst) {
            self.start_hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        // Closing the window keeps the app in the tray; Quit in the tray menu ends it.
        if ctx.input(|i| i.viewport().close_requested())
            && !self.controller.quitting.load(Ordering::SeqCst)
            && self.controller.tray_ok.load(Ordering::SeqCst)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        if self.tab != Tab::Welcome {
            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("artcraftCloud").strong().size(18.0));
                    ui.add_space(12.0);
                    ui.selectable_value(&mut self.tab, Tab::Sync, "Sync");
                    ui.selectable_value(&mut self.tab, Tab::Server, "This computer");
                    ui.selectable_value(&mut self.tab, Tab::About, "About");
                });
                ui.add_space(2.0);
            });
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                if let Some((ok, msg)) = &self.message {
                    let color = if *ok {
                        Color32::from_rgb(46, 160, 90)
                    } else {
                        Color32::from_rgb(210, 60, 60)
                    };
                    ui.colored_label(color, msg);
                }
                match self.tab {
                    Tab::Welcome => self.welcome(ui),
                    Tab::Sync => self.sync_tab(ui),
                    Tab::Server => self.server_tab(ui),
                    Tab::About => self.about(ui),
                }
            });
        });
        ctx.request_repaint_after(Duration::from_millis(700));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.controller.shutdown();
    }
}

impl DesktopApp {
    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.heading(RichText::new("Welcome to artcraftCloud Desktop").size(24.0));
        ui.label("Pick one or both. You can change this later.");
        ui.add_space(12.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(&mut self.draft.use_sync, RichText::new("Connect to a server").strong().size(16.0));
            ui.label("Keep folders on this computer in sync with your artcraftCloud, wherever it runs: a VPS, a NAS, or this computer. Both ways, with a copy kept when both sides changed a file.");
        });
        ui.add_space(8.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(&mut self.draft.use_server, RichText::new("Run on this computer").strong().size(16.0));
            ui.label("Your own artcraftCloud at http://127.0.0.1, with no VPS and no Docker. It only runs while this app does, and only this computer can reach it unless you allow your home network or a tunnel.");
        });
        ui.add_space(16.0);
        let any = self.draft.use_sync || self.draft.use_server;
        if ui
            .add_enabled(any, egui::Button::new(RichText::new("Continue").size(16.0)))
            .clicked()
        {
            self.draft.onboarded = true;
            self.save();
            self.message = None;
            self.tab = if self.draft.use_server {
                Tab::Server
            } else {
                Tab::Sync
            };
            if self.draft.use_server && self.draft.server.auto_start {
                self.controller.start_server();
            }
        }
    }

    fn sync_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Sync folders with a server");
        if !self.draft.use_sync {
            ui.label("Sync is off.");
            if ui.button("Turn on sync").clicked() {
                self.draft.use_sync = true;
                self.save();
            }
            return;
        }
        let status = self.controller.sync_status();
        dot(ui, sync_color(&status), &status.label());
        if let SyncStatus::Offline(why) | SyncStatus::Error(why) = &status {
            ui.small(why);
        }
        if self.controller.sync_running() {
            ui.horizontal(|ui| {
                if ui.button("Sync now").clicked() {
                    self.controller.sync_now();
                }
                let paused = self.controller.settings().sync.paused;
                if ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                    self.controller.toggle_pause();
                    self.draft.sync.paused = !paused;
                }
                if ui.button("Open folder").clicked() {
                    self.controller.open_sync_folder();
                }
                if ui.button("Open in browser").clicked() {
                    self.controller.open_web_ui();
                }
                if ui.button("Stop syncing").clicked() {
                    self.controller.stop_sync();
                }
            });
            let conflicts = self.controller.conflicts();
            if !conflicts.is_empty() {
                ui.collapsing(format!("{} conflict copies", conflicts.len()), |ui| {
                    ui.small("Both sides changed these files; your version was kept next to the server's.");
                    for c in conflicts.iter().rev().take(20) {
                        ui.monospace(c);
                    }
                });
            }
        }
        ui.separator();

        egui::Grid::new("account")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Server address");
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft.sync.server_url)
                        .hint_text("https://cloud.example.com")
                        .desired_width(320.0),
                );
                ui.end_row();
                ui.label("Username");
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft.sync.username).desired_width(320.0),
                );
                ui.end_row();
                ui.label("App password");
                let hint = if self.controller.has_app_password() {
                    "saved (type to replace)"
                } else {
                    "accw_…"
                };
                ui.add(
                    egui::TextEdit::singleline(&mut self.app_password)
                        .password(true)
                        .hint_text(hint)
                        .desired_width(320.0),
                );
                ui.end_row();
            });
        ui.small("Make an app password on the server's Connect page (Connect to your computer › App passwords). It is stored in your system keychain, never in the settings file.");
        if let Some(url) = self.controller.server_url() {
            if ui
                .small_button("Use the server running on this computer")
                .clicked()
            {
                self.draft.sync.server_url = url;
                self.draft.sync.username = "admin".into();
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Check and load folders").clicked() {
                let password = if self.app_password.is_empty() {
                    self.controller
                        .secrets
                        .get(artcraft_cloud_desktop_core::secrets::SYNC_APP_PASSWORD)
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                } else {
                    self.app_password.clone()
                };
                match self.controller.check_account(
                    &self.draft.sync.server_url,
                    &self.draft.sync.username,
                    &password,
                ) {
                    Ok(folders) => {
                        self.message = Some((
                            true,
                            format!("Signed in. {} folders on the server.", folders.len()),
                        ));
                        self.remote_folders = Some(folders);
                    }
                    Err(e) => self.message = Some((false, e)),
                }
            }
        });

        ui.separator();
        ui.label(RichText::new("Local folder").strong());
        ui.horizontal(|ui| {
            let shown = self
                .draft
                .sync
                .local_folder
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not chosen".into());
            ui.monospace(shown);
            if ui.button("Choose…").clicked() {
                let mut dialog = rfd::FileDialog::new();
                if let Some(start) = self
                    .draft
                    .sync
                    .local_folder
                    .clone()
                    .or_else(AppDirs::default_sync_folder)
                {
                    if let Some(parent) = start.parent() {
                        dialog = dialog.set_directory(parent);
                    }
                }
                if let Some(folder) = dialog.pick_folder() {
                    self.draft.sync.local_folder = Some(folder);
                }
            }
            if self.draft.sync.local_folder.is_none() {
                if let Some(default) = AppDirs::default_sync_folder() {
                    if ui.button(format!("Use {}", default.display())).clicked() {
                        self.draft.sync.local_folder = Some(default);
                    }
                }
            }
        });

        ui.label(RichText::new("What to sync").strong());
        let mut everything = self.draft.sync.folders.is_empty();
        ui.horizontal(|ui| {
            if ui.radio(everything, "Everything").clicked() {
                everything = true;
                self.draft.sync.folders.clear();
            }
            if ui.radio(!everything, "Only these folders").clicked() && everything {
                everything = false;
                if let Some(first) = self.remote_folders.as_ref().and_then(|f| f.first()) {
                    self.draft.sync.folders = vec![first.clone()];
                }
            }
        });
        if !everything || self.remote_folders.is_some() {
            match &self.remote_folders {
                Some(folders) if !everything => {
                    for f in folders {
                        let mut on = self.draft.sync.folders.contains(f);
                        if ui.checkbox(&mut on, f).changed() {
                            if on {
                                self.draft.sync.folders.push(f.clone());
                            } else {
                                self.draft.sync.folders.retain(|x| x != f);
                            }
                        }
                    }
                }
                None if !everything => {
                    ui.small("Press “Check and load folders” to pick from the server's folders.");
                }
                _ => {}
            }
        }
        ui.horizontal(|ui| {
            ui.label("Check the server every");
            ui.add(
                egui::DragValue::new(&mut self.draft.sync.poll_secs)
                    .range(5..=3600)
                    .suffix(" s"),
            );
            ui.small("(changes on this computer sync right away)");
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .button(RichText::new("Save and start syncing").strong())
                .clicked()
            {
                if !self.app_password.is_empty() {
                    if let Err(e) = self.controller.save_app_password(self.app_password.trim()) {
                        self.message =
                            Some((false, format!("Could not store the app password: {e}")));
                        return;
                    }
                    self.app_password.clear();
                }
                self.save();
                match self.controller.start_sync() {
                    Ok(()) => self.message = Some((true, "Syncing.".into())),
                    Err(e) => self.message = Some((false, e)),
                }
            }
            if self.controller.has_app_password() && ui.button("Sign out").clicked() {
                match self.controller.sign_out() {
                    Ok(()) => {
                        self.message = Some((
                            true,
                            "Signed out; the app password was removed from this computer.".into(),
                        ))
                    }
                    Err(e) => self.message = Some((false, e)),
                }
            }
        });
        ui.small(format!(
            "Passwords are kept {}.",
            self.controller.secrets.describe()
        ));
    }

    fn server_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("artcraftCloud on this computer");
        if !self.draft.use_server {
            ui.label("The local server is off and nothing of it runs.");
            if ui.button("Turn on").clicked() {
                self.draft.use_server = true;
                self.save();
            }
            return;
        }
        let state = self.controller.server_state();
        let color = match &state {
            ServerState::Running { .. } => Color32::from_rgb(46, 160, 90),
            ServerState::Failed(_) => Color32::from_rgb(210, 60, 60),
            ServerState::Stopped => Color32::GRAY,
            _ => Color32::from_rgb(52, 120, 220),
        };
        dot(ui, color, &state.label());
        if self.controller.shell_dir.is_none() {
            ui.colored_label(Color32::from_rgb(230, 160, 30), "This build has no web interface files (shell/); the server runs but its pages will not load. Use a packaged release.");
        }
        ui.horizontal(|ui| match &state {
            ServerState::Running { url, .. } => {
                if ui
                    .button(RichText::new("Open in browser").strong())
                    .clicked()
                {
                    let _ = open::that_detached(url);
                }
                if ui.button("Stop").clicked() {
                    self.controller.stop_server();
                }
            }
            ServerState::Starting | ServerState::Stopping => {
                ui.spinner();
            }
            _ => {
                if ui.button(RichText::new("Start").strong()).clicked() {
                    self.save();
                    self.controller.start_server();
                }
            }
        });

        ui.separator();
        ui.label(RichText::new("Sign in").strong());
        copy_row(ui, "Username", "admin");
        match self.controller.admin_password() {
            Some(p) => ui.horizontal(|ui| {
                ui.label("First password");
                if self.show_admin_password {
                    ui.monospace(&p);
                } else {
                    ui.monospace("•••••-•••••-•••••-•••••");
                }
                if ui
                    .small_button(if self.show_admin_password {
                        "Hide"
                    } else {
                        "Show"
                    })
                    .clicked()
                {
                    self.show_admin_password = !self.show_admin_password;
                }
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(p.clone());
                }
            }),
            None => ui.horizontal(|ui| {
                ui.label("A password is made on the first start and shown here.");
            }),
        };
        ui.small("Change it after signing in (Settings › Password); this one is then only a reminder of the first.");

        ui.separator();
        ui.label(RichText::new("Settings").strong());
        let before = self.draft.server.clone();
        egui::Grid::new("server")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Port");
                ui.add(egui::DragValue::new(&mut self.draft.server.port).range(1024..=65535));
                ui.end_row();
                ui.label("Data folder");
                ui.horizontal(|ui| {
                    ui.monospace(
                        self.controller
                            .dirs
                            .server_data(&self.draft.server)
                            .display()
                            .to_string(),
                    );
                    if ui.small_button("Choose…").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.draft.server.data_dir = Some(folder);
                        }
                    }
                });
                ui.end_row();
                ui.label("Public address");
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft.server.public_url)
                        .hint_text("optional: https://… from a tunnel")
                        .desired_width(300.0),
                );
                ui.end_row();
                ui.label("Mail server");
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft.server.mail_url)
                        .hint_text("off (optional Stalwart URL)")
                        .desired_width(300.0),
                );
                ui.end_row();
            });
        ui.checkbox(
            &mut self.draft.server.auto_start,
            "Start the server when this app opens",
        );
        let mut login = self.draft.server.start_at_login;
        if ui
            .checkbox(
                &mut login,
                "Open artcraftCloud Desktop when I sign in to this computer",
            )
            .changed()
        {
            match self.controller.set_start_at_login(login) {
                Ok(()) => self.draft.server.start_at_login = login,
                Err(e) => {
                    self.message = Some((false, format!("Could not change start at login: {e}")))
                }
            }
        }
        ui.small("Mail is off by default: home internet connections usually cannot send mail. Connect a mail server later under Settings › Mail on the web.");
        if self.draft.server != before {
            self.save();
            if matches!(state, ServerState::Running { .. }) {
                ui.small("Restart the server to apply.");
            }
        }
        if matches!(state, ServerState::Running { .. }) && ui.small_button("Restart now").clicked()
        {
            self.controller.restart_server();
        }

        ui.separator();
        ui.label(RichText::new("Files in an S3 bucket (optional)").strong());
        ui.label("Keep files in Hetzner Object Storage, Backblaze B2, Wasabi, MinIO or AWS instead of this disk: sign in, open Storages in the admin menu and add the bucket. The keys are sealed in the server's database.");
        if let Some(url) = self.controller.server_url() {
            if ui.button("Open Storages").clicked() {
                let _ = open::that_detached(format!("{url}storages"));
            }
        }

        ui.separator();
        ui.label(RichText::new("Reach it from other devices").strong());
        if ui
            .checkbox(
                &mut self.draft.server.allow_lan,
                "Allow phones and computers on my home network",
            )
            .changed()
        {
            self.save();
            if matches!(state, ServerState::Running { .. }) {
                self.controller.restart_server();
            }
        }
        if let ServerState::Running {
            lan_url: Some(lan), ..
        } = &state
        {
            copy_row(ui, "On your network:", lan);
        }
        let port = match &state {
            ServerState::Running { url, .. } => url
                .rsplit(':')
                .next()
                .and_then(|p| p.trim_end_matches('/').parse().ok())
                .unwrap_or(self.draft.server.port),
            _ => self.draft.server.port,
        };
        ui.label("From anywhere, without opening ports, put a tunnel in front of it:");
        ui.small(format!(
            "Tailscale: {}   Cloudflare: {}",
            if self.tunnels.tailscale.is_some() {
                "installed"
            } else {
                "not found (tailscale.com/download)"
            },
            if self.tunnels.cloudflared.is_some() {
                "installed"
            } else {
                "not found (cloudflared)"
            }
        ));
        for (label, cmd) in tunnel_commands(port) {
            copy_row(ui, &format!("{label}:"), &cmd);
        }
        ui.small("Then put the tunnel's https address in Public address above and restart. The server stays reachable only while this computer is awake and the app is running.");
    }

    fn about(&mut self, ui: &mut egui::Ui) {
        ui.heading("artcraftCloud Desktop");
        ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
        ui.label("One app for both: sync folders with any artcraftCloud server, and run artcraftCloud on this computer.");
        ui.checkbox(&mut self.draft.use_sync, "Connect to a server (sync)");
        ui.checkbox(&mut self.draft.use_server, "Run on this computer");
        if ui.button("Save").clicked() {
            self.save();
            if !self.draft.use_sync {
                self.controller.stop_sync();
            }
            if !self.draft.use_server {
                self.controller.stop_server();
            }
        }
        ui.separator();
        copy_row(
            ui,
            "Settings:",
            &self.controller.dirs.settings_file().display().to_string(),
        );
        copy_row(
            ui,
            "Data:",
            &self.controller.dirs.data.display().to_string(),
        );
        ui.hyperlink_to(
            "Documentation",
            "https://github.com/gheiler/artcraft-cloud/blob/main/docs/desktop.md",
        );
    }
}
