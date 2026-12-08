//! Updates (super admin): artcraftCloud itself and every installed app in one step, with a
//! database backup first and a way back.
//!
//! Apps are updated in place, as on the Apps page. The server image cannot replace itself from
//! inside its container (it has no Docker socket, on purpose), so the server writes a request to
//! `data/updates/request.json` and a helper on the host carries it out: the cloud-init recipe
//! installs `/opt/artcraft/update.sh`, started by a systemd path unit when the file appears. The
//! helper trusts nothing in the request: it checks it with `artcraft-cloud updates check-request`
//! run from the image that is running now, which accepts only the official image, by a digest the
//! signed app registry lists as allowed for that version. Helm and other setups get the exact
//! command to run instead (docs/updates.md).

use std::fs;
use std::path::{Path, PathBuf};

use artcraft_cloud_types::registry::{
    compare_versions, valid_digest, valid_version, CloudVersion, Registry, VersionStatus,
    CLOUD_IMAGE,
};
use artcraft_cloud_types::{BackupInfo, HostStatus, UpdateRecord};
use serde::{Deserialize, Serialize};

use crate::registry::{cloud_version, unix_now, write_atomic};

/// Backups kept; older ones are deleted when a new one is taken.
pub const KEEP_BACKUPS: usize = 5;
/// Update records kept in `history.json`.
const KEEP_HISTORY: usize = 20;

pub fn dir(data: &Path) -> PathBuf {
    data.join("updates")
}

pub fn backups_dir(data: &Path) -> PathBuf {
    data.join("backups")
}

/// What the server asks the host helper to do (`updates/request.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostRequest {
    pub id: String,
    /// `update` or `rollback`.
    pub action: String,
    pub version: String,
    pub digest: String,
    /// `ghcr.io/gheiler/artcraft-cloud:<version>@<digest>`.
    pub reference: String,
    /// Rollback only: put this backup's database back while the server is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_backup: Option<String>,
    pub requested_by: String,
    pub requested_at: i64,
}

/// `updates/updater.json`, written by the host helper's installer.
#[derive(Debug, Deserialize)]
struct UpdaterInfo {
    kind: String,
}

/// `compose` when the host helper is installed, `kubernetes` for the Helm chart and its rendered
/// manifest (`ARTCRAFT_DEPLOY`), else `manual`.
pub fn mode(data: &Path) -> String {
    let info: Option<UpdaterInfo> = fs::read(dir(data).join("updater.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    if info.is_some_and(|i| i.kind == "compose") {
        return "compose".into();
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

fn request_paths(data: &Path) -> [PathBuf; 2] {
    [
        dir(data).join("request.json"),
        dir(data).join("request.processing.json"),
    ]
}

/// The request the host has not finished yet, if any. A request the host already reported on
/// (same id in `status.json`, not `running`) is finished.
pub fn pending(data: &Path) -> Option<HostRequest> {
    let status = host_status(data);
    request_paths(data)
        .iter()
        .find_map(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<HostRequest>(&b).ok())
        .filter(|req| {
            let finished = status
                .as_ref()
                .is_some_and(|s| s.id == req.id && s.state != "running");
            // A request nobody picked up for a day is stale (the helper is gone).
            !finished && unix_now() - req.requested_at < 24 * 3600
        })
}

pub fn write_request(data: &Path, req: &HostRequest) -> Result<(), String> {
    if pending(data).is_some() {
        return Err("an update of the server is already waiting for the host".into());
    }
    fs::create_dir_all(dir(data)).map_err(|err| err.to_string())?;
    let bytes = serde_json::to_vec_pretty(req).map_err(|err| err.to_string())?;
    write_atomic(&dir(data).join("request.json"), &bytes)
}

pub fn history(data: &Path) -> Vec<UpdateRecord> {
    fs::read(dir(data).join("history.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_history(data: &Path, mut records: Vec<UpdateRecord>) -> Result<(), String> {
    records.truncate(KEEP_HISTORY);
    fs::create_dir_all(dir(data)).map_err(|err| err.to_string())?;
    let bytes = serde_json::to_vec_pretty(&records).map_err(|err| err.to_string())?;
    write_atomic(&dir(data).join("history.json"), &bytes)
}

pub fn push_history(data: &Path, record: UpdateRecord) -> Result<(), String> {
    let mut all = history(data);
    all.retain(|r| r.id != record.id);
    all.insert(0, record);
    save_history(data, all)
}

/// `<unix seconds>-<6 hex>`: sorts by time, safe as a folder name.
pub fn new_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 3];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{}-{}", unix_now(), hex::encode(bytes))
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
        && !id.starts_with('-')
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupMeta {
    id: String,
    at: i64,
    version: String,
}

/// Snapshot the database (a consistent copy while the server runs) and the app list into
/// `data/backups/<id>/`. People's files are not copied: updates never touch them.
pub fn backup(db: &crate::Db, data: &Path) -> Result<BackupInfo, String> {
    let id = new_id();
    let root = backups_dir(data);
    let target = root.join(&id);
    fs::create_dir_all(&target).map_err(|err| err.to_string())?;
    restrict_dir(&root);
    restrict_dir(&target);
    db.backup_into(&target.join("db.sqlite"))
        .map_err(|err| format!("database backup: {err}"))?;
    let manifest = crate::manifest::manifest_path(data);
    if manifest.is_file() {
        fs::copy(&manifest, target.join("apps-manifest.json")).map_err(|err| err.to_string())?;
    }
    let meta = BackupMeta {
        id: id.clone(),
        at: unix_now(),
        version: cloud_version().to_string(),
    };
    fs::write(
        target.join("meta.json"),
        serde_json::to_vec_pretty(&meta).map_err(|err| err.to_string())?,
    )
    .map_err(|err| err.to_string())?;
    for old in backups(data).into_iter().skip(KEEP_BACKUPS) {
        let _ = fs::remove_dir_all(root.join(&old.id));
    }
    backups(data)
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| "the backup vanished".to_string())
}

fn restrict_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Backups on disk, newest first.
pub fn backups(data: &Path) -> Vec<BackupInfo> {
    let mut out: Vec<BackupInfo> = fs::read_dir(backups_dir(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta: BackupMeta =
                serde_json::from_slice(&fs::read(entry.path().join("meta.json")).ok()?).ok()?;
            if meta.id != entry.file_name().to_string_lossy() || !valid_id(&meta.id) {
                return None;
            }
            let bytes = fs::read_dir(entry.path())
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|f| f.metadata().ok())
                .map(|m| m.len())
                .sum();
            Some(BackupInfo {
                id: meta.id,
                at: meta.at,
                version: meta.version,
                bytes,
            })
        })
        .collect();
    out.sort_by(|a, b| b.at.cmp(&a.at).then(b.id.cmp(&a.id)));
    out
}

/// The newest allowed server release, and the same when it is newer than this one.
pub fn server_target(registry: Option<&Registry>) -> (Option<CloudVersion>, Option<CloudVersion>) {
    let latest = registry
        .and_then(|r| r.cloud.as_ref())
        .and_then(|c| c.target())
        .cloned();
    let update = latest
        .clone()
        .filter(|v| compare_versions(&v.version, cloud_version()) == std::cmp::Ordering::Greater);
    (latest, update)
}

pub fn reference(v: &CloudVersion) -> String {
    format!("{CLOUD_IMAGE}:{}@{}", v.version, v.digest)
}

/// The host helper's check (`artcraft-cloud updates check-request`): the request names the official
/// image by a digest that the newest of the validly signed `registries` lists, as allowed, for that
/// version. Updates also need that registry unexpired; a rollback may go back with an expired one.
pub fn check_request(
    bytes: &[u8],
    registries: &[Registry],
    now: i64,
) -> Result<HostRequest, String> {
    let req: HostRequest = serde_json::from_slice(bytes)
        .map_err(|err| format!("the request does not parse: {err}"))?;
    if !valid_id(&req.id) {
        return Err("bad request id".into());
    }
    if req.action != "update" && req.action != "rollback" {
        return Err(format!("unknown action {:?}", req.action));
    }
    if !valid_version(&req.version) || !valid_digest(&req.digest) {
        return Err("bad version or digest".into());
    }
    if req.reference != format!("{CLOUD_IMAGE}:{}@{}", req.version, req.digest) {
        return Err(format!("only {CLOUD_IMAGE} is installed, by digest"));
    }
    match (&req.restore_backup, req.action.as_str()) {
        (Some(id), "rollback") if valid_id(id) => {}
        (Some(_), _) => return Err("a backup is restored only with a rollback, by its id".into()),
        (None, _) => {}
    }
    let newest = registries
        .iter()
        .max_by_key(|r| r.serial)
        .ok_or("no signed registry to check the request against")?;
    if req.action == "update" && newest.expired(now) {
        return Err("the newest signed registry has expired".into());
    }
    let listed = newest
        .cloud
        .as_ref()
        .and_then(|c| c.version(&req.version))
        .ok_or_else(|| {
            format!(
                "artcraftCloud {} is not in the signed registry",
                req.version
            )
        })?;
    if listed.digest != req.digest {
        return Err(format!(
            "artcraftCloud {} has another digest in the signed registry",
            req.version
        ));
    }
    if listed.status != VersionStatus::Ok {
        return Err(format!(
            "artcraftCloud {} is {:?} in the signed registry: {}",
            req.version,
            listed.status,
            listed.reason.clone().unwrap_or_default()
        ));
    }
    Ok(req)
}
