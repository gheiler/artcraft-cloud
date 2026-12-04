//! In-memory WebDAV write locks (class 2). Finder and some other clients refuse to
//! save without LOCK/UNLOCK. Locks live only in this process and expire on their own.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::paths::{now_secs, random_id, RelPath};

const DEFAULT_TIMEOUT: i64 = 600;
const MAX_TIMEOUT: i64 = 3600;

#[derive(Clone, Debug)]
pub struct DavLock {
    pub token: String,
    pub owner_id: i64,
    pub path: String,
    pub exclusive: bool,
    pub depth_infinity: bool,
    pub owner_xml: String,
    pub timeout_secs: i64,
    pub expires_at: i64,
}

#[derive(Default)]
pub struct DavLocks {
    /// `owner_id\0path` → locks on that exact resource.
    by_path: Mutex<HashMap<String, Vec<DavLock>>>,
    /// lock token → key in `by_path`.
    by_token: Mutex<HashMap<String, String>>,
}

impl DavLocks {
    pub fn lock(
        &self,
        owner_id: i64,
        rel: &RelPath,
        exclusive: bool,
        depth_infinity: bool,
        owner_xml: String,
        timeout_secs: i64,
    ) -> Result<DavLock, LockError> {
        let timeout_secs = timeout_secs.clamp(1, MAX_TIMEOUT);
        let path = rel.as_str().to_string();
        let key = path_key(owner_id, &path);
        let now = now_secs();
        let mut by_path = self.by_path.lock().map_err(|_| LockError::Busy)?;
        let mut by_token = self.by_token.lock().map_err(|_| LockError::Busy)?;
        self.purge_locked(&mut by_path, &mut by_token, now);
        if self.conflicts(&by_path, owner_id, &path, exclusive, depth_infinity) {
            return Err(LockError::Conflict);
        }
        let token = format!("opaquelocktoken:{}", random_id());
        let lock = DavLock {
            token: token.clone(),
            owner_id,
            path,
            exclusive,
            depth_infinity,
            owner_xml,
            timeout_secs,
            expires_at: now.saturating_add(timeout_secs),
        };
        by_path.entry(key.clone()).or_default().push(lock.clone());
        by_token.insert(token, key);
        Ok(lock)
    }

    pub fn refresh(
        &self,
        owner_id: i64,
        token: &str,
        timeout_secs: i64,
    ) -> Result<DavLock, LockError> {
        let timeout_secs = if timeout_secs <= 0 {
            DEFAULT_TIMEOUT
        } else {
            timeout_secs.clamp(1, MAX_TIMEOUT)
        };
        let now = now_secs();
        let mut by_path = self.by_path.lock().map_err(|_| LockError::Busy)?;
        let mut by_token = self.by_token.lock().map_err(|_| LockError::Busy)?;
        self.purge_locked(&mut by_path, &mut by_token, now);
        let key = by_token.get(token).cloned().ok_or(LockError::NotFound)?;
        let locks = by_path.get_mut(&key).ok_or(LockError::NotFound)?;
        let lock = locks
            .iter_mut()
            .find(|l| l.token == token)
            .ok_or(LockError::NotFound)?;
        if lock.owner_id != owner_id {
            return Err(LockError::Conflict);
        }
        lock.timeout_secs = timeout_secs;
        lock.expires_at = now.saturating_add(timeout_secs);
        Ok(lock.clone())
    }

    pub fn unlock(&self, owner_id: i64, token: &str) -> Result<(), LockError> {
        let now = now_secs();
        let mut by_path = self.by_path.lock().map_err(|_| LockError::Busy)?;
        let mut by_token = self.by_token.lock().map_err(|_| LockError::Busy)?;
        self.purge_locked(&mut by_path, &mut by_token, now);
        let key = by_token.get(token).cloned().ok_or(LockError::NotFound)?;
        let locks = by_path.get_mut(&key).ok_or(LockError::NotFound)?;
        let Some(index) = locks.iter().position(|l| l.token == token) else {
            return Err(LockError::NotFound);
        };
        if locks[index].owner_id != owner_id {
            return Err(LockError::Conflict);
        }
        locks.remove(index);
        if locks.is_empty() {
            by_path.remove(&key);
        }
        by_token.remove(token);
        Ok(())
    }

    /// Whether a write may proceed: either nothing holds the path, or `tokens` includes a lock
    /// that covers it.
    pub fn write_allowed(&self, owner_id: i64, rel: &RelPath, tokens: &[String]) -> bool {
        let now = now_secs();
        let Ok(mut by_path) = self.by_path.lock() else {
            return false;
        };
        let Ok(mut by_token) = self.by_token.lock() else {
            return false;
        };
        self.purge_locked(&mut by_path, &mut by_token, now);
        let covering = covering_locks(&by_path, owner_id, rel.as_str());
        if covering.is_empty() {
            return true;
        }
        covering
            .iter()
            .any(|lock| tokens.iter().any(|t| t == &lock.token))
    }

    pub fn discovery(&self, owner_id: i64, rel: &RelPath) -> Vec<DavLock> {
        let now = now_secs();
        let Ok(mut by_path) = self.by_path.lock() else {
            return Vec::new();
        };
        let Ok(mut by_token) = self.by_token.lock() else {
            return Vec::new();
        };
        self.purge_locked(&mut by_path, &mut by_token, now);
        by_path
            .get(&path_key(owner_id, rel.as_str()))
            .cloned()
            .unwrap_or_default()
    }

    pub fn drop_path_and_children(&self, owner_id: i64, rel: &RelPath) {
        let prefix = rel.as_str();
        let Ok(mut by_path) = self.by_path.lock() else {
            return;
        };
        let Ok(mut by_token) = self.by_token.lock() else {
            return;
        };
        let keys: Vec<String> = by_path
            .keys()
            .filter(|key| {
                let Some(path) = key.split_once('\0').map(|(_, p)| p) else {
                    return false;
                };
                let oid: i64 = key
                    .split_once('\0')
                    .and_then(|(id, _)| id.parse().ok())
                    .unwrap_or(-1);
                oid == owner_id
                    && (path == prefix
                        || (!prefix.is_empty()
                            && (path.starts_with(&format!("{prefix}/")) || prefix.is_empty())))
            })
            .cloned()
            .collect();
        for key in keys {
            if let Some(locks) = by_path.remove(&key) {
                for lock in locks {
                    by_token.remove(&lock.token);
                }
            }
        }
        if prefix.is_empty() {
            let keys: Vec<String> = by_path
                .keys()
                .filter(|key| {
                    key.split_once('\0')
                        .is_some_and(|(id, _)| id.parse() == Ok(owner_id))
                })
                .cloned()
                .collect();
            for key in keys {
                if let Some(locks) = by_path.remove(&key) {
                    for lock in locks {
                        by_token.remove(&lock.token);
                    }
                }
            }
        }
    }

    fn conflicts(
        &self,
        by_path: &HashMap<String, Vec<DavLock>>,
        owner_id: i64,
        path: &str,
        exclusive: bool,
        depth_infinity: bool,
    ) -> bool {
        for lock in covering_locks(by_path, owner_id, path) {
            if lock.exclusive || exclusive {
                return true;
            }
        }
        if depth_infinity {
            let child_prefix = if path.is_empty() {
                String::new()
            } else {
                format!("{path}/")
            };
            for (key, locks) in by_path {
                let Some((id, p)) = key.split_once('\0') else {
                    continue;
                };
                if id.parse() != Ok(owner_id) {
                    continue;
                }
                let is_child = if path.is_empty() {
                    !p.is_empty()
                } else {
                    p.starts_with(&child_prefix)
                };
                if is_child && locks.iter().any(|l| l.exclusive || exclusive) {
                    return true;
                }
            }
        }
        false
    }

    fn purge_locked(
        &self,
        by_path: &mut HashMap<String, Vec<DavLock>>,
        by_token: &mut HashMap<String, String>,
        now: i64,
    ) {
        let mut empty = Vec::new();
        for (key, locks) in by_path.iter_mut() {
            locks.retain(|lock| {
                if lock.expires_at <= now {
                    by_token.remove(&lock.token);
                    false
                } else {
                    true
                }
            });
            if locks.is_empty() {
                empty.push(key.clone());
            }
        }
        for key in empty {
            by_path.remove(&key);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockError {
    Conflict,
    NotFound,
    Busy,
}

pub fn parse_timeout(header: Option<&str>) -> i64 {
    let Some(header) = header else {
        return DEFAULT_TIMEOUT;
    };
    for part in header.split(',') {
        let part = part.trim();
        if part.eq_ignore_ascii_case("Infinite") {
            return MAX_TIMEOUT;
        }
        if let Some(rest) = part
            .strip_prefix("Second-")
            .or_else(|| part.strip_prefix("second-"))
        {
            if let Ok(secs) = rest.trim().parse::<i64>() {
                return secs.clamp(1, MAX_TIMEOUT);
            }
        }
    }
    DEFAULT_TIMEOUT
}

/// Tokens from `Lock-Token` and `If` headers (`<opaquelocktoken:…>` or bare).
pub fn tokens_from_headers<'a>(headers: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for value in headers {
        for chunk in value.split(['<', '>', '(', ')', ',', ' ', '\t', '\n', '\r']) {
            let token = chunk.trim();
            if token.starts_with("opaquelocktoken:") {
                out.push(token.to_string());
            }
        }
    }
    out
}

fn path_key(owner_id: i64, path: &str) -> String {
    format!("{owner_id}\0{path}")
}

fn covering_locks(
    by_path: &HashMap<String, Vec<DavLock>>,
    owner_id: i64,
    path: &str,
) -> Vec<DavLock> {
    let mut out = Vec::new();
    if let Some(locks) = by_path.get(&path_key(owner_id, path)) {
        out.extend(locks.iter().cloned());
    }
    let mut parent = path;
    while let Some((rest, _)) = parent.rsplit_once('/') {
        parent = rest;
        if let Some(locks) = by_path.get(&path_key(owner_id, parent)) {
            out.extend(locks.iter().filter(|l| l.depth_infinity).cloned());
        }
    }
    if !path.is_empty() {
        if let Some(locks) = by_path.get(&path_key(owner_id, "")) {
            out.extend(locks.iter().filter(|l| l.depth_infinity).cloned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(path: &str) -> RelPath {
        RelPath::parse(path).unwrap()
    }

    #[test]
    fn exclusive_lock_blocks_another_and_unlocks() {
        let locks = DavLocks::default();
        let a = locks
            .lock(1, &rel("doc.txt"), true, false, "finder".into(), 60)
            .unwrap();
        assert!(locks
            .lock(1, &rel("doc.txt"), true, false, "other".into(), 60)
            .is_err());
        assert!(!locks.write_allowed(1, &rel("doc.txt"), &[]));
        assert!(locks.write_allowed(1, &rel("doc.txt"), std::slice::from_ref(&a.token)));
        assert!(locks.write_allowed(1, &rel("other.txt"), &[]));
        locks.unlock(1, &a.token).unwrap();
        assert!(locks.write_allowed(1, &rel("doc.txt"), &[]));
    }

    #[test]
    fn infinite_depth_covers_children() {
        let locks = DavLocks::default();
        let a = locks
            .lock(1, &rel("folder"), true, true, "x".into(), 60)
            .unwrap();
        assert!(!locks.write_allowed(1, &rel("folder/a.txt"), &[]));
        assert!(locks.write_allowed(1, &rel("folder/a.txt"), std::slice::from_ref(&a.token)));
        assert!(locks.write_allowed(1, &rel("else.txt"), &[]));
    }
}
