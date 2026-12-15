pub(crate) mod web;
use crate::access::ResultSources;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::Notify;
pub(crate) use web::{
    plan::{activate_workflow, review_workflow},
    workspace_control, workspace_schedule, workspace_schedules,
};

pub(crate) mod authored;
mod authored_execution;
mod cadence;
pub(crate) mod declared;
pub(crate) use declared::DeclaredSchedule;
mod identity;
mod impact;
pub(crate) mod managed_hooks;
mod recovery;
mod recurring;
mod scheduler;
pub(crate) mod selections;
mod webhooks;
mod workflows;
pub(crate) use authored::{
    AuthoredListInput, AuthoredPage, AuthoredRun, AuthoredStart, AuthoredStartInput,
};
pub use cadence::Cadence;
pub use identity::{RunIdentity, RunMode};
pub(crate) use impact::DeploymentKind;
pub use impact::{AffectedTool, AffectedWork, DeploymentImpact};
pub use recovery::Recovered;
pub use recurring::RecurringSchedule;
pub use scheduler::Scheduler;
pub use webhooks::{IssuedWebhook, Webhook, WebhookDelivery, WebhookRequest, WebhookTarget};
pub use workflows::{Workflow, WorkflowOwner, WorkflowRequest, WorkflowState, WorkflowStep};

const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
const MAX_SCHEDULED_INPUT: usize = 240 * 1024;
const MAX_PAYLOAD_DEPTH: usize = 96;
const LOCAL_RETRY_DELAY_MS: i64 = 1000;
const MAX_LOCAL_DEFERRALS: i64 = 3;
const FIELDS: &str = "id, app_id, version, tool, effect, due_at, created_at, state, claimed_at, dispatched_at, finished_at, input, result, failure, result_omitted,
    approval_bindings,subject,grant_id,workflow,selected_accounts,source_accounts,
    (SELECT scope FROM authored_workflow_runs WHERE job=scheduled_jobs.id) AS authored_scope, pending_inputs IS NOT NULL AS waiting_for_input,
    CASE WHEN state='failed' THEN (SELECT status FROM provider_failures WHERE job=scheduled_jobs.id) END AS provider_status";
const SUMMARY_FIELDS: &str = "id, app_id, version, tool, effect, due_at, created_at, state, claimed_at, dispatched_at, finished_at, pending_inputs IS NOT NULL AS waiting_for_input,
    CASE WHEN state='failed' THEN (SELECT status FROM provider_failures WHERE job=scheduled_jobs.id) END AS provider_status";
const CANCEL_JOB: &str =
    "UPDATE scheduled_jobs SET state='cancelled',finished_at=?2,generation=generation+1
    WHERE id=coalesce((SELECT stored_id FROM job_reviews WHERE id=?1),?1)
    AND state IN ('awaiting_approval','pending','claimed') AND dispatched_at IS NULL";
const RUNNABLE: &str = "ready.state='pending' AND NOT EXISTS (
    SELECT 1 FROM scheduled_jobs AS running
    WHERE running.app_id=ready.app_id AND running.id<>ready.id
      AND (running.state IN ('claimed','dispatched')
           OR (running.state='pending' AND running.dispatched_at IS NOT NULL))
) AND NOT EXISTS (
    SELECT 1 FROM scheduled_jobs AS previous
    WHERE previous.workflow=ready.workflow AND previous.ordinal=ready.ordinal-1
      AND previous.state<>'completed'
) AND ready.pending_inputs IS NULL";

pub type Result<T> = std::result::Result<T, JobError>;
pub(crate) type ApprovalBindings = BTreeMap<String, String>;
pub(crate) type WorkflowSelections = BTreeMap<String, ApprovalBindings>;

#[derive(Debug, Error)]
pub enum JobError {
    #[error("invalid job {0}")]
    Invalid(&'static str),
    #[error("job not found")]
    NotFound,
    #[error("webhook credentials could not be verified")]
    Unauthorized,
    #[error("job is no longer in the expected state")]
    Conflict,
    #[error("{0}")]
    ScheduleConflict(&'static str),
    #[error("could not generate a job ID")]
    Random,
    #[error("job executor stopped")]
    ExecutorStopped,
    #[error("job account access: {0}")]
    Account(#[from] crate::access::AccountError),
    #[error("job storage I/O: {0}")]
    Io(#[from] io::Error),
    #[error("job database: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("job payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("local invocation was rejected: {0:?}")]
    Rejected(Failure),
    #[error("local job could not defer after {operation}: {deferral}")]
    Deferral {
        operation: Box<JobError>,
        deferral: Box<JobError>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Local,
    External,
}

impl Effect {
    fn database(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::External => "external",
        }
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        read_label(row.get_ref(column)?.as_str()?, column, "unknown job effect")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    AwaitingApproval,
    Pending,
    Claimed,
    Dispatched,
    Completed,
    Cancelled,
    Failed,
    Uncertain,
}

impl State {
    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        read_label(row.get_ref(column)?.as_str()?, column, "unknown job state")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    AccessDenied,
    VersionUnavailable,
    InvalidInput,
    InvocationFailed,
}

impl Failure {
    fn database(self) -> &'static str {
        match self {
            Self::AccessDenied => "access_denied",
            Self::VersionUnavailable => "version_unavailable",
            Self::InvalidInput => "invalid_input",
            Self::InvocationFailed => "invocation_failed",
        }
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<Self>> {
        row.get::<_, Option<String>>(column)?
            .map(|value| read_label(&value, column, "unknown job failure"))
            .transpose()
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Schedule {
    pub app_id: String,
    pub version: String,
    pub tool: String,
    pub input: Value,
    pub due_at: i64,
    pub effect: Effect,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct JobSummary {
    pub id: String,
    pub app_id: String,
    pub version: String,
    pub tool: String,
    pub effect: Effect,
    pub due_at: i64,
    pub created_at: i64,
    pub state: State,
    pub claimed_at: Option<i64>,
    pub dispatched_at: Option<i64>,
    pub finished_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_error: Option<&'static str>,
    #[serde(flatten)]
    review: Option<selections::ReviewContext>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    waiting_for_input: bool,
}

impl JobSummary {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let state = State::from_row(row, 7)?;
        let provider_status = row.get("provider_status")?;
        Ok(Self {
            id: row.get(0)?,
            app_id: row.get(1)?,
            version: row.get(2)?,
            tool: row.get(3)?,
            effect: Effect::from_row(row, 4)?,
            due_at: row.get(5)?,
            created_at: row.get(6)?,
            state,
            waiting_for_input: matches!(state, State::Pending | State::AwaitingApproval)
                && row.get("waiting_for_input")?,
            claimed_at: row.get(8)?,
            dispatched_at: row.get(9)?,
            finished_at: row.get(10)?,
            provider_status,
            provider_error: provider_status.map(|status| {
                crate::service::api::ApiError::from(
                    crate::apps::runtime::InvocationError::ProviderStatus {
                        status,
                        retry_after_seconds: None,
                    },
                )
                .1
            }),
            review: None,
        })
    }
}

#[derive(Clone)]
pub struct Job {
    pub summary: JobSummary,
    pub input: Value,
    pub result: Option<Value>,
    pub failure: Option<Failure>,
    pub result_omitted: bool,
    pub identity: RunIdentity,
    pub(crate) automatic_approval: bool,
    pub(crate) approval_bindings: Option<ApprovalBindings>,
    pub(crate) selected_accounts: Option<ApprovalBindings>,
    pub(crate) sources: ResultSources,
}

impl Job {
    pub(crate) fn approved(&self) -> bool {
        self.approval_bindings.is_some() || self.automatic_approval
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            summary: JobSummary::from_row(row)?,
            input: crate::sqlite::json(row, 11)?,
            result: crate::sqlite::optional_json(row, 12)?,
            failure: Failure::from_row(row, 13)?,
            result_omitted: row.get(14)?,
            identity: RunIdentity::from_row(row)?,
            automatic_approval: false,
            approval_bindings: crate::sqlite::optional_json(row, 15)?,
            selected_accounts: crate::sqlite::optional_json(row, 19)?,
            sources: crate::sqlite::optional_json(row, 20)?.unwrap_or_default(),
        })
    }
}

#[derive(Clone)]
pub struct Claim {
    job: Job,
    generation: i64,
}

enum ClaimedJob {
    Tool(Claim),
    Authored(Claim, authored::AuthoredState),
}

#[cfg(test)]
impl ClaimedJob {
    fn into_claim(self) -> Claim {
        match self {
            Self::Tool(claim) | Self::Authored(claim, _) => claim,
        }
    }
}

impl Claim {
    pub fn job(&self) -> &Job {
        &self.job
    }
}

#[derive(Clone, Debug)]
pub struct JobStore {
    database: PathBuf,
    changed: Arc<Notify>,
    events: crate::service::events::EventBus,
}

impl JobStore {
    pub(crate) fn with_events(mut self, events: crate::service::events::EventBus) -> Self {
        self.events = events;
        self
    }
    pub(crate) fn stop_retired_app(&self, app: &str, now: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("INSERT OR IGNORE INTO retired_job_apps VALUES(?1)", [app])?;
            tx.execute(
                "UPDATE managed_webhooks SET status='stopped',sealed=X'' WHERE app=?1",
                [app],
            )?;
            tx.execute(
                "UPDATE scheduled_jobs SET state='cancelled',finished_at=?2
             WHERE app_id=?1 AND dispatched_at IS NULL AND state IN ('claimed','pending','awaiting_approval')",
                params![app, now],
            )?;
            tx.execute(
                "UPDATE scheduled_jobs SET state='uncertain',finished_at=?2
                 WHERE app_id=?1 AND finished_at IS NULL AND dispatched_at IS NOT NULL AND effect='local'
                   AND NOT EXISTS(SELECT 1 FROM authored_workflow_runs WHERE job=scheduled_jobs.id)",
                params![app, now],
            )?;
            recurring::retire(tx,app,now)?;
            tx.execute(
                "UPDATE webhooks SET revoked_at=?2 WHERE app_id=?1 AND revoked_at IS NULL",
                params![app, now],
            )?;
            Ok(())
        })
        .inspect(|_| self.notify())
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let name = path.file_name().ok_or(JobError::Invalid("database path"))?;
        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let store = Self {
            database: parent.canonicalize()?.join(name),
            changed: Arc::new(Notify::new()),
            events: crate::service::events::EventBus::new(),
        };
        let mut db = store.connect(true)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS scheduled_jobs (
                id TEXT PRIMARY KEY NOT NULL,
                app_id TEXT NOT NULL,
                version TEXT NOT NULL,
                tool TEXT NOT NULL,
                effect TEXT NOT NULL CHECK(effect IN ('local', 'external')),
                due_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('awaiting_approval', 'pending', 'claimed', 'dispatched',
                                                   'completed', 'cancelled', 'failed', 'uncertain')),
                claimed_at INTEGER,
                dispatched_at INTEGER,
                finished_at INTEGER,
                input TEXT NOT NULL CHECK(json_valid(input)),
                result TEXT CHECK(result IS NULL OR json_valid(result)),
                failure TEXT CHECK(failure IN ('access_denied', 'version_unavailable',
                                               'invalid_input', 'invocation_failed')),
                generation INTEGER NOT NULL DEFAULT 0,
                subject TEXT CHECK(subject<>''),
                grant_id TEXT CHECK(grant_id IS NULL OR subject IS NOT NULL),
                workflow TEXT REFERENCES workflows(id) CHECK(subject IS NULL OR workflow IS NULL),
                ordinal INTEGER,
                pending_inputs TEXT CHECK(json_type(pending_inputs)='object'),
                approved_at INTEGER,
                approval_bindings TEXT CHECK(json_type(approval_bindings)='object'),
                selected_accounts TEXT CHECK(json_type(selected_accounts)='object'),
                source_accounts TEXT CHECK(json_type(source_accounts)='object'),
                deferrals INTEGER NOT NULL DEFAULT 0 CHECK(deferrals >= 0),
                result_omitted INTEGER NOT NULL DEFAULT 0 CHECK(result_omitted IN (0,1)),
                CHECK((workflow IS NULL) = (ordinal IS NULL)),
                CHECK(pending_inputs IS NULL OR (ordinal IS NOT NULL AND ordinal>0)),
                CHECK((approved_at IS NULL) = (approval_bindings IS NULL)),
                CHECK((state = 'completed') = (result IS NOT NULL OR result_omitted = 1)),
                CHECK(result_omitted = 0 OR result IS NULL),
                CHECK((state = 'failed') = (failure IS NOT NULL)),
                CHECK((state IN ('completed','cancelled','failed','uncertain')) = (finished_at IS NOT NULL))
            ) STRICT;
            CREATE UNIQUE INDEX IF NOT EXISTS workflow_order ON scheduled_jobs(workflow,ordinal)
            WHERE workflow IS NOT NULL;
            CREATE INDEX IF NOT EXISTS scheduled_jobs_recent ON scheduled_jobs(app_id,created_at DESC,id);
            CREATE INDEX IF NOT EXISTS scheduled_jobs_visible ON scheduled_jobs(app_id,finished_at IS NULL,created_at,id);
            CREATE INDEX IF NOT EXISTS scheduled_jobs_unfinished ON scheduled_jobs(subject,workflow)
            WHERE finished_at IS NULL;
            CREATE INDEX IF NOT EXISTS scheduled_jobs_review ON scheduled_jobs(created_at,id)
            WHERE state='awaiting_approval';
            CREATE INDEX IF NOT EXISTS scheduled_jobs_due ON scheduled_jobs(due_at,created_at,id)
            WHERE state='pending';
            CREATE UNIQUE INDEX IF NOT EXISTS scheduled_jobs_running ON scheduled_jobs(app_id)
            WHERE state IN ('claimed','dispatched')
               OR (state='pending' AND dispatched_at IS NOT NULL);",
        )?;
        recurring::open(&tx)?;
        recovery::open_queue_additions(&tx, "main")?;
        tx.execute_batch(workflows::SCHEMA)?;
        tx.execute_batch(authored::SCHEMA)?;
        tx.execute_batch(webhooks::SCHEMA)?;
        tx.execute_batch(managed_hooks::SCHEMA)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS retired_job_apps (app TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID;")?;
        for (table, column) in [
            ("scheduled_jobs", "app_id"),
            ("recurring_schedules", "app_id"),
            ("workflows", "app_id"),
            ("webhooks", "app_id"),
            ("managed_webhooks", "app"),
        ] {
            tx.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS retired_{table}_guard BEFORE INSERT ON {table}
                WHEN EXISTS (SELECT 1 FROM retired_job_apps WHERE app=NEW.{column})
                BEGIN SELECT RAISE(ABORT, 'app retired'); END;"
            ))?;
        }
        tx.commit()?;
        Ok(store)
    }

    pub fn schedule(&self, request: Schedule, now: i64) -> Result<JobSummary> {
        self.schedule_as(request, now, false, RunIdentity::App)
    }

    pub fn schedule_waiting(&self, request: Schedule, now: i64) -> Result<JobSummary> {
        self.schedule_as(request, now, true, RunIdentity::App)
    }

    pub fn schedule_as(
        &self,
        request: Schedule,
        now: i64,
        approval: bool,
        identity: RunIdentity,
    ) -> Result<JobSummary> {
        let origin = Origin::Direct(&identity, None);
        self.write(|tx| insert_job(tx, &request, now, approval, origin, None))
            .inspect(|_| self.notify())
    }

    pub(crate) fn approve_reviewed(
        &self,
        app: &str,
        id: &str,
        input: &Value,
        bindings: &ApprovalBindings,
    ) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs SET state='pending',approved_at=?4,approval_bindings=?5
             WHERE id=(SELECT stored_id FROM job_reviews WHERE id=?1 AND app_id=?2 AND input=?3)",
            params![
                id,
                app,
                serde_json::to_string(input)?,
                now_millis(),
                serde_json::to_string(bindings)?
            ],
        )
        .inspect(|_| self.notify())
    }

    #[cfg(test)]
    fn approve(&self, app: &str, id: &str) -> Result<()> {
        let input = self.approval_input(app, id)?;
        self.approve_reviewed(app, id, &input, &ApprovalBindings::new())
    }

    fn require_approval(&self, claim: &Claim) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs SET state='awaiting_approval',claimed_at=NULL,dispatched_at=NULL,
             approved_at=NULL,approval_bindings=NULL,generation=generation+1
             WHERE id=?1 AND generation=?2 AND state='claimed'",
            params![claim.job.summary.id, claim.generation],
        ).inspect(|_| self.notify())
    }

    fn scheduled_input(&self, id: &str) -> Result<Option<String>> {
        Ok(self.connect(false)?.query_row(
            "SELECT input FROM scheduled_jobs WHERE id=?1 AND state IN ('pending','failed','uncertain')
             AND pending_inputs IS NULL AND failure IS NOT 'access_denied'
             AND NOT EXISTS (SELECT 1 FROM authored_workflow_runs WHERE job=?1)
             AND NOT EXISTS (SELECT 1 FROM webhook_deliveries WHERE job=?1)",
            [id], |row| row.get(0),
        ).optional()?)
    }

    pub fn approval_input(&self, app: &str, id: &str) -> Result<Value> {
        self.review_target(app, id).map(|(input, _)| input)
    }

    fn review_target(
        &self,
        app: &str,
        id: &str,
    ) -> Result<(Value, Option<authored::WorkflowAccess>)> {
        self.connect(false)?
            .query_row(
                "SELECT input,origin_tool,bindings FROM job_reviews WHERE id=?1 AND app_id=?2",
                params![id, app],
                |row| {
                    let access = match crate::sqlite::optional_json(row, 2)? {
                        Some(bindings) => Some(authored::WorkflowAccess {
                            origin_tool: row.get(1)?,
                            bindings,
                        }),
                        None => None,
                    };
                    Ok((crate::sqlite::json(row, 0)?, access))
                },
            )
            .optional()?
            .ok_or(JobError::Conflict)
    }

    #[cfg(test)]
    pub(crate) fn claim_due(&self, now: i64) -> Result<Option<Claim>> {
        Ok(Self::claim_due_on(&mut self.connect(false)?, now, |db| {
            recurring::materialize_due(db, now, None)
        })?
        .map(ClaimedJob::into_claim))
    }

    fn claim_due_on(
        db: &mut Connection,
        now: i64,
        materialize: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<Option<ClaimedJob>> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        materialize(&tx)?;
        let sql = format!(
            "UPDATE scheduled_jobs SET state='claimed', claimed_at=?1, generation=generation+1
             WHERE id=(
               SELECT id FROM scheduled_jobs AS ready WHERE {RUNNABLE} AND due_at<=?1
               ORDER BY due_at,created_at,id LIMIT 1
             )
             RETURNING {FIELDS}, generation"
        );
        let claim = tx
            .query_row(&sql, [now], |row| {
                Ok((
                    Claim {
                        job: Job::from_row(row)?,
                        generation: row.get("generation")?,
                    },
                    row.get::<_, Option<String>>("workflow")?,
                ))
            })
            .optional()?;
        let claimed = if let Some((mut claim, workflow)) = claim {
            let id = &claim.job.summary.id;
            if let Some(workflow) = workflow {
                claim.job.identity = RunIdentity::workflow(&tx, &workflow)?;
            }
            claim.job.automatic_approval = declared::automatic(&tx, id)?;
            Some(match Self::authored_state_on(&tx, &claim)? {
                Some(workflow) => ClaimedJob::Authored(claim, workflow),
                None => ClaimedJob::Tool(claim),
            })
        } else {
            None
        };
        tx.commit()?;
        Ok(claimed)
    }

    #[cfg(test)]
    fn next_due(&self) -> Result<Option<i64>> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        Ok(Self::next_job_due(&tx)?
            .into_iter()
            .chain(recurring::next_due(&tx, None)?)
            .min())
    }

    fn next_job_due(db: &Connection) -> Result<Option<i64>> {
        Ok(db
            .query_row(
                &format!(
                    "SELECT due_at FROM scheduled_jobs AS ready WHERE {RUNNABLE}
                          ORDER BY due_at,created_at,id LIMIT 1"
                ),
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn mark_dispatched(&self, claim: &Claim, now: i64) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs SET state='dispatched', dispatched_at=coalesce(dispatched_at,?3)
             WHERE id=?1 AND generation=?2 AND state='claimed'",
            params![claim.job.summary.id, claim.generation, now],
        )
    }

    pub fn begin_external(&self, claim: &Claim, now: i64) -> Result<()> {
        if claim.job.summary.effect != Effect::External {
            return Err(JobError::Invalid("external effect"));
        }
        self.mark_dispatched(claim, now)
    }

    pub fn complete(&self, claim: &Claim, result: &Value, now: i64) -> Result<()> {
        self.complete_with_sources(claim, result, &claim.job.sources, now, None)
    }

    fn complete_with_sources(
        &self,
        claim: &Claim,
        result: &Value,
        sources: &ResultSources,
        now: i64,
        runtime: Option<&crate::apps::runtime::AppRuntime>,
    ) -> Result<()> {
        let encoded = match payload(result) {
            Ok(encoded) => Some(encoded),
            Err(JobError::Invalid(_)) => None,
            Err(error) => return Err(error),
        };
        let omitted = encoded.is_none();
        let stored_sources = if !omitted && matches!(claim.job.identity, RunIdentity::Agent { .. })
        {
            encode_sources(sources)?
        } else {
            None
        };
        let mut db = self.connect(false)?;
        let next = workflows::resolve_next_input(
            &db,
            &claim.job.summary,
            (!omitted).then_some(result),
            runtime,
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE scheduled_jobs SET state='completed',finished_at=?3,result=?4,
             result_omitted=?5,source_accounts=coalesce(?6,source_accounts)
             WHERE id=?1 AND generation=?2 AND state='dispatched'",
            params![
                claim.job.summary.id,
                claim.generation,
                now,
                encoded,
                omitted,
                stored_sources
            ],
        )? != 1
        {
            return Err(JobError::Conflict);
        }
        if let Some(next) = next {
            next.apply(&tx, &claim.job.summary, sources, now)?;
        }
        tx.commit()?;
        self.events.publish("runs");
        Ok(())
    }

    pub fn fail_known(&self, claim: &Claim, reason: Failure, now: i64) -> Result<()> {
        self.fail(claim, reason, None, now)
    }

    fn fail(&self, claim: &Claim, reason: Failure, status: Option<u16>, now: i64) -> Result<()> {
        self.write(|tx| {
            let id = &claim.job.summary.id;
            if tx.execute(
                "UPDATE scheduled_jobs SET state='failed', finished_at=?3, failure=?4
                 WHERE id=?1 AND generation=?2 AND state IN ('claimed','dispatched')",
                params![id, claim.generation, now, reason.database()],
            )? != 1
            {
                return Err(JobError::Conflict);
            }
            if let Some(status) = status {
                tx.execute(
                    "INSERT INTO provider_failures(job,status) VALUES (?1,?2)",
                    params![id, status],
                )?;
            }
            Ok(())
        })
    }

    pub fn mark_uncertain(&self, claim: &Claim, now: i64) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs SET state='uncertain', finished_at=?3
             WHERE id=?1 AND generation=?2 AND state='dispatched' AND effect='external'",
            params![claim.job.summary.id, claim.generation, now],
        )
    }

    pub fn commit_local(
        &self,
        claim: &Claim,
        write_with_receipt: impl FnOnce(&Job) -> Result<Value>,
        now: impl Fn() -> i64,
    ) -> Result<Value> {
        if claim.job.summary.effect != Effect::Local {
            return Err(JobError::Invalid("local effect"));
        }
        self.mark_dispatched(claim, now())?;
        let result = match write_with_receipt(&claim.job) {
            Ok(result) => self.complete(claim, &result, now()).map(|()| result),
            Err(JobError::Rejected(reason)) => {
                self.fail_known(claim, reason, now())?;
                return Err(JobError::Rejected(reason));
            }
            Err(error) => Err(error),
        };
        if let Err(operation) = result {
            return match self.defer_local(claim, now()) {
                Ok(()) | Err(JobError::Conflict) => Err(operation),
                Err(deferral) => Err(JobError::Deferral {
                    operation: Box::new(operation),
                    deferral: Box::new(deferral),
                }),
            };
        }
        result
    }

    pub fn defer_local(&self, claim: &Claim, now: i64) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs
             SET state=CASE WHEN deferrals>=?3 THEN 'uncertain' ELSE 'pending' END,
                 finished_at=CASE WHEN deferrals>=?3 THEN ?4 ELSE NULL END,
                 due_at=CASE WHEN deferrals>=?3 THEN due_at ELSE ?5 END,
                 claimed_at=CASE WHEN deferrals>=?3 THEN claimed_at ELSE NULL END,
                 generation=generation+1, deferrals=deferrals+1
             WHERE id=?1 AND generation=?2 AND state='dispatched' AND effect='local'",
            params![
                claim.job.summary.id,
                claim.generation,
                MAX_LOCAL_DEFERRALS,
                now,
                now.saturating_add(LOCAL_RETRY_DELAY_MS)
            ],
        )
    }

    fn retry_preparation(&self, claim: &Claim, now: i64) -> Result<()> {
        self.transition(
            "UPDATE scheduled_jobs SET state='pending', due_at=?3,
                 claimed_at=NULL, generation=generation+1
             WHERE id=?1 AND generation=?2 AND state='claimed'",
            params![
                claim.job.summary.id,
                claim.generation,
                now.saturating_add(LOCAL_RETRY_DELAY_MS),
            ],
        )
    }

    pub fn cancel(&self, id: &str, now: i64) -> Result<()> {
        self.write(|tx| {
            let workflow: Option<String> = tx
                .query_row(
                    &format!("{CANCEL_JOB} RETURNING workflow"),
                    params![id, now],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(JobError::Conflict)?;
            if let Some(workflow) = workflow {
                workflows::stop_steps(tx, &workflow, now)?;
            }
            Ok(())
        })
        .inspect(|_| self.notify())
    }

    fn notify(&self) {
        self.changed.notify_one();
        self.events.publish("runs");
    }

    pub fn get(&self, id: &str) -> Result<Job> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        match self.get_from(&tx, id) {
            Err(JobError::NotFound) => {
                let (parent, tool, input): (String, String, Value) = tx
                    .query_row(
                        "SELECT stored_id,tool,input FROM job_reviews WHERE id=?1",
                        [id],
                        |row| Ok((row.get(0)?, row.get(1)?, crate::sqlite::json(row, 2)?)),
                    )
                    .optional()?
                    .ok_or(JobError::NotFound)?;
                let mut job = self.get_from(&tx, &parent)?;
                job.summary.id = id.into();
                job.summary.tool = tool;
                job.input = input;
                Ok(job)
            }
            result => result,
        }
    }

    fn get_from(&self, db: &Connection, id: &str) -> Result<Job> {
        let (mut job, workflow) = db
            .query_row(
                &format!("SELECT {FIELDS} FROM scheduled_jobs WHERE id=?1"),
                [id],
                |row| {
                    Ok((
                        Job::from_row(row)?,
                        row.get::<_, Option<String>>("workflow")?,
                    ))
                },
            )
            .optional()?
            .ok_or(JobError::NotFound)?;
        if let Some(workflow) = workflow {
            job.identity = RunIdentity::workflow(db, &workflow)?;
        }
        Ok(job)
    }

    pub fn list(&self, app_id: Option<&str>, limit: u32) -> Result<Vec<JobSummary>> {
        let db = self.connect(false)?;
        let mut rows = db.prepare(&format!(
            "SELECT {SUMMARY_FIELDS} FROM scheduled_jobs
             WHERE ?1 IS NULL OR app_id=?1 ORDER BY created_at DESC,id LIMIT ?2"
        ))?;
        Ok(rows
            .query_map(params![app_id, limit.min(500)], JobSummary::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn transition(&self, sql: &str, values: impl rusqlite::Params) -> Result<()> {
        self.transition_with_timeout(crate::sqlite::BUSY_TIMEOUT, sql, values)
    }

    fn transition_with_timeout(
        &self,
        timeout: std::time::Duration,
        sql: &str,
        values: impl rusqlite::Params,
    ) -> Result<()> {
        let db = crate::sqlite::connect_with_timeout(&self.database, false, timeout)?;
        if db.execute(sql, values)? != 1 {
            return Err(JobError::Conflict);
        }
        self.events.publish("runs");
        Ok(())
    }

    fn write<T>(&self, action: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let out = crate::sqlite::write(&self.database, action)?;
        self.events.publish("runs");
        Ok(out)
    }

    fn connect(&self, create: bool) -> Result<Connection> {
        Ok(crate::sqlite::connect(&self.database, create)?)
    }
}

enum Origin<'a> {
    Direct(&'a RunIdentity, Option<String>),
    Authored(&'a RunIdentity, &'a ResultSources),
    Step {
        workflow: &'a str,
        ordinal: usize,
        bindings: Option<String>,
    },
}

fn encode_sources(sources: &ResultSources) -> Result<Option<String>> {
    Ok((!sources.is_empty())
        .then(|| serde_json::to_string(sources))
        .transpose()?)
}

fn insert_job(
    db: &Connection,
    request: &Schedule,
    now: i64,
    approval: bool,
    origin: Origin<'_>,
    selected_accounts: Option<&ApprovalBindings>,
) -> Result<JobSummary> {
    let id = match &origin {
        Origin::Direct(_, Some(id)) => id.clone(),
        _ => random_id::<16>()?,
    };
    let sources = match &origin {
        Origin::Authored(_, sources) => encode_sources(sources)?,
        _ => None,
    };
    let (subject, grant, workflow, ordinal, bindings) = match origin {
        Origin::Direct(RunIdentity::Workflow { .. }, _) => {
            return Err(JobError::Invalid("detached workflow identity"));
        }
        Origin::Direct(identity, _) | Origin::Authored(identity, _) => {
            let grant = match identity {
                RunIdentity::Agent { grant, .. } => Some(grant),
                _ => None,
            };
            (identity.subject(), grant, None, None, None)
        }
        Origin::Step {
            workflow,
            ordinal,
            bindings,
        } => (None, None, Some(workflow), Some(ordinal as i64), bindings),
    };
    let input = schedule_input(request, now)?;
    let state = if approval {
        "awaiting_approval"
    } else {
        "pending"
    };
    Ok(db.query_row(
        &format!(
            "INSERT INTO scheduled_jobs(id,app_id,version,tool,effect,due_at,created_at,state,input,workflow,ordinal,pending_inputs,subject,grant_id,selected_accounts,source_accounts)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16) RETURNING {SUMMARY_FIELDS}"
        ),
        params![
            id,
            request.app_id,
            request.version,
            request.tool,
            request.effect.database(),
            request.due_at,
            now,
            state,
            input, workflow, ordinal, bindings, subject, grant,
            selected_accounts.map(serde_json::to_string).transpose()?, sources,
        ],
        JobSummary::from_row,
    )?)
}

fn schedule_input(request: &Schedule, now: i64) -> Result<String> {
    validate_target(&request.app_id, &request.version, &request.tool)?;
    if request.due_at < 0 || now < 0 {
        return Err(JobError::Invalid("timestamp"));
    }
    scheduled_payload(&request.input)
}

fn scheduled_payload(value: &Value) -> Result<String> {
    let input = payload(value)?;
    if input.len() > MAX_SCHEDULED_INPUT {
        return Err(JobError::Invalid("input size"));
    }
    Ok(input)
}

fn random_id<const N: usize>() -> Result<String> {
    let mut id = [0; N];
    getrandom::fill(&mut id).map_err(|_| JobError::Random)?;
    Ok(hex::encode(id))
}

fn validate_target(app: &str, version: &str, tool: &str) -> Result<()> {
    if !valid_identifier(app, 64, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')
    }) {
        return Err(JobError::Invalid("app ID"));
    }
    if version.len() != 64 || !lower_hex(version) {
        return Err(JobError::Invalid("app version"));
    }
    if !valid_identifier(tool, 128, |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')
    }) {
        return Err(JobError::Invalid("tool name"));
    }
    Ok(())
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn valid_identifier(value: &str, max: usize, allowed: impl Fn(u8) -> bool) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(allowed)
}

fn payload(value: &Value) -> Result<String> {
    if !depth_ok(value, 0) {
        return Err(JobError::Invalid("payload depth"));
    }
    let encoded = serde_json::to_string(value)?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(JobError::Invalid("payload size"));
    }
    Ok(encoded)
}

fn depth_ok(value: &Value, depth: usize) -> bool {
    if depth > MAX_PAYLOAD_DEPTH {
        return false;
    }
    match value {
        Value::Array(values) => values.iter().all(|value| depth_ok(value, depth + 1)),
        Value::Object(values) => values.values().all(|value| depth_ok(value, depth + 1)),
        _ => true,
    }
}

fn read_label<T: serde::de::DeserializeOwned>(
    label: &str,
    column: usize,
    message: &'static str,
) -> rusqlite::Result<T> {
    use serde::de::value::{Error, StrDeserializer};
    T::deserialize(StrDeserializer::<Error>::new(label)).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(io::Error::new(io::ErrorKind::InvalidData, message)),
        )
    })
}

#[cfg(test)]
mod tests;
