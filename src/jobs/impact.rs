use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    JobError, JobStore, Result,
    recurring::{JOIN, RESUMABLE},
};

const SAMPLE_SIZE: usize = 12;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentImpact {
    pub fingerprint: String,
    pub jobs: AffectedWork,
    pub schedules: AffectedWork,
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
        self.jobs.count > 0 || self.schedules.count > 0 || self.webhooks.count > 0
    }
}

impl JobStore {
    pub fn deployment_impact(&self, app: &str, version: &str) -> Result<DeploymentImpact> {
        let db = self.connect(false)?;
        read_impact(&db, app, version)
    }

    pub(crate) fn with_deployment_impact<T>(
        &self,
        app: &str,
        old: &str,
        next: &str,
        decide: impl FnOnce(DeploymentImpact, DeploymentImpact) -> T,
    ) -> Result<T> {
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = read_impact(&tx, app, old)?;
        let resumed = read_impact(&tx, app, next)?;
        let outcome = decide(old, resumed);
        drop(tx);
        self.notify();
        Ok(outcome)
    }
}

fn read_impact(db: &Connection, app: &str, version: &str) -> Result<DeploymentImpact> {
    let mut query = db.prepare(&format!(
            "SELECT 'job' AS kind,id,tool FROM scheduled_jobs
             WHERE app_id=?1 AND version=?2 AND state IN ('awaiting_approval','pending','claimed','dispatched')
             UNION ALL
             SELECT 'schedule',series.id,series.tool FROM {JOIN}
             WHERE {RESUMABLE} AND ((series.app_id=?1 AND series.version=?2) OR EXISTS (
                 SELECT 1 FROM json_each(plan.steps) AS step
                 WHERE step.value->>'app_id'=?1 AND step.value->>'version'=?2
             ))
             UNION ALL
             SELECT 'webhook',id,tool FROM webhooks
             WHERE app_id=?1 AND version=?2 AND revoked_at IS NULL
             UNION ALL
             SELECT 'webhook',id,name FROM managed_webhooks
             WHERE app=?1 AND version=?2 AND status NOT IN ('stopped','removal_required','removing','remove_failed')
             ORDER BY kind,id",
        ))?;
    let mut rows = query.query(params![app, version])?;
    let mut impact = DeploymentImpact::default();
    let mut hash = Sha256::new();
    for field in ["runtap-deployment-impact-v1", app, version] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    while let Some(row) = rows.next()? {
        let kind = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let id: String = row.get(1)?;
        let work = match kind {
            "job" => &mut impact.jobs,
            "schedule" => &mut impact.schedules,
            "webhook" => &mut impact.webhooks,
            _ => return Err(JobError::Invalid("deployment impact kind")),
        };
        hash.update(kind.as_bytes());
        hash.update([0]);
        hash.update(id.as_bytes());
        hash.update([0]);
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
