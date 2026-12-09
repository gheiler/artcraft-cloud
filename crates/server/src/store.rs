//! Every file operation, on one storage backend at a time.
//!
//! The built-in local disk (storage id 1, `files_root/{owner}`) keeps plain folders. A storage of
//! kind `s3` is an S3-compatible bucket talked to over HTTPS with SigV4 (`s3.rs`): the same
//! operations are expressed as object calls, with a person's files under
//! `{prefix}{owner}/` and their trash under `{prefix}.artcraft-trash/{owner}/{id}/`, so nothing
//! of the bucket's layout leaks into a person's file names. Metadata (etags, stars, shares,
//! trash rows) always lives in the database, keyed by storage.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use artcraft_cloud_types::FileEntry;

use crate::db::{self, Db, StorageRow};
use crate::error::Error;
use crate::paths::{
    self, contained_existing, contained_parent, mint_etag, modified_secs, random_id, single_name,
    RelPath,
};
use crate::s3::{S3Client, S3Config};

/// Most objects one operation may look at, so a huge bucket cannot hold a thread.
const OBJECT_LIMIT: usize = 100_000;

#[derive(Clone)]
pub struct Store {
    pub db: Db,
    pub files_root: PathBuf,
    pub trash_root: PathBuf,
    pub tmp_root: PathBuf,
    /// Drives the S3 client's async calls from the blocking threads file work runs on. Never
    /// shut down: dropping a runtime inside an async context (a test boot, a store replaced at
    /// runtime) panics, and its two worker threads are harmless for the rest of the process.
    pub rt: std::mem::ManuallyDrop<Arc<tokio::runtime::Runtime>>,
    /// Unseals the storage keys sealed in the database (`vault`, same secret as mail).
    pub secret: Arc<Vec<u8>>,
    s3_clients: Arc<Mutex<HashMap<i64, S3Client>>>,
}

impl Store {
    pub fn new(
        db: Db,
        files_root: PathBuf,
        trash_root: PathBuf,
        tmp_root: PathBuf,
        rt: std::mem::ManuallyDrop<Arc<tokio::runtime::Runtime>>,
        secret: Arc<Vec<u8>>,
    ) -> Store {
        Store {
            db,
            files_root,
            trash_root,
            tmp_root,
            rt,
            secret,
            s3_clients: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The built-in local storage, whose id and shape never change.
    pub fn local_storage(&self) -> StorageRow {
        StorageRow {
            id: db::LOCAL_STORAGE_ID,
            name: "Server disk".into(),
            kind: "local".into(),
            endpoint: String::new(),
            region: String::new(),
            bucket: String::new(),
            prefix: String::new(),
            path_style: true,
            access_key_id: None,
            secret_access_key: None,
            is_default: false,
            enabled: true,
            created_at: 0,
        }
    }

    pub fn home(&self, owner: i64) -> PathBuf {
        self.files_root.join(owner.to_string())
    }

    /// The folder of `owner` on the local disk, created when missing. Only meaningful for the
    /// built-in storage; other storages make room for a person's files on first write.
    pub fn ensure_home(&self, owner: i64) -> Result<PathBuf, Error> {
        let path = self.home(owner);
        fs::create_dir_all(&path)?;
        let _ = self.db.ensure_etag(owner, db::LOCAL_STORAGE_ID, "", true)?;
        Ok(path)
    }

    fn is_local(storage: &StorageRow) -> bool {
        storage.kind == "local"
    }

    /// An S3 client for `storage`, with the keys unsealed once and the client kept for reuse.
    pub fn s3_client(&self, storage: &StorageRow) -> Result<S3Client, Error> {
        if let Some(client) = self.s3_clients.lock().expect("s3 clients").get(&storage.id) {
            return Ok(client.clone());
        }
        let sealed_access = storage
            .access_key_id
            .as_deref()
            .ok_or_else(|| Error::Invalid("this storage has no access key".into()))?;
        let sealed_secret = storage
            .secret_access_key
            .as_deref()
            .ok_or_else(|| Error::Invalid("this storage has no secret key".into()))?;
        let access = crate::vault::open(&self.secret, "storage", sealed_access)?;
        let secret = crate::vault::open(&self.secret, "storage", sealed_secret)?;
        let client = S3Client::new(
            reqwest::Client::new(),
            S3Config {
                endpoint: storage.endpoint.clone(),
                region: storage.region.clone(),
                bucket: storage.bucket.clone(),
                prefix: storage.prefix.trim_matches('/').to_string(),
                access_key_id: access,
                secret_access_key: secret,
                path_style: storage.path_style,
            },
        )?;
        self.s3_clients
            .lock()
            .expect("s3 clients")
            .insert(storage.id, client.clone());
        Ok(client)
    }

    /// Drop the cached client after an admin edited the storage's keys or address.
    pub fn invalidate_s3(&self, id: i64) {
        self.s3_clients.lock().expect("s3 clients").remove(&id);
    }

    fn s3call<T>(
        &self,
        fut: impl std::future::Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        self.rt.block_on(fut)
    }

    /// `{prefix}{owner}/`: everything of one person in the bucket.
    pub(crate) fn user_prefix(storage: &StorageRow, owner: i64) -> String {
        format!("{}{}/", storage.prefix, owner)
    }

    /// Listing prefix of a folder (`{prefix}{owner}/{path}/`).
    fn dir_prefix(storage: &StorageRow, owner: i64, rel: &RelPath) -> String {
        if rel.is_root() {
            Self::user_prefix(storage, owner)
        } else {
            format!("{}{}/", Self::user_prefix(storage, owner), rel.as_str())
        }
    }

    /// Object key of a file or folder (`{prefix}{owner}/{path}`).
    fn key_of(storage: &StorageRow, owner: i64, rel: &RelPath) -> String {
        format!("{}{}", Self::user_prefix(storage, owner), rel.as_str())
    }

    fn trash_prefix(storage: &StorageRow, owner: i64, id: &str) -> String {
        format!("{}.artcraft-trash/{}/{}/", storage.prefix, owner, id)
    }

    // ----- listing and reading -----

    pub fn list(
        &self,
        owner: i64,
        storage: &StorageRow,
        rel: &RelPath,
    ) -> Result<Vec<FileEntry>, Error> {
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (dir, meta) = contained_existing(&root, rel)?;
            if !meta.is_dir() {
                return Err(Error::Invalid("not a folder".into()));
            }
            let mut entries = Vec::new();
            for item in fs::read_dir(&dir)? {
                let item = item?;
                let name = item.file_name().to_string_lossy().to_string();
                if name.ends_with(".artcraft-partial") {
                    continue;
                }
                let meta = item.metadata()?;
                if meta.file_type().is_symlink() {
                    continue;
                }
                let child = rel.join_name(&name)?;
                let is_dir = meta.is_dir();
                let size = if is_dir { 0 } else { meta.len() };
                let etag = self
                    .db
                    .ensure_etag(owner, storage.id, child.as_str(), is_dir)?;
                let mut entry = entry_of(&child, is_dir, size, &etag, storage);
                entry.modified = modified_secs(&meta);
                entries.push(entry);
            }
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            return Ok(entries);
        }
        let client = self.s3_client(storage)?;
        let prefix = Self::dir_prefix(storage, owner, rel);
        let (folders, objects) = self.s3call(client.list_dir(&prefix))?;
        if objects.len() + folders.len() > OBJECT_LIMIT {
            return Err(Error::Invalid(
                "this folder holds too many items to list".into(),
            ));
        }
        let mut entries = Vec::new();
        for name in folders {
            let child = rel.join_name(&name)?;
            let etag = self
                .db
                .ensure_etag(owner, storage.id, child.as_str(), true)?;
            entries.push(entry_of(&child, true, 0, &etag, storage));
        }
        for object in objects {
            // Directory markers (`folder/`) are layout, not files someone saved.
            if object.key.ends_with('/') {
                continue;
            }
            let Some(name) = object.key.strip_prefix(&prefix) else {
                continue;
            };
            if name.contains('/') || name.is_empty() {
                continue;
            }
            let child = rel.join_name(name)?;
            let etag = self
                .db
                .ensure_etag(owner, storage.id, child.as_str(), false)?;
            let mut entry = entry_of(&child, false, object.size, &etag, storage);
            entry.modified = object.modified;
            entries.push(entry);
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    pub fn stat(
        &self,
        owner: i64,
        storage: &StorageRow,
        rel: &RelPath,
    ) -> Result<FileEntry, Error> {
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (_path, meta) = contained_existing(&root, rel)?;
            let is_dir = meta.is_dir();
            let etag = if rel.is_root() {
                self.db.ensure_etag(owner, storage.id, "", true)?
            } else {
                self.db
                    .ensure_etag(owner, storage.id, rel.as_str(), is_dir)?
            };
            let mut entry = entry_of(
                rel,
                is_dir,
                if is_dir { 0 } else { meta.len() },
                &etag,
                storage,
            );
            entry.modified = modified_secs(&meta);
            return Ok(entry);
        }
        let client = self.s3_client(storage)?;
        if rel.is_root() {
            let etag = self.db.ensure_etag(owner, storage.id, "", true)?;
            return Ok(entry_of(rel, true, 0, &etag, storage));
        }
        let key = Self::key_of(storage, owner, rel);
        if let Some(meta) = self.s3call(client.head(&key))? {
            let etag = self
                .db
                .ensure_etag(owner, storage.id, rel.as_str(), false)?;
            let mut entry = entry_of(rel, false, meta.size, &etag, storage);
            entry.modified = meta.modified;
            return Ok(entry);
        }
        // A folder is its marker object, or any object below it.
        let marker = self.s3call(client.head(&format!("{key}/")))?;
        let has_children = marker.is_none() && {
            let (folders, objects) = self.s3call(client.list_dir(&format!("{key}/")))?;
            !folders.is_empty() || objects.iter().any(|object| object.key != format!("{key}/"))
        };
        if marker.is_some() || has_children {
            let etag = self.db.ensure_etag(owner, storage.id, rel.as_str(), true)?;
            return Ok(entry_of(rel, true, 0, &etag, storage));
        }
        Err(Error::NotFound)
    }

    /// Opens a file for streaming. For a bucket storage the object is downloaded to a scratch
    /// file first; the caller removes it once the response has been sent (`scratch` to clean up).
    pub fn open_path(
        &self,
        owner: i64,
        storage: &StorageRow,
        rel: &RelPath,
    ) -> Result<(PathBuf, FileEntry), Error> {
        let entry = self.stat(owner, storage, rel)?;
        if entry.is_dir {
            return Err(Error::Invalid("not a file".into()));
        }
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (path, _) = contained_existing(&root, rel)?;
            return Ok((path, entry));
        }
        let client = self.s3_client(storage)?;
        let scratch = self.tmp_root.join(format!("dl-{}", random_id()));
        self.s3call(client.download_to_file(&Self::key_of(storage, owner, rel), &scratch))?;
        Ok((scratch, entry))
    }

    // ----- writing -----

    pub fn mkdir(
        &self,
        owner: i64,
        storage: &StorageRow,
        rel: &RelPath,
    ) -> Result<FileEntry, Error> {
        if rel.is_root() {
            return Err(Error::BadPath);
        }
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let dest = contained_parent(&root, rel)?;
            if dest.exists() {
                return Err(Error::Exists);
            }
            fs::create_dir(&dest).map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    Error::NotFound
                } else {
                    Error::Io(err)
                }
            })?;
            let etag = self
                .db
                .next_file_etag(owner, storage.id, rel.as_str(), true)?;
            return Ok(entry_of(rel, true, 0, &etag, storage));
        }
        let client = self.s3_client(storage)?;
        let key = Self::key_of(storage, owner, rel);
        if self.s3_exists(&client, storage, owner, rel)? {
            return Err(Error::Exists);
        }
        self.s3call(client.put_bytes(&format!("{key}/"), b""))?;
        let etag = self
            .db
            .next_file_etag(owner, storage.id, rel.as_str(), true)?;
        Ok(entry_of(rel, true, 0, &etag, storage))
    }

    /// `Ok(())` when a file or folder already sits at `rel` on the bucket.
    fn s3_exists(
        &self,
        client: &S3Client,
        storage: &StorageRow,
        owner: i64,
        rel: &RelPath,
    ) -> Result<bool, Error> {
        let key = Self::key_of(storage, owner, rel);
        if self.s3call(client.head(&key))?.is_some() {
            return Ok(true);
        }
        let marker = self.s3call(client.head(&format!("{key}/")))?;
        if marker.is_some() {
            return Ok(true);
        }
        let (folders, objects) = self.s3call(client.list_dir(&format!("{key}/")))?;
        Ok(!folders.is_empty() || objects.iter().any(|object| object.key != format!("{key}/")))
    }

    pub fn write_file(
        &self,
        owner: i64,
        storage: &StorageRow,
        rel: &RelPath,
        tmp: &Path,
        if_match: Option<&str>,
    ) -> Result<FileEntry, Error> {
        if rel.is_root() {
            return Err(Error::BadPath);
        }
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let dest = contained_parent(&root, rel)?;
            let size = fs::metadata(tmp)?.len();
            let path_key = rel.as_str().to_string();
            let etag = self.db.with_conn(|conn| {
                let current = db::read_meta(conn, owner, storage.id, &path_key)?;
                if dest.is_dir() {
                    return Err(Error::Exists);
                }
                if dest.is_file() {
                    let current_etag = current.as_ref().map(|m| m.etag.clone()).unwrap_or_default();
                    match if_match {
                        Some(header) if paths::etag_matches(header, &current_etag) => {}
                        _ => return Err(Error::Conflict { etag: current_etag }),
                    }
                } else if dest.exists() {
                    return Err(Error::Exists);
                }
                fs::rename(tmp, &dest)?;
                let rev = current.map(|m| m.rev.saturating_add(1)).unwrap_or(1);
                let etag = mint_etag(rev);
                db::write_meta(conn, owner, storage.id, &path_key, false, rev, &etag)?;
                Ok(etag)
            })?;
            return Ok(entry_of(rel, false, size, &etag, storage));
        }
        let client = self.s3_client(storage)?;
        let key = Self::key_of(storage, owner, rel);
        let size = fs::metadata(tmp)?.len();
        let current = self.db.meta(owner, storage.id, rel.as_str())?;
        if self.s3call(client.head(&format!("{key}/")))?.is_some() {
            return Err(Error::Exists);
        }
        let occupied = self.s3call(client.head(&key))?.is_some();
        if occupied {
            let current_etag = current.as_ref().map(|m| m.etag.clone()).unwrap_or_default();
            match if_match {
                Some(header) if paths::etag_matches(header, &current_etag) => {}
                _ => return Err(Error::Conflict { etag: current_etag }),
            }
        }
        self.s3call(client.put_file(&key, tmp))?;
        let rev = current.map(|m| m.rev.saturating_add(1)).unwrap_or(1);
        let etag = mint_etag(rev);
        self.db
            .upsert_meta(owner, storage.id, rel.as_str(), false, rev, &etag)?;
        Ok(entry_of(rel, false, size, &etag, storage))
    }

    /// Create `rel` and every missing folder above it (uploading a folder). Folders that exist
    /// are kept; a file in the way is an error.
    pub fn mkdir_p(&self, owner: i64, storage: &StorageRow, rel: &RelPath) -> Result<(), Error> {
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let mut at = RelPath::root();
            for segment in rel.as_str().split('/').filter(|s| !s.is_empty()) {
                at = at.join_name(segment)?;
                let dest = contained_parent(&root, &at)?;
                match fs::symlink_metadata(&dest) {
                    Ok(meta) if meta.is_dir() => continue,
                    Ok(_) => return Err(Error::Exists),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // Parallel uploads into the same new folder race here: losing is fine.
                        match fs::create_dir(&dest) {
                            Ok(()) => {
                                self.db
                                    .next_file_etag(owner, storage.id, at.as_str(), true)?;
                            }
                            Err(err)
                                if err.kind() == io::ErrorKind::AlreadyExists
                                    && fs::symlink_metadata(&dest)
                                        .map(|m| m.is_dir())
                                        .unwrap_or(false) => {}
                            Err(err) => return Err(Error::Io(err)),
                        }
                    }
                    Err(err) => return Err(Error::Io(err)),
                }
            }
            return Ok(());
        }
        let client = self.s3_client(storage)?;
        let mut at = RelPath::root();
        for segment in rel.as_str().split('/').filter(|s| !s.is_empty()) {
            at = at.join_name(segment)?;
            let marker = format!("{}/", Self::key_of(storage, owner, &at));
            if self.s3call(client.head(&marker))?.is_some() {
                continue;
            }
            // Losing the race against a parallel upload is fine: the marker then exists.
            match self.s3call(client.put_bytes(&marker, b"")) {
                Ok(()) => {
                    self.db
                        .next_file_etag(owner, storage.id, at.as_str(), true)?;
                }
                Err(Error::Exists) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// `name` if nothing in `dir` has it, else `name (1)`, `name (2)`… (before the extension).
    pub fn free_name(
        &self,
        owner: i64,
        storage: &StorageRow,
        dir: &RelPath,
        name: &str,
    ) -> Result<String, Error> {
        let (base, ext) = match name.rfind('.') {
            Some(at) if at > 0 => (&name[..at], &name[at..]),
            _ => (name, ""),
        };
        let mut candidate = name.to_string();
        for n in 1..10_000 {
            let rel = dir.join_name(&candidate)?;
            let taken = if Self::is_local(storage) {
                let root = self.ensure_home(owner)?;
                contained_parent(&root, &rel)?.exists()
            } else {
                let client = self.s3_client(storage)?;
                self.s3_exists(&client, storage, owner, &rel)?
            };
            if !taken {
                return Ok(candidate);
            }
            candidate = format!("{base} ({n}){ext}");
        }
        Err(Error::Exists)
    }

    // ----- moving and copying -----

    pub fn rename(
        &self,
        owner: i64,
        storage: &StorageRow,
        from: &RelPath,
        new_name: &str,
    ) -> Result<FileEntry, Error> {
        let name = single_name(new_name)?;
        let dest = from.parent().join_name(&name)?;
        self.move_to(owner, storage, from, &dest)
    }

    pub fn move_into(
        &self,
        owner: i64,
        storage: &StorageRow,
        from: &RelPath,
        to_dir: &RelPath,
        name: Option<&str>,
    ) -> Result<FileEntry, Error> {
        let name = match name {
            Some(name) => single_name(name)?,
            None => from.name().ok_or(Error::BadPath)?.to_string(),
        };
        let dest = to_dir.join_name(&name)?;
        self.move_to(owner, storage, from, &dest)
    }

    fn move_to(
        &self,
        owner: i64,
        storage: &StorageRow,
        from: &RelPath,
        dest: &RelPath,
    ) -> Result<FileEntry, Error> {
        if from.is_root() || dest.is_root() {
            return Err(Error::BadPath);
        }
        if dest.starts_with(from) {
            return Err(Error::Invalid("cannot move a folder into itself".into()));
        }
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (src, meta) = contained_existing(&root, from)?;
            let dst = contained_parent(&root, dest)?;
            if dst.exists() {
                return Err(Error::Exists);
            }
            fs::rename(&src, &dst)?;
            self.db
                .rewrite_meta_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
            self.db
                .rewrite_share_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
            self.db
                .rewrite_star_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
            let etag = self
                .db
                .ensure_etag(owner, storage.id, dest.as_str(), meta.is_dir())?;
            let size = if meta.is_dir() { 0 } else { meta.len() };
            return Ok(entry_of(dest, meta.is_dir(), size, &etag, storage));
        }
        let client = self.s3_client(storage)?;
        let entry = self.stat(owner, storage, from)?;
        if self.s3_exists(&client, storage, owner, dest)? {
            return Err(Error::Exists);
        }
        self.s3_clone_tree(&client, storage, owner, from, dest, &entry, true)?;
        self.db
            .rewrite_meta_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
        self.db
            .rewrite_share_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
        self.db
            .rewrite_star_prefix(owner, storage.id, from.as_str(), dest.as_str())?;
        let etag = self
            .db
            .ensure_etag(owner, storage.id, dest.as_str(), entry.is_dir)?;
        Ok(entry_of(dest, entry.is_dir, entry.size, &etag, storage))
    }

    /// Copies every object under `from` to `dest`, deleting the originals when `move` is set.
    #[allow(clippy::too_many_arguments)]
    fn s3_clone_tree(
        &self,
        client: &S3Client,
        storage: &StorageRow,
        owner: i64,
        from: &RelPath,
        dest: &RelPath,
        entry: &FileEntry,
        delete: bool,
    ) -> Result<(), Error> {
        if entry.is_dir {
            let src_base = Self::dir_prefix(storage, owner, from);
            let dest_base = Self::dir_prefix(storage, owner, dest);
            let objects = self.s3call(client.list_all(&src_base))?;
            if objects.len() > OBJECT_LIMIT {
                return Err(Error::Invalid(
                    "this folder holds too many items to move or copy".into(),
                ));
            }
            // An empty folder has no objects, only its marker: carry it across.
            let empty = objects.is_empty();
            for object in objects {
                let rest = object.key.strip_prefix(&src_base).unwrap_or_default();
                let dest_key = format!("{dest_base}{rest}");
                self.s3call(client.copy_object(&object.key, &dest_key))?;
                if delete {
                    self.s3call(client.delete_object(&object.key))?;
                }
            }
            if empty {
                self.s3call(client.put_bytes(&dest_base, b""))?;
            }
        } else {
            let src_key = Self::key_of(storage, owner, from);
            let dest_key = Self::key_of(storage, owner, dest);
            self.s3call(client.copy_object(&src_key, &dest_key))?;
            if delete {
                self.s3call(client.delete_object(&src_key))?;
            }
        }
        Ok(())
    }

    pub fn copy(
        &self,
        owner: i64,
        storage: &StorageRow,
        from: &RelPath,
        to_dir: &RelPath,
        name: Option<&str>,
    ) -> Result<FileEntry, Error> {
        if from.is_root() {
            return Err(Error::BadPath);
        }
        let name = match name {
            Some(name) => single_name(name)?,
            None => from.name().ok_or(Error::BadPath)?.to_string(),
        };
        let dest = to_dir.join_name(&name)?;
        if dest.starts_with(from) && dest.as_str() != from.as_str() {
            return Err(Error::Invalid("cannot copy a folder into itself".into()));
        }
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (src, meta) = contained_existing(&root, from)?;
            let dst = contained_parent(&root, &dest)?;
            if dst.exists() {
                return Err(Error::Exists);
            }
            copy_tree(&src, &dst)?;
            index_new_tree(&self.db, owner, storage.id, &dest, &dst)?;
            let etag = self
                .db
                .ensure_etag(owner, storage.id, dest.as_str(), meta.is_dir())?;
            let size = if meta.is_dir() {
                0
            } else {
                fs::metadata(&dst)?.len()
            };
            return Ok(entry_of(&dest, meta.is_dir(), size, &etag, storage));
        }
        let client = self.s3_client(storage)?;
        let entry = self.stat(owner, storage, from)?;
        if self.s3_exists(&client, storage, owner, &dest)? {
            return Err(Error::Exists);
        }
        self.s3_clone_tree(&client, storage, owner, from, &dest, &entry, false)?;
        let etag = self
            .db
            .ensure_etag(owner, storage.id, dest.as_str(), entry.is_dir)?;
        Ok(entry_of(&dest, entry.is_dir, entry.size, &etag, storage))
    }

    /// Copies between two different storages through scratch files on the server's disk.
    pub fn copy_between(
        &self,
        owner: i64,
        from_storage: &StorageRow,
        from: &RelPath,
        to_storage: &StorageRow,
        to_dir: &RelPath,
        name: Option<&str>,
    ) -> Result<FileEntry, Error> {
        if from.is_root() {
            return Err(Error::BadPath);
        }
        let name = match name {
            Some(name) => single_name(name)?,
            None => from.name().ok_or(Error::BadPath)?.to_string(),
        };
        let dest = to_dir.join_name(&name)?;
        if from_storage.id == to_storage.id {
            return self.copy(owner, from_storage, from, to_dir, Some(&name));
        }
        if dest.starts_with(from) {
            return Err(Error::Invalid("cannot copy a folder into itself".into()));
        }
        let entry = self.stat(owner, from_storage, from)?;
        let dest_taken = match self.stat(owner, to_storage, &dest) {
            Ok(_) => true,
            Err(Error::NotFound) => false,
            Err(err) => return Err(err),
        };
        if dest_taken {
            return Err(Error::Exists);
        }
        if !entry.is_dir {
            self.transfer_file(owner, from_storage, from, to_storage, &dest)?;
        } else {
            // Folder: every file crosses on its own, folders are made at the destination.
            let items = self.enumerate(owner, from_storage, from)?;
            self.mkdir_p(owner, to_storage, &dest)?;
            for (rel, is_dir, _size) in items {
                let child = dest.join_rel(&RelPath::parse(&rel)?)?;
                if is_dir {
                    self.mkdir_p(owner, to_storage, &child)?;
                } else {
                    let src = from.join_rel(&RelPath::parse(&rel)?)?;
                    self.transfer_file(owner, from_storage, &src, to_storage, &child)?;
                }
            }
        }
        self.stat(owner, to_storage, &dest)
    }

    /// `(relative path under `from`, is_dir, size)` for everything inside a folder.
    pub(crate) fn enumerate(
        &self,
        owner: i64,
        storage: &StorageRow,
        dir: &RelPath,
    ) -> Result<Vec<(String, bool, u64)>, Error> {
        let mut out = Vec::new();
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (base, meta) = contained_existing(&root, dir)?;
            if !meta.is_dir() {
                return Err(Error::Invalid("not a folder".into()));
            }
            let mut stack = vec![(base, String::new())];
            while let Some((path, rel)) = stack.pop() {
                for item in fs::read_dir(&path)? {
                    let item = item?;
                    let name = item.file_name().to_string_lossy().to_string();
                    if name.ends_with(".artcraft-partial") {
                        continue;
                    }
                    let meta = item.metadata()?;
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    let child = if rel.is_empty() {
                        name
                    } else {
                        format!("{rel}/{name}")
                    };
                    if meta.is_dir() {
                        out.push((child.clone(), true, 0));
                        stack.push((item.path(), child));
                    } else {
                        out.push((child, false, meta.len()));
                    }
                    if out.len() > OBJECT_LIMIT {
                        return Err(Error::Invalid(
                            "this folder holds too many items to copy".into(),
                        ));
                    }
                }
            }
        } else {
            let client = self.s3_client(storage)?;
            let base = Self::dir_prefix(storage, owner, dir);
            for object in self.s3call(client.list_all(&base))? {
                if object.key.ends_with('/') {
                    continue;
                }
                let Some(rest) = object.key.strip_prefix(&base) else {
                    continue;
                };
                if rest.is_empty() {
                    continue;
                }
                // The folders in between are made by mkdir_p at the destination.
                let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
                for depth in 1..segments.len() {
                    out.push((segments[..depth].join("/"), true, 0));
                }
                out.push((rest.to_string(), false, object.size));
                if out.len() > OBJECT_LIMIT {
                    return Err(Error::Invalid(
                        "this folder holds too many items to copy".into(),
                    ));
                }
            }
        }
        Ok(out)
    }

    /// One file across storages, through a scratch file on the server's disk.
    fn transfer_file(
        &self,
        owner: i64,
        from_storage: &StorageRow,
        from: &RelPath,
        to_storage: &StorageRow,
        dest: &RelPath,
    ) -> Result<(), Error> {
        let (scratch, keep) = if Self::is_local(from_storage) {
            let root = self.ensure_home(owner)?;
            let (path, _) = contained_existing(&root, from)?;
            (path, false)
        } else {
            let (path, _) = self.open_path(owner, from_storage, from)?;
            (path, true)
        };
        let result = if Self::is_local(to_storage) {
            let root = self.ensure_home(owner)?;
            let dest_path = contained_parent(&root, dest)?;
            match fs::copy(&scratch, &dest_path) {
                Ok(_) => {
                    self.db
                        .next_file_etag(owner, to_storage.id, dest.as_str(), false)?;
                    Ok(())
                }
                Err(err) => Err(Error::Io(err)),
            }
        } else {
            let client = self.s3_client(to_storage)?;
            self.s3call(client.put_file(&Self::key_of(to_storage, owner, dest), &scratch))?;
            self.db
                .next_file_etag(owner, to_storage.id, dest.as_str(), false)?;
            Ok(())
        };
        if keep {
            let _ = fs::remove_file(&scratch);
        }
        result
    }

    // ----- trash -----

    pub fn trash(&self, owner: i64, storage: &StorageRow, rel: &RelPath) -> Result<(), Error> {
        if rel.is_root() {
            return Err(Error::BadPath);
        }
        let name = rel.name().ok_or(Error::BadPath)?;
        if Self::is_local(storage) {
            let root = self.ensure_home(owner)?;
            let (src, meta) = contained_existing(&root, rel)?;
            let id = random_id();
            let bucket = self.trash_root.join(owner.to_string()).join(&id);
            fs::create_dir_all(&bucket)?;
            fs::rename(&src, bucket.join(name))?;
            let size = if meta.is_dir() {
                tree_size(&bucket)
            } else {
                meta.len()
            };
            self.db.insert_trash(
                &id,
                owner,
                storage.id,
                rel.as_str(),
                name,
                meta.is_dir(),
                size,
            )?;
            self.db.delete_meta_tree(owner, storage.id, rel.as_str())?;
            self.db.delete_share_tree(owner, storage.id, rel.as_str())?;
            self.db.delete_star_tree(owner, storage.id, rel.as_str())?;
            return Ok(());
        }
        let client = self.s3_client(storage)?;
        let entry = self.stat(owner, storage, rel)?;
        let id = random_id();
        let trash_prefix = Self::trash_prefix(storage, owner, &id);
        let size = if entry.is_dir {
            let src_base = Self::dir_prefix(storage, owner, rel);
            let objects = self.s3call(client.list_all(&src_base))?;
            if objects.len() > OBJECT_LIMIT {
                return Err(Error::Invalid(
                    "this folder holds too many items to trash".into(),
                ));
            }
            let mut total = 0u64;
            for object in objects {
                let rest = object.key.strip_prefix(&src_base).unwrap_or_default();
                let dest_key = format!("{trash_prefix}{name}/{rest}");
                self.s3call(client.copy_object(&object.key, &dest_key))?;
                self.s3call(client.delete_object(&object.key))?;
                total = total.saturating_add(object.size);
            }
            total
        } else {
            let src_key = Self::key_of(storage, owner, rel);
            self.s3call(client.copy_object(&src_key, &format!("{trash_prefix}{name}")))?;
            self.s3call(client.delete_object(&src_key))?;
            entry.size
        };
        self.db.insert_trash(
            &id,
            owner,
            storage.id,
            rel.as_str(),
            name,
            entry.is_dir,
            size,
        )?;
        self.db.delete_meta_tree(owner, storage.id, rel.as_str())?;
        self.db.delete_share_tree(owner, storage.id, rel.as_str())?;
        self.db.delete_star_tree(owner, storage.id, rel.as_str())?;
        Ok(())
    }

    pub fn restore(&self, owner: i64, id: &str) -> Result<FileEntry, Error> {
        let row = self.db.trash(owner, id)?.ok_or(Error::NotFound)?;
        let storage = self
            .db
            .get_storage(row.storage_id)?
            .ok_or(Error::NotFound)?;
        let rel = RelPath::parse(&row.original_path)?;
        if Self::is_local(&storage) {
            let root = self.ensure_home(owner)?;
            if !rel.parent().is_root() {
                let parent = root.join(rel.parent().to_path());
                fs::create_dir_all(&parent)?;
            }
            // The name may have been taken again since (a file saved over it, or the same name
            // uploaded): the item comes back beside it as `name (1)` rather than not at all.
            let rel = if contained_parent(&root, &rel)?.exists() {
                rel.parent().join_name(&self.free_name(
                    owner,
                    &storage,
                    &rel.parent(),
                    &row.name,
                )?)?
            } else {
                rel
            };
            let dest = contained_parent(&root, &rel)?;
            let src = self
                .trash_root
                .join(owner.to_string())
                .join(id)
                .join(&row.name);
            fs::rename(&src, &dest)?;
            let _ = fs::remove_dir_all(self.trash_root.join(owner.to_string()).join(id));
            self.db.delete_trash(owner, id)?;
            index_new_tree(&self.db, owner, storage.id, &rel, &dest)?;
            let etag = self
                .db
                .ensure_etag(owner, storage.id, rel.as_str(), row.is_dir)?;
            return Ok(entry_of(&rel, row.is_dir, row.size, &etag, &storage));
        }
        let client = self.s3_client(&storage)?;
        let trash_prefix = Self::trash_prefix(&storage, owner, id);
        let objects = self.s3call(client.list_all(&trash_prefix))?;
        if objects.is_empty() {
            return Err(Error::NotFound);
        }
        // The name may have been taken again since: come back beside it as `name (1)`.
        let top = match self.stat(owner, &storage, &rel) {
            Ok(_) => rel.parent().join_name(&self.free_name(
                owner,
                &storage,
                &rel.parent(),
                &row.name,
            )?)?,
            Err(Error::NotFound) => rel,
            Err(err) => return Err(err),
        };
        let top_prefix = Self::key_of(&storage, owner, &top);
        for object in &objects {
            let Some(rest) = object.key.strip_prefix(&trash_prefix) else {
                continue;
            };
            let dest_key = if row.is_dir {
                // `name` itself is replaced by the (possibly renamed) destination.
                let inner = rest.strip_prefix(&row.name).unwrap_or_default();
                format!("{top_prefix}{inner}")
            } else {
                top_prefix.clone()
            };
            self.s3call(client.copy_object(&object.key, &dest_key))?;
        }
        self.s3call(client.delete_prefix(&trash_prefix))?;
        self.db.delete_trash(owner, id)?;
        let etag = self
            .db
            .next_file_etag(owner, storage.id, top.as_str(), row.is_dir)?;
        Ok(entry_of(&top, row.is_dir, row.size, &etag, &storage))
    }

    pub fn purge(&self, owner: i64, id: &str) -> Result<(), Error> {
        let row = self.db.trash(owner, id)?.ok_or(Error::NotFound)?;
        let storage = self
            .db
            .get_storage(row.storage_id)?
            .ok_or(Error::NotFound)?;
        if Self::is_local(&storage) {
            let dir = self.trash_root.join(owner.to_string()).join(id);
            if dir.exists() {
                fs::remove_dir_all(&dir)?;
            }
        } else {
            let client = self.s3_client(&storage)?;
            self.s3call(client.delete_prefix(&Self::trash_prefix(&storage, owner, id)))?;
        }
        self.db.delete_trash(owner, id)?;
        Ok(())
    }

    pub fn empty_trash(&self, owner: i64) -> Result<(), Error> {
        for (storage_id, id) in self.db.trash_ids(owner)? {
            self.purge(owner, &id).or_else(|err| {
                // A storage that has been removed by an admin takes its trash rows with it; a
                // bucket that answers slowly is retried on the next emptying.
                if storage_id == db::LOCAL_STORAGE_ID {
                    Err(err)
                } else {
                    self.db.delete_trash(owner, &id)?;
                    Ok(())
                }
            })?;
        }
        Ok(())
    }
}

pub(crate) fn entry_of(
    rel: &RelPath,
    is_dir: bool,
    size: u64,
    etag: &str,
    storage: &StorageRow,
) -> FileEntry {
    FileEntry {
        name: rel.name().unwrap_or("").to_string(),
        path: rel.as_str().to_string(),
        is_dir,
        size,
        etag: etag.to_string(),
        modified: paths::now_secs(),
        rev: artcraft_cloud_types::rev_from_etag(etag),
        storage_id: storage.id,
        storage_name: if storage.kind == "local" {
            None
        } else {
            Some(storage.name.clone())
        },
    }
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), Error> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(Error::BadPath);
    }
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &dst.join(item.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

fn index_new_tree(
    db: &Db,
    owner: i64,
    storage_id: i64,
    rel: &RelPath,
    disk: &Path,
) -> Result<(), Error> {
    let meta = fs::symlink_metadata(disk)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let _ = db.next_file_etag(owner, storage_id, rel.as_str(), meta.is_dir())?;
    if meta.is_dir() {
        for item in fs::read_dir(disk)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().to_string();
            let child = rel.join_name(&name)?;
            index_new_tree(db, owner, storage_id, &child, &item.path())?;
        }
    }
    Ok(())
}

fn tree_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Ok(rd) = fs::read_dir(&current) {
                for item in rd.flatten() {
                    stack.push(item.path());
                }
            }
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}
