//! One sync pass for one pair of folders (see the module docs in `sync` for the rules).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::state::{BaseEntry, StateDb};
use crate::dav::{join, parent_of, DavClient, DavError, RemoteEntry};

/// A server folder synced with a local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    /// Identifies the pair's rows in the state database.
    pub key: String,
    /// Relative to `/dav/`; `""` for everything.
    pub remote_root: String,
    pub local_root: PathBuf,
}

impl Pair {
    pub fn new(remote_root: &str, local_root: PathBuf) -> Self {
        let remote_root = remote_root.trim_matches('/').to_string();
        Self {
            key: format!("{}\n{}", remote_root, local_root.display()),
            remote_root,
            local_root,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PassReport {
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted_local: usize,
    pub deleted_remote: usize,
    pub created_dirs: usize,
    /// Conflict copies made in this pass (paths relative to the pair).
    pub conflicts: Vec<String>,
    /// Paths that could not be synced this time, with the reason; they are tried again next pass.
    pub errors: Vec<(String, String)>,
}

impl PassReport {
    pub fn changes(&self) -> usize {
        self.uploaded
            + self.downloaded
            + self.deleted_local
            + self.deleted_remote
            + self.created_dirs
            + self.conflicts.len()
    }

    pub fn merge(&mut self, other: PassReport) {
        self.uploaded += other.uploaded;
        self.downloaded += other.downloaded;
        self.deleted_local += other.deleted_local;
        self.deleted_remote += other.deleted_remote;
        self.created_dirs += other.created_dirs;
        self.conflicts.extend(other.conflicts);
        self.errors.extend(other.errors);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("offline: {0}")]
    Offline(String),
    #[error("the username or app password was not accepted")]
    Unauthorized,
    #[error("{0}")]
    Local(String),
    #[error("{0}")]
    Remote(String),
}

impl From<DavError> for SyncError {
    fn from(err: DavError) -> Self {
        match err {
            DavError::Offline(msg) => SyncError::Offline(msg),
            DavError::Unauthorized => SyncError::Unauthorized,
            other => SyncError::Remote(other.to_string()),
        }
    }
}

/// Names never synced: our own partial downloads and OS clutter.
pub fn is_ignored(name: &str) -> bool {
    name.starts_with(".~acsync-")
        || name == ".DS_Store"
        || name == "Thumbs.db"
        || name == "desktop.ini"
        || name.starts_with("~$")
        || name.starts_with("._")
}

/// `report.pdf` → `report (conflict 2026-12-17 010500).pdf`.
pub fn conflict_name(name: &str, stamp: &str) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    format!("{stem} (conflict {stamp}){ext}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalEntry {
    is_dir: bool,
    size: u64,
    mtime_ns: i64,
}

fn local_path(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|s| !s.is_empty())
        .fold(root.to_path_buf(), |p, s| p.join(s))
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn stat_local(path: &Path) -> Option<LocalEntry> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    Some(LocalEntry {
        is_dir: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        mtime_ns: mtime_ns(&meta),
    })
}

fn scan_local(root: &Path) -> std::io::Result<BTreeMap<String, LocalEntry>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let Ok(name) = item.file_name().into_string() else {
                continue; // not UTF-8: cannot be named on the server
            };
            if is_ignored(&name) {
                continue;
            }
            let path = item.path();
            let Some(entry) = stat_local(&path) else {
                continue; // symlink or vanished
            };
            let child = join(&rel, &name);
            if entry.is_dir {
                stack.push((path, child.clone()));
            }
            out.insert(child, entry);
        }
    }
    Ok(out)
}

fn hash_file_blocking(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

async fn hash_file(path: PathBuf) -> std::io::Result<String> {
    tokio::task::spawn_blocking(move || hash_file_blocking(&path))
        .await
        .map_err(std::io::Error::other)?
}

fn under(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path.len() > dir.len() && path.starts_with(dir) && path.as_bytes()[dir.len()] == b'/'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Unchanged,
    Modified,
    Deleted,
}

struct Pass<'a> {
    client: &'a DavClient,
    db: &'a StateDb,
    pair: &'a Pair,
    report: PassReport,
    /// What the server has, kept up to date as this pass changes it.
    remote_now: BTreeSet<String>,
    stamp: String,
    done: usize,
    total: usize,
    progress: &'a (dyn Fn(Progress) + Send + Sync),
}

impl Pass<'_> {
    fn remote(&self, rel: &str) -> String {
        join(&self.pair.remote_root, rel)
    }

    fn local(&self, rel: &str) -> PathBuf {
        local_path(&self.pair.local_root, rel)
    }

    fn db_put(&self, rel: &str, entry: &BaseEntry) -> Result<(), SyncError> {
        self.db
            .put(&self.pair.key, rel, entry)
            .map_err(SyncError::Local)
    }

    fn db_remove(&self, rel: &str) -> Result<(), SyncError> {
        self.db
            .remove(&self.pair.key, rel)
            .map_err(SyncError::Local)
    }

    fn step(&mut self) {
        self.done += 1;
        (self.progress)(Progress {
            done: self.done.min(self.total),
            total: self.total,
        });
    }

    /// Offline and sign-in problems stop the pass; anything else is noted and the pass goes on.
    fn soft(&mut self, rel: &str, result: Result<(), SyncError>) -> Result<(), SyncError> {
        match result {
            Ok(()) => Ok(()),
            Err(err @ (SyncError::Offline(_) | SyncError::Unauthorized)) => Err(err),
            Err(err) => {
                tracing::warn!(path = rel, error = %err, "could not sync");
                self.report.errors.push((rel.to_string(), err.to_string()));
                Ok(())
            }
        }
    }

    async fn upload(
        &mut self,
        rel: &str,
        if_match: Option<&str>,
    ) -> Result<UploadOutcome, SyncError> {
        let path = self.local(rel);
        let Some(before) = stat_local(&path) else {
            return Ok(UploadOutcome::Vanished);
        };
        let hash = hash_file(path.clone())
            .await
            .map_err(|e| SyncError::Local(e.to_string()))?;
        let remote = self.remote(rel);
        let etag = match self.client.upload(&remote, &path, if_match).await {
            Err(DavError::Conflict) | Err(DavError::NotFound) => {
                self.client.mkcol_all(parent_of(&remote)).await?;
                self.client.upload(&remote, &path, if_match).await
            }
            other => other,
        };
        let etag = match etag {
            Err(DavError::PreconditionFailed) => return Ok(UploadOutcome::ChangedOnServer),
            other => other?,
        };
        let etag = match etag {
            Some(e) => e,
            None => self.client.stat(&remote).await?.etag,
        };
        self.db_put(
            rel,
            &BaseEntry {
                is_dir: false,
                etag,
                size: before.size,
                mtime_ns: before.mtime_ns,
                hash,
            },
        )?;
        self.remote_now.insert(rel.to_string());
        self.report.uploaded += 1;
        Ok(UploadOutcome::Done)
    }

    /// Fetch the server's file into a temporary file next to where it goes.
    async fn fetch(&self, rel: &str) -> Result<(PathBuf, String), SyncError> {
        let target = self.local(rel);
        let parent = target
            .parent()
            .unwrap_or(&self.pair.local_root)
            .to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| SyncError::Local(e.to_string()))?;
        let tmp = parent.join(format!(".~acsync-{:016x}.part", rand::random::<u64>()));
        match self.client.download(&self.remote(rel), &tmp).await {
            Ok(hash) => Ok((tmp, hash)),
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                Err(err.into())
            }
        }
    }

    /// Put a fetched file in place. `expected`: what the local file looked like when the pass
    /// scanned it; if it changed since, it is kept as a conflict copy instead of overwritten.
    async fn install(
        &mut self,
        rel: &str,
        remote: &RemoteEntry,
        fetched: (PathBuf, String),
        expected: Option<LocalEntry>,
    ) -> Result<(), SyncError> {
        let (tmp, hash) = fetched;
        let target = self.local(rel);
        let now = stat_local(&target);
        if now.is_some() && now != expected {
            self.keep_local_copy(rel).await?;
        }
        if let Err(err) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(SyncError::Local(err.to_string()));
        }
        let after =
            stat_local(&target).ok_or_else(|| SyncError::Local("download vanished".into()))?;
        self.db_put(
            rel,
            &BaseEntry {
                is_dir: false,
                etag: remote.etag.clone(),
                size: after.size,
                mtime_ns: after.mtime_ns,
                hash,
            },
        )?;
        self.report.downloaded += 1;
        Ok(())
    }

    async fn download(
        &mut self,
        rel: &str,
        remote: &RemoteEntry,
        expected: Option<LocalEntry>,
    ) -> Result<(), SyncError> {
        let fetched = self.fetch(rel).await?;
        self.install(rel, remote, fetched, expected).await
    }

    /// Rename the local file to a free `name (conflict …).ext` and upload it under that name.
    async fn keep_local_copy(&mut self, rel: &str) -> Result<(), SyncError> {
        let parent = parent_of(rel).to_string();
        let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
        let mut n = 1;
        let copy = loop {
            let stamp = if n == 1 {
                self.stamp.clone()
            } else {
                format!("{} {n}", self.stamp)
            };
            let candidate = join(&parent, &conflict_name(&name, &stamp));
            if !self.local(&candidate).exists() && !self.remote_now.contains(&candidate) {
                break candidate;
            }
            n += 1;
        };
        std::fs::rename(self.local(rel), self.local(&copy))
            .map_err(|e| SyncError::Local(e.to_string()))?;
        self.report.conflicts.push(copy.clone());
        // Counted as a conflict, not as an upload.
        if let UploadOutcome::Done = self.upload(&copy, None).await? {
            self.report.uploaded -= 1;
        }
        Ok(())
    }

    /// Both sides have the file and at least one changed: same content is fine, else keep both.
    async fn both_changed(
        &mut self,
        rel: &str,
        local: LocalEntry,
        remote: &RemoteEntry,
    ) -> Result<(), SyncError> {
        let fetched = self.fetch(rel).await?;
        if local.size == remote.size {
            let local_hash = hash_file(self.local(rel))
                .await
                .map_err(|e| SyncError::Local(e.to_string()))?;
            if local_hash == fetched.1 {
                let _ = std::fs::remove_file(&fetched.0);
                return self.db_put(
                    rel,
                    &BaseEntry {
                        is_dir: false,
                        etag: remote.etag.clone(),
                        size: local.size,
                        mtime_ns: local.mtime_ns,
                        hash: local_hash,
                    },
                );
            }
        }
        if let Err(err) = self.keep_local_copy(rel).await {
            let _ = std::fs::remove_file(&fetched.0);
            return Err(err);
        }
        self.install(rel, remote, fetched, None).await?;
        self.report.downloaded -= 1; // the conflict covers it
        Ok(())
    }

    async fn file(
        &mut self,
        rel: &str,
        base: Option<&BaseEntry>,
        local: Option<LocalEntry>,
        remote: Option<&RemoteEntry>,
    ) -> Result<(), SyncError> {
        let Some(base) = base else {
            return match (local, remote) {
                (Some(_), None) => self.upload_or_conflict(rel, None, local).await,
                (None, Some(r)) => self.download(rel, r, None).await,
                (Some(l), Some(r)) => self.both_changed(rel, l, r).await,
                (None, None) => Ok(()),
            };
        };
        let local_change = match local {
            None => Change::Deleted,
            Some(l) if l.size == base.size && l.mtime_ns == base.mtime_ns => Change::Unchanged,
            Some(l) if l.size == base.size => {
                // Touched but maybe not edited: compare content.
                let hash = hash_file(self.local(rel))
                    .await
                    .map_err(|e| SyncError::Local(e.to_string()))?;
                if hash == base.hash {
                    let mut refreshed = base.clone();
                    refreshed.mtime_ns = l.mtime_ns;
                    self.db_put(rel, &refreshed)?;
                    Change::Unchanged
                } else {
                    Change::Modified
                }
            }
            Some(_) => Change::Modified,
        };
        let remote_change = match remote {
            None => Change::Deleted,
            Some(r) if !r.etag.is_empty() && r.etag == base.etag => Change::Unchanged,
            Some(_) => Change::Modified,
        };
        match (local_change, remote_change) {
            (Change::Unchanged, Change::Unchanged) => Ok(()),
            (Change::Modified, Change::Unchanged) => {
                self.upload_or_conflict(rel, Some(base.etag.clone()), local)
                    .await
            }
            (Change::Deleted, Change::Unchanged) => {
                self.client.delete(&self.remote(rel), false).await?;
                self.remote_now.remove(rel);
                self.db_remove(rel)?;
                self.report.deleted_remote += 1;
                Ok(())
            }
            (Change::Unchanged, Change::Modified) => {
                self.download(rel, remote.expect("modified"), local).await
            }
            (Change::Unchanged, Change::Deleted) => {
                let path = self.local(rel);
                // Only if it is still exactly what the pass saw; an edit since then wins.
                if stat_local(&path) == local {
                    std::fs::remove_file(&path).map_err(|e| SyncError::Local(e.to_string()))?;
                    self.db_remove(rel)?;
                    self.report.deleted_local += 1;
                }
                Ok(())
            }
            (Change::Modified, Change::Modified) => {
                self.both_changed(rel, local.expect("modified"), remote.expect("modified"))
                    .await
            }
            (Change::Deleted, Change::Modified) => {
                self.download(rel, remote.expect("modified"), None).await
            }
            (Change::Modified, Change::Deleted) => self.upload_or_conflict(rel, None, local).await,
            (Change::Deleted, Change::Deleted) => self.db_remove(rel),
        }
    }

    async fn upload_or_conflict(
        &mut self,
        rel: &str,
        if_match: Option<String>,
        local: Option<LocalEntry>,
    ) -> Result<(), SyncError> {
        match self.upload(rel, if_match.as_deref()).await? {
            UploadOutcome::Done | UploadOutcome::Vanished => Ok(()),
            UploadOutcome::ChangedOnServer => {
                // The server's file changed after the listing: keep both.
                let remote = self.client.stat(&self.remote(rel)).await?;
                self.both_changed(rel, local.expect("uploaded a local file"), &remote)
                    .await
            }
        }
    }
}

enum UploadOutcome {
    Done,
    ChangedOnServer,
    Vanished,
}

/// Sync one pair. Offline and sign-in errors stop the pass early (nothing is lost: the next pass
/// picks up where this one stopped); per-file problems end up in [`PassReport::errors`].
pub async fn sync_pair(
    client: &DavClient,
    db: &StateDb,
    pair: &Pair,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<PassReport, SyncError> {
    let base = db.load(&pair.key).map_err(SyncError::Local)?;

    if !pair.local_root.is_dir() {
        if base.is_empty() {
            std::fs::create_dir_all(&pair.local_root)
                .map_err(|e| SyncError::Local(e.to_string()))?;
        } else {
            // An unplugged drive or a moved folder must not read as "everything was deleted".
            return Err(SyncError::Local(format!(
                "{} is missing; nothing is synced until it is back (or the folder is chosen again)",
                pair.local_root.display()
            )));
        }
    }
    if !pair.remote_root.is_empty() {
        match client.stat(&pair.remote_root).await {
            Ok(e) if e.is_dir => {}
            Ok(_) => return Err(SyncError::Remote(format!("{} is a file on the server", pair.remote_root))),
            Err(DavError::NotFound) if base.is_empty() => client.mkcol_all(&pair.remote_root).await?,
            Err(DavError::NotFound) => {
                return Err(SyncError::Remote(format!(
                    "the folder {} is no longer on the server; nothing is deleted here until it is chosen again",
                    pair.remote_root
                )))
            }
            Err(err) => return Err(err.into()),
        }
    }

    let prefix = if pair.remote_root.is_empty() {
        String::new()
    } else {
        format!("{}/", pair.remote_root)
    };
    let remote: BTreeMap<String, RemoteEntry> = client
        .list_tree(&pair.remote_root)
        .await?
        .into_iter()
        .filter_map(|mut e| {
            let rel = e.path.strip_prefix(&prefix).unwrap_or(&e.path).to_string();
            let name = rel.rsplit('/').next().unwrap_or(&rel);
            if rel.is_empty() || is_ignored(name) {
                return None;
            }
            e.path = rel.clone();
            Some((rel, e))
        })
        .collect();
    let root = pair.local_root.clone();
    let local = tokio::task::spawn_blocking(move || scan_local(&root))
        .await
        .map_err(|e| SyncError::Local(e.to_string()))?
        .map_err(|e| SyncError::Local(e.to_string()))?;

    let mut pass = Pass {
        client,
        db,
        pair,
        report: PassReport::default(),
        remote_now: remote.keys().cloned().collect(),
        stamp: chrono::Local::now().format("%Y-%m-%d %H%M%S").to_string(),
        done: 0,
        total: 0,
        progress,
    };

    // Whole folders deleted on one side while untouched on the other go in one step
    // (one item in the server's trash instead of one per file).
    let mut handled: Vec<String> = Vec::new();
    let mut base_dirs: Vec<&String> = base
        .iter()
        .filter(|(_, b)| b.is_dir)
        .map(|(p, _)| p)
        .collect();
    base_dirs.sort_by_key(|p| p.matches('/').count());
    for dir in base_dirs {
        if handled.iter().any(|h| under(dir, h)) {
            continue;
        }
        let l = local.get(dir).filter(|e| e.is_dir);
        let r = remote.get(dir).filter(|e| e.is_dir);
        match (l, r) {
            (None, Some(_)) => {
                let untouched = remote.iter().filter(|(p, _)| under(p, dir)).all(|(p, e)| {
                    base.get(p)
                        .is_some_and(|b| b.is_dir == e.is_dir && (e.is_dir || b.etag == e.etag))
                }) && !local.keys().any(|p| under(p, dir));
                if untouched {
                    match pass.client.delete(&pass.remote(dir), true).await {
                        Ok(()) => {
                            pass.report.deleted_remote += remote
                                .iter()
                                .filter(|(p, e)| under(p, dir) && !e.is_dir)
                                .count()
                                .max(1);
                            pass.remote_now.retain(|p| !(p == dir || under(p, dir)));
                            db.remove_tree(&pair.key, dir).map_err(SyncError::Local)?;
                        }
                        Err(err) => pass.soft(dir, Err(err.into()))?,
                    }
                    handled.push(dir.clone());
                }
            }
            (Some(_), None) => {
                let untouched = local.iter().filter(|(p, _)| under(p, dir)).all(|(p, e)| {
                    base.get(p).is_some_and(|b| {
                        b.is_dir == e.is_dir
                            && (e.is_dir || (b.size == e.size && b.mtime_ns == e.mtime_ns))
                    })
                }) && !remote.keys().any(|p| under(p, dir));
                if untouched {
                    let removed = std::fs::remove_dir_all(local_path(&pair.local_root, dir));
                    match removed {
                        Ok(()) => {
                            pass.report.deleted_local += local
                                .iter()
                                .filter(|(p, e)| under(p, dir) && !e.is_dir)
                                .count()
                                .max(1);
                            db.remove_tree(&pair.key, dir).map_err(SyncError::Local)?;
                        }
                        Err(err) => pass.report.errors.push((dir.clone(), err.to_string())),
                    }
                    handled.push(dir.clone());
                }
            }
            (None, None) => {
                db.remove_tree(&pair.key, dir).map_err(SyncError::Local)?;
                handled.push(dir.clone());
            }
            _ => {}
        }
    }

    let mut paths: BTreeSet<&String> = BTreeSet::new();
    paths.extend(local.keys());
    paths.extend(remote.keys());
    paths.extend(base.keys());
    paths.retain(|p| !handled.iter().any(|h| *p == h || under(p, h)));

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for path in paths {
        let l = local.get(path);
        let r = remote.get(path);
        let b = base.get(path);
        match (l.map(|e| e.is_dir), r.map(|e| e.is_dir)) {
            (Some(a), Some(c)) if a != c => {
                pass.report.errors.push((
                    path.clone(),
                    "a file on one side and a folder on the other".into(),
                ));
            }
            (Some(true), _) | (_, Some(true)) => dirs.push(path.clone()),
            (None, None) if b.is_some_and(|b| b.is_dir) => dirs.push(path.clone()),
            _ => {
                let needs_work = match (b, l, r) {
                    (Some(b), Some(l), Some(r)) => {
                        !(b.size == l.size && b.mtime_ns == l.mtime_ns && b.etag == r.etag)
                    }
                    _ => true,
                };
                if needs_work {
                    pass.total += 1;
                }
                files.push(path.clone());
            }
        }
    }

    // Folders that are new on one side are made on the other, parents first.
    let mut remote_deleted_dirs = Vec::new();
    let mut local_deleted_dirs = Vec::new();
    for dir in &dirs {
        let l = local.contains_key(dir);
        let r = remote.contains_key(dir);
        let b = base.contains_key(dir);
        let result: Result<(), SyncError> = async {
            match (l, r, b) {
                (true, true, false) => pass.db_put(dir, &dir_entry())?,
                (true, false, false) => {
                    pass.client.mkcol_all(&pass.remote(dir)).await?;
                    pass.remote_now.insert(dir.clone());
                    pass.db_put(dir, &dir_entry())?;
                    pass.report.created_dirs += 1;
                }
                (false, true, false) => {
                    std::fs::create_dir_all(pass.local(dir))
                        .map_err(|e| SyncError::Local(e.to_string()))?;
                    pass.db_put(dir, &dir_entry())?;
                    pass.report.created_dirs += 1;
                }
                (true, false, true) => remote_deleted_dirs.push(dir.clone()),
                (false, true, true) => local_deleted_dirs.push(dir.clone()),
                (false, false, true) => pass.db_remove(dir)?,
                _ => {}
            }
            Ok(())
        }
        .await;
        pass.soft(dir, result)?;
    }

    for rel in &files {
        let l = local.get(rel).copied();
        let r = remote.get(rel);
        let b = base.get(rel);
        let needs_work = match (b, l, r) {
            (Some(b), Some(l), Some(r)) => {
                !(b.size == l.size && b.mtime_ns == l.mtime_ns && b.etag == r.etag)
            }
            _ => true,
        };
        let result = pass.file(rel, b, l, r).await;
        pass.soft(rel, result)?;
        if needs_work {
            pass.step();
        }
    }

    // Folders deleted on one side: gone on the other too once nothing new is left in them.
    for dir in remote_deleted_dirs.iter().rev() {
        let path = pass.local(dir);
        let leftover = std::fs::read_dir(&path)
            .map(|items| {
                items
                    .flatten()
                    .any(|i| !i.file_name().to_str().is_some_and(is_ignored))
            })
            .unwrap_or(false);
        let result: Result<(), SyncError> = async {
            if leftover {
                pass.client.mkcol_all(&pass.remote(dir)).await?;
                pass.remote_now.insert(dir.clone());
            } else {
                std::fs::remove_dir_all(&path).map_err(|e| SyncError::Local(e.to_string()))?;
                pass.db_remove(dir)?;
                pass.report.deleted_local += 1;
            }
            Ok(())
        }
        .await;
        pass.soft(dir, result)?;
    }
    for dir in local_deleted_dirs.iter().rev() {
        let leftover = pass.remote_now.iter().any(|p| under(p, dir));
        let result: Result<(), SyncError> = async {
            if leftover {
                std::fs::create_dir_all(pass.local(dir))
                    .map_err(|e| SyncError::Local(e.to_string()))?;
            } else {
                pass.client.delete(&pass.remote(dir), true).await?;
                pass.remote_now.remove(dir);
                pass.db_remove(dir)?;
                pass.report.deleted_remote += 1;
            }
            Ok(())
        }
        .await;
        pass.soft(dir, result)?;
    }

    Ok(pass.report)
}

fn dir_entry() -> BaseEntry {
    BaseEntry {
        is_dir: true,
        etag: String::new(),
        size: 0,
        mtime_ns: 0,
        hash: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_names() {
        assert_eq!(
            conflict_name("report.pdf", "2026-12-17 010500"),
            "report (conflict 2026-12-17 010500).pdf"
        );
        assert_eq!(
            conflict_name("archive.tar.gz", "s"),
            "archive.tar (conflict s).gz"
        );
        assert_eq!(conflict_name("README", "s"), "README (conflict s)");
        assert_eq!(conflict_name(".env", "s"), ".env (conflict s)");
    }

    #[test]
    fn under_is_by_whole_names() {
        assert!(under("a/b", "a"));
        assert!(!under("ab", "a"));
        assert!(!under("a", "a"));
        assert!(under("a", ""));
    }

    #[test]
    fn ignored_names() {
        assert!(is_ignored(".~acsync-12.part"));
        assert!(is_ignored(".DS_Store"));
        assert!(is_ignored("~$report.docx"));
        assert!(!is_ignored("report.docx"));
    }

    #[test]
    fn scan_skips_ignored_and_lists_nested() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("a/b/c.txt"), "x").unwrap();
        std::fs::write(dir.path().join(".DS_Store"), "x").unwrap();
        let scanned = scan_local(dir.path()).unwrap();
        let keys: Vec<_> = scanned.keys().cloned().collect();
        assert_eq!(keys, vec!["a", "a/b", "a/b/c.txt"]);
        assert!(!scanned["a/b/c.txt"].is_dir);
    }
}
