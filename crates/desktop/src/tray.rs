//! The tray (menu bar) icon: live status, Sync now, Pause, open the folder or the web UI,
//! start or stop the local server, open the window, quit.
//!
//! macOS and Windows: made and refreshed on the main thread (the window's event loop). Linux:
//! the tray needs GTK, so it gets its own thread with a GTK main loop.

use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::controller::{Controller, Light, ServerState};

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    pause: MenuItem,
    server: MenuItem,
    shown: std::cell::RefCell<(String, Option<Light>, String, String)>,
}

const SYNC_NOW: &str = "sync-now";
const PAUSE: &str = "pause";
const OPEN_FOLDER: &str = "open-folder";
const OPEN_WEB: &str = "open-web";
const SERVER: &str = "server";
const SETTINGS: &str = "settings";
const QUIT: &str = "quit";

impl Tray {
    pub fn new() -> Result<Self, String> {
        let status = MenuItem::with_id("status", "Starting…", false, None);
        let pause = MenuItem::with_id(PAUSE, "Pause sync", true, None);
        let server = MenuItem::with_id(SERVER, "Start the server on this computer", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(SYNC_NOW, "Sync now", true, None),
            &pause,
            &MenuItem::with_id(OPEN_FOLDER, "Open synced folder", true, None),
            &MenuItem::with_id(OPEN_WEB, "Open artcraftCloud in the browser", true, None),
            &PredefinedMenuItem::separator(),
            &server,
            &MenuItem::with_id(SETTINGS, "Settings…", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(QUIT, "Quit artcraftCloud Desktop", true, None),
        ])
        .map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("artcraftCloud")
            .with_icon(icon_for(Light::Off))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            icon,
            status,
            pause,
            server,
            shown: Default::default(),
        })
    }

    /// Bring the icon, tooltip and menu up to date (cheap when nothing changed).
    pub fn refresh(&self, controller: &Controller) {
        let (summary, light) = controller.summary();
        let settings = controller.settings();
        let pause = if settings.sync.paused {
            "Resume sync"
        } else {
            "Pause sync"
        }
        .to_string();
        let server = match controller.server_state() {
            ServerState::Running { .. } | ServerState::Starting => {
                "Stop the server on this computer"
            }
            _ => "Start the server on this computer",
        }
        .to_string();
        let mut shown = self.shown.borrow_mut();
        if shown.0 != summary {
            let first = summary.lines().next().unwrap_or("").to_string();
            self.status.set_text(&first);
            let _ = self
                .icon
                .set_tooltip(Some(format!("artcraftCloud\n{summary}")));
            shown.0 = summary;
        }
        if shown.1 != Some(light) {
            let _ = self.icon.set_icon(Some(icon_for(light)));
            shown.1 = Some(light);
        }
        if shown.2 != pause {
            self.pause.set_text(&pause);
            shown.2 = pause;
        }
        if shown.3 != server {
            self.server.set_text(&server);
            shown.3 = server;
        }
        self.pause.set_enabled(settings.use_sync);
    }
}

/// Menu clicks arrive here, on the thread that runs the tray.
pub fn install_menu_handler(controller: Arc<Controller>, ctx: eframe::egui::Context) {
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        handle(&controller, &ctx, event.id.as_ref());
    }));
}

fn handle(controller: &Arc<Controller>, ctx: &eframe::egui::Context, id: &str) {
    use eframe::egui::ViewportCommand;
    match id {
        SYNC_NOW => controller.sync_now(),
        PAUSE => controller.toggle_pause(),
        OPEN_FOLDER => controller.open_sync_folder(),
        OPEN_WEB => controller.open_web_ui(),
        SERVER => match controller.server_state() {
            ServerState::Running { .. } | ServerState::Starting => controller.stop_server(),
            _ => controller.start_server(),
        },
        SETTINGS => {
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        QUIT => {
            controller
                .quitting
                .store(true, std::sync::atomic::Ordering::SeqCst);
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        _ => {}
    }
    ctx.request_repaint();
}

/// A 32×32 cloud-ish dot in the status colour (no image files to ship).
pub fn icon_rgba(light: Light) -> (Vec<u8>, u32) {
    let size = 32u32;
    let (r, g, b) = match light {
        Light::Off => (140, 140, 150),
        Light::Good => (46, 160, 90),
        Light::Busy => (52, 120, 220),
        Light::Warn => (230, 160, 30),
        Light::Bad => (210, 60, 60),
    };
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let circles = [
        (16.0f32, 18.0f32, 10.0f32),
        (10.0, 20.0, 7.0),
        (22.0, 20.0, 7.5),
        (16.0, 13.0, 8.0),
    ];
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let inside = circles
                .iter()
                .map(|(cx, cy, cr)| cr - ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt())
                .fold(f32::MIN, f32::max);
            let alpha = (inside + 0.5).clamp(0.0, 1.0);
            let i = ((y * size + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[r, g, b, (alpha * 255.0) as u8]);
        }
    }
    (rgba, size)
}

fn icon_for(light: Light) -> Icon {
    let (rgba, size) = icon_rgba(light);
    Icon::from_rgba(rgba, size, size).expect("valid icon")
}

/// Start the tray. On Linux it runs on its own GTK thread and this returns None; elsewhere the
/// caller keeps the returned tray and calls `refresh` from the window's loop.
pub fn start(controller: Arc<Controller>, ctx: eframe::egui::Context) -> Option<Tray> {
    install_menu_handler(controller.clone(), ctx);
    #[cfg(target_os = "linux")]
    {
        std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || {
                if gtk::init().is_err() {
                    tracing::warn!("GTK did not start; no tray icon");
                    return;
                }
                let tray = match Tray::new() {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(error = %e, "no tray icon");
                        return;
                    }
                };
                controller
                    .tray_ok
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                tray.refresh(&controller);
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(1000), move || {
                    tray.refresh(&controller);
                    gtk::glib::ControlFlow::Continue
                });
                gtk::main();
            })
            .ok();
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        match Tray::new() {
            Ok(tray) => {
                controller
                    .tray_ok
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                tray.refresh(&controller);
                Some(tray)
            }
            Err(e) => {
                tracing::warn!(error = %e, "no tray icon");
                None
            }
        }
    }
}
