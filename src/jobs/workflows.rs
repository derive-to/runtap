use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    access::{Accounts, Principal},
    apps::runtime::{AppRuntime, InvocationError},
};

use super::{
    Failure, JobError, JobStore, JobSummary, MAX_SCHEDULED_INPUT, Result, RunIdentity, RunMode,
    SUMMARY_FIELDS, Schedule, State, insert_job, payload, random_id,
};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS workflows (
        id TEXT PRIMARY KEY NOT NULL,
        app_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        cancelled_at INTEGER,
        subject TEXT,
        personal INTEGER NOT NULL CHECK(personal IN (0,1) AND (subject IS NOT NULL OR personal=0))
    ) STRICT;
    CREATE INDEX IF NOT EXISTS workflows_by_app ON workflows(app_id,created_at,id);
    CREATE TRIGGER IF NOT EXISTS workflow_terminal_step
    AFTER UPDATE OF state ON scheduled_jobs
    WHEN NEW.state IN ('failed','uncertain','cancelled') AND NEW.state<>OLD.state
    BEGIN
        UPDATE scheduled_jobs SET state='cancelled', finished_at=NEW.finished_at
        WHERE workflow=NEW.workflow AND ordinal>NEW.ordinal
          AND state IN ('awaiting_approval','pending','claimed') AND dispatched_at IS NULL;
    END;
";

pub(super) const MAX_STEPS: usize = 16;

pub struct WorkflowRequest {
    pub(super) approved_id: Option<String>,
    pub app_id: String,
    pub steps: Vec<WorkflowStep>,
    pub owner: Option<WorkflowOwner>,
}

#[derive(serde::Deserialize, Serialize)]
pub struct WorkflowStep {
    #[serde(flatten)]
    pub target: Schedule,
    pub approval_required: bool,
    pub from_previous: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_accounts: Option<super::ApprovalBindings>,
}

pub struct WorkflowOwner {
    pub subject: String,
    pub personal: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowState {
    Waiting,
    Running,
    Cancelling,
    Cancelled,
    Failed,
    Uncertain,
    Completed,
}

#[derive(Debug, Serialize)]
pub struct Workflow {
    pub id: String,
    pub app_id: String,
    pub created_at: i64,
    pub cancelled_at: Option<i64>,
    pub state: WorkflowState,
    pub steps: Vec<JobSummary>,
    pub run_as: RunMode,
    #[serde(skip)]
    pub(super) identity: RunIdentity,
}

impl WorkflowRequest {
    pub fn new(app_id: String, steps: Vec<WorkflowStep>, owner: Option<WorkflowOwner>) -> Self {
        Self {
            app_id,
            steps,
            owner,
            approved_id: None,
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        if !(1..=MAX_STEPS).contains(&self.steps.len()) {
            return Err(JobError::Invalid("workflow step count"));
        }
        if self.owner.is_none()
            && self
                .steps
                .iter()
                .any(|step| step.target.app_id != self.app_id)
        {
            return Err(JobError::Invalid("workflow owner"));
        }
        for (ordinal, step) in self.steps.iter().enumerate() {
            validate_bindings(step, ordinal)?;
        }
        Ok(())
    }

    pub(super) fn insert(self, tx: &Connection, now: i64) -> Result<Workflow> {
        self.validate()?;
        let id = self.approved_id.map_or_else(random_id::<16>, Ok)?;
        let owner = self.owner.as_ref();
        tx.execute(
            "INSERT INTO workflows (id,app_id,created_at,subject,personal) VALUES (?1,?2,?3,?4,?5)",
            params![
                id,
                self.app_id,
                now,
                owner.map(|o| &o.subject),
                owner.is_some_and(|o| o.personal)
            ],
        )?;
        for (ordinal, step) in self.steps.into_iter().enumerate() {
            let bindings = (!step.from_previous.is_empty())
                .then(|| serde_json::to_string(&step.from_previous))
                .transpose()?;
            insert_job(
                tx,
                &step.target,
                now,
                step.approval_required,
                super::Origin::Step {
                    workflow: &id,
                    ordinal,
                    bindings,
                },
                step.selected_accounts.as_ref(),
            )?;
        }
        read_workflow(tx, &self.app_id, &id)
    }
}

impl JobStore {
    pub(crate) fn saved_plan(&self, app: &str, id: &str) -> rusqlite::Result<Option<Value>> {
        let db = crate::sqlite::connect(&self.database, false)?;
        if let Some(schedule) = db
            .query_row(
                "SELECT r.schedule,r.name,r.next_due FROM schedule_receipts r
                 JOIN recurring_schedules s ON s.id=r.schedule
                 WHERE r.work_id=?1 AND s.app_id=?2
                 UNION ALL
                 SELECT id,name,next_due FROM recurring_schedules WHERE id=?1 AND app_id=?2
                 AND NOT EXISTS (SELECT 1 FROM schedule_receipts WHERE work_id=?1)",
                [id, app],
                |row| {
                    Ok(json!({
                        "id": row.get::<_,String>(0)?, "name": row.get::<_, Option<String>>(1)?,
                        "next_due": row.get::<_, Option<i64>>(2)?
                    }))
                },
            )
            .optional()?
        {
            return Ok(Some(schedule));
        }
        let mut jobs = db.prepare(
            "SELECT j.id,j.app_id,j.ordinal FROM workflows AS w JOIN scheduled_jobs AS j ON j.workflow=w.id
             WHERE w.id=?1 AND w.app_id=?2
             UNION ALL
             SELECT id,app_id,0 FROM scheduled_jobs WHERE id=?1 AND app_id=?2 AND workflow IS NULL
             ORDER BY ordinal",
        )?;
        let steps = jobs
            .query_map([id, app], |row| {
                Ok(json!({ "id":row.get::<_, String>(0)?, "app_id":row.get::<_, String>(1)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((!steps.is_empty()).then(|| json!({"id":id,"steps":steps})))
    }

    pub fn create_workflow(&self, request: WorkflowRequest, now: i64) -> Result<Workflow> {
        self.write(|tx| request.insert(tx, now))
            .inspect(|_| self.notify())
    }

    pub fn workflow(&self, app: &str, id: &str) -> Result<Workflow> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        read_workflow(&tx, app, id)
    }

    pub fn list_workflows(&self, app: &str, limit: u32) -> Result<Vec<Workflow>> {
        self.workflows_matching(app, None, limit)
    }

    pub(super) fn workflows_matching(
        &self,
        app: &str,
        viewer: Option<(&Accounts, &Principal, bool)>,
        limit: u32,
    ) -> Result<Vec<Workflow>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (subject, shared) = viewer.map_or((None, true), |(_, actor, shared)| {
            (Some(actor.subject()), shared)
        });
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        let mut statement = tx.prepare(
            "SELECT id,created_at,cancelled_at
             FROM workflows WHERE app_id=?1 AND (?2 IS NULL OR coalesce(subject=?2, ?3)) ORDER BY created_at DESC,id",
        )?;
        let matches = statement.query_map(params![app, subject, shared], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        let mut visible = Vec::new();
        for row in matches {
            let (id, created, cancelled) = row?;
            let workflow = workflow_with_steps(&tx, app, id, created, cancelled)?;
            if let Some((accounts, actor, shared)) = viewer
                && !workflow.identity.visible_to(accounts, actor, shared)?
            {
                continue;
            }
            visible.push(workflow);
            if visible.len() == limit.min(100) as usize {
                break;
            }
        }
        Ok(visible)
    }

    pub fn cancel_workflow(&self, app: &str, id: &str, now: i64) -> Result<Workflow> {
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let workflow = read_workflow(&tx, app, id)?;
        if workflow.cancelled_at.is_some() {
            return Ok(workflow);
        }
        if !matches!(
            workflow.state,
            WorkflowState::Waiting | WorkflowState::Running
        ) {
            return Err(JobError::Conflict);
        }
        stop_steps(&tx, id, now)?;
        let workflow = read_workflow(&tx, app, id)?;
        tx.commit()?;
        self.notify();
        Ok(workflow)
    }
}

pub(super) fn stop_steps(tx: &Connection, id: &str, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE workflows SET cancelled_at=?2 WHERE id=?1",
        params![id, now],
    )?;
    tx.execute(
        "UPDATE scheduled_jobs SET state='cancelled', finished_at=?2
             WHERE workflow=?1
               AND state IN ('awaiting_approval','pending','claimed') AND dispatched_at IS NULL",
        params![id, now],
    )?;
    Ok(())
}

fn validate_bindings(step: &WorkflowStep, ordinal: usize) -> Result<()> {
    if step.from_previous.is_empty() {
        return Ok(());
    }
    let input = step
        .target
        .input
        .as_object()
        .ok_or(JobError::Invalid("workflow input bindings"))?;
    if ordinal == 0
        || step.from_previous.len() > 32
        || step.from_previous.iter().any(|(key, pointer)| {
            key.is_empty()
                || key.len() > 128
                || input.contains_key(key)
                || pointer.len() > 512
                || !valid_pointer(pointer)
        })
    {
        return Err(JobError::Invalid("workflow input bindings"));
    }
    Ok(())
}

fn valid_pointer(pointer: &str) -> bool {
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return false;
    }
    let mut bytes = pointer.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return false;
        }
    }
    true
}

pub(super) struct NextInput {
    id: String,
    app: String,
    input: std::result::Result<String, Failure>,
}

pub(super) fn resolve_next_input(
    db: &Connection,
    predecessor: &JobSummary,
    result: Option<&Value>,
    runtime: Option<&AppRuntime>,
) -> Result<Option<NextInput>> {
    let next = db
        .query_row(
            "SELECT successor.id,successor.input,successor.pending_inputs,successor.app_id,
                    successor.version,successor.tool
             FROM scheduled_jobs AS step JOIN scheduled_jobs AS successor
               ON successor.workflow=step.workflow AND successor.ordinal=step.ordinal+1
             WHERE step.id=?1 AND successor.pending_inputs IS NOT NULL
               AND successor.state IN ('pending','awaiting_approval')",
            [&predecessor.id],
            |row| {
                Ok((
                    row.get(0)?,
                    crate::sqlite::json(row, 1)?,
                    crate::sqlite::json(row, 2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, input, bindings, app, version, tool)) = next else {
        return Ok(None);
    };
    let resolved = result.and_then(|result| bind_previous(input, result, bindings));
    let input = match (resolved, runtime) {
        (None, _) => Err(Failure::InvalidInput),
        (Some((_, encoded)), None) => Ok(encoded),
        (Some((value, encoded)), Some(runtime)) => {
            match runtime.validate_workflow_input(&app, &version, &tool, &value) {
                Ok(()) => Ok(encoded),
                Err(InvocationError::Input) => Err(Failure::InvalidInput),
                Err(_) => Err(Failure::VersionUnavailable),
            }
        }
    };
    Ok(Some(NextInput { id, app, input }))
}

impl NextInput {
    pub(super) fn apply(
        self,
        db: &Connection,
        predecessor: &JobSummary,
        sources: &super::ResultSources,
        now: i64,
    ) -> Result<()> {
        match self.input {
            Ok(input) => {
                let mut inherited = sources.clone();
                if self.app != predecessor.app_id {
                    inherited.entry(predecessor.app_id.clone()).or_default();
                }
                db.execute(
                    "UPDATE scheduled_jobs SET input=?2,pending_inputs=NULL,source_accounts=?3
                     WHERE id=?1 AND pending_inputs IS NOT NULL AND state IN ('pending','awaiting_approval')",
                    params![self.id, input, super::encode_sources(&inherited)?],
                )?;
            }
            Err(reason) => {
                db.execute(
                    "UPDATE scheduled_jobs SET state='failed',finished_at=?2,failure=?3
                     WHERE id=?1 AND pending_inputs IS NOT NULL AND state IN ('pending','awaiting_approval')",
                    params![self.id, now, reason.database()],
                )?;
            }
        }
        Ok(())
    }
}

fn bind_previous(
    mut input: Value,
    result: &Value,
    bindings: BTreeMap<String, String>,
) -> Option<(Value, String)> {
    let properties = input.as_object_mut()?;
    let mut remaining = MAX_SCHEDULED_INPUT;
    for (key, pointer) in bindings {
        let value = result.pointer(&pointer)?;
        remaining = remaining.checked_sub(payload(value).ok()?.len())?;
        properties.insert(key, value.clone());
    }
    let encoded = super::scheduled_payload(&input).ok()?;
    Some((input, encoded))
}

fn read_workflow(db: &Connection, app: &str, id: &str) -> Result<Workflow> {
    let (created, cancelled) = db
        .query_row(
            "SELECT created_at,cancelled_at FROM workflows WHERE id=?1 AND app_id=?2",
            params![id, app],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(JobError::NotFound)?;
    workflow_with_steps(db, app, id.into(), created, cancelled)
}

fn workflow_with_steps(
    db: &Connection,
    app: &str,
    id: String,
    created_at: i64,
    cancelled_at: Option<i64>,
) -> Result<Workflow> {
    let mut statement = db.prepare(&format!(
        "SELECT {SUMMARY_FIELDS} FROM scheduled_jobs
         WHERE workflow=?1 ORDER BY ordinal"
    ))?;
    let steps = statement
        .query_map([&id], JobSummary::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let state = match steps
        .iter()
        .enumerate()
        .find(|(_, step)| step.state != State::Completed)
    {
        Some((_, step)) if step.state == State::Failed => WorkflowState::Failed,
        Some((_, step)) if step.state == State::Uncertain => WorkflowState::Uncertain,
        Some((_, step)) if step.state == State::Cancelled => WorkflowState::Cancelled,
        Some(_) if cancelled_at.is_some() => WorkflowState::Cancelling,
        Some((0, step))
            if matches!(step.state, State::Pending | State::AwaitingApproval)
                && step.dispatched_at.is_none() =>
        {
            WorkflowState::Waiting
        }
        Some(_) => WorkflowState::Running,
        None => WorkflowState::Completed,
    };
    let identity = RunIdentity::workflow(db, &id)?;
    Ok(Workflow {
        id,
        app_id: app.into(),
        created_at,
        cancelled_at,
        state,
        steps,
        run_as: identity.mode(),
        identity,
    })
}
