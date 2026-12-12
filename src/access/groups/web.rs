use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::{Deserialize, Serialize};

use crate::{
    access::{AccountError, AppRole, Principal},
    service::HostState,
    service::api::{ApiError, Reply},
};

use super::{AppGroup, Group};

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/groups", get(list).post(create))
        .route("/api/groups/{group}", put(rename).delete(remove))
        .route(
            "/api/groups/{group}/members/{member}",
            put(add_member).delete(remove_member),
        )
        .route("/api/apps/{app}/groups", get(app_groups))
        .route("/api/apps/{app}/groups/{group}", put(share))
        .route(
            "/api/apps/{app}/everyone",
            get(everyone).put(share_everyone),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    role: Option<AppRole>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Everyone {
    enabled: bool,
}

async fn everyone(
    State(state): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
) -> Reply<Json<Everyone>> {
    run(move || {
        Ok(Json(Everyone {
            enabled: state.accounts.everyone_access(&actor, &app)?,
        }))
    })
    .await
}

async fn share_everyone(
    State(state): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
    Json(input): Json<Everyone>,
) -> Reply<StatusCode> {
    run(move || {
        state
            .accounts
            .share_with_everyone(&actor, &app, input.enabled)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn list(State(state): State<HostState>, actor: Principal) -> Reply<Json<Vec<Group>>> {
    run(move || Ok(Json(state.accounts.groups(&actor)?))).await
}

async fn create(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Name>,
) -> Reply<(StatusCode, Json<Group>)> {
    run(move || {
        Ok((
            StatusCode::CREATED,
            Json(state.accounts.create_group(&actor, &input.name)?),
        ))
    })
    .await
}

async fn rename(
    State(state): State<HostState>,
    actor: Principal,
    Path(group): Path<String>,
    Json(input): Json<Name>,
) -> Reply<StatusCode> {
    run(move || {
        state.accounts.rename_group(&actor, &group, &input.name)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn remove(
    State(state): State<HostState>,
    actor: Principal,
    Path(group): Path<String>,
) -> Reply<StatusCode> {
    run(move || {
        state.accounts.remove_group(&actor, &group)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn add_member(
    State(state): State<HostState>,
    actor: Principal,
    Path((group, member)): Path<(String, String)>,
) -> Reply<StatusCode> {
    change_membership(state, actor, group, member, true).await
}

async fn remove_member(
    State(state): State<HostState>,
    actor: Principal,
    Path((group, member)): Path<(String, String)>,
) -> Reply<StatusCode> {
    change_membership(state, actor, group, member, false).await
}

async fn change_membership(
    state: HostState,
    actor: Principal,
    group: String,
    member: String,
    add: bool,
) -> Reply<StatusCode> {
    run(move || {
        state
            .accounts
            .set_group_member(&actor, &group, &member, add)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn app_groups(
    State(state): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
) -> Reply<Json<Vec<AppGroup>>> {
    run(move || Ok(Json(state.accounts.app_groups(&actor, &app)?))).await
}

async fn share(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, group)): Path<(String, String)>,
    Json(input): Json<Grant>,
) -> Reply<StatusCode> {
    run(move || {
        state
            .accounts
            .set_group_role(&actor, &app, &group, input.role)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn run<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, AccountError> + Send + 'static,
) -> Reply<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|error| match error {
            AccountError::Forbidden => ApiError::not_found(),
            AccountError::Invalid => ApiError(
                StatusCode::BAD_REQUEST,
                "Use a unique group name of 1 to 96 characters.",
            ),
            error => error.into(),
        })
}
