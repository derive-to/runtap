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

impl JobStore {
    pub(crate) fn check_queue(db: &Connection) -> Result<()> {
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
                "SELECT id, generation,
                EXISTS(SELECT 1 FROM recurring_schedules
                    WHERE app_id=j.app_id AND last_job=j.id AND cancelled_at IS NOT NULL)
                OR EXISTS(SELECT 1 FROM workflows WHERE id=j.workflow AND cancelled_at IS NOT NULL)
             FROM scheduled_jobs AS j
             WHERE state='pending' AND effect='local' AND dispatched_at IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM authored_workflow_runs WHERE job=j.id)",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, generation, stopped) in interrupted {
            let runtime = runtime.ok_or(JobError::ExecutorStopped)?;
            let job = self.get_from(&db, &id)?;
            let receipt = runtime
                .authored_receipt(&job, id.clone())
                .await
                .map_err(|error| {
                    std::io::Error::other(format!(
                        "Cannot verify the receipt for interrupted job {id}: {error}"
                    ))
                })?;
            if let Some(output) = receipt {
                self.transition(
                    "UPDATE scheduled_jobs SET state='dispatched'
                     WHERE id=?1 AND generation=?2 AND state='pending'",
                    params![id, generation],
                )?;
                let claim = Claim { job, generation };
                self.complete_with_sources(
                    &claim,
                    &output.value,
                    &output.sources,
                    now,
                    Some(runtime),
                )?;
                runtime.release_receipt(&claim.job.summary, &id);
            } else {
                self.transition(
                    "UPDATE scheduled_jobs SET dispatched_at=NULL,
                        state=CASE WHEN ?3 THEN 'cancelled' ELSE 'pending' END,
                        finished_at=CASE WHEN ?3 THEN ?4 END
                     WHERE id=?1 AND generation=?2 AND state='pending'",
                    params![id, generation, stopped, now],
                )?;
            }
        }
        Ok(())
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
