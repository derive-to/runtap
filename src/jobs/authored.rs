use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ApprovalBindings, Claim, Job, JobError, JobStore, Result, ResultSources, RunIdentity, Schedule,
    State, insert_job, now_millis, payload,
};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS authored_workflow_runs (
    job TEXT PRIMARY KEY NOT NULL REFERENCES scheduled_jobs(id),
    idempotency TEXT,
    scope TEXT NOT NULL CHECK(json_valid(scope)),
    app TEXT NOT NULL,
    origin_tool TEXT,
    bindings TEXT NOT NULL CHECK(json_valid(bindings)),
    current_step TEXT,
    review_id TEXT UNIQUE,
    review TEXT CHECK(review IS NULL OR json_valid(review)),
    attempts INTEGER NOT NULL DEFAULT 0,
    dispatch TEXT CHECK(dispatch IN ('mutation','child','external') OR
        (length(dispatch)=70 AND dispatch GLOB 'keyed:*' AND substr(dispatch,7) NOT GLOB '*[^0-9a-f]*')),
    error TEXT,
    stopped INTEGER NOT NULL DEFAULT 0 CHECK(stopped IN (0,1)),
    CHECK((review IS NULL) = (review_id IS NULL)),
    UNIQUE(app,scope,idempotency)
) STRICT;
CREATE INDEX IF NOT EXISTS authored_workflows_by_app ON authored_workflow_runs(app,job);
CREATE VIEW IF NOT EXISTS job_reviews AS
SELECT j.id AS stored_id,coalesce(w.review_id,j.id) AS id,j.app_id,
       CASE WHEN w.job IS NULL THEN j.tool ELSE w.review->>'$.action.tool' END AS tool,
       CASE WHEN w.job IS NULL THEN j.input ELSE w.review->'$.action.input' END AS input,
       j.created_at,j.subject,j.grant_id,j.workflow,w.current_step,w.origin_tool,w.bindings,w.scope AS authored_scope
FROM scheduled_jobs AS j LEFT JOIN authored_workflow_runs AS w ON w.job=j.id
WHERE j.state='awaiting_approval' AND j.pending_inputs IS NULL
      AND (w.job IS NULL OR w.review_id IS NOT NULL);
CREATE TRIGGER IF NOT EXISTS discard_cancelled_review
AFTER UPDATE OF state ON scheduled_jobs WHEN NEW.state='cancelled'
BEGIN
    UPDATE authored_workflow_runs SET review_id=NULL, review=NULL WHERE job=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS preserve_unconfirmed_write
AFTER UPDATE OF state ON scheduled_jobs
WHEN NEW.state='cancelled' AND OLD.state<>'dispatched'
 AND EXISTS(SELECT 1 FROM authored_workflow_runs WHERE job=NEW.id AND dispatch GLOB 'keyed:*')
BEGIN
    UPDATE scheduled_jobs SET state='uncertain' WHERE id=NEW.id;
END;
CREATE TABLE IF NOT EXISTS authored_workflow_checkpoints (
    job TEXT NOT NULL REFERENCES authored_workflow_runs(job),
    ordinal INTEGER NOT NULL,
    receipt TEXT NOT NULL CHECK(json_valid(receipt)),
    PRIMARY KEY (job,ordinal)
) STRICT;
";

pub(super) const CHILD_STARTED: &str =
    "A child workflow started before this step failed. Check that run before trying again.";
pub(crate) const MAX_STEPS: usize = 128;
pub(crate) const MAX_HISTORY_BYTES: usize = 1024 * 1024;

pub(super) fn step_receipt(name: &str, kind: &str, output: Value) -> Value {
    serde_json::json!({"step":{"name":name,"kind":kind},"output":output})
}

#[derive(Clone, Copy)]
pub(crate) struct CheckpointBudget(usize);

impl CheckpointBudget {
    pub(super) fn for_step(available: usize, name: &str, kind: &str) -> Option<Self> {
        let smallest = step_receipt(name, kind, Value::from(0)).to_string().len();
        available.checked_sub(smallest).map(|extra| Self(1 + extra))
    }

    pub(crate) fn permits(self, output: &Value) -> bool {
        super::depth_ok(output, 1) && output.to_string().len() <= self.0
    }
}

pub(crate) struct AuthoredStart {
    pub sources: ResultSources,
    pub target: Schedule,
    pub identity: RunIdentity,
    pub key: Option<String>,
    pub origin_tool: Option<String>,
    pub bindings: ApprovalBindings,
    pub selected_accounts: Option<ApprovalBindings>,
}

#[derive(Debug, Serialize)]
pub(crate) struct AuthoredRun {
    #[serde(skip)]
    pub sources: ResultSources,
    pub id: String,
    pub app: String,
    pub workflow: String,
    pub version: String,
    pub status: &'static str,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<StepReview>,
}

#[derive(Debug, Serialize)]
pub(crate) struct StepReview {
    pub id: String,
    pub tool: String,
    #[serde(flatten)]
    pub(super) account_issue: Option<super::selections::AccountIssue>,
}

#[derive(Serialize)]
pub(crate) struct AuthoredPage {
    pub items: Vec<AuthoredRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthoredStartInput {
    pub workflow: String,
    pub input: Value,
    pub key: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthoredListInput {
    workflow: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
}

#[derive(Clone)]
pub(crate) struct WorkflowAccess {
    pub origin_tool: Option<String>,
    pub bindings: ApprovalBindings,
}

pub(crate) struct AuthoredState {
    pub access: WorkflowAccess,
    pub(super) pending_mutation: Option<String>,
    pub(crate) pending_write: Option<String>,
    pub(super) child_started: bool,
    pub(super) stopped: bool,
    pub attempts: u32,
    pub history: Vec<Value>,
    pub(super) remaining_bytes: usize,
    pub(super) review: Option<Value>,
}

pub(super) enum Deferral {
    Receipt,
    Busy,
    ReplayDeadline,
}

pub(super) enum Progress {
    Review(Value),
    Completed(Value),
    Checkpoint {
        due: i64,
        receipt: Value,
        sources: ResultSources,
        mutation_key: Option<String>,
    },
    Retry(i64),
    Defer(Deferral),
    Stopped,
    Fail(&'static str),
    ExternalRefusal,
    Uncertain,
}

#[derive(Clone, Copy)]
pub(crate) enum InvocationPhase {
    BeforeDispatch,
    Running,
    SettlingWrite,
}

impl JobStore {
    pub(crate) fn start_authored(
        &self,
        request: AuthoredStart,
        active: bool,
        parent: Option<&Claim>,
    ) -> Result<AuthoredRun> {
        let AuthoredStart {
            sources,
            target,
            identity,
            key,
            origin_tool,
            bindings,
            selected_accounts,
        } = request;
        if key
            .as_ref()
            .is_some_and(|key| key.is_empty() || key.len() > 128)
        {
            return Err(JobError::Invalid("workflow idempotency key"));
        }
        let scope = serde_json::to_string(&identity)?;
        let now = now_millis();
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(key) = &key
            && let Some(id) = tx.query_row(
                "SELECT job FROM authored_workflow_runs WHERE app=?1 AND scope=?2 AND idempotency=?3",
                params![target.app_id, scope, key],
                |row| row.get::<_, String>(0),
            ).optional()?
        {
            let job = self.get_from(&tx, &id)?;
            if !sources.iter().all(|(app,used)| job.sources.get(app).is_some_and(|known| used.is_subset(known))) {
                return Err(JobError::NotFound);
            }
            if job.summary.tool != target.tool || job.input != target.input || job.selected_accounts != selected_accounts {
                return Err(JobError::ScheduleConflict("This key already names a different workflow request."));
            }
            return self.read_authored(&tx, job);
        }
        if !active {
            return Err(JobError::Conflict);
        }
        if let Some(parent) = parent
            && tx.execute(
                "UPDATE authored_workflow_runs SET dispatch='child'
                 WHERE job=?1 AND dispatch IN ('mutation','child') AND stopped=0
                   AND EXISTS (SELECT 1 FROM scheduled_jobs
                       WHERE id=?1 AND generation=?2 AND state='dispatched' AND app_id=?3 AND version=?4)",
                params![parent.job.summary.id, parent.generation, target.app_id, target.version],
            )? != 1
        {
            return Err(JobError::Conflict);
        }
        let summary = insert_job(
            &tx,
            &target,
            now,
            false,
            super::Origin::Authored(&identity, &sources),
            selected_accounts.as_ref(),
        )?;
        tx.execute(
            "INSERT INTO authored_workflow_runs (job,idempotency,scope,app,origin_tool,bindings)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                summary.id,
                key,
                scope,
                target.app_id,
                origin_tool,
                serde_json::to_string(&bindings)?
            ],
        )?;
        let view = self.read_authored(&tx, self.get_from(&tx, &summary.id)?)?;
        tx.commit()?;
        self.notify();
        Ok(view)
    }

    pub(crate) fn authored_run(
        &self,
        app: &str,
        id: &str,
        visible: impl FnOnce(&Job) -> bool,
    ) -> Result<AuthoredRun> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        let job = self.get_from(&tx, id)?;
        if job.summary.app_id != app || !visible(&job) {
            return Err(JobError::NotFound);
        }
        self.read_authored(&tx, job)
    }

    pub(crate) fn authored_page(
        &self,
        app: &str,
        request: AuthoredListInput,
        visible: impl Fn(&Job) -> bool,
    ) -> Result<AuthoredPage> {
        let limit = request.limit.unwrap_or(20);
        if !(1..=100).contains(&limit) {
            return Err(JobError::Invalid("workflow page limit"));
        }
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        let cursor = request
            .cursor
            .as_deref()
            .map(|id| {
                let job = self.get_from(&tx, id)?;
                if job.summary.app_id != app || !visible(&job) {
                    return Err(JobError::NotFound);
                }
                self.read_authored(&tx, job).map(|view| view.created_at)
            })
            .transpose()?;
        let mut rows = tx.prepare(
            "SELECT j.id FROM authored_workflow_runs AS w JOIN scheduled_jobs AS j ON j.id=w.job
             WHERE w.app=?1 AND (?2 IS NULL OR j.tool=?2)
               AND (?3 IS NULL OR (j.created_at,j.id)<(?3,?4))
             ORDER BY j.created_at DESC,j.id DESC",
        )?;
        let mut items = Vec::new();
        let mut next = None;
        for id in rows.query_map(
            params![app, request.workflow, cursor, request.cursor],
            |row| row.get::<_, String>(0),
        )? {
            let job = self.get_from(&tx, &id?)?;
            if !visible(&job) {
                continue;
            }
            if items.len() == limit as usize {
                next = items.last().map(|item: &AuthoredRun| item.id.clone());
                break;
            }
            items.push(self.read_authored(&tx, job)?);
        }
        Ok(AuthoredPage { items, next })
    }

    pub(crate) fn terminate_authored(
        &self,
        app: &str,
        id: &str,
        visible: impl FnOnce(&Job) -> bool,
    ) -> Result<AuthoredRun> {
        let mut db = self.connect(false)?;
        let checked = self.get_from(&db, id)?;
        if checked.summary.app_id != app || !visible(&checked) {
            return Err(JobError::NotFound);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = self.get_from(&tx, id)?;
        if job.summary.app_id != app
            || job.identity != checked.identity
            || job.selected_accounts != checked.selected_accounts
            || job.sources != checked.sources
        {
            return Err(JobError::Conflict);
        }
        let run = self.read_authored(&tx, job)?;
        if !matches!(run.status, "queued" | "running" | "waiting") {
            return Ok(run);
        }
        tx.execute(
            "UPDATE authored_workflow_runs SET stopped=1 WHERE job=?1",
            [id],
        )?;
        tx.execute(super::CANCEL_JOB, params![id, now_millis()])?;
        let view = self.read_authored(&tx, self.get_from(&tx, id)?)?;
        tx.commit()?;
        self.notify();
        Ok(view)
    }

    fn read_authored(&self, db: &rusqlite::Connection, job: Job) -> Result<AuthoredRun> {
        let delayed = job.summary.state == State::Pending && job.summary.due_at > now_millis();
        let (step, error, stopped, review, waiting) = db
            .query_row(
                "SELECT current_step,error,stopped,review_id,review->>'$.action.tool',
                        CASE WHEN ?2 THEN attempts>0 OR (
                            SELECT receipt->>'$.step.name'=current_step
                               AND receipt->>'$.step.kind' IN ('sleep','sleepUntil')
                            FROM authored_workflow_checkpoints WHERE job=?1
                            ORDER BY ordinal DESC LIMIT 1
                        ) END
                 FROM authored_workflow_runs WHERE job=?1",
                params![job.summary.id, delayed],
                |row| {
                    let review = match job.summary.state {
                        State::AwaitingApproval => Some(StepReview {
                            account_issue: None,
                            id: row.get(3)?,
                            tool: row.get(4)?,
                        }),
                        _ => None,
                    };
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get::<_, bool>(2)?,
                        review,
                        row.get::<_, Option<bool>>(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or(JobError::NotFound)?;
        let status = match job.summary.state {
            State::Pending | State::Claimed | State::Dispatched if stopped => "terminating",
            State::Pending if waiting == Some(true) => "waiting",
            State::AwaitingApproval => "waiting",
            State::Pending => "queued",
            State::Claimed | State::Dispatched => "running",
            State::Completed => "complete",
            State::Cancelled => "terminated",
            State::Failed => "errored",
            State::Uncertain => "uncertain",
        };
        Ok(AuthoredRun {
            sources: job.sources,
            id: job.summary.id,
            app: job.summary.app_id,
            workflow: job.summary.tool,
            version: job.summary.version,
            status,
            created_at: job.summary.created_at,
            output: job.result,
            error,
            step,
            review,
        })
    }

    pub(super) fn authored_state_on(
        db: &rusqlite::Connection,
        claim: &Claim,
    ) -> Result<Option<AuthoredState>> {
        let id = &claim.job.summary.id;
        let Some((access, attempts, review, step, stopped, child_started, pending_write)) = db
            .query_row(
                "SELECT origin_tool,bindings,attempts,review,
                        CASE WHEN dispatch IN ('mutation','child') OR review->>'$.action.kind'='mutation'
                             THEN current_step END,stopped,dispatch IS 'child',
                        CASE WHEN dispatch GLOB 'keyed:*' THEN current_step END
                 FROM authored_workflow_runs WHERE job=?1",
                [id],
                |row| {
                    let access = WorkflowAccess {
                        origin_tool: row.get(0)?,
                        bindings: crate::sqlite::json(row, 1)?,
                    };
                    Ok((
                        access,
                        row.get(2)?,
                        crate::sqlite::optional_json(row, 3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut rows = db.prepare(
            "SELECT receipt FROM authored_workflow_checkpoints WHERE job=?1 ORDER BY ordinal",
        )?;
        let mut history: Vec<Value> = Vec::new();
        let mut remaining_bytes = MAX_HISTORY_BYTES - "[]".len();
        for row in rows.query_map([id], |row| row.get::<_, String>(0))? {
            let receipt = row?;
            remaining_bytes = remaining_bytes.saturating_sub(receipt.len() + 1);
            history.push(serde_json::from_str(&receipt)?);
        }
        Ok(Some(AuthoredState {
            access,
            pending_mutation: step,
            pending_write,
            child_started,
            attempts,
            stopped,
            history,
            remaining_bytes,
            review,
        }))
    }

    pub(crate) fn check_authored_claim(&self, claim: &Claim, phase: InvocationPhase) -> Result<()> {
        let timeout = match phase {
            InvocationPhase::BeforeDispatch => std::time::Duration::ZERO,
            _ => crate::sqlite::BUSY_TIMEOUT,
        };
        let db = crate::sqlite::connect_with_timeout(&self.database, false, timeout)?;
        let current: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM authored_workflow_runs AS w
             JOIN scheduled_jobs AS j ON j.id=w.job
             WHERE j.id=?1 AND j.generation=?2 AND j.state='dispatched'
               AND (w.stopped=0 OR (?3 AND (w.dispatch='external' OR w.dispatch GLOB 'keyed:*')))
               AND NOT EXISTS (SELECT 1 FROM retired_job_apps WHERE app=w.app))",
            params![
                claim.job.summary.id,
                claim.generation,
                matches!(phase, InvocationPhase::SettlingWrite)
            ],
            |row| row.get(0),
        )?;
        current.then_some(()).ok_or(JobError::Conflict)
    }

    pub(super) fn begin_authored_step(&self, claim: &Claim, step: &str) -> Result<()> {
        self.transition_with_timeout(
            std::time::Duration::ZERO,
            "UPDATE authored_workflow_runs SET current_step=?3,dispatch=NULL
             WHERE job=?1 AND stopped=0 AND (dispatch IS NULL OR dispatch='mutation')
               AND EXISTS (SELECT 1 FROM scheduled_jobs
                   WHERE id=?1 AND generation=?2 AND state='dispatched')",
            params![claim.job.summary.id, claim.generation, step],
        )
    }

    pub(crate) fn mark_mutation_in_flight(&self, claim: &Claim) -> Result<()> {
        self.transition_with_timeout(
            std::time::Duration::ZERO,
            "UPDATE authored_workflow_runs SET dispatch='mutation'
             WHERE job=?1 AND stopped=0 AND current_step IS NOT NULL AND dispatch IS NULL
               AND NOT EXISTS (SELECT 1 FROM retired_job_apps WHERE app=authored_workflow_runs.app)
               AND EXISTS (SELECT 1 FROM scheduled_jobs
                   WHERE id=?1 AND generation=?2 AND state='dispatched')",
            params![claim.job.summary.id, claim.generation],
        )
    }

    pub(crate) fn mark_authored_in_flight(
        &self,
        claim: &Claim,
        keyed: Option<[u8; 32]>,
        retrying: bool,
    ) -> Result<()> {
        let marker = keyed.map(|digest| format!("keyed:{}", hex::encode(digest)));
        self.transition_with_timeout(
            std::time::Duration::ZERO,
            "UPDATE authored_workflow_runs SET dispatch=?3
             WHERE job=?1 AND stopped=0 AND (NOT ?4 OR dispatch=?3)
               AND NOT EXISTS (SELECT 1 FROM retired_job_apps WHERE app=authored_workflow_runs.app)
               AND EXISTS (SELECT 1 FROM scheduled_jobs
                 WHERE id=?1 AND generation=?2 AND state='dispatched')",
            params![
                claim.job.summary.id,
                claim.generation,
                marker.as_deref().unwrap_or("external"),
                retrying
            ],
        )
    }

    pub(super) fn record_authored_progress(
        &self,
        claim: &Claim,
        ordinal: usize,
        progress: &Progress,
    ) -> Result<()> {
        let pending = self.write(|tx| {
            let id = &claim.job.summary.id;
            let (stopped, dispatch, deadlines, retired): (bool, Option<String>, i64, bool) = tx.query_row(
                "SELECT stopped,dispatch,deferrals,retired.app IS NOT NULL
                 FROM authored_workflow_runs JOIN scheduled_jobs ON id=job
                 LEFT JOIN retired_job_apps AS retired ON retired.app=app_id WHERE job=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            let progress = if (stopped || retired) && dispatch.is_none() {
                &Progress::Stopped
            } else {
                progress
            };
            let checkpoint = matches!(progress, Progress::Checkpoint { .. });
            let recovering = matches!(progress, Progress::Defer(Deferral::Receipt))
                && matches!(dispatch.as_deref(), Some("mutation" | "child"));
            let keyed = dispatch.as_deref().is_some_and(|value| value.starts_with("keyed:"));
            let confirmed = checkpoint || matches!(progress, Progress::ExternalRefusal);
            let exhausted = matches!(progress, Progress::Defer(Deferral::ReplayDeadline)) && deadlines >= 3;
            let can_resume = !stopped && !retired && !exhausted
                && matches!(progress, Progress::Retry(_) | Progress::Defer(_));
            let next = match progress {
                _ if dispatch.as_deref() == Some("external") && !confirmed => &Progress::Uncertain,
                _ if keyed && !can_resume && !confirmed => &Progress::Uncertain,
                _ if retired || stopped && !recovering => &Progress::Stopped,
                _ if dispatch.as_deref() == Some("child") && !checkpoint && !recovering => {
                    &Progress::Fail(CHILD_STARTED)
                }
                _ if exhausted => &Progress::Fail("workflow execution"),
                progress => progress,
            };
            let (state, due, result, error) = match next {
                Progress::Review(_) => ("awaiting_approval", now_millis(), None, None),
                Progress::Checkpoint { due, .. } | Progress::Retry(due) => {
                    ("pending", *due, None, None)
                }
                Progress::Defer(_) => {
                    let due = now_millis().saturating_add(super::LOCAL_RETRY_DELAY_MS);
                    ("pending", due, None, None)
                }
                Progress::Completed(output) => {
                    ("completed", now_millis(), Some(payload(output)?), None)
                }
                Progress::Stopped => {
                    let notice = match dispatch.as_deref() {
                        Some("child") if !checkpoint => Some(
                            "A child workflow started before this run stopped. Check that run before trying again.",
                        ),
                        marker if checkpoint && (keyed || marker == Some("external")) => Some(
                            "A request was sent before this run stopped. Check the destination before trying again.",
                        ),
                        _ => None,
                    };
                    ("cancelled", now_millis(), None, notice)
                }
                Progress::Fail(reason) => ("failed", now_millis(), None, Some(*reason)),
                Progress::ExternalRefusal => ("failed", now_millis(), None, Some("external step")),
                Progress::Uncertain => ("uncertain", now_millis(), None, Some("external outcome unknown")),
            };
            let retry = matches!(next, Progress::Retry(_));
            let resume = retry || matches!(next, Progress::Defer(_));
            let deadlines = match next {
                Progress::Defer(Deferral::ReplayDeadline) => deadlines + 1,
                _ if checkpoint => 0,
                _ => deadlines,
            };
            let (review_id, review) = match next {
                Progress::Review(action) => (Some(super::random_id::<16>()?), Some(payload(action)?)),
                _ => (None, None),
            };
            let sources = match progress {
                Progress::Checkpoint {sources, ..} if *sources != claim.job.sources => super::encode_sources(sources)?,
                _ => None,
            };
            if tx.execute(
                "UPDATE scheduled_jobs SET state=?3, due_at=?4,source_accounts=coalesce(?7,source_accounts),
                    claimed_at=NULL, dispatched_at=CASE WHEN ?8 THEN dispatched_at END, deferrals=?9,
                    finished_at=CASE WHEN ?3 IN ('pending','awaiting_approval') THEN NULL ELSE ?4 END,
                    approved_at=CASE WHEN ?6 THEN approved_at END,
                    approval_bindings=CASE WHEN ?6 THEN approval_bindings END,
                    result=?5, failure=CASE WHEN ?3='failed' THEN 'invocation_failed' ELSE NULL END,
                    generation=generation+1
                 WHERE id=?1 AND generation=?2 AND state='dispatched'",
                params![
                    id,
                    claim.generation,
                    state, due, result, resume, sources, recovering && resume, deadlines
                ],
            )? != 1
            {
                return Err(JobError::Conflict);
            }
            if let Progress::Checkpoint { receipt, .. } = progress {
                tx.execute(
                    "INSERT INTO authored_workflow_checkpoints VALUES (?1,?2,?3)",
                    params![id, ordinal as i64, payload(receipt)?],
                )?;
            }
            tx.execute(
                "UPDATE authored_workflow_runs SET error=?2,dispatch=CASE WHEN ?8 THEN dispatch END,
                    review_id=CASE WHEN ?4 THEN review_id ELSE ?5 END,
                    review=CASE WHEN ?4 THEN review ELSE ?6 END,
                    attempts=CASE WHEN ?3 THEN 0 WHEN ?7 THEN attempts+1 ELSE attempts END WHERE job=?1",
                params![
                    id, error, checkpoint, resume, review_id, review, retry, (recovering || keyed) && resume
                ],
            )?;
            Ok(state == "pending")
        })?;
        if pending {
            self.notify();
        }
        Ok(())
    }
}
