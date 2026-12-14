use super::selections::{Selections, StepAccount};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::ops::ControlFlow;

use super::{
    Cadence, Effect, Failure, JobError, JobStore, JobSummary, Result, RunIdentity, RunMode,
    Schedule, State, WorkflowOwner, WorkflowRequest, WorkflowStep, insert_job, random_id,
    schedule_input,
};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS recurring_schedules (
        id TEXT PRIMARY KEY NOT NULL,
        app_id TEXT NOT NULL,
        version TEXT NOT NULL,
        tool TEXT NOT NULL,
        effect TEXT NOT NULL CHECK(effect IN ('local','external')),
        input TEXT NOT NULL CHECK(json_valid(input)),
        cadence TEXT NOT NULL CHECK(CASE
            WHEN json_type(cadence,'$.every_seconds')='integer' THEN
                json_extract(cadence,'$.every_seconds') BETWEEN 60 AND 31536000
                AND json_remove(cadence,'$.every_seconds')='{}'
            WHEN json_type(cadence,'$.cron.expression')='text'
                 AND json_type(cadence,'$.cron.timezone')='text' THEN
                json_remove(cadence,'$.cron.expression','$.cron.timezone')='{\"cron\":{}}'
            ELSE 0
        END),
        subject TEXT CHECK(subject<>''),
        name TEXT CHECK(name IS NULL OR (length(name) BETWEEN 1 AND 96 AND declaration IS NULL)),
        declaration TEXT,
        automatic INTEGER NOT NULL CHECK(automatic=0 OR (automatic=1 AND subject IS NOT NULL AND declaration IS NOT NULL)),
        manually_paused INTEGER NOT NULL DEFAULT 0 CHECK(manually_paused IN (0,1)),
        approval_required INTEGER NOT NULL CHECK(approval_required IN (0,1)),
        next_due INTEGER,
        created_at INTEGER NOT NULL,
        cancelled_at INTEGER,
        last_job TEXT REFERENCES scheduled_jobs(id)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS recurring_workflows (
        id TEXT PRIMARY KEY NOT NULL REFERENCES recurring_schedules(id),
        steps TEXT NOT NULL CHECK(json_type(steps)='array' AND json_array_length(steps) BETWEEN 1 AND 16),
        personal INTEGER NOT NULL CHECK(personal IN (0,1)),
        created_by TEXT,
        created_via TEXT
    ) STRICT;
    CREATE TABLE IF NOT EXISTS schedule_receipts (
        work_id TEXT PRIMARY KEY NOT NULL,
        schedule TEXT NOT NULL REFERENCES recurring_schedules(id),
        name TEXT,
        next_due INTEGER
    ) STRICT;
    CREATE TABLE IF NOT EXISTS schedule_edits (
        schedule TEXT PRIMARY KEY NOT NULL REFERENCES recurring_schedules(id),
        previous_job TEXT NOT NULL REFERENCES scheduled_jobs(id)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS schedule_receipts_by_schedule ON schedule_receipts(schedule);
    CREATE UNIQUE INDEX IF NOT EXISTS active_declaration ON recurring_schedules(app_id,declaration,ifnull(subject,''))
    WHERE cancelled_at IS NULL AND declaration IS NOT NULL;
    CREATE INDEX IF NOT EXISTS recurring_schedules_due ON recurring_schedules(next_due,id)
    WHERE cancelled_at IS NULL AND manually_paused=0;
    CREATE INDEX IF NOT EXISTS recurring_schedules_app ON recurring_schedules(app_id,created_at,id);
";

pub(super) fn open(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    Ok(())
}

pub(super) const JOIN: &str = "recurring_schedules AS series
     LEFT JOIN recurring_workflows AS plan ON plan.id=series.id
     LEFT JOIN scheduled_jobs AS anchor ON anchor.id=series.last_job
     LEFT JOIN scheduled_jobs AS last ON last.id=coalesce((
        SELECT id FROM scheduled_jobs
        WHERE workflow=anchor.workflow AND state<>'completed' ORDER BY ordinal LIMIT 1
     ), anchor.id)
     LEFT JOIN schedule_edits AS edit ON edit.schedule=series.id AND edit.previous_job=last.id";
const VISIBLE: &str = "(?3 IS NULL OR coalesce(
    series.subject=?3, ?4))";
pub(super) const RESUMABLE: &str = "series.cancelled_at IS NULL AND series.next_due IS NOT NULL
     AND (last.id IS NULL OR (last.state<>'uncertain'
         AND (edit.schedule IS NOT NULL OR coalesce(last.failure,'') NOT IN ('access_denied','invalid_input'))))";
const READY: &str = "series.manually_paused=0 AND (last.id IS NULL OR last.state IN ('completed','cancelled','failed'))";
const FIELDS: &str = "series.id,series.app_id,series.version,series.tool,series.cadence,
    series.approval_required,series.next_due,series.created_at,series.cancelled_at,last.id,
    last.state,last.failure,coalesce(plan.personal,series.subject IS NOT NULL),series.manually_paused,
    coalesce(plan.steps,'[]'),anchor.workflow,series.declaration,coalesce(series.name,series.declaration),
    CASE WHEN series.declaration IS NOT NULL AND series.subject IS NOT NULL THEN series.automatic END,
    series.subject IS NOT NULL AND plan.personal IS 0,
    (SELECT work_id FROM schedule_receipts WHERE schedule=series.id ORDER BY rowid DESC LIMIT 1),
    edit.schedule IS NOT NULL";

#[derive(Debug, serde::Deserialize, Serialize)]
pub struct ScheduledStep {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(skip_deserializing)]
    pub retired: bool,
    #[serde(skip_serializing)]
    selected_accounts: Option<super::ApprovalBindings>,
    #[serde(skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    accounts: Vec<StepAccount>,
    pub app_id: String,
    pub version: String,
    pub tool: String,
    pub approval_required: bool,
}

impl ScheduledStep {
    pub(crate) fn selected_accounts(&self) -> Option<&super::ApprovalBindings> {
        self.selected_accounts.as_ref()
    }
}

#[derive(Debug, Serialize)]
pub struct RecurringSchedule {
    pub id: String,
    #[serde(skip)]
    pub(super) revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub app_id: String,
    pub version: String,
    pub tool: String,
    #[serde(flatten)]
    pub cadence: Cadence,
    pub approval_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_approval: Option<bool>,
    pub next_due: Option<i64>,
    #[serde(skip)]
    pub(super) saved_due: Option<i64>,
    pub created_at: i64,
    pub cancelled_at: Option<i64>,
    pub last_job: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ScheduledStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_workflow: Option<String>,
    #[serde(skip)]
    pub(super) declaration: Option<String>,
    pub last_state: Option<State>,
    pub last_failure: Option<Failure>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub edited_since_last_run: bool,
    pub run_as: RunMode,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub requires_owner_access: bool,
    pub paused: bool,
    pub manually_paused: bool,
    pub suspended: bool,
    pub selected_accounts: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub account_changed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub version_unavailable: bool,
}

fn schedule_cursor(cursor: &str) -> Option<(bool, i64, &str)> {
    let (cancelled, rest) = cursor.split_once('.')?;
    let (created_at, id) = rest.split_once('.')?;
    if id.len() != 32 || !super::lower_hex(id) {
        return None;
    }
    Some((cancelled.parse().ok()?, created_at.parse().ok()?, id))
}

impl RecurringSchedule {
    pub(super) fn check_revision(&self, store: &JobStore) -> Result<()> {
        if revision(&store.connect(false)?, &self.id)? != self.revision {
            return Err(JobError::ScheduleConflict(
                "The schedule changed. Review it again.",
            ));
        }
        Ok(())
    }

    pub(super) fn pins(&self) -> impl Iterator<Item = (String, String)> + Clone {
        self.steps
            .iter()
            .map(|s| (s.app_id.clone(), s.version.clone()))
            .chain([(self.app_id.clone(), self.version.clone())])
    }

    pub(super) fn check_editable(&self) -> Result<()> {
        if self.cancelled_at.is_some() {
            return Err(JobError::NotFound);
        }
        if self.declaration.is_some() {
            return Err(JobError::ScheduleConflict(
                "This schedule is defined by the app. Change it in the app source.",
            ));
        }
        match self.last_state {
            None | Some(State::Completed | State::Cancelled | State::Failed) => Ok(()),
            Some(State::Uncertain) => Err(JobError::ScheduleConflict(
                "The last run may have taken effect. Check the destination before replacing this schedule.",
            )),
            _ => Err(JobError::ScheduleConflict(
                "Finish or cancel the current run before editing the schedule.",
            )),
        }
    }

    pub(super) fn cursor(&self) -> String {
        format!(
            "{}.{}.{}",
            self.cancelled_at.is_some(),
            self.created_at,
            self.id
        )
    }

    pub(super) fn show_accounts(&mut self, selections: &mut Selections<'_>) -> Result<()> {
        for step in &mut self.steps {
            if let Some(pins) = &step.selected_accounts {
                step.accounts = selections.resolve(&step.app_id, pins)?;
                self.account_changed |= step.accounts.iter().any(|a| a.change.is_some());
            }
        }
        Ok(())
    }

    pub(super) fn restricted(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.selected_accounts.is_some())
    }

    pub(super) fn selection(&self, app: &str) -> Option<super::ApprovalBindings> {
        self.steps
            .iter()
            .filter(|step| step.app_id == app)
            .filter_map(|step| step.selected_accounts.clone())
            .reduce(|mut accounts, next| {
                accounts.extend(next);
                accounts
            })
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let last_state = if matches!(row.get_ref(10)?, rusqlite::types::ValueRef::Null) {
            None
        } else {
            Some(State::from_row(row, 10)?)
        };
        let last_failure = Failure::from_row(row, 11)?;
        let cancelled_at: Option<i64> = row.get(8)?;
        let next_due: Option<i64> = row.get(6)?;
        let manually_paused = row.get(13)?;
        let edited_since_last_run: bool = row.get(21)?;
        let suspended = cancelled_at.is_none()
            && (next_due.is_none()
                || last_state == Some(State::Uncertain)
                || !edited_since_last_run
                    && matches!(
                        last_failure,
                        Some(Failure::AccessDenied | Failure::InvalidInput)
                    ));
        let paused = cancelled_at.is_none() && (manually_paused || suspended);
        let steps: Vec<ScheduledStep> = crate::sqlite::json(row, 14)?;
        Ok(Self {
            id: row.get(0)?,
            revision: row.get(20)?,
            app_id: row.get(1)?,
            version: row.get(2)?,
            tool: row.get(3)?,
            cadence: crate::sqlite::json(row, 4)?,
            approval_required: row.get(5)?,
            next_due: if paused { None } else { next_due },
            saved_due: next_due,
            created_at: row.get(7)?,
            cancelled_at,
            last_job: row.get(9)?,
            account_changed: false,
            version_unavailable: false,
            selected_accounts: steps.iter().any(|step| {
                step.selected_accounts
                    .as_ref()
                    .is_some_and(|pins| !pins.is_empty())
            }),
            steps,
            last_workflow: row.get(15)?,
            declaration: row.get(16)?,
            name: row.get(17)?,
            automatic_approval: row.get(18)?,
            requires_owner_access: row.get(19)?,
            last_state,
            last_failure,
            edited_since_last_run,
            run_as: if row.get(12)? {
                RunMode::Personal
            } else {
                RunMode::App
            },
            paused,
            manually_paused,
            suspended,
        })
    }
}

pub(super) enum ScheduleName<'a> {
    Label(&'a str),
    Declared { name: &'a str, automatic: bool },
}

impl WorkflowRequest {
    fn recurring_effect(&self) -> Effect {
        if self
            .steps
            .iter()
            .any(|s| s.target.effect == Effect::External)
        {
            Effect::External
        } else {
            Effect::Local
        }
    }
}

fn save_receipt(
    db: &Connection,
    work_id: &str,
    schedule: &str,
    name: Option<&str>,
    due: Option<i64>,
) -> Result<()> {
    db.execute(
        "INSERT INTO schedule_receipts(work_id,schedule,name,next_due) VALUES (?1,?2,?3,?4)",
        params![work_id, schedule, name, due],
    )?;
    Ok(())
}

impl JobStore {
    pub(super) fn schedule_workflow(
        &self,
        request: WorkflowRequest,
        version: &str,
        mut cadence: Cadence,
        name: Option<&str>,
        origin: Option<(&str, &str)>,
        now: i64,
    ) -> Result<RecurringSchedule> {
        validate_plan(&request, version, now)?;
        let due = cadence.initial_due(request.steps[0].target.due_at, now)?;
        let approval_required = request.steps.iter().any(|s| s.approval_required);
        let effect = request.recurring_effect();
        let owner = request.owner.as_ref();
        let (created_by, created_via) = origin.unzip();
        let approved = request.approved_id.is_some();
        let id = request.approved_id.map_or_else(random_id::<16>, Ok)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO recurring_schedules
                (id,app_id,version,tool,effect,input,cadence,approval_required,next_due,created_at,subject,automatic,name)
                VALUES (?1,?2,?3,'workflow',?4,'{}',?5,?6,?7,?8,?9,0,?10)",
                params![
                    id, request.app_id, version, effect.database(), serde_json::to_string(&cadence)?,
                    approval_required, due, now, owner.map(|o| &o.subject), name,
                ],
            )?;
            tx.execute(
                "INSERT INTO recurring_workflows (id,steps,personal,created_by,created_via) VALUES (?1,?2,?3,?4,?5)",
                params![id, serde_json::to_string(&request.steps)?, owner.is_some_and(|o| o.personal), created_by, created_via],
            )?;
            if approved {
                save_receipt(tx, &id, &id, name, Some(due))?;
            }
            read_created(tx, &id)
        })
        .inspect(|_| self.notify())
    }

    pub(super) fn edit_workflow(
        &self,
        before: &RecurringSchedule,
        request: WorkflowRequest,
        mut cadence: Cadence,
        name: Option<&str>,
        now: i64,
    ) -> Result<RecurringSchedule> {
        before.check_editable()?;
        let work_id = request.approved_id.as_deref().ok_or(JobError::Conflict)?;
        validate_plan(&request, &before.version, now)?;
        let first = &request.steps[0].target;
        let due = cadence.initial_due(first.due_at, now)?;
        let approval_required = request.steps.iter().any(|s| s.approval_required);
        let standalone = before.steps.is_empty()
            && request.steps.len() == 1
            && first.app_id == before.app_id
            && request.steps[0].selected_accounts.is_none();
        let (tool, input) = if standalone {
            (first.tool.as_str(), serde_json::to_string(&first.input)?)
        } else {
            ("workflow", "{}".into())
        };
        self.write(|tx| {
            let current = read_created(tx, &before.id)?;
            if current.revision != before.revision
                || current.last_job != before.last_job
                || current.manually_paused != before.manually_paused
                || current.saved_due != before.saved_due
                || current.cancelled_at.is_some()
                || current.version != before.version
                || due <= now
            {
                return Err(JobError::ScheduleConflict(
                    "The schedule or its last run changed. Review it again.",
                ));
            }
            if before.revision.is_none() {
                save_receipt(
                    tx,
                    &before.id,
                    &before.id,
                    before.name.as_deref(),
                    before.saved_due,
                )?;
            }
            tx.execute(
                "UPDATE recurring_schedules SET
                    name=?2,cadence=?3,next_due=?4,tool=?5,input=?6,effect=?7,approval_required=?8
                 WHERE id=?1",
                params![
                    before.id,
                    name,
                    serde_json::to_string(&cadence)?,
                    due,
                    tool,
                    input,
                    request.recurring_effect().database(),
                    approval_required
                ],
            )?;
            if let Some(job) = &before.last_job {
                tx.execute(
                    "INSERT INTO schedule_edits(schedule,previous_job) VALUES (?1,?2)
                     ON CONFLICT(schedule) DO UPDATE SET previous_job=excluded.previous_job",
                    params![before.id, job],
                )?;
            }
            if !standalone {
                tx.execute(
                    "INSERT INTO recurring_workflows(id,steps,personal) VALUES (?1,?2,?3)
                     ON CONFLICT(id) DO UPDATE SET steps=excluded.steps",
                    params![
                        before.id,
                        serde_json::to_string(&request.steps)?,
                        before.run_as == RunMode::Personal
                    ],
                )?;
            }
            save_receipt(
                tx,
                work_id,
                &before.id,
                name,
                (!before.manually_paused).then_some(due),
            )?;
            read_created(tx, &before.id)
        })
        .inspect(|_| self.notify())
    }

    pub fn create_recurring(
        &self,
        target: Schedule,
        every_seconds: u32,
        approval_required: bool,
        now: i64,
    ) -> Result<RecurringSchedule> {
        self.create_recurring_as(
            target,
            Cadence::Interval { every_seconds },
            approval_required,
            now,
            RunIdentity::App,
            None,
        )
    }

    pub(super) fn create_recurring_as(
        &self,
        mut target: Schedule,
        mut cadence: Cadence,
        approval_required: bool,
        now: i64,
        identity: RunIdentity,
        name: Option<ScheduleName<'_>>,
    ) -> Result<RecurringSchedule> {
        if !matches!(identity, RunIdentity::App | RunIdentity::Personal { .. }) {
            return Err(JobError::Invalid("recurrence identity"));
        }
        target.due_at = cadence.initial_due(target.due_at, now)?;
        let input = schedule_input(&target, now)?;
        let id = random_id::<16>()?;
        self.write(|tx| {
            let (label, declaration, automatic) = match name {
                Some(ScheduleName::Declared { name, automatic }) => {
                    super::declared::reserve(tx, &target, name, identity.subject(), now)?;
                    (None, Some(name), automatic)
                }
                Some(ScheduleName::Label(label)) => (Some(label), None, false),
                None => (None, None, false),
            };
            tx.execute(
                "INSERT INTO recurring_schedules
             (id,app_id,version,tool,effect,input,cadence,approval_required,next_due,created_at,subject,declaration,automatic,name)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    id,
                    target.app_id,
                    target.version,
                    target.tool,
                    target.effect.database(),
                    input,
                    serde_json::to_string(&cadence)?,
                    approval_required,
                    target.due_at,
                    now, identity.subject(), declaration, automatic, label,
                ],
            )?;
            read_created(tx, &id)
        })
        .inspect(|_| self.notify())
    }

    pub fn list_recurring(&self, app: &str, limit: u32) -> Result<Vec<RecurringSchedule>> {
        self.recurring_visible_to(app, None, limit)
    }

    pub(super) fn recurring_visible_to(
        &self,
        app: &str,
        viewer: Option<(&str, bool)>,
        limit: u32,
    ) -> Result<Vec<RecurringSchedule>> {
        self.recurring_matching(app, viewer, limit.min(100) as usize, None, |_| Ok(true))
    }

    pub(super) fn visit_active_schedules(
        &self,
        subject: &str,
        after: &str,
        id: Option<&str>,
        connection: Option<&str>,
        visit: impl FnMut(RecurringSchedule) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        let db = self.connect(false)?;
        let mut query = db.prepare(&format!(
            "SELECT {FIELDS} FROM {JOIN}
             WHERE series.cancelled_at IS NULL AND (series.subject IS NULL OR series.subject=?1)
             AND series.id>?2 AND (?3 IS NULL OR series.id=?3)
             AND (?4 IS NULL OR (plan.created_by=?1 AND plan.created_via=?4)) ORDER BY series.id"
        ))?;
        Self::visit_schedules(query.query(params![subject, after, id, connection])?, visit)
    }

    pub(super) fn recurring_matching(
        &self,
        app: &str,
        viewer: Option<(&str, bool)>,
        limit: usize,
        after: Option<&str>,
        mut visible: impl FnMut(&RecurringSchedule) -> Result<bool>,
    ) -> Result<Vec<RecurringSchedule>> {
        let (subject, shared) =
            viewer.map_or((None, true), |(subject, shared)| (Some(subject), shared));
        let cursor = after
            .map(|value| schedule_cursor(value).ok_or(JobError::Invalid("schedule cursor")))
            .transpose()?;
        let db = self.connect(false)?;
        let mut statement = db.prepare(&format!(
            "SELECT {FIELDS} FROM {JOIN}
             WHERE series.app_id=?1 AND (?2 IS NULL OR coalesce(series.subject=?2, ?3))
             AND (?4 IS NULL OR (series.cancelled_at IS NOT NULL, -series.created_at, series.id)
                > (?4, -?5, ?6))
             ORDER BY series.cancelled_at IS NOT NULL,series.created_at DESC,series.id"
        ))?;
        let args = params![
            app,
            subject,
            shared,
            cursor.map(|c| c.0),
            cursor.map(|c| c.1),
            cursor.map(|c| c.2)
        ];
        let mut result = Vec::new();
        if limit > 0 {
            Self::visit_schedules(statement.query(args)?, |rule| {
                if visible(&rule)? {
                    result.push(rule);
                }
                Ok(if result.len() == limit {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                })
            })?;
        }
        Ok(result)
    }

    fn visit_schedules(
        mut rows: rusqlite::Rows<'_>,
        mut visit: impl FnMut(RecurringSchedule) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        while let Some(row) = rows.next()? {
            let rule = match RecurringSchedule::from_row(row) {
                Err(rusqlite::Error::FromSqlConversionFailure(14, ..)) => continue,
                other => other?,
            };
            if visit(rule)?.is_break() {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn active_declarations(
        &self,
        app: &str,
        subject: &str,
        version: &str,
    ) -> Result<std::collections::BTreeMap<String, RecurringSchedule>> {
        let db = self.connect(false)?;
        let mut rows=db.prepare(&format!("SELECT {FIELDS} FROM {JOIN}
            WHERE series.app_id=?1 AND (series.subject IS NULL OR series.subject=?2)
            AND series.version=?3 AND series.cancelled_at IS NULL AND series.declaration IS NOT NULL"))?;
        Ok(rows
            .query_map(params![app, subject, version], |row| {
                Ok((row.get("declaration")?, RecurringSchedule::from_row(row)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn set_recurring_paused(
        &self,
        access: ScheduleAccess<'_>,
        paused: bool,
        now: i64,
    ) -> Result<RecurringSchedule> {
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rule = access.read(&tx)?;
        if rule.cancelled_at.is_some() {
            return Err(JobError::ScheduleConflict(
                "This schedule has been cancelled.",
            ));
        }
        if !paused {
            access.require_active(&rule)?;
            if rule.suspended {
                return Err(JobError::ScheduleConflict(
                    "This schedule is suspended. Review the last run before creating a replacement.",
                ));
            }
        }
        if paused == rule.manually_paused {
            return Ok(rule);
        }
        if paused {
            tx.execute(
                "UPDATE recurring_schedules SET manually_paused=1 WHERE id=?1",
                [access.id],
            )?;
        } else {
            let due = tx.query_row(
                "SELECT next_due FROM recurring_schedules WHERE id=?1",
                [access.id],
                |row| row.get(0),
            )?;
            let next_due = rule.cadence.advance(due, now)?;
            tx.execute(
                "UPDATE recurring_schedules SET manually_paused=0,next_due=?2 WHERE id=?1",
                params![access.id, next_due],
            )?;
        }
        let updated = access.read(&tx)?;
        tx.commit()?;
        self.notify();
        Ok(updated)
    }

    pub(super) fn run_recurring_now(
        &self,
        access: ScheduleAccess<'_>,
        now: i64,
        approved_id: Option<String>,
    ) -> Result<JobSummary> {
        self.write(|tx| {
            let rule = access.read(tx)?;
            access.require_active(&rule)?;
            let occurrence = tx
                .query_row(
                    &format!("SELECT {OCCURRENCE} FROM {JOIN} WHERE series.id=?1 AND {RESUMABLE} AND {READY}"),
                    [access.id],
                    Occurrence::from_row,
                )
                .optional()?
                .ok_or(JobError::ScheduleConflict(
                    "Enable the schedule and finish or cancel its current run before running it now.",
                ))?;
            let next_due = occurrence.next_due(now)?;
            occurrence.enqueue(tx, now, Some(now), next_due, approved_id)
        })
        .inspect(|_| self.notify())
    }

    pub fn cancel_recurring(&self, app: &str, id: &str, now: i64) -> Result<()> {
        self.cancel_recurring_for(app, id, now, None)
    }

    pub(super) fn cancel_recurring_for(
        &self,
        app: &str,
        id: &str,
        now: i64,
        viewer: Option<(&str, bool)>,
    ) -> Result<()> {
        let (subject, shared) =
            viewer.map_or((None, true), |(subject, shared)| (Some(subject), shared));
        self.write(|tx| {
            let last_job: Option<String> = tx
                .query_row(
                    "UPDATE recurring_schedules SET cancelled_at=coalesce(cancelled_at,?3),next_due=NULL
                 WHERE app_id=?1 AND id=?2 AND (?4 IS NULL OR coalesce(
                    subject=?4, ?5
                 )) RETURNING last_job",
                    params![app, id, now, subject, shared],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(JobError::NotFound)?;
            if let Some(last_job) = last_job {
                stop_occurrence(tx, &last_job, now)?;
            }
            Ok(())
        })
        .inspect(|_| self.notify())
    }
}

fn read_created(tx: &Connection, id: &str) -> Result<RecurringSchedule> {
    Ok(tx.query_row(
        &format!("SELECT {FIELDS} FROM {JOIN} WHERE series.id=?1"),
        [id],
        RecurringSchedule::from_row,
    )?)
}

fn stop_occurrence(tx: &Connection, job: &str, now: i64) -> Result<()> {
    let workflow: Option<String> = tx.query_row(
        "SELECT workflow FROM scheduled_jobs WHERE id=?1",
        [job],
        |row| row.get(0),
    )?;
    if let Some(id) = workflow {
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_jobs WHERE workflow=?1
             AND state IN ('pending','claimed','awaiting_approval','dispatched'))",
            [&id],
            |row| row.get(0),
        )?;
        if active {
            super::workflows::stop_steps(tx, &id, now)?;
        }
    } else {
        tx.execute(super::CANCEL_JOB, params![job, now])?;
    }
    Ok(())
}

pub(super) fn retire(tx: &Connection, app: &str, now: i64) -> Result<()> {
    let mut statement = tx.prepare(
        "UPDATE recurring_schedules SET cancelled_at=?2,next_due=NULL WHERE cancelled_at IS NULL
         AND (app_id=?1 OR id IN (
              SELECT plan.id FROM recurring_workflows AS plan,json_each(plan.steps) AS step
              WHERE step.value->>'app_id'=?1
         )) RETURNING last_job",
    )?;
    let jobs = statement
        .query_map(params![app, now], |row| row.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for job in jobs.into_iter().flatten() {
        stop_occurrence(tx, &job, now)?;
    }
    Ok(())
}

pub(super) struct ScheduleAccess<'a> {
    pub app: &'a str,
    pub id: &'a str,
    pub active_version: Option<&'a str>,
    pub subject: &'a str,
    pub shared: bool,
}

impl ScheduleAccess<'_> {
    pub(super) fn read(&self, db: &Connection) -> Result<RecurringSchedule> {
        db.query_row(
            &format!(
                "SELECT {FIELDS} FROM {JOIN} WHERE series.app_id=?1 AND series.id=?2 AND {VISIBLE}"
            ),
            params![self.app, self.id, self.subject, self.shared],
            RecurringSchedule::from_row,
        )
        .optional()?
        .ok_or(JobError::NotFound)
    }

    pub(super) fn plan(
        &self,
        db: &Connection,
        rule: &RecurringSchedule,
    ) -> Result<WorkflowRequest> {
        let row = db
            .query_row(
                &format!(
                    "SELECT {OCCURRENCE} FROM {JOIN}
                WHERE series.app_id=?1 AND series.id=?2 AND {VISIBLE}
                AND series.cancelled_at IS NULL AND series.next_due IS NOT NULL
                AND (SELECT work_id FROM schedule_receipts WHERE schedule=series.id ORDER BY rowid DESC LIMIT 1) IS ?5
                AND last.id IS ?6"
                ),
                params![self.app, self.id, self.subject, self.shared, rule.revision, rule.last_job],
                Occurrence::from_row,
            )
            .optional()?
            .ok_or(JobError::NotFound)?;
        let steps = if row.personal.is_some() {
            row.steps
        } else {
            vec![WorkflowStep {
                selected_accounts: None,
                target: row.target,
                approval_required: row.approval_required,
                from_previous: Default::default(),
            }]
        };
        Ok(WorkflowRequest::new(
            self.app.into(),
            steps,
            row.subject.map(|subject| WorkflowOwner {
                subject,
                personal: row.personal.unwrap_or(true),
            }),
        ))
    }

    fn require_active(&self, rule: &RecurringSchedule) -> Result<()> {
        if self.active_version != Some(rule.version.as_str()) {
            return Err(JobError::ScheduleConflict(
                "This schedule is pinned to a retired app version. Create a new schedule for the active version.",
            ));
        }
        Ok(())
    }
}

pub(super) fn next_due(db: &Connection, after: Option<i64>) -> Result<Option<i64>> {
    Ok(db.query_row(
        &format!("SELECT min(series.next_due) FROM {JOIN} WHERE {RESUMABLE} AND {READY} AND (?1 IS NULL OR series.next_due>?1)"),
        [after],
        |row| row.get(0),
    )?)
}

pub(super) struct DueTarget<T> {
    pub id: String,
    pub pin: Vec<T>,
    revision: Option<String>,
}

fn revision(db: &Connection, id: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT work_id FROM schedule_receipts WHERE schedule=?1 ORDER BY rowid DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

impl<T> DueTarget<T> {
    pub(super) fn materialize(&self, db: &Connection, now: i64) -> Result<()> {
        if revision(db, &self.id)? == self.revision {
            materialize_due(db, now, Some(&self.id))?;
        }
        Ok(())
    }
}

fn validate_plan(
    request: &WorkflowRequest,
    version: &str,
    now: i64,
) -> Result<std::collections::BTreeMap<String, String>> {
    request.validate()?;
    let mut targets =
        std::collections::BTreeMap::from([(request.app_id.clone(), version.to_owned())]);
    for step in &request.steps {
        let target = &step.target;
        schedule_input(target, now)?;
        if targets
            .insert(target.app_id.clone(), target.version.clone())
            .is_some_and(|prior| prior != target.version)
        {
            return Err(JobError::Invalid("workflow version"));
        }
    }
    Ok(targets)
}

fn due_versions(row: &Row<'_>, now: i64) -> Result<std::collections::BTreeMap<String, String>> {
    let app_id = row.get(1)?;
    let version: String = row.get(2)?;
    let Some(steps) = crate::sqlite::optional_json(row, 3)? else {
        return Ok(std::collections::BTreeMap::from([(app_id, version)]));
    };
    let personal = row.get(5)?;
    let owner = row
        .get::<_, Option<String>>(4)?
        .map(|subject| WorkflowOwner { subject, personal });
    if owner.is_none() && personal {
        return Err(JobError::Invalid("workflow owner"));
    }
    validate_plan(&WorkflowRequest::new(app_id, steps, owner), &version, now)
}

pub(super) fn due_query(db: &Connection) -> rusqlite::Result<rusqlite::Statement<'_>> {
    db.prepare(&format!(
        "SELECT series.id,series.app_id,series.version,plan.steps,series.subject,plan.personal FROM {JOIN}
         WHERE {RESUMABLE} AND {READY} AND series.next_due<=?1
         ORDER BY series.next_due,series.id"
    ))
}

pub(super) fn due_target<T>(
    db: &Connection,
    now: i64,
    mut try_pin: impl FnMut(&str, &str) -> Option<T>,
) -> Result<(Option<DueTarget<T>>, bool)> {
    let mut query = due_query(db)?;
    let mut rows = query.query([now])?;
    let mut due = false;
    let mut invalid = Vec::new();
    let mut selected = None;
    while let Some(row) = rows.next()? {
        let targets = match due_versions(row, now) {
            Err(
                JobError::Invalid(_) | JobError::Sql(rusqlite::Error::FromSqlConversionFailure(..)),
            ) => {
                invalid.push(row.get::<_, String>(0)?);
                continue;
            }
            other => other?,
        };
        due = true;
        if let Some(pin) = targets
            .iter()
            .map(|(app, version)| try_pin(app, version))
            .collect::<Option<Vec<_>>>()
        {
            let id: String = row.get(0)?;
            selected = Some(DueTarget {
                revision: revision(db, &id)?,
                id,
                pin,
            });
            break;
        }
    }
    drop(rows);
    for id in invalid {
        suspend_invalid(db, &id)?;
    }
    Ok((selected, due))
}

fn suspend_invalid(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "UPDATE recurring_schedules SET next_due=NULL WHERE id=?1",
        [id],
    )?;
    eprintln!("runtap: suspended invalid schedule {id}");
    Ok(())
}

const OCCURRENCE: &str = "series.id,series.app_id,series.version,series.tool,series.effect,
    series.input,series.next_due,series.cadence,series.approval_required,series.subject,coalesce(plan.steps,'[]'),plan.personal";

struct Occurrence {
    subject: Option<String>,
    steps: Vec<WorkflowStep>,
    personal: Option<bool>,
    id: String,
    target: Schedule,
    cadence: Cadence,
    approval_required: bool,
}

impl Occurrence {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            target: Schedule {
                app_id: row.get(1)?,
                version: row.get(2)?,
                tool: row.get(3)?,
                effect: Effect::from_row(row, 4)?,
                input: crate::sqlite::json(row, 5)?,
                due_at: row.get(6)?,
            },
            cadence: crate::sqlite::json(row, 7)?,
            approval_required: row.get(8)?,
            subject: row.get(9)?,
            steps: crate::sqlite::json(row, 10)?,
            personal: row.get(11)?,
        })
    }

    fn next_due(&self, now: i64) -> Result<Option<i64>> {
        self.cadence.advance(self.target.due_at, now)
    }

    fn enqueue(
        mut self,
        db: &Connection,
        now: i64,
        run_at: Option<i64>,
        next_due: Option<i64>,
        approved_id: Option<String>,
    ) -> Result<JobSummary> {
        if let Some(run_at) = run_at {
            self.target.due_at = run_at;
        }
        let (job, anchor) = if let Some(personal) = self.personal {
            for step in &mut self.steps {
                step.target.due_at = self.target.due_at;
            }
            let mut request = WorkflowRequest::new(
                self.target.app_id,
                self.steps,
                self.subject
                    .map(|subject| WorkflowOwner { subject, personal }),
            );
            request.approved_id = approved_id;
            let mut workflow = request.insert(db, now)?;
            let anchor = workflow
                .steps
                .last()
                .ok_or(JobError::Invalid("workflow step count"))?
                .id
                .clone();
            (workflow.steps.remove(0), anchor)
        } else {
            let identity = self
                .subject
                .map_or(RunIdentity::App, |subject| RunIdentity::Personal {
                    subject,
                });
            let job = insert_job(
                db,
                &self.target,
                now,
                self.approval_required,
                super::Origin::Direct(&identity, approved_id),
                None,
            )?;
            let anchor = job.id.clone();
            (job, anchor)
        };
        db.execute(
            "UPDATE recurring_schedules SET next_due=?2,last_job=?3 WHERE id=?1",
            params![self.id, next_due, anchor],
        )?;
        Ok(job)
    }
}

pub(super) fn materialize_due(db: &Connection, now: i64, target: Option<&str>) -> Result<()> {
    let next = db
        .query_row(
            &format!(
                "SELECT {OCCURRENCE} FROM {JOIN} WHERE {RESUMABLE} AND {READY} AND series.next_due<=?1
                  AND (?2 IS NULL OR series.id=?2)
                  ORDER BY series.next_due,series.id LIMIT 1"
            ),
            params![now, target],
            |row| Ok((row.get::<_, String>(0)?, Occurrence::from_row(row))),
        )
        .optional()?;
    if let Some((id, occurrence)) = next {
        let result = occurrence
            .map_err(JobError::from)
            .and_then(|due| Ok((due.next_due(now)?, due)));
        match result {
            Ok((next_due, occurrence)) => {
                occurrence.enqueue(db, now, None, next_due, None)?;
            }
            Err(
                JobError::Invalid(_) | JobError::Sql(rusqlite::Error::FromSqlConversionFailure(..)),
            ) => {
                suspend_invalid(db, &id)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
