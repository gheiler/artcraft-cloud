//! artcraftCloud Desktop: one app, two modes (docs/desktop.md).
//!
//! - Connect to a server: two-way sync of chosen folders over WebDAV (#27).
//! - Run on this computer: the artcraftCloud server in this process on 127.0.0.1 (#26).
//!
//! `--hidden` starts in the tray (used by "open at login").

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod controller;
mod secrets;
mod tray;

use artcraft_cloud_desktop_core::settings::AppDirs;

fn main() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ARTCRAFT_LOG")
                .unwrap_or_else(|_| "info,hyper=warn,reqwest=warn".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().collect();
    let hidden = args.iter().any(|a| a == "--hidden");
    let tab = std::env::var("ARTCRAFT_DESKTOP_TAB")
        .ok()
        .and_then(|t| match t.as_str() {
            "welcome" => Some(app::Tab::Welcome),
            "sync" => Some(app::Tab::Sync),
            "server" => Some(app::Tab::Server),
            "about" => Some(app::Tab::About),
            _ => None,
        });

    let dirs = AppDirs::detect()?;
    let secrets = secrets::KeyringStore::best(dirs.secrets_file());
    let controller = controller::Controller::new(dirs, secrets)?;

    let (rgba, size) = tray::icon_rgba(controller::Light::Good);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("artcraftCloud")
            .with_app_id("artcraft-cloud-desktop")
            .with_inner_size([640.0, 720.0])
            .with_min_inner_size([480.0, 420.0])
            .with_icon(eframe::egui::IconData {
                rgba,
                width: size,
                height: size,
            }),
        ..Default::default()
    };
    let for_app = controller.clone();
    let result = eframe::run_native(
        "artcraftCloud",
        options,
        Box::new(move |cc| Ok(Box::new(app::DesktopApp::new(cc, for_app, hidden, tab)))),
    );
    // Also when the window system went away without on_exit.
    controller.shutdown();
    result.map_err(|e| e.to_string())
}
