//! Several files at once: bulk actions, stars, and folders or selections downloaded as one zip.

use axum::extract::{Query, RawQuery, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::blocking;
use super::session::AuthUser;
use crate::archive::{self, Item};
use crate::error::{ApiError, Error};
use crate::paths::RelPath;
use crate::state::AppState;
use crate::static_files::attachment_disposition;
use artcraft_cloud_types::files::{BulkFailure, BulkRequest, BulkResult, ZipInfo};

/// Most paths one bulk request may carry.
const MAX_BULK: usize = 5_000;

/// `POST /api/files/bulk`: trash, move, star or unstar several paths. It carries on after a
/// failure and reports each one, so a single name clash does not stop the rest.
pub async fn bulk(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(body): Json<BulkRequest>,
) -> Result<Json<BulkResult>, ApiError> {
    if body.paths.is_empty() || body.paths.len() > MAX_BULK {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "choose between 1 and 5000 items",
        ));
    }
    if !matches!(body.op.as_str(), "trash" | "move" | "star" | "unstar") {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "unknown action"));
    }
    let to_dir = match body.op.as_str() {
        "move" => Some(
            RelPath::parse(body.to_dir.as_deref().ok_or_else(|| {
                ApiError::new(StatusCode::BAD_REQUEST, "missing destination folder")
            })?)
            .map_err(ApiError::from)?,
        ),
        _ => None,
    };
    let storage = state
        .db
        .resolve_user_storage(user.id, body.storage_id)
        .map_err(ApiError::from)?;
    let to_storage = match body.to_storage_id {
        Some(id) if id != storage.id => Some(
            state
                .db
                .resolve_user_storage(user.id, Some(id))
                .map_err(ApiError::from)?,
        ),
        _ => None,
    };
    let store = state.store.clone();
    let owner = user.id;
    let op = body.op.clone();
    let paths = body.paths.clone();
    let result = blocking(move || {
        let mut result = BulkResult::default();
        for path in paths {
            let outcome = (|| -> Result<(), Error> {
                let rel = RelPath::parse(&path)?;
                if rel.is_root() {
                    return Err(Error::BadPath);
                }
                match op.as_str() {
                    "trash" => store.trash(owner, &storage, &rel),
                    "move" => {
                        let to_dir = to_dir.as_ref().ok_or(Error::BadPath)?;
                        if rel.parent().as_str() == to_dir.as_str() && to_storage.is_none() {
                            return Ok(());
                        }
                        match &to_storage {
                            Some(target) => {
                                // Cross-storage: copy over, then take the original away.
                                store.copy_between(owner, &storage, &rel, target, to_dir, None)?;
                                store.trash(owner, &storage, &rel)
                            }
                            None => store
                                .move_into(owner, &storage, &rel, to_dir, None)
                                .map(|_| ()),
                        }
                    }
                    _ => {
                        store.stat(owner, &storage, &rel)?;
                        store
                            .db
                            .set_star(owner, storage.id, rel.as_str(), op == "star")
                    }
                }
            })();
            match outcome {
                Ok(()) => result.done += 1,
                Err(err) => result.failed.push(BulkFailure {
                    path,
                    error: ApiError::from(err).message,
                }),
            }
        }
        Ok(result)
    })
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
pub struct ZipQuery {
    /// The folder the names are in (`""`: the top).
    #[serde(default)]
    path: String,
    /// Which storage to zip from (`None`: the person's home storage).
    #[serde(default)]
    storage: Option<i64>,
}

/// What `GET /api/files/zip` was asked for: items of one folder, or the folder itself.
struct Plan {
    items: Vec<(String, std::path::PathBuf)>,
    name: String,
    /// Scratch folder to remove after the archive was written (bucket storage only).
    staging: Option<std::path::PathBuf>,
}

fn query_values(raw: &str, key: &str) -> Vec<String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .collect()
}

fn plan(
    state: &AppState,
    owner: i64,
    storage: &crate::db::StorageRow,
    dir: &RelPath,
    names: &[String],
) -> Result<Plan, Error> {
    if storage.kind == "s3" {
        return stage(state, owner, storage, dir, names);
    }
    let root = state.store.ensure_home(owner)?;
    let (dir_fs, dir_meta) = crate::paths::contained_existing(&root, dir)?;
    if !dir_meta.is_dir() {
        return Err(Error::Invalid("not a folder".into()));
    }
    let dir_name = dir
        .name()
        .map(str::to_string)
        .unwrap_or_else(|| "My files".to_string());
    if names.is_empty() {
        return Ok(Plan {
            items: vec![(String::new(), dir_fs)],
            name: format!("{dir_name}.zip"),
            staging: None,
        });
    }
    let mut items = Vec::new();
    let mut single_folder = None;
    for name in names {
        let rel = dir.join_name(name)?;
        let (fs_path, meta) = crate::paths::contained_existing(&root, &rel)?;
        if meta.is_dir() {
            single_folder = Some(name.clone());
        }
        items.push((name.clone(), fs_path));
    }
    let name = match (items.len(), single_folder) {
        (1, Some(folder)) => format!("{folder}.zip"),
        _ => format!("{dir_name}.zip"),
    };
    Ok(Plan {
        items,
        name,
        staging: None,
    })
}

/// For a bucket storage the selection is downloaded to scratch files first, and zipped from
/// there like any folder. `staging` is what the caller removes afterwards.
fn stage(
    state: &AppState,
    owner: i64,
    storage: &crate::db::StorageRow,
    dir: &RelPath,
    names: &[String],
) -> Result<Plan, Error> {
    let store = &state.store;
    let staging = store
        .tmp_root
        .join(format!("zip-{}", crate::paths::random_id()));
    std::fs::create_dir_all(&staging)?;
    let entries = store.enumerate(owner, storage, dir)?;
    let mut wanted: Vec<(String, bool)> = Vec::new();
    for (rel, is_dir, _size) in &entries {
        let keep = if names.is_empty() {
            true
        } else {
            let top = rel.split('/').next().unwrap_or_default().to_string();
            names.iter().any(|name| name == &top)
        };
        if keep {
            wanted.push((rel.clone(), *is_dir));
        }
    }
    if wanted.is_empty() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Error::NotFound);
    }
    for (rel, is_dir) in &wanted {
        let at = staging.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if *is_dir {
            std::fs::create_dir_all(&at)?;
        }
    }
    for (rel, is_dir) in &wanted {
        if *is_dir {
            continue;
        }
        let src = dir.join_rel(&RelPath::parse(rel)?)?;
        let (scratch, entry) = store.open_path(owner, storage, &src)?;
        let at = staging.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::copy(&scratch, &at)?;
        if storage.kind == "s3" {
            let _ = std::fs::remove_file(&scratch);
        }
        let _ = entry;
    }
    let dir_name = dir
        .name()
        .map(str::to_string)
        .unwrap_or_else(|| "My files".to_string());
    if names.is_empty() {
        return Ok(Plan {
            items: vec![(String::new(), staging.clone())],
            name: format!("{dir_name}.zip"),
            staging: Some(staging),
        });
    }
    let single_folder = names.len() == 1
        && wanted
            .iter()
            .any(|(rel, is_dir)| rel.split('/').next() == Some(names[0].as_str()) && *is_dir);
    let name = match (names.len(), single_folder) {
        (1, true) => format!("{}.zip", names[0]),
        _ => format!("{dir_name}.zip"),
    };
    let items = names
        .iter()
        .filter_map(|name| {
            let at = staging.join(name.replace('/', std::path::MAIN_SEPARATOR_STR));
            at.exists().then(|| (name.clone(), at))
        })
        .collect();
    Ok(Plan {
        items,
        name,
        staging: Some(staging),
    })
}

/// Every file and folder of the plan, in the order the archive will list them.
fn collect(plan: &Plan, limit: u64) -> Result<Vec<Item>, Error> {
    let mut out = Vec::new();
    for (name, path) in &plan.items {
        let mut visit = |item: Item| {
            if out.len() as u64 >= limit {
                return Err(Error::Invalid(
                    "too many files for one zip; download a smaller selection".into(),
                ));
            }
            out.push(item);
            Ok(())
        };
        if name.is_empty() {
            // The folder's own contents, without a folder around them.
            let mut children = Vec::new();
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                children.push((
                    entry.file_name().to_string_lossy().to_string(),
                    entry.path(),
                ));
            }
            children.sort_by(|a, b| {
                a.0.to_lowercase()
                    .cmp(&b.0.to_lowercase())
                    .then_with(|| a.0.cmp(&b.0))
            });
            for (child, child_path) in children {
                if child.ends_with(".artcraft-partial") {
                    continue;
                }
                archive::walk(&child_path, &child, &mut visit)?;
            }
        } else {
            archive::walk(path, name, &mut visit)?;
        }
    }
    Ok(out)
}

/// `GET /api/files/zip?path=<folder>&name=<a>&name=<b>[&info=1]`: the named files and folders of
/// `path` (or the whole folder when there is no name) as one zip, streamed while it is built.
/// With `info=1`: how many files and bytes it holds, as JSON, so the page can decide how to
/// download it.
pub async fn zip(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Query(query): Query<ZipQuery>,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let raw = raw.unwrap_or_default();
    let names = query_values(&raw, "name");
    let info = query_values(&raw, "info").first().is_some_and(|v| v == "1");
    let dir = RelPath::parse(&query.path).map_err(ApiError::from)?;
    let storage = state
        .db
        .resolve_user_storage(user.id, query.storage)
        .map_err(ApiError::from)?;
    let owner = user.id;
    let st = state.clone();
    let (items, name, staging) = blocking(move || {
        let plan = plan(&st, owner, &storage, &dir, &names)?;
        let items = collect(&plan, archive::MAX_ENTRIES)?;
        Ok((items, plan.name, plan.staging))
    })
    .await?;
    if info {
        let files = items.iter().filter(|i| !i.is_dir).count() as u64;
        return Ok(Json(ZipInfo {
            files,
            folders: items.len() as u64 - files,
            bytes: items.iter().map(|i| i.size).sum(),
            name,
        })
        .into_response());
    }
    let slot = archive::Slot::take().ok_or_else(|| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "other archives are being prepared; try again in a moment",
        )
    })?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let writer = archive::ChannelWriter::new(tx.clone());
        match archive::write_zip(writer, &items).and_then(archive::ChannelWriter::finish) {
            Ok(()) => {}
            // The browser went away: nothing more to say.
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(err) => {
                tracing::warn!(%err, "zip download stopped");
                // The body ends in an error, so the browser sees a failed download, not a
                // short archive that looks complete.
                let _ = tx.blocking_send(Err(err));
            }
        }
        // The downloaded bucket objects were only needed for the archive.
        if let Some(staging) = staging {
            let _ = std::fs::remove_dir_all(staging);
        }
    });
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let mut response = Response::new(axum::body::Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(value) = HeaderValue::from_str(&attachment_disposition(&name)) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}
