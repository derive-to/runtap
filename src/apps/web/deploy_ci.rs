use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Path, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    access::{DeployScope, DeployToken, DeployTokenInfo, IssuedDeployToken, Principal},
    jobs::now_millis,
    service::HostState,
};

use super::{ApiError, Deploy, Reply, Source, activation, blocking, save_source};

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/apps/{id}/deploy-tokens", get(tokens).post(issue))
        .route("/api/apps/{id}/deploy-tokens/{token}", delete(revoke))
        .route(
            "/api/deploy/{id}/source",
            get(revision)
                .put(upload)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/deploy/{id}/deploy",
            post(deploy).layer(DefaultBodyLimit::max(crate::apps::GIT_UPLOAD_LIMIT)),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueToken {
    label: String,
    days: u32,
    scope: DeployScope,
}

async fn tokens(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Vec<DeployTokenInfo>>> {
    blocking(move || {
        Ok(Json(state.accounts.deploy_tokens(
            &id,
            &actor,
            now_millis(),
        )?))
    })
    .await
}

async fn issue(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<IssueToken>,
) -> Reply<(StatusCode, Json<IssuedDeployToken>)> {
    blocking(move || {
        let token = state.accounts.issue_app_token(
            &id,
            &actor,
            &input.label,
            input.days,
            now_millis(),
            input.scope,
        )?;
        Ok((StatusCode::CREATED, Json(token)))
    })
    .await
}

async fn revoke(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, token)): Path<(String, String)>,
) -> Reply<StatusCode> {
    blocking(move || {
        state.accounts.revoke_deploy_token(&id, &actor, &token)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

struct DeployRequest<const STAGING: bool> {
    app: String,
    token: DeployToken,
    actor: Principal,
}

impl<const STAGING: bool> DeployRequest<STAGING> {
    fn refusal() -> ApiError {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "Use an active deploy token for this app created by a current app editor.",
        )
    }

    fn authenticate(state: &HostState, app: &str, token: &DeployToken) -> Reply<Principal> {
        if STAGING {
            state.accounts.authorize_upload(app, token, now_millis())?
        } else {
            state
                .accounts
                .authorize_deploy_token(app, token, now_millis())?
        }
        .ok_or_else(Self::refusal)
    }
}

impl<const STAGING: bool> FromRequestParts<HostState> for DeployRequest<STAGING> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &HostState) -> Reply<Self> {
        let Path(app) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::not_found())?;
        let value = crate::service::one_header(&parts.headers, header::AUTHORIZATION)
            .ok_or_else(Self::refusal)?;
        let (scheme, token) = value.split_once(' ').ok_or_else(Self::refusal)?;
        if !scheme.eq_ignore_ascii_case("Bearer") {
            return Err(Self::refusal());
        }
        let token = DeployToken::parse(token).ok_or_else(Self::refusal)?;
        let state = state.clone();
        blocking(move || {
            let actor = Self::authenticate(&state, &app, &token)?;
            Ok(Self { app, token, actor })
        })
        .await
    }
}

async fn revision(
    State(state): State<HostState>,
    request: DeployRequest<true>,
) -> Reply<Json<Value>> {
    blocking(move || {
        Ok(Json(
            json!({"revision":state.apps.get(&request.app)?.source_revision}),
        ))
    })
    .await
}

async fn upload(
    State(state): State<HostState>,
    request: DeployRequest<true>,
    Json(input): Json<Source>,
) -> Reply<Json<Value>> {
    blocking(move || {
        save_source(
            &state,
            &request.actor,
            &request.app,
            input,
            Some(&request.token),
        )
    })
    .await
}

async fn deploy(
    State(state): State<HostState>,
    request: DeployRequest<false>,
    Json(input): Json<Deploy>,
) -> Reply<(StatusCode, HeaderMap, Json<super::Activation>)> {
    let runtime = state.runtime()?;
    let (version, base) = runtime
        .stage_deployment(
            &request.app,
            input.input()?,
            &request.actor,
            Some(&request.token),
        )
        .await?;
    blocking(move || {
        activation(
            &state,
            &request.actor,
            &request.app,
            &version.digest,
            Some(base),
            Some(&request.token),
        )
    })
    .await
}
