use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    JobError, JobStore, Result,
    recurring::{JOIN, RESUMABLE},
};

const SAMPLE_SIZE: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum DeploymentKind {
    Build,
    Migration,
    PageUpdate,
}

impl DeploymentKind {
    pub(crate) fn for_review(migrations: usize, continues_schedules: bool) -> Self {
        if migrations > 0 {
            Self::Migration
        } else if continues_schedules {
            Self::PageUpdate
        } else {
            Self::Build
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentImpact {
    pub fingerprint: String,
    pub jobs: AffectedWork,
    pub schedules: AffectedWork,
    pub paused_schedules: u64,
    pub webhooks: AffectedWork,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedWork {
    pub count: u64,
    pub sample: Vec<AffectedTool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedTool {
    pub id: String,
    pub tool: String,
}

impl DeploymentImpact {
    pub(crate) fn has_work(&self) -> bool {
        self.jobs.count > 0
            || self.schedules.count > 0
            || self.paused_schedules > 0
            || self.webhooks.count > 0
    }
}

impl JobStore {
    pub fn deployment_impact(&self, app: &str, version: &str) -> Result<DeploymentImpact> {
        let db = self.connect(false)?;
        read_impact(&db, app, version, Some(DeploymentKind::Build))
    }

    pub(crate) fn check_page_schedules(db: &Connection, app: &str, old: &str) -> Result<()> {
        for_each_pin(db, app, old, |_, _| Ok(()))
    }

    pub(crate) fn recover_page_schedules(&self, app: &str, old: &str, next: &str) -> Result<()> {
        self.write(|tx| move_schedule_pins(tx, app, old, next))
    }

    pub(crate) fn with_deployment_impact<T, E>(
        &self,
        app: &str,
        old: &str,
        next: &str,
        change: DeploymentKind,
        decide: impl FnOnce(DeploymentImpact, DeploymentImpact) -> std::result::Result<T, E>,
    ) -> Result<std::result::Result<T, E>> {
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let affected = read_impact(&tx, app, old, Some(change))?;
        let resumed = read_impact(&tx, app, next, None)?;
        let continues_schedules = change == DeploymentKind::PageUpdate;
        if continues_schedules {
            move_schedule_pins(&tx, app, old, next)?;
        }
        let outcome = decide(affected, resumed);
        if continues_schedules && outcome.is_ok() {
            tx.commit().map_err(|_| JobError::ScheduleConflict(
                "The page changed, but recurring schedules are still pinned to the previous build. Restart Runtap to finish the update. Restore the previous build in Deployments to undo the change.",
            ))?;
        } else {
            drop(tx);
        }
        self.notify();
        Ok(outcome)
    }
}

const PINNED: &str = "((series.app_id=?1 AND series.version=?2) OR EXISTS (
    SELECT 1 FROM json_each(plan.steps) AS step
    WHERE step.value->>'app_id'=?1 AND step.value->>'version'=?2
))";

pub(super) fn schedule_pins(db: &Connection) -> rusqlite::Result<rusqlite::Statement<'_>> {
    db.prepare(&format!(
        "SELECT series.id FROM {JOIN} WHERE {RESUMABLE} AND series.manually_paused=0 AND {PINNED}"
    ))
}

fn for_each_pin(
    db: &Connection,
    app: &str,
    old: &str,
    mut visit: impl FnMut(&str, Vec<i64>) -> Result<()>,
) -> Result<()> {
    let ids = schedule_pins(db)?
        .query_map(params![app, old], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut matches = db.prepare(
        "SELECT step.key FROM recurring_workflows, json_each(steps) AS step
        WHERE recurring_workflows.id=?1 AND step.value->>'app_id'=?2 AND step.value->>'version'=?3",
    )?;
    for id in ids {
        let indexes = matches
            .query_map(params![id, app, old], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        visit(&id, indexes)?;
    }
    Ok(())
}

fn move_schedule_pins(db: &Connection, app: &str, old: &str, next: &str) -> Result<()> {
    let mut anchor = db.prepare(
        "UPDATE recurring_schedules SET version=?4 WHERE id=?1 AND app_id=?2 AND version=?3",
    )?;
    let mut step =
        db.prepare("UPDATE recurring_workflows SET steps=json_replace(steps,?2,?3) WHERE id=?1")?;
    for_each_pin(db, app, old, |id, indexes| {
        anchor.execute(params![id, app, old, next])?;
        for index in indexes {
            step.execute(params![id, format!("$[{index}].version"), next])?;
        }
        Ok(())
    })
}

fn read_impact(
    db: &Connection,
    app: &str,
    version: &str,
    change: Option<DeploymentKind>,
) -> Result<DeploymentImpact> {
    let mut query = db.prepare(&format!(
            "SELECT 'job' AS kind,id,tool FROM scheduled_jobs
             WHERE app_id=?1 AND state IN ('awaiting_approval','pending','claimed','dispatched')
               AND (version=?2 OR (?3 AND EXISTS (
                 SELECT 1 FROM authored_workflow_runs WHERE job=scheduled_jobs.id
               )))
             UNION ALL
             SELECT CASE WHEN series.manually_paused THEN 'paused' ELSE 'schedule' END,series.id,series.tool
             FROM {JOIN} WHERE {RESUMABLE} AND (series.manually_paused=0 OR ?4) AND {PINNED}
             UNION ALL
             SELECT 'webhook',id,tool FROM webhooks
             WHERE app_id=?1 AND version=?2 AND revoked_at IS NULL
             UNION ALL
             SELECT 'webhook',id,name FROM managed_webhooks
             WHERE app=?1 AND version=?2 AND status NOT IN ('stopped','removal_required','removing','remove_failed')
             ORDER BY kind,id",
        ))?;
    let mut rows = query.query(params![
        app,
        version,
        change == Some(DeploymentKind::Migration),
        change.is_some(),
    ])?;
    let mut impact = DeploymentImpact::default();
    let mut hash = Sha256::new();
    for field in ["runtap-deployment-impact-v1", app, version] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    while let Some(row) = rows.next()? {
        let kind = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let id: String = row.get(1)?;
        hash.update(kind.as_bytes());
        hash.update([0]);
        hash.update(id.as_bytes());
        hash.update([0]);
        let work = match kind {
            "paused" => {
                impact.paused_schedules += 1;
                continue;
            }
            "job" => &mut impact.jobs,
            "schedule" => &mut impact.schedules,
            "webhook" => &mut impact.webhooks,
            _ => return Err(JobError::Invalid("deployment impact kind")),
        };
        work.count += 1;
        if work.sample.len() < SAMPLE_SIZE {
            work.sample.push(AffectedTool {
                id,
                tool: row.get(2)?,
            });
        }
    }
    impact.fingerprint = hex::encode(hash.finalize());
    Ok(impact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Effect, Schedule, WebhookRequest};
    use serde_json::json;

    #[test]
    fn page_updates_only_move_live_matching_workflow_pins() {
        use crate::jobs::{
            Cadence, WorkflowOwner, WorkflowRequest, WorkflowStep, recurring::ScheduleAccess,
        };
        let dir = tempfile::tempdir().unwrap();
        let jobs = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        let old = "b".repeat(64);
        let next = "c".repeat(64);
        let owner_version = "a".repeat(64);
        let workflow = |version: &str| {
            let steps = [
                ("dashboard", &owner_version[..]),
                ("notes", version),
                ("notes", version),
            ]
            .into_iter()
            .map(|(app, version)| WorkflowStep {
                selected_accounts: None,
                target: Schedule {
                    app_id: app.into(),
                    version: version.into(),
                    tool: "read".into(),
                    input: json!({"n":i64::MAX,"version":old}),
                    due_at: 120,
                    effect: Effect::Local,
                },
                approval_required: true,
                from_previous: Default::default(),
            })
            .collect();
            jobs.schedule_workflow(
                WorkflowRequest::new(
                    "dashboard".into(),
                    steps,
                    Some(WorkflowOwner {
                        subject: "member".into(),
                        personal: true,
                    }),
                ),
                &owner_version,
                Cadence::Interval { every_seconds: 60 },
                None,
                None,
                0,
            )
            .unwrap()
            .id
        };
        let live = workflow(&old);
        let paused = workflow(&old);
        jobs.set_recurring_paused(
            ScheduleAccess {
                app: "dashboard",
                id: &paused,
                active_version: Some(&owner_version),
                subject: "member",
                shared: false,
            },
            true,
            10,
        )
        .unwrap();
        let cancelled = workflow(&old);
        jobs.cancel_recurring("dashboard", &cancelled, 11).unwrap();
        let stale = workflow(&owner_version);
        jobs.with_deployment_impact("notes", &old, &next, DeploymentKind::PageUpdate, |a, _| {
            assert_eq!(a.schedules.count, 1);
            Ok::<_, ()>(())
        })
        .unwrap()
        .unwrap();
        let db = jobs.connect(false).unwrap();
        for (id, version) in [
            (&live, &next),
            (&stale, &owner_version),
            (&paused, &old),
            (&cancelled, &old),
        ] {
            let steps: Vec<WorkflowStep> = db
                .query_row(
                    "SELECT steps FROM recurring_workflows WHERE id=?1",
                    [id],
                    |row| crate::sqlite::json(row, 0),
                )
                .unwrap();
            assert_eq!(steps[0].target.version, owner_version);
            for step in &steps[1..] {
                assert_eq!(&step.target.version, version);
                assert_eq!(step.target.input, json!({"n":i64::MAX,"version":old}));
                assert!(step.approval_required);
            }
        }
        db.execute(
            r#"UPDATE recurring_workflows SET steps='["broken"]' WHERE id=?1"#,
            [&live],
        )
        .unwrap();
        assert!(jobs.recover_page_schedules("notes", &next, &old).is_err());
        assert!(JobStore::check_page_schedules(&db, "notes", &next).is_err());
    }

    #[test]
    fn impact_hashes_every_live_id_without_exposing_provider_input() {
        let dir = tempfile::tempdir().unwrap();
        let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        let version = "a".repeat(64);
        let target = Schedule {
            app_id: "notes".into(),
            version: version.clone(),
            tool: "write".into(),
            input: json!({"private":"not in preview"}),
            due_at: 300,
            effect: Effect::Local,
        };
        let first = store.deployment_impact("notes", &version).unwrap();
        let rule = store.create_recurring(target.clone(), 60, true, 0).unwrap();
        let webhook = store
            .create_webhook(
                WebhookRequest {
                    app_id: "notes".into(),
                    version: version.clone(),
                    tool: "write".into(),
                    effect: Effect::Local,
                },
                0,
            )
            .unwrap();
        let ids = (0..13)
            .map(|_| store.schedule_waiting(target.clone(), 0).unwrap().id)
            .collect::<Vec<_>>();
        let impact = store.deployment_impact("notes", &version).unwrap();
        assert_eq!(impact.jobs.count, 13);
        assert_eq!(impact.jobs.sample.len(), 12);
        assert_eq!(impact.schedules.sample[0].id, rule.id);
        assert_eq!(impact.webhooks.sample[0].id, webhook.webhook.id);
        assert!(!serde_json::to_string(&impact).unwrap().contains("private"));
        assert_ne!(impact.fingerprint, first.fingerprint);
        let outside_sample = ids.iter().max().unwrap();
        store.cancel(outside_sample, 100).unwrap();
        let changed = store.deployment_impact("notes", &version).unwrap();
        assert_eq!(changed.jobs.count, 12);
        assert_eq!(changed.jobs.sample, impact.jobs.sample);
        assert_ne!(changed.fingerprint, impact.fingerprint);
    }
}
