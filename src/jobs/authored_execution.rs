use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    access::AccountError,
    apps::{
        StoreError,
        events::ToolOutput,
        runtime::{AppRuntime, InvocationError, StepAccess, WriteDelivery},
    },
    runner::RunnerError,
};

use super::{
    Claim, JobStore, Result,
    authored::{
        AuthoredState, CHILD_STARTED, CheckpointBudget, Deferral, MAX_HISTORY_BYTES, MAX_STEPS,
        Progress, step_receipt,
    },
    now_millis, payload,
    scheduler::persist_transition,
};

const MAX_INTERVAL: u64 = 366 * 24 * 60 * 60 * 1000;
const MAX_RUNTIME: u64 = 8_000;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Replay {
    Next { action: Action },
    Complete { output: Value },
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ExternalReply {
    Complete { output: Value },
    Failed { failed: bool, retryable: bool },
}

#[derive(Deserialize)]
struct Action {
    name: String,
    #[serde(flatten)]
    kind: Step,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Step {
    External {
        #[serde(default)]
        options: Options,
    },
    Query {
        tool: String,
        input: Value,
        #[serde(default)]
        options: Options,
    },
    Mutation {
        tool: String,
        input: Value,
        #[serde(default)]
        options: Options,
    },
    Sleep {
        duration: Interval,
    },
    SleepUntil {
        timestamp: i64,
    },
}

impl Step {
    fn tag(&self) -> &'static str {
        match self {
            Self::Query { .. } => "query",
            Self::Mutation { .. } => "mutation",
            Self::External { .. } => "external",
            Self::Sleep { .. } => "sleep",
            Self::SleepUntil { .. } => "sleepUntil",
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    timeout: Option<Interval>,
    retries: Option<Retries>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Retries {
    limit: u32,
    delay: Interval,
    #[serde(default)]
    backoff: Backoff,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Backoff {
    #[default]
    Constant,
    Linear,
    Exponential,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Interval {
    Milliseconds(f64),
    Text(String),
}

impl Interval {
    fn millis(&self) -> Option<u64> {
        let value = match self {
            Self::Milliseconds(value) => *value,
            Self::Text(value) => {
                let (amount, unit) = value.split_once(' ')?;
                let unit = match unit.trim_end_matches('s') {
                    "millisecond" => 1,
                    "second" => 1_000,
                    "minute" => 60_000,
                    "hour" => 3_600_000,
                    "day" => 86_400_000,
                    "week" => 604_800_000,
                    _ => return None,
                };
                amount.parse::<f64>().ok()? * f64::from(unit)
            }
        };
        (value.is_finite() && (0.0..=MAX_INTERVAL as f64).contains(&value))
            .then_some(value.ceil() as u64)
    }
}

impl Options {
    fn valid(&self) -> bool {
        self.timeout
            .as_ref()
            .is_none_or(|value| value.millis().is_some_and(|time| time > 0))
            && self
                .retries
                .as_ref()
                .is_none_or(|retries| retries.limit <= 12 && retries.delay.millis().is_some())
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(
            self.timeout
                .as_ref()
                .and_then(Interval::millis)
                .unwrap_or(MAX_RUNTIME)
                .min(MAX_RUNTIME),
        )
    }

    fn retry_time(&self, attempts: u32) -> Option<i64> {
        let retries = self
            .retries
            .as_ref()
            .filter(|retries| attempts < retries.limit)?;
        let factor = match retries.backoff {
            Backoff::Constant => 1,
            Backoff::Linear => u64::from(attempts) + 1,
            Backoff::Exponential => 1u64 << attempts,
        };
        let milliseconds = retries
            .delay
            .millis()?
            .saturating_mul(factor)
            .min(MAX_INTERVAL);
        Some(now_millis().saturating_add(milliseconds as i64))
    }
}

pub(super) async fn execute(
    store: JobStore,
    runtime: AppRuntime,
    claim: Claim,
    spec: AuthoredState,
    stop: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let Some((store, claim)) = persist_transition(&stop, (store, claim), |(store, claim)| {
        store.mark_dispatched(claim, now_millis())
    })
    .await?
    else {
        return Ok(());
    };
    let progress = advance(&store, &runtime, &claim, &spec).await;
    persist_transition(&stop, (store, claim), move |(store, claim)| {
        let record =
            |step: &Progress| store.record_authored_progress(claim, spec.history.len(), step);
        if matches!(progress, Progress::Review(_)) {
            let job = &claim.job().summary;
            return match runtime.pin_job_target(job.app_id.clone(), job.version.clone(), || {
                record(&progress)
            }) {
                Ok(result) => result,
                Err(InvocationError::Store(StoreError::Sql(error))) => Err(error.into()),
                Err(InvocationError::Store(StoreError::Io(error))) => Err(error.into()),
                Err(error) => record(&Progress::Fail(reason(&error))),
            };
        }
        record(&progress)?;
        if let Progress::Checkpoint {
            mutation_key: Some(key),
            ..
        } = &progress
        {
            runtime.release_receipt(&claim.job().summary, key);
        }
        Ok(())
    })
    .await?;
    Ok(())
}

pub(super) async fn advance(
    store: &JobStore,
    runtime: &AppRuntime,
    claim: &Claim,
    spec: &AuthoredState,
) -> Progress {
    let key = |name: &str| {
        format!(
            "workflow-{}-{}",
            claim.job().summary.id,
            hex::encode(Sha256::digest(name.as_bytes()))
        )
    };
    let checkpoint = |name: &str,
                      kind: &str,
                      ToolOutput {
                          value: output,
                          sources,
                      },
                      due: i64| {
        let receipt = step_receipt(name, kind, output);
        if payload(&receipt).is_ok_and(|s| s.len() <= spec.remaining_bytes) {
            Progress::Checkpoint {
                due,
                receipt,
                sources,
                mutation_key: (kind == "mutation").then(|| key(name)),
            }
        } else {
            Progress::Fail("checkpoint size")
        }
    };
    if let Some(name) = &spec.pending_mutation {
        match runtime.authored_receipt(claim.job(), key(name)).await {
            Ok(Some(output)) => return checkpoint(name, "mutation", output, now_millis()),
            Ok(None) => {}
            Err(_) => return Progress::Defer(Deferral::Receipt),
        }
    }
    if spec.stopped {
        return Progress::Stopped;
    }
    if spec.child_started {
        return Progress::Fail(CHILD_STARTED);
    }
    let execution = match runtime.authored_execution(store.clone(), claim.clone(), spec) {
        Ok(execution) => execution,
        Err(InvocationError::Store(error)) if error.busy() => {
            return Progress::Defer(Deferral::Busy);
        }
        Err(error) => return Progress::Fail(reason(&error)),
    };
    if spec.review.is_some() != claim.job().approval_bindings.is_some() {
        return Progress::Fail("review unavailable");
    }
    let authority = match execution.authorize() {
        Err(InvocationError::WorkflowStorageUnavailable) => return Progress::Defer(Deferral::Busy),
        result => result,
    };
    let can_finish = spec.review.is_none()
        && spec.history.last().is_some_and(|receipt| {
            matches!(
                receipt["step"]["kind"].as_str(),
                Some("mutation" | "external")
            )
        });
    if let Err(error) = &authority
        && !can_finish
    {
        return Progress::Fail(reason(error));
    }
    let next = match &spec.review {
        Some(action) => action.clone(),
        None => match execution.replay(&spec.history, None).await {
            Ok(replay) => replay.reply,
            Err(InvocationError::Runner(RunnerError::Busy)) => {
                return Progress::Defer(Deferral::Busy);
            }
            Err(InvocationError::Runner(RunnerError::Deadline)) => {
                return Progress::Defer(Deferral::ReplayDeadline);
            }
            Err(error) => return Progress::Fail(reason(&error)),
        },
    };
    let Action { name, kind } = match Replay::deserialize(&next) {
        Ok(Replay::Next { action }) if spec.history.len() < MAX_STEPS => action,
        Ok(Replay::Next { .. }) => return Progress::Fail("step limit"),
        Ok(Replay::Complete { output }) if spec.review.is_none() => {
            return if execution.validate_output(&output).is_ok()
                && payload(&output).is_ok_and(|s| s.len() <= MAX_HISTORY_BYTES - "[]".len())
            {
                Progress::Completed(output)
            } else {
                Progress::Fail("output schema or size")
            };
        }
        _ => return Progress::Fail("workflow response"),
    };
    if spec.review.is_some() && !matches!(kind, Step::Query { .. } | Step::Mutation { .. }) {
        return Progress::Fail("invalid reviewed step");
    }
    if let Some(pending) = &spec.pending_write {
        if *pending != name || !matches!(kind, Step::External { .. }) {
            return Progress::Uncertain;
        }
    } else if name.is_empty()
        || name.len() > 200
        || spec
            .history
            .iter()
            .any(|receipt| receipt["step"]["name"] == name)
    {
        return Progress::Fail("workflow step");
    } else if let Err(error) = store.begin_authored_step(claim, &name) {
        return match error {
            super::JobError::Sql(_) | super::JobError::Io(_) => Progress::Defer(Deferral::Busy),
            _ => Progress::Fail("workflow step"),
        };
    }
    let caller = match authority {
        Ok(caller) => caller,
        Err(error) => return Progress::Fail(reason(&error)),
    };
    let retry_or = |options: &Options, failure| {
        options
            .retry_time(spec.attempts)
            .map_or(failure, Progress::Retry)
    };
    let tag = kind.tag();
    let Some(budget) = CheckpointBudget::for_step(spec.remaining_bytes, &name, tag) else {
        return Progress::Fail("checkpoint size");
    };
    let (tool, input, options, access) = match kind {
        Step::Sleep { duration } => {
            return match duration.millis() {
                Some(wait) => checkpoint(
                    &name,
                    tag,
                    Value::Null.into(),
                    now_millis().saturating_add(wait as i64),
                ),
                None => Progress::Fail("sleep duration"),
            };
        }
        Step::SleepUntil { timestamp } => {
            let now = now_millis();
            if timestamp < 0 || timestamp.saturating_sub(now) > MAX_INTERVAL as i64 {
                return Progress::Fail("sleep timestamp");
            }
            return checkpoint(&name, tag, Value::Null.into(), timestamp.max(now));
        }
        Step::External { options } => {
            if !options.valid() {
                return Progress::Fail("step options");
            }
            let key = key(&name);
            let output = execution
                .replay(
                    &spec.history,
                    Some((&name, &key, caller, options.timeout())),
                )
                .await;
            return match output {
                Ok(replay) => match serde_json::from_value::<ExternalReply>(replay.reply) {
                    Ok(ExternalReply::Failed {
                        failed: true,
                        retryable,
                    }) => {
                        let failure = match replay.delivery {
                            WriteDelivery::Refused(_) => return Progress::ExternalRefusal,
                            WriteDelivery::Unconfirmed => Progress::Uncertain,
                            WriteDelivery::Acknowledged => Progress::Fail("external step"),
                        };
                        if retryable {
                            retry_or(&options, failure)
                        } else {
                            failure
                        }
                    }
                    _ if replay.delivery == WriteDelivery::Unconfirmed => {
                        retry_or(&options, Progress::Uncertain)
                    }
                    Ok(ExternalReply::Complete { output }) => {
                        checkpoint(&name, tag, output.into(), now_millis())
                    }
                    _ => Progress::Fail("external step response"),
                },
                Err(
                    InvocationError::Runner(RunnerError::Busy)
                    | InvocationError::WorkflowStorageUnavailable,
                ) => Progress::Defer(Deferral::Busy),
                Err(InvocationError::ProviderStatus { .. }) => Progress::ExternalRefusal,
                Err(InvocationError::Uncertain) => retry_or(&options, Progress::Uncertain),
                _ => retry_or(&options, Progress::Fail("external step")),
            };
        }
        Step::Query {
            tool,
            input,
            options,
        } => (tool, input, options, StepAccess::Query),
        Step::Mutation {
            tool,
            input,
            options,
        } => (tool, input, options, StepAccess::Mutation(budget)),
    };
    if !options.valid() {
        return Progress::Fail("step options");
    }
    if super::scheduled_payload(&input).is_err() {
        return Progress::Fail("step input too large or deeply nested");
    }
    let (error, retryable) = match execution
        .tool(caller, tool, input, access, key(&name), options.timeout())
        .await
    {
        Ok(output) => return checkpoint(&name, tag, output, now_millis()),
        Err(InvocationError::Refused(cause)) => (*cause, false),
        Err(error) => (error, true),
    };
    let failed = |reason| {
        if retryable {
            retry_or(&options, Progress::Fail(reason))
        } else {
            Progress::Fail(reason)
        }
    };
    match error {
        InvocationError::Runner(RunnerError::Busy)
        | InvocationError::WorkflowStorageUnavailable => Progress::Defer(Deferral::Busy),
        InvocationError::Store(error) if retryable && error.busy() => {
            Progress::Defer(Deferral::Busy)
        }
        InvocationError::CheckpointLimit => Progress::Fail("checkpoint size"),
        InvocationError::WorkflowCredentialsChanged => failed("account access changed"),
        InvocationError::Store(StoreError::IncompatibleMigrations) => {
            Progress::Fail("app schema changed")
        }
        InvocationError::ApprovalRequired if claim.job().identity.subject().is_some() => {
            if payload(&next).is_ok() {
                Progress::Review(next)
            } else {
                Progress::Fail("review size")
            }
        }
        InvocationError::Store(StoreError::StaleVersion) if spec.review.is_some() => {
            Progress::Fail(reason(&error))
        }
        InvocationError::Account(AccountError::StaleApproval)
        | InvocationError::ApprovalRequired
        | InvocationError::ApprovalDenied
        | InvocationError::Forbidden
        | InvocationError::Input => Progress::Fail(reason(&error)),
        _ => failed("app operation"),
    }
}

fn reason(error: &InvocationError) -> &'static str {
    match error {
        InvocationError::Forbidden => "access denied",
        InvocationError::Account(_) => "account access changed",
        InvocationError::Store(_) | InvocationError::Undeployed => "app version unavailable",
        InvocationError::Input => "invalid input",
        InvocationError::ApprovalRequired => "approval required",
        InvocationError::ApprovalDenied => "approval policy denied the input",
        _ => "workflow execution",
    }
}
