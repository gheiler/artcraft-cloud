use std::net::SocketAddr;
use std::path::PathBuf;

use crate::error::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieSecure {
    Auto,
    Yes,
    No,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    /// Where people's files, their trash and upload scratch space live (`ARTCRAFT_STORAGE_DIR`):
    /// `files/`, `trash/` and `tmp/` sit inside it. Unset: the data folder. With an S3 bucket it
    /// is the folder the bucket is mounted on (docs/storage.md); the database stays in `data_dir`.
    pub storage_dir: PathBuf,
    /// `ARTCRAFT_STORAGE`: `local` (default) or `s3`, which says the storage folder is an S3
    /// bucket mounted with rclone. The server then refuses to run while nothing is mounted there,
    /// so a lost mount never turns into files on the host's disk.
    pub storage_kind: crate::storage::StorageKind,
    /// What the admin page shows next to the storage kind (`ARTCRAFT_STORAGE_LABEL`), for example
    /// `s3.example.com / my-bucket`. Never a key.
    pub storage_label: Option<String>,
    pub listen: SocketAddr,
    pub shell_dir: PathBuf,
    pub public_url: Option<String>,
    pub admin_user: String,
    pub admin_password: Option<String>,
    pub cookie_secure: CookieSecure,
    pub session_ttl_secs: i64,
    pub skip_app_sync: bool,
    pub max_upload_bytes: u64,
    /// Days a deleted item stays in the trash (`ARTCRAFT_TRASH_DAYS`, 30); 0 keeps it until it is deleted by hand.
    pub trash_days: u32,
    pub argon_memory_kib: u32,
    pub argon_time: u32,
    pub argon_parallelism: u32,
    pub oidc_issuer: Option<String>,
    /// Mail was turned on at deploy time (`ARTCRAFT_MAIL=1`): seeds the stored mail choice.
    pub mail_enabled_env: bool,
    /// Mail server base URL to suggest in Settings › Mail (`ARTCRAFT_MAIL_URL`).
    pub mail_url: Option<String>,
    /// Give every person a mailbox without being asked (`ARTCRAFT_MAIL_AUTO`, default on): new
    /// people when they are made, everyone else at their next sign-in or first MailCraft open.
    pub mail_auto: bool,
    /// The domain those mailboxes go on (`ARTCRAFT_MAIL_DOMAIN`). Unset: the only domain the mail
    /// server serves, or the one of `ARTCRAFT_PUBLIC_URL` when it serves several.
    pub mail_domain: Option<String>,
    /// Where the app registry comes from and the keys it must be signed with.
    pub registry: crate::registry::RegistryConfig,
    /// What a registry block does to an installed version (`ARTCRAFT_BLOCKED_APPS`).
    pub blocked_apps: crate::apps::BlockAction,
    /// Optional second origin for sideloaded apps (`ARTCRAFT_APPS_URL`). Unset: same host, sandboxed.
    pub apps_url: Option<String>,
}

impl Config {
    pub fn from_env() -> Result<Self, Error> {
        Self::from_vars(|key| std::env::var(key).ok())
    }

    /// The configuration `from_env` builds, with the variables looked up through `var` instead of
    /// the process environment. artcraftCloud Desktop uses it to run the server in its own process
    /// from its settings window (no environment variables to set or leak into child processes).
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let env_path = |key: &str| var(key).filter(|s| !s.is_empty()).map(PathBuf::from);
        let data_dir = env_path("ARTCRAFT_DATA")
            .or_else(|| env_path("ARTCRAFT_DATA_DIR"))
            .unwrap_or_else(|| PathBuf::from("data"));
        let storage_dir = env_path("ARTCRAFT_STORAGE_DIR").unwrap_or_else(|| data_dir.clone());
        let storage_kind = crate::storage::StorageKind::parse(var("ARTCRAFT_STORAGE").as_deref())?;
        let storage_label = var("ARTCRAFT_STORAGE_LABEL")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let listen = var("ARTCRAFT_LISTEN")
            .unwrap_or_else(|| "0.0.0.0:8080".into())
            .parse::<SocketAddr>()
            .map_err(|_| Error::Invalid("ARTCRAFT_LISTEN is not a socket address".into()))?;
        let shell_dir =
            env_path("ARTCRAFT_SHELL_DIR").unwrap_or_else(|| PathBuf::from("crates/shell/dist"));
        let public_url = var("ARTCRAFT_PUBLIC_URL").filter(|s| !s.is_empty());
        let admin_user = var("ARTCRAFT_ADMIN_USER").unwrap_or_else(|| "admin".into());
        let admin_password = var("ARTCRAFT_ADMIN_PASSWORD").filter(|s| !s.is_empty());
        let cookie_secure = match var("ARTCRAFT_COOKIE_SECURE").as_deref() {
            Some("1") | Some("true") | Some("yes") => CookieSecure::Yes,
            Some("0") | Some("false") | Some("no") => CookieSecure::No,
            _ => CookieSecure::Auto,
        };
        let session_ttl_secs = var("ARTCRAFT_SESSION_HOURS")
            .and_then(|h| h.parse::<i64>().ok())
            .filter(|h| *h > 0)
            .map(|h| h.saturating_mul(3600))
            .unwrap_or(14 * 24 * 3600);
        let skip_app_sync = matches!(
            var("ARTCRAFT_SKIP_APP_SYNC").as_deref(),
            Some("1") | Some("true") | Some("yes")
        );
        let max_upload_bytes = var("ARTCRAFT_MAX_UPLOAD_MB")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(512 * 1024 * 1024);
        let trash_days = var("ARTCRAFT_TRASH_DAYS")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map(|d| d.min(3650))
            .unwrap_or(30);
        let oidc_issuer = var("ARTCRAFT_OIDC_ISSUER").filter(|s| !s.is_empty());
        let mail_enabled_env = matches!(
            var("ARTCRAFT_MAIL").as_deref().map(str::trim),
            Some("1") | Some("true") | Some("yes")
        );
        let mail_url = var("ARTCRAFT_MAIL_URL").filter(|s| !s.is_empty());
        let mail_auto = !matches!(
            var("ARTCRAFT_MAIL_AUTO").as_deref(),
            Some("0") | Some("false") | Some("no")
        );
        let mail_domain =
            var("ARTCRAFT_MAIL_DOMAIN").and_then(|d| crate::http::mail::normalize_domain(&d));
        let apps_url = parse_apps_url(
            var("ARTCRAFT_APPS_URL"),
            public_url.as_deref(),
            listen.port(),
        );
        Ok(Self {
            data_dir,
            storage_dir,
            storage_kind,
            storage_label,
            listen,
            shell_dir,
            public_url,
            admin_user,
            admin_password,
            cookie_secure,
            session_ttl_secs,
            skip_app_sync,
            max_upload_bytes,
            trash_days,
            argon_memory_kib: 19 * 1024,
            argon_time: 2,
            argon_parallelism: 1,
            oidc_issuer,
            mail_enabled_env,
            mail_url,
            mail_auto,
            mail_domain,
            registry: crate::registry::RegistryConfig::from_env(),
            blocked_apps: crate::apps::BlockAction::from_env(),
            apps_url,
        })
    }

    pub fn for_tests(data: &std::path::Path) -> Self {
        Self {
            data_dir: data.to_path_buf(),
            storage_dir: data.to_path_buf(),
            storage_kind: crate::storage::StorageKind::Local,
            storage_label: None,
            listen: "127.0.0.1:0".parse().expect("addr"),
            shell_dir: data.join("shell"),
            public_url: None,
            admin_user: "admin".into(),
            admin_password: Some("admin-password-test".into()),
            cookie_secure: CookieSecure::No,
            session_ttl_secs: 3600,
            skip_app_sync: true,
            max_upload_bytes: 8 * 1024 * 1024,
            trash_days: 30,
            argon_memory_kib: 8,
            argon_time: 1,
            argon_parallelism: 1,
            oidc_issuer: None,
            mail_enabled_env: false,
            mail_url: None,
            mail_auto: true,
            mail_domain: None,
            registry: crate::registry::RegistryConfig::builtin(),
            blocked_apps: crate::apps::BlockAction::Security,
            // Same-domain sandbox is the default; tests that want a second host set this.
            apps_url: None,
        }
    }

    pub fn cookie_is_secure(&self) -> bool {
        match self.cookie_secure {
            CookieSecure::Yes => true,
            CookieSecure::No => false,
            CookieSecure::Auto => self
                .public_url
                .as_deref()
                .is_some_and(|url| url.starts_with("https://")),
        }
    }

    /// Origin isolated apps are served from, with no trailing slash.
    pub fn apps_origin(&self) -> Option<&str> {
        self.apps_url.as_deref()
    }

    /// The shell's public origin, when `ARTCRAFT_PUBLIC_URL` is set.
    pub fn public_origin(&self) -> Option<String> {
        self.public_url
            .as_deref()
            .and_then(|url| origin_of(url).ok())
    }

    pub fn is_apps_host(&self, host: &str) -> bool {
        let Some(apps) = self.apps_url.as_deref() else {
            return false;
        };
        host_matches(apps, host)
    }
}

/// `ARTCRAFT_APPS_URL` if set. Unset or empty leaves sideloaded apps on the main host
/// (sandboxed iframes, no second hostname). This is optional extra origin isolation.
fn parse_apps_url(
    explicit: Option<String>,
    _public_url: Option<&str>,
    _listen_port: u16,
) -> Option<String> {
    let value = explicit?;
    let value = value.trim();
    if value.is_empty() || value == "off" || value == "0" {
        return None;
    }
    origin_of(value).ok()
}

/// Scheme + host[+port], no path, or an error if the URL is not a plain http(s) origin.
pub fn origin_of(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "apps origin needs an http(s) URL".to_string())?;
    if scheme != "http" && scheme != "https" {
        return Err("apps origin must be http or https".into());
    }
    let host = rest
        .split('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .trim();
    if host.is_empty() || host.contains(' ') || host.contains(char::from(92)) {
        return Err("apps origin has no host".into());
    }
    Ok(format!("{scheme}://{host}"))
}

fn host_of(origin: &str) -> Option<String> {
    origin
        .split_once("://")
        .map(|(_, rest)| rest.to_ascii_lowercase())
}

fn split_host_port(host: &str) -> (&str, Option<u16>) {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((name, port)) = rest.split_once("]:") {
            return (name, port.parse().ok());
        }
        return (rest.trim_end_matches(']'), None);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (name, port.parse().ok())
        }
        _ => (host, None),
    }
}

#[allow(dead_code)]
fn is_loopback_name(name: &str) -> bool {
    matches!(name, "localhost" | "127.0.0.1" | "::1" | "[::1]") || name.ends_with(".localhost")
}

/// Compare a configured origin to a request `Host` header (port included when not default).
pub fn host_matches(origin: &str, host_header: &str) -> bool {
    let Ok(origin) = origin_of(origin) else {
        return false;
    };
    let Some(want) = host_of(&origin) else {
        return false;
    };
    let got = host_header
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if want == got {
        return true;
    }
    // `http://apps.localhost` vs Host: apps.localhost:80, and the reverse.
    let (want_name, want_port) = split_host_port(&want);
    let (got_name, got_port) = split_host_port(&got);
    if want_name != got_name {
        return false;
    }
    let default = if origin.starts_with("https://") {
        443
    } else {
        80
    };
    want_port.unwrap_or(default) == got_port.unwrap_or(default)
}
