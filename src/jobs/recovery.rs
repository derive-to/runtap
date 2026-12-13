use rusqlite::{Connection, Statement, params};
use serde::Serialize;

use super::{JobStore, Result};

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
