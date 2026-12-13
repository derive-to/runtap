pub(super) mod scope;

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Form, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State, rejection::FormRejection},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::{
    AccountError, Accounts, AgentPermissions, AppToolMode, AppToolScope, Principal, ToolAccess,
    account_policy::{ConnectionAccountsView, PersonalAccountPolicy},
    accounts::can_use,
    digest,
    grants::{OAuthTokens, RefreshOutcome},
    random_secret,
};
use crate::{service::HostState, service::api::ApiError};
use scope::{Events, Scope};

pub(crate) const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource/mcp";
pub(crate) const SCOPE: &str = "mcp";
const ISSUER_METADATA: &str = "/.well-known/oauth-authorization-server";
const AUTHORIZE: &str = "/oauth/authorize";
const TOKEN: &str = "/oauth/token";
const LOOPBACK_CALLBACK: &str = "http://127.0.0.1/callback";
const CONSENT_TTL: Duration = Duration::from_secs(5 * 60);
const CODE_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 128;
#[derive(Deserialize)]
pub struct ClientRegistration {
    pub name: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub tools: Vec<ToolAccess>,
    #[serde(default)]
    pub app_tools: Vec<AppToolScope>,
    #[serde(default)]
    pub permissions: AgentPermissions,
}

#[derive(Deserialize)]
struct Registration {
    #[serde(default)]
    workspace: bool,
    #[serde(flatten)]
    client: ClientRegistration,
}

struct Client {
    owner: String,
    name: String,
    redirect_uri: String,
    scope: Scope,
}

pub struct OAuth {
    accounts: Arc<Accounts>,
    state: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    consents: HashMap<[u8; 32], Timed<Authorization>>,
    codes: HashMap<[u8; 32], Timed<Authorization>>,
}

struct Timed<T> {
    deadline: Instant,
    value: T,
}

struct Authorization {
    subject: Principal,
    connector_revisions: Vec<(String, i64)>,
    request: AuthorizationRequest,
    account_snapshot: [u8; 32],
    scope_snapshot: [u8; 32],
}

#[derive(Deserialize)]
struct AuthorizationRequest {
    client_id: String,
    redirect_uri: String,
    resource: String,
    response_type: String,
    code_challenge_method: String,
    code_challenge: String,
    scope: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct Consent {
    request: String,
    decision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountPolicyUpdate {
    revision: String,
    policy: PersonalAccountPolicy,
}

#[derive(Deserialize)]
#[serde(tag = "grant_type", rename_all = "snake_case")]
enum TokenRequest {
    AuthorizationCode {
        client_id: String,
        redirect_uri: String,
        resource: String,
        code: String,
        code_verifier: String,
    },
    RefreshToken {
        client_id: String,
        resource: Option<String>,
        scope: Option<String>,
        refresh_token: String,
    },
}

#[derive(Debug)]
enum OAuthError {
    BadRequest,
    Grant,
    Target,
    Blocked,
    ConsentChanged,
    ScopeChanged,
    Busy,
    Store,
}

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::Grant => (StatusCode::BAD_REQUEST, "invalid_grant"),
            Self::Target => (StatusCode::BAD_REQUEST, "invalid_target"),
            Self::Blocked => (StatusCode::FORBIDDEN, "access_denied"),
            Self::ConsentChanged => (StatusCode::CONFLICT, "consent_changed"),
            Self::ScopeChanged => (StatusCode::CONFLICT, "scope_changed"),
            Self::Busy => (StatusCode::TOO_MANY_REQUESTS, "temporarily_unavailable"),
            Self::Store => (StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
        };
        (status, Json(json!({ "error": error }))).into_response()
    }
}

type FlowResult<T> = Result<T, OAuthError>;

impl OAuth {
    pub fn new(accounts: Arc<Accounts>) -> Arc<Self> {
        Arc::new(Self {
            accounts,
            state: Mutex::new(Pending::default()),
        })
    }

    pub fn routes(self: &Arc<Self>) -> Router<HostState> {
        Router::new()
            .route(ISSUER_METADATA, get(issuer_metadata))
            .route(RESOURCE_METADATA, get(resource_metadata))
            .route("/api/oauth/clients", get(clients).post(register))
            .route("/api/oauth/clients/{id}", delete(revoke_client))
            .route(
                "/api/oauth/clients/{id}/accounts",
                get(client_accounts)
                    .put(save_client_accounts)
                    .layer(DefaultBodyLimit::max(32 * 1024)),
            )
            .route(
                "/api/oauth/clients/{id}/scope",
                get(scope::get).put(scope::put),
            )
            .route(AUTHORIZE, get(authorize).post(consent))
            .route(TOKEN, post(token))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(Extension(self.clone()))
            .layer(middleware::from_fn(sensitive_headers))
    }

    pub fn register_client(
        &self,
        principal: &Principal,
        client: ClientRegistration,
    ) -> Result<String, AccountError> {
        self.register(principal, client, false)
    }

    pub(super) fn register(
        &self,
        principal: &Principal,
        mut client: ClientRegistration,
        workspace: bool,
    ) -> Result<String, AccountError> {
        let count = client.tools.len() + client.app_tools.len();
        let permissions = client.permissions;
        let valid_scope = if workspace {
            count == 0 && !permissions.schedule && !permissions.read && !permissions.subscribe
        } else {
            (1..=128).contains(&count)
        };
        if client.name.trim().is_empty()
            || client.name.len() > 100
            || !valid_redirect(&client.redirect_uri)
            || !valid_scope
        {
            return Err(AccountError::Invalid);
        }
        let mut db = self.accounts.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        client.tools.sort_unstable();
        client.tools.dedup();
        Scope::sort_app_tools(
            client.tools.iter().map(|tool| tool.app.as_str()),
            &mut client.app_tools,
        )?;
        for entry in &client.tools {
            if entry.app.is_empty()
                || entry.app.len() > 128
                || entry.tool.is_empty()
                || entry.tool.len() > 128
            {
                return Err(AccountError::Invalid);
            }
            if !can_use(&tx, &entry.app, principal.subject(), false)? {
                return Err(AccountError::Forbidden);
            }
        }
        for entry in &client.app_tools {
            if entry.app.is_empty() || entry.app.len() > 128 {
                return Err(AccountError::Invalid);
            }
            if !can_use(&tx, &entry.app, principal.subject(), false)? {
                return Err(AccountError::Forbidden);
            }
        }
        let id = random_secret().map_err(|_| AccountError::Store)?;
        let tools = serde_json::to_string(&client.tools).map_err(|_| AccountError::Store)?;
        tx.execute(
            "INSERT INTO oauth_clients(id,owner,name,redirect_uri,tools,schedule,read,subscribe,workspace) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id,
                principal.subject(),
                client.name,
                client.redirect_uri,
                tools, permissions.schedule, permissions.read, permissions.subscribe, workspace
            ],
        )?;
        if workspace {
            tx.execute("INSERT INTO oauth_account_policies VALUES (?1)", [&id])?;
        } else {
            scope::save_app_tools(&tx, &id, &client.app_tools)?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn client(&self, id: &str) -> FlowResult<Client> {
        if !secret_syntax(id) {
            return Err(OAuthError::BadRequest);
        }
        let db = self.accounts.db().map_err(|_| OAuthError::Store)?;
        let (owner, name, redirect_uri): (String, String, String) = db
            .query_row(
                "SELECT owner,name,redirect_uri FROM oauth_clients WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| OAuthError::Store)?
            .ok_or(OAuthError::BadRequest)?;
        let scope =
            Scope::read(&db, &Principal::new(owner.clone()), id).map_err(|_| OAuthError::Store)?;
        Ok(Client {
            owner,
            name,
            redirect_uri,
            scope,
        })
    }
}

fn valid_redirect(value: &str) -> bool {
    if matches!(value, LOOPBACK_CALLBACK | "http://localhost:36297/callback") {
        return true;
    }
    if value.len() > 512 || value.contains(['#', '\\']) {
        return false;
    }
    let Ok(uri) = value.parse::<Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    if uri.query().is_some()
        || authority.as_str().contains('@')
        || authority.port().is_some() && authority.port_u16().is_none()
        || uri.path().is_empty()
    {
        return false;
    }
    match uri.scheme_str() {
        Some("https") => {
            authority
                .host()
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok()
                || authority
                    .host()
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-.".contains(&byte))
        }
        Some("http") => {
            authority.port_u16().is_some()
                && authority
                    .host()
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

fn redirect_matches(registered: &str, requested: &str) -> bool {
    if registered != LOOPBACK_CALLBACK {
        return registered == requested;
    }
    requested
        .parse::<Uri>()
        .ok()
        .and_then(|uri| uri.port_u16())
        .is_some_and(|port| port != 0 && requested == format!("http://127.0.0.1:{port}/callback"))
}

fn secret_syntax(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_challenge(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn valid_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

fn reserve_pending(
    store: &mut HashMap<[u8; 32], Timed<Authorization>>,
    subject: &str,
) -> FlowResult<()> {
    let now = Instant::now();
    store.retain(|_, entry| entry.deadline > now);
    let subject_pending = store
        .values()
        .filter(|entry| entry.value.subject.subject() == subject)
        .count();
    if store.len() >= MAX_PENDING || subject_pending >= 8 {
        return Err(OAuthError::Busy);
    }
    Ok(())
}

fn insert_pending(
    store: &mut HashMap<[u8; 32], Timed<Authorization>>,
    ttl: Duration,
    value: Authorization,
) -> FlowResult<String> {
    reserve_pending(store, value.subject.subject())?;
    let secret = random_secret().map_err(|_| OAuthError::Store)?;
    store.insert(
        digest(secret.as_bytes()),
        Timed {
            deadline: Instant::now() + ttl,
            value,
        },
    );
    Ok(secret)
}

pub(crate) fn resource(host: &HostState) -> String {
    format!("{}/mcp", host.origin())
}

async fn issuer_metadata(State(host): State<HostState>) -> Json<Value> {
    Json(json!({
        "issuer": host.origin(),
        "authorization_endpoint": format!("{}{AUTHORIZE}", host.origin()),
        "token_endpoint": format!("{}{TOKEN}", host.origin()),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": [SCOPE]
    }))
}

async fn resource_metadata(State(host): State<HostState>) -> Json<Value> {
    Json(json!({
        "resource": resource(&host),
        "authorization_servers": [host.origin()],
        "bearer_methods_supported": ["header"],
        "scopes_supported": [SCOPE]
    }))
}

async fn register(
    Extension(oauth): Extension<Arc<OAuth>>,
    caller: Principal,
    Json(registration): Json<Registration>,
) -> FlowResult<(StatusCode, Json<Value>)> {
    let id = oauth
        .register(&caller, registration.client, registration.workspace)
        .map_err(|err| match err {
            AccountError::Invalid => OAuthError::BadRequest,
            AccountError::Forbidden => OAuthError::Blocked,
            _ => OAuthError::Store,
        })?;
    Ok((StatusCode::CREATED, Json(json!({"client_id": id}))))
}

async fn clients(
    Extension(oauth): Extension<Arc<OAuth>>,
    actor: Principal,
) -> FlowResult<Json<Vec<Value>>> {
    let db = oauth.accounts.db().map_err(|_| OAuthError::Store)?;
    let mut query = db
        .prepare(
            "SELECT id,name,redirect_uri,tools,workspace FROM oauth_clients WHERE owner=?1 ORDER BY name,id",
        )
        .map_err(|_| OAuthError::Store)?;
    let rows = query
        .query_map([actor.subject()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .map_err(|_| OAuthError::Store)?;
    let entries = rows
        .map(|row| {
            let (id, name, redirect, tools, workspace) = row.map_err(|_| OAuthError::Store)?;
            let tools: Value = serde_json::from_str(&tools).map_err(|_| OAuthError::Store)?;
            let app_tools = AppToolScope::client_scopes(&db, &id).map_err(|_| OAuthError::Store)?;
            let mut item = json!({"id":id,"name":name,"redirect_uri":redirect,"tools":tools,"app_tools":app_tools});
            if workspace {
                item["workspace"] = json!(true);
            }
            Ok(item)
        })
        .collect::<FlowResult<_>>()?;
    Ok(Json(entries))
}

async fn revoke_client(
    Extension(oauth): Extension<Arc<OAuth>>,
    actor: Principal,
    Path(id): Path<String>,
) -> FlowResult<StatusCode> {
    if !secret_syntax(&id) {
        return Err(OAuthError::BadRequest);
    }
    oauth
        .accounts
        .revoke_oauth_client(&actor, &id)
        .map_err(|error| match error {
            AccountError::Forbidden => OAuthError::Blocked,
            _ => OAuthError::Store,
        })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn client_accounts(
    Extension(oauth): Extension<Arc<OAuth>>,
    actor: Principal,
    Path(id): Path<String>,
) -> Result<Json<ConnectionAccountsView>, ApiError> {
    if !secret_syntax(&id) {
        return Err(account_settings_error(AccountError::Forbidden));
    }
    oauth
        .accounts
        .oauth_account_settings(&actor, &id)
        .map(Json)
        .map_err(account_settings_error)
}

async fn save_client_accounts(
    Extension(oauth): Extension<Arc<OAuth>>,
    actor: Principal,
    Path(id): Path<String>,
    Json(update): Json<AccountPolicyUpdate>,
) -> Result<Json<Value>, ApiError> {
    if !secret_syntax(&id) {
        return Err(account_settings_error(AccountError::Forbidden));
    }
    let revision = oauth
        .accounts
        .update_oauth_account_policy(&actor, &id, &update.revision, &update.policy)
        .map_err(account_settings_error)?;
    Ok(Json(json!({"revision":revision})))
}

fn account_settings_error(error: AccountError) -> ApiError {
    match error {
        AccountError::Forbidden => {
            ApiError(StatusCode::NOT_FOUND, "Connection settings not found.")
        }
        AccountError::Invalid => ApiError(
            StatusCode::BAD_REQUEST,
            "Choose accounts currently linked to this connection’s apps.",
        ),
        AccountError::PolicyChanged => ApiError(
            StatusCode::CONFLICT,
            "Personal account access changed. Reopen the editor to review it.",
        ),
        _ => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Connection settings are unavailable.",
        ),
    }
}

fn account_consent_error(error: AccountError) -> OAuthError {
    match error {
        AccountError::Forbidden => OAuthError::Blocked,
        _ => OAuthError::Store,
    }
}

async fn authorize(
    State(host): State<HostState>,
    Extension(oauth): Extension<Arc<OAuth>>,
    principal: Principal,
    Query(request): Query<AuthorizationRequest>,
) -> FlowResult<Response> {
    if request.resource != resource(&host) {
        return Err(OAuthError::Target);
    }
    if request.response_type != "code"
        || request.code_challenge_method != "S256"
        || !valid_challenge(&request.code_challenge)
        || request.scope.as_deref().is_some_and(|scope| scope != SCOPE)
        || request
            .state
            .as_ref()
            .is_some_and(|state| state.len() > 512)
    {
        return Err(OAuthError::BadRequest);
    }
    let mut client = oauth.client(&request.client_id)?;
    if client.owner != principal.subject()
        || !redirect_matches(&client.redirect_uri, &request.redirect_uri)
    {
        return Err(OAuthError::Blocked);
    }
    client.redirect_uri.clone_from(&request.redirect_uri);
    if !client.scope.workspace && client.scope.tools.is_empty() && client.scope.app_tools.is_empty()
    {
        return Err(OAuthError::Blocked);
    }
    let connector_revisions = host
        .remote
        .scope_revisions(&client.scope.tools, &client.scope.app_tools)
        .map_err(|_| OAuthError::Blocked)?;
    let account_settings = oauth
        .accounts
        .oauth_account_settings(&principal, &request.client_id)
        .map_err(account_consent_error)?;
    let account_summary = consent_account_summary(&account_settings);
    let account_snapshot = account_settings
        .consent_snapshot()
        .map_err(account_consent_error)?;
    let scope_snapshot = client.scope.fingerprint().map_err(|_| OAuthError::Store)?;
    let ticket = insert_pending(
        &mut oauth.state.lock().map_err(|_| OAuthError::Store)?.consents,
        CONSENT_TTL,
        Authorization {
            subject: principal,
            connector_revisions,
            request,
            account_snapshot,
            scope_snapshot,
        },
    )?;
    Ok((
        [(header::REFERRER_POLICY, "same-origin")],
        Html(consent_page(&client, &ticket, &account_summary)),
    )
        .into_response())
}

async fn consent(
    State(host): State<HostState>,
    Extension(oauth): Extension<Arc<OAuth>>,
    principal: Principal,
    headers: HeaderMap,
    Form(consent): Form<Consent>,
) -> FlowResult<Response> {
    if !secret_syntax(&consent.request) || !matches!(consent.decision.as_str(), "allow" | "deny") {
        return Err(OAuthError::BadRequest);
    }

    let ticket = digest(consent.request.as_bytes());
    if consent.decision == "allow" {
        let (client, account_snapshot, scope_snapshot) = {
            let pending = oauth.state.lock().map_err(|_| OAuthError::Store)?;
            let entry = pending_consent(&pending, &ticket, &principal)?;
            (
                entry.request.client_id.clone(),
                entry.account_snapshot,
                entry.scope_snapshot,
            )
        };
        let current = oauth
            .accounts
            .oauth_account_settings(&principal, &client)
            .map_err(account_consent_error)?;
        let current_scope = oauth
            .client(&client)?
            .scope
            .fingerprint()
            .map_err(|_| OAuthError::Store)?;
        let error = if current_scope != scope_snapshot {
            Some(OAuthError::ScopeChanged)
        } else if current.consent_snapshot().map_err(account_consent_error)? != account_snapshot {
            Some(OAuthError::ConsentChanged)
        } else {
            None
        };
        if let Some(error) = error {
            oauth
                .state
                .lock()
                .map_err(|_| OAuthError::Store)?
                .consents
                .remove(&ticket);
            return Err(error);
        }
    }
    let mut pending = oauth.state.lock().map_err(|_| OAuthError::Store)?;
    let approved = pending_consent(&pending, &ticket, &principal)?;
    let destination = approved.request.redirect_uri.clone();
    let state = approved.request.state.clone();
    if consent.decision == "allow" {
        reserve_pending(&mut pending.codes, principal.subject())?;
    }
    let authorization = pending
        .consents
        .remove(&ticket)
        .ok_or(OAuthError::Blocked)?
        .value;
    let (key, value) = match consent.decision.as_str() {
        "allow" => (
            "code",
            insert_pending(&mut pending.codes, CODE_TTL, authorization)?,
        ),
        _ => ("error", "access_denied".to_owned()),
    };
    let mut query = vec![(key, value), ("iss", host.origin().to_owned())];
    if let Some(state) = state {
        query.push(("state", state));
    }
    let query = serde_urlencoded::to_string(query).map_err(|_| OAuthError::Store)?;
    let location = format!("{destination}?{query}");
    if headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        == Some("application/json")
    {
        return Ok(Json(json!({"location": location})).into_response());
    }
    let location = HeaderValue::from_str(&location).map_err(|_| OAuthError::Store)?;
    Ok((StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response())
}

fn pending_consent<'a>(
    pending: &'a Pending,
    ticket: &[u8; 32],
    principal: &Principal,
) -> FlowResult<&'a Authorization> {
    pending
        .consents
        .get(ticket)
        .filter(|entry| {
            entry.deadline > Instant::now()
                && entry.value.subject.subject() == principal.subject()
                && entry.value.subject.browser_session == principal.browser_session
        })
        .map(|entry| &entry.value)
        .ok_or(OAuthError::Blocked)
}

async fn token(
    State(host): State<HostState>,
    Extension(oauth): Extension<Arc<OAuth>>,
    form: Result<Form<TokenRequest>, FormRejection>,
) -> FlowResult<Json<Value>> {
    let Form(request) = form.map_err(|_| OAuthError::BadRequest)?;
    let expected_resource = resource(&host);
    let (client_id, redirect_uri, code, code_verifier) = match request {
        TokenRequest::RefreshToken {
            client_id,
            resource,
            scope,
            refresh_token,
        } => {
            let refresh_token = zeroize::Zeroizing::new(refresh_token);
            if resource.is_some_and(|target| target != expected_resource) {
                return Err(OAuthError::Target);
            }
            if scope.is_some_and(|scope| scope != SCOPE)
                || !secret_syntax(&client_id)
                || !secret_syntax(&refresh_token)
            {
                return Err(OAuthError::Grant);
            }
            let tokens = oauth
                .accounts
                .rotate_oauth_grant(&client_id, &expected_resource, &refresh_token)
                .map_err(|error| match error {
                    AccountError::Forbidden => OAuthError::Grant,
                    AccountError::Sql(rusqlite::Error::SqliteFailure(code, _))
                        if matches!(
                            code.code,
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        ) =>
                    {
                        OAuthError::Busy
                    }
                    _ => OAuthError::Store,
                })?;
            return match tokens {
                RefreshOutcome::Issued(tokens) => Ok(token_response(tokens)),
                RefreshOutcome::Retry => Err(OAuthError::Busy),
            };
        }
        TokenRequest::AuthorizationCode {
            client_id,
            redirect_uri,
            resource,
            code,
            code_verifier,
        } => {
            if resource != expected_resource {
                return Err(OAuthError::Target);
            }
            (client_id, redirect_uri, code, code_verifier)
        }
    };
    if !secret_syntax(&code) || !valid_verifier(&code_verifier) {
        return Err(OAuthError::Grant);
    }
    let code = digest(code.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest(code_verifier.as_bytes()));
    let authorization = {
        let mut pending = oauth.state.lock().map_err(|_| OAuthError::Store)?;
        pending
            .codes
            .get(&code)
            .filter(|entry| {
                let prior = &entry.value.request;
                entry.deadline > Instant::now()
                    && prior.resource == expected_resource
                    && prior.client_id == client_id
                    && prior.redirect_uri == redirect_uri
                    && bool::from(prior.code_challenge.as_bytes().ct_eq(challenge.as_bytes()))
            })
            .ok_or(OAuthError::Grant)?;
        pending.codes.remove(&code).ok_or(OAuthError::Grant)?.value
    };
    let tokens = oauth
        .accounts
        .issue_oauth_grant(
            &authorization.subject,
            &client_id,
            &expected_resource,
            &authorization.connector_revisions,
            &authorization.account_snapshot,
            &authorization.scope_snapshot,
        )
        .map_err(|err| match err {
            AccountError::Forbidden => OAuthError::Blocked,
            AccountError::PolicyChanged => OAuthError::Grant,
            _ => OAuthError::Store,
        })?;
    Ok(token_response(tokens))
}

fn token_response(tokens: OAuthTokens) -> Json<Value> {
    Json(json!({
        "access_token": tokens.access.token(),
        "refresh_token": tokens.refresh.as_str(),
        "token_type": "Bearer",
        "expires_in": tokens.expires_in,
        "scope": SCOPE,
    }))
}

async fn sensitive_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::PRAGMA, "no-cache"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        response
            .headers_mut()
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

fn escaped(value: &str) -> String {
    let mut result = String::new();
    for ch in value.chars() {
        match ch {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&#39;"),
            _ => result.push(ch),
        }
    }
    result
}

fn consent_account_summary(settings: &ConnectionAccountsView) -> String {
    match &settings.policy {
        PersonalAccountPolicy::Linked {} => {
            "<p>Use linked personal accounts for these apps.</p>".into()
        }
        PersonalAccountPolicy::Selected { accounts } if accounts.is_empty() => {
            "<p>Personal account access is blocked for this client.</p>".into()
        }
        PersonalAccountPolicy::Selected { accounts } => {
            let selected = settings.selected_choices();
            if selected.is_empty() {
                return "<p>The selected personal accounts are unavailable.</p>".into();
            }
            let labels = selected
                .iter()
                .map(|choice| {
                    format!(
                        "<li><span><code>{}</code> · <bdi>{}</bdi> · <code>{}</code></span> <small>· {:.8}</small></li>",
                        escaped(&choice.app),
                        escaped(&choice.label),
                        escaped(&choice.slots),
                        escaped(&choice.account)
                    )
                })
                .collect::<String>();
            let mut summary = format!(
                "<p>Use selected personal accounts linked to these apps.</p><ul>{labels}</ul>"
            );
            if selected.len() < accounts.len() {
                summary.push_str("<p>Some selected accounts are unavailable.</p>");
            }
            summary
        }
    }
}

fn consent_page(client: &Client, ticket: &str, account_summary: &str) -> String {
    let tools = client
        .scope
        .tools
        .iter()
        .map(|tool| {
            format!(
                "<li><code>{}.{}</code></li>",
                escaped(&tool.app),
                escaped(&tool.tool)
            )
        })
        .chain(client.scope.app_tools.iter().map(|scope| {
            let mode = match scope.mode {
                AppToolMode::All => "All tools, including future tools",
                AppToolMode::ReadOnly => {
                    "Read-only tools, including future tools declared read-only by the publisher"
                }
            };
            format!("<li><code>{}</code> · {mode}</li>", escaped(&scope.app))
        }))
        .collect::<String>();
    let access = if client.scope.workspace {
        "<p>This agent can search the catalog, inspect tool descriptions and see installed app names. It can view your personal schedules, including timing, tools and status. It starts without tools or app data.</p>
         <p>You review each request for tool access, installation, deployment, maintenance or scheduled work. Approved work can continue after you disconnect.</p>".to_owned()
    } else {
        format!("<p>Tools this client can call</p><ul>{tools}</ul>")
    };
    let mut runs = String::new();
    if client.scope.schedule {
        runs.push_str("<li>Schedule runs of these tools</li>");
    }
    if client.scope.read_runs {
        runs.push_str("<li>Read this client's scheduled run results</li>");
    }
    match &client.scope.events {
        Events::Disabled => {}
        Events::All => runs.push_str("<li>Subscribe to app events from these tools</li>"),
        Events::Selected { events } => {
            for entry in events {
                runs.push_str(&format!(
                    "<li>Subscribe to <code>{}.{}</code></li>",
                    escaped(&entry.app),
                    escaped(&entry.event)
                ));
            }
        }
    }
    let runs = if runs.is_empty() {
        runs
    } else {
        format!("<p>Background permissions</p><ul>{runs}</ul>")
    };
    let content = format!(
        r#"<h1>Authorize {name}</h1>{access}{runs}
        <section><h2>Personal account access</h2>{account_summary}
        <p>These limits apply to your personal accounts. Allowed tools can also use shared accounts linked by an app editor.</p></section>
        <p>Approving gives this connection up to 30 days of access. You can revoke it from Connection.</p>
        <p>After your decision, your browser will return to <code>{redirect}</code>.</p>
        <form method="post" action="{AUTHORIZE}"><input type="hidden" name="request" value="{ticket}">
        <button name="decision" value="allow">Allow</button> <button name="decision" value="deny">Deny</button>
        </form><p id="consent-status" role="status"></p><noscript>Enable JavaScript to complete browser authorization.</noscript>"#,
        name = escaped(&client.name),
        redirect = escaped(&client.redirect_uri),
    );
    crate::service::web::OAUTH_CONSENT.replace("OAUTH_CONSENT_CONTENT", &content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_accepts_exact_secure_or_loopback_callbacks() {
        for callback in [
            "http://localhost:36297/callback",
            "http://127.0.0.1:53101/callback",
            "http://[::1]:53101/callback",
            "https://client.example.test/oauth/callback",
        ] {
            assert!(valid_redirect(callback), "{callback}");
        }
        for callback in [
            "http://localhost.evil.test:36297/callback",
            "http://localhost:36297/callback?next=/",
            "http://client.example.test/callback",
            "https://client.example.test/callback?code=x",
            "https://client.example.test/#callback",
            "https://user@client.example.test/callback",
            "https://client.example.test\\@something.invalid/",
        ] {
            assert!(!valid_redirect(callback), "{callback}");
        }
    }

    #[test]
    fn only_a_portless_loopback_registration_accepts_an_ephemeral_listener() {
        assert!(valid_redirect(LOOPBACK_CALLBACK));
        let local = "http://127.0.0.1:53101/callback";
        assert!(redirect_matches(LOOPBACK_CALLBACK, local));
        assert!(redirect_matches(local, local));
        assert!(!redirect_matches(local, "http://127.0.0.1:53102/callback"));
        assert!(!redirect_matches(
            "https://example.test/callback",
            "https://example.test:53101/callback"
        ));
        for other in [
            LOOPBACK_CALLBACK,
            "http://127.0.0.1:0/callback",
            "http://127.0.0.1:65536/callback",
            "http://localhost:53101/callback",
            "http://127.0.0.1:53101/other",
            "http://127.0.0.1:53101/callback?next=/",
            "http://127.0.0.1:53101/callback#fragment",
            "http://127.0.0.1:53101@example.test:53101/callback",
            "https://127.0.0.1:53101/callback",
        ] {
            assert!(!redirect_matches(LOOPBACK_CALLBACK, other), "{other}");
        }
    }

    #[test]
    fn pkce_validates_url_safe_s256_and_verifier_bounds() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(valid_verifier(verifier));
        assert!(valid_challenge(expected));
        assert_eq!(
            URL_SAFE_NO_PAD.encode(digest(verifier.as_bytes())),
            expected
        );
        assert!(!valid_verifier("short"));
        assert!(!valid_challenge(&format!("{expected}=")));
        assert!(!valid_challenge(&"A".repeat(42)));
    }
}
