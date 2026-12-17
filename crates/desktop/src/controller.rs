//! Everything the window and the tray do, in one place both can call from any thread.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artcraft_cloud_desktop_core::dav::{web_url, DavClient};
use artcraft_cloud_desktop_core::local::{
    generate_admin_password, LocalServer, LocalServerOptions,
};
use artcraft_cloud_desktop_core::secrets::{SecretStore, LOCAL_ADMIN_PASSWORD, SYNC_APP_PASSWORD};
use artcraft_cloud_desktop_core::settings::{AppDirs, Settings};
use artcraft_cloud_desktop_core::sync::{StateDb, SyncConfig, SyncHandle, SyncStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    Stopped,
    Starting,
    Running {
        url: String,
        lan_url: Option<String>,
    },
    Stopping,
    Failed(String),
}

impl ServerState {
    pub fn label(&self) -> String {
        match self {
            ServerState::Stopped => "Stopped".into(),
            ServerState::Starting => "Starting…".into(),
            ServerState::Running { url, .. } => format!("Running at {url}"),
            ServerState::Stopping => "Stopping…".into(),
            ServerState::Failed(e) => format!("Could not start: {e}"),
        }
    }
}

/// The colour of the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Off,
    Good,
    Busy,
    Warn,
    Bad,
}

struct Inner {
    settings: Settings,
    server: Option<LocalServer>,
    server_state: ServerState,
    sync: Option<SyncHandle>,
    sync_error: Option<String>,
}

pub struct Controller {
    pub rt: tokio::runtime::Runtime,
    pub dirs: AppDirs,
    pub secrets: Box<dyn SecretStore>,
    state_db: Arc<StateDb>,
    inner: Mutex<Inner>,
    pub shell_dir: Option<PathBuf>,
    pub tray_ok: std::sync::atomic::AtomicBool,
    pub quitting: std::sync::atomic::AtomicBool,
}

impl Controller {
    pub fn new(dirs: AppDirs, secrets: Box<dyn SecretStore>) -> Result<Arc<Self>, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("artcraft-desktop")
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let settings = Settings::load(&dirs.settings_file());
        let state_db = Arc::new(StateDb::open(&dirs.sync_state())?);
        Ok(Arc::new(Self {
            rt,
            secrets,
            state_db,
            inner: Mutex::new(Inner {
                settings,
                server: None,
                server_state: ServerState::Stopped,
                sync: None,
                sync_error: None,
            }),
            shell_dir: find_shell_dir(),
            dirs,
            tray_ok: Default::default(),
            quitting: Default::default(),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub fn save_settings(&self, settings: Settings) -> Result<(), String> {
        settings.save(&self.dirs.settings_file())?;
        self.lock().settings = settings;
        Ok(())
    }

    /// What to start when the app opens.
    pub fn autostart(self: &Arc<Self>) {
        let s = self.settings();
        if s.use_server && s.server.auto_start {
            self.start_server();
        }
        if s.use_sync && self.sync_ready() {
            if let Err(e) = self.start_sync() {
                self.lock().sync_error = Some(e);
            }
        }
    }

    // ---- local server (#26) ----

    pub fn server_state(&self) -> ServerState {
        self.lock().server_state.clone()
    }

    pub fn server_url(&self) -> Option<String> {
        match self.server_state() {
            ServerState::Running { url, .. } => Some(url),
            _ => None,
        }
    }

    /// The admin password made on the first start (shown in the window until changed on the web).
    pub fn admin_password(&self) -> Option<String> {
        self.secrets.get(LOCAL_ADMIN_PASSWORD).ok().flatten()
    }

    pub fn start_server(self: &Arc<Self>) {
        {
            let mut inner = self.lock();
            if matches!(
                inner.server_state,
                ServerState::Starting | ServerState::Running { .. }
            ) {
                return;
            }
            inner.server_state = ServerState::Starting;
        }
        let me = self.clone();
        self.rt.spawn(async move {
            let result = me.start_server_inner().await;
            let mut inner = me.lock();
            match result {
                Ok(server) => {
                    inner.server_state = ServerState::Running {
                        url: server.url(),
                        lan_url: server.lan_url(),
                    };
                    inner.server = Some(server);
                }
                Err(e) => {
                    tracing::error!(error = %e, "local server did not start");
                    inner.server_state = ServerState::Failed(e);
                }
            }
        });
    }

    async fn start_server_inner(&self) -> Result<LocalServer, String> {
        let settings = self.settings().server;
        let admin_password = match self.secrets.get(LOCAL_ADMIN_PASSWORD)? {
            Some(p) => p,
            None => {
                let p = generate_admin_password();
                self.secrets.set(LOCAL_ADMIN_PASSWORD, &p)?;
                p
            }
        };
        let shell_dir = self
            .shell_dir
            .clone()
            .unwrap_or_else(|| self.dirs.data.join("shell-missing"));
        LocalServer::start(LocalServerOptions {
            data_dir: self.dirs.server_data(&settings),
            port: settings.port,
            allow_lan: settings.allow_lan,
            shell_dir,
            admin_user: "admin".into(),
            admin_password,
            public_url: Some(settings.public_url.trim().to_string()).filter(|s| !s.is_empty()),
            mail_url: Some(settings.mail_url.trim().to_string()).filter(|s| !s.is_empty()),
            skip_app_sync: std::env::var("ARTCRAFT_SKIP_APP_SYNC").is_ok_and(|v| v == "1"),
        })
        .await
    }

    pub fn stop_server(self: &Arc<Self>) {
        let server = {
            let mut inner = self.lock();
            let server = inner.server.take();
            inner.server_state = if server.is_some() {
                ServerState::Stopping
            } else {
                ServerState::Stopped
            };
            server
        };
        if let Some(server) = server {
            let me = self.clone();
            self.rt.spawn(async move {
                if let Err(e) = server.stop().await {
                    tracing::warn!(error = %e, "local server stop");
                }
                me.lock().server_state = ServerState::Stopped;
            });
        }
    }

    pub fn restart_server(self: &Arc<Self>) {
        let server = self.lock().server.take();
        let me = self.clone();
        self.lock().server_state = ServerState::Stopping;
        self.rt.spawn(async move {
            if let Some(server) = server {
                let _ = server.stop().await;
            }
            me.lock().server_state = ServerState::Stopped;
            me.start_server();
        });
    }

    // ---- sync (#27) ----

    pub fn sync_ready(&self) -> bool {
        let s = self.settings().sync;
        !s.server_url.trim().is_empty()
            && !s.username.trim().is_empty()
            && s.local_folder.is_some()
            && self.secrets.get(SYNC_APP_PASSWORD).ok().flatten().is_some()
    }

    pub fn sync_status(&self) -> SyncStatus {
        let inner = self.lock();
        match (&inner.sync, &inner.sync_error) {
            (Some(h), _) => h.status(),
            (None, Some(e)) => SyncStatus::Error(e.clone()),
            (None, None) => SyncStatus::Stopped,
        }
    }

    pub fn sync_running(&self) -> bool {
        self.lock().sync.is_some()
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.lock()
            .sync
            .as_ref()
            .map(|h| h.conflicts())
            .unwrap_or_default()
    }

    pub fn start_sync(&self) -> Result<(), String> {
        self.stop_sync();
        let s = self.settings().sync;
        let password = self
            .secrets
            .get(SYNC_APP_PASSWORD)?
            .ok_or("no app password saved")?;
        let local_folder = s.local_folder.clone().ok_or("choose a local folder")?;
        let _guard = self.rt.enter();
        let handle = SyncHandle::spawn(
            self.rt.handle(),
            SyncConfig {
                server_url: s.server_url.clone(),
                username: s.username.clone(),
                password,
                local_folder,
                folders: s.folders.clone(),
                poll: Duration::from_secs(s.poll_secs.max(5)),
                start_paused: s.paused,
            },
            self.state_db.clone(),
        )?;
        let mut inner = self.lock();
        inner.sync = Some(handle);
        inner.sync_error = None;
        Ok(())
    }

    pub fn stop_sync(&self) {
        let handle = self.lock().sync.take();
        if let Some(handle) = handle {
            self.rt.block_on(handle.stop());
        }
    }

    pub fn sync_now(&self) {
        if let Some(h) = &self.lock().sync {
            h.sync_now();
        }
    }

    pub fn toggle_pause(&self) {
        let mut settings = self.settings();
        settings.sync.paused = !settings.sync.paused;
        let paused = settings.sync.paused;
        let _ = self.save_settings(settings);
        if let Some(h) = &self.lock().sync {
            if paused {
                h.pause()
            } else {
                h.resume()
            }
        }
    }

    /// Check an address, username and app password against the server's `/dav/`; returns the
    /// server's top-level folders for the folder picker.
    pub fn check_account(
        &self,
        server: &str,
        user: &str,
        password: &str,
    ) -> Result<Vec<String>, String> {
        let client = DavClient::new(server, user, password)?;
        self.rt.block_on(async {
            let listed = tokio::time::timeout(Duration::from_secs(20), client.list(""))
                .await
                .map_err(|_| "the server did not answer in 20 s".to_string())?
                .map_err(|e| e.to_string())?;
            let mut folders: Vec<String> = listed
                .into_iter()
                .filter(|e| e.is_dir)
                .map(|e| e.path)
                .collect();
            folders.sort_by_key(|f| f.to_lowercase());
            Ok(folders)
        })
    }

    pub fn save_app_password(&self, password: &str) -> Result<(), String> {
        self.secrets.set(SYNC_APP_PASSWORD, password)
    }

    pub fn has_app_password(&self) -> bool {
        self.secrets.get(SYNC_APP_PASSWORD).ok().flatten().is_some()
    }

    pub fn sign_out(&self) -> Result<(), String> {
        self.stop_sync();
        self.secrets.delete(SYNC_APP_PASSWORD)
    }

    // ---- shared ----

    pub fn web_ui_url(&self) -> Option<String> {
        let s = self.settings();
        if s.use_sync && !s.sync.server_url.trim().is_empty() {
            if let Ok(base) = artcraft_cloud_desktop_core::dav::dav_base_url(&s.sync.server_url) {
                return Some(web_url(&base));
            }
        }
        self.server_url()
    }

    pub fn open_web_ui(&self) {
        if let Some(url) = self.web_ui_url() {
            let _ = open::that_detached(url);
        }
    }

    pub fn open_sync_folder(&self) {
        if let Some(folder) = self.settings().sync.local_folder {
            let _ = std::fs::create_dir_all(&folder);
            let _ = open::that_detached(folder);
        }
    }

    pub fn set_start_at_login(&self, on: bool) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let launcher = auto_launch::AutoLaunchBuilder::new()
            .set_app_name("artcraftCloud Desktop")
            .set_app_path(&exe.to_string_lossy())
            .set_args(&["--hidden"])
            .set_use_launch_agent(true)
            .build()
            .map_err(|e| e.to_string())?;
        if on {
            launcher.enable()
        } else {
            launcher.disable()
        }
        .map_err(|e| e.to_string())?;
        let mut settings = self.settings();
        settings.server.start_at_login = on;
        self.save_settings(settings)
    }

    /// One line for the tray tooltip and the colour of its icon.
    pub fn summary(&self) -> (String, Light) {
        let s = self.settings();
        let mut parts = Vec::new();
        let mut light = Light::Off;
        if s.use_sync {
            let status = self.sync_status();
            light = match &status {
                SyncStatus::Idle { problems: 0, .. } => Light::Good,
                SyncStatus::Idle { .. } | SyncStatus::Paused | SyncStatus::Offline(_) => {
                    Light::Warn
                }
                SyncStatus::Syncing { .. } | SyncStatus::Starting => Light::Busy,
                SyncStatus::Error(_) => Light::Bad,
                SyncStatus::Stopped => Light::Off,
            };
            parts.push(format!("Sync: {}", status.label()));
        }
        if s.use_server {
            let state = self.server_state();
            let server_light = match &state {
                ServerState::Running { .. } => Light::Good,
                ServerState::Starting | ServerState::Stopping => Light::Busy,
                ServerState::Failed(_) => Light::Bad,
                ServerState::Stopped => Light::Off,
            };
            if light == Light::Off || server_light == Light::Bad {
                light = server_light;
            }
            parts.push(format!("Server: {}", state.label()));
        }
        if parts.is_empty() {
            parts.push("Not set up yet".into());
        }
        (parts.join("\n"), light)
    }

    /// Stop syncing and the server before the process ends (finishes the file in flight).
    pub fn shutdown(&self) {
        self.quitting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.stop_sync();
        let server = self.lock().server.take();
        if let Some(server) = server {
            let _ = self.rt.block_on(server.stop());
        }
        self.lock().server_state = ServerState::Stopped;
    }
}

/// The web UI's files: `ARTCRAFT_SHELL_DIR`, `shell/` next to the program (Windows, Linux
/// tarball), `Contents/Resources/shell` in the macOS app, `share/artcraft-cloud-desktop/shell`
/// for a Linux install, or the workspace's `crates/shell/dist` in a development build.
pub fn find_shell_dir() -> Option<PathBuf> {
    let has_index = |p: &PathBuf| p.join("index.html").is_file();
    if let Some(dir) = std::env::var_os("ARTCRAFT_SHELL_DIR").map(PathBuf::from) {
        return Some(dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin) = exe.parent() {
            for candidate in [
                bin.join("shell"),
                bin.join("../Resources/shell"),
                bin.join("../share/artcraft-cloud-desktop/shell"),
            ] {
                if has_index(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shell/dist");
    has_index(&dev).then_some(dev)
}
