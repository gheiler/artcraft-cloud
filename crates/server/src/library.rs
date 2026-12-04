//! Recent and starred files, what an account stores, and the trash that empties itself.
//!
//! Everything here reads the account's folder on the disk (the files are plain folders), so a
//! file changed from outside, by WebDAV or by hand, shows up in Recent like any other.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use artcraft_cloud_types::files::Usage;
use artcraft_cloud_types::FileEntry;
use rusqlite::params;

use crate::error::Error;
use crate::paths::{modified_secs, now_secs, RelPath};
use crate::state::AppState;
use crate::store::Store;

/// Most entries a walk looks at, so one account with millions of files cannot hold a thread.
const WALK_LIMIT: u64 = 1_000_000;
const PARTIAL: &str = ".artcraft-partial";

impl Store {
    /// The files changed last, newest first (folders are not listed).
    pub fn recent(&self, owner: i64, limit: usize) -> Result<Vec<FileEntry>, Error> {
        let root = self.ensure_home(owner)?;
        let mut heap: BinaryHeap<Reverse<(i64, String)>> = BinaryHeap::new();
        let mut seen = 0u64;
        let mut stack = vec![(root.clone(), String::new())];
        while let Some((dir, rel)) = stack.pop() {
            let Ok(read) = fs::read_dir(&dir) else { continue };
            for item in read.flatten() {
                seen += 1;
                if seen > WALK_LIMIT {
                    break;
                }
                let name = item.file_name().to_string_lossy().to_string();
                if name.ends_with(PARTIAL) {
                    continue;
                }
                let Ok(meta) = item.metadata() else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                if meta.is_dir() {
                    stack.push((item.path(), child));
                } else {
                    heap.push(Reverse((modified_secs(&meta), child)));
                    if heap.len() > limit {
                        heap.pop();
                    }
                }
            }
        }
        let mut found: Vec<(i64, String)> = heap.into_iter().map(|Reverse(pair)| pair).collect();
        found.sort_by(|a, b| b.cmp(a));
        let mut out = Vec::new();
        for (_, path) in found {
            if let Ok(rel) = RelPath::parse(&path) {
                if let Ok(entry) = self.stat(owner, &rel) {
                    out.push(entry);
                }
            }
        }
        Ok(out)
    }

    /// Everything starred, folders first then by name. A star whose item is gone (removed from
    /// outside) is dropped here rather than listed.
    pub fn starred(&self, owner: i64) -> Result<Vec<FileEntry>, Error> {
        let mut out = Vec::new();
        for path in self.db.all_starred(owner)? {
            let found = RelPath::parse(&path).ok().and_then(|rel| self.stat(owner, &rel).ok());
            match found {
                Some(entry) => out.push(entry),
                None => self.db.delete_star_tree(owner, &path)?,
            }
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(out)
    }

    /// Bytes, files and folders in the account, the bytes in its trash, and the free room on the disk.
    pub fn usage(&self, owner: i64) -> Result<Usage, Error> {
        let root = self.ensure_home(owner)?;
        let mut usage = Usage::default();
        let mut seen = 0u64;
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(read) = fs::read_dir(&dir) else { continue };
            for item in read.flatten() {
                seen += 1;
                if seen > WALK_LIMIT {
                    break;
                }
                let Ok(meta) = item.metadata() else { continue };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    usage.folders += 1;
                    stack.push(item.path());
                } else {
                    usage.files += 1;
                    usage.used = usage.used.saturating_add(meta.len());
                }
            }
        }
        usage.trash = self.db.trash_bytes(owner)?;
        usage.available = fs2::available_space(Path::new(&root)).ok();
        Ok(usage)
    }

    /// Delete for good everything that went to the trash before `cutoff`; returns how many items.
    pub fn purge_expired(&self, cutoff: i64) -> Result<usize, Error> {
        let mut done = 0;
        for (owner, id) in self.db.expired_trash(cutoff)? {
            match self.purge(owner, &id) {
                Ok(()) => done += 1,
                Err(err) => tracing::warn!(%owner, %id, "trash cleanup: {err}"),
            }
        }
        Ok(done)
    }
}

impl crate::db::Db {
    pub fn all_starred(&self, owner: i64) -> Result<Vec<String>, Error> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT path FROM file_stars WHERE owner_id = ?1 ORDER BY starred_at DESC")?;
            let rows = stmt.query_map(params![owner], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn trash_bytes(&self, owner: i64) -> Result<u64, Error> {
        self.with_conn(|c| {
            let total: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM trash WHERE owner_id = ?1", params![owner], |row| row.get(0))?;
            Ok(total.max(0) as u64)
        })
    }

    /// `(owner, id)` of everything deleted at or before `cutoff`.
    pub fn expired_trash(&self, cutoff: i64) -> Result<Vec<(i64, String)>, Error> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT owner_id, id FROM trash WHERE deleted_at <= ?1 ORDER BY deleted_at")?;
            let rows = stmt.query_map(params![cutoff], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }
}

/// Empties what has been in the trash longer than `ARTCRAFT_TRASH_DAYS`: a minute after start
/// (a server that was off for a while catches up), then every hour.
pub async fn trash_loop(state: AppState) {
    let days = state.config.trash_days;
    if days == 0 {
        return;
    }
    tokio::time::sleep(Duration::from_secs(60)).await;
    let mut tick = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tick.tick().await;
        let store = state.store.clone();
        let cutoff = now_secs() - days as i64 * 86_400;
        match tokio::task::spawn_blocking(move || store.purge_expired(cutoff)).await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!("trash: removed {n} items older than {days} days"),
            Ok(Err(err)) => tracing::warn!("trash cleanup failed: {err}"),
            Err(err) => tracing::warn!("trash cleanup stopped: {err}"),
        }
    }
}
