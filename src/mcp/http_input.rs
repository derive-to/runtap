use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rmcp::{
    ErrorData, RoleServer,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ElicitRequest,
        ElicitRequestParams, InputRequest, InputRequiredResult, JsonObject, ProtocolVersion,
    },
    service::RequestContext,
};
use serde_json::Value;
use tokio::sync::{Notify, watch};

use crate::{
    access::{AuthorizedAgent, ToolAccess, random_secret},
    elicitation::{Answer, FormDelivery, FormError, Prompt, WaitForInput},
};

use super::{Mcp, ToolOutcome, form_input::PromptSlot};

const STATE_TTL: Duration = Duration::from_secs(110);

#[derive(Default)]
pub(super) struct HttpForms(Mutex<BTreeMap<String, Arc<Exchange>>>);

#[derive(Clone)]
enum Progress {
    Running,
    Prompt(String, Prompt),
    Done(Result<CallToolResult, ErrorData>),
}

struct Exchange {
    account: Option<String>,
    subject: String,
    grant: String,
    tool: String,
    input: JsonObject,
    created: Instant,
    state: watch::Sender<Progress>,
    slot: PromptSlot,
    cancel: Notify,
}

impl Exchange {
    fn answer(&self, responses: Option<BTreeMap<String, Value>>) -> Result<(), ErrorData> {
        let mut pending = self.slot.lock().map_err(|_| unavailable())?;
        let current = pending.as_ref().ok_or_else(unavailable)?;
        let mut responses = responses.ok_or_else(invalid_answer)?;
        let mut response = responses.remove(&current.id).ok_or_else(invalid_answer)?;
        if let Some(fields) = response.as_object_mut() {
            fields.remove("_meta");
        }
        let answer = serde_json::from_value::<Answer>(response)
            .ok()
            .filter(|answer| responses.is_empty() && current.prompt.check(answer).is_ok())
            .ok_or(FormError::InvalidResponse);
        let sender = pending.take().ok_or_else(unavailable)?.answer;
        self.state.send_replace(Progress::Running);
        sender.send(answer).map_err(|_| unavailable())
    }

    fn same_call(&self, actor: &AuthorizedAgent, tool: &str, input: &JsonObject) -> bool {
        self.subject == actor.principal().subject()
            && self.grant == actor.grant_id()
            && self.tool == tool
            && self.account.as_deref()
                == tool
                    .split_once('.')
                    .and_then(|(app, _)| actor.selected_account(app))
            && &self.input == input
            && self.created.elapsed() < STATE_TTL
    }
}

impl FormDelivery for Exchange {
    fn ask(&self, prompt: Prompt) -> WaitForInput<'_> {
        Box::pin(super::form_input::ask(&self.slot, prompt, |pending| {
            self.state.send_replace(match pending {
                Some(current) => Progress::Prompt(current.id.clone(), current.prompt.clone()),
                None => Progress::Running,
            });
        }))
    }
}

pub(super) fn supported(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        && context
            .client_capabilities()
            .and_then(|caps| caps.elicitation)
            .is_some_and(|caps| caps.form.is_some() || caps.url.is_none())
}

impl HttpForms {
    pub(super) async fn start(
        &self,
        mcp: &Mcp,
        actor: &AuthorizedAgent,
        access: ToolAccess,
        arguments: JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let id = random_secret().map_err(|_| unavailable())?;
        let exchange = Arc::new(Exchange {
            account: actor.selected_account(&access.app).map(str::to_owned),
            subject: actor.principal().subject().into(),
            grant: actor.grant_id().into(),
            tool: format!("{}.{}", access.app, access.tool),
            input: arguments.clone(),
            created: Instant::now(),
            state: watch::channel(Progress::Running).0,
            slot: PromptSlot::default(),
            cancel: Notify::new(),
        });
        {
            let mut active = self.0.lock().map_err(|_| unavailable())?;
            active.retain(|_, entry| entry.created.elapsed() < STATE_TTL);
            if active.len() >= 32 {
                return Err(ErrorData::internal_error(
                    "Too many tool invocations are waiting for input.",
                    None,
                ));
            }
            active.insert(id.clone(), exchange.clone());
        }
        let task = exchange.clone();
        let mcp = mcp.clone();
        let actor = actor.clone();
        let has_output_schema = mcp
            .tool(&actor, &format!("{}.{}", access.app, access.tool))
            .is_ok_and(|(_, info)| info.definition.output_schema.is_some());
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = task.cancel.notified() => Err(unavailable()),
                result = mcp.invoke(&actor, &access, arguments, super::Invocation::Direct, Some(task.clone())) => {
                    result.map(|outcome| match outcome {
                        ToolOutcome::Completed(value) => {
                            super::media::tool_result_with_schema(value, has_output_schema)
                        }
                        ToolOutcome::ApprovalRequired(request) => {
                            let url = request.url(&mcp.origin);
                            super::tool_result(request.receipt(Some(&url)))
                        }
                    })
                }
            };
            task.state.send_replace(Progress::Done(result));
        });
        self.wait(&id, exchange, context).await
    }

    pub(super) async fn resume(
        &self,
        actor: &AuthorizedAgent,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let id = request.request_state.ok_or_else(unavailable)?;
        let entry = self
            .0
            .lock()
            .map_err(|_| unavailable())?
            .get(&id)
            .cloned()
            .ok_or_else(unavailable)?;
        if !supported(context)
            || !entry.same_call(actor, &request.name, &request.arguments.unwrap_or_default())
        {
            return Err(unavailable());
        }
        entry.answer(request.input_responses)?;
        self.wait(&id, entry, context).await
    }

    async fn wait(
        &self,
        id: &str,
        entry: Arc<Exchange>,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut progress = entry.state.subscribe();
        let next = tokio::select! {
            biased;
            _ = context.ct.cancelled() => {
                entry.cancel.notify_one();
                self.0.lock().map_err(|_| unavailable())?.remove(id);
                return Err(unavailable());
            }
            next = progress.wait_for(|progress| !matches!(progress, Progress::Running)) => next.map_err(|_| unavailable())?.clone(),
        };
        match next {
            Progress::Prompt(prompt_id, prompt) => {
                let request = InputRequest::Elicitation(ElicitRequest::new(
                    ElicitRequestParams::FormElicitationParams {
                        meta: None,
                        requested_schema: prompt.wire_schema().map_err(|_| invalid_answer())?,
                        message: prompt.message,
                    },
                ));
                Ok(InputRequiredResult::new(
                    Some(BTreeMap::from([(prompt_id, request)])),
                    Some(id.to_owned()),
                )
                .into())
            }
            Progress::Done(result) => {
                self.0.lock().map_err(|_| unavailable())?.remove(id);
                result.map(Into::into)
            }
            Progress::Running => Err(unavailable()),
        }
    }
}

fn unavailable() -> ErrorData {
    ErrorData::invalid_params(
        "This input request expired or belongs to a different tool call.",
        None,
    )
}

fn invalid_answer() -> ErrorData {
    ErrorData::invalid_params("The answer does not match the waiting form.", None)
}
