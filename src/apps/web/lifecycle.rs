use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch},
};
use serde::{Deserialize, Serialize};

use crate::{
    access::{AccountError, Principal},
    service::HostState,
};

use super::{ApiError, Listing, Reply, blocking, valid_app_id};

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/apps/{id}", get(read).delete(remove))
        .route("/api/apps/{id}/name", patch(rename))
}

async fn read(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Listing>> {
    blocking(move || {
        let access = state
            .accounts
            .app_access(&actor, Some(&id))?
            .pop()
            .ok_or_else(ApiError::not_found)?;
        super::listing(
            &state,
            &actor,
            &super::ListOptions { connections: false },
            access,
        )
        .map(Json)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    name: String,
}

async fn rename(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(body): Json<Rename>,
) -> Reply<StatusCode> {
    blocking(move || {
        state
            .accounts
            .rename_app(&id, &actor, &body.name)
            .map_err(|error| {
                if matches!(error, AccountError::AppExists) {
                    ApiError(StatusCode::CONFLICT, "That app name is already in use.")
                } else {
                    error.into()
                }
            })?;
        state.notify("apps");
        state.notify(format!("app:{id}"));
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Serialize)]
struct Removed {
    provider_cleanup: i64,
}

async fn remove(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Removed>> {
    if !valid_app_id(&id) {
        return Err(ApiError::not_found());
    }
    let change = state.lock_app_lifecycle(&id).await;
    let jobs = state.jobs.clone().ok_or_else(ApiError::internal)?;
    let prior = state
        .accounts
        .app_retirement(&id, &actor)
        .map_err(|error| match error {
            AccountError::Forbidden => ApiError::not_found(),
            other => other.into(),
        })?;
    let provider_cleanup = match prior {
        Some(count) => count,
        None => crate::jobs::managed_hooks::web::before_app_retirement(&state, &id).await?,
    };
    blocking(move || {
        let _change = change;
        state.accounts.retire_app(&id, &actor, provider_cleanup)?;
        jobs.stop_retired_app(&id, crate::jobs::now_millis())
            .map_err(|_| ApiError::internal())?;
        state.apps.remove_retired_files(&id)?;
        state.accounts.app_cleanup_done(&id)?;
        state.notify("apps");
        state.notify(format!("app:{id}"));
        Ok(Json(Removed { provider_cleanup }))
    })
    .await
}
