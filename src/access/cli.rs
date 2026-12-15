use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{Method, StatusCode},
    routing::{get, post},
};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::{apps::valid_app_id, service::HostState};

use super::{
    AccountError, Accounts, Principal,
    accounts::require_current_browser_session,
    can_use, digest, random_secret,
    users::{now_secs, user_active},
};

const DEVICE_TTL: Duration = Duration::from_secs(600);
const ACCESS_TTL: i64 = 3600;
const REFRESH_TTL: i64 = 30 * 24 * 3600;
const PREFIX: &str = "rtcli_";
const REFRESH_RETRY_TTL: i64 = 45;

type Reply<T> = Result<T, StatusCode>;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS cli_sessions (
        id TEXT PRIMARY KEY NOT NULL,
        subject TEXT NOT NULL,
        scope TEXT NOT NULL,
        access_hash BLOB UNIQUE NOT NULL,
        access_expires_at INTEGER NOT NULL,
        refresh_hash BLOB UNIQUE NOT NULL,
        refresh_expires_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS cli_sessions_by_user ON cli_sessions(subject,refresh_expires_at);
    CREATE TABLE IF NOT EXISTS cli_refresh_retries (
        session TEXT PRIMARY KEY NOT NULL REFERENCES cli_sessions(id) ON DELETE CASCADE,
        previous_hash BLOB UNIQUE NOT NULL,
        expires_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Apps {
    All,
    Selected { apps: Vec<String> },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ApprovalMode {
    Browser,
    Terminal,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    apps: Apps,
    approval_mode: ApprovalMode,
    #[serde(default)]
    workflows: bool,
}

#[derive(Clone)]
pub(crate) struct AuthorizedCli {
    id: String,
    scope: Scope,
}

impl AuthorizedCli {
    pub(crate) fn grant(&self) -> String {
        format!("cli:{}", self.id)
    }

    pub(crate) fn can_use(&self, app: &str) -> bool {
        match &self.scope.apps {
            Apps::All => true,
            Apps::Selected { apps } => apps.binary_search_by(|name| name.as_str().cmp(app)).is_ok(),
        }
    }

    pub(crate) fn approval_mode(&self) -> ApprovalMode {
        self.scope.approval_mode
    }

    fn allows_route(&self, method: &Method, path: &str) -> bool {
        let all = matches!(self.scope.apps, Apps::All);
        let segments: Vec<_> = path.split('/').skip(1).collect();
        match (method.as_str(), segments.as_slice()) {
            ("GET", ["api", "cli", "whoami"] | ["api", "apps"] | ["api", "catalog"]) => true,
            ("POST", ["api", "apps", _, "workflows"])
            | ("GET", ["api", "apps", _, "workflows", _])
            | ("GET", ["api", "apps", _, "schedules"]) => all && self.scope.workflows,
            ("POST", ["api", "apps"]) => all,
            ("POST", ["api", "catalog", "inspect"]) => true,
            ("PUT", ["api", "apps", _]) | ("POST", ["api", "catalog", "install" | "update"]) => {
                all && self.approval_mode() == ApprovalMode::Terminal
            }
            ("GET", ["api", "mcp", "approvals", id]) => hex_secret(id),
            ("POST", ["api", "mcp", "approvals", id, "approve" | "deny"]) => {
                hex_secret(id) && self.approval_mode() == ApprovalMode::Terminal
            }
            (
                "POST",
                [
                    "api",
                    "apps",
                    app,
                    "deploy" | "active" | "activation-review",
                ],
            ) => self.can_use(app) && self.approval_mode() == ApprovalMode::Terminal,
            ("GET", ["api", "apps", app, "source" | "manifest" | "versions"])
            | ("PUT", ["api", "apps", app, "source"])
            | ("POST", ["api", "apps", app, "tools", _, "dashboard-run"]) => self.can_use(app),
            ("POST", ["api", "apps", app, "copy"]) => {
                all && self.can_use(app) && self.approval_mode() == ApprovalMode::Terminal
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Devices {
    flows: Mutex<HashMap<[u8; 32], Device>>,
}

struct Device {
    code_hash: [u8; 32],
    challenge: [u8; 32],
    deadline: Instant,
    decision: Option<DeviceDecision>,
}

enum DeviceDecision {
    Approved { actor: Principal, scope: Scope },
    Denied,
}

#[derive(Serialize)]
struct Credential {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
}

impl Drop for Credential {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/cli/device/start", post(start))
        .route("/api/cli/device/review", post(review))
        .route("/api/cli/device/decision", post(decide))
        .route("/api/cli/device/token", post(exchange))
        .route("/api/cli/refresh", post(refresh))
        .route("/api/cli/logout", post(logout))
        .route("/api/cli/sessions", get(sessions))
        .route("/api/cli/sessions/{id}", axum::routing::delete(revoke))
        .route("/api/cli/whoami", get(whoami))
}

fn require_hosted(state: &HostState) -> Reply<()> {
    state.is_hosted().then_some(()).ok_or(StatusCode::NOT_FOUND)
}

fn unavailable(_: impl std::fmt::Display) -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

fn account_status(error: AccountError) -> StatusCode {
    match error {
        AccountError::Forbidden => StatusCode::FORBIDDEN,
        AccountError::Invalid => StatusCode::BAD_REQUEST,
        _ => unavailable(error),
    }
}

fn hex_secret(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn user_code_hash(code: &str) -> Reply<[u8; 32]> {
    if code.len() > 16 {
        return Err(StatusCode::NOT_FOUND);
    }
    let code: String = code.trim().chars().filter(|ch| *ch != '-').collect();
    if code.len() != 12 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(digest(code.to_ascii_uppercase().as_bytes()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    challenge: String,
}

async fn start(State(state): State<HostState>, Json(body): Json<Start>) -> Reply<Json<Value>> {
    require_hosted(&state)?;
    if !hex_secret(&body.challenge) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut challenge = [0; 32];
    hex::decode_to_slice(body.challenge, &mut challenge).map_err(|_| StatusCode::BAD_REQUEST)?;
    let key = Zeroizing::new(random_secret().map_err(unavailable)?);
    let code = random_secret().map_err(unavailable)?[..12].to_ascii_uppercase();
    let code_hash = digest(code.as_bytes());
    let mut flows = state
        .accounts
        .cli_devices
        .flows
        .lock()
        .map_err(unavailable)?;
    let now = Instant::now();
    flows.retain(|_, flow| flow.deadline > now);
    if flows.values().any(|flow| flow.code_hash == code_hash) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    if flows.len() >= 256 {
        let oldest = flows
            .iter()
            .filter(|(_, flow)| flow.decision.is_none())
            .min_by_key(|(_, flow)| flow.deadline)
            .map(|(key, _)| *key)
            .ok_or(StatusCode::TOO_MANY_REQUESTS)?;
        flows.remove(&oldest);
    }
    flows.insert(
        digest(key.as_bytes()),
        Device {
            code_hash,
            challenge,
            deadline: now + DEVICE_TTL,
            decision: None,
        },
    );
    Ok(Json(json!({
        "device_code": key.as_str(),
        "user_code": format!("{}-{}-{}", &code[..4], &code[4..8], &code[8..]),
        "verification_uri": format!("{}/device", state.origin()),
        "expires_in": DEVICE_TTL.as_secs(),
        "interval": 2,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    code: String,
}

async fn review(
    State(state): State<HostState>,
    actor: Principal,
    Json(body): Json<Review>,
) -> Reply<Json<Value>> {
    require_hosted(&state)?;
    let hash = user_code_hash(&body.code)?;
    let flows = state
        .accounts
        .cli_devices
        .flows
        .lock()
        .map_err(unavailable)?;
    if !flows.values().any(|flow| {
        flow.code_hash == hash && flow.decision.is_none() && flow.deadline > Instant::now()
    }) {
        return Err(StatusCode::NOT_FOUND);
    }
    drop(flows);
    Ok(Json(json!({ "apps": cli_apps(&state, &actor)? })))
}

fn cli_apps(state: &HostState, actor: &Principal) -> Reply<Vec<String>> {
    Ok(state
        .accounts
        .native_apps(actor)
        .map_err(account_status)?
        .into_iter()
        .map(|app| app.id)
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    code: String,
    scope: Option<Scope>,
}

async fn decide(
    State(state): State<HostState>,
    actor: Principal,
    Json(mut body): Json<Decision>,
) -> Reply<StatusCode> {
    require_hosted(&state)?;
    let hash = user_code_hash(&body.code)?;
    let mut flows = state
        .accounts
        .cli_devices
        .flows
        .lock()
        .map_err(unavailable)?;
    let flow = flows
        .values_mut()
        .find(|flow| {
            flow.code_hash == hash && flow.decision.is_none() && flow.deadline > Instant::now()
        })
        .ok_or(StatusCode::NOT_FOUND)?;
    let db = state.accounts.db().map_err(unavailable)?;
    require_current_browser_session(&db, &actor).map_err(account_status)?;
    flow.decision = Some(match body.scope.take() {
        Some(mut scope) => {
            if let Apps::Selected { apps } = &mut scope.apps {
                if scope.workflows
                    || apps.is_empty()
                    || apps.len() > 128
                    || apps.iter().any(|app| !valid_app_id(app))
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                apps.sort_unstable();
                apps.dedup();
                validate_apps(&db, &actor, &scope).map_err(account_status)?;
            }
            DeviceDecision::Approved { actor, scope }
        }
        None => DeviceDecision::Denied,
    });
    Ok(StatusCode::NO_CONTENT)
}

fn validate_apps(db: &Connection, actor: &Principal, scope: &Scope) -> Result<(), AccountError> {
    if let Apps::Selected { apps } = &scope.apps {
        for app in apps {
            if !can_use(db, app, actor.subject(), false)? {
                return Err(AccountError::Forbidden);
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    device_code: String,
    code_verifier: String,
}

async fn exchange(
    State(state): State<HostState>,
    Json(body): Json<Exchange>,
) -> Reply<(StatusCode, Json<Value>)> {
    require_hosted(&state)?;
    let key = Zeroizing::new(body.device_code);
    let verifier = Zeroizing::new(body.code_verifier);
    if !hex_secret(&key) || !hex_secret(&verifier) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let key = digest(key.as_bytes());
    let mut flows = state
        .accounts
        .cli_devices
        .flows
        .lock()
        .map_err(unavailable)?;
    let flow = flows
        .get(&key)
        .filter(|flow| flow.deadline > Instant::now())
        .ok_or(StatusCode::GONE)?;
    if !bool::from(flow.challenge.ct_eq(&digest(verifier.as_bytes()))) {
        return Err(StatusCode::FORBIDDEN);
    }
    let Some(decision) = &flow.decision else {
        return Ok((StatusCode::ACCEPTED, Json(json!({"status":"pending"}))));
    };
    let result = match decision {
        DeviceDecision::Approved { actor, scope } => {
            let credential = state.accounts.issue_cli(actor, scope)?;
            Ok((StatusCode::OK, Json(json!(credential))))
        }
        DeviceDecision::Denied => Err(StatusCode::FORBIDDEN),
    };
    flows.remove(&key);
    result
}

fn new_credential() -> Reply<Credential> {
    Ok(Credential {
        access_token: format!("{PREFIX}{}", random_secret().map_err(unavailable)?),
        refresh_token: random_secret().map_err(unavailable)?,
        expires_at: now_secs() + ACCESS_TTL,
    })
}

fn rotated_credential(key: &[u8; 32], token: &str, expires_at: i64) -> Reply<Credential> {
    let derive = |kind: &[u8]| -> Reply<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(unavailable)?;
        mac.update(b"runtap.cli\0");
        mac.update(kind);
        mac.update(token.as_bytes());
        Ok(hex::encode(mac.finalize().into_bytes()))
    };
    Ok(Credential {
        access_token: format!("{PREFIX}{}", derive(b"access")?),
        refresh_token: derive(b"refresh")?,
        expires_at,
    })
}

impl Accounts {
    fn issue_cli(&self, actor: &Principal, scope: &Scope) -> Reply<Credential> {
        let mut db = self.db().map_err(unavailable)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        require_current_browser_session(&tx, actor).map_err(account_status)?;
        validate_apps(&tx, actor, scope).map_err(account_status)?;
        let now = now_secs();
        let id = random_secret().map_err(unavailable)?;
        let credential = new_credential()?;
        let scope = serde_json::to_string(scope).map_err(unavailable)?;
        tx.execute(
            "DELETE FROM cli_sessions WHERE refresh_expires_at<=?1",
            [now],
        )
        .map_err(unavailable)?;
        tx.execute(
            "INSERT INTO cli_sessions VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                actor.subject(),
                scope,
                digest(credential.access_token.as_bytes()),
                credential.expires_at,
                digest(credential.refresh_token.as_bytes()),
                now + REFRESH_TTL
            ],
        )
        .map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        Ok(credential)
    }

    pub(super) fn authenticate_cli(
        &self,
        token: &str,
        method: &Method,
        path: &str,
    ) -> Reply<Principal> {
        if !token.strip_prefix(PREFIX).is_some_and(hex_secret) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let db = self.db().map_err(unavailable)?;
        let (id, subject, scope): (String, String, String) = db
            .query_row(
                "SELECT id,subject,scope FROM cli_sessions
             WHERE access_hash=?1 AND access_expires_at>?2 AND refresh_expires_at>?2",
                params![digest(token.as_bytes()), now_secs()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(unavailable)?
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if !user_active(&db, &subject).map_err(unavailable)? {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let access = AuthorizedCli {
            id,
            scope: serde_json::from_str(&scope).map_err(unavailable)?,
        };
        if !access.allows_route(method, path) {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut actor = Principal::new(subject);
        actor.cli = Some(access);
        Ok(actor)
    }

    pub(crate) fn resume_cli(&self, actor: &Principal, grant: &str, app: &str) -> Reply<Principal> {
        let id = grant
            .strip_prefix("cli:")
            .filter(|id| hex_secret(id))
            .ok_or(StatusCode::FORBIDDEN)?;
        let db = self.db().map_err(unavailable)?;
        let scope: String = db.query_row(
            "SELECT scope FROM cli_sessions WHERE id=?1 AND subject=?2 AND refresh_expires_at>?3",
            params![id, actor.subject(), now_secs()],
            |row| row.get(0),
        ).optional().map_err(unavailable)?.ok_or(StatusCode::FORBIDDEN)?;
        let access = AuthorizedCli {
            id: id.into(),
            scope: serde_json::from_str(&scope).map_err(unavailable)?,
        };
        if !access.can_use(app)
            || actor
                .cli
                .as_ref()
                .is_some_and(|cli| cli.id != id || cli.approval_mode() != ApprovalMode::Terminal)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut resumed = actor.clone();
        resumed.cli = Some(access);
        Ok(resumed)
    }
}

pub(super) fn current(db: &Connection, actor: &Principal) -> rusqlite::Result<bool> {
    let Some(cli) = &actor.cli else {
        return Ok(true);
    };
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cli_sessions WHERE id=?1 AND subject=?2 AND refresh_expires_at>?3)",
        params![cli.id, actor.subject(), now_secs()],
        |row| row.get(0),
    )
}

pub(super) fn bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    let token = crate::service::one_header(headers, axum::http::header::AUTHORIZATION)?
        .strip_prefix("Bearer ")?;
    token.starts_with(PREFIX).then_some(token)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Refresh {
    refresh_token: String,
}

async fn refresh(
    State(state): State<HostState>,
    Json(body): Json<Refresh>,
) -> Reply<Json<Credential>> {
    require_hosted(&state)?;
    let token = Zeroizing::new(body.refresh_token);
    if !hex_secret(&token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut db = state.accounts.db().map_err(unavailable)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let now = now_secs();
    let hash = digest(token.as_bytes());
    let (id, subject, current_hash, access_expiry): (String, String, Vec<u8>, i64) = tx
        .query_row(
            "SELECT id,subject,refresh_hash,access_expires_at FROM cli_sessions
             WHERE refresh_expires_at>?2 AND (refresh_hash=?1 OR id=(
               SELECT session FROM cli_refresh_retries WHERE previous_hash=?1 AND expires_at>?2
             ))",
            params![hash, now],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(unavailable)?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !user_active(&tx, &subject).map_err(unavailable)? {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !bool::from(hash.ct_eq(&current_hash)) {
        let retry = rotated_credential(&state.accounts.oauth_retry_key, &token, access_expiry)?;
        if !bool::from(digest(retry.refresh_token.as_bytes()).ct_eq(&current_hash)) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        return Ok(Json(retry));
    }
    let credential = rotated_credential(&state.accounts.oauth_retry_key, &token, now + ACCESS_TTL)?;
    tx.execute(
        "UPDATE cli_sessions SET access_hash=?2,access_expires_at=?3,refresh_hash=?4,refresh_expires_at=?5 WHERE id=?1",
        params![id, digest(credential.access_token.as_bytes()), credential.expires_at,
            digest(credential.refresh_token.as_bytes()), now + REFRESH_TTL],
    ).map_err(unavailable)?;
    tx.execute(
        "INSERT INTO cli_refresh_retries VALUES (?1,?2,?3)
         ON CONFLICT(session) DO UPDATE SET previous_hash=excluded.previous_hash,expires_at=excluded.expires_at",
        params![id, hash, now + REFRESH_RETRY_TTL],
    ).map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    Ok(Json(credential))
}

async fn logout(State(state): State<HostState>, Json(body): Json<Refresh>) -> Reply<StatusCode> {
    require_hosted(&state)?;
    let token = Zeroizing::new(body.refresh_token);
    if !hex_secret(&token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    state
        .accounts
        .db()
        .map_err(unavailable)?
        .execute(
            "DELETE FROM cli_sessions WHERE refresh_hash=?1 OR id=(
               SELECT session FROM cli_refresh_retries WHERE previous_hash=?1
             )",
            [digest(token.as_bytes())],
        )
        .map_err(unavailable)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn whoami(State(state): State<HostState>, actor: Principal) -> Reply<Json<Value>> {
    require_hosted(&state)?;
    let cli = actor.cli.as_ref().ok_or(StatusCode::UNAUTHORIZED)?;
    let user = state
        .users()
        .active_user(actor.subject())
        .map_err(unavailable)?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Json(json!({
        "origin": state.origin(), "profile": state.profile_name(),
        "workspace": state.users().workspace_identity().map_err(unavailable)?.name,
        "subject": user.id, "label": user.label, "role": user.role,
        "apps": cli_apps(&state, &actor)?,
        "scope": cli.scope,
    })))
}

async fn sessions(State(state): State<HostState>, actor: Principal) -> Reply<Json<Vec<Value>>> {
    require_hosted(&state)?;
    let db = state.accounts.db().map_err(unavailable)?;
    require_current_browser_session(&db, &actor).map_err(account_status)?;
    let mut statement = db.prepare(
        "SELECT id,scope,refresh_expires_at FROM cli_sessions WHERE subject=?1 AND refresh_expires_at>?2 ORDER BY refresh_expires_at DESC,id",
    ).map_err(unavailable)?;
    let rows = statement
        .query_map(params![actor.subject(), now_secs()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(unavailable)?;
    let sessions = rows
        .map(|row| {
            let (id, scope, expires_at) = row.map_err(unavailable)?;
            let scope: Scope = serde_json::from_str(&scope).map_err(unavailable)?;
            Ok(json!({ "id": id, "scope": scope, "expires_at": expires_at }))
        })
        .collect::<Reply<_>>()?;
    Ok(Json(sessions))
}

async fn revoke(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<StatusCode> {
    require_hosted(&state)?;
    let db = state.accounts.db().map_err(unavailable)?;
    require_current_browser_session(&db, &actor).map_err(account_status)?;
    let removed = db
        .execute(
            "DELETE FROM cli_sessions WHERE id=?1 AND subject=?2",
            params![id, actor.subject()],
        )
        .map_err(unavailable)?;
    if removed == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::NO_CONTENT)
}
