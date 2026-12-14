use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::{Principal, Reply, blocking, member_admin};
use crate::{
    access::users::profile::{MAX_ICON_BYTES, PersonalProfile},
    service::HostState,
};

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/profile", get(profile).patch(rename_profile))
        .route("/api/profile/sessions/{id}", delete(revoke_session))
        .route("/api/profile/sessions", delete(revoke_other_sessions))
        .route("/api/profile/key", post(rotate_key))
        .route("/api/instance", get(instance).put(rename_instance))
        .route(
            "/api/instance/icon",
            get(icon)
                .put(upload_icon)
                .delete(remove_icon)
                .layer(DefaultBodyLimit::max(MAX_ICON_BYTES)),
        )
        .route("/instance/{slug}", get(instance_alias))
}

async fn profile(State(state): State<HostState>, actor: Principal) -> Reply<Json<PersonalProfile>> {
    let users = state.users().clone();
    blocking(move || users.profile(&actor)).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    label: String,
}

async fn rename_profile(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Label>,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    blocking(move || users.rename_profile(&actor, &input.label)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_session(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    member_admin(move || users.revoke_session(&actor, &id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_other_sessions(
    State(state): State<HostState>,
    actor: Principal,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    blocking(move || users.revoke_other_sessions(&actor)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rotate {
    current: String,
}

async fn rotate_key(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Rotate>,
) -> Reply<Json<Value>> {
    let users = state.users().clone();
    let current = Zeroizing::new(input.current);
    let key = member_admin(move || users.rotate_key(&actor, &current)).await?;
    Ok(Json(json!({"key": key.as_str()})))
}

async fn instance(State(state): State<HostState>) -> Reply<Json<Value>> {
    let users = state.users().clone();
    let identity = blocking(move || users.instance_identity()).await?;
    Ok(Json(json!({
        "hosted": state.is_hosted(),
        "version": env!("RUNTAP_VERSION"),
        "name": identity.name, "slug": identity.slug, "icon_version": identity.icon_version,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameInstance {
    name: String,
    slug: String,
}

async fn rename_instance(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<RenameInstance>,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    member_admin(move || users.rename_instance(&actor, &input.name, &input.slug)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn icon(State(state): State<HostState>) -> Reply<Response> {
    let users = state.users().clone();
    let icon = blocking(move || users.instance_icon())
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static("image/png"))],
        icon,
    )
        .into_response())
}

async fn upload_icon(
    State(state): State<HostState>,
    actor: Principal,
    bytes: Bytes,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    member_admin(move || users.set_instance_icon(&actor, Some(&bytes))).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_icon(State(state): State<HostState>, actor: Principal) -> Reply<StatusCode> {
    let users = state.users().clone();
    member_admin(move || users.set_instance_icon(&actor, None)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn instance_alias(
    State(state): State<HostState>,
    Path(slug): Path<String>,
) -> Reply<Redirect> {
    let users = state.users().clone();
    let identity = blocking(move || users.instance_identity()).await?;
    if slug != identity.slug {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Redirect::to("/"))
}
