//! artcraftCloud server: one process for accounts, files, sharing, WebDAV and
//! the static Crafting App builds.

pub mod apps;
mod archive;
mod capability;
mod config;
mod davlock;
mod db;
mod error;
mod http;
mod library;
mod mail_setup;
mod manifest;
mod oidc;
mod password;
mod paths;
pub mod registry;
pub mod s3;
pub mod sideload;
mod sniff;
mod stalwart;
mod state;
mod static_files;
mod storage;
mod store;
mod throttle;
pub mod updates;
mod vault;
mod webdav;

pub use config::{Config, CookieSecure};
pub use db::{Account, Db};
pub use error::Error;
pub use manifest::{
    current_dir, read_manifest, version_dir, write_manifest, InstalledApp, Manifest, SideloadMeta,
    SideloadSource,
};
pub use password::hash_password;
pub use paths::{check_password_policy, normalize_username};
pub use state::{bootstrap, print_generated_password, AppState, Boot};
pub use storage::StorageKind;

pub fn router(state: AppState) -> axum::Router {
    http::router(state)
}

pub async fn serve(state: AppState, listen: std::net::SocketAddr) -> Result<(), std::io::Error> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    serve_until(state, listener, shutdown_signal()).await
}

/// Serve on an already bound listener until `shutdown` resolves, then finish the requests in
/// flight and stop the background loops. `serve` uses it with Ctrl-C/SIGTERM; artcraftCloud
/// Desktop runs the server inside its own process and stops it from its Stop button.
pub async fn serve_until(
    state: AppState,
    listener: tokio::net::TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let listen = listener.local_addr()?;
    tracing::info!(%listen, "artcraftCloud listening");
    let loops = [
        // Mailbox password changes that could not reach the mail server are retried from here.
        tokio::spawn(http::mail::retry_loop(state.clone())),
        // The app registry, its blocks, auto-updates, and the default apps of a new install.
        tokio::spawn(http::apps::apps_loop(state.clone())),
        // Items that have been in the trash longer than ARTCRAFT_TRASH_DAYS are removed for good.
        tokio::spawn(library::trash_loop(state.clone())),
    ];
    let result = axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await;
    for task in &loops {
        task.abort();
    }
    for task in loops {
        let _ = task.await;
    }
    result
}

/// Connect the mail server outside the web UI (`artcraft-cloud mail connect`); returns what is
/// stored, without the secret.
pub async fn mail_connect(
    state: &AppState,
    update: artcraft_cloud_types::MailConfigUpdate,
) -> Result<artcraft_cloud_types::MailConfig, String> {
    http::mail::connect(state, &update)
        .await
        .map_err(|err| err.message)
}

/// Fetch the registry, apply its blocks and fetch icons (`artcraft-cloud apps registry refresh`).
pub async fn registry_refresh(state: &AppState) -> Result<(), String> {
    http::apps::refresh_and_enforce(state).await
}

/// The Apps page's view (`artcraft-cloud apps list` / `apps registry show`).
pub fn apps_view(state: &AppState) -> artcraft_cloud_types::AdminApps {
    http::apps::admin_view(state)
}

/// Forget the stored mail connection and store the choice "off" (`artcraft-cloud mail
/// disconnect`, used by the host helper when the super admin turns mail off). Mailboxes stay.
pub fn mail_disconnect(state: &AppState) -> Result<(), String> {
    mail_setup::turn_off(state).map_err(|err| err.to_string())
}

/// Check the stored mail connection (`artcraft-cloud mail test`).
pub async fn mail_test(state: &AppState) -> Result<artcraft_cloud_types::MailTest, String> {
    http::mail::test_stored(state)
        .await
        .map_err(|err| err.message)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests;
