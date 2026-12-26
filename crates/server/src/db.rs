use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Error;
use crate::paths::{mint_etag, now_secs, sha256_hex};

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

pub const LOCAL_STORAGE_ID: i64 = 1;

/// The name the built-in storage row starts with. Boot renames it to the host's
/// `ARTCRAFT_STORAGE_LABEL` when there is one (docs/storage.md); this constant is how boot
/// tells an untouched row from a name an admin chose in the Storages page.
pub const LOCAL_STORAGE_NAME: &str = "Server disk";

#[derive(Debug, Clone)]
pub struct StorageRow {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key_id: Option<Vec<u8>>,
    pub secret_access_key: Option<Vec<u8>>,
    pub is_default: bool,
    pub enabled: bool,
    pub created_at: i64,
}

pub struct NewStorage<'a> {
    pub name: &'a str,
    pub endpoint: &'a str,
    pub region: &'a str,
    pub bucket: &'a str,
    pub prefix: &'a str,
    pub path_style: bool,
    pub access_key_id: &'a [u8],
    pub secret_access_key: &'a [u8],
    pub is_default: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub disabled: bool,
    pub password_hash: String,
    pub is_super: bool,
    pub home_storage_id: Option<i64>,
    pub storage_ids: Vec<i64>,
}

impl Account {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    pub fn public(&self) -> artcraft_cloud_types::User {
        artcraft_cloud_types::User {
            id: self.id,
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            role: self.role.clone(),
            disabled: self.disabled,
            super_admin: self.is_super,
            email: None,
            mailbox: false,
            mail_sync: String::new(),
            mail_suspended: false,
            mail_access_error: None,
            apps_origin: None,
            home_storage_id: self.home_storage_id,
            storage_ids: self.storage_ids.clone(),
        }
    }
}

/// The mail server connection; `secret` is sealed (`vault`).
#[derive(Debug, Clone)]
pub struct MailConfigRow {
    pub base_url: String,
    pub auth: String,
    pub username: String,
    pub secret: Option<Vec<u8>>,
    pub public_host: String,
}

/// A user's email, linked mailbox address and mailbox password state (`MailboxRow::password_sync`).
#[derive(Debug, Clone, Default)]
pub struct UserMailInfo {
    pub email: Option<String>,
    pub mailbox: Option<String>,
    pub sync: Option<String>,
    pub suspended: bool,
    pub access_error: Option<String>,
}

/// Per user id.
pub type UserMailMap = std::collections::HashMap<i64, UserMailInfo>;

/// A user's mailbox on the mail server.
#[derive(Debug, Clone)]
pub struct MailboxRow {
    pub user_id: i64,
    pub address: String,
    pub account_id: String,
    /// The credential the JMAP proxy signs in with, sealed (`vault`): an app password of the
    /// account (`proxy_kind` `app`), or, for mailboxes made before app passwords, the generated
    /// account password (`password`) until it is replaced.
    pub secret: Vec<u8>,
    pub proxy_kind: String,
    /// The app password's credential id on the mail server, to revoke it.
    pub proxy_id: Option<String>,
    /// `synced`: the account password is the user's artcraftCloud password. `pending`: not yet
    /// (no plaintext was at hand), set at the next sign-in or password change. `failed`: the
    /// last update did not reach the server; `pending_secret` holds it for the retry.
    pub password_sync: String,
    pub sync_error: Option<String>,
    /// The new password waiting for a retry, sealed; cleared once it is on the server.
    pub pending_secret: Option<Vec<u8>>,
    pub sync_attempts: i64,
    /// artcraftCloud has suspended the account on the mail server (its person is disabled).
    pub suspended: bool,
    /// The permissions the suspension disabled, comma-separated, to lift exactly those.
    pub suspend_added: String,
    /// Why the last suspend or restore did not reach the mail server.
    pub access_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Meta {
    pub etag: String,
    pub rev: i64,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct TrashRow {
    pub id: String,
    pub storage_id: i64,
    pub storage_name: String,
    pub original_path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub deleted_at: i64,
}

pub struct NewShare<'a> {
    pub owner: i64,
    pub storage_id: i64,
    pub path: &'a str,
    pub grantee: Option<i64>,
    pub group: Option<i64>,
    pub permission: &'a str,
    pub token: Option<&'a str>,
    pub password_hash: Option<&'a str>,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ShareRow {
    pub id: i64,
    pub owner_id: i64,
    pub owner_name: String,
    pub storage_id: i64,
    pub storage_name: String,
    pub path: String,
    pub grantee_id: Option<i64>,
    pub grantee_name: Option<String>,
    pub permission: String,
    pub token: Option<String>,
    pub password_hash: Option<String>,
    pub expires_at: Option<i64>,
    pub group_id: Option<i64>,
    pub group_name: Option<String>,
}

/// A remote calendar password, sealed (`vault`), belonging to one person and one CalendarCraft account.
#[derive(Debug, Clone)]
pub struct CalendarRemoteCredential {
    pub username: String,
    pub secret: Vec<u8>,
}

/// A WebDAV app password row. The hash is argon2id; the secret is never stored in plaintext.
#[derive(Debug, Clone)]
pub struct WebDavPasswordRow {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub password_hash: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        // Set busy_timeout before journal_mode=WAL so opening right after a previous server stops
        // waits for any in-flight WAL checkpoint instead of failing immediately with SQLITE_BUSY.
        conn.pragma_update(None, "busy_timeout", "5000")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        let guard = self.conn.lock().map_err(|_| Error::Locked)?;
        f(&guard)
    }

    /// Run `f` while the database mutex is held. File renames that must stay
    /// in lock-step with an etag update use this.
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.with(f)
    }

    pub fn user_count(&self) -> Result<i64, Error> {
        self.with(|c| Ok(c.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?))
    }

    pub fn insert_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
        display_name: &str,
    ) -> Result<Account, Error> {
        self.with(|c| {
            let default_storage: Option<i64> = c
                .query_row(
                    "SELECT id FROM storages WHERE enabled = 1 ORDER BY is_default DESC, id ASC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            c.execute(
                "INSERT INTO users (username, password_hash, role, disabled, display_name, created_at, home_storage_id) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)",
                params![username, password_hash, role, display_name, now_secs(), default_storage],
            )?;
            let id = c.last_insert_rowid();
            let mut storage_ids = Vec::new();
            if let Some(sid) = default_storage {
                c.execute(
                    "INSERT OR IGNORE INTO storage_access (storage_id, user_id) VALUES (?1, ?2)",
                    params![sid, id],
                )?;
                storage_ids.push(sid);
            }
            ensure_super(c)?;
            let is_super: bool = c.query_row("SELECT is_super FROM users WHERE id = ?1", params![id], |row| row.get::<_, i64>(0))? != 0;
            Ok(Account {
                id,
                username: username.to_string(),
                display_name: display_name.to_string(),
                role: role.to_string(),
                disabled: false,
                password_hash: password_hash.to_string(),
                is_super,
                home_storage_id: default_storage,
                storage_ids,
            })
        })
    }

    pub fn user_by_username(&self, username: &str) -> Result<Option<Account>, Error> {
        self.with(|c| {
            let Some(mut acc) = c
                .query_row(
                    "SELECT id, username, display_name, role, disabled, password_hash, is_super, home_storage_id FROM users WHERE username = ?1 COLLATE NOCASE",
                    params![username],
                    map_account,
                )
                .optional()?
            else {
                return Ok(None);
            };
            acc.storage_ids = load_user_storage_ids(c, acc.id)?;
            Ok(Some(acc))
        })
    }

    pub fn user_by_id(&self, id: i64) -> Result<Option<Account>, Error> {
        self.with(|c| {
            let Some(mut acc) = c
                .query_row(
                    "SELECT id, username, display_name, role, disabled, password_hash, is_super, home_storage_id FROM users WHERE id = ?1",
                    params![id],
                    map_account,
                )
                .optional()?
            else {
                return Ok(None);
            };
            acc.storage_ids = load_user_storage_ids(c, acc.id)?;
            Ok(Some(acc))
        })
    }

    pub fn list_users(&self) -> Result<Vec<Account>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT id, username, display_name, role, disabled, password_hash, is_super, home_storage_id FROM users ORDER BY username")?;
            let mut accounts: Vec<Account> = stmt.query_map([], map_account)?.collect::<Result<Vec<_>, _>>()?;
            for acc in &mut accounts {
                acc.storage_ids = load_user_storage_ids(c, acc.id)?;
            }
            Ok(accounts)
        })
    }

    pub fn set_disabled(&self, id: i64, disabled: bool) -> Result<(), Error> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE users SET disabled = ?1 WHERE id = ?2",
                params![disabled as i64, id],
            )?;
            if changed == 0 {
                return Err(Error::NotFound);
            }
            if disabled {
                c.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
            }
            Ok(())
        })
    }

    pub fn set_password(&self, id: i64, password_hash: &str) -> Result<(), Error> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                params![password_hash, id],
            )?;
            if changed == 0 {
                return Err(Error::NotFound);
            }
            c.execute("DELETE FROM sessions WHERE user_id = ?1", params![id])?;
            Ok(())
        })
    }

    pub const WEBDAV_PASSWORD_LIMIT: usize = 10;

    pub fn list_webdav_passwords(&self, user_id: i64) -> Result<Vec<WebDavPasswordRow>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, user_id, name, password_hash, created_at, last_used_at
                 FROM webdav_passwords WHERE user_id = ?1 ORDER BY created_at, id",
            )?;
            let rows = stmt
                .query_map(params![user_id], webdav_password_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn insert_webdav_password(
        &self,
        user_id: i64,
        name: &str,
        password_hash: &str,
    ) -> Result<WebDavPasswordRow, Error> {
        self.with(|c| {
            let count: i64 = c.query_row("SELECT COUNT(*) FROM webdav_passwords WHERE user_id = ?1", params![user_id], |row| row.get(0))?;
            if count >= Self::WEBDAV_PASSWORD_LIMIT as i64 {
                return Err(Error::Invalid("too many WebDAV passwords".into()));
            }
            let now = now_secs();
            c.execute(
                "INSERT INTO webdav_passwords (user_id, name, password_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![user_id, name, password_hash, now],
            )?;
            let id = c.last_insert_rowid();
            Ok(WebDavPasswordRow { id, user_id, name: name.to_string(), password_hash: password_hash.to_string(), created_at: now, last_used_at: None })
        })
    }

    pub fn delete_webdav_password(&self, user_id: i64, id: i64) -> Result<(), Error> {
        self.with(|c| {
            let changed = c.execute(
                "DELETE FROM webdav_passwords WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
            )?;
            if changed == 0 {
                Err(Error::NotFound)
            } else {
                Ok(())
            }
        })
    }

    pub fn touch_webdav_password(&self, id: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE webdav_passwords SET last_used_at = ?1 WHERE id = ?2",
                params![now_secs(), id],
            )?;
            Ok(())
        })
    }

    pub fn user_email(&self, id: i64) -> Result<Option<String>, Error> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT email FROM users WHERE id = ?1",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
        })
    }

    /// Set or clear a user's email. `Exists` when another user has it.
    pub fn set_user_email(&self, id: i64, email: Option<&str>) -> Result<(), Error> {
        self.with(|c| {
            match c.execute(
                "UPDATE users SET email = ?1 WHERE id = ?2",
                params![email, id],
            ) {
                Ok(0) => Err(Error::NotFound),
                Ok(_) => Ok(()),
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    Err(Error::Exists)
                }
                Err(err) => Err(err.into()),
            }
        })
    }

    /// Every user's email and linked mailbox address, by user id.
    pub fn user_mail(&self) -> Result<UserMailMap, Error> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT u.id, u.email, m.address, m.password_sync, m.suspended, m.access_error FROM users u LEFT JOIN mailboxes m ON m.user_id = u.id")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    UserMailInfo { email: row.get(1)?, mailbox: row.get(2)?, sync: row.get(3)?, suspended: row.get::<_, Option<bool>>(4)?.unwrap_or(false), access_error: row.get(5)? },
                ))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    pub fn mail_config(&self) -> Result<Option<MailConfigRow>, Error> {
        self.with(|c| {
            c.query_row("SELECT base_url, auth, username, secret, public_host FROM mail_config WHERE id = 1", [], |row| {
                Ok(MailConfigRow { base_url: row.get(0)?, auth: row.get(1)?, username: row.get(2)?, secret: row.get(3)?, public_host: row.get(4)? })
            })
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn set_mail_config(&self, row: &MailConfigRow) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO mail_config (id, base_url, auth, username, secret, public_host, updated_at) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET base_url = excluded.base_url, auth = excluded.auth, username = excluded.username, secret = excluded.secret,
                 public_host = excluded.public_host, updated_at = excluded.updated_at",
                params![row.base_url, row.auth, row.username, row.secret, row.public_host, now_secs()],
            )?;
            Ok(())
        })
    }

    /// A server-wide setting (`server_settings`), if it was ever stored.
    pub fn server_setting(&self, key: &str) -> Result<Option<String>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT value FROM server_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn set_server_setting(&self, key: &str, value: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO server_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, now_secs()],
            )?;
            Ok(())
        })
    }

    pub fn clear_mail_config(&self) -> Result<(), Error> {
        self.with(|c| {
            c.execute("DELETE FROM mail_config", [])?;
            Ok(())
        })
    }

    pub fn mailbox(&self, user_id: i64) -> Result<Option<MailboxRow>, Error> {
        self.with(|c| {
            c.query_row(
                &format!("SELECT {MAILBOX_COLUMNS} FROM mailboxes WHERE user_id = ?1"),
                params![user_id],
                mailbox_row,
            )
            .optional()
            .map_err(Error::from)
        })
    }

    /// Mailboxes with a password change waiting for the mail server.
    pub fn mailboxes_to_retry(&self) -> Result<Vec<MailboxRow>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {MAILBOX_COLUMNS} FROM mailboxes WHERE pending_secret IS NOT NULL"
            ))?;
            let rows = stmt.query_map([], mailbox_row)?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Mailboxes whose suspension on the mail server does not match their person.
    pub fn mailboxes_to_reconcile(&self) -> Result<Vec<(MailboxRow, bool)>, Error> {
        self.with(|c| {
            let columns = MAILBOX_COLUMNS.split(", ").map(|col| format!("m.{col}")).collect::<Vec<_>>().join(", ");
            let mut stmt = c.prepare(&format!("SELECT {columns}, u.disabled FROM mailboxes m JOIN users u ON u.id = m.user_id WHERE m.suspended != u.disabled"))?;
            let rows = stmt.query_map([], |row| Ok((mailbox_row(row)?, row.get::<_, bool>(13)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// The mail server now matches (`suspended`), with what the suspension disabled.
    pub fn mailbox_access(&self, user_id: i64, suspended: bool, added: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute("UPDATE mailboxes SET suspended = ?2, suspend_added = ?3, access_error = NULL WHERE user_id = ?1", params![user_id, suspended, added])?;
            Ok(())
        })
    }

    pub fn mailbox_access_failed(&self, user_id: i64, error: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE mailboxes SET access_error = ?2 WHERE user_id = ?1",
                params![user_id, error],
            )?;
            Ok(())
        })
    }

    /// The proxy now signs in with an app password.
    pub fn set_mailbox_proxy(
        &self,
        user_id: i64,
        secret: &[u8],
        proxy_id: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute("UPDATE mailboxes SET secret = ?2, proxy_kind = 'app', proxy_id = ?3 WHERE user_id = ?1", params![user_id, secret, proxy_id])?;
            Ok(())
        })
    }

    /// The account password is the user's password now.
    pub fn mailbox_synced(&self, user_id: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE mailboxes SET password_sync = 'synced', sync_error = NULL, pending_secret = NULL, sync_attempts = 0, synced_at = ?2 WHERE user_id = ?1",
                params![user_id, now_secs()],
            )?;
            Ok(())
        })
    }

    /// The update did not reach the server; keep `pending` (sealed) for a retry, or `None` to stop.
    pub fn mailbox_sync_failed(
        &self,
        user_id: i64,
        error: &str,
        pending: Option<&[u8]>,
        attempts: i64,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE mailboxes SET password_sync = 'failed', sync_error = ?2, pending_secret = ?3, sync_attempts = ?4 WHERE user_id = ?1",
                params![user_id, error, pending, attempts],
            )?;
            Ok(())
        })
    }

    pub fn link_mailbox(&self, row: &MailboxRow) -> Result<(), Error> {
        self.with(|c| {
            match c.execute(
                "INSERT INTO mailboxes (user_id, address, account_id, secret, proxy_kind, proxy_id, password_sync, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![row.user_id, row.address, row.account_id, row.secret, row.proxy_kind, row.proxy_id, row.password_sync, now_secs()],
            ) {
                Ok(_) => Ok(()),
                Err(rusqlite::Error::SqliteFailure(err, _)) if err.code == rusqlite::ErrorCode::ConstraintViolation => Err(Error::Exists),
                Err(err) => Err(err.into()),
            }
        })
    }

    pub fn unlink_mailbox(&self, user_id: i64) -> Result<bool, Error> {
        self.with(|c| {
            Ok(c.execute("DELETE FROM mailboxes WHERE user_id = ?1", params![user_id])? > 0)
        })
    }

    pub fn enabled_admin_count(&self) -> Result<i64, Error> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0",
                [],
                |row| row.get(0),
            )?)
        })
    }

    pub fn insert_session(&self, token: &str, user_id: i64, ttl: i64) -> Result<(), Error> {
        let hash = sha256_hex(token.as_bytes());
        let now = now_secs();
        self.with(|c| {
            c.execute(
                "INSERT INTO sessions (token_hash, user_id, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![hash, user_id, now + ttl, now],
            )?;
            Ok(())
        })
    }

    pub fn session_user(&self, token: &str) -> Result<Option<Account>, Error> {
        let hash = sha256_hex(token.as_bytes());
        let now = now_secs();
        self.with(|c| {
            let row = c
                .query_row(
                    "SELECT u.id, u.username, u.display_name, u.role, u.disabled, u.password_hash, s.expires_at, u.is_super, u.home_storage_id
                     FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
                    params![hash],
                    |row| {
                        Ok((
                            Account {
                                id: row.get(0)?,
                                username: row.get(1)?,
                                display_name: row.get(2)?,
                                role: row.get(3)?,
                                disabled: row.get::<_, i64>(4)? != 0,
                                password_hash: row.get(5)?,
                                is_super: row.get::<_, i64>(7)? != 0,
                                home_storage_id: row.get(8)?,
                                storage_ids: Vec::new(),
                            },
                            row.get::<_, i64>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((mut account, expires)) = row else {
                return Ok(None);
            };
            if expires < now {
                c.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash])?;
                return Ok(None);
            }
            account.storage_ids = load_user_storage_ids(c, account.id)?;
            Ok(Some(account))
        })
    }

    pub fn delete_session(&self, token: &str) -> Result<(), Error> {
        let hash = sha256_hex(token.as_bytes());
        self.with(|c| {
            c.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash])?;
            Ok(())
        })
    }

    pub fn list_storages(&self) -> Result<Vec<StorageRow>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                 FROM storages ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], map_storage)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn get_storage(&self, id: i64) -> Result<Option<StorageRow>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                 FROM storages WHERE id = ?1",
                params![id],
                map_storage,
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn insert_s3_storage(&self, storage: NewStorage<'_>) -> Result<StorageRow, Error> {
        self.with(|c| {
            if storage.is_default {
                c.execute("UPDATE storages SET is_default = 0", [])?;
            }
            let now = now_secs();
            c.execute(
                "INSERT INTO storages (name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at)
                 VALUES (?1, 's3', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    storage.name,
                    storage.endpoint,
                    storage.region,
                    storage.bucket,
                    storage.prefix,
                    storage.path_style as i64,
                    storage.access_key_id,
                    storage.secret_access_key,
                    storage.is_default as i64,
                    storage.enabled as i64,
                    now
                ],
            )?;
            let id = c.last_insert_rowid();
            c.query_row(
                "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                 FROM storages WHERE id = ?1",
                params![id],
                map_storage,
            )
            .map_err(Error::from)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_storage(
        &self,
        id: i64,
        name: &str,
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
        path_style: bool,
        access_key_id: Option<&[u8]>,
        secret_access_key: Option<&[u8]>,
        is_default: bool,
        enabled: bool,
    ) -> Result<StorageRow, Error> {
        self.with(|c| {
            let existing = c
                .query_row(
                    "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                     FROM storages WHERE id = ?1",
                    params![id],
                    map_storage,
                )
                .optional()?
                .ok_or(Error::NotFound)?;
            if is_default {
                if !enabled {
                    return Err(Error::Invalid("a disabled storage cannot be the default".into()));
                }
                c.execute("UPDATE storages SET is_default = 0", [])?;
            }
            if existing.kind == "local" {
                c.execute(
                    "UPDATE storages SET name = ?1, is_default = ?2, enabled = ?3 WHERE id = ?4",
                    params![name, is_default as i64, enabled as i64, id],
                )?;
            } else {
                let ak = access_key_id.or(existing.access_key_id.as_deref());
                let sk = secret_access_key.or(existing.secret_access_key.as_deref());
                c.execute(
                    "UPDATE storages SET name = ?1, endpoint = ?2, region = ?3, bucket = ?4, prefix = ?5, path_style = ?6,
                     access_key_id = ?7, secret_access_key = ?8, is_default = ?9, enabled = ?10 WHERE id = ?11",
                    params![
                        name,
                        endpoint,
                        region,
                        bucket,
                        prefix,
                        path_style as i64,
                        ak,
                        sk,
                        is_default as i64,
                        enabled as i64,
                        id
                    ],
                )?;
            }
            c.query_row(
                "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                 FROM storages WHERE id = ?1",
                params![id],
                map_storage,
            )
            .map_err(Error::from)
        })
    }

    /// The built-in storage backs whatever the host keeps at the storage folder (docs/storage.md):
    /// a plain disk, or a bucket an rclone container mounted there. When cloud-init mounted a
    /// bucket, the install writes where into `ARTCRAFT_STORAGE_LABEL`, and boot renames the row so
    /// people see the bucket instead of "Server disk". A name an admin chose in the Storages page
    /// is kept.
    pub fn rename_local_storage_if_untouched(&self, label: &str) -> Result<(), Error> {
        self.with(|c| {
            let untouched: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM storages WHERE id = ?1 AND name = ?2)",
                params![LOCAL_STORAGE_ID, LOCAL_STORAGE_NAME],
                |r| r.get(0),
            )?;
            if untouched {
                c.execute(
                    "UPDATE storages SET name = ?1 WHERE id = ?2",
                    params![label, LOCAL_STORAGE_ID],
                )?;
            }
            Ok(())
        })
    }

    pub fn delete_storage(&self, id: i64) -> Result<(), Error> {
        if id == LOCAL_STORAGE_ID {
            return Err(Error::Invalid(
                "the built-in server disk storage cannot be deleted".into(),
            ));
        }
        self.with(|c| {
            let changed = c.execute("DELETE FROM storages WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(Error::NotFound);
            }
            c.execute("DELETE FROM file_meta WHERE storage_id = ?1", params![id])?;
            c.execute("DELETE FROM file_stars WHERE storage_id = ?1", params![id])?;
            c.execute("DELETE FROM trash WHERE storage_id = ?1", params![id])?;
            c.execute("DELETE FROM shares WHERE storage_id = ?1", params![id])?;
            // If we deleted the default storage, fall back to local storage.
            let has_default: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM storages WHERE is_default = 1)",
                [],
                |r| r.get(0),
            )?;
            if !has_default {
                c.execute(
                    "UPDATE storages SET is_default = 1 WHERE id = ?1",
                    params![LOCAL_STORAGE_ID],
                )?;
            }
            Ok(())
        })
    }

    pub fn storage_users(&self, storage_id: i64) -> Result<Vec<i64>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT user_id FROM storage_access WHERE storage_id = ?1 ORDER BY user_id",
            )?;
            let rows = stmt.query_map(params![storage_id], |r| r.get(0))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn set_storage_users(&self, storage_id: i64, user_ids: &[i64]) -> Result<(), Error> {
        self.with(|c| {
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM storages WHERE id = ?1)",
                params![storage_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(Error::NotFound);
            }
            c.execute(
                "DELETE FROM storage_access WHERE storage_id = ?1",
                params![storage_id],
            )?;
            for &uid in user_ids {
                c.execute(
                    "INSERT OR IGNORE INTO storage_access (storage_id, user_id) VALUES (?1, ?2)",
                    params![storage_id, uid],
                )?;
            }
            // Clear home_storage_id for users who lost access to this storage.
            c.execute(
                "UPDATE users SET home_storage_id = NULL WHERE home_storage_id = ?1
                 AND id NOT IN (SELECT user_id FROM storage_access WHERE storage_id = ?1)",
                params![storage_id],
            )?;
            Ok(())
        })
    }

    pub fn grant_storage_to_all_users(&self, storage_id: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO storage_access (storage_id, user_id) SELECT ?1, id FROM users",
                params![storage_id],
            )?;
            Ok(())
        })
    }

    pub fn set_user_storages(
        &self,
        user_id: i64,
        storage_ids: &[i64],
        home_storage_id: Option<i64>,
    ) -> Result<(), Error> {
        self.with(|c| {
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id = ?1)",
                params![user_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(Error::NotFound);
            }
            if let Some(home) = home_storage_id {
                if !storage_ids.contains(&home) {
                    return Err(Error::Invalid(
                        "home storage must be one of the user's permitted storages".into(),
                    ));
                }
            }
            c.execute(
                "DELETE FROM storage_access WHERE user_id = ?1",
                params![user_id],
            )?;
            for &sid in storage_ids {
                let s_exists: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storages WHERE id = ?1)",
                    params![sid],
                    |r| r.get(0),
                )?;
                if !s_exists {
                    return Err(Error::Invalid(format!("unknown storage {sid}")));
                }
                c.execute(
                    "INSERT OR IGNORE INTO storage_access (storage_id, user_id) VALUES (?1, ?2)",
                    params![sid, user_id],
                )?;
            }
            let effective_home = home_storage_id.or_else(|| storage_ids.first().copied());
            c.execute(
                "UPDATE users SET home_storage_id = ?1 WHERE id = ?2",
                params![effective_home, user_id],
            )?;
            Ok(())
        })
    }

    pub fn user_storages(&self, user_id: i64) -> Result<Vec<StorageRow>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT s.id, s.name, s.kind, s.endpoint, s.region, s.bucket, s.prefix, s.path_style,
                        s.access_key_id, s.secret_access_key, s.is_default, s.enabled, s.created_at
                 FROM storages s
                 JOIN storage_access a ON a.storage_id = s.id
                 WHERE a.user_id = ?1 AND s.enabled = 1
                 ORDER BY s.is_default DESC, s.id ASC",
            )?;
            let rows = stmt.query_map(params![user_id], map_storage)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn user_can_access_storage(&self, user_id: i64, storage_id: i64) -> Result<bool, Error> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM storage_access a
                    JOIN storages s ON s.id = a.storage_id
                    WHERE a.user_id = ?1 AND a.storage_id = ?2 AND s.enabled = 1
                 )",
                params![user_id, storage_id],
                |r| r.get::<_, i64>(0),
            )? != 0)
        })
    }

    /// Resolves either the explicitly requested `storage_id` (checking permission & enabled)
    /// or the user's `home_storage_id` / first permitted enabled storage.
    pub fn resolve_user_storage(
        &self,
        user_id: i64,
        requested: Option<i64>,
    ) -> Result<StorageRow, Error> {
        self.with(|c| {
            if let Some(sid) = requested {
                let row = c
                    .query_row(
                        "SELECT id, name, kind, endpoint, region, bucket, prefix, path_style, access_key_id, secret_access_key, is_default, enabled, created_at
                         FROM storages WHERE id = ?1",
                        params![sid],
                        map_storage,
                    )
                    .optional()?
                    .ok_or(Error::NotFound)?;
                if !row.enabled {
                    return Err(Error::Forbidden("this storage is disabled".into()));
                }
                let allowed: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_access WHERE storage_id = ?1 AND user_id = ?2)",
                    params![sid, user_id],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if !allowed {
                    return Err(Error::Forbidden("you do not have permission to use this storage".into()));
                }
                return Ok(row);
            }
            let home_id: Option<i64> = c
                .query_row("SELECT home_storage_id FROM users WHERE id = ?1", params![user_id], |r| r.get(0))
                .optional()?
                .flatten();
            if let Some(hid) = home_id {
                if let Some(row) = c
                    .query_row(
                        "SELECT s.id, s.name, s.kind, s.endpoint, s.region, s.bucket, s.prefix, s.path_style,
                                s.access_key_id, s.secret_access_key, s.is_default, s.enabled, s.created_at
                         FROM storages s
                         JOIN storage_access a ON a.storage_id = s.id
                         WHERE s.id = ?1 AND a.user_id = ?2 AND s.enabled = 1",
                        params![hid, user_id],
                        map_storage,
                    )
                    .optional()?
                {
                    return Ok(row);
                }
            }
            c.query_row(
                "SELECT s.id, s.name, s.kind, s.endpoint, s.region, s.bucket, s.prefix, s.path_style,
                        s.access_key_id, s.secret_access_key, s.is_default, s.enabled, s.created_at
                 FROM storages s
                 JOIN storage_access a ON a.storage_id = s.id
                 WHERE a.user_id = ?1 AND s.enabled = 1
                 ORDER BY s.is_default DESC, s.id ASC
                 LIMIT 1",
                params![user_id],
                map_storage,
            )
            .optional()?
            .ok_or_else(|| Error::Forbidden("you do not have access to any storage".into()))
        })
    }

    pub fn meta(&self, owner: i64, storage_id: i64, path: &str) -> Result<Option<Meta>, Error> {
        self.with(|c| meta_of(c, owner, storage_id, path))
    }

    pub fn upsert_meta(
        &self,
        owner: i64,
        storage_id: i64,
        path: &str,
        is_dir: bool,
        rev: i64,
        etag: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO file_meta (owner_id, storage_id, path, etag, rev, is_dir) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(owner_id, storage_id, path) DO UPDATE SET etag = excluded.etag, rev = excluded.rev, is_dir = excluded.is_dir",
                params![owner, storage_id, path, etag, rev, is_dir as i64],
            )?;
            Ok(())
        })
    }

    pub fn next_file_etag(
        &self,
        owner: i64,
        storage_id: i64,
        path: &str,
        is_dir: bool,
    ) -> Result<String, Error> {
        self.with(|c| {
            let current = meta_of(c, owner, storage_id, path)?;
            let rev = current.map(|m| m.rev.saturating_add(1)).unwrap_or(1);
            let etag = mint_etag(rev);
            c.execute(
                "INSERT INTO file_meta (owner_id, storage_id, path, etag, rev, is_dir) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(owner_id, storage_id, path) DO UPDATE SET etag = excluded.etag, rev = excluded.rev, is_dir = excluded.is_dir",
                params![owner, storage_id, path, etag, rev, is_dir as i64],
            )?;
            Ok(etag)
        })
    }

    pub fn ensure_etag(
        &self,
        owner: i64,
        storage_id: i64,
        path: &str,
        is_dir: bool,
    ) -> Result<String, Error> {
        self.with(|c| {
            if let Some(meta) = meta_of(c, owner, storage_id, path)? {
                return Ok(meta.etag);
            }
            let etag = mint_etag(1);
            c.execute(
                "INSERT INTO file_meta (owner_id, storage_id, path, etag, rev, is_dir) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                params![owner, storage_id, path, etag, is_dir as i64],
            )?;
            Ok(etag)
        })
    }

    pub fn delete_meta_tree(&self, owner: i64, storage_id: i64, path: &str) -> Result<(), Error> {
        self.with(|c| {
            if path.is_empty() {
                return Err(Error::BadPath);
            }
            c.execute(
                "DELETE FROM file_meta WHERE owner_id = ?1 AND storage_id = ?2 AND (path = ?3 OR path LIKE ?4)",
                params![owner, storage_id, path, format!("{path}/%")],
            )?;
            Ok(())
        })
    }

    pub fn rewrite_meta_prefix(
        &self,
        owner: i64,
        storage_id: i64,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE file_meta SET path = ?1 || substr(path, length(?2) + 1)
                 WHERE owner_id = ?3 AND storage_id = ?4 AND (path = ?2 OR path LIKE ?5)",
                params![to, from, owner, storage_id, format!("{from}/%")],
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_trash(
        &self,
        id: &str,
        owner: i64,
        storage_id: i64,
        original: &str,
        name: &str,
        is_dir: bool,
        size: u64,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO trash (id, owner_id, storage_id, original_path, name, is_dir, size, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, owner, storage_id, original, name, is_dir as i64, size as i64, now_secs()],
            )?;
            Ok(())
        })
    }

    pub fn list_trash(&self, owner: i64) -> Result<Vec<TrashRow>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id, t.storage_id, COALESCE(s.name, ''), t.original_path, t.name, t.is_dir, t.size, t.deleted_at
                 FROM trash t
                 LEFT JOIN storages s ON s.id = t.storage_id
                 WHERE t.owner_id = ?1
                 ORDER BY t.deleted_at DESC",
            )?;
            let rows = stmt.query_map(params![owner], |row| {
                Ok(TrashRow {
                    id: row.get(0)?,
                    storage_id: row.get(1)?,
                    storage_name: row.get(2)?,
                    original_path: row.get(3)?,
                    name: row.get(4)?,
                    is_dir: row.get::<_, i64>(5)? != 0,
                    size: row.get::<_, i64>(6)? as u64,
                    deleted_at: row.get(7)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn trash(&self, owner: i64, id: &str) -> Result<Option<TrashRow>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT t.id, t.storage_id, COALESCE(s.name, ''), t.original_path, t.name, t.is_dir, t.size, t.deleted_at
                 FROM trash t
                 LEFT JOIN storages s ON s.id = t.storage_id
                 WHERE t.owner_id = ?1 AND t.id = ?2",
                params![owner, id],
                |row| {
                    Ok(TrashRow {
                        id: row.get(0)?,
                        storage_id: row.get(1)?,
                        storage_name: row.get(2)?,
                        original_path: row.get(3)?,
                        name: row.get(4)?,
                        is_dir: row.get::<_, i64>(5)? != 0,
                        size: row.get::<_, i64>(6)? as u64,
                        deleted_at: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn delete_trash(&self, owner: i64, id: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "DELETE FROM trash WHERE owner_id = ?1 AND id = ?2",
                params![owner, id],
            )?;
            Ok(())
        })
    }

    pub fn trash_ids(&self, owner: i64) -> Result<Vec<(i64, String)>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT storage_id, id FROM trash WHERE owner_id = ?1")?;
            let rows = stmt.query_map(params![owner], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn insert_share(&self, share: NewShare<'_>) -> Result<i64, Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO shares (owner_id, storage_id, path, grantee_id, permission, token, password_hash, expires_at, created_at, group_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![share.owner, share.storage_id, share.path, share.grantee, share.permission, share.token, share.password_hash, share.expires_at, now_secs(), share.group],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn update_user_share(
        &self,
        id: i64,
        permission: &str,
        expires_at: Option<i64>,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE shares SET permission = ?1, expires_at = ?2 WHERE id = ?3",
                params![permission, expires_at, id],
            )?;
            Ok(())
        })
    }

    pub fn find_user_share(
        &self,
        owner: i64,
        storage_id: i64,
        path: &str,
        grantee: i64,
    ) -> Result<Option<i64>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT id FROM shares WHERE owner_id = ?1 AND storage_id = ?2 AND path = ?3 AND grantee_id = ?4",
                params![owner, storage_id, path, grantee],
                |row| row.get(0),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn shares_out(&self, owner: i64) -> Result<Vec<ShareRow>, Error> {
        self.with(|c| query_shares(c, "s.owner_id = ?1", owner))
    }

    pub fn shares_in(&self, grantee: i64) -> Result<Vec<ShareRow>, Error> {
        let now = now_secs();
        self.with(|c| {
            let sql = format!(
                "{} AND (s.expires_at IS NULL OR s.expires_at > ?2) AND s.owner_id != ?1 ORDER BY s.id DESC",
                share_select("(s.grantee_id = ?1 OR s.group_id IN (SELECT group_id FROM group_members WHERE user_id = ?1))")
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![grantee, now], map_share)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }

    pub fn find_group_share(
        &self,
        owner: i64,
        storage_id: i64,
        path: &str,
        group: i64,
    ) -> Result<Option<i64>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT id FROM shares WHERE owner_id = ?1 AND storage_id = ?2 AND path = ?3 AND group_id = ?4",
                params![owner, storage_id, path, group],
                |row| row.get(0),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn in_group(&self, user: i64, group: i64) -> Result<bool, Error> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM group_members WHERE user_id = ?1 AND group_id = ?2",
                params![user, group],
                |row| row.get::<_, i64>(0),
            )? > 0)
        })
    }

    pub fn set_role(&self, id: i64, role: &str) -> Result<(), Error> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE users SET role = ?1 WHERE id = ?2 AND is_super = 0",
                params![role, id],
            )?;
            if changed == 0 {
                return Err(Error::NotFound);
            }
            Ok(())
        })
    }

    pub fn create_group(&self, name: &str) -> Result<i64, Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO groups (name, created_at) VALUES (?1, ?2)",
                params![name, now_secs()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn delete_group(&self, id: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute("DELETE FROM shares WHERE group_id = ?1", params![id])?;
            c.execute("DELETE FROM group_members WHERE group_id = ?1", params![id])?;
            if c.execute("DELETE FROM groups WHERE id = ?1", params![id])? == 0 {
                return Err(Error::NotFound);
            }
            Ok(())
        })
    }

    pub fn group_by_name(&self, name: &str) -> Result<Option<(i64, String)>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT id, name FROM groups WHERE name = ?1 COLLATE NOCASE",
                params![name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    /// Every group with the usernames of its members.
    pub fn list_groups(&self) -> Result<Vec<artcraft_cloud_types::Group>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT id, name FROM groups ORDER BY name COLLATE NOCASE")?;
            let groups = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
            let mut members = c.prepare(
                "SELECT u.username FROM group_members m JOIN users u ON u.id = m.user_id WHERE m.group_id = ?1 ORDER BY u.username",
            )?;
            let mut out = Vec::new();
            for (id, name) in groups {
                let names = members.query_map(params![id], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
                out.push(artcraft_cloud_types::Group { id, name, members: names });
            }
            Ok(out)
        })
    }

    pub fn add_member(&self, group: i64, user: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO group_members (group_id, user_id) VALUES (?1, ?2)",
                params![group, user],
            )?;
            Ok(())
        })
    }

    pub fn remove_member(&self, group: i64, user: i64) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "DELETE FROM group_members WHERE group_id = ?1 AND user_id = ?2",
                params![group, user],
            )?;
            Ok(())
        })
    }

    pub fn setting(&self, user: i64, app: &str) -> Result<Option<String>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT data FROM app_settings WHERE user_id = ?1 AND app = ?2",
                params![user, app],
                |row| row.get(0),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn put_setting(&self, user: i64, app: &str, data: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO app_settings (user_id, app, data, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id, app) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                params![user, app, data, now_secs()],
            )?;
            Ok(())
        })
    }

    pub fn share_by_id(&self, id: i64) -> Result<Option<ShareRow>, Error> {
        self.with(|c| {
            c.query_row(&share_select("s.id = ?1"), params![id], map_share)
                .optional()
                .map_err(Error::from)
        })
    }

    pub fn share_by_token(&self, token: &str) -> Result<Option<ShareRow>, Error> {
        self.with(|c| {
            c.query_row(&share_select("s.token = ?1"), params![token], map_share)
                .optional()
                .map_err(Error::from)
        })
    }

    pub fn delete_share(&self, owner: i64, id: i64) -> Result<(), Error> {
        self.with(|c| {
            let changed = c.execute(
                "DELETE FROM shares WHERE id = ?1 AND owner_id = ?2",
                params![id, owner],
            )?;
            if changed == 0 {
                Err(Error::NotFound)
            } else {
                Ok(())
            }
        })
    }

    pub fn delete_share_tree(&self, owner: i64, storage_id: i64, path: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "DELETE FROM shares WHERE owner_id = ?1 AND storage_id = ?2 AND (path = ?3 OR path LIKE ?4)",
                params![owner, storage_id, path, format!("{path}/%")],
            )?;
            Ok(())
        })
    }

    /// Star or unstar `path` (a file or a folder of this person's drive).
    pub fn set_star(&self, owner: i64, storage_id: i64, path: &str, on: bool) -> Result<(), Error> {
        self.with(|c| {
            if on {
                c.execute(
                    "INSERT OR IGNORE INTO file_stars (owner_id, storage_id, path, starred_at) VALUES (?1, ?2, ?3, ?4)",
                    params![owner, storage_id, path, now_secs()],
                )?;
            } else {
                c.execute(
                    "DELETE FROM file_stars WHERE owner_id = ?1 AND storage_id = ?2 AND path = ?3",
                    params![owner, storage_id, path],
                )?;
            }
            Ok(())
        })
    }

    /// The starred paths directly inside `dir` (`""` is the top).
    pub fn starred_in(&self, owner: i64, storage_id: i64, dir: &str) -> Result<Vec<String>, Error> {
        self.with(|c| {
            let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
            let mut stmt = c.prepare(
                "SELECT path FROM file_stars WHERE owner_id = ?1 AND storage_id = ?2 AND substr(path, 1, length(?3)) = ?3",
            )?;
            let rows = stmt.query_map(params![owner, storage_id, prefix], |row| row.get::<_, String>(0))?;
            let all = rows.collect::<Result<Vec<_>, _>>()?;
            Ok(all.into_iter().filter(|path| !path[prefix.len()..].contains('/')).collect())
        })
    }

    /// Forget the stars of `path` and of everything inside it (it moved to the trash).
    pub fn delete_star_tree(&self, owner: i64, storage_id: i64, path: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "DELETE FROM file_stars WHERE owner_id = ?1 AND storage_id = ?2 AND (path = ?3 OR substr(path, 1, length(?3) + 1) = ?3 || '/')",
                params![owner, storage_id, path],
            )?;
            Ok(())
        })
    }

    /// Stars follow a rename or move of `from` (and everything inside it) to `to`.
    pub fn rewrite_star_prefix(
        &self,
        owner: i64,
        storage_id: i64,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE file_stars SET path = ?1 || substr(path, length(?2) + 1)
                 WHERE owner_id = ?3 AND storage_id = ?4 AND (path = ?2 OR substr(path, 1, length(?2) + 1) = ?2 || '/')",
                params![to, from, owner, storage_id],
            )?;
            Ok(())
        })
    }

    pub fn rewrite_share_prefix(
        &self,
        owner: i64,
        storage_id: i64,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "UPDATE shares SET path = ?1 || substr(path, length(?2) + 1)
                 WHERE owner_id = ?3 AND storage_id = ?4 AND (path = ?2 OR path LIKE ?5)",
                params![to, from, owner, storage_id, format!("{from}/%")],
            )?;
            Ok(())
        })
    }

    pub fn set_calendar_remote_credential(
        &self,
        user_id: i64,
        account_id: &str,
        username: &str,
        secret: &[u8],
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO calendar_remote_credentials (user_id, account_id, username, secret, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(user_id, account_id) DO UPDATE SET username = excluded.username, secret = excluded.secret, updated_at = excluded.updated_at",
                params![user_id, account_id, username, secret, now_secs()],
            )?;
            Ok(())
        })
    }

    pub fn calendar_remote_credential(
        &self,
        user_id: i64,
        account_id: &str,
    ) -> Result<Option<CalendarRemoteCredential>, Error> {
        self.with(|c| {
            c.query_row(
                "SELECT username, secret FROM calendar_remote_credentials WHERE user_id = ?1 AND account_id = ?2",
                params![user_id, account_id],
                |row| Ok(CalendarRemoteCredential { username: row.get(0)?, secret: row.get(1)? }),
            )
            .optional()
            .map_err(Error::from)
        })
    }

    pub fn delete_calendar_remote_credential(
        &self,
        user_id: i64,
        account_id: &str,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "DELETE FROM calendar_remote_credentials WHERE user_id = ?1 AND account_id = ?2",
                params![user_id, account_id],
            )?;
            Ok(())
        })
    }

    /// A consistent copy of the whole database at `path` (which must not exist), while it is in use.
    pub fn backup_into(&self, path: &Path) -> Result<(), Error> {
        let target = path
            .to_str()
            .ok_or_else(|| Error::Invalid("backup path is not UTF-8".into()))?
            .to_string();
        self.with(|c| {
            c.execute("VACUUM INTO ?1", [target])?;
            Ok(())
        })
    }

    pub fn ping(&self) -> Result<(), Error> {
        self.with(|c| {
            c.query_row("SELECT 1", [], |_| Ok(()))?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_app_audit(
        &self,
        actor: &str,
        action: &str,
        app: &str,
        version: Option<&str>,
        sha256: Option<&str>,
        source: Option<&str>,
        detail: Option<&str>,
    ) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO app_audit (at, actor, action, app, version, sha256, source, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![now_secs(), actor, action, app, version, sha256, source, detail],
            )?;
            // Keep the log bounded; the Apps page pages through it (25 at a time).
            c.execute("DELETE FROM app_audit WHERE id < (SELECT MAX(id) FROM app_audit) - 500", [])?;
            Ok(())
        })
    }

    /// How many audit rows the Apps page shows at once.
    pub const APP_AUDIT_PAGE: i64 = 25;

    pub fn list_app_audit(
        &self,
        limit: i64,
    ) -> Result<Vec<artcraft_cloud_types::AuditEvent>, Error> {
        Ok(self.list_app_audit_page(limit, None, None)?.0)
    }

    /// One page of the audit log, newest first. `before` is older than this id; `after` is newer.
    /// The two flags say whether another page exists in that direction.
    pub fn list_app_audit_page(
        &self,
        limit: i64,
        before: Option<i64>,
        after: Option<i64>,
    ) -> Result<(Vec<artcraft_cloud_types::AuditEvent>, bool, bool), Error> {
        let limit = limit.clamp(1, 100);
        self.with(|c| {
            let map = |row: &rusqlite::Row<'_>| {
                Ok(artcraft_cloud_types::AuditEvent {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    actor: row.get(2)?,
                    action: row.get(3)?,
                    app: row.get(4)?,
                    version: row.get(5)?,
                    sha256: row.get(6)?,
                    source: row.get(7)?,
                    detail: row.get(8)?,
                })
            };
            let sql =
                "SELECT id, at, actor, action, app, version, sha256, source, detail FROM app_audit";
            let events: Vec<artcraft_cloud_types::AuditEvent> =
                if let Some(after) = after.filter(|id| *id > 0) {
                    let mut stmt =
                        c.prepare(&format!("{sql} WHERE id > ?1 ORDER BY id ASC LIMIT ?2"))?;
                    let rows: Vec<_> = stmt
                        .query_map(params![after, limit], map)?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows.into_iter().rev().collect()
                } else if let Some(before) = before.filter(|id| *id > 0) {
                    let mut stmt =
                        c.prepare(&format!("{sql} WHERE id < ?1 ORDER BY id DESC LIMIT ?2"))?;
                    let rows: Vec<_> = stmt
                        .query_map(params![before, limit], map)?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows
                } else {
                    let mut stmt = c.prepare(&format!("{sql} ORDER BY id DESC LIMIT ?1"))?;
                    let rows: Vec<_> = stmt
                        .query_map(params![limit], map)?
                        .collect::<Result<Vec<_>, _>>()?;
                    rows
                };
            let older = events.last().is_some_and(|e| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM app_audit WHERE id < ?1)",
                    params![e.id],
                    |r| r.get(0),
                )
                .unwrap_or(false)
            });
            let newer = events.first().is_some_and(|e| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM app_audit WHERE id > ?1)",
                    params![e.id],
                    |r| r.get(0),
                )
                .unwrap_or(false)
            });
            Ok((events, older, newer))
        })
    }

    pub fn ack_unverified_app(&self, user_id: i64, app: &str) -> Result<(), Error> {
        self.with(|c| {
            c.execute(
                "INSERT INTO app_acks (user_id, app, acked_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(user_id, app) DO UPDATE SET acked_at = excluded.acked_at",
                params![user_id, app, now_secs()],
            )?;
            Ok(())
        })
    }

    pub fn unverified_acks(&self, user_id: i64) -> Result<Vec<String>, Error> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT app FROM app_acks WHERE user_id = ?1")?;
            let rows = stmt.query_map(params![user_id], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
        })
    }
}

fn map_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        role: row.get(3)?,
        disabled: row.get::<_, i64>(4)? != 0,
        password_hash: row.get(5)?,
        is_super: row.get::<_, i64>(6)? != 0,
        home_storage_id: row.get(7)?,
        storage_ids: Vec::new(),
    })
}

fn load_user_storage_ids(c: &Connection, user_id: i64) -> Result<Vec<i64>, Error> {
    let mut stmt =
        c.prepare("SELECT storage_id FROM storage_access WHERE user_id = ?1 ORDER BY storage_id")?;
    let rows = stmt.query_map(params![user_id], |r| r.get(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
}

fn map_storage(row: &rusqlite::Row<'_>) -> rusqlite::Result<StorageRow> {
    Ok(StorageRow {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: row.get(2)?,
        endpoint: row.get(3)?,
        region: row.get(4)?,
        bucket: row.get(5)?,
        prefix: row.get(6)?,
        path_style: row.get::<_, i64>(7)? != 0,
        access_key_id: row.get(8)?,
        secret_access_key: row.get(9)?,
        is_default: row.get::<_, i64>(10)? != 0,
        enabled: row.get::<_, i64>(11)? != 0,
        created_at: row.get(12)?,
    })
}

impl StorageRow {
    /// Where the files are, for people to see: never a key.
    pub fn label(&self) -> String {
        if self.kind == "local" {
            return self.name.clone();
        }
        let host = self
            .endpoint
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/');
        let mut label = format!("{host}/{}", self.bucket);
        let prefix = self.prefix.trim_matches('/');
        if !prefix.is_empty() {
            label.push('/');
            label.push_str(prefix);
        }
        label
    }
}

pub fn read_meta(
    c: &Connection,
    owner: i64,
    storage_id: i64,
    path: &str,
) -> Result<Option<Meta>, Error> {
    meta_of(c, owner, storage_id, path)
}

pub fn write_meta(
    c: &Connection,
    owner: i64,
    storage_id: i64,
    path: &str,
    is_dir: bool,
    rev: i64,
    etag: &str,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO file_meta (owner_id, storage_id, path, etag, rev, is_dir) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(owner_id, storage_id, path) DO UPDATE SET etag = excluded.etag, rev = excluded.rev, is_dir = excluded.is_dir",
        params![owner, storage_id, path, etag, rev, is_dir as i64],
    )?;
    Ok(())
}

fn meta_of(c: &Connection, owner: i64, storage_id: i64, path: &str) -> Result<Option<Meta>, Error> {
    c.query_row(
        "SELECT etag, rev, is_dir FROM file_meta WHERE owner_id = ?1 AND storage_id = ?2 AND path = ?3",
        params![owner, storage_id, path],
        |row| {
            Ok(Meta { etag: row.get(0)?, rev: row.get(1)?, is_dir: row.get::<_, i64>(2)? != 0 })
        },
    )
    .optional()
    .map_err(Error::from)
}

fn share_select(filter: &str) -> String {
    format!(
        "SELECT s.id, s.owner_id, ou.username, s.storage_id, COALESCE(st.name, ''), s.path, s.grantee_id, gu.username, s.permission, s.token,
                s.password_hash, s.expires_at, s.group_id, g.name
         FROM shares s
         JOIN users ou ON ou.id = s.owner_id
         LEFT JOIN storages st ON st.id = s.storage_id
         LEFT JOIN users gu ON gu.id = s.grantee_id
         LEFT JOIN groups g ON g.id = s.group_id
         WHERE {filter}"
    )
}

fn query_shares(c: &Connection, filter: &str, id: i64) -> Result<Vec<ShareRow>, Error> {
    let sql = format!("{} ORDER BY s.id DESC", share_select(filter));
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map(params![id], map_share)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Error::from)
}

fn map_share(row: &rusqlite::Row<'_>) -> rusqlite::Result<ShareRow> {
    Ok(ShareRow {
        id: row.get(0)?,
        owner_id: row.get(1)?,
        owner_name: row.get(2)?,
        storage_id: row.get(3)?,
        storage_name: row.get(4)?,
        path: row.get(5)?,
        grantee_id: row.get(6)?,
        grantee_name: row.get(7)?,
        permission: row.get(8)?,
        token: row.get(9)?,
        password_hash: row.get(10)?,
        expires_at: row.get(11)?,
        group_id: row.get(12)?,
        group_name: row.get(13)?,
    })
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('admin', 'user')),
    disabled INTEGER NOT NULL DEFAULT 0,
    display_name TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mail_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    base_url TEXT NOT NULL,
    auth TEXT NOT NULL CHECK (auth IN ('basic', 'bearer')),
    username TEXT NOT NULL,
    secret BLOB,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS server_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mailboxes (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    address TEXT NOT NULL UNIQUE COLLATE NOCASE,
    account_id TEXT NOT NULL,
    secret BLOB NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
CREATE TABLE IF NOT EXISTS storages (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('local', 's3')),
    endpoint TEXT NOT NULL DEFAULT '',
    region TEXT NOT NULL DEFAULT '',
    bucket TEXT NOT NULL DEFAULT '',
    prefix TEXT NOT NULL DEFAULT '',
    path_style INTEGER NOT NULL DEFAULT 1,
    access_key_id BLOB,
    secret_access_key BLOB,
    is_default INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS storage_access (
    storage_id INTEGER NOT NULL REFERENCES storages(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (storage_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_storage_access_user ON storage_access(user_id);
CREATE TABLE IF NOT EXISTS file_meta (
    owner_id INTEGER NOT NULL,
    storage_id INTEGER NOT NULL DEFAULT 1,
    path TEXT NOT NULL,
    etag TEXT NOT NULL,
    rev INTEGER NOT NULL,
    is_dir INTEGER NOT NULL,
    PRIMARY KEY (owner_id, storage_id, path)
);
CREATE TABLE IF NOT EXISTS file_stars (
    owner_id INTEGER NOT NULL,
    storage_id INTEGER NOT NULL DEFAULT 1,
    path TEXT NOT NULL,
    starred_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, storage_id, path)
);
CREATE TABLE IF NOT EXISTS trash (
    id TEXT PRIMARY KEY,
    owner_id INTEGER NOT NULL,
    storage_id INTEGER NOT NULL DEFAULT 1,
    original_path TEXT NOT NULL,
    name TEXT NOT NULL,
    is_dir INTEGER NOT NULL,
    size INTEGER NOT NULL,
    deleted_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_trash_owner ON trash(owner_id);
CREATE TABLE IF NOT EXISTS shares (
    id INTEGER PRIMARY KEY,
    owner_id INTEGER NOT NULL REFERENCES users(id),
    path TEXT NOT NULL,
    grantee_id INTEGER REFERENCES users(id),
    permission TEXT NOT NULL CHECK (permission IN ('view', 'edit')),
    token TEXT UNIQUE,
    password_hash TEXT,
    expires_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shares_owner ON shares(owner_id);
CREATE INDEX IF NOT EXISTS idx_shares_grantee ON shares(grantee_id);
CREATE TABLE IF NOT EXISTS groups (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS group_members (
    group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_group_members_user ON group_members(user_id);
CREATE TABLE IF NOT EXISTS app_settings (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app TEXT NOT NULL,
    data TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, app)
);
CREATE TABLE IF NOT EXISTS calendar_remote_credentials (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    secret BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, account_id)
);
CREATE TABLE IF NOT EXISTS app_audit (
    id INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    app TEXT NOT NULL,
    version TEXT,
    sha256 TEXT,
    source TEXT,
    detail TEXT
);
CREATE INDEX IF NOT EXISTS idx_app_audit_at ON app_audit(at DESC);
CREATE TABLE IF NOT EXISTS app_acks (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app TEXT NOT NULL,
    acked_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, app)
);
"#;

const MAILBOX_COLUMNS: &str = "user_id, address, account_id, secret, proxy_kind, proxy_id, password_sync, sync_error, pending_secret, sync_attempts, suspended, suspend_added, access_error";

fn mailbox_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MailboxRow> {
    Ok(MailboxRow {
        user_id: row.get(0)?,
        address: row.get(1)?,
        account_id: row.get(2)?,
        secret: row.get(3)?,
        proxy_kind: row.get(4)?,
        proxy_id: row.get(5)?,
        password_sync: row.get(6)?,
        sync_error: row.get(7)?,
        pending_secret: row.get(8)?,
        sync_attempts: row.get(9)?,
        suspended: row.get(10)?,
        suspend_added: row.get(11)?,
        access_error: row.get(12)?,
    })
}

/// Columns added after the first release. `ALTER TABLE ... ADD COLUMN` is not idempotent in
/// SQLite, so each one is added only when `table_info` does not list it yet.
fn migrate(c: &Connection) -> Result<(), Error> {
    if !has_column(c, "users", "email")? {
        c.execute_batch("ALTER TABLE users ADD COLUMN email TEXT")?;
    }
    c.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS idx_users_email ON users(email COLLATE NOCASE) WHERE email IS NOT NULL")?;
    if !has_column(c, "users", "is_super")? {
        c.execute_batch("ALTER TABLE users ADD COLUMN is_super INTEGER NOT NULL DEFAULT 0")?;
    }
    if !has_column(c, "mail_config", "public_host")? {
        c.execute_batch("ALTER TABLE mail_config ADD COLUMN public_host TEXT NOT NULL DEFAULT ''")?;
    }
    for (column, kind) in [
        ("proxy_kind", "TEXT NOT NULL DEFAULT 'password'"),
        ("proxy_id", "TEXT"),
        ("password_sync", "TEXT NOT NULL DEFAULT 'pending'"),
        ("sync_error", "TEXT"),
        ("pending_secret", "BLOB"),
        ("sync_attempts", "INTEGER NOT NULL DEFAULT 0"),
        ("synced_at", "INTEGER"),
        ("suspended", "INTEGER NOT NULL DEFAULT 0"),
        ("suspend_added", "TEXT NOT NULL DEFAULT ''"),
        ("access_error", "TEXT"),
    ] {
        if !has_column(c, "mailboxes", column)? {
            c.execute_batch(&format!("ALTER TABLE mailboxes ADD COLUMN {column} {kind}"))?;
        }
    }
    if !has_column(c, "shares", "group_id")? {
        c.execute_batch("ALTER TABLE shares ADD COLUMN group_id INTEGER REFERENCES groups(id) ON DELETE CASCADE")?;
    }
    c.execute_batch("CREATE INDEX IF NOT EXISTS idx_shares_group ON shares(group_id)")?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS calendar_remote_credentials (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    secret BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, account_id)
)",
    )?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_audit (
    id INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    app TEXT NOT NULL,
    version TEXT,
    sha256 TEXT,
    source TEXT,
    detail TEXT
)",
    )?;
    c.execute_batch("CREATE INDEX IF NOT EXISTS idx_app_audit_at ON app_audit(at DESC)")?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS app_acks (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app TEXT NOT NULL,
    acked_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, app)
)",
    )?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS webdav_passwords (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
)",
    )?;
    c.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_webdav_passwords_user ON webdav_passwords(user_id)",
    )?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS storages (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN ('local', 's3')),
            endpoint TEXT NOT NULL DEFAULT '',
            region TEXT NOT NULL DEFAULT '',
            bucket TEXT NOT NULL DEFAULT '',
            prefix TEXT NOT NULL DEFAULT '',
            path_style INTEGER NOT NULL DEFAULT 1,
            access_key_id BLOB,
            secret_access_key BLOB,
            is_default INTEGER NOT NULL DEFAULT 0,
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS storage_access (
            storage_id INTEGER NOT NULL REFERENCES storages(id) ON DELETE CASCADE,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            PRIMARY KEY (storage_id, user_id)
        );
        CREATE INDEX IF NOT EXISTS idx_storage_access_user ON storage_access(user_id);",
    )?;
    // Seed built-in local disk storage (id = 1) if missing. It backs whatever the host keeps at
    // the storage folder, a plain disk or an rclone-mounted bucket (docs/storage.md).
    c.execute(
        "INSERT OR IGNORE INTO storages (id, name, kind, is_default, enabled, created_at)
         VALUES (1, ?1, 'local', 1, 1, ?2)",
        params![LOCAL_STORAGE_NAME, now_secs()],
    )?;
    if !has_column(c, "users", "home_storage_id")? {
        c.execute_batch("ALTER TABLE users ADD COLUMN home_storage_id INTEGER REFERENCES storages(id) ON DELETE SET NULL")?;
        c.execute(
            "UPDATE users SET home_storage_id = 1 WHERE home_storage_id IS NULL",
            [],
        )?;
        c.execute(
            "INSERT OR IGNORE INTO storage_access (storage_id, user_id) SELECT 1, id FROM users",
            [],
        )?;
    }
    if has_table(c, "file_meta")? && !has_column(c, "file_meta", "storage_id")? {
        c.execute_batch(
            "ALTER TABLE file_meta RENAME TO file_meta_old;
             CREATE TABLE file_meta (
                 owner_id INTEGER NOT NULL,
                 storage_id INTEGER NOT NULL DEFAULT 1,
                 path TEXT NOT NULL,
                 etag TEXT NOT NULL,
                 rev INTEGER NOT NULL,
                 is_dir INTEGER NOT NULL,
                 PRIMARY KEY (owner_id, storage_id, path)
             );
             INSERT INTO file_meta (owner_id, storage_id, path, etag, rev, is_dir)
             SELECT owner_id, 1, path, etag, rev, is_dir FROM file_meta_old;
             DROP TABLE file_meta_old;",
        )?;
    }
    if has_table(c, "file_stars")? && !has_column(c, "file_stars", "storage_id")? {
        c.execute_batch(
            "ALTER TABLE file_stars RENAME TO file_stars_old;
             CREATE TABLE file_stars (
                 owner_id INTEGER NOT NULL,
                 storage_id INTEGER NOT NULL DEFAULT 1,
                 path TEXT NOT NULL,
                 starred_at INTEGER NOT NULL,
                 PRIMARY KEY (owner_id, storage_id, path)
             );
             INSERT INTO file_stars (owner_id, storage_id, path, starred_at)
             SELECT owner_id, 1, path, starred_at FROM file_stars_old;
             DROP TABLE file_stars_old;",
        )?;
    }
    if has_table(c, "trash")? && !has_column(c, "trash", "storage_id")? {
        c.execute_batch("ALTER TABLE trash ADD COLUMN storage_id INTEGER NOT NULL DEFAULT 1")?;
    }
    if has_table(c, "shares")? && !has_column(c, "shares", "storage_id")? {
        c.execute_batch("ALTER TABLE shares ADD COLUMN storage_id INTEGER NOT NULL DEFAULT 1")?;
    }
    ensure_super(c)
}

fn has_table(c: &Connection, table: &str) -> Result<bool, Error> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table],
        |r| r.get::<_, i64>(0),
    )? != 0)
}

fn webdav_password_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WebDavPasswordRow> {
    Ok(WebDavPasswordRow {
        id: row.get(0)?,
        user_id: row.get(1)?,
        name: row.get(2)?,
        password_hash: row.get(3)?,
        created_at: row.get(4)?,
        last_used_at: row.get(5)?,
    })
}

fn has_column(c: &Connection, table: &str, column: &str) -> Result<bool, Error> {
    let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(names.iter().any(|name| name == column))
}

/// The first admin is the super admin. Runs at start-up (existing installs) and after every new
/// account (the bootstrap admin), and only ever picks one when there is none.
fn ensure_super(c: &Connection) -> Result<(), Error> {
    c.execute(
        "UPDATE users SET is_super = 1
         WHERE id = (SELECT MIN(id) FROM users WHERE role = 'admin')
           AND NOT EXISTS (SELECT 1 FROM users WHERE is_super = 1)",
        [],
    )?;
    Ok(())
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn an_existing_install_gets_a_super_admin_and_group_shares() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
                     role TEXT NOT NULL CHECK (role IN ('admin', 'user')), disabled INTEGER NOT NULL DEFAULT 0, display_name TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE shares (id INTEGER PRIMARY KEY, owner_id INTEGER NOT NULL REFERENCES users(id), path TEXT NOT NULL, grantee_id INTEGER REFERENCES users(id),
                     permission TEXT NOT NULL CHECK (permission IN ('view', 'edit')), token TEXT UNIQUE, password_hash TEXT, expires_at INTEGER, created_at INTEGER NOT NULL);
                 INSERT INTO users VALUES (1, 'zed', 'h', 'user', 0, 'Zed', 0), (2, 'root', 'h', 'admin', 0, 'Root', 0), (3, 'second', 'h', 'admin', 0, 'Second', 0);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let supers: Vec<String> = db
            .list_users()
            .unwrap()
            .into_iter()
            .filter(|a| a.is_super)
            .map(|a| a.username)
            .collect();
        assert_eq!(
            supers,
            vec!["root".to_string()],
            "the lowest-id admin becomes the super admin"
        );
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(
            db.list_users()
                .unwrap()
                .iter()
                .filter(|a| a.is_super)
                .count(),
            1,
            "opening again changes nothing"
        );
        assert!(db.shares_out(2).unwrap().is_empty());
    }

    #[test]
    fn an_existing_install_gains_calendar_remote_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
                     role TEXT NOT NULL CHECK (role IN ('admin', 'user')), disabled INTEGER NOT NULL DEFAULT 0, display_name TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO users VALUES (1, 'ada', 'h', 'user', 0, 'Ada', 0);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        db.set_calendar_remote_credential(
            1,
            "acc_one",
            "ada",
            b"not-a-real-sealed-blob-but-opaque",
        )
        .unwrap();
        let row = db
            .calendar_remote_credential(1, "acc_one")
            .unwrap()
            .expect("row");
        assert_eq!(row.username, "ada");
        assert_eq!(row.secret, b"not-a-real-sealed-blob-but-opaque");
        assert!(db
            .calendar_remote_credential(1, "acc_other")
            .unwrap()
            .is_none());
        db.delete_calendar_remote_credential(1, "acc_one").unwrap();
        assert!(db
            .calendar_remote_credential(1, "acc_one")
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_existing_install_gains_webdav_passwords() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
                     role TEXT NOT NULL CHECK (role IN ('admin', 'user')), disabled INTEGER NOT NULL DEFAULT 0, display_name TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO users VALUES (1, 'ada', 'h', 'user', 0, 'Ada', 0);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let row = db
            .insert_webdav_password(1, "Laptop", "hash-not-used-in-this-test")
            .unwrap();
        assert_eq!(row.name, "Laptop");
        assert_eq!(db.list_webdav_passwords(1).unwrap().len(), 1);
        db.delete_webdav_password(1, row.id).unwrap();
        assert!(db.list_webdav_passwords(1).unwrap().is_empty());
    }

    #[test]
    fn app_audit_is_paged_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("db.sqlite")).unwrap();
        for i in 1..=30 {
            db.append_app_audit(
                "admin",
                "install",
                "demo",
                Some(&format!("0.{i}.0")),
                None,
                None,
                None,
            )
            .unwrap();
        }
        let (page, older, newer) = db
            .list_app_audit_page(Db::APP_AUDIT_PAGE, None, None)
            .unwrap();
        assert_eq!(page.len(), 25);
        assert!(older && !newer, "the first page is the newest 25");
        assert!(page.windows(2).all(|w| w[0].id > w[1].id), "newest first");
        let oldest = page.last().unwrap().id;
        let newest = page.first().unwrap().id;
        let (older_page, has_older, has_newer) = db
            .list_app_audit_page(Db::APP_AUDIT_PAGE, Some(oldest), None)
            .unwrap();
        assert_eq!(older_page.len(), 5);
        assert!(!has_older && has_newer);
        assert!(older_page.iter().all(|e| e.id < oldest));
        let (back, older2, newer2) = db
            .list_app_audit_page(
                Db::APP_AUDIT_PAGE,
                None,
                Some(older_page.first().unwrap().id),
            )
            .unwrap();
        assert_eq!(back.first().unwrap().id, newest);
        assert!(older2 && !newer2);
    }
}
