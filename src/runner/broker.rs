use std::{
    path::Path,
    sync::{
        Arc,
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
use tokio::{net::UnixListener, sync::watch, task::JoinHandle};

use super::{
    AccountScope, Caller, Capabilities, CapabilityRequest, Destination, FetchOptions, Manifest,
    REPLY_LIMIT, Result,
};

pub(super) const REQUEST_LIMIT: usize = 256 * 1024;
const MAX_CALLS: usize = 64;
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
        if tool.is_some_and(|t| t.read_only)
            && matches!(
                request,
                CapabilityRequest::SqlExecute { .. } | CapabilityRequest::Emit { .. }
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
            | CapabilityRequest::SqlQuery { statement, params } => {
                !statement.trim().is_empty()
                    && statement.len() <= 64 * 1024
                    && params.len() <= 1024
                    && params.iter().all(|val| !val.is_array() && !val.is_object())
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

fn valid_fetch(options: &FetchOptions) -> bool {
    let method = options.method.as_deref().unwrap_or("GET");
    if !matches!(
        method,
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
    ) || options.body.is_some() && matches!(method, "GET" | "HEAD")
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

#[derive(Clone)]
struct Session {
    authority: Arc<Authority>,
    cancelled: watch::Receiver<bool>,
}

async fn route(State(mut session): State<Session>, request: Request<Body>) -> Response {
    let Session {
        authority,
        ref mut cancelled,
    } = session;
    if request.method() != Method::POST
        || request.uri() != BROKER_URL
        || request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            != Some(format!("Bearer {}", authority.lease).as_str())
        || *cancelled.borrow()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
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

pub(super) struct Server {
    cancel: watch::Sender<bool>,
    serve: JoinHandle<()>,
}

impl Server {
    pub fn start(socket: &Path, authority: Authority) -> Result<Self> {
        let listener = UnixListener::bind(socket)?;
        let (cancel, cancelled) = watch::channel(false);
        let router = Router::new()
            .fallback(route)
            .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
            .with_state(Session {
                authority: Arc::new(authority),
                cancelled,
            });
        let serve = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self { cancel, serve })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.cancel.send(true);
        self.serve.abort();
    }
}
