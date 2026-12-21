//! The last synced state of every path, per pair (SQLite).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseEntry {
    pub is_dir: bool,
    /// The server's etag after the last sync (quoted, as the server sends it).
    pub etag: String,
    pub size: u64,
    /// Local modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// sha256 of the content both sides had (files only).
    pub hash: String,
}

pub struct StateDb {
    conn: Mutex<Connection>,
}

impl StateDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(|e| e.to_string())?)
    }

    fn init(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS entries (
                pair TEXT NOT NULL,
                path TEXT NOT NULL,
                is_dir INTEGER NOT NULL,
                etag TEXT NOT NULL,
                size INTEGER NOT NULL,
                mtime_ns INTEGER NOT NULL,
                hash TEXT NOT NULL,
                PRIMARY KEY (pair, path)
             );",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn load(&self, pair: &str) -> Result<HashMap<String, BaseEntry>, String> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT path, is_dir, etag, size, mtime_ns, hash FROM entries WHERE pair = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![pair], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    BaseEntry {
                        is_dir: row.get::<_, i64>(1)? != 0,
                        etag: row.get(2)?,
                        size: row.get::<_, i64>(3)? as u64,
                        mtime_ns: row.get(4)?,
                        hash: row.get(5)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<HashMap<_, _>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn put(&self, pair: &str, path: &str, entry: &BaseEntry) -> Result<(), String> {
        self.conn()
            .execute(
                "INSERT INTO entries (pair, path, is_dir, etag, size, mtime_ns, hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (pair, path) DO UPDATE SET is_dir = excluded.is_dir,
                   etag = excluded.etag, size = excluded.size, mtime_ns = excluded.mtime_ns,
                   hash = excluded.hash",
                params![
                    pair,
                    path,
                    entry.is_dir as i64,
                    entry.etag,
                    entry.size as i64,
                    entry.mtime_ns,
                    entry.hash
                ],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn remove(&self, pair: &str, path: &str) -> Result<(), String> {
        self.conn()
            .execute(
                "DELETE FROM entries WHERE pair = ?1 AND path = ?2",
                params![pair, path],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Forget a path and everything under it.
    pub fn remove_tree(&self, pair: &str, path: &str) -> Result<(), String> {
        let like = format!(
            "{}/%",
            path.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        self.conn()
            .execute(
                "DELETE FROM entries WHERE pair = ?1 AND (path = ?2 OR path LIKE ?3 ESCAPE '\\')",
                params![pair, path, like],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Forget a pair (its folder was unselected).
    pub fn forget_pair(&self, pair: &str) -> Result<(), String> {
        self.conn()
            .execute("DELETE FROM entries WHERE pair = ?1", params![pair])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_load_remove_tree() {
        let db = StateDb::in_memory().unwrap();
        let e = BaseEntry {
            is_dir: false,
            etag: "\"1\"".into(),
            size: 3,
            mtime_ns: 7,
            hash: "h".into(),
        };
        for p in ["a", "a/b", "a/b/c", "a_b", "ab"] {
            db.put("p", p, &e).unwrap();
        }
        db.put("other", "a", &e).unwrap();
        db.remove_tree("p", "a").unwrap();
        let mut left: Vec<_> = db.load("p").unwrap().into_keys().collect();
        left.sort();
        assert_eq!(left, vec!["a_b", "ab"]);
        assert_eq!(db.load("other").unwrap().len(), 1);
        db.forget_pair("other").unwrap();
        assert!(db.load("other").unwrap().is_empty());
    }
}
