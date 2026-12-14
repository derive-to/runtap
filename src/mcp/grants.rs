use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};

use serde::Deserialize;
use serde_json::json;

use crate::{
    access::{
        AccountError, Accounts, AgentPermissions, GrantScope, Principal, ToolAccess, Transport,
        oauth::resource,
    },
    apps::manifest,
    service::HostState,
};

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/mcp/grants", get(list))
        .route("/api/mcp/http-tokens", post(issue_http))
        .route("/api/mcp/grants/{id}", delete(revoke))
}

pub fn stdio_grant_routes(accounts: Arc<Accounts>) -> Router<HostState> {
    Router::new()
        .route("/api/mcp/stdio-grants", post(issue_stdio))
        .route("/api/mcp/desktop", post(issue_desktop))
        .layer(Extension(accounts))
}

async fn issue_desktop(
    State(host): State<HostState>,
    caller: Principal,
) -> Result<Response, StatusCode> {
    let launch =
        super::stdio::client_launch(host.profile_dir()).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let secret = zeroize::Zeroizing::new(
        crate::access::random_secret().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    let grant = host.accounts.issue_desktop(&caller).map_err(error_status)?;
    let id = &grant.id;
    if super::stdio::seal_desktop(&host.profile, id, &secret, grant.token()).is_err() {
        let _ = host.accounts.revoke_agent(&caller, id);
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            json!({"id": id, "token": format!("{id}.{}", secret.as_str()),
            "launch": launch, "expires_in": crate::access::CONNECTION_TTL_MS / 1000}),
        ),
    )
        .into_response())
}

pub(super) fn error_status(error: AccountError) -> StatusCode {
    match error {
        AccountError::Invalid => StatusCode::BAD_REQUEST,
        AccountError::Forbidden => StatusCode::FORBIDDEN,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn list(State(state): State<HostState>, caller: Principal) -> Result<Response, StatusCode> {
    let grants = tokio::task::spawn_blocking(move || {
        let mut grants = state
            .accounts
            .active_grants(&caller)
            .map_err(error_status)?;
        let mut versions = std::collections::BTreeMap::new();
        for grant in &mut grants {
            grant.check_versions(|app| {
                versions
                    .entry(app.to_owned())
                    .or_insert_with(|| state.apps.active_digest(app).map_err(|_| ()))
                    .clone()
            });
        }
        Ok::<_, StatusCode>(grants)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(grants)).into_response())
}

async fn revoke(
    State(state): State<HostState>,
    caller: Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    state
        .accounts
        .revoke_agent(&caller, &id)
        .map_err(error_status)?;
    if !state.is_hosted() && crate::access::secret_syntax(&id) {
        let _ = std::fs::remove_file(state.profile_dir().join(format!("stdio-{id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

const HTTP_TOKEN_TTL: u64 = 7 * 24 * 60 * 60;
const STDIO_TOKEN_TTL: u64 = 12 * 60 * 60;

#[derive(Deserialize)]
struct GrantRequest {
    #[serde(default)]
    workspace: bool,
    tools: Vec<ToolAccess>,
    #[serde(default)]
    permissions: AgentPermissions,
    expires_in: Option<u64>,
}

async fn issue_http(
    State(host): State<HostState>,
    Extension(accounts): Extension<Arc<Accounts>>,
    caller: Principal,
    Json(request): Json<GrantRequest>,
) -> Result<Response, StatusCode> {
    let ttl = request.expires_in.unwrap_or(HTTP_TOKEN_TTL);
    issue(
        &host,
        &accounts,
        &caller,
        request,
        &resource(&host),
        Transport::Http,
        ttl,
    )
}

async fn issue_stdio(
    State(host): State<HostState>,
    Extension(accounts): Extension<Arc<Accounts>>,
    caller: Principal,
    Json(request): Json<GrantRequest>,
) -> Result<Response, StatusCode> {
    if request.expires_in.is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    issue(
        &host,
        &accounts,
        &caller,
        request,
        super::STDIO_AUDIENCE,
        Transport::Stdio,
        STDIO_TOKEN_TTL,
    )
}

fn issue(
    host: &HostState,
    accounts: &Accounts,
    caller: &Principal,
    request: GrantRequest,
    audience: &str,
    transport: Transport,
    ttl: u64,
) -> Result<Response, StatusCode> {
    let tools = request.tools;
    for entry in &tools {
        if crate::remote::connector_id(&entry.app) {
            continue;
        }
        let active = host
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.active_manifest(&entry.app).ok());
        if active.is_none_or(|(_, manifest)| manifest::tool(&manifest, &entry.tool).is_none()) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let revisions = host
        .remote
        .grant_revisions(&tools)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let launch = (transport == Transport::Stdio)
        .then(|| super::stdio::client_launch(host.profile_dir()))
        .flatten();
    let grant = if request.workspace {
        let permissions = request.permissions;
        if !tools.is_empty() || permissions.read || permissions.schedule || permissions.subscribe {
            return Err(StatusCode::BAD_REQUEST);
        }
        accounts.issue_workspace(caller, audience, transport, Duration::from_secs(ttl))
    } else {
        accounts.issue_agent_grant(
            caller,
            audience,
            transport,
            GrantScope {
                app_tools: &[],
                tools: &tools,
                connector_revisions: &revisions,
                permissions: request.permissions,
            },
            Duration::from_secs(ttl),
        )
    }
    .map_err(error_status)?;
    let mut credentials = json!({"id": grant.id, "token": grant.token(), "expires_in": ttl});
    if let Some(launch) = launch {
        credentials["launch"] = launch;
    }
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(credentials),
    )
        .into_response())
}
