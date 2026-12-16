//! Stateless embedded Runtap execution plane & vault (`RUNTAP_MODE=embedded`).
//!
//! Zero databases and zero persistent volumes:
//! - External provider credentials are sealed with Runtap's `vault.key` into opaque `rtv1:...`
//!   blobs stored by the host control plane (e.g. Derive v2's Postgres/PGlite).
//! - Catalog and custom apps are built and cached in RAM / ephemeral `/tmp` on demand.
//! - Every `/mcp` request carries the host-verified context + opaque sealed credential blob;
//!   Runtap verifies AEAD AAD `(owner, app, slot, generation)`, injects credentials strictly
//!   inside the Rust HTTP broker, runs the `workerd` isolate, scans responses for leaked secrets,
//!   and drops the plaintext secret from memory.

mod oauth;
mod vault;

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    net::{SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path as AxumPath, Request},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::RwLock;
use url::Url;
use zeroize::Zeroizing;

use self::vault::Vault;
use super::{Result, one_header};
use crate::{
    access::{
        auth_placement::{AuthPlacement, apply_auth},
        web::encode_secret,
    },
    apps::{
        SourceFile,
        runtime::{provider_header, provider_reply},
        source_digest, valid_app_id,
    },
    catalog,
    mcp::{media::tool_result_with_schema, native::normalize_mcp_schema_object},
    net::PublicHttp,
    runner::{
        AccountSlot, Caller, Capabilities, CapabilityRequest, CapabilityResult, Destination,
        FetchBody, FetchOptions, Invocation, Manifest, Runner, RunnerError, ToolDefinition,
        WorkerdBuild,
    },
};

const MAX_MCP_BODY: usize = 4 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 2048;

struct CompiledApp {
    id: String,
    name: String,
    digest: String,
    executable: Arc<WorkerdBuild>,
}

struct CachedValue {
    value: Value,
    fresh_until: Instant,
    stale_until: Instant,
}

type CatalogCache = HashMap<(String, Option<String>), Arc<CompiledApp>>;

pub(super) struct EmbeddedRuntime {
    vault: Vault,
    runner: Runner,
    http: PublicHttp,
    internal_secret: Zeroizing<String>,
    catalog_apps: RwLock<CatalogCache>,
    custom_apps: RwLock<HashMap<String, Arc<CompiledApp>>>,
    ephemeral_cache: Mutex<HashMap<(String, String, String), CachedValue>>,
    _scratch: tempfile::TempDir,
}

#[derive(Clone)]
struct Embedded(Arc<EmbeddedRuntime>);

#[derive(Clone)]
struct McpContext {
    owner: String,
    trace_id: String,
    pinned_digest: Option<String>,
    cache_partition: String,
    app: String,
    origin: Option<String>,
    slot: Option<String>,
    generation: u32,
    credential: Option<String>,
    refreshed_credential: Arc<Mutex<Option<String>>>,
}

fn load_internal_secret() -> Result<Zeroizing<String>> {
    let raw = if let Ok(inline) = std::env::var("RUNTAP_EMBEDDED_SECRET") {
        inline
    } else if let Some(path) = std::env::var_os("RUNTAP_EMBEDDED_SECRET_FILE") {
        fs::read_to_string(path)?
    } else {
        return Err(
            "Embedded mode requires RUNTAP_EMBEDDED_SECRET or RUNTAP_EMBEDDED_SECRET_FILE.".into(),
        );
    };
    let trimmed = raw.trim().to_owned();
    if trimmed.len() < 32 {
        return Err("Embedded control secret must be at least 32 characters.".into());
    }
    Ok(Zeroizing::new(trimmed))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn require_internal(
    headers: &HeaderMap,
    state: &EmbeddedRuntime,
) -> std::result::Result<(), Response> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let Some(provided) = one_header(headers, HeaderName::from_static("x-runtap-internal")) else {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    };
    if !constant_time_eq(provided, state.internal_secret.as_str()) {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    Ok(())
}

pub(super) async fn serve(bind: SocketAddrV4, http: PublicHttp) -> Result<()> {
    if !bind.ip().is_loopback() {
        return Err("Embedded mode must bind to loopback only.".into());
    }
    let internal_secret = load_internal_secret()?;
    let vault = Vault::open_from_env()?;
    let scratch = tempfile::tempdir()?;
    let assets = std::env::var_os("RUNTAP_RUNNER_ASSETS")
        .map(PathBuf::from)
        .ok_or("Embedded mode requires RUNTAP_RUNNER_ASSETS.")?;
    let runner = Runner::open(&assets, scratch.path())?;

    let state = Embedded(Arc::new(EmbeddedRuntime {
        vault,
        runner,
        http,
        internal_secret,
        catalog_apps: RwLock::new(HashMap::new()),
        custom_apps: RwLock::new(HashMap::new()),
        ephemeral_cache: Mutex::new(HashMap::new()),
        _scratch: scratch,
    }));

    let router = embedded_router(state);
    let listener = tokio::net::TcpListener::bind(SocketAddr::V4(bind)).await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

fn embedded_router(state: Embedded) -> Router {
    let mcp_state = state.clone();
    let mut config = StreamableHttpServerConfig::default();
    config.json_response = true;
    config.legacy_session_mode = false;
    let mcp_service = StreamableHttpService::new(
        move || Ok(mcp_state.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    let mcp_route = Router::new()
        .route_service("/mcp", mcp_service)
        .layer(middleware::from_fn_with_state(state.clone(), authorize_mcp))
        .layer(DefaultBodyLimit::max(MAX_MCP_BODY));

    let control_routes = Router::new()
        .route("/internal/catalog", get(list_catalog))
        .route("/internal/apps/{id}/prepare", post(prepare_catalog_app))
        .route("/internal/apps/{id}/source", post(prepare_source_app))
        .route("/internal/seal", post(seal_credential))
        .route("/internal/rewrap", post(rewrap_credential))
        .route("/internal/oauth/start", post(oauth_start))
        .route("/internal/oauth/refresh", post(oauth_refresh))
        .route("/internal/oauth/exchange", post(oauth_exchange))
        .layer(DefaultBodyLimit::max(MAX_MCP_BODY));

    Router::new()
        .route("/ready", get(|| async { StatusCode::NO_CONTENT }))
        .merge(control_routes)
        .merge(mcp_route)
        .layer(Extension(state))
}

#[derive(Serialize)]
struct SlotSummary {
    scope: crate::runner::AccountScope,
    scopes: Vec<String>,
    name: String,
    origin: String,
    guide: Option<String>,
    has_oauth: bool,
    fields: Option<BTreeMap<String, crate::access::auth_placement::AccountField>>,
    authorization: Option<String>,
    health: bool,
}

#[derive(Serialize)]
struct ToolSummary {
    explicit_network: bool,
    public_origins: Vec<String>,
    approval: Option<bool>,
    approval_policy: Option<crate::runner::ApprovalPolicy>,
    name: String,
    description: Option<String>,
    read_only: bool,
    destructive: bool,
    input: Value,
    output: Option<Value>,
    accounts: Vec<String>,
}

#[derive(Serialize)]
struct AppSummary {
    protocol_version: u8,
    normalized_origin: Option<String>,
    id: String,
    name: String,
    digest: String,
    slots: Vec<SlotSummary>,
    tools: Vec<ToolSummary>,
}

fn summarize_app(app: &CompiledApp, origin: Option<&str>) -> AppSummary {
    let manifest = app.executable.manifest();
    let slots = manifest
        .accounts
        .iter()
        .map(|(slot_name, decl)| SlotSummary {
            name: slot_name.clone(),
            scope: decl.scope,
            scopes: decl
                .oauth
                .as_ref()
                .map(|o| o.scopes.clone())
                .unwrap_or_default(),
            origin: decl.origin.clone(),
            guide: decl.guide.clone(),
            has_oauth: decl.oauth.is_some(),
            fields: decl.fields.clone(),
            authorization: decl.authorization.clone(),
            health: decl.health,
        })
        .collect();
    let tools = manifest
        .tools
        .iter()
        .map(|tool| ToolSummary {
            explicit_network: tool.network.is_some(),
            public_origins: tool.origins(manifest).to_vec(),
            approval: tool.approval,
            approval_policy: tool.approval_policy,
            name: tool.name.clone(),
            description: tool.description.clone(),
            read_only: tool.read_only,
            destructive: !tool.read_only && tool.approval == Some(true),
            input: tool.input.clone(),
            output: tool.output.clone(),
            accounts: tool.required_accounts().to_vec(),
        })
        .collect();
    AppSummary {
        protocol_version: 2,
        normalized_origin: normalize_origin(origin).ok().flatten(),
        id: app.id.clone(),
        name: app.name.clone(),
        digest: app.digest.clone(),
        slots,
        tools,
    }
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(
            json!({ "error": message, "phase": "control", "code": match status.as_u16() {
            401 => "auth_expired", 403 => "capability_refused", 429 => "throttled",
            409 => "changed", 400 | 422 => "bad_input", _ => "upstream_failed"
        } }),
        ),
    )
        .into_response()
}

fn valid_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner.len() <= 128
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
}

fn normalize_origin(origin: Option<&str>) -> std::result::Result<Option<String>, String> {
    let Some(raw) = origin.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = Url::parse(raw).map_err(|_| "Enter a valid HTTPS origin.".to_owned())?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Custom origin must be a plain HTTPS URL without credentials.".to_owned());
    }
    Ok(Some(parsed.origin().ascii_serialization()))
}

fn rewrite_origin(files: Vec<SourceFile>, origin: &str) -> Vec<SourceFile> {
    files
        .into_iter()
        .map(|mut file| {
            if (file.path.ends_with(".ts")
                || file.path.ends_with(".js")
                || file.path.ends_with(".mjs"))
                && let Ok(text) = String::from_utf8(file.bytes.clone())
                && text.contains("__RUNTAP_ORIGIN__")
            {
                file.bytes = text.replace("__RUNTAP_ORIGIN__", origin).into_bytes();
            }
            file
        })
        .collect()
}

async fn compile_files(
    state: &EmbeddedRuntime,
    id: &str,
    files: &[SourceFile],
) -> std::result::Result<Arc<CompiledApp>, String> {
    let digest = source_digest(files, None).map_err(|e| e.to_string())?;
    let built = state
        .runner
        .build(files)
        .await
        .map_err(|e| format!("Build failed: {e}"))?;
    let name = built.manifest.name.clone().unwrap_or_else(|| id.to_owned());
    let executable = WorkerdBuild::from_built(built.artifact, built.manifest);
    Ok(Arc::new(CompiledApp {
        id: id.to_owned(),
        name,
        digest,
        executable: Arc::new(executable),
    }))
}

async fn ensure_app(
    state: &EmbeddedRuntime,
    id: &str,
    origin: Option<&str>,
) -> std::result::Result<Arc<CompiledApp>, (StatusCode, String)> {
    if !valid_app_id(id) {
        return Err((StatusCode::BAD_REQUEST, "Invalid app ID.".to_owned()));
    }
    if origin.is_none()
        && let Some(custom) = state.custom_apps.read().await.get(id).cloned()
    {
        return Ok(custom);
    }
    let normalized = normalize_origin(origin).map_err(|m| (StatusCode::BAD_REQUEST, m))?;
    let key = (id.to_owned(), normalized.clone());
    if let Some(hit) = state.catalog_apps.read().await.get(&key).cloned() {
        return Ok(hit);
    }
    let catalog_dir = catalog::load_local().map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Catalog unavailable: {e}"),
        )
    })?;
    let mut files = catalog::load_source(&catalog_dir, id)
        .map_err(|e| (StatusCode::NOT_FOUND, format!("Catalog app not found: {e}")))?;
    if let Some(custom_origin) = normalized.as_deref() {
        files = rewrite_origin(files, custom_origin);
    }
    let compiled = compile_files(state, id, &files)
        .await
        .map_err(|m| (StatusCode::UNPROCESSABLE_ENTITY, m))?;
    state
        .catalog_apps
        .write()
        .await
        .insert(key, compiled.clone());
    Ok(compiled)
}

async fn list_catalog(Extension(state): Extension<Embedded>, headers: HeaderMap) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    let Ok(loaded) = catalog::load_local() else {
        return Json(json!({ "catalog": [] })).into_response();
    };
    let entries: Vec<Value> = loaded
        .entries()
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "name": entry.title,
                "summary": entry.description,
                "category": entry.category.as_deref().unwrap_or("general"),
                "configurable_origin": entry.configuration.is_some(),
            })
        })
        .collect();
    Json(json!({ "catalog": entries })).into_response()
}

#[derive(Deserialize, Default)]
struct PrepareRequest {
    origin: Option<String>,
}

async fn prepare_catalog_app(
    Extension(state): Extension<Embedded>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Option<Json<PrepareRequest>>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    let origin = body.and_then(|Json(req)| req.origin);
    match ensure_app(&state.0, &id, origin.as_deref()).await {
        Ok(compiled) => Json(summarize_app(&compiled, origin.as_deref())).into_response(),
        Err((status, msg)) => json_error(status, &msg),
    }
}

#[derive(Deserialize)]
struct SourceRequest {
    files: Vec<SourceFile>,
}

async fn prepare_source_app(
    Extension(state): Extension<Embedded>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(req): Json<SourceRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if !valid_app_id(&id) {
        return json_error(StatusCode::BAD_REQUEST, "Invalid app ID.");
    }
    match compile_files(&state.0, &id, &req.files).await {
        Ok(compiled) => {
            state
                .0
                .custom_apps
                .write()
                .await
                .insert(id, compiled.clone());
            Json(summarize_app(&compiled, None)).into_response()
        }
        Err(msg) => json_error(StatusCode::UNPROCESSABLE_ENTITY, &msg),
    }
}

#[derive(Deserialize)]
struct SealRequest {
    owner: String,
    app: String,
    origin: Option<String>,
    slot: Option<String>,
    generation: u32,
    token: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    #[serde(default)]
    verify: bool,
}

fn tool_permitted_by_slot(tool: &ToolDefinition, slot: Option<&str>) -> bool {
    let required = tool.required_accounts();
    match slot {
        Some(slot_name) => required.is_empty() || required.iter().all(|s| s == slot_name),
        None => required.is_empty(),
    }
}

async fn seal_credential(
    Extension(state): Extension<Embedded>,
    headers: HeaderMap,
    Json(input): Json<SealRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if !valid_owner(&input.owner) || input.generation == 0 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Invalid binding owner or generation.",
        );
    }
    let compiled = match ensure_app(&state.0, &input.app, input.origin.as_deref()).await {
        Ok(app) => app,
        Err((status, msg)) => return json_error(status, &msg),
    };
    let manifest = compiled.executable.manifest();

    let (slot_decl, secret): (Option<&AccountSlot>, Option<Zeroizing<Vec<u8>>>) =
        match input.slot.as_deref() {
            Some(slot_name) => {
                let Some(decl) = manifest.accounts.get(slot_name) else {
                    return json_error(StatusCode::BAD_REQUEST, "Unknown account slot for app.");
                };
                let path_token = decl
                    .authorization
                    .as_deref()
                    .is_some_and(|a| a.starts_with("path:"));
                let path_field = match &decl.placement {
                    Some(AuthPlacement::Path { field, .. }) => Some(field.as_str()),
                    _ => None,
                };
                match encode_secret(
                    input.token,
                    input.fields,
                    decl.fields.as_ref(),
                    path_token,
                    path_field,
                ) {
                    Ok(bytes) => (Some(decl), Some(bytes)),
                    Err(err) => return json_error(err.0, err.1),
                }
            }
            None => {
                if input.token.is_some() || input.fields.is_some() {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        "Select an account slot when providing credentials.",
                    );
                }
                (None, None)
            }
        };

    if input.verify
        && let (Some(slot_name), Some(decl), Some(secret_bytes)) =
            (input.slot.as_deref(), slot_decl, secret.as_deref())
        && decl.health
    {
        let caps = Arc::new(HealthCapabilities {
            http: state.0.http.clone(),
            slot_name: slot_name.to_owned(),
            slot: decl.clone(),
            raw_secret: Zeroizing::new(secret_bytes.to_vec()),
        });
        let account_arg = decl.many.then_some("embedded-verify");
        let check = async {
            let admission = state.0.runner.admit().await?;
            admission
                .execute(
                    &compiled.executable,
                    Invocation::AccountHealth(slot_name, account_arg),
                    Some((
                        Caller::User {
                            id: input.owner.clone(),
                        },
                        caps,
                    )),
                    None,
                )
                .await
        }
        .await;
        if check.is_err() {
            return json_error(
                StatusCode::BAD_GATEWAY,
                "Account health check failed. Check your credentials and try again.",
            );
        }
    }

    let sealed = match (input.slot.as_deref(), secret.as_deref()) {
        (Some(slot_name), Some(bytes)) => match state.0.vault.seal(
            &input.owner,
            &input.app,
            slot_name,
            input.generation,
            bytes.as_slice(),
        ) {
            Ok(blob) => blob,
            Err(status) => return status.into_response(),
        },
        _ => String::new(),
    };

    let tools: Vec<String> = manifest
        .tools
        .iter()
        .filter(|tool| tool_permitted_by_slot(tool, input.slot.as_deref()))
        .map(|tool| format!("{}.{}", input.app, tool.name))
        .collect();

    Json(json!({
        "app": input.app,
        "slot": input.slot,
        "generation": input.generation,
        "sealed": sealed,
        "tools": tools,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RewrapRequest {
    owner: String,
    app: String,
    slot: String,
    generation: u32,
    credential: String,
}

async fn rewrap_credential(
    Extension(state): Extension<Embedded>,
    headers: HeaderMap,
    Json(input): Json<RewrapRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if !valid_owner(&input.owner)
        || !valid_app_id(&input.app)
        || input.slot.is_empty()
        || input.generation == 0
    {
        return json_error(StatusCode::BAD_REQUEST, "Invalid rewrap parameters.");
    }
    match state.0.vault.rewrap(
        &input.credential,
        &input.owner,
        &input.app,
        &input.slot,
        input.generation,
    ) {
        Ok((sealed, rotated)) => {
            Json(json!({ "sealed": sealed, "rotated": rotated })).into_response()
        }
        Err(status) => json_error(status, "Could not open sealed credential for rewrap."),
    }
}

#[derive(Deserialize)]
struct OAuthStartRequest {
    app: String,
    origin: Option<String>,
    slot: String,
    redirect_uri: String,
    client_id: String,
    client_secret: Option<String>,
    state: String,
}

async fn oauth_start(
    Extension(state): Extension<Embedded>,
    headers: HeaderMap,
    Json(input): Json<OAuthStartRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if input.state.len() < 16 || input.client_id.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Invalid OAuth state or client_id.");
    }
    let compiled = match ensure_app(&state.0, &input.app, input.origin.as_deref()).await {
        Ok(app) => app,
        Err((status, msg)) => return json_error(status, &msg),
    };
    let Some(decl) = compiled.executable.manifest().accounts.get(&input.slot) else {
        return json_error(StatusCode::BAD_REQUEST, "Unknown account slot for app.");
    };
    let Some(oauth_cfg) = decl.oauth.as_ref() else {
        return json_error(StatusCode::BAD_REQUEST, "Account slot does not use OAuth.");
    };
    match oauth::start_flow(
        &state.0.vault,
        &state.0.http,
        oauth::StartParams {
            app: &input.app,
            slot: &input.slot,
            oauth: oauth_cfg,
            redirect_uri: &input.redirect_uri,
            client_id: &input.client_id,
            client_secret: input.client_secret,
            state: &input.state,
        },
    )
    .await
    {
        Ok((authorize_url, verifier_sealed)) => Json(json!({
            "authorize_url": authorize_url,
            "verifier_sealed": verifier_sealed,
        }))
        .into_response(),
        Err((status, msg)) => json_error(status, &msg),
    }
}

#[derive(Deserialize)]
struct OAuthExchangeRequest {
    owner: String,
    app: String,
    origin: Option<String>,
    slot: String,
    generation: u32,
    code: String,
    state: String,
    verifier_sealed: String,
}

async fn oauth_exchange(
    Extension(state): Extension<Embedded>,
    headers: HeaderMap,
    Json(input): Json<OAuthExchangeRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if !valid_owner(&input.owner)
        || input.generation == 0
        || input.code.trim().is_empty()
        || input.state.len() < 16
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Invalid OAuth exchange parameters.",
        );
    }
    let compiled = match ensure_app(&state.0, &input.app, input.origin.as_deref()).await {
        Ok(app) => app,
        Err((status, msg)) => return json_error(status, &msg),
    };
    let manifest = compiled.executable.manifest();
    let Some(decl) = manifest.accounts.get(&input.slot) else {
        return json_error(StatusCode::BAD_REQUEST, "Unknown account slot for app.");
    };
    let Some(oauth_cfg) = decl.oauth.as_ref() else {
        return json_error(StatusCode::BAD_REQUEST, "Account slot does not use OAuth.");
    };
    let (sealed, expires_at, refreshable) = match oauth::exchange_code(
        &state.0.vault,
        &state.0.http,
        oauth::ExchangeParams {
            owner: &input.owner,
            app: &input.app,
            slot: &input.slot,
            generation: input.generation,
            oauth: oauth_cfg,
            code: &input.code,
            state: &input.state,
            verifier_sealed: &input.verifier_sealed,
        },
    )
    .await
    {
        Ok(blob) => blob,
        Err((status, msg)) => return json_error(status, &msg),
    };
    let tools: Vec<String> = manifest
        .tools
        .iter()
        .filter(|tool| tool_permitted_by_slot(tool, Some(input.slot.as_str())))
        .map(|tool| format!("{}.{}", input.app, tool.name))
        .collect();
    Json(json!({
        "app": input.app,
        "slot": input.slot,
        "generation": input.generation,
        "sealed": sealed, "expires_at": expires_at, "refreshable": refreshable,
        "tools": tools,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RefreshRequest {
    owner: String,
    app: String,
    slot: String,
    origin: Option<String>,
    digest: String,
    generation: u32,
    credential: String,
}

// Only the host holding the binding lease may rotate an OAuth grant.
async fn oauth_refresh(
    Extension(state): Extension<Embedded>,
    headers: HeaderMap,
    Json(i): Json<RefreshRequest>,
) -> Response {
    if let Err(reply) = require_internal(&headers, &state.0) {
        return reply;
    }
    if !valid_owner(&i.owner) || i.generation == 0 || i.credential.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Invalid OAuth refresh parameters.");
    }
    let compiled = match ensure_app(&state.0, &i.app, i.origin.as_deref()).await {
        Ok(a) if a.digest == i.digest => a,
        _ => return json_error(StatusCode::CONFLICT, "Review this installation."),
    };
    let manifest = compiled.executable.manifest();
    let Some(config) = manifest
        .accounts
        .get(&i.slot)
        .and_then(|slot| slot.oauth.as_ref())
    else {
        return json_error(StatusCode::BAD_REQUEST, "Choose an OAuth account.");
    };
    let open = |blob: &str| {
        state
            .0
            .vault
            .open(blob, &i.owner, &i.app, &i.slot, i.generation)
    };
    let Ok(raw) = open(&i.credential) else {
        return json_error(StatusCode::UNAUTHORIZED, "Reconnect this account.");
    };
    let params = oauth::ResolveParams {
        owner: &i.owner,
        app: &i.app,
        slot: &i.slot,
        generation: i.generation,
        oauth: Some(config),
    };
    let sealed = match oauth::resolve(&state.0.vault, &state.0.http, params, raw, true).await {
        Ok((_, Some(blob))) => blob,
        Ok((_, None)) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Expected a refreshable OAuth account.",
            );
        }
        Err(status) => return json_error(status, "Could not refresh this account."),
    };
    let Some((expires_at, refreshable)) = open(&sealed).ok().and_then(|r| oauth::lifetime(&r))
    else {
        return json_error(StatusCode::BAD_REQUEST, "Expected an OAuth account.");
    };
    Json(json!({"sealed":sealed,"expires_at":expires_at,"refreshable":refreshable})).into_response()
}

fn valid_trace_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

async fn authorize_mcp(
    axum::extract::State(state): axum::extract::State<Embedded>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(auth) = one_header(request.headers(), header::AUTHORIZATION) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(token) = auth.strip_prefix("Bearer ") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !constant_time_eq(token, state.0.internal_secret.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let Some(owner) = one_header(request.headers(), HeaderName::from_static("x-derive-owner"))
        .filter(|v| valid_owner(v))
        .map(str::to_owned)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(trace_id) = one_header(
        request.headers(),
        HeaderName::from_static("x-derive-request-id"),
    )
    .filter(|v| valid_trace_id(v))
    .map(str::to_owned) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(app) = one_header(request.headers(), HeaderName::from_static("x-runtap-app"))
        .filter(|v| valid_app_id(v))
        .map(str::to_owned)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(generation) = one_header(
        request.headers(),
        HeaderName::from_static("x-runtap-generation"),
    )
    .and_then(|v| v.parse::<u32>().ok())
    .filter(|&g| g > 0) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let slot = one_header(request.headers(), HeaderName::from_static("x-runtap-slot"))
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let origin = one_header(
        request.headers(),
        HeaderName::from_static("x-runtap-origin"),
    )
    .filter(|v| !v.is_empty())
    .map(str::to_owned);
    let credential = one_header(
        request.headers(),
        HeaderName::from_static("x-runtap-credential"),
    )
    .filter(|v| !v.is_empty())
    .map(str::to_owned);

    let pinned_digest = one_header(
        request.headers(),
        HeaderName::from_static("x-runtap-digest"),
    )
    .map(str::to_owned);
    let tenant = one_header(
        request.headers(),
        HeaderName::from_static("x-runtap-tenant"),
    )
    .filter(|t| valid_owner(t));
    if pinned_digest.is_some() && tenant.is_none() {
        return json_error(StatusCode::BAD_REQUEST, "Missing tenant.");
    }
    let digest = if let Some(expected) = pinned_digest.as_deref() {
        match ensure_app(&state.0, &app, origin.as_deref()).await {
            Ok(a) if a.digest == expected => a.digest.clone(),
            _ => return json_error(StatusCode::CONFLICT, "Review this installation."),
        }
    } else {
        String::new()
    };
    let cache_partition = json!([
        tenant.unwrap_or(&owner),
        owner,
        slot,
        generation,
        origin,
        digest
    ])
    .to_string();
    // Fail closed immediately if a credentialed slot has a missing or tampered sealed blob.
    if let Some(slot_name) = slot.as_deref() {
        let Some(blob) = credential.as_deref() else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if state
            .0
            .vault
            .open(blob, &owner, &app, slot_name, generation)
            .is_err()
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }

    let refreshed_credential = Arc::new(Mutex::new(None));
    request.extensions_mut().insert(McpContext {
        pinned_digest,
        cache_partition,
        owner,
        trace_id,
        app,
        origin,
        slot,
        generation,
        credential,
        refreshed_credential: refreshed_credential.clone(),
    });
    let mut response = next.run(request).await;
    if let Ok(guard) = refreshed_credential.lock()
        && let Some(refreshed) = guard.as_deref()
        && let Ok(val) = HeaderValue::from_str(refreshed)
    {
        response.headers_mut().insert(
            HeaderName::from_static("x-runtap-refreshed-credential"),
            val,
        );
    }
    response
}

fn refused() -> ErrorData {
    ErrorData::internal_error(
        "The embedded tool call could not be completed.",
        Some(json!({"code":"capability_refused","phase":"execution"})),
    )
}

fn extract_mcp_context(
    context: &RequestContext<RoleServer>,
) -> std::result::Result<McpContext, ErrorData> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<McpContext>())
        .cloned()
        .ok_or_else(refused)
}

impl ServerHandler for Embedded {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("runtap-embedded", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let ext = extract_mcp_context(&context)?;
        let compiled = ensure_app(&self.0, &ext.app, ext.origin.as_deref())
            .await
            .map_err(|_| refused())?;
        if ext
            .pinned_digest
            .as_ref()
            .is_some_and(|d| d != &compiled.digest)
        {
            return Err(refused());
        }
        let manifest = compiled.executable.manifest();
        let tools: Vec<Tool> = manifest
            .tools
            .iter()
            .filter(|tool| tool_permitted_by_slot(tool, ext.slot.as_deref()))
            .map(|tool| {
                let mut schema = tool.input.as_object().cloned().unwrap_or_default();
                normalize_mcp_schema_object(&mut schema);
                let mut mcp_tool = Tool::new(
                    format!("{}.{}", ext.app, tool.name),
                    tool.description.clone().unwrap_or_default(),
                    Arc::new(schema),
                )
                .with_annotations(
                    ToolAnnotations::new()
                        .read_only(tool.read_only)
                        .destructive(!tool.read_only && tool.approval == Some(true))
                        .open_world(true),
                );
                if let Some(output) = tool.output.as_ref().and_then(Value::as_object) {
                    let mut out = output.clone();
                    normalize_mcp_schema_object(&mut out);
                    mcp_tool.output_schema = Some(Arc::new(out));
                }
                mcp_tool
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let ext = extract_mcp_context(&context)?;
        let Some((app_name, tool_name)) = request.name.split_once('.') else {
            return Err(refused());
        };
        if app_name != ext.app {
            return Err(refused());
        }
        let compiled = ensure_app(&self.0, &ext.app, ext.origin.as_deref())
            .await
            .map_err(|_| refused())?;
        let manifest = compiled.executable.manifest();
        if ext
            .pinned_digest
            .as_ref()
            .is_some_and(|d| d != &compiled.digest)
        {
            return Err(refused());
        }
        let Some(tool_index) = manifest.tools.iter().position(|t| t.name == tool_name) else {
            return Err(refused());
        };
        let tool_def = &manifest.tools[tool_index];
        if !tool_permitted_by_slot(tool_def, ext.slot.as_deref()) {
            return Err(refused());
        }

        let args = Value::Object(request.arguments.unwrap_or_default());
        let validator = jsonschema::validator_for(&tool_def.input).map_err(|_| refused())?;
        if !validator.is_valid(&args) {
            return Err(ErrorData::invalid_params(
                "Tool arguments do not match schema.",
                None,
            ));
        }

        let has_output_schema = tool_def.output.is_some();
        let started = Instant::now();
        let caps = Arc::new(EmbeddedCapabilities {
            runtime: self.0.clone(),
            ctx: ext.clone(),
            manifest: manifest.clone(),
            tool: tool_def.clone(),
            provider_status: Mutex::new(None),
        });
        let caller = Caller::User {
            id: ext.owner.clone(),
        };
        let reply = async {
            let admission = self.0.runner.admit().await?;
            admission
                .execute(
                    &compiled.executable,
                    Invocation::Tool(tool_index, args),
                    Some((caller, caps.clone())),
                    None,
                )
                .await
        }
        .await;

        eprintln!(
            "request={} tool={} ms={} ok={}",
            ext.trace_id,
            request.name,
            started.elapsed().as_millis(),
            reply.is_ok()
        );
        // The isolate can turn a failed fetch into a generic tool error. Preserve
        // the provider's retry or reconnect signal without returning its body.
        let value = reply.map_err(|err| {
            let provider = caps.provider_status.lock().ok().and_then(|guard| *guard);
            match err {
                RunnerError::Deadline => {
                    let code = if tool_def.read_only {
                        "upstream_failed"
                    } else {
                        "outcome_unknown"
                    };
                    ErrorData::internal_error(
                        "Tool execution exceeded its time limit.",
                        Some(json!({"code":code,"phase":"execution"})),
                    )
                }
                RunnerError::Busy => ErrorData::internal_error(
                    "Runner is busy. Retry shortly.",
                    Some(json!({"phase":"before_send","code":"throttled","retry_after_secs":1})),
                ),
                RunnerError::Provider(status) if provider.is_none() => provider_error(status, None),
                _ => match provider {
                    Some((status, retry)) => provider_error(status, retry),
                    None => refused(),
                },
            }
        })?;
        Ok(tool_result_with_schema(value, has_output_schema).into())
    }
}

type ProviderFailure = Mutex<Option<(u16, Option<u64>)>>;

fn provider_error(status: u16, retry: Option<u64>) -> ErrorData {
    let code = match status {
        401 => "auth_expired",
        429 => "throttled",
        _ => "upstream_failed",
    };
    let mut detail = json!({"phase":"provider","code":code});
    if let Some(seconds) = retry.filter(|s| *s > 0 && status == 429) {
        detail["retry_after_secs"] = json!(seconds);
    }
    ErrorData::internal_error(format!("Provider returned HTTP {status}."), Some(detail))
}

async fn execute_fetch(
    http: &PublicHttp,
    url: &str,
    init: Option<FetchOptions>,
    slot_auth: Option<(&AccountSlot, &[u8])>,
    allowed_origin: &str,
    provider_status: Option<&ProviderFailure>,
) -> std::result::Result<Value, RunnerError> {
    let mut parsed_url = Url::parse(url).map_err(|_| RunnerError::CapabilityRefused)?;
    let approved = Url::parse(allowed_origin).map_err(|_| RunnerError::CapabilityRefused)?;
    if parsed_url.scheme() != "https" || parsed_url.origin().ascii_serialization() != allowed_origin
    {
        return Err(RunnerError::CapabilityRefused);
    }
    let method = match init.as_ref().and_then(|o| o.method.as_deref()) {
        None => Method::GET,
        Some(raw) => {
            Method::from_bytes(raw.as_bytes()).map_err(|_| RunnerError::CapabilityRefused)?
        }
    };
    let mut headers = HeaderMap::new();
    let mut content_type_set = false;
    if let Some(raw_headers) = init.as_ref().and_then(|o| o.headers.as_ref()) {
        for (name, value) in raw_headers {
            let lower = name.to_ascii_lowercase();
            if lower == "content-type" {
                content_type_set = true;
            } else if !provider_header(&lower) {
                return Err(RunnerError::CapabilityRefused);
            }
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| RunnerError::CapabilityRefused)?;
            let header_value =
                HeaderValue::from_str(value).map_err(|_| RunnerError::CapabilityRefused)?;
            headers.insert(header_name, header_value);
        }
    }
    let body = match init.and_then(|o| o.body) {
        None => Vec::new(),
        Some(FetchBody::Text(text)) => {
            if !content_type_set {
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
            }
            text.into_bytes()
        }
        Some(FetchBody::Base64(encoded)) => STANDARD
            .decode(encoded)
            .map_err(|_| RunnerError::CapabilityRefused)?,
    };
    let mut secrets: Vec<Vec<u8>> = Vec::new();
    if let Some((slot, raw_secret)) = slot_auth {
        secrets = apply_auth(
            &mut parsed_url,
            &mut headers,
            slot.authorization.as_deref(),
            slot.placement.as_ref(),
            slot.fields.as_ref(),
            raw_secret,
        )
        .map_err(|_| RunnerError::CapabilityRefused)?;
    }
    let reply = http
        .request(
            &approved,
            parsed_url,
            method,
            headers,
            body,
            16 * 1024 * 1024,
        )
        .await
        .map_err(|_| RunnerError::Provider(502))?;
    if let Some(state) = provider_status
        && let Ok(mut failure) = state.lock()
    {
        let number = |key: &str| reply.headers.get(key)?.to_str().ok()?.parse::<u64>().ok();
        let throttled = reply.status == StatusCode::TOO_MANY_REQUESTS
            || (reply.status == StatusCode::FORBIDDEN
                && number("x-ratelimit-remaining") == Some(0));
        *failure = if throttled {
            let retry = number("retry-after").or_else(|| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?;
                number("x-ratelimit-reset")?.checked_sub(now.as_secs())
            });
            Some((429, retry))
        } else if !reply.status.is_success() {
            Some((reply.status.as_u16(), None))
        } else {
            None
        };
    }
    provider_reply(reply, &secrets).map_err(|_| RunnerError::Provider(502))
}

struct HealthCapabilities {
    http: PublicHttp,
    slot_name: String,
    slot: AccountSlot,
    raw_secret: Zeroizing<Vec<u8>>,
}

impl Capabilities for HealthCapabilities {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            let CapabilityRequest::Fetch { via, url, init } = request else {
                return Err(RunnerError::CapabilityRefused);
            };
            let Destination::Account { slot, .. } = via else {
                return Err(RunnerError::CapabilityRefused);
            };
            if slot != self.slot_name {
                return Err(RunnerError::CapabilityRefused);
            }
            execute_fetch(
                &self.http,
                &url,
                init,
                Some((&self.slot, self.raw_secret.as_slice())),
                &self.slot.origin,
                None,
            )
            .await
        })
    }
}

struct EmbeddedCapabilities {
    runtime: Arc<EmbeddedRuntime>,
    ctx: McpContext,
    manifest: Arc<Manifest>,
    tool: ToolDefinition,
    provider_status: ProviderFailure,
}

// Reads may only perform safe HTTP operations. A POST requires a reviewed query
// protocol, even if the manifest describes the tool as read-only.
fn read_request(url: &str, init: Option<&FetchOptions>) -> bool {
    match init.and_then(|o| o.method.as_deref()).unwrap_or("GET") {
        "GET" | "HEAD" => return init.is_none_or(|o| o.body.is_none()),
        "POST" => {}
        _ => return false,
    }
    let Some(FetchBody::Text(body)) = init.and_then(|o| o.body.as_ref()) else {
        return false;
    };
    let Ok(endpoint) = Url::parse(url) else {
        return false;
    };
    if endpoint.query().is_some() || endpoint.fragment().is_some() {
        return false;
    }
    if endpoint.origin().ascii_serialization() == "https://api.notion.com" {
        let path = endpoint.path().split('/').collect::<Vec<_>>();
        return matches!(path.as_slice(), ["", "v1", "search"])
            || matches!(path.as_slice(), ["","v1","data_sources", id,"query"] if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    }
    if endpoint.as_str() != "https://api.linear.app/graphql" {
        return false;
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query {
        query: String,
        #[serde(rename = "variables")]
        _variables: Option<serde_json::Map<String, Value>>,
    }
    use graphql_parser::query::{Definition, OperationDefinition, parse_query};
    let Ok(input) = serde_json::from_str::<Query>(body) else {
        return false;
    };
    parse_query::<String>(&input.query).is_ok_and(|doc| {
        doc.definitions.iter().all(|d| {
            matches!(
                d,
                Definition::Fragment(_)
                    | Definition::Operation(
                        OperationDefinition::Query(_) | OperationDefinition::SelectionSet(_)
                    )
            )
        })
    })
}

impl Capabilities for EmbeddedCapabilities {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            if self.ctx.pinned_digest.is_some()
                && self.tool.read_only
                && let CapabilityRequest::Fetch { url, init, .. } = &request
                && !read_request(url, init.as_ref())
            {
                return Err(RunnerError::CapabilityRefused);
            }
            match request {
                CapabilityRequest::Fetch { via, url, init } => match via {
                    Destination::Public => {
                        let parsed =
                            Url::parse(&url).map_err(|_| RunnerError::CapabilityRefused)?;
                        let origin = parsed.origin().ascii_serialization();
                        let allowed = self
                            .tool
                            .origins(&self.manifest)
                            .iter()
                            .any(|o| o == &origin);
                        if !allowed {
                            return Err(RunnerError::CapabilityRefused);
                        }
                        execute_fetch(
                            &self.runtime.http,
                            &url,
                            init,
                            None,
                            &origin,
                            Some(&self.provider_status),
                        )
                        .await
                    }
                    Destination::Account { slot, .. } => {
                        if self.ctx.slot.as_deref() != Some(slot.as_str())
                            || !self.tool.permits_account(&slot)
                        {
                            return Err(RunnerError::CapabilityRefused);
                        }
                        let decl = self
                            .manifest
                            .accounts
                            .get(&slot)
                            .ok_or(RunnerError::CapabilityRefused)?;
                        let latest_blob = self
                            .ctx
                            .refreshed_credential
                            .lock()
                            .ok()
                            .and_then(|g| g.clone());
                        let blob = latest_blob
                            .as_deref()
                            .or(self.ctx.credential.as_deref())
                            .ok_or(RunnerError::CapabilityRefused)?;
                        let raw_secret = self
                            .runtime
                            .vault
                            .open(
                                blob,
                                &self.ctx.owner,
                                &self.ctx.app,
                                &slot,
                                self.ctx.generation,
                            )
                            .map_err(|_| RunnerError::CapabilityRefused)?;
                        let (active_secret, maybe_refreshed) = if self.ctx.pinned_digest.is_some() {
                            (
                                oauth::current(raw_secret)
                                    .map_err(|_| RunnerError::Provider(401))?,
                                None,
                            )
                        } else {
                            oauth::resolve_secret(
                                &self.runtime.vault,
                                &self.runtime.http,
                                oauth::ResolveParams {
                                    owner: &self.ctx.owner,
                                    app: &self.ctx.app,
                                    slot: &slot,
                                    generation: self.ctx.generation,
                                    oauth: decl.oauth.as_ref(),
                                },
                                raw_secret,
                            )
                            .await
                            .map_err(|_| RunnerError::CapabilityRefused)?
                        };
                        if let Some(resealed) = maybe_refreshed
                            && let Ok(mut guard) = self.ctx.refreshed_credential.lock()
                        {
                            *guard = Some(resealed);
                        }
                        execute_fetch(
                            &self.runtime.http,
                            &url,
                            init,
                            Some((decl, active_secret.as_slice())),
                            &decl.origin,
                            Some(&self.provider_status),
                        )
                        .await
                    }
                },
                CapabilityRequest::CacheGet { scope, key } => {
                    let ns = format!(
                        "{}:{}",
                        self.ctx.cache_partition,
                        ephemeral_scope(&scope, &self.ctx.owner)?
                    );
                    let mut cache = self
                        .runtime
                        .ephemeral_cache
                        .lock()
                        .map_err(|_| RunnerError::CapabilityRefused)?;
                    let now = Instant::now();
                    let full_key = (self.ctx.app.clone(), ns, key);
                    if let Some(entry) = cache.get(&full_key) {
                        if now <= entry.stale_until {
                            let state = if now <= entry.fresh_until {
                                "fresh"
                            } else {
                                "stale"
                            };
                            return Ok(json!({ "value": entry.value, "state": state }));
                        }
                        cache.remove(&full_key);
                    }
                    Ok(Value::Null)
                }
                CapabilityRequest::CacheSet {
                    scope,
                    key,
                    value,
                    fresh_ms,
                    stale_ms,
                } => {
                    let ns = format!(
                        "{}:{}",
                        self.ctx.cache_partition,
                        ephemeral_scope(&scope, &self.ctx.owner)?
                    );
                    let mut cache = self
                        .runtime
                        .ephemeral_cache
                        .lock()
                        .map_err(|_| RunnerError::CapabilityRefused)?;
                    let now = Instant::now();
                    if cache.len() >= MAX_CACHE_ENTRIES {
                        cache.retain(|_, v| now <= v.stale_until);
                        if cache.len() >= MAX_CACHE_ENTRIES {
                            cache.clear();
                        }
                    }
                    let fresh_until = now + std::time::Duration::from_millis(fresh_ms);
                    let stale_until = fresh_until + std::time::Duration::from_millis(stale_ms);
                    cache.insert(
                        (self.ctx.app.clone(), ns, key),
                        CachedValue {
                            value,
                            fresh_until,
                            stale_until,
                        },
                    );
                    Ok(Value::Null)
                }
                CapabilityRequest::CacheDelete { scope, key } => {
                    let ns = format!(
                        "{}:{}",
                        self.ctx.cache_partition,
                        ephemeral_scope(&scope, &self.ctx.owner)?
                    );
                    let mut cache = self
                        .runtime
                        .ephemeral_cache
                        .lock()
                        .map_err(|_| RunnerError::CapabilityRefused)?;
                    let removed = cache.remove(&(self.ctx.app.clone(), ns, key)).is_some();
                    Ok(json!({ "deleted": removed }))
                }
                _ => Err(RunnerError::CapabilityRefused),
            }
        })
    }
}

fn ephemeral_scope(scope: &str, owner: &str) -> std::result::Result<String, RunnerError> {
    if scope == "app" {
        return Ok("app".to_owned());
    }
    if scope.starts_with("account:") {
        return Ok(format!("owner:{owner}"));
    }
    Err(RunnerError::CapabilityRefused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_embedded_origin_and_identifiers() {
        assert_eq!(
            normalize_origin(Some("https://company.atlassian.net/wiki")).unwrap(),
            Some("https://company.atlassian.net".to_owned())
        );
        assert!(normalize_origin(Some("http://company.atlassian.net")).is_err());
        assert!(normalize_origin(Some("https://user:pass@company.atlassian.net")).is_err());
        assert_eq!(normalize_origin(Some("   ")).unwrap(), None);

        assert!(valid_owner("abc123_def-456:ws.1"));
        assert!(!valid_owner(""));
        assert!(!valid_owner("bad owner/path"));

        assert!(valid_trace_id("req-0194b3e2_abc.1"));
        assert!(!valid_trace_id(""));
        assert!(!valid_trace_id("bad trace\nheader"));
    }

    #[test]
    fn ephemeral_scope_isolates_owner_namespaces() {
        assert_eq!(ephemeral_scope("app", "owner-1").unwrap(), "app");
        assert_eq!(
            ephemeral_scope("account:slack", "owner-1").unwrap(),
            "owner:owner-1"
        );
        assert!(ephemeral_scope("global", "owner-1").is_err());
    }
}
