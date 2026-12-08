//! `GET /api/files/recent`, `/api/files/starred` and `/api/files/usage`.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;

use super::blocking;
use super::session::AuthUser;
use crate::error::ApiError;
use crate::state::AppState;
use artcraft_cloud_types::files::Usage;
use artcraft_cloud_types::FileEntry;

#[derive(Deserialize)]
pub struct RecentQuery {
    limit: Option<usize>,
}

pub async fn recent(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Query(query): Query<RecentQuery>,
) -> Result<Json<Vec<FileEntry>>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let owner = user.id;
    let db = state.db.clone();
    let storage = blocking(move || db.resolve_user_storage(owner, None)).await?;
    let store = state.store.clone();
    Ok(Json(
        blocking(move || store.recent(owner, &storage, limit)).await?,
    ))
}

pub async fn starred(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Vec<FileEntry>>, ApiError> {
    let owner = user.id;
    let db = state.db.clone();
    let storage = blocking(move || db.resolve_user_storage(owner, None)).await?;
    let store = state.store.clone();
    Ok(Json(
        blocking(move || store.starred(owner, &storage)).await?,
    ))
}

pub async fn usage(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Usage>, ApiError> {
    let owner = user.id;
    let db = state.db.clone();
    let storage = blocking(move || db.resolve_user_storage(owner, None)).await?;
    let store = state.store.clone();
    Ok(Json(blocking(move || store.usage(owner, &storage)).await?))
}
