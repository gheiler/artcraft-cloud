//! What the settings window saves (`settings.json` in the OS config folder). Passwords are never
//! in this file; they go to a [`crate::secrets::SecretStore`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    /// The first-run screen was answered.
    pub onboarded: bool,
    /// "Connect to a server": two-way sync.
    pub use_sync: bool,
    /// "Run on this computer": the local server.
    pub use_server: bool,
    pub sync: SyncSettings,
    pub server: ServerSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SyncSettings {
    /// The server's address as typed (`https://cloud.example.com`); `/dav/` is added.
    pub server_url: String,
    pub username: String,
    /// The local folder the synced folders go in.
    pub local_folder: Option<PathBuf>,
    /// Remote folders to sync (`Photos`, `Work/Clients`), each into a folder of the same name
    /// under `local_folder`. Empty: everything, straight into `local_folder`.
    pub folders: Vec<String>,
    pub paused: bool,
    /// Seconds between checks of the server for changes (local changes sync right away).
    pub poll_secs: u64,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            username: String::new(),
            local_folder: None,
            folders: Vec::new(),
            paused: false,
            poll_secs: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ServerSettings {
    /// Start the server when the app opens.
    pub auto_start: bool,
    /// Preferred port; a free one is picked when it is taken.
    pub port: u16,
    /// Listen on every network interface so phones and other computers at home can connect.
    pub allow_lan: bool,
    /// Where the server keeps its database, apps and files. None: the app's data folder.
    pub data_dir: Option<PathBuf>,
    /// The address people use from outside (a Tailscale or Cloudflare Tunnel URL), if any.
    pub public_url: String,
    /// A mail server (Stalwart) to suggest in Settings › Mail. Empty: mail stays off.
    pub mail_url: String,
    /// Open artcraftCloud Desktop when you sign in to the computer.
    pub start_at_login: bool,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            auto_start: true,
            port: 8080,
            allow_lan: false,
            data_dir: None,
            public_url: String::new(),
            mail_url: String::new(),
            start_at_login: false,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

/// The app's folders: `~/Library/Application Support/artcraftCloud` on macOS,
/// `%APPDATA%\artcraftCloud` on Windows, `~/.config/artcraftcloud` + `~/.local/share/artcraftcloud`
/// on Linux. `ARTCRAFT_DESKTOP_HOME` puts everything in one folder instead (tests, portable use).
#[derive(Debug, Clone)]
pub struct AppDirs {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl AppDirs {
    pub fn detect() -> Result<Self, String> {
        if let Some(home) = std::env::var_os("ARTCRAFT_DESKTOP_HOME").filter(|v| !v.is_empty()) {
            return Ok(Self::in_folder(PathBuf::from(home)));
        }
        let dirs = directories::ProjectDirs::from("dev", "artcraft", "artcraftCloud")
            .ok_or("no home folder")?;
        Ok(Self {
            config: dirs.config_dir().to_path_buf(),
            data: dirs.data_local_dir().to_path_buf(),
        })
    }

    pub fn in_folder(root: PathBuf) -> Self {
        Self {
            config: root.join("config"),
            data: root.join("data"),
        }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config.join("settings.json")
    }
    pub fn secrets_file(&self) -> PathBuf {
        self.config.join("secrets.json")
    }
    pub fn sync_state(&self) -> PathBuf {
        self.data.join("sync-state.sqlite")
    }
    pub fn server_data(&self, settings: &ServerSettings) -> PathBuf {
        settings
            .data_dir
            .clone()
            .unwrap_or_else(|| self.data.join("server"))
    }
    /// Where the sync folder goes when none was chosen: `~/artcraftCloud`.
    pub fn default_sync_folder() -> Option<PathBuf> {
        directories::UserDirs::new().map(|d| d.home_dir().join("artcraftCloud"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c/settings.json");
        let loaded = Settings::load(&path);
        assert_eq!(loaded, Settings::default());
        assert_eq!(loaded.server.port, 8080);
        assert!(!loaded.server.allow_lan, "local only by default");
        assert!(loaded.server.mail_url.is_empty(), "mail off by default");
        let mut s = Settings {
            use_sync: true,
            ..Default::default()
        };
        s.sync.folders = vec!["Photos".into()];
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        // Unknown and missing fields are fine (older and newer app versions).
        std::fs::write(&path, r#"{"use_server":true,"later":1}"#).unwrap();
        let partial = Settings::load(&path);
        assert!(partial.use_server);
        assert_eq!(partial.sync.poll_secs, 30);
    }
}
