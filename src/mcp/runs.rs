use std::sync::Arc;

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    access::{AgentPermission, AuthorizedAgent, ToolAccess},
    apps::runtime::{AppRuntime, InvokeAs},
    jobs::{JobError, JobStore, RunIdentity, State, now_millis},
};

use super::{native::invocation_error, outside_grant};

pub(super) const SCHEDULE_TOOL: &str = "__runtap.schedule";
pub(super) const STATUS_TOOL: &str = "__runtap.run";

pub(super) fn schedule_tool() -> Tool {
    tool(
        SCHEDULE_TOOL,
        "Schedule one run of a granted native tool. The grant must remain valid at run time.",
        json!({
            "type":"object", "required":["tool","due_at"], "additionalProperties":false,
            "properties":{
                "tool":{"type":"string","maxLength":256},
                "arguments":{"type":"object"},
                "due_at":{"type":"integer","description":"Run time in UTC milliseconds since the Unix epoch."},
                "approval_required":{"type":"boolean","description":"Ask the operator to approve the run before dispatch."}
            }
        }),
    )
}

pub(super) fn status_tool() -> Tool {
    tool(
        STATUS_TOOL,
        "Read a scheduled tool result using run.id from __runtap.schedule on this connection.",
        json!({
            "type":"object", "required":["id"], "additionalProperties":false,
            "properties":{"id":{"type":"string","maxLength":64}}
        }),
    )
}

fn tool(name: &'static str, description: &'static str, schema: Value) -> Tool {
    Tool::new(
        name,
        description,
        Arc::new(schema.as_object().unwrap().clone()),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScheduleArgs {
    pub tool: String,
    #[serde(default)]
    arguments: JsonObject,
    due_at: i64,
    #[serde(default)]
    approval_required: bool,
}

impl ScheduleArgs {
    pub(super) fn parse(arguments: JsonObject) -> Result<Self, ErrorData> {
        serde_json::from_value(Value::Object(arguments)).map_err(|_| {
            ErrorData::invalid_params(
                "Provide a native tool name, arguments, and due_at in UTC milliseconds.",
                None,
            )
        })
    }
}

pub(super) async fn schedule(
    mcp: &super::Mcp,
    actor: &AuthorizedAgent,
    runtime: &AppRuntime,
    store: &JobStore,
    access: ToolAccess,
    input: ScheduleArgs,
) -> Result<Value, ErrorData> {
    let report = |error| invocation_error(error, &mcp.origin, actor, &access);
    let expires_at = mcp
        .accounts
        .require_agent_permission(actor, AgentPermission::Schedule)
        .map_err(|_| outside_grant())?;
    if input.due_at >= expires_at {
        return Err(ErrorData::invalid_params(
            "Set due_at before this client grant expires, or schedule from the dashboard.",
            Some(json!({"grant_expires_at": expires_at})),
        ));
    }
    let prepared = runtime
        .prepare_invocation(
            &access.app,
            &access.tool,
            Value::Object(input.arguments),
            InvokeAs::Agent(actor.clone()),
            None,
        )
        .await
        .map_err(report)?;
    let identity = RunIdentity::agent(actor);
    let (schedule, approval) = runtime
        .plan_run(
            prepared,
            input.due_at,
            identity.mode(),
            input.approval_required,
        )
        .await
        .map_err(report)?;
    let (store, runtime) = (store.clone(), runtime.clone());
    let summary = tokio::task::spawn_blocking(move || {
        runtime.pin_job_target(schedule.app_id.clone(), schedule.version.clone(), || {
            store.schedule_as(schedule, now_millis(), approval, identity)
        })
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(report)?
    .map_err(|error| match error {
        JobError::Invalid(_) => {
            ErrorData::invalid_params("Check the run time and tool arguments.", None)
        }
        _ => unavailable(),
    })?;
    Ok(receipt(&summary, &mcp.origin))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    id: String,
}

pub(super) async fn status(
    mcp: &super::Mcp,
    actor: &AuthorizedAgent,
    runtime: &AppRuntime,
    store: &JobStore,
    arguments: JsonObject,
) -> Result<Value, ErrorData> {
    let input: StatusArgs = serde_json::from_value(Value::Object(arguments)).map_err(|_| {
        ErrorData::invalid_params("Provide the run ID returned by __runtap.schedule.", None)
    })?;
    if input.id.len() > 64 {
        return Err(run_not_found());
    }
    let (accounts, actor, runtime, store) = (
        mcp.accounts.clone(),
        actor.clone(),
        runtime.clone(),
        store.clone(),
    );
    let job = tokio::task::spawn_blocking(move || {
        store.get_for_agent(&input.id, &actor, &accounts, |target| {
            runtime
                .require_agent_tool_at(&actor, &target.app_id, &target.tool, &target.version)
                .map_err(|_| crate::access::AccountError::Forbidden)
        })
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|error| match error {
        JobError::NotFound => run_not_found(),
        _ => unavailable(),
    })?;
    let mut result = receipt(&job.summary, &mcp.origin);
    result["result"] = json!(job.result);
    result["failure"] = json!(job.failure);
    result["result_omitted"] = json!(job.result_omitted);
    Ok(result)
}

fn receipt(summary: &crate::jobs::JobSummary, origin: &str) -> Value {
    let mut result = json!({"run": summary});
    if summary.state == State::AwaitingApproval {
        result["approval_url"] = json!(format!(
            "{origin}/apps?app={}&view=runs&run={}",
            summary.app_id, summary.id
        ));
    }
    result
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("Scheduled runs are unavailable. Check Activity.", None)
}

fn run_not_found() -> ErrorData {
    ErrorData::invalid_params(
        "Run unavailable for this grant. Use run.id from __runtap.schedule on this connection.",
        None,
    )
}
