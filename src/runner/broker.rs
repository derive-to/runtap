use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{HeaderName, HeaderValue, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::{net::UnixListener, sync::watch, task::JoinHandle};

use crate::apps::{
    cache, files,
    query::{MAX_BINDINGS, MAX_TRANSACTION_OPS, SqlOp},
};

use super::{
    AccountScope, Caller, Capabilities, CapabilityRequest, Destination, FetchBody, FetchOptions,
    Manifest, REPLY_LIMIT, Result,
};

pub(super) const REQUEST_LIMIT: usize = 48 * 1024 * 1024;
const MAX_CALLS: usize = 256;
const BROKER_URL: &str = "http://broker.runtap.internal/v1";

pub(super) enum Entry {
    Tool(usize),
    Webhook,
    Restricted,
}

pub(super) struct Authority {
    lease: String,
    app: Option<(Caller, Arc<Manifest>, Entry)>,
    capabilities: Arc<dyn Capabilities>,
    calls: AtomicUsize,
}

impl Authority {
    pub fn new(
        lease: String,
        caller: Caller,
        manifest: Arc<Manifest>,
        entry: Entry,
        capabilities: Arc<dyn Capabilities>,
    ) -> Self {
        Self {
            lease,
            app: Some((caller, manifest, entry)),
            capabilities,
            calls: AtomicUsize::new(0),
        }
    }

    pub fn program(lease: String, capabilities: Arc<dyn Capabilities>) -> Self {
        Self {
            lease,
            app: None,
            capabilities,
            calls: AtomicUsize::new(0),
        }
    }

    pub(super) fn lease(&self) -> &str {
        &self.lease
    }

    fn allows(&self, request: &CapabilityRequest) -> bool {
        let Some((caller, manifest, entry)) = &self.app else {
            return matches!(request,
                CapabilityRequest::ProgramCall { tool, .. } | CapabilityRequest::ProgramDescribe { tool }
                    if !tool.is_empty() && tool.len() <= 256)
                || matches!(request, CapabilityRequest::ProgramSearch { query } if query.len() <= 256);
        };
        let tool = match entry {
            Entry::Tool(index) => Some(&manifest.tools[*index]),
            _ => None,
        };
        let read_only = tool.is_some_and(|t| t.read_only);
        if read_only
            && matches!(
                request,
                CapabilityRequest::SqlExecute { .. }
                    | CapabilityRequest::Emit { .. }
                    | CapabilityRequest::FilePut { .. }
                    | CapabilityRequest::FileDelete { .. }
            )
        {
            return false;
        }
        let requirement = |slot: &str| {
            manifest
                .accounts
                .get(slot)
                .filter(|_| tool.is_none_or(|t| t.permits_account(slot)))
        };
        match request {
            CapabilityRequest::SqlExecute { statement, params }
            | CapabilityRequest::SqlQuery { statement, params } => valid_sql(statement, params),
            CapabilityRequest::SqlTransaction { operations } => {
                if operations.len() > MAX_TRANSACTION_OPS {
                    return false;
                }
                operations.iter().all(|op| match op {
                    SqlOp::Execute { statement, params } => {
                        !read_only && valid_sql(statement, params)
                    }
                    SqlOp::Query { statement, params } => valid_sql(statement, params),
                })
            }
            CapabilityRequest::FilePut {
                path,
                base64,
                content_type,
            } => {
                files::valid_path(path)
                    && base64.len() <= REQUEST_LIMIT
                    && content_type
                        .as_deref()
                        .is_none_or(files::valid_content_type)
            }
            CapabilityRequest::FileGet { path } | CapabilityRequest::FileDelete { path } => {
                files::valid_path(path)
            }
            CapabilityRequest::FileList { prefix } => {
                prefix.as_deref().is_none_or(files::valid_prefix)
            }
            CapabilityRequest::CacheGet { scope, key }
            | CapabilityRequest::CacheDelete { scope, key } => {
                cache::valid_namespace(scope) && cache::valid_key(key)
            }
            CapabilityRequest::CacheSet { scope, key, .. } => {
                cache::valid_namespace(scope) && cache::valid_key(key)
            }
            CapabilityRequest::Emit { name, .. } => manifest.events.contains_key(name),
            CapabilityRequest::Workflow { action } => match action {
                super::WorkflowAction::Start { .. } | super::WorkflowAction::Terminate { .. } => {
                    tool.is_some_and(|tool| tool.can_change_workflows(manifest))
                        || (matches!(entry, Entry::Webhook) && !manifest.workflows.is_empty())
                }
                _ => !manifest.workflows.is_empty(),
            },
            CapabilityRequest::Elicit { .. } => true,
            CapabilityRequest::Accounts { slot, scope } => {
                if *scope == AccountScope::Personal && matches!(caller, Caller::App { .. }) {
                    return false;
                }
                requirement(slot).is_some_and(|required| required.scope == *scope && required.many)
            }
            CapabilityRequest::Fetch { via, url, init } => {
                let Some(origin) = origin(url, false) else {
                    return false;
                };
                if !init.as_ref().is_none_or(valid_fetch) {
                    return false;
                }
                match via {
                    Destination::Public => tool
                        .map_or(manifest.public_origins.as_slice(), |t| t.origins(manifest))
                        .iter()
                        .any(|declared| self::origin(declared, true).as_ref() == Some(&origin)),
                    Destination::Account {
                        slot,
                        scope,
                        account,
                    } => {
                        if *scope == AccountScope::Personal && matches!(caller, Caller::App { .. })
                        {
                            return false;
                        }
                        requirement(slot).is_some_and(|required| {
                            required.scope == *scope
                                && required.many == account.is_some()
                                && account.as_ref().is_none_or(|id| {
                                    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
                                })
                                && self::origin(&required.origin, true).as_ref() == Some(&origin)
                        })
                    }
                }
            }
            _ => false,
        }
    }
}

fn valid_sql(statement: &str, params: &[Value]) -> bool {
    !statement.trim().is_empty()
        && statement.len() <= 64 * 1024
        && params.len() <= MAX_BINDINGS
        && params.iter().all(valid_sql_param)
}

fn valid_sql_param(val: &Value) -> bool {
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        Value::Object(map) => map.len() == 1 && matches!(map.get("$blob"), Some(Value::String(_))),
        Value::Array(_) => false,
    }
}

fn valid_fetch(options: &FetchOptions) -> bool {
    let method = options.method.as_deref().unwrap_or("GET");
    if !matches!(
        method,
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
    ) || options.body.is_some() && matches!(method, "GET" | "HEAD")
    {
        return false;
    }
    if let Some(FetchBody::Base64(encoded)) = &options.body
        && STANDARD.decode(encoded.as_bytes()).is_err()
    {
        return false;
    }
    options.headers.as_ref().is_none_or(|headers| {
        headers.len() <= 64
            && headers.iter().all(|(name, value)| {
                let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
                    return false;
                };
                HeaderValue::from_str(value).is_ok()
                    && !matches!(
                        name.as_str(),
                        "authorization"
                            | "cookie"
                            | "proxy-authorization"
                            | "host"
                            | "connection"
                            | "transfer-encoding"
                            | "content-length"
                            | "upgrade"
                    )
            })
    })
}

pub(super) fn is_origin(raw: &str) -> bool {
    origin(raw, true).is_some()
}

fn origin(raw: &str, bare: bool) -> Option<String> {
    if raw.contains(['#', '\\']) {
        return None;
    }
    let uri: Uri = raw.parse().ok()?;
    let authority = uri.authority()?;
    if uri.scheme_str() != Some("https")
        || authority.as_str().contains('@')
        || (bare && (uri.path() != "/" || uri.query().is_some()))
    {
        return None;
    }
    let host = authority.host().to_ascii_lowercase();
    let supplied_port = &authority.as_str()[authority.host().len()..];
    if supplied_port.is_empty() || supplied_port == ":443" {
        return Some(format!("https://{host}"));
    }
    let port: u16 = supplied_port.strip_prefix(':')?.parse().ok()?;
    (port > 0).then(|| format!("https://{host}:{port}"))
}

struct LeaseSlot {
    authority: Arc<Authority>,
    cancel: watch::Sender<bool>,
}

type LeaseMap = Arc<RwLock<HashMap<String, LeaseSlot>>>;

async fn route(State(leases): State<LeaseMap>, request: Request<Body>) -> Response {
    if request.method() != Method::POST || request.uri() != BROKER_URL {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return StatusCode::FORBIDDEN.into_response();
    };

    let (authority, mut cancelled) = {
        let Ok(map) = leases.read() else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let Some(slot) = map.get(token) else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if !bool::from(slot.authority.lease.as_bytes().ct_eq(token.as_bytes())) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let cancelled = slot.cancel.subscribe();
        if *cancelled.borrow() {
            return StatusCode::FORBIDDEN.into_response();
        }
        (Arc::clone(&slot.authority), cancelled)
    };

    if authority.calls.fetch_add(1, Ordering::Relaxed) >= MAX_CALLS {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }

    let payload = match axum::body::to_bytes(request.into_body(), REQUEST_LIMIT).await {
        Ok(body) => body,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    let Ok(operation) = serde_json::from_slice::<CapabilityRequest>(&payload) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !authority.allows(&operation) {
        return StatusCode::FORBIDDEN.into_response();
    }
    tokio::select! {
        biased;
        _ = cancelled.changed() => StatusCode::FORBIDDEN.into_response(),
        result = authority.capabilities.call(operation) => {
            match result.and_then(|value| serde_json::to_vec(&value).map_err(|_| super::RunnerError::Protocol)) {
                Ok(data) if data.len() <= REPLY_LIMIT => {
                    ([(header::CONTENT_TYPE, "application/json")], data).into_response()
                }
                Ok(_) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
                Err(_) => StatusCode::FORBIDDEN.into_response(),
            }
        }
    }
}

pub(super) struct LeaseGuard {
    leases: LeaseMap,
    lease: String,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.leases.write()
            && let Some(slot) = map.remove(&self.lease)
        {
            let _ = slot.cancel.send(true);
        }
    }
}

pub(super) struct BrokerHub {
    leases: LeaseMap,
    serve: JoinHandle<()>,
}

impl BrokerHub {
    pub fn start(socket: &Path) -> Result<Self> {
        let listener = UnixListener::bind(socket)?;
        let leases: LeaseMap = Arc::new(RwLock::new(HashMap::new()));
        let router = Router::new()
            .fallback(route)
            .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
            .with_state(Arc::clone(&leases));
        let serve = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self { leases, serve })
    }

    pub fn register(&self, authority: Authority) -> LeaseGuard {
        let lease = authority.lease.clone();
        let (cancel, _) = watch::channel(false);
        let slot = LeaseSlot {
            authority: Arc::new(authority),
            cancel,
        };
        if let Ok(mut map) = self.leases.write() {
            map.insert(lease.clone(), slot);
        }
        LeaseGuard {
            leases: Arc::clone(&self.leases),
            lease,
        }
    }

    pub fn cancel_all(&self) {
        if let Ok(mut map) = self.leases.write() {
            for (_, slot) in map.drain() {
                let _ = slot.cancel.send(true);
            }
        }
    }
}

impl Drop for BrokerHub {
    fn drop(&mut self) {
        self.cancel_all();
        self.serve.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CapabilityResult, RunnerError};
    use axum::body::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::client::conn::http1;
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use tokio::net::UnixStream;

    struct EchoCap(&'static str);

    impl Capabilities for EchoCap {
        fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
            let tag = self.0;
            Box::pin(async move {
                match request {
                    CapabilityRequest::SqlQuery { .. } | CapabilityRequest::CacheGet { .. } => {
                        Ok(json!({ "owner": tag }))
                    }
                    CapabilityRequest::CacheSet { .. } => {
                        Ok(json!({ "owner": tag, "stored": true }))
                    }
                    _ => Err(RunnerError::CapabilityRefused),
                }
            })
        }
    }

    fn manifest(read_only: bool) -> Arc<Manifest> {
        Arc::new(
            serde_json::from_value(json!({
                "accounts": {},
                "publicOrigins": [],
                "migrations": [],
                "skills": {},
                "tools": [
                    { "name": "t", "input": true, "readOnly": read_only }
                ]
            }))
            .unwrap(),
        )
    }

    async fn post(socket: &Path, token: Option<&str>, body: Value) -> (StatusCode, Vec<u8>) {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (mut client, conn) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut req = Request::post(BROKER_URL)
            .header(header::HOST, "broker.runtap.internal")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let req = req
            .body(Full::new(Bytes::from(serde_json::to_vec(&body).unwrap())))
            .unwrap();
        let resp = client.send_request(req).await.unwrap();
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, bytes)
    }

    #[tokio::test]
    async fn broker_hub_enforces_per_invocation_lease_isolation_and_drop_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("broker.sock");
        let hub = BrokerHub::start(&sock).unwrap();

        let query_req = json!({ "operation": "sqlQuery", "statement": "SELECT 1", "params": [] });

        // With zero active leases, all calls are rejected
        let (status, _) = post(&sock, None, query_req.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = post(&sock, Some("unknown-lease"), query_req.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Register two concurrent leases with distinct capabilities
        let guard_a = hub.register(Authority::new(
            "lease-alpha".into(),
            Caller::User { id: "alice".into() },
            manifest(true),
            Entry::Tool(0),
            Arc::new(EchoCap("alpha")),
        ));
        let guard_b = hub.register(Authority::new(
            "lease-beta".into(),
            Caller::User { id: "bob".into() },
            manifest(false),
            Entry::Tool(0),
            Arc::new(EchoCap("beta")),
        ));

        let (status_a, body_a) = post(&sock, Some("lease-alpha"), query_req.clone()).await;
        assert_eq!(status_a, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body_a).unwrap(),
            json!({ "owner": "alpha" })
        );

        let (status_b, body_b) = post(&sock, Some("lease-beta"), query_req.clone()).await;
        assert_eq!(status_b, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body_b).unwrap(),
            json!({ "owner": "beta" })
        );

        // Read-only lease-alpha allows CacheSet, blocks SqlExecute, FilePut, and write SqlTransaction
        let cache_set = json!({
            "operation": "cacheSet",
            "scope": "app",
            "key": "k",
            "value": 1,
            "freshMs": 1000
        });
        let (status, _) = post(&sock, Some("lease-alpha"), cache_set).await;
        assert_eq!(status, StatusCode::OK);

        let file_put = json!({
            "operation": "filePut",
            "path": "a.bin",
            "base64": STANDARD.encode(b"hi")
        });
        let (status, _) = post(&sock, Some("lease-alpha"), file_put).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let tx_write = json!({
            "operation": "sqlTransaction",
            "operations": [{ "kind": "execute", "statement": "DELETE FROM t", "params": [] }]
        });
        let (status, _) = post(&sock, Some("lease-alpha"), tx_write).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // Dropping guard_a immediately revokes lease-alpha while lease-beta remains active
        drop(guard_a);
        let (status, _) = post(&sock, Some("lease-alpha"), query_req.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = post(&sock, Some("lease-beta"), query_req.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({ "owner": "beta" })
        );

        // Dropping guard_b leaves zero ambient authority
        drop(guard_b);
        let (status, _) = post(&sock, Some("lease-beta"), query_req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
