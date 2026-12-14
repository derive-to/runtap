use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rmcp::{
    ErrorData,
    model::{CallToolResult, JsonObject, Tool},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, Semaphore, watch},
    time::{Instant, sleep, timeout},
};

use crate::{
    access::{AppToolScope, AuthorizedAgent, ToolAccess, random_secret},
    runner::{Capabilities, CapabilityRequest, CapabilityResult, RunnerError},
};

use super::{Mcp, ToolInfo, ToolListing, ToolOutcome};

pub(super) const EXECUTE: &str = "__runtap.execute";
pub(super) const RESUME: &str = "__runtap.resume";
const MAX_SOURCE: usize = 32 * 1024;
const MAX_CALLS: usize = 16;
const MAX_TOOL_NAME: usize = 256;
const MAX_TOOLS: usize = 512;
const MAX_RECEIPTS: usize = 32;
const MAX_OUTPUT: usize = 48 * 1024;
const ACTIVE_TIME: Duration = Duration::from_secs(22);
const LIFETIME: Duration = Duration::from_secs(15 * 60);
const RECEIPT_LIFETIME: Duration = Duration::from_secs(20 * 60);
type Scope = (Vec<ToolAccess>, Vec<AppToolScope>);

#[derive(Clone)]
enum Progress {
    Running,
    Waiting(Value),
    Done(Value),
    Failed(String, Vec<Value>),
}

impl Progress {
    fn terminal(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(..))
    }
}

struct Receipt {
    created: Instant,
    actor: AuthorizedAgent,
    scope: Arc<Scope>,
    progress: watch::Receiver<Progress>,
    resume: Arc<Notify>,
    cancel: watch::Sender<bool>,
    calls: Arc<Mutex<Vec<Value>>>,
}

pub(super) struct Programs {
    receipts: Mutex<BTreeMap<String, Receipt>>,
    slots: Arc<Semaphore>,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            receipts: Mutex::default(),
            slots: Arc::new(Semaphore::new(2)),
        }
    }
}

pub(super) fn definitions(example: &str) -> [Tool; 2] {
    [
        Tool::new(
            EXECUTE,
            "Combine up to 16 granted calls in JavaScript. Pass tools to check and limit access before starting. Use await tools.call('app.tool', input, optionalAccountId), tools.search(query) or tools.describe(name). Return only needed data. Resume approvals with __runtap.resume. Earlier writes may have committed.",
            Arc::new(json!({
                "type":"object", "required":["code"], "additionalProperties":false,
                "properties":{
                    "code":{"type":"string", "description":format!("Use exact app.tool names with dots, even if your client shows underscores. Example: return await tools.describe({})", json!(example)), "minLength":1, "maxLength":MAX_SOURCE},
                    "tools":{"type":"array", "description":format!("Optional allowlist of app.tool names, e.g. {example}"), "minItems":1, "maxItems":MAX_CALLS, "uniqueItems":true,
                        "items":{"type":"string", "minLength":1, "maxLength":MAX_TOOL_NAME}},
                },
            }).as_object().unwrap().clone()),
        ),
        Tool::new(RESUME, "Read, continue or cancel a program. Use its original program ID.", Arc::new(json!({
            "type":"object", "required":["id"], "additionalProperties":false,
            "properties":{"id":{"type":"string","maxLength":64},"cancel":{"type":"boolean"}},
        }).as_object().unwrap().clone())),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    code: String,
}

fn declared_tools(
    mcp: &Mcp,
    actor: &AuthorizedAgent,
    input: Value,
) -> Result<Vec<String>, ErrorData> {
    let invalid = || {
        ErrorData::invalid_params(
            "Provide 1–16 distinct tool names granted to this connection.",
            None,
        )
    };
    let tools: Vec<String> = serde_json::from_value(input).map_err(|_| invalid())?;
    if !(1..=MAX_CALLS).contains(&tools.len()) {
        return Err(invalid());
    }
    for (index, name) in tools.iter().enumerate() {
        if name.is_empty() || name.len() > MAX_TOOL_NAME || tools[..index].contains(name) {
            return Err(invalid());
        }
        let (_, info) = mcp.tool(actor, name)?;
        if info.definition.name.as_ref() != name {
            return Err(invalid());
        }
    }
    Ok(tools)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    id: String,
    #[serde(default)]
    cancel: bool,
}

#[derive(Default)]
struct PendingLaunch(Option<watch::Sender<bool>>);

impl Drop for PendingLaunch {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.send_replace(true);
        }
    }
}

pub(super) async fn handle(
    mcp: &Mcp,
    actor: &AuthorizedAgent,
    name: &str,
    mut arguments: JsonObject,
    forms: Option<Arc<dyn crate::elicitation::FormDelivery>>,
) -> Result<CallToolResult, ErrorData> {
    let (registry, runner) = mcp.dispatch.programs().ok_or_else(unavailable)?;
    let scope = Arc::new(mcp.accounts.agent_scope(actor).map_err(|_| unavailable())?);
    if scope.0.is_empty() && scope.1.is_empty() {
        if name == EXECUTE && mcp.workspace(actor).is_ok() {
            return Err(ErrorData::invalid_params(
                "No granted tools. Find tools with runtap_search and request access with runtap_request.",
                None,
            ));
        }
        return Err(unavailable());
    }
    let mut launch = PendingLaunch::default();
    let (id, mut progress, summary) = if name == EXECUTE {
        let declared = arguments.remove("tools");
        let input_clock = crate::elicitation::FormClock::default();
        let pending_input = forms.as_ref().map(|_| input_clock.subscribe());
        let forms = forms.map(|delivery| {
            Arc::new(ProgramForms {
                delivery,
                clock: input_clock,
            }) as Arc<dyn crate::elicitation::FormDelivery>
        });
        let source: Source = serde_json::from_value(Value::Object(arguments)).map_err(|_| {
            ErrorData::invalid_params("Provide a JavaScript function body as code.", None)
        })?;
        if source.code.trim().is_empty() || source.code.len() > MAX_SOURCE {
            return Err(ErrorData::invalid_params(
                "Program source must be 1–32 KiB.",
                None,
            ));
        }
        let declared = declared
            .map(|input| declared_tools(mcp, actor, input))
            .transpose()?;
        let tools = match &declared {
            Some(tools) => tools.clone(),
            None => mcp
                .tools(actor, None, ToolListing::Complete)?
                .tools
                .into_iter()
                .take(MAX_TOOLS)
                .map(|(_, tool)| tool.definition.name.to_string())
                .collect(),
        };
        let permit = registry.slots.clone().try_acquire_owned().map_err(|_| {
            ErrorData::internal_error(
                "Two programs are already running. Resume an existing program or try later.",
                None,
            )
        })?;
        let id = random_secret().map_err(|_| unavailable())?;
        let (sender, progress) = watch::channel(Progress::Running);
        let resume = Arc::new(Notify::new());
        let (cancel, mut cancelled) = watch::channel(false);
        let summary = Arc::new(Mutex::new(Vec::new()));
        {
            let mut receipts = registry.receipts.lock().map_err(|_| unavailable())?;
            receipts.retain(|_, entry| entry.created.elapsed() < RECEIPT_LIFETIME);
            if receipts.values().any(|entry| {
                entry.actor.principal().subject() == actor.principal().subject()
                    && !entry.progress.borrow().terminal()
            }) {
                return Err(ErrorData::invalid_params(
                    "You already have an active program. Resume or cancel it first.",
                    None,
                ));
            }
            if receipts.len() >= MAX_RECEIPTS {
                let old = receipts
                    .iter()
                    .filter(|(_, entry)| entry.progress.borrow().terminal())
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(id, _)| id.clone());
                receipts.remove(&old.ok_or_else(unavailable)?);
            }
            receipts.insert(
                id.clone(),
                Receipt {
                    created: Instant::now(),
                    actor: actor.clone(),
                    scope: scope.clone(),
                    progress: progress.clone(),
                    resume: resume.clone(),
                    cancel: cancel.clone(),
                    calls: summary.clone(),
                },
            );
        }
        mcp.dispatch
            .approvals()
            .open_program(&id)
            .map_err(|_| unavailable())?;
        launch.0 = Some(cancel);
        let calls = Arc::new(ProgramCalls {
            mcp: mcp.clone(),
            actor: actor.clone(),
            id: id.clone(),
            scope: scope.clone(),
            sender,
            resume,
            count: AtomicUsize::new(0),
            declared,
            serial: tokio::sync::Mutex::new(()),
            summary: summary.clone(),
            forms,
        });
        let expiry = progress.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let deadline = async {
                tokio::select! {
                    _ = expiry_for(expiry, pending_input) => (),
                    _ = cancelled.wait_for(|cancel| *cancel) => (),
                }
            };
            let result = runner
                .run_program(&source.code, &tools, calls.clone(), deadline)
                .await;
            if calls
                .mcp
                .dispatch
                .approvals()
                .close_program(&calls.actor, &calls.id)
                .is_err()
            {
                eprintln!("runtap: could not close a program's pending approvals");
            }
            let summary = calls
                .summary
                .lock()
                .map(|calls| calls.clone())
                .unwrap_or_default();
            let ended = match result {
                Ok(value) if value["error"].is_string() => {
                    Progress::Failed(value["error"].as_str().unwrap_or_default().into(), summary)
                }
                Ok(value) => {
                    let output = json!({"result":value["result"],"calls":summary});
                    if serde_json::to_vec(&output).is_ok_and(|bytes| bytes.len() <= MAX_OUTPUT) {
                        Progress::Done(output)
                    } else {
                        Progress::Failed("Program result exceeded 48 KiB.".into(), summary)
                    }
                }
                Err(RunnerError::Deadline) if *cancelled.borrow() => {
                    Progress::Failed("Program cancelled.".into(), summary)
                }
                Err(RunnerError::Deadline) => {
                    Progress::Failed("Program exceeded its time limit.".into(), summary)
                }
                Err(RunnerError::ProgramMemory) => {
                    Progress::Failed("Program exceeded its memory budget.".into(), summary)
                }
                Err(_) => Progress::Failed(
                    "The isolated program could not run. Check its JavaScript and result size."
                        .into(),
                    summary,
                ),
            };
            calls.sender.send_replace(ended);
        });
        (id, progress, summary)
    } else {
        let input: Resume =
            serde_json::from_value(Value::Object(arguments)).map_err(|_| unavailable())?;
        let registry = registry.receipts.lock().map_err(|_| unavailable())?;
        let entry = registry.get(&input.id).ok_or_else(unavailable)?;
        if entry.created.elapsed() >= RECEIPT_LIFETIME
            || entry.actor.grant_id() != actor.grant_id()
            || entry.actor.principal().subject() != actor.principal().subject()
            || entry.scope != scope
        {
            return Err(unavailable());
        }
        if input.cancel {
            let closed = mcp.dispatch.approvals().close_program(actor, &input.id);
            entry.cancel.send_replace(true);
            closed.map_err(|_| unavailable())?;
        } else if matches!(*entry.progress.borrow(), Progress::Waiting(_)) {
            entry.resume.notify_one();
        }
        (input.id, entry.progress.clone(), entry.calls.clone())
    };
    if name == RESUME && matches!(*progress.borrow(), Progress::Waiting(_)) {
        let _ = timeout(
            Duration::from_secs(2),
            progress.wait_for(|state| !matches!(state, Progress::Waiting(_))),
        )
        .await;
    }
    let _ = timeout(
        ACTIVE_TIME,
        progress.wait_for(|state| !matches!(state, Progress::Running)),
    )
    .await;
    if mcp.accounts.agent_scope(actor).ok().as_ref() != Some(scope.as_ref()) {
        return Err(unavailable());
    }
    let state = progress.borrow().clone();
    let value = match state {
        Progress::Running => {
            json!({"status":"running","calls":summary.lock().map(|list| list.clone()).unwrap_or_default()})
        }
        Progress::Waiting(receipt) => json!({"status":"approval_required","approval":receipt,
            "calls":summary.lock().map(|list| list.clone()).unwrap_or_default()}),
        Progress::Done(value) => {
            json!({"status":"completed","result":value["result"],"calls":value["calls"]})
        }
        Progress::Failed(message, calls) => {
            json!({"status":"failed","error":message,"calls":calls})
        }
    };
    let failed = value["status"] == "failed";
    let mut value = value;
    value["program_id"] = json!(id);
    let mut response = CallToolResult::structured(value);
    response.is_error = Some(failed);
    launch.0 = None;
    Ok(response)
}

fn unavailable() -> ErrorData {
    ErrorData::invalid_params("Program unavailable for this grant.", None)
}

async fn expiry_for(
    mut progress: watch::Receiver<Progress>,
    mut input: Option<watch::Receiver<bool>>,
) {
    let _ = timeout(LIFETIME, async move {
        let mut active = ACTIVE_TIME;
        loop {
            let running = matches!(*progress.borrow_and_update(), Progress::Running);
            let waiting = input
                .as_mut()
                .is_some_and(|input| *input.borrow_and_update());
            let at = Instant::now();
            let changed = async {
                tokio::select! {
                    result = progress.changed() => result,
                    result = async {
                        match &mut input {
                            Some(input) => input.changed().await,
                            None => std::future::pending().await,
                        }
                    } => result,
                }
            };
            if running && !waiting {
                if !matches!(timeout(active, changed).await, Ok(Ok(()))) {
                    return;
                }
                active = active.saturating_sub(at.elapsed());
            } else if changed.await.is_err() {
                return;
            }
        }
    })
    .await;
}

struct ProgramForms {
    clock: crate::elicitation::FormClock,
    delivery: Arc<dyn crate::elicitation::FormDelivery>,
}

impl crate::elicitation::FormDelivery for ProgramForms {
    fn ask(&self, prompt: crate::elicitation::Prompt) -> crate::elicitation::WaitForInput<'_> {
        Box::pin(async move {
            let _waiting = self.clock.pause();
            self.delivery.ask(prompt).await
        })
    }
}

struct ProgramCalls {
    forms: Option<Arc<dyn crate::elicitation::FormDelivery>>,
    mcp: Mcp,
    actor: AuthorizedAgent,
    id: String,
    scope: Arc<Scope>,
    sender: watch::Sender<Progress>,
    resume: Arc<Notify>,
    count: AtomicUsize,
    declared: Option<Vec<String>>,
    serial: tokio::sync::Mutex<()>,
    summary: Arc<Mutex<Vec<Value>>>,
}

impl ProgramCalls {
    fn scoped(&self) -> bool {
        self.mcp.accounts.agent_scope(&self.actor).ok().as_ref() == Some(self.scope.as_ref())
    }

    fn allows(&self, tool: &str) -> bool {
        self.declared
            .as_ref()
            .is_none_or(|names| names.iter().any(|name| name == tool))
    }

    fn tool(&self, name: &str) -> Result<(ToolAccess, ToolInfo), ErrorData> {
        if !self.allows(name) {
            return Err(ErrorData::invalid_params(
                "Tool is outside the program's declared tools.",
                None,
            ));
        }
        self.mcp.tool(&self.actor, name)
    }

    async fn dispatch(
        &self,
        tool: &str,
        input: JsonObject,
        account: Option<String>,
    ) -> Result<Value, ErrorData> {
        let (access, _) = self.tool(tool)?;
        let selected = account
            .map(|id| super::with_account(&self.actor, tool, &id))
            .transpose()?;
        let outcome = self
            .mcp
            .invoke(
                selected.as_ref().unwrap_or(&self.actor),
                &access,
                input,
                super::Invocation::Program(&self.id),
                self.forms.clone(),
            )
            .await?;
        match outcome {
            ToolOutcome::Completed(value) => Ok(value),
            ToolOutcome::ApprovalRequired(request) => {
                let url = request.url(&self.mcp.origin);
                self.sender
                    .send_replace(Progress::Waiting(request.receipt(Some(&url))));
                let result = self.approved_result(&request.id).await;
                self.sender.send_replace(Progress::Running);
                result
            }
        }
    }

    async fn approved_result(&self, id: &str) -> Result<Value, ErrorData> {
        let args = JsonObject::from_iter([("approval_id".into(), json!(id))]);
        loop {
            if timeout(Duration::from_secs(10), self.resume.notified())
                .await
                .is_err()
            {
                if !self.scoped() {
                    return Err(unavailable());
                }
                continue;
            }
            if let Some(result) = self.try_approved_result(&args).await? {
                return Ok(result);
            }
        }
    }

    async fn try_approved_result(&self, args: &JsonObject) -> Result<Option<Value>, ErrorData> {
        loop {
            if !self.scoped() {
                return Err(unavailable());
            }
            let receipt = self
                .mcp
                .dispatch
                .approvals()
                .status(&self.actor, args.clone())?;
            match receipt["status"].as_str() {
                Some("succeeded") => {
                    return receipt.get("result").cloned().map(Some).ok_or_else(|| {
                        ErrorData::internal_error(
                            "The approved tool ran. Its result was too large to retain.",
                            None,
                        )
                    });
                }
                Some("waiting") => return Ok(None),
                Some("running") => sleep(Duration::from_millis(250)).await,
                Some("uncertain") => {
                    return Err(ErrorData::internal_error(
                        "The approved call has an uncertain outcome. Read Activity before retrying.",
                        None,
                    ));
                }
                _ => {
                    return Err(ErrorData::invalid_params(
                        "The requested tool was not approved or did not complete.",
                        None,
                    ));
                }
            }
        }
    }

    async fn call_tool(
        &self,
        tool: &str,
        input: JsonObject,
        account: Option<String>,
    ) -> Result<Value, ErrorData> {
        if self.count.fetch_add(1, Ordering::Relaxed) >= MAX_CALLS {
            return Err(ErrorData::invalid_params(
                "Program tool call limit reached.",
                None,
            ));
        }
        let _serial = self.serial.lock().await;
        if !self.scoped() {
            return Err(unavailable());
        }
        let index = {
            let mut summary = self.summary.lock().map_err(|_| unavailable())?;
            let index = summary.len();
            summary.push(json!({"tool":tool,"status":"outcome_unknown"}));
            index
        };
        let result = self.dispatch(tool, input, account).await;
        if let Ok(mut summary) = self.summary.lock() {
            summary[index]["status"] = json!(if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            });
        }
        result
    }

    fn search(&self, query: &str) -> Result<Value, ErrorData> {
        let mut tools = self
            .mcp
            .tools(&self.actor, None, ToolListing::Complete)?
            .tools;
        tools.retain(|(_, tool)| self.allows(&tool.definition.name));
        let search = crate::catalog::search::Query::new(
            query,
            tools.iter().map(|(access, _)| access.app.as_str()),
        );
        if let Some((app, key)) = search.qualified {
            tools.retain(|(access, _)| access.app.eq_ignore_ascii_case(app));
            let exact = crate::catalog::search::exact_tool(
                key,
                tools.iter().map(|(access, _)| access.tool.as_str()),
            )
            .map(str::to_owned);
            tools.retain(|(access, _)| Some(&access.tool) == exact.as_ref());
        } else if search.unknown_app {
            return Ok(json!([]));
        } else if !search.browse() {
            tools.retain(|(_, tool)| {
                let name = &tool.definition.name;
                let description = tool.definition.description.as_deref().unwrap_or_default();
                search.matches(&format!("{name} {description}"))
            });
            tools.sort_by_key(|(access, _)| {
                (
                    access.tool != query.trim(),
                    !access.tool.eq_ignore_ascii_case(query.trim()),
                )
            });
        }
        let matched = tools
            .into_iter()
            .map(|(_, tool)| tool.definition)
            .take(32)
            .map(|tool| json!({"name":tool.name,"description":tool.description}))
            .collect::<Vec<_>>();
        Ok(json!(matched))
    }
}

impl Capabilities for ProgramCalls {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            if !self.scoped() {
                return Err(RunnerError::CapabilityRefused);
            }
            let result = match request {
                CapabilityRequest::ProgramCall {
                    tool,
                    input,
                    account,
                } => self.call_tool(&tool, input, account).await,
                CapabilityRequest::ProgramSearch { query } => self.search(&query),
                CapabilityRequest::ProgramDescribe { tool } => {
                    self.tool(&tool).map(|(_, info)| info.inspect())
                }
                _ => return Err(RunnerError::CapabilityRefused),
            };
            Ok(match result {
                Ok(value) => json!({"value":value}),
                Err(error) => json!({"error":error.message}),
            })
        })
    }
}
