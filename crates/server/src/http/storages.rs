//! Storages: what admins manage (`/api/admin/storages`), and what people see in Drive
//! (`/api/storages`). Keys are sealed in the database (`vault`) and never sent back out.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;

use super::session::AuthUser;
use super::users::{require_admin, require_super};
use crate::db::{NewStorage, StorageRow};
use crate::error::ApiError;
use crate::s3::{clean_endpoint, clean_prefix, valid_bucket, S3Client, S3Config};
use crate::state::AppState;
use artcraft_cloud_types::{
    AdminStorage, SaveStorageRequest, SetUserStorages, StorageSummary, StorageTestResponse,
};

const CONTEXT: &str = "storage";

fn validated(body: &SaveStorageRequest) -> Result<(String, String, String, String), ApiError> {
    let endpoint = clean_endpoint(&body.endpoint).map_err(ApiError::from)?;
    let bucket = valid_bucket(&body.bucket).map_err(ApiError::from)?;
    let prefix = clean_prefix(&body.prefix).map_err(ApiError::from)?;
    Ok((endpoint, body.region.trim().to_string(), bucket, prefix))
}

/// The access and secret keys, sealed; `None` means keep the ones already saved.
type SealedKeys = (Option<Vec<u8>>, Option<Vec<u8>>);

fn sealed_keys(state: &AppState, body: &SaveStorageRequest) -> Result<SealedKeys, ApiError> {
    let access = body.access_key_id.trim();
    let secret = body.secret_access_key.trim();
    if access.is_empty() && secret.is_empty() {
        return Ok((None, None));
    }
    if access.is_empty() || secret.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "give both keys, or leave both out to keep the saved ones",
        ));
    }
    let access = crate::vault::seal(&state.secret, CONTEXT, access).map_err(ApiError::from)?;
    let secret = crate::vault::seal(&state.secret, CONTEXT, secret).map_err(ApiError::from)?;
    Ok((Some(access), Some(secret)))
}

fn admin_view(state: &AppState, storage: &StorageRow, user_ids: Vec<i64>) -> AdminStorage {
    let builtin = storage.id == crate::db::LOCAL_STORAGE_ID;
    let (ok, problem, free_bytes) = if storage.kind == "local" {
        (
            true,
            None,
            fs2::available_space(&state.config.storage_dir).ok(),
        )
    } else {
        (true, None, None)
    };
    AdminStorage {
        id: storage.id,
        name: storage.name.clone(),
        kind: storage.kind.clone(),
        endpoint: storage.endpoint.clone(),
        region: storage.region.clone(),
        bucket: storage.bucket.clone(),
        prefix: storage.prefix.trim_end_matches('/').to_string(),
        path_style: storage.path_style,
        has_keys: storage.access_key_id.is_some(),
        is_default: storage.is_default,
        enabled: storage.enabled,
        builtin,
        ok,
        problem,
        free_bytes,
        user_ids,
    }
}

/// `GET /api/storages`: the storages the signed-in person may use, for the Drive sidebar.
pub async fn list_mine(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Vec<StorageSummary>>, ApiError> {
    let is_admin = user.is_admin();
    let rows = if is_admin {
        state.db.list_storages().map_err(ApiError::from)?
    } else {
        state.db.user_storages(user.id).map_err(ApiError::from)?
    };
    let mut out = Vec::new();
    for storage in rows {
        if !storage.enabled {
            continue;
        }
        let available = if storage.kind == "local" {
            fs2::available_space(&state.config.storage_dir).ok()
        } else {
            None
        };
        out.push(StorageSummary {
            id: storage.id,
            name: storage.name.clone(),
            kind: storage.kind.clone(),
            label: storage.label(),
            is_home: user.home_storage_id == Some(storage.id),
            available,
            problem: None,
        });
    }
    Ok(Json(out))
}

/// `GET /api/admin/storages`: every configured storage, with who may use it.
pub async fn list_admin(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Vec<AdminStorage>>, ApiError> {
    require_admin(&user)?;
    let rows = state.db.list_storages().map_err(ApiError::from)?;
    let mut out = Vec::new();
    for storage in rows {
        let user_ids = state.db.storage_users(storage.id).map_err(ApiError::from)?;
        out.push(admin_view(&state, &storage, user_ids));
    }
    Ok(Json(out))
}

/// `POST /api/admin/storages`.
pub async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(body): Json<SaveStorageRequest>,
) -> Result<(StatusCode, Json<AdminStorage>), ApiError> {
    require_admin(&user)?;
    if body.name.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "give the storage a name",
        ));
    }
    let (endpoint, region, bucket, prefix) = validated(&body)?;
    let (access, secret) = sealed_keys(&state, &body)?;
    if access.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "the access key and secret key are required",
        ));
    }
    let storage = state
        .db
        .insert_s3_storage(NewStorage {
            name: body.name.trim(),
            endpoint: &endpoint,
            region: &region,
            bucket: &bucket,
            prefix: &prefix,
            path_style: body.path_style,
            access_key_id: access.as_deref().expect("checked above"),
            secret_access_key: secret.as_deref().expect("checked above"),
            is_default: body.is_default,
            enabled: body.enabled,
        })
        .map_err(ApiError::from)?;
    grant(&state, storage.id, &body)?;
    let user_ids = state.db.storage_users(storage.id).map_err(ApiError::from)?;
    Ok((
        StatusCode::CREATED,
        Json(admin_view(&state, &storage, user_ids)),
    ))
}

/// `PUT /api/admin/storages/{id}`.
pub async fn update(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveStorageRequest>,
) -> Result<Json<AdminStorage>, ApiError> {
    require_admin(&user)?;
    if body.name.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "give the storage a name",
        ));
    }
    let (access, secret) = sealed_keys(&state, &body)?;
    let (endpoint, region, bucket, prefix) = if id == crate::db::LOCAL_STORAGE_ID {
        (String::new(), String::new(), String::new(), String::new())
    } else {
        validated(&body)?
    };
    let storage = state
        .db
        .update_storage(
            id,
            body.name.trim(),
            &endpoint,
            &region,
            &bucket,
            &prefix,
            body.path_style,
            access.as_deref(),
            secret.as_deref(),
            body.is_default,
            body.enabled,
        )
        .map_err(ApiError::from)?;
    // The client cached for the old address or keys must not answer for the new ones.
    state.store.invalidate_s3(id);
    grant(&state, id, &body)?;
    let user_ids = state.db.storage_users(id).map_err(ApiError::from)?;
    Ok(Json(admin_view(&state, &storage, user_ids)))
}

fn grant(state: &AppState, storage_id: i64, body: &SaveStorageRequest) -> Result<(), ApiError> {
    if body.grant_all {
        state
            .db
            .grant_storage_to_all_users(storage_id)
            .map_err(ApiError::from)?;
    } else {
        state
            .db
            .set_storage_users(storage_id, &body.user_ids)
            .map_err(ApiError::from)?;
    }
    Ok(())
}

/// `DELETE /api/admin/storages/{id}`. The files in it go with it (the trash rows too).
pub async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_admin(&user)?;
    if id == crate::db::LOCAL_STORAGE_ID {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "the built-in server disk storage cannot be removed",
        ));
    }
    state.db.delete_storage(id).map_err(ApiError::from)?;
    state.store.invalidate_s3(id);
    Ok(StatusCode::NO_CONTENT)
}

async fn test_client(client: S3Client) -> StorageTestResponse {
    match client.test_connection().await {
        Ok(()) => StorageTestResponse {
            ok: true,
            message: "the bucket answers and the keys work".into(),
        },
        Err(err) => StorageTestResponse {
            ok: false,
            message: err.to_string(),
        },
    }
}

/// `POST /api/admin/storages/test`: check a form's values before they are saved.
pub async fn test_new(
    State(_state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(body): Json<SaveStorageRequest>,
) -> Result<Json<StorageTestResponse>, ApiError> {
    require_admin(&user)?;
    let (endpoint, region, bucket, prefix) = validated(&body)?;
    let client = S3Client::new(
        reqwest::Client::new(),
        S3Config {
            endpoint,
            region,
            bucket,
            prefix,
            access_key_id: body.access_key_id.trim().to_string(),
            secret_access_key: body.secret_access_key.trim().to_string(),
            path_style: body.path_style,
        },
    )
    .map_err(ApiError::from)?;
    Ok(Json(test_client(client).await))
}

/// `POST /api/admin/storages/{id}/test`: check what is saved (with the new keys on a form too).
pub async fn test_saved(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveStorageRequest>,
) -> Result<Json<StorageTestResponse>, ApiError> {
    require_admin(&user)?;
    let (access, _secret) = sealed_keys(&state, &body)?;
    if access.is_some() {
        // Keys changed on the form: check the form, not what is saved.
        let (endpoint, region, bucket, prefix) = validated(&body)?;
        let client = S3Client::new(
            reqwest::Client::new(),
            S3Config {
                endpoint,
                region,
                bucket,
                prefix,
                access_key_id: body.access_key_id.trim().to_string(),
                secret_access_key: body.secret_access_key.trim().to_string(),
                path_style: body.path_style,
            },
        )
        .map_err(ApiError::from)?;
        return Ok(Json(test_client(client).await));
    }
    let storage = state
        .db
        .get_storage(id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not found"))?;
    if storage.kind != "s3" {
        return Ok(Json(StorageTestResponse {
            ok: true,
            message: "the server's disk".into(),
        }));
    }
    let client = state.store.s3_client(&storage)?;
    Ok(Json(test_client(client).await))
}

/// `PUT /api/users/{id}/storages`: which storages a person may use, and which is their home.
pub async fn set_user_storages(
    State(state): State<AppState>,
    AuthUser(actor): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SetUserStorages>,
) -> Result<StatusCode, ApiError> {
    require_admin(&actor)?;
    if actor.id == id {
        require_super(&actor)?;
    }
    state
        .db
        .set_user_storages(id, &body.storage_ids, body.home_storage_id)
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}
