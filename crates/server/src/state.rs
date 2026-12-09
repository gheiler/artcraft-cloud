use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use rand::RngCore;

use crate::config::Config;
use crate::davlock::DavLocks;
use crate::db::Db;
use crate::error::Error;
use crate::oidc;
use crate::password::hash_password;
use crate::paths::{check_password_policy, display_name_of, normalize_username};
use crate::store::Store;
use crate::throttle::{BasicCache, Throttle};

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub db: Db,
    pub store: Store,
    pub secret: Arc<Vec<u8>>,
    pub throttle: Arc<Throttle>,
    pub basic_cache: Arc<BasicCache>,
    pub dummy_hash: Arc<String>,
    pub registry: Arc<crate::registry::RegistryStore>,
    /// Installs and updates started from the Apps page, by app id.
    pub app_jobs:
        Arc<std::sync::Mutex<std::collections::HashMap<String, artcraft_cloud_types::AppJob>>>,
    pub capabilities: Arc<crate::capability::CapabilityStore>,
    pub dav_locks: Arc<DavLocks>,
    /// The update or rollback started from the Updates page.
    pub update_job: Arc<std::sync::Mutex<Option<artcraft_cloud_types::UpdateJob>>>,
    /// Only one auto-update pass at a time (start, the 6-hour loop, Check now, the toggle).
    pub auto_update_busy: Arc<AtomicBool>,
}

pub struct Boot {
    pub state: AppState,
    pub generated_admin_password: Option<String>,
}

pub fn bootstrap(config: &Config) -> Result<Boot, Error> {
    oidc::reject_if_configured(config.oidc_issuer.as_deref())?;
    tracing::debug!(auth = oidc::active_method(), "local accounts");
    fs::create_dir_all(&config.data_dir)?;
    // Before anything is created in the storage folder: with an S3 bucket, no mount means files
    // would land on this host's disk instead.
    crate::storage::check(config).map_err(Error::Invalid)?;
    let storage = &config.storage_dir;
    fs::create_dir_all(storage.join("files"))?;
    fs::create_dir_all(storage.join("trash"))?;
    fs::create_dir_all(storage.join("tmp"))?;
    // Scratch space for app downloads, which are never someone's files and stay on the host's disk.
    fs::create_dir_all(config.data_dir.join("tmp"))?;
    fs::create_dir_all(config.data_dir.join("apps"))?;
    let db = Db::open(&config.data_dir.join("db.sqlite"))?;
    // The built-in storage is the host's storage folder: when the install mounted a bucket there
    // (cloud-init, docs/storage.md), its label says where, so the row shows the bucket, not the
    // disk. Nothing else comes from the environment: the keys stay with the rclone container, the
    // app never sees them, and further storages are added live in the Storages page.
    if let Some(label) = &config.storage_label {
        db.rename_local_storage_if_untouched(label)?;
    }
    let secret = Arc::new(load_secret(&config.data_dir)?);
    // A small runtime of its own: file work runs on blocking threads, and the S3 storages
    // answer over HTTPS, which needs somewhere to await the responses. ManuallyDrop keeps it
    // alive for the whole process (store.rs): shutting a runtime down from inside another
    // runtime's context would panic.
    let rt = std::mem::ManuallyDrop::new(Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|err| Error::Invalid(format!("could not start the storage runtime: {err}")))?,
    ));
    let dummy_hash = Arc::new(hash_password(
        "artcraft-cloud-timing-pad",
        config.argon_memory_kib,
        config.argon_time,
        config.argon_parallelism,
    )?);
    let store = Store::new(
        db.clone(),
        storage.join("files"),
        storage.join("trash"),
        storage.join("tmp"),
        rt,
        secret.clone(),
    );
    let mut generated = None;
    if db.user_count()? == 0 {
        let username = normalize_username(&config.admin_user)?;
        let (password, was_generated) = match &config.admin_password {
            Some(password) => {
                check_password_policy(password)?;
                (password.clone(), false)
            }
            None => (generate_password(), true),
        };
        let display = display_name_of(None, &username)?;
        let hash = hash_password(
            &password,
            config.argon_memory_kib,
            config.argon_time,
            config.argon_parallelism,
        )?;
        let admin = db.insert_user(&username, &hash, "admin", &display)?;
        store.ensure_home(admin.id)?;
        if was_generated {
            generated = Some(password);
        }
    } else if let Ok(username) = normalize_username(&config.admin_user) {
        if let Some(admin) = db.user_by_username(&username)? {
            store.ensure_home(admin.id)?;
        }
    }
    let state = AppState {
        config: config.clone(),
        db,
        store,
        secret,
        throttle: Arc::new(Throttle::default()),
        basic_cache: Arc::new(BasicCache::default()),
        dummy_hash,
        registry: Arc::new(crate::registry::RegistryStore::new(
            &config.data_dir,
            config.registry.clone(),
        )),
        app_jobs: Arc::default(),
        capabilities: Arc::new(crate::capability::CapabilityStore::new()),
        dav_locks: Arc::new(DavLocks::default()),
        update_job: Arc::default(),
        auto_update_busy: Arc::default(),
    };
    Ok(Boot {
        state,
        generated_admin_password: generated,
    })
}

fn load_secret(data: &Path) -> Result<Vec<u8>, Error> {
    let path = data.join("secret.key");
    if let Ok(bytes) = fs::read(&path) {
        if bytes.len() >= 32 {
            restrict(&path);
            return Ok(bytes);
        }
    }
    let mut bytes = vec![0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    fs::write(&path, &bytes)?;
    restrict(&path);
    Ok(bytes)
}

/// Owner-only: it also unlocks the secrets sealed in the database (`vault`).
fn restrict(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut raw = [0u8; 20];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    raw.into_iter()
        .map(|byte| ALPHABET[(byte as usize) % ALPHABET.len()] as char)
        .collect()
}

/// First line of the banner [`print_generated_password`] writes. The docs (README.md,
/// compose.yaml, the Helm NOTES.txt, the Kubernetes manifest) find the password with
/// `grep -A2 "first admin account"`; the tests below check that every documented command still
/// matches this text, so change them together.
const FIRST_ADMIN_BANNER: &str = "artcraftCloud created the first admin account.";

fn generated_password_banner(password: &str) -> String {
    format!(
        "\n{FIRST_ADMIN_BANNER}\n  username: (ARTCRAFT_ADMIN_USER, default admin)\n  password: {password}\n\
         Change it after signing in. It is not written to the database in clear text.\n\n"
    )
}

/// Written to stderr: `docker logs` keeps a container's stderr apart, so the documented
/// `docker logs … 2>&1 | grep` needs the `2>&1`.
pub fn print_generated_password(password: &str) {
    eprint!("{}", generated_password_banner(password));
}

#[cfg(test)]
mod tests {
    use super::{generated_password_banner, FIRST_ADMIN_BANNER};
    use std::path::{Path, PathBuf};

    /// The text the documented `… logs … | grep -A2 "…"` commands search for.
    const FIRST_ADMIN_LOG_GREP: &str = "first admin account";

    /// What `grep -A2 <pattern>` prints for `text` (no separators: the banner matches once).
    fn grep_a2<'a>(text: &'a str, pattern: &str) -> Vec<&'a str> {
        let lines: Vec<&str> = text.lines().collect();
        let mut out = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if line.contains(pattern) {
                out.extend(lines[i..lines.len().min(i + 3)].iter().copied());
            }
        }
        out
    }

    #[test]
    fn documented_grep_finds_the_password() {
        assert!(FIRST_ADMIN_BANNER.contains(FIRST_ADMIN_LOG_GREP));
        let banner = generated_password_banner("Xy7pass");
        let found = grep_a2(&banner, FIRST_ADMIN_LOG_GREP);
        assert_eq!(found.first(), Some(&FIRST_ADMIN_BANNER));
        assert!(
            found.iter().any(|line| line.contains("password: Xy7pass")),
            "grep -A2 \"{FIRST_ADMIN_LOG_GREP}\" misses the password line: {found:?}"
        );
    }

    fn doc_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                doc_files(&path, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("md" | "yaml" | "yml" | "txt" | "tpl" | "sh")
            ) {
                out.push(path);
            }
        }
    }

    /// Every `… logs … | grep …` in the docs and deploy files searches for the banner, and the
    /// Docker / Podman ones merge stderr (where the banner goes) into the pipe.
    #[test]
    fn documented_log_greps_match_the_banner() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = vec![root.join("README.md"), root.join("compose.yaml")];
        doc_files(&root.join("docs"), &mut files);
        doc_files(&root.join("deploy"), &mut files);
        let wanted = format!("grep -A2 \"{FIRST_ADMIN_LOG_GREP}\"");
        let mut checked = 0;
        let mut problems = Vec::new();
        for file in &files {
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            for (n, line) in text.lines().enumerate() {
                let Some((before, after)) = line.split_once("| grep") else {
                    continue;
                };
                if !before.contains(" logs ") {
                    continue;
                }
                checked += 1;
                let at = format!(
                    "{}:{}",
                    file.strip_prefix(&root).unwrap_or(file).display(),
                    n + 1
                );
                if !format!("| grep{after}").contains(&wanted) {
                    problems.push(format!("{at}: use {wanted}: {line}"));
                }
                let container_cli = before.contains("docker") || before.contains("podman");
                if container_cli && !before.contains("2>&1") {
                    problems.push(format!(
                        "{at}: the banner is on stderr, add 2>&1 before the pipe: {line}"
                    ));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "documented log greps:\n{}",
            problems.join("\n")
        );
        assert!(
            checked >= 4,
            "found only {checked} documented log greps; did the docs move?"
        );
    }
}
