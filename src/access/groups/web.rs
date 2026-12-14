use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};

use crate::{
    access::{AccountError, AppRole, Principal},
    service::HostState,
    service::api::{ApiError, Reply, expected_version},
};

use super::{
    AppGroup, Group, RoleCheck,
    review::{GroupAccess, GroupRemoval, RoleReview},
};

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/groups", get(list).post(create))
        .route("/api/groups/{group}/removal", get(removal))
        .route(
            "/api/groups/{group}",
            get(access).put(rename).delete(remove),
        )
        .route(
            "/api/groups/{group}/members/{member}",
            put(change_membership).delete(change_membership),
        )
        .route("/api/apps/{app}/groups", get(app_groups))
        .route(
            "/api/apps/{app}/groups/{group}",
            get(role_review).put(share),
        )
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessQuery {
    member: Option<String>,
}

async fn access(
    State(state): State<HostState>,
    actor: Principal,
    Path(group): Path<String>,
    Query(query): Query<AccessQuery>,
) -> Reply<Json<GroupAccess>> {
    run(move || {
        Ok(Json(state.accounts.group_access(
            &actor,
            &group,
            query.member.as_deref(),
        )?))
    })
    .await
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

async fn removal(
    State(state): State<HostState>,
    actor: Principal,
    Path(group): Path<String>,
) -> Reply<Json<GroupRemoval>> {
    run(move || state.accounts.group_removal(&actor, &group).map(Json)).await
}

fn reviewed_revision(headers: &HeaderMap) -> Reply<Option<String>> {
    expected_version(headers)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid access review."))
}

async fn remove(
    State(state): State<HostState>,
    actor: Principal,
    Path(group): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let revision = reviewed_revision(&headers)?;
    run(move || {
        state
            .accounts
            .remove_group(&actor, &group, revision.as_deref())?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn change_membership(
    State(state): State<HostState>,
    actor: Principal,
    Path((group, member)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let revision = reviewed_revision(&headers)?;
    run(move || {
        state.accounts.set_group_member(
            &actor,
            &group,
            &member,
            method == Method::PUT,
            revision.as_deref(),
        )?;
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

async fn role_review(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, group)): Path<(String, String)>,
) -> Reply<Json<RoleReview>> {
    run(move || {
        state
            .accounts
            .group_role_review(&actor, &app, &group)
            .map(Json)
    })
    .await
}

async fn share(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, group)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Grant>,
) -> Reply<StatusCode> {
    let expected = match (headers.get("if-none-match"), reviewed_revision(&headers)?) {
        (None, revision) => revision.map(RoleCheck::Reviewed),
        (Some(value), None) if value == "*" => Some(RoleCheck::New),
        _ => return Err(ApiError(StatusCode::BAD_REQUEST, "Invalid access review.")),
    };
    run(move || {
        state
            .accounts
            .set_group_role(&actor, &app, &group, input.role, expected)?;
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
            AccountError::GroupReviewRequired => ApiError(
                StatusCode::PRECONDITION_REQUIRED,
                "Review access before deleting this group.",
            ),
            AccountError::StaleApproval => ApiError(
                StatusCode::PRECONDITION_FAILED,
                "Group access changed. Review the membership change again.",
            ),
            AccountError::Invalid => ApiError(
                StatusCode::BAD_REQUEST,
                "Use a unique group name of 1 to 96 characters.",
            ),
            error => error.into(),
        })
}
