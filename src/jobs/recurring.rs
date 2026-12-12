use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;

use super::{
    Cadence, Effect, Failure, JobError, JobStore, JobSummary, Result, RunIdentity, RunMode,
    Schedule, State, insert_job, random_id, schedule_input,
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
        declaration TEXT,
        automatic INTEGER NOT NULL CHECK(automatic=0 OR (automatic=1 AND subject IS NOT NULL AND declaration IS NOT NULL)),
        manually_paused INTEGER NOT NULL DEFAULT 0 CHECK(manually_paused IN (0,1)),
        approval_required INTEGER NOT NULL CHECK(approval_required IN (0,1)),
        next_due INTEGER,
        created_at INTEGER NOT NULL,
        cancelled_at INTEGER,
        last_job TEXT REFERENCES scheduled_jobs(id)
    ) STRICT;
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

pub(super) const JOIN: &str =
    "recurring_schedules AS series LEFT JOIN scheduled_jobs AS last ON last.id=series.last_job";
const VISIBLE: &str = "(?3 IS NULL OR coalesce(
    series.subject=?3, ?4))";
pub(super) const RESUMABLE: &str =
    "series.cancelled_at IS NULL AND series.manually_paused=0 AND series.next_due IS NOT NULL
     AND (last.id IS NULL OR (last.state<>'uncertain'
         AND coalesce(last.failure,'') NOT IN ('access_denied','invalid_input')))";
const READY: &str = "(last.id IS NULL OR last.state IN ('completed','cancelled','failed'))";
const FIELDS: &str = "series.id,series.app_id,series.version,series.tool,series.cadence,
    series.approval_required,series.next_due,series.created_at,series.cancelled_at,series.last_job,
    last.state,last.failure,series.subject IS NOT NULL,series.manually_paused";

#[derive(Debug, Serialize)]
pub struct RecurringSchedule {
    pub id: String,
    pub app_id: String,
    pub version: String,
    pub tool: String,
    #[serde(flatten)]
    pub cadence: Cadence,
    pub approval_required: bool,
    pub next_due: Option<i64>,
    pub created_at: i64,
    pub cancelled_at: Option<i64>,
    pub last_job: Option<String>,
    pub last_state: Option<State>,
    pub last_failure: Option<Failure>,
    pub run_as: RunMode,
    pub paused: bool,
    pub manually_paused: bool,
    pub suspended: bool,
}

impl RecurringSchedule {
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
        let suspended = cancelled_at.is_none()
            && (next_due.is_none()
                || last_state == Some(State::Uncertain)
                || matches!(
                    last_failure,
                    Some(Failure::AccessDenied | Failure::InvalidInput)
                ));
        let paused = cancelled_at.is_none() && (manually_paused || suspended);
        Ok(Self {
            id: row.get(0)?,
            app_id: row.get(1)?,
            version: row.get(2)?,
            tool: row.get(3)?,
            cadence: crate::sqlite::json(row, 4)?,
            approval_required: row.get(5)?,
            next_due: if paused { None } else { next_due },
            created_at: row.get(7)?,
            cancelled_at,
            last_job: row.get(9)?,
            last_state,
            last_failure,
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

impl JobStore {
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
        )
    }

    pub(super) fn create_recurring_as(
        &self,
        target: Schedule,
        cadence: Cadence,
        approval_required: bool,
        now: i64,
        identity: RunIdentity,
    ) -> Result<RecurringSchedule> {
        self.add_recurring(target, cadence, approval_required, now, identity, None)
    }

    pub(super) fn add_recurring(
        &self,
        mut target: Schedule,
        mut cadence: Cadence,
        approval_required: bool,
        now: i64,
        identity: RunIdentity,
        declaration: Option<super::declared::Registration<'_>>,
    ) -> Result<RecurringSchedule> {
        if !matches!(identity, RunIdentity::App | RunIdentity::Personal { .. }) {
            return Err(JobError::Invalid("recurrence identity"));
        }
        target.due_at = cadence.initial_due(target.due_at, now)?;
        let input = schedule_input(&target, now)?;
        let id = random_id::<16>()?;
        self.write(|tx| {
            if let Some(declaration) = declaration {
                super::declared::reserve(tx, &target, declaration.name, identity.subject(), now)?;
            }
            tx.execute(
                "INSERT INTO recurring_schedules
             (id,app_id,version,tool,effect,input,cadence,approval_required,next_due,created_at,subject,declaration,automatic)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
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
                    now, identity.subject(), declaration.map(|d| d.name), declaration.is_some_and(|d| d.automatic),
                ],
            )?;
            let created = tx.query_row(
                &format!("SELECT {FIELDS} FROM {JOIN} WHERE series.id=?1"),
                [&id],
                RecurringSchedule::from_row,
            )?;
            Ok(created)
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
        let (subject, shared) =
            viewer.map_or((None, true), |(subject, shared)| (Some(subject), shared));
        let db = self.connect(false)?;
        let mut rows = db.prepare(&format!(
            "SELECT {FIELDS} FROM recurring_schedules AS series
             LEFT JOIN scheduled_jobs AS last ON last.id=series.last_job
             WHERE series.app_id=?1 AND (?2 IS NULL OR coalesce(
                series.subject=?2, ?3
             )) ORDER BY series.cancelled_at IS NOT NULL,series.created_at DESC,series.id LIMIT ?4"
        ))?;
        Ok(rows
            .query_map(
                params![app, subject, shared, limit.min(100)],
                RecurringSchedule::from_row,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn active_declarations(
        &self,
        app: &str,
        subject: &str,
        version: &str,
    ) -> Result<std::collections::BTreeMap<String, RecurringSchedule>> {
        let db = self.connect(false)?;
        let mut rows=db.prepare(&format!("SELECT {FIELDS},series.declaration FROM {JOIN}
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
            occurrence.enqueue(tx, now, Some(now), next_due)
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
                tx.execute(super::CANCEL_JOB, params![last_job, now])?;
            }
            Ok(())
        })
        .inspect(|_| self.notify())
    }
}

pub(super) struct ScheduleAccess<'a> {
    pub app: &'a str,
    pub id: &'a str,
    pub active_version: Option<&'a str>,
    pub subject: &'a str,
    pub shared: bool,
}

impl ScheduleAccess<'_> {
    fn read(&self, db: &Connection) -> Result<RecurringSchedule> {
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
    pub pin: T,
}

pub(super) fn due_target<T>(
    db: &Connection,
    now: i64,
    mut try_pin: impl FnMut(&str, &str) -> Option<T>,
) -> Result<(Option<DueTarget<T>>, bool)> {
    let mut query = db.prepare(&format!(
        "SELECT series.id,series.app_id,series.version FROM {JOIN}
         WHERE {RESUMABLE} AND {READY} AND series.next_due<=?1
         ORDER BY series.next_due,series.id"
    ))?;
    let mut rows = query.query([now])?;
    let mut due = false;
    while let Some(row) = rows.next()? {
        due = true;
        let app = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        let version = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
        if let Some(pin) = try_pin(app, version) {
            return Ok((
                Some(DueTarget {
                    id: row.get(0)?,
                    pin,
                }),
                true,
            ));
        }
    }
    Ok((None, due))
}

const OCCURRENCE: &str = "series.id,series.app_id,series.version,series.tool,series.effect,
    series.input,series.next_due,series.cadence,series.approval_required,series.subject";

struct Occurrence {
    identity: RunIdentity,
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
            identity: row
                .get::<_, Option<String>>(9)?
                .map_or(RunIdentity::App, |subject| RunIdentity::Personal {
                    subject,
                }),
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
    ) -> Result<JobSummary> {
        if let Some(run_at) = run_at {
            self.target.due_at = run_at;
        }
        let job = insert_job(
            db,
            &self.target,
            now,
            self.approval_required,
            super::Origin::Direct(&self.identity),
        )?;
        db.execute(
            "UPDATE recurring_schedules SET next_due=?2,last_job=?3 WHERE id=?1",
            params![self.id, next_due, job.id],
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
                occurrence.enqueue(db, now, None, next_due)?;
            }
            Err(
                JobError::Invalid(_) | JobError::Sql(rusqlite::Error::FromSqlConversionFailure(..)),
            ) => {
                db.execute(
                    "UPDATE recurring_schedules SET next_due=NULL WHERE id=?1",
                    [&id],
                )?;
                eprintln!("runtap: suspended invalid schedule {id}");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
