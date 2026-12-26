//! Adding mail later (super admin, Mail page): the server cannot start the Stalwart container,
//! open firewall ports or run the host's mail setup from inside its container (it has no Docker
//! socket, on purpose). Like server updates, it asks the host: it writes `data/mail/request.json`,
//! and on a server set up with the cloud-init recipe `artcraft-mail.path` starts `mail-enable.sh`,
//! which does what `ARTCRAFT_MAIL=1` with `install.sh` did over SSH, and reports to
//! `data/mail/status.json`. The choice itself is kept in the database (`server_settings`,
//! `mail.enabled`); `ARTCRAFT_MAIL=1` in the environment only seeds it on installs that turned mail
//! on at deploy time.

use std::fs;
use std::path::{Path, PathBuf};

use artcraft_cloud_types::MailSetupStatus;
use serde::{Deserialize, Serialize};

use crate::registry::{unix_now, write_atomic};

/// Database key of the mail choice (`1` or `0`).
pub const ENABLED_KEY: &str = "mail.enabled";
/// A request the host has not picked up after this long counts as failed (the helper is gone).
const PICKUP_TIMEOUT: i64 = 10 * 60;
/// A run that has not reported an end after this long counts as failed.
const RUN_TIMEOUT: i64 = 60 * 60;

pub fn dir(data: &Path) -> PathBuf {
    data.join("mail")
}

/// What the server asks the host helper to do (`mail/request.json`). The host reads only the id.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailRequest {
    pub id: String,
    pub action: String,
    pub requested_by: String,
    pub requested_at: i64,
}

/// `mail/status.json`, written by the host helper.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostStatus {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub at: i64,
    /// `enable` or `disable` (missing in status files from before turning mail off existed).
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Deserialize)]
struct HelperInfo {
    kind: String,
    #[serde(default)]
    mail: bool,
}

/// Whether the host can set up mail by itself: `mail/helper.json` (written by 0.4.1 and later
/// recipes) says so, or `updates/updater.json` has `"mail": true` (written by the update that
/// installs the helper on an older server). `"outdated"` when the server was set up with the
/// recipe but its host scripts predate the mail helper; `kubernetes` and `manual` as for updates.
pub fn helper(data: &Path) -> String {
    let read = |path: PathBuf| -> Option<HelperInfo> {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    };
    if read(dir(data).join("helper.json")).is_some_and(|i| i.kind == "compose" && i.mail) {
        return "host".into();
    }
    let updater = read(crate::updates::dir(data).join("updater.json"));
    if updater.as_ref().is_some_and(|i| i.mail) {
        return "host".into();
    }
    if updater.is_some_and(|i| i.kind == "compose") {
        return "outdated".into();
    }
    match std::env::var("ARTCRAFT_DEPLOY")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("kubernetes") | Some("helm") => "kubernetes".into(),
        _ => "manual".into(),
    }
}

pub fn host_status(data: &Path) -> Option<HostStatus> {
    fs::read(dir(data).join("status.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

fn request(data: &Path) -> Option<MailRequest> {
    ["request.json", "request.processing.json"]
        .iter()
        .find_map(|name| fs::read(dir(data).join(name)).ok())
        .and_then(|b| serde_json::from_slice::<MailRequest>(&b).ok())
}

/// The state of the last request: `idle`, `queued`, `running`, `done` or `failed`, with the
/// host's message.
pub fn progress(data: &Path) -> (String, String) {
    let status = host_status(data);
    let Some(req) = request(data) else {
        return match status {
            Some(s) if matches!(s.state.as_str(), "done" | "failed") => (s.state, s.message),
            _ => ("idle".into(), String::new()),
        };
    };
    let now = unix_now();
    let processing = dir(data).join("request.processing.json").exists();
    match status.filter(|s| s.id == req.id) {
        Some(s) if s.state == "running" => {
            if now - s.at.max(req.requested_at) > RUN_TIMEOUT {
                (
                    "failed".into(),
                    "The mail setup did not finish. Try again.".into(),
                )
            } else {
                ("running".into(), s.message)
            }
        }
        Some(s) if s.state == "done" || s.state == "failed" => (s.state, s.message),
        _ if processing => {
            if now - req.requested_at > RUN_TIMEOUT {
                (
                    "failed".into(),
                    "The mail setup did not finish. Try again.".into(),
                )
            } else {
                ("running".into(), String::new())
            }
        }
        _ => {
            if now - req.requested_at > PICKUP_TIMEOUT {
                (
                    "failed".into(),
                    "The server's host helper did not pick up the request. Try again.".into(),
                )
            } else {
                ("queued".into(), String::new())
            }
        }
    }
}

/// The action of the last request, `enable` or `disable`.
pub fn last_action(data: &Path) -> String {
    let action = request(data)
        .map(|r| r.action)
        .or_else(|| host_status(data).map(|s| s.action))
        .unwrap_or_default();
    if action == "disable" {
        "disable".into()
    } else {
        "enable".into()
    }
}

/// Largest log excerpt kept for "View details".
const LOG_LIMIT: u64 = 64 * 1024;

/// The log excerpt the host helper saved when the last run failed (`mail/setup.log`), at most
/// the last 64 KiB. Empty when there is none.
pub fn log_details(data: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(dir(data).join("setup.log")) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > LOG_LIMIT && file.seek(SeekFrom::Start(len - LOG_LIMIT)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.take(LOG_LIMIT).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn busy(data: &Path) -> bool {
    matches!(progress(data).0.as_str(), "queued" | "running")
}

/// Write a new request. The previous request and status are cleared first, so a retry starts
/// clean; the host moves the request to `request.processing.json` while it works.
pub fn write_request(data: &Path, req: &MailRequest) -> Result<(), String> {
    let dir = dir(data);
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    for name in ["request.processing.json", "status.json", "setup.log"] {
        let _ = fs::remove_file(dir.join(name));
    }
    let bytes = serde_json::to_vec_pretty(req).map_err(|err| err.to_string())?;
    write_atomic(&dir.join("request.json"), &bytes)
}

/// The domain of `ARTCRAFT_PUBLIC_URL` (`https://cloud.example.eu` gives `cloud.example.eu`).
pub fn domain_of(public_url: Option<&str>) -> String {
    let Some(url) = public_url else {
        return String::new();
    };
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if host.starts_with('[') {
        host.split_once(']')
            .map_or(host, |(h, _)| &host[..h.len() + 1])
    } else {
        host.split(':').next().unwrap_or_default()
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// Mail needs an own domain: not empty, not an IP address, not the sslip.io name the recipe uses
/// when no domain was set, and not a local name.
pub fn domain_ok(domain: &str) -> bool {
    if domain.is_empty() || !domain.contains('.') || domain.starts_with('[') {
        return false;
    }
    if domain.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    if domain
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    const LOCAL: &[&str] = &[
        "localhost",
        "sslip.io",
        "nip.io",
        "local",
        "lan",
        "internal",
        "home.arpa",
        "test",
        "invalid",
    ];
    !LOCAL
        .iter()
        .any(|suffix| domain == *suffix || domain.ends_with(&format!(".{suffix}")))
}

/// The stored choice, seeding it when there is none yet: on when the environment says
/// `ARTCRAFT_MAIL=1` (installs that turned mail on at deploy time) or a mail server is already
/// connected.
pub fn enabled(state: &crate::AppState) -> bool {
    match state.db.server_setting(ENABLED_KEY) {
        Ok(Some(value)) => return value == "1",
        Ok(None) => {}
        Err(err) => tracing::warn!("mail setting: {err}"),
    }
    let connected = state.db.mail_config().ok().flatten().is_some();
    let seed = state.config.mail_enabled_env || connected;
    if let Err(err) = state
        .db
        .set_server_setting(ENABLED_KEY, if seed { "1" } else { "0" })
    {
        tracing::warn!("mail setting: {err}");
    }
    seed
}

pub fn view(state: &crate::AppState) -> MailSetupStatus {
    let data = &state.config.data_dir;
    let connected = state.db.mail_config().ok().flatten().is_some();
    let domain = domain_of(state.config.public_url.as_deref());
    let (state_, message) = progress(data);
    MailSetupStatus {
        enabled: enabled(state),
        connected,
        helper: helper(data),
        domain_ok: domain_ok(&domain),
        domain,
        state: state_,
        message,
        action: last_action(data),
        details: !log_details(data).trim().is_empty(),
    }
}

/// Forget the mail connection and store the choice "off" (`mail.enabled` = `0`), so the Mail
/// page offers to add mail again and a later restart does not seed it back from
/// `ARTCRAFT_MAIL=1`. Mailboxes on the mail server stay.
pub fn turn_off(state: &crate::AppState) -> Result<(), crate::error::Error> {
    state.db.clear_mail_config()?;
    state.db.set_server_setting(ENABLED_KEY, "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_come_from_the_public_url_and_need_an_own_domain() {
        assert_eq!(
            domain_of(Some("https://Cloud.Example.eu/")),
            "cloud.example.eu"
        );
        assert_eq!(domain_of(Some("http://localhost:8080")), "localhost");
        assert_eq!(domain_of(Some("https://[::1]:8443")), "[::1]");
        assert_eq!(domain_of(None), "");
        for ok in ["cloud.example.eu", "example.de", "xn--bcher-kva.example"] {
            assert!(domain_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "localhost",
            "127.0.0.1",
            "[::1]",
            "203-0-113-10.sslip.io",
            "192.168.1.5.nip.io",
            "nas.local",
            "intranet",
            "box.lan",
        ] {
            assert!(!domain_ok(bad), "{bad}");
        }
    }
}
