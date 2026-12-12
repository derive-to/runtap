use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::Html,
    routing::{get, post},
};
use rmcp::model::JsonObject;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    access::{AccountError, Principal},
    service::HostState,
    service::api::{ApiError, Reply},
};

use super::{Connector, RemoteError};
const CALLBACK: &str = "/api/remote/oauth/callback";

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/remote", get(list).post(import))
        .route("/api/remote/{id}", axum::routing::put(update))
        .route("/api/remote/{id}/refresh", post(refresh))
        .route("/api/remote/{id}/connect", post(connect))
        .route("/api/remote/{id}/tools/{tool}", post(invoke))
        .route(CALLBACK, get(callback).post(complete))
}

async fn list(State(state): State<HostState>, actor: Principal) -> Reply<Json<Vec<Connector>>> {
    Ok(Json(state.remote.list(&actor).map_err(remote_error)?))
}

#[derive(Deserialize)]
struct Address {
    url: String,
}

async fn import(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Address>,
) -> Reply<(StatusCode, Json<Connector>)> {
    Ok((
        StatusCode::CREATED,
        Json(
            state
                .remote
                .import(&actor, &input.url)
                .await
                .map_err(remote_error)?,
        ),
    ))
}

async fn update(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Address>,
) -> Reply<Json<Connector>> {
    Ok(Json(
        state
            .remote
            .update(&actor, &id, &input.url)
            .await
            .map_err(remote_error)?,
    ))
}

async fn refresh(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Connector>> {
    Ok(Json(
        state
            .remote
            .refresh(&actor, &id)
            .await
            .map_err(remote_error)?,
    ))
}

#[derive(Deserialize)]
struct Connect {
    client_id: String,
}

async fn connect(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Connect>,
) -> Reply<Json<Value>> {
    let target = state
        .remote
        .begin_oauth(
            &actor,
            &id,
            &input.client_id,
            &format!("{}{CALLBACK}", state.origin()),
        )
        .map_err(remote_error)?;
    Ok(Json(json!({"url": target.as_str()})))
}

#[derive(Deserialize)]
struct OAuthResponse {
    state: String,
    code: String,
    iss: Option<String>,
}

async fn complete(
    State(state): State<HostState>,
    actor: Principal,
    Json(response): Json<OAuthResponse>,
) -> Reply<Json<Connector>> {
    Ok(Json(
        state
            .remote
            .complete_oauth(
                &actor,
                &response.state,
                &response.code,
                response.iss.as_deref(),
            )
            .await
            .map_err(remote_error)?,
    ))
}

async fn invoke(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, tool)): Path<(String, String)>,
    Json(input): Json<JsonObject>,
) -> Reply<Json<Value>> {
    Ok(Json(
        state
            .remote
            .call_user(&actor, &id, &tool, input)
            .await
            .map_err(remote_error)?,
    ))
}

async fn callback() -> Html<&'static str> {
    Html(crate::service::web::PROVIDER_CALLBACK)
}

fn remote_error(error: RemoteError) -> ApiError {
    match error {
        RemoteError::Forbidden | RemoteError::Account(AccountError::Forbidden) => {
            ApiError::not_found()
        }
        RemoteError::Account(AccountError::Locked) => {
            ApiError(StatusCode::LOCKED, "The account vault is locked.")
        }
        RemoteError::Connect => ApiError(
            StatusCode::CONFLICT,
            "Connect a personal account for this connector.",
        ),
        RemoteError::Destination => {
            ApiError(StatusCode::BAD_REQUEST, "Enter a public HTTPS MCP URL.")
        }
        RemoteError::State | RemoteError::OAuth => ApiError(
            StatusCode::BAD_REQUEST,
            "The provider authorization could not be verified.",
        ),
        RemoteError::Changed => ApiError(
            StatusCode::CONFLICT,
            "The connector changed. Reload and try again.",
        ),
        RemoteError::Input => ApiError(
            StatusCode::BAD_REQUEST,
            "The input does not match the verified tool schema.",
        ),
        RemoteError::Busy => ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many active remote MCP requests.",
        ),
        _ => ApiError(
            StatusCode::BAD_GATEWAY,
            "The remote MCP server could not complete the request.",
        ),
    }
}
