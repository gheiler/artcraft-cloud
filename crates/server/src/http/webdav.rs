use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;

use super::blocking;
use super::session::AuthUser;
use crate::error::ApiError;
use crate::password::hash_password;
use crate::paths::random_token;
use crate::state::AppState;
use artcraft_cloud_types::{WebDavPassword, WebDavPasswordCreate};

const NAME_MAX: usize = 80;

pub async fn list(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Vec<WebDavPassword>>, ApiError> {
    let id = user.id;
    let rows = blocking(move || state.db.list_webdav_passwords(id)).await?;
    Ok(Json(rows.into_iter().map(public).collect()))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(body): Json<WebDavPasswordCreate>,
) -> Result<(StatusCode, Json<WebDavPassword>), ApiError> {
    let name = normalize_name(&body.name)?;
    let secret = format!("accw_{}", random_token(18));
    let hash = hash_password(
        &secret,
        state.config.argon_memory_kib,
        state.config.argon_time,
        state.config.argon_parallelism,
    )
    .map_err(ApiError::from)?;
    let db = state.db.clone();
    let user_id = user.id;
    let row = blocking(move || db.insert_webdav_password(user_id, &name, &hash)).await?;
    let mut out = public(row);
    out.password = Some(secret);
    Ok((StatusCode::CREATED, Json(out)))
}

pub async fn revoke(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let db = state.db.clone();
    let user_id = user.id;
    blocking(move || db.delete_webdav_password(user_id, id)).await?;
    state.basic_cache.clear();
    Ok(StatusCode::NO_CONTENT)
}

fn public(row: crate::db::WebDavPasswordRow) -> WebDavPassword {
    WebDavPassword {
        id: row.id,
        name: row.name,
        created_at: row.created_at,
        last_used_at: row.last_used_at,
        password: None,
    }
}

fn normalize_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.chars().count() > NAME_MAX {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "the name is too long",
        ));
    }
    if name.is_empty() {
        Ok("Computer".into())
    } else {
        Ok(name.to_string())
    }
}
