//! Internal, offline proof. The embedded host never mounts standalone routes or contacts Linear.
mod binding;
use super::{Profile, Result, one_header};
use crate::runner::{
    AccountScope, BuiltApp, Caller, Capabilities, CapabilityRequest, CapabilityResult, Destination,
    FetchOptions, Runner, RunnerError,
};
use axum::{
    Extension, Router,
    extract::Request,
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use binding::Store;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::{
    net::SocketAddrV4,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tower::ServiceExt;

const TOOL: &str = "linear.get_issue";
const CATALOG: &str = "542f2dd64f900d6cfe12a6b825f49d1ce8228289a23decfb73990bb42c533a26";

struct Runtime {
    runner: Runner,
    app: BuiltApp,
    tool: Tool,
    store: Store,
}
#[derive(Clone)]
struct Embedded(Arc<Runtime>);

pub(super) async fn serve(profile: Profile, bind: SocketAddrV4) -> Result<()> {
    let source = crate::catalog::pinned_source("linear", CATALOG)?;
    let assets = std::env::var_os("RUNTAP_RUNNER_ASSETS").ok_or("Missing runner")?;
    let store = Store::open(&profile)?;
    let runner = Runner::open(Path::new(&assets), profile.dir())?;
    let app = runner.build(&source).await?;
    let read = app
        .manifest
        .tools
        .iter()
        .find(|t| {
            t.name == "get_issue"
                && t.read_only
                && !t.static_approval()
                && t.approval_policy.is_none()
                && t.permits_account("linear")
        })
        .ok_or("Missing reviewed Linear read")?;
    app.manifest
        .accounts
        .get("linear")
        .filter(|a| {
            a.scope == AccountScope::Personal
                && !a.many
                && a.origin == "https://api.linear.app"
                && a.oauth.is_some()
        })
        .ok_or("Missing personal Linear account slot")?;
    let tool = Tool::new_with_raw(
        TOOL.to_owned(),
        read.description.clone().map(Into::into),
        Arc::new(read.input.as_object().ok_or("Missing tool schema")?.clone()),
    )
    .annotate(ToolAnnotations::new().read_only(true).destructive(false));
    let state = Embedded(Arc::new(Runtime {
        runner,
        app,
        tool,
        store,
    }));
    let handler = state.clone();
    // rmcp uses its stateless POST path for all protocol versions in this mode.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(64 * 1024);
    let mcp = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::<LocalSessionManager>::default(),
        config,
    );
    let router = Router::new()
        .route("/mcp", post(authorize))
        .route("/ready", get(ready))
        .layer(Extension(mcp))
        .layer(Extension(state));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    axum::serve(tokio::net::TcpListener::bind(bind).await?, router)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv()=>{},
                _ = tokio::signal::ctrl_c()=>{},
            }
        })
        .await?;
    Ok(())
}

async fn ready(Extension(state): Extension<Embedded>) -> Response {
    let store = &state.0.store;
    if store.resolve().is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    (
        [("x-runtap-installation", store.binding.installation.as_str())],
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

#[derive(Clone)]
struct Trace(String);
async fn authorize(
    Extension(state): Extension<Embedded>,
    Extension(service): Extension<StreamableHttpService<Embedded, LocalSessionManager>>,
    mut request: Request,
) -> Response {
    let h = request.headers();
    let Some(id) = one_header(h, header::HeaderName::from_static("x-derive-request-id"))
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let store = &state.0.store;
    let token = one_header(h, header::AUTHORIZATION)
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let owner =
        one_header(h, header::HeaderName::from_static("x-derive-owner")).unwrap_or_default();
    if h.contains_key(header::ORIGIN) || token.is_empty() || owner.is_empty() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Err(status) = store.authorize(token, owner) {
        return status.into_response();
    }
    let trace = Trace(id.to_owned());
    request.headers_mut().remove(header::AUTHORIZATION);
    request.extensions_mut().insert(trace);
    let response = match service.oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(impossible) => match impossible {},
    };
    if let Err(status) = store.confirm() {
        return status.into_response();
    }
    let b = &store.binding;
    (
        [
            ("x-runtap-binding", b.binding.clone()),
            ("x-runtap-generation", b.generation.to_string()),
            ("x-runtap-installation", b.installation.clone()),
        ],
        response,
    )
        .into_response()
}

fn refused() -> ErrorData {
    ErrorData::internal_error("Embedded read unavailable", None)
}
impl ServerHandler for Embedded {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        self.0.store.confirm().map_err(|_| refused())?;
        Ok(ListToolsResult::with_all_items(vec![self.0.tool.clone()]).with_ttl_ms(0))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let trace = context
            .extensions
            .get::<Parts>()
            .and_then(|p| p.extensions.get::<Trace>())
            .ok_or_else(refused)?
            .clone();
        let args = Value::Object(request.arguments.unwrap_or_default());
        if request.name != TOOL || args != json!({"id":"ENG-42"}) {
            return Err(ErrorData::invalid_params(
                "This fixture reads ENG-42 only",
                None,
            ));
        }
        let runtime = &self.0;
        let started = Instant::now();
        runtime.store.confirm().map_err(|_| refused())?;
        let caller = Caller::User {
            id: runtime.store.binding.owner.clone(),
        };
        let reply = runtime
            .runner
            .invoke(
                &runtime.app.artifact,
                &runtime.app.manifest,
                caller,
                "get_issue",
                args,
                Arc::new(Fixture {
                    runtime: runtime.clone(),
                    trace: trace.clone(),
                }),
            )
            .await;
        let current = runtime.store.confirm().is_ok();
        eprintln!(
            "request={} tool={TOOL} phase=return ms={} ok={}",
            trace.0,
            started.elapsed().as_millis(),
            current && reply.is_ok()
        );
        if !current {
            return Err(refused());
        }
        Ok(CallToolResult::structured(reply.map_err(|_| refused())?).into())
    }
}

// Only the provider response is synthetic. The pinned app builds and runs in the normal sandbox.
struct Fixture {
    runtime: Arc<Runtime>,
    trace: Trace,
}
impl Capabilities for Fixture {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            let CapabilityRequest::Fetch {
                via:
                    Destination::Account {
                        slot,
                        scope: AccountScope::Personal,
                        account: None,
                    },
                url,
                init:
                    Some(FetchOptions {
                        method: Some(method),
                        body: Some(body),
                        ..
                    }),
            } = request
            else {
                return Err(RunnerError::CapabilityRefused);
            };
            let payload: Value =
                serde_json::from_str(&body).map_err(|_| RunnerError::CapabilityRefused)?;
            if slot != "linear"
                || url != "https://api.linear.app/graphql"
                || method != "POST"
                || payload["variables"] != json!({"id":"ENG-42"})
                || !payload["query"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("query Issue("))
            {
                return Err(RunnerError::CapabilityRefused);
            }
            let _credential = self
                .runtime
                .store
                .resolve()
                .map_err(|_| RunnerError::CapabilityRefused)?;
            eprintln!(
                "request={} tool={TOOL} phase=provider fixture=true",
                self.trace.0
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
            let data = json!({"data":{"issue":{"identifier":"ENG-42","title":"Synthetic Linear issue","url":"https://example.invalid/ENG-42","state":{"name":"In Progress"},"assignee":null,"priority":2}}});
            Ok(
                json!({"status":200,"headers":{"content-type":"application/json"},"body":data.to_string()}),
            )
        })
    }
}
