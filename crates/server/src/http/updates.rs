//! The Updates page (super admin): installed and latest versions of artcraftCloud and of every
//! installed app, one Update for all of them (after a database backup), and Roll back.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;

use artcraft_cloud_types::{
    AdminUpdates, AppChange, AppJob, AppUpdate, ServerUpdate, UpdateJob, UpdateRecord,
    UpdateRollbackRequest,
};

use super::apps::{admin_view, audit, kick_auto_updates, refresh_and_enforce, set_job};
use super::session::AuthUser;
use super::users::require_super;
use crate::apps;
use crate::error::ApiError;
use crate::manifest::read_manifest;
use crate::registry::{cloud_version, unix_now};
use crate::state::AppState;
use crate::updates::{self, HostRequest};

fn job(state: &AppState) -> Option<UpdateJob> {
    state
        .update_job
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn set_phase(state: &AppState, phase: &str, detail: Option<String>) {
    if let Some(job) = state
        .update_job
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        job.phase = phase.into();
        job.detail = detail;
    }
}

fn finish(state: &AppState, error: Option<String>) {
    if let Some(job) = state
        .update_job
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        job.done = true;
        if job.phase != "server" {
            job.phase = if error.is_some() {
                "failed".into()
            } else {
                "done".into()
            };
        }
        job.error = error;
    }
}

pub(crate) fn view(state: &AppState) -> AdminUpdates {
    let data = &state.config.data_dir;
    let loaded = state.registry.current();
    let (latest, update) = updates::server_target(loaded.as_ref().map(|l| &l.registry));
    let apps_view = admin_view(state);
    let apps = apps_view
        .apps
        .into_iter()
        .filter(|a| a.installed.is_some())
        .map(|a| AppUpdate {
            latest: a
                .update
                .clone()
                .or(a.recommended.clone())
                .or(a.latest.clone()),
            auto_update: a.auto_update,
            previous: a.previous,
            can_roll_back: a.can_roll_back,
            in_registry: a.in_registry,
            unverified: a.unverified,
            has_source: a.source.is_some(),
            versions: a.versions,
            id: a.id,
            title: a.title,
            installed: a.installed,
            update: a.update,
            job: a.job,
        })
        .collect();
    let pending = updates::pending(data);
    AdminUpdates {
        server: ServerUpdate {
            installed: cloud_version().to_string(),
            latest: latest.as_ref().map(|v| v.version.clone()),
            update: update.as_ref().map(|v| v.version.clone()),
            reference: latest.as_ref().map(updates::reference),
            mode: updates::mode(data),
            pending: pending.map(|r| r.version),
            status: updates::host_status(data),
        },
        apps,
        registry: apps_view.registry,
        job: job(state),
        last: updates::history(data).into_iter().next(),
        backups: updates::backups(data),
    }
}

/// `GET /api/admin/updates`.
pub async fn get(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<AdminUpdates>, ApiError> {
    require_super(&user)?;
    Ok(Json(view(&state)))
}

/// `POST /api/admin/updates/check`: fetch the signed registry now.
pub async fn check(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<AdminUpdates>, ApiError> {
    require_super(&user)?;
    let _ = refresh_and_enforce(&state).await;
    kick_auto_updates(&state);
    Ok(Json(view(&state)))
}

/// `POST /api/admin/updates/backup`: a database backup now (before a manual or Helm upgrade).
pub async fn backup(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<AdminUpdates>, ApiError> {
    require_super(&user)?;
    let (db, data) = (state.db.clone(), state.config.data_dir.clone());
    let info = tokio::task::spawn_blocking(move || updates::backup(&db, &data))
        .await
        .map_err(|err| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?
        .map_err(|err| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    audit(
        &state,
        &user.username,
        "backup",
        "artcraft-cloud",
        Some(&info.version),
        None,
        None,
        Some(&info.id),
    );
    Ok(Json(view(&state)))
}

fn start_job(state: &AppState, action: &str) -> Result<(), ApiError> {
    let mut guard = state.update_job.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|j| !j.done) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "an update is already running",
        ));
    }
    if state
        .app_jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|j| !j.done)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "an app is being installed; wait for it to finish",
        ));
    }
    *guard = Some(UpdateJob {
        action: action.into(),
        phase: "backup".into(),
        detail: None,
        error: None,
        done: false,
        started: unix_now(),
    });
    Ok(())
}

/// `POST /api/admin/updates/apply`: back up the database, update every installed app to the version
/// the registry recommends, then (with the host helper) the server. Runs in the background.
pub async fn apply(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<(StatusCode, Json<AdminUpdates>), ApiError> {
    require_super(&user)?;
    let data = state.config.data_dir.clone();
    let loaded = state.registry.current().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no app registry is available; check again",
        )
    })?;
    if loaded.registry.expired(unix_now()) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the app registry has expired; check again before updating",
        ));
    }
    let current = view(&state);
    let app_targets: Vec<AppUpdate> = current
        .apps
        .iter()
        .filter(|a| a.update.is_some())
        .cloned()
        .collect();
    let (_, server_update) = updates::server_target(Some(&loaded.registry));
    let server_update = server_update.filter(|_| current.server.mode == "compose");
    if current.server.pending.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "an update of the server is already waiting for the host",
        ));
    }
    if app_targets.is_empty() && server_update.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "everything is up to date",
        ));
    }
    start_job(&state, "update")?;
    let task = state.clone();
    let actor = user.username.clone();
    tokio::spawn(async move {
        let state = task;
        let (db, dir) = (state.db.clone(), data.clone());
        let backup = match tokio::task::spawn_blocking(move || updates::backup(&db, &dir)).await {
            Ok(Ok(info)) => info,
            Ok(Err(err)) => {
                return finish(
                    &state,
                    Some(format!("backup failed, nothing was changed: {err}")),
                )
            }
            Err(err) => {
                return finish(
                    &state,
                    Some(format!("backup failed, nothing was changed: {err}")),
                )
            }
        };
        audit(
            &state,
            &actor,
            "backup",
            "artcraft-cloud",
            Some(&backup.version),
            None,
            None,
            Some(&backup.id),
        );
        let mut record = UpdateRecord {
            id: updates::new_id(),
            at: unix_now(),
            by: actor.clone(),
            backup: Some(backup.id.clone()),
            server_from: cloud_version().to_string(),
            server_to: None,
            apps: Vec::new(),
            rolled_back: false,
        };
        let mut errors = Vec::new();
        // One app at a time: the server runs in 128 MB.
        for app in &app_targets {
            let Some(version) = app.update.clone() else {
                continue;
            };
            set_phase(&state, "apps", Some(app.title.clone()));
            set_job(
                &state,
                &app.id,
                AppJob {
                    action: "update".into(),
                    version: Some(version.clone()),
                    phase: "starting".into(),
                    percent: None,
                    error: None,
                    done: false,
                    started: unix_now(),
                },
            );
            let (progress_state, progress_id) = (state.clone(), app.id.clone());
            let progress: apps::Progress =
                std::sync::Arc::new(move |phase: &str, percent: Option<u8>| {
                    if let Some(job) = progress_state
                        .app_jobs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_mut(&progress_id)
                    {
                        job.phase = phase.to_string();
                        job.percent = percent;
                    }
                });
            let result = apps::install(&data, &loaded, &app.id, Some(&version), progress).await;
            let mut jobs = state.app_jobs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(&app.id) {
                job.done = true;
                job.percent = None;
                job.phase = if result.is_ok() {
                    "done".into()
                } else {
                    "failed".into()
                };
                job.error = result.as_ref().err().cloned();
            }
            drop(jobs);
            match result {
                Ok((installed, signature)) => {
                    let sha = read_manifest(&data)
                        .apps
                        .get(&app.id)
                        .map(|r| r.sha256.clone());
                    audit(
                        &state,
                        &actor,
                        "update",
                        &app.id,
                        Some(&installed),
                        sha.as_deref(),
                        Some("registry"),
                        Some(&signature),
                    );
                    record.apps.push(AppChange {
                        id: app.id.clone(),
                        title: app.title.clone(),
                        from: app.installed.clone(),
                        to: installed,
                    });
                }
                Err(err) => {
                    tracing::warn!(app = app.id, "update: {err}");
                    errors.push(format!("{}: {err}", app.title));
                }
            }
        }
        if let Some(target) = &server_update {
            if errors.is_empty() {
                record.server_to = Some(target.version.clone());
            }
        }
        if let Err(err) = updates::push_history(&data, record.clone()) {
            errors.push(format!("history: {err}"));
        }
        match (&server_update, errors.is_empty()) {
            (Some(target), true) => {
                let req = HostRequest {
                    id: record.id.clone(),
                    action: "update".into(),
                    version: target.version.clone(),
                    digest: target.digest.clone(),
                    reference: updates::reference(target),
                    restore_backup: None,
                    requested_by: actor.clone(),
                    requested_at: unix_now(),
                };
                match updates::write_request(&data, &req) {
                    Ok(()) => {
                        audit(
                            &state,
                            &actor,
                            "update",
                            "artcraft-cloud",
                            Some(&target.version),
                            Some(&target.digest),
                            Some("registry"),
                            Some("requested from the host"),
                        );
                        set_phase(&state, "server", Some(target.version.clone()));
                        finish(&state, None);
                    }
                    Err(err) => finish(&state, Some(err)),
                }
            }
            (Some(_), false) => finish(
                &state,
                Some(format!(
                    "{}. The server was not updated; fix this and press Update again.",
                    errors.join("; ")
                )),
            ),
            (None, _) => finish(&state, (!errors.is_empty()).then(|| errors.join("; "))),
        }
    });
    Ok((StatusCode::ACCEPTED, Json(view(&state))))
}

/// `POST /api/admin/updates/rollback`: undo the last update: its apps go back to the versions they
/// had, the server (with the host helper) to its earlier release, optionally with the database from
/// the backup taken before.
pub async fn rollback(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    body: axum::body::Bytes,
) -> Result<Json<AdminUpdates>, ApiError> {
    require_super(&user)?;
    let request: UpdateRollbackRequest = if body.iter().all(u8::is_ascii_whitespace) {
        UpdateRollbackRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|err| ApiError::new(StatusCode::BAD_REQUEST, err.to_string()))?
    };
    let restore_data = request.restore_data;
    let data = state.config.data_dir.clone();
    let mut record = updates::history(&data)
        .into_iter()
        .next()
        .filter(|r| !r.rolled_back)
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "there is no update to roll back"))?;
    let loaded = state.registry.current();
    // The server part: only once the new release really runs, and only to a release the signed
    // registry still allows.
    let server_back = match &record.server_to {
        Some(to) if to == cloud_version() => {
            if updates::mode(&data) != "compose" {
                return Err(ApiError::new(StatusCode::CONFLICT, "this server is not updated by the host helper; roll it back by hand (docs/updates.md)"));
            }
            let listed = loaded
                .as_ref()
                .and_then(|l| l.registry.cloud.as_ref())
                .and_then(|c| c.version(&record.server_from))
                .cloned();
            match listed {
                Some(v) if v.status == artcraft_cloud_types::registry::VersionStatus::Ok => Some(v),
                _ => {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        format!(
                            "artcraftCloud {} is not allowed by the signed registry any more",
                            record.server_from
                        ),
                    ))
                }
            }
        }
        Some(_) if updates::pending(&data).is_some() => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the server update has not finished yet",
            ))
        }
        // The host never switched (it failed or reverted): only the apps go back.
        Some(_) => None,
        None => None,
    };
    if restore_data && server_back.is_none() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the database is restored only together with rolling back the server",
        ));
    }
    if restore_data
        && record
            .backup
            .as_deref()
            .is_none_or(|id| !updates::backups(&data).iter().any(|b| b.id == id))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the backup taken before this update is gone",
        ));
    }
    start_job(&state, "rollback")?;
    let mut errors = Vec::new();
    set_phase(&state, "apps", None);
    for change in &record.apps {
        let installed = read_manifest(&data)
            .apps
            .get(&change.id)
            .map(|r| (r.version.clone(), r.previous.clone()));
        match installed {
            Some((now, Some(prev))) if now == change.to && Some(&prev) == change.from.as_ref() => {
                let (dir, reg, id) = (
                    data.clone(),
                    loaded.as_ref().map(|l| l.registry.clone()),
                    change.id.clone(),
                );
                match tokio::task::spawn_blocking(move || apps::rollback(&dir, reg.as_ref(), &id))
                    .await
                {
                    Ok(Ok(version)) => audit(
                        &state,
                        &user.username,
                        "rollback",
                        &change.id,
                        Some(&version),
                        None,
                        None,
                        Some(&record.id),
                    ),
                    Ok(Err(err)) => errors.push(format!("{}: {err}", change.title)),
                    Err(err) => errors.push(format!("{}: {err}", change.title)),
                }
            }
            // Changed again since (or removed): leave it.
            _ => errors.push(format!(
                "{}: changed since the update, left as it is",
                change.title
            )),
        }
    }
    if let Some(target) = &server_back {
        let req = HostRequest {
            id: updates::new_id(),
            action: "rollback".into(),
            version: target.version.clone(),
            digest: target.digest.clone(),
            reference: updates::reference(target),
            restore_backup: if restore_data {
                record.backup.clone()
            } else {
                None
            },
            requested_by: user.username.clone(),
            requested_at: unix_now(),
        };
        match updates::write_request(&data, &req) {
            Ok(()) => {
                audit(
                    &state,
                    &user.username,
                    "rollback",
                    "artcraft-cloud",
                    Some(&target.version),
                    Some(&target.digest),
                    Some("registry"),
                    Some(if restore_data {
                        "requested from the host, with the database backup"
                    } else {
                        "requested from the host"
                    }),
                );
                set_phase(&state, "server", Some(target.version.clone()));
            }
            Err(err) => errors.push(err),
        }
    }
    record.rolled_back = true;
    if let Err(err) = updates::push_history(&data, record) {
        errors.push(format!("history: {err}"));
    }
    finish(&state, (!errors.is_empty()).then(|| errors.join("; ")));
    Ok(Json(view(&state)))
}
