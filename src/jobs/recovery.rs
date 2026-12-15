use rusqlite::{Connection, Statement, params};
use serde::Serialize;

use super::{Claim, JobError, JobStore, Result};
use crate::apps::runtime::AppRuntime;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Recovered {
    pub queued: usize,
    pub uncertain: usize,
}

struct QueueRecovery<'db> {
    registration: Statement<'db>,
    removal: Statement<'db>,
    cancel: Statement<'db>,
    authored: Statement<'db>,
    requeue: Statement<'db>,
    external: Statement<'db>,
}

impl<'db> QueueRecovery<'db> {
    fn prepare(db: &'db Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            registration: db.prepare(
                "UPDATE managed_webhooks SET status='register_failed' WHERE status='registering'",
            )?,
            removal: db.prepare(
                "UPDATE managed_webhooks SET status='remove_failed' WHERE status='removing'",
            )?,
            cancel: db.prepare(
                "UPDATE scheduled_jobs SET state='cancelled', finished_at=?1, generation=generation+1
                 WHERE state='claimed' AND dispatched_at IS NULL AND id IN (
                     SELECT job FROM authored_workflow_runs WHERE stopped=1 AND dispatch IS NULL)",
            )?,
            authored: db.prepare(
                "UPDATE scheduled_jobs SET state='uncertain', finished_at=?1, generation=generation+1
                 WHERE state='dispatched' AND id IN (
                     SELECT job FROM authored_workflow_runs WHERE dispatch='external' OR dispatch GLOB 'keyed:*')",
            )?,
            requeue: db.prepare(
                "UPDATE scheduled_jobs SET state='pending', claimed_at=NULL, generation=generation+1,
                     dispatched_at=CASE WHEN EXISTS (SELECT 1 FROM authored_workflow_runs
                         WHERE job=scheduled_jobs.id AND dispatch IS NULL) THEN NULL ELSE dispatched_at END
                 WHERE state='claimed' OR (state='dispatched' AND effect='local')",
            )?,
            external: db.prepare(
                "UPDATE scheduled_jobs SET state='uncertain', finished_at=?1, generation=generation+1
                 WHERE state='dispatched' AND effect='external'",
            )?,
        })
    }
}

struct Revocation<'db> {
    schedules: Statement<'db>,
    jobs: Statement<'db>,
    running: Statement<'db>,
    hooks: Statement<'db>,
}

impl<'db> Revocation<'db> {
    fn prepare(db: &'db Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            schedules: db.prepare(
                "UPDATE recurring_schedules SET cancelled_at=?2,next_due=NULL
                 WHERE cancelled_at IS NULL AND subject IN (SELECT value FROM json_each(?1))",
            )?,
            jobs: db.prepare(
                "UPDATE scheduled_jobs SET state='cancelled',finished_at=?2,generation=generation+1
                 WHERE finished_at IS NULL AND dispatched_at IS NULL AND state<>'dispatched'
                   AND (subject IN (SELECT value FROM json_each(?1))
                     OR workflow IN (SELECT w.id FROM workflows AS w
                        WHERE w.subject IN (SELECT value FROM json_each(?1))))",
            )?,
            running: db.prepare(
                "UPDATE authored_workflow_runs SET stopped=1
                 WHERE (dispatch IS NULL OR dispatch GLOB 'keyed:*') AND job IN (
                     SELECT id FROM scheduled_jobs WHERE state='dispatched'
                     AND subject IN (SELECT value FROM json_each(?1)))",
            )?,
            hooks: db.prepare(
                "UPDATE managed_webhooks SET status='removal_required'
                 WHERE status NOT IN ('stopped','removal_required')
                   AND (subject IN (SELECT value FROM json_each(?1))
                     OR account IN (SELECT value FROM json_each(?2)))",
            )?,
        })
    }
}

pub(super) fn open_queue_additions(db: &Connection, schema: &str) -> rusqlite::Result<()> {
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {schema}.provider_failures (
            job TEXT PRIMARY KEY REFERENCES scheduled_jobs(id) ON DELETE CASCADE,
            status INTEGER NOT NULL CHECK(status BETWEEN 400 AND 599)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS {schema}.schedule_receipts (
            work_id TEXT PRIMARY KEY NOT NULL,
            schedule TEXT NOT NULL REFERENCES recurring_schedules(id),
            name TEXT,
            next_due INTEGER,
            previous_job TEXT REFERENCES scheduled_jobs(id)
        ) STRICT;
        CREATE INDEX IF NOT EXISTS {schema}.schedule_receipts_by_schedule ON schedule_receipts(schedule);"
    ))
}

impl JobStore {
    pub(crate) fn check_queue(db: &Connection) -> Result<()> {
        db.execute_batch("ATTACH 'file::memory:?mode=memory' AS startup")?;
        open_queue_additions(db, "startup")?;
        Revocation::prepare(db)?;
        QueueRecovery::prepare(db)?;
        db.prepare(&format!(
            "SELECT {} FROM scheduled_jobs LIMIT 1",
            super::FIELDS
        ))?
        .exists([])?;
        super::impact::schedule_pins(db)?;
        super::recurring::due_query(db)?;
        Ok(())
    }

    /// Recover only after obtaining exclusive daemon ownership.
    pub fn recover(&self, now: i64) -> Result<Recovered> {
        self.write(|tx| {
            let mut recovery = QueueRecovery::prepare(tx)?;
            recovery.registration.execute([])?;
            recovery.removal.execute([])?;
            recovery.cancel.execute([now])?;
            let uncertain_authored = recovery.authored.execute([now])?;
            let queued = recovery.requeue.execute([])?;
            let uncertain = recovery.external.execute([now])?;
            Ok(Recovered {
                queued,
                uncertain: uncertain + uncertain_authored,
            })
        })
    }

    pub(crate) async fn recover_restored(
        &self,
        runtime: Option<&AppRuntime>,
        now: i64,
    ) -> Result<()> {
        self.recover(now)?;
        let db = self.connect(false)?;
        let interrupted = db
            .prepare(
                "SELECT id,generation FROM scheduled_jobs
             WHERE state='pending' AND effect='local' AND dispatched_at IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM authored_workflow_runs WHERE job=scheduled_jobs.id)",
            )?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, generation) in interrupted {
            let runtime = runtime.ok_or(JobError::ExecutorStopped)?;
            let claim = Claim {
                job: self.get_from(&db, &id)?,
                generation,
            };
            let receipt = runtime
                .job_receipt(&claim.job, id.clone())
                .await
                .map_err(|error| {
                    std::io::Error::other(format!(
                        "Cannot verify the receipt for interrupted job {id}: {error}"
                    ))
                })?;
            self.reconcile_interrupted(&claim, receipt.as_ref(), runtime, now)?;
        }
        Ok(())
    }

    pub(super) fn reconcile_interrupted(
        &self,
        claim: &Claim,
        receipt: Option<&crate::apps::events::ToolOutput>,
        runtime: &AppRuntime,
        now: i64,
    ) -> Result<()> {
        let job = &claim.job.summary;
        if let Some(output) = receipt {
            self.transition(
                "UPDATE scheduled_jobs SET state='dispatched'
                 WHERE id=?1 AND generation=?2 AND state IN ('pending','claimed','dispatched')
                   AND effect='local' AND dispatched_at IS NOT NULL",
                params![job.id, claim.generation],
            )?;
            self.complete_with_sources(claim, &output.value, &output.sources, now, Some(runtime))?;
            runtime.release_receipt(job, &job.id);
            return Ok(());
        }
        self.write(|tx| {
            let stopped: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM recurring_schedules
                    WHERE app_id=?1 AND last_job=?2 AND cancelled_at IS NOT NULL)
                OR EXISTS(SELECT 1 FROM workflows w JOIN scheduled_jobs j ON j.workflow=w.id
                    WHERE j.id=?2 AND w.cancelled_at IS NOT NULL)",
                params![job.app_id, job.id], |row| row.get(0),
            )?;
            if tx.execute(
                "UPDATE scheduled_jobs SET dispatched_at=NULL, claimed_at=NULL, generation=generation+1,
                    state=CASE WHEN ?3 THEN 'cancelled' ELSE 'pending' END,
                    finished_at=CASE WHEN ?3 THEN ?4 END
                 WHERE id=?1 AND generation=?2 AND state IN ('pending','claimed')
                   AND effect='local' AND dispatched_at IS NOT NULL",
                params![job.id, claim.generation, stopped, now],
            )? != 1 {
                return Err(JobError::Conflict);
            }
            Ok(())
        })
    }

    pub(crate) fn stop_revoked_work(
        &self,
        revoked: Option<crate::access::users::Revocations>,
        now: i64,
    ) -> Result<()> {
        let Some(ids) = revoked else { return Ok(()) };
        self.write(|tx| {
            let mut work = Revocation::prepare(tx)?;
            work.schedules.execute(params![ids.subjects, now])?;
            work.jobs.execute(params![ids.subjects, now])?;
            work.running.execute([&ids.subjects])?;
            work.hooks.execute(params![ids.subjects, ids.accounts])?;
            Ok(())
        })
        .inspect(|_| self.notify())
    }
}
