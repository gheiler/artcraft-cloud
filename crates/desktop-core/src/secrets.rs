//! Where the app password and the local admin password are kept.
//!
//! The desktop app stores them in the OS keychain (macOS Keychain, Windows Credential Manager,
//! Secret Service on Linux) through its own [`SecretStore`]. When there is no keychain (a headless
//! Linux box, CI), [`FileSecretStore`] keeps them in a file only the user can read, next to the
//! settings, and the settings window says so.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

pub const SYNC_APP_PASSWORD: &str = "sync-app-password";
pub const LOCAL_ADMIN_PASSWORD: &str = "local-admin-password";

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
    /// Shown in the settings window ("Stored in the macOS Keychain").
    fn describe(&self) -> String;
}

/// Secrets in memory only (tests).
#[derive(Default)]
pub struct MemorySecretStore(Mutex<BTreeMap<String, String>>);

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().map_err(|_| "poisoned")?.get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|_| "poisoned")?
            .insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.0.lock().map_err(|_| "poisoned")?.remove(key);
        Ok(())
    }
    fn describe(&self) -> String {
        "in memory".into()
    }
}

/// A JSON file readable by the user only (0600 on Unix). The fallback when the OS has no keychain.
pub struct FileSecretStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecretStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> BTreeMap<String, String> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec_pretty(map).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("tmp");
        write_private(&tmp, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    // The file sits in the user's own profile folder, which other users cannot read.
    std::fs::write(path, bytes)
}

impl SecretStore for FileSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let _guard = self.lock.lock().map_err(|_| "poisoned")?;
        Ok(self.load().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "poisoned")?;
        let mut map = self.load();
        map.insert(key.into(), value.into());
        self.save(&map)
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "poisoned")?;
        let mut map = self.load();
        if map.remove(key).is_some() {
            self.save(&map)?;
        }
        Ok(())
    }
    fn describe(&self) -> String {
        format!("in {} (no system keychain found)", self.path.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_round_trip_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileSecretStore::new(dir.path().join("s/secrets.json"));
        assert_eq!(store.get("a").unwrap(), None);
        store.set("a", "one").unwrap();
        store.set("b", "two").unwrap();
        assert_eq!(store.get("a").unwrap().as_deref(), Some("one"));
        store.delete("a").unwrap();
        assert_eq!(store.get("a").unwrap(), None);
        assert_eq!(store.get("b").unwrap().as_deref(), Some("two"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("s/secrets.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o077,
                0,
                "secrets file must not be group/world readable"
            );
        }
    }
}
