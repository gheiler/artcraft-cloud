//! Passwords in the OS keychain: macOS Keychain, Windows Credential Manager, the Secret Service
//! (GNOME Keyring, KWallet) on Linux. Without one, a private file next to the settings.

use artcraft_cloud_desktop_core::secrets::{FileSecretStore, SecretStore};

const SERVICE: &str = "artcraftCloud Desktop";

pub struct KeyringStore;

impl KeyringStore {
    /// The keychain if it answers, else the file.
    pub fn best(fallback: std::path::PathBuf) -> Box<dyn SecretStore> {
        if std::env::var_os("ARTCRAFT_DESKTOP_NO_KEYRING").is_some() {
            return Box::new(FileSecretStore::new(fallback));
        }
        match keyring::Entry::new(SERVICE, "probe").and_then(|e| e.get_password()) {
            Ok(_) | Err(keyring::Error::NoEntry) => Box::new(KeyringStore),
            Err(err) => {
                tracing::warn!(error = %err, "no usable keychain; keeping passwords in a private file");
                Box::new(FileSecretStore::new(fallback))
            }
        }
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        match keyring::Entry::new(SERVICE, key).and_then(|e| e.get_password()) {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(SERVICE, key)
            .and_then(|e| e.set_password(value))
            .map_err(|e| e.to_string())
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        match keyring::Entry::new(SERVICE, key).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn describe(&self) -> String {
        if cfg!(target_os = "macos") {
            "in the macOS Keychain".into()
        } else if cfg!(windows) {
            "in Windows Credential Manager".into()
        } else {
            "in the system keyring (Secret Service)".into()
        }
    }
}
