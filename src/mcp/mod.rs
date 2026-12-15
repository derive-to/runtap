mod approvals;
mod events;
mod form_input;
pub(crate) mod media;
mod workspace;
pub use approvals::Approvals;
mod grants;
mod http_input;
pub use grants::stdio_grant_routes;
pub(crate) mod native;
mod programs;
mod runs;
pub use native::PublishedTools;
use native::{ToolInfo, ToolOutcome};
mod skills;
pub use skills::PublishedSkill;

mod stdio;

pub use stdio::{STDIO_AUDIENCE, STDIO_TOKEN_ENV, StdioBridge, relay};

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header, request::Parts},
    response::{IntoResponse, Response},
    routing::any,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CustomRequest, CustomResult,
        DiscoverResult, ErrorCode, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
        Implementation, JsonObject, ListPromptsResult, ListToolsResult, PaginatedRequestParams,
        PromptMessage, ProtocolVersion, Role, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    access::{
        Accounts, AgentPermission, AppToolMode, AuthorizedAgent, ToolAccess, Transport,
        oauth::{RESOURCE_METADATA, SCOPE, resource},
    },
    activity::HttpTraceContext,
    service::{HostState, one_header},
};

#[derive(Clone)]
struct Mcp {
    accounts: Arc<Accounts>,
    dispatch: Arc<PublishedTools>,
    stdio_actor: Option<AuthorizedAgent>,
    origin: Arc<str>,
}

const INSPECT_TOOL: &str = "__runtap.inspect";
const TOOL_PAGE_ITEMS: usize = 128;
const TOOL_PAGE_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy)]
enum Invocation<'a> {
    Direct,
    Program(&'a str),
}

struct AvailableTools {
    tools: Vec<(ToolAccess, ToolInfo)>,
    more: bool,
    native_scope: bool,
}

enum ToolListing<'a> {
    Complete,
    Page { after: Option<(&'a str, &'a str)> },
}

fn inspect_tool() -> Tool {
    let schema = json!({
        "type":"object", "required":["tool"], "additionalProperties":false,
        "properties":{"tool":{"type":"string","minLength":1,"maxLength":256}}
    });
    Tool::new(
        INSPECT_TOOL,
        "Inspect a granted tool's description and input schema.",
        Arc::new(schema.as_object().unwrap().clone()),
    )
    .annotate(ToolAnnotations::new().read_only(true))
}

fn outside_grant() -> ErrorData {
    ErrorData::invalid_params(
        "Tool is outside the agent grant. Use runtap_search with app.tool if listed. Otherwise check tools/list.",
        None,
    )
}

fn with_account(
    actor: &AuthorizedAgent,
    tool: &str,
    account: &str,
) -> Result<AuthorizedAgent, ErrorData> {
    let (app, _) = tool.split_once('.').ok_or_else(outside_grant)?;
    Ok(actor.select_account(app, account))
}

fn tool_result(value: Value) -> CallToolResult {
    media::tool_result(value)
}

impl Mcp {
    fn tool(
        &self,
        actor: &AuthorizedAgent,
        name: &str,
    ) -> Result<(ToolAccess, ToolInfo), ErrorData> {
        let (app, tool) = name.split_once('.').ok_or_else(outside_grant)?;
        let access = ToolAccess {
            app: app.to_owned(),
            tool: tool.to_owned(),
        };
        let info = self.dispatch.describe(&access).ok_or_else(outside_grant)?;
        self.accounts
            .check_agent_tool(actor, app, tool, Some(info.read_only()))
            .map_err(|_| outside_grant())?;
        if !info.current(&self.accounts, actor, app) {
            return Err(ErrorData::invalid_params(
                format!(
                    "The version changed for {app}. Request access to the current tools with runtap_request."
                ),
                None,
            ));
        }
        Ok((access, info))
    }

    async fn call_published_tool(
        &self,
        actor: &AuthorizedAgent,
        name: &str,
        invocation: Invocation<'_>,
        arguments: JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let (access, info) = self.tool(actor, name)?;
        let has_output_schema = info.definition.output_schema.is_some();
        if http_input::supported(context) {
            return self
                .dispatch
                .http_forms
                .start(self, actor, access, arguments, context)
                .await;
        }
        let parent = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<HttpTraceContext>())
            .copied();
        let invocation = self.invoke(
            actor,
            &access,
            arguments,
            invocation,
            form_input::native(context),
        );
        let outcome = tokio::select! {
            biased;
            _ = context.ct.cancelled() => return Err(ErrorData::internal_error(
                "Invocation cancelled. Check Activity before retrying.", None
            )),
            result = HttpTraceContext::scope(parent, invocation) => result?,
        };
        match outcome {
            ToolOutcome::Completed(value) => {
                Ok(media::tool_result_with_schema(value, has_output_schema).into())
            }
            ToolOutcome::ApprovalRequired(request) => {
                let Ok(url) = url::Url::parse(&request.url(&self.origin)) else {
                    return Ok(tool_result(request.receipt(None)).into());
                };
                let receipt = request.receipt(Some(url.as_str()));
                // The MCP client can display the URL. The signed-in browser makes the decision.
                tokio::select! {
                    biased;
                    _ = context.ct.cancelled() => {}
                    _ = context.peer.elicit_url_with_timeout(
                        "Review this tool request in your Runtap dashboard.",
                        url, request.id, Some(Duration::from_secs(20)),
                    ) => {}
                }
                Ok(tool_result(receipt).into())
            }
        }
    }

    async fn run_batch_item(
        &self,
        actor: &AuthorizedAgent,
        call: workspace::Call,
        invocation: Invocation<'_>,
        parent: Option<HttpTraceContext>,
    ) -> Result<ToolOutcome, ErrorData> {
        let selected = call
            .account
            .map(|account| with_account(actor, &call.tool, &account))
            .transpose()?;
        let item_actor = selected.as_ref().unwrap_or(actor);
        let (access, _) = self.tool(item_actor, &call.tool)?;
        HttpTraceContext::scope(
            parent,
            self.invoke(item_actor, &access, call.input, invocation, None),
        )
        .await
    }

    async fn call_batch(
        &self,
        actor: &AuthorizedAgent,
        calls: Vec<workspace::Call>,
        invocation: Invocation<'_>,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let parent = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<HttpTraceContext>())
            .copied();
        let futures = calls.into_iter().map(|call| async move {
            match self.run_batch_item(actor, call, invocation, parent).await {
                Ok(ToolOutcome::Completed(value)) => json!({ "ok": true, "value": value }),
                Ok(ToolOutcome::ApprovalRequired(request)) => {
                    let url = request.url(&self.origin);
                    let mut receipt = request.receipt(Some(&url));
                    if let Some(obj) = receipt.as_object_mut() {
                        obj.insert("ok".into(), json!(false));
                    }
                    receipt
                }
                Err(error) => {
                    let mut payload = json!({ "message": error.message });
                    if let Some(data) = error.data {
                        payload["data"] = data;
                    }
                    json!({ "ok": false, "error": payload })
                }
            }
        });
        let results = tokio::select! {
            biased;
            _ = context.ct.cancelled() => {
                return Err(ErrorData::internal_error(
                    "Invocation cancelled. Check Activity before retrying.",
                    None,
                ));
            }
            results = futures::future::join_all(futures) => results,
        };
        Ok(tool_result(json!({ "results": results })).into())
    }

    fn actor<'a>(
        &'a self,
        context: &'a RequestContext<RoleServer>,
    ) -> Result<&'a AuthorizedAgent, ErrorData> {
        if let Some(actor) = &self.stdio_actor {
            return Ok(actor);
        }
        context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<AuthorizedAgent>())
            .ok_or_else(|| ErrorData::invalid_params("Agent authorization required", None))
    }

    fn tools(
        &self,
        actor: &AuthorizedAgent,
        app: Option<&str>,
        listing: ToolListing<'_>,
    ) -> Result<AvailableTools, ErrorData> {
        let (grants, modes) = self
            .accounts
            .agent_scope(actor)
            .map_err(|_| ErrorData::internal_error("Tool grants unavailable", None))?;
        let mut selections = BTreeMap::<&str, (BTreeSet<&str>, Option<AppToolMode>)>::new();
        for grant in &grants {
            if app.is_none_or(|app| app == grant.app) {
                selections
                    .entry(&grant.app)
                    .or_default()
                    .0
                    .insert(&grant.tool);
            }
        }
        for scope in &modes {
            if app.is_none_or(|app| app == scope.app) {
                selections.insert(&scope.app, (BTreeSet::new(), Some(scope.mode)));
            }
        }
        let native_scope = !selections.is_empty();
        let mut tools = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        let after = match listing {
            ToolListing::Complete => None,
            ToolListing::Page { after } => after,
        };
        'apps: for (app, (names, mode)) in selections {
            if after.is_some_and(|(earlier, _)| app < earlier) {
                continue;
            }
            let mut selected = self.dispatch.describe_app(app, |name, read_only| {
                after.is_none_or(|cursor| (app, name) > cursor)
                    && mode.map_or_else(|| names.contains(name), |mode| mode.includes(read_only))
            });
            if selected
                .first()
                .is_some_and(|(_, info)| !info.current(&self.accounts, actor, app))
            {
                continue;
            }
            selected.sort_unstable_by(|(a, _), (b, _)| a.tool.cmp(&b.tool));
            for entry in selected {
                if matches!(listing, ToolListing::Page { .. }) {
                    bytes += serde_json::to_vec(&entry.1.definition)
                        .map_err(|_| ErrorData::internal_error("Tool schema unavailable", None))?
                        .len();
                    if !tools.is_empty()
                        && (tools.len() >= TOOL_PAGE_ITEMS || bytes > TOOL_PAGE_BYTES)
                    {
                        more = true;
                        break 'apps;
                    }
                }
                tools.push(entry);
            }
        }
        let current = self
            .accounts
            .agent_scope(actor)
            .map_err(|_| ErrorData::internal_error("Tool grants unavailable", None))?;
        if current != (grants, modes) {
            return Err(ErrorData::invalid_params(
                "Tool access changed. Retry tools/list.",
                None,
            ));
        }
        Ok(AvailableTools {
            tools,
            more,
            native_scope,
        })
    }

    fn skills(
        &self,
        actor: &AuthorizedAgent,
        app: Option<&str>,
    ) -> Result<Vec<PublishedSkill>, ErrorData> {
        let current = || {
            self.tools(actor, app, ToolListing::Complete)
                .map(|available| {
                    available
                        .tools
                        .into_iter()
                        .map(|(access, _)| access)
                        .collect::<Vec<_>>()
                })
        };
        let grants = current()?;
        let mut skills = self.dispatch.skills(&grants, |app, version| {
            self.accounts
                .check_workspace_version(actor, app, version)
                .is_ok()
        });
        if !skills.is_empty() {
            let grants = current()?;
            skills.retain(|skill| skill.is_allowed(&grants));
        }
        Ok(skills)
    }
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        let title = self
            .dispatch
            .workspace
            .as_deref()
            .and_then(workspace::Workspace::title);
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_instructions("Search for the named integration or task with runtap_search if listed. Otherwise use listed tools directly. Request related tools together in one runtap_request. Give the user action_url for setup or approval_url for review, then stop. Never ask for credentials. Check status instead of repeating a write. Use __runtap.execute when available to combine calls. Earlier calls can commit before a pause.")
        .with_server_info(
            Implementation::new("runtap", env!("RUNTAP_VERSION")).with_title(title.as_deref().unwrap_or("Runtap")),
        )
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        let mut info = self.get_info();
        if self.actor(&context).is_ok_and(|actor| {
            self.accounts
                .require_agent_permission(actor, AgentPermission::SubscribeEvents)
                .is_ok()
        }) {
            info.capabilities.extra.insert("events".into(), json!({}));
        }
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        ))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        if context.protocol_version() < Some(ProtocolVersion::V_2026_07_28)
            || !matches!(
                request.method.as_str(),
                "events/list" | "events/subscribe" | "events/unsubscribe"
            )
        {
            return Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            ));
        }
        self.dispatch
            .events()
            .call(self.actor(&context)?, &request.method, request.params)
            .await
            .map(CustomResult)
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let skills = self.skills(self.actor(&context)?, None)?;
        Ok(ListPromptsResult::with_all_items(
            skills.into_iter().map(|skill| skill.prompt).collect(),
        )
        .with_ttl_ms(0))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if request
            .arguments
            .is_some_and(|arguments| !arguments.is_empty())
        {
            return Err(ErrorData::invalid_params("Skills take no arguments", None));
        }
        let unavailable = || ErrorData::invalid_params("Skill unavailable", None);
        let (app, _) = request.name.split_once('.').ok_or_else(unavailable)?;
        let skill = self
            .skills(self.actor(&context)?, Some(app))?
            .into_iter()
            .find(|skill| skill.prompt.name == request.name)
            .ok_or_else(unavailable)?;
        let mut result = GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            skill.instructions,
        )]);
        result.description = skill.prompt.description;
        Ok(result.into())
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let actor = self.actor(&context)?;
        let cursor = request.and_then(|request| request.cursor);
        let after = cursor
            .as_deref()
            .map(|name| {
                name.split_once('.')
                    .filter(|(app, tool)| !app.is_empty() && !tool.is_empty() && name.len() <= 256)
                    .ok_or_else(|| ErrorData::invalid_params("Invalid tool list cursor", None))
            })
            .transpose()?;
        if self
            .accounts
            .workspace_allowed(actor)
            .map_err(|_| outside_grant())?
        {
            let mut tools = workspace::definitions();
            tools.push(approvals::status_tool());
            if self.dispatch.programs().is_some() {
                tools.extend(programs::definitions("app.tool"));
            }
            return Ok(ListToolsResult::with_all_items(tools).with_ttl_ms(0));
        }
        let granted = self.tools(actor, None, ToolListing::Page { after })?;
        let has_native = after.is_none() && !granted.tools.is_empty() && granted.native_scope;
        let may_require_approval = has_native
            && (granted.more || granted.tools.iter().any(|(_, tool)| tool.approval_required));
        let next = granted
            .more
            .then(|| granted.tools.last().unwrap().1.definition.name.to_string());
        let mut tools: Vec<_> = granted
            .tools
            .into_iter()
            .map(|(_, tool)| tool.definition)
            .collect();
        let management = after.is_none() && !tools.is_empty();
        if management {
            let example = tools[0].name.clone();
            tools.push(inspect_tool());
            if self.dispatch.programs().is_some() {
                tools.extend(programs::definitions(&example));
            }
        }
        if management && (may_require_approval || self.dispatch.approvals().can_list_status(actor))
        {
            tools.push(approvals::status_tool());
        }
        if has_native && self.dispatch.background().is_some() {
            if self
                .accounts
                .require_agent_permission(actor, AgentPermission::Schedule)
                .is_ok()
            {
                tools.push(runs::schedule_tool());
            }
            if self
                .accounts
                .require_agent_permission(actor, AgentPermission::ReadRun)
                .is_ok()
            {
                tools.push(runs::status_tool());
            }
        }
        let mut result = ListToolsResult::with_all_items(tools).with_ttl_ms(0);
        result.next_cursor = next;
        Ok(result)
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut actor = self.actor(&context)?;
        let selected;
        let wrapped = request.name == workspace::CALL;
        if wrapped {
            self.workspace(actor)?;
            let parsed: workspace::CallRequest = serde_json::from_value(Value::Object(
                request.arguments.take().unwrap_or_default(),
            ))
            .map_err(|_| {
                ErrorData::invalid_params(
                    "Provide tool as app.tool and input as an object, or calls with 1–16 items.",
                    None,
                )
            })?;
            match parsed {
                workspace::CallRequest::Single(call) => {
                    if let Some(account) = call.account {
                        selected = with_account(actor, &call.tool, &account)?;
                        actor = &selected;
                    }
                    request.name = call.tool.into();
                    request.arguments = Some(call.input);
                }
                workspace::CallRequest::Batch(batch) => {
                    if request.request_state.is_some() || request.input_responses.is_some() {
                        return Err(ErrorData::invalid_params(
                            "Batch calls do not support form resumption.",
                            None,
                        ));
                    }
                    if batch.calls.is_empty() || batch.calls.len() > workspace::MAX_BATCH_CALLS {
                        return Err(ErrorData::invalid_params(
                            "Provide 1–16 items in calls.",
                            None,
                        ));
                    }
                    return self
                        .call_batch(actor, batch.calls, Invocation::Direct, &context)
                        .await;
                }
            }
        }
        if request.request_state.is_some() || request.input_responses.is_some() {
            self.tool(actor, &request.name)?;
            return self
                .dispatch
                .http_forms
                .resume(actor, request, &context)
                .await;
        }
        let name = request.name.as_ref();
        let arguments = request.arguments.unwrap_or_default();
        if wrapped {
            return self
                .call_published_tool(actor, name, Invocation::Direct, arguments, &context)
                .await;
        }
        let result = match name {
            workspace::READ => self.read_workspace(actor, arguments).await?,
            workspace::REQUEST => self.request_workspace(actor, arguments).await?,
            workspace::STATUS => self.workspace_status(actor, arguments)?,
            workspace::SEARCH => self.search_workspace(actor, arguments).await?,
            programs::EXECUTE | programs::RESUME => {
                let result = tokio::select! {
                    biased;
                    _ = context.ct.cancelled() => return Err(ErrorData::internal_error("Program request cancelled.", None)),
                    result = programs::handle(self, actor, name, arguments, form_input::native(&context)) => result?,
                };
                return Ok(result.into());
            }
            INSPECT_TOOL => {
                let name = arguments
                    .get("tool")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty() && arguments.len() == 1)
                    .ok_or_else(|| {
                        ErrorData::invalid_params(
                            "Provide a single tool name from tools/list",
                            None,
                        )
                    })?;
                self.tool(actor, name)?.1.inspect()
            }
            approvals::STATUS_TOOL => {
                let value = self.dispatch.approvals().status(actor, arguments)?;
                return Ok(tool_result(value).into());
            }
            runs::SCHEDULE_TOOL => {
                let (runtime, store) = self.dispatch.background().ok_or_else(outside_grant)?;
                let arguments = runs::ScheduleArgs::parse(arguments)?;
                let (access, _) = self.tool(actor, &arguments.tool)?;
                runs::schedule(self, actor, runtime, store, access, arguments).await?
            }
            runs::STATUS_TOOL => {
                let (runtime, store) = self.dispatch.background().ok_or_else(outside_grant)?;
                runs::status(self, actor, runtime, store, arguments).await?
            }
            _ => {
                return self
                    .call_published_tool(actor, name, Invocation::Direct, arguments, &context)
                    .await;
            }
        };
        Ok(CallToolResult::structured(result).into())
    }
}

pub fn routes(
    accounts: Arc<Accounts>,
    dispatch: Arc<PublishedTools>,
    origin: Arc<str>,
) -> Router<HostState> {
    let mut approval_routes = approvals::routes(dispatch.approvals().clone());
    if let Some(workspace) = &dispatch.workspace {
        approval_routes = approval_routes.merge(
            workspace::routes(workspace.clone()).layer(Extension(dispatch.approvals().clone())),
        );
    }
    let handler = Mcp {
        accounts: accounts.clone(),
        dispatch,
        stdio_actor: None,
        origin,
    };
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(4 * 1024 * 1024)
        .disable_allowed_hosts()
        .disable_allowed_origins();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::<LocalSessionManager>::default(),
        config,
    );
    Router::new()
        .route("/mcp", any(authorize))
        .merge(grants::routes())
        .merge(approval_routes)
        .layer(Extension(service))
        .layer(Extension(accounts))
}

fn request_origin_allowed(headers: &HeaderMap, host: &HostState) -> bool {
    let expected = host.origin().parse::<Uri>().ok();
    let authority = expected
        .as_ref()
        .and_then(Uri::authority)
        .map(|value| value.as_str());
    one_header(headers, header::HOST).is_some_and(|got| Some(got) == authority)
        && (!headers.contains_key(header::ORIGIN)
            || one_header(headers, header::ORIGIN) == Some(host.origin()))
}

async fn authorize(
    State(host): State<HostState>,
    Extension(accounts): Extension<Arc<Accounts>>,
    Extension(service): Extension<StreamableHttpService<Mcp, LocalSessionManager>>,
    mut request: Request,
) -> Response {
    if !request_origin_allowed(request.headers(), &host) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let actor = one_header(request.headers(), header::AUTHORIZATION)
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .and_then(|(_, token)| {
            accounts
                .authenticate_agent(token, &resource(&host), Transport::Http)
                .ok()
        });
    let mut response = if let Some(actor) = actor {
        request.extensions_mut().insert(actor);
        request.headers_mut().remove(header::AUTHORIZATION);
        match service.oneshot(request).await {
            Ok(response) => response.into_response(),
            Err(impossible) => match impossible {},
        }
    } else {
        let challenge = format!(
            "Bearer resource_metadata=\"{}{RESOURCE_METADATA}\", scope=\"{SCOPE}\"",
            host.origin()
        );
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            "Authorize this agent in Runtap. If it was already connected, reconnect it or ask your operator to check access.",
        )
            .into_response()
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
