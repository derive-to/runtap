use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::access::{AccountError, Accounts, AgentPermission, AuthorizedAgent, Principal};

use super::{Job, JobError, JobStore, JobSummary, Result, SUMMARY_FIELDS};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum RunIdentity {
    #[default]
    App,
    Personal {
        subject: String,
    },
    Agent {
        subject: String,
        grant: String,
    },
    Workflow {
        subject: String,
        personal: bool,
        apps: Vec<String>,
        selected_by_app: super::WorkflowSelections,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    #[default]
    App,
    Personal,
    Agent,
}

impl RunIdentity {
    pub fn personal(actor: &Principal) -> Self {
        Self::Personal {
            subject: actor.subject().to_owned(),
        }
    }

    pub fn agent(actor: &AuthorizedAgent) -> Self {
        Self::Agent {
            subject: actor.principal().subject().to_owned(),
            grant: actor.grant_id().to_owned(),
        }
    }

    pub fn mode(&self) -> RunMode {
        match self {
            Self::App
            | Self::Workflow {
                personal: false, ..
            } => RunMode::App,
            Self::Personal { .. } | Self::Workflow { personal: true, .. } => RunMode::Personal,
            Self::Agent { .. } => RunMode::Agent,
        }
    }

    pub(super) fn subject(&self) -> Option<&str> {
        match self {
            Self::App => None,
            Self::Personal { subject }
            | Self::Agent { subject, .. }
            | Self::Workflow { subject, .. } => Some(subject),
        }
    }

    pub(super) fn visible_to(
        &self,
        accounts: &Accounts,
        actor: &Principal,
        shared: bool,
    ) -> Result<bool> {
        match self {
            Self::App => Ok(shared),
            Self::Workflow {
                subject,
                personal,
                apps,
                ..
            } if subject == actor.subject() => {
                Ok(accounts.can_run_workflow(apps, actor, !personal)?)
            }
            Self::Workflow { .. } => Ok(false),
            other => Ok(other.subject() == Some(actor.subject())),
        }
    }

    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let scope = row.as_ref().column_index("authored_scope")?;
        if let Some(identity) = crate::sqlite::optional_json(row, scope)? {
            return Ok(identity);
        }
        Ok(match row.get("subject")? {
            None => Self::App,
            Some(subject) => match row.get("grant_id")? {
                Some(grant) => Self::Agent { subject, grant },
                None => Self::Personal { subject },
            },
        })
    }

    pub(super) fn workflow(db: &Connection, id: &str) -> Result<Self> {
        let owner: Option<(String, bool)> = db
            .query_row(
                "SELECT subject,personal FROM workflows WHERE id=?1 AND subject IS NOT NULL",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((subject, personal)) = owner else {
            return Ok(Self::App);
        };
        let mut targets = db.prepare(
            "SELECT app_id,NULL FROM workflows WHERE id=?1 UNION ALL
             SELECT app_id,selected_accounts FROM scheduled_jobs WHERE workflow=?1 ORDER BY app_id",
        )?;
        let mut rows = targets.query([id])?;
        let mut apps = Vec::new();
        let mut selected_by_app = super::WorkflowSelections::new();
        while let Some(row) = rows.next()? {
            let app: String = row.get(0)?;
            if apps.last() != Some(&app) {
                apps.push(app.clone());
            }
            if let Some(pins) = crate::sqlite::optional_json::<super::ApprovalBindings>(row, 1)? {
                selected_by_app.entry(app).or_default().extend(pins);
            }
        }
        Ok(Self::Workflow {
            subject,
            personal,
            apps,
            selected_by_app,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct MemberWork {
    schedules: u32,
    queued: u32,
    in_flight: u32,
    subscriptions: u32,
}

impl JobStore {
    pub(crate) fn member_work(&self, subject: &str, accounts: &str) -> Result<MemberWork> {
        Ok(self.connect(false)?.query_row(
            "SELECT (SELECT count(*) FROM recurring_schedules WHERE subject=?1 AND cancelled_at IS NULL),
                    count(*) FILTER(WHERE dispatched_at IS NULL),
                    count(*) FILTER(WHERE dispatched_at IS NOT NULL),
                    (SELECT count(*) FROM managed_webhooks WHERE status NOT IN ('stopped','removal_required')
                       AND (subject=?1 OR account IN (SELECT value FROM json_each(?2))))
             FROM scheduled_jobs
             WHERE finished_at IS NULL
               AND (subject=?1 OR workflow IN (SELECT id FROM workflows WHERE subject=?1))",
            [subject,accounts],
            |row| Ok(MemberWork {
                schedules: row.get(0)?,
                queued: row.get(1)?,
                in_flight: row.get(2)?,
                subscriptions: row.get(3)?,
            }),
        )?)
    }

    pub(crate) fn stop_revoked_work(
        &self,
        revoked: Option<crate::access::users::Revocations>,
        now: i64,
    ) -> Result<()> {
        let Some(ids) = revoked else { return Ok(()) };
        self.write(|tx| {
            tx.execute(
                "UPDATE recurring_schedules SET cancelled_at=?2,next_due=NULL
                 WHERE cancelled_at IS NULL AND subject IN (SELECT value FROM json_each(?1))",
                params![ids.subjects, now],
            )?;
            tx.execute(
                "UPDATE scheduled_jobs SET state='cancelled',finished_at=?2,generation=generation+1
                 WHERE finished_at IS NULL AND dispatched_at IS NULL AND state<>'dispatched'
                   AND (subject IN (SELECT value FROM json_each(?1))
                     OR workflow IN (SELECT id FROM workflows WHERE subject IN (SELECT value FROM json_each(?1))))",
                params![ids.subjects,now],
            )?;
            tx.execute(
                "UPDATE managed_webhooks SET status='removal_required'
                 WHERE status NOT IN ('stopped','removal_required')
                   AND (subject IN (SELECT value FROM json_each(?1))
                     OR account IN (SELECT value FROM json_each(?2)))",
                params![ids.subjects,ids.accounts],
            )?;
            Ok(())
        }).inspect(|_|self.notify())
    }

    pub(crate) fn get_for_agent(
        &self,
        id: &str,
        actor: &AuthorizedAgent,
        accounts: &Accounts,
        authorize_tool: impl FnOnce(&JobSummary) -> std::result::Result<(), AccountError>,
    ) -> Result<Job> {
        match accounts.require_agent_permission(actor, AgentPermission::ReadRun) {
            Ok(_) => {}
            Err(AccountError::Forbidden) => return Err(JobError::NotFound),
            Err(error) => return Err(error.into()),
        }
        let job = self.get(id)?;
        if job.identity != RunIdentity::agent(actor)
            || !accounts.agent_can_read_sources(actor, &job.summary.app_id, &job.sources)?
        {
            return Err(JobError::NotFound);
        }
        match authorize_tool(&job.summary) {
            Ok(()) => Ok(job),
            Err(AccountError::Forbidden) => Err(JobError::NotFound),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn pending_reviews(
        &self,
        actor: &Principal,
        accounts: &Accounts,
    ) -> Result<Vec<serde_json::Value>> {
        let db = self.connect(false)?;
        let mut query = db.prepare(
            "SELECT id,app_id,tool,subject,grant_id,workflow,stored_id,current_step,authored_scope FROM job_reviews
             WHERE coalesce(subject, (SELECT subject FROM workflows WHERE id=job_reviews.workflow), ?1)=?1
             ORDER BY created_at,id",
        )?;
        let mut rows = query.query([actor.subject()])?;
        let mut reviews = Vec::new();
        let mut access = None;
        while let Some(row) = rows.next()? {
            let app: String = row.get(1)?;
            let visible = match &access {
                Some(visible) => visible,
                None => access.insert(
                    accounts
                        .app_access(actor, None)?
                        .into_iter()
                        .map(|item| (item.id, item.editable))
                        .collect::<std::collections::BTreeMap<_, _>>(),
                ),
            };
            let Some(&edit) = visible.get(&app) else {
                continue;
            };
            let identity = match row.get::<_, Option<String>>(5)? {
                Some(workflow) => RunIdentity::workflow(&db, &workflow)?,
                None => RunIdentity::from_row(row)?,
            };
            if identity.visible_to(accounts, actor, edit)? {
                let mut review = serde_json::json!({"id": row.get::<_,String>(0)?, "app":app, "tool":row.get::<_,String>(2)?});
                if let Some(step) = row.get::<_, Option<String>>(7)? {
                    review["workflow"] =
                        serde_json::json!({"id":row.get::<_,String>(6)?, "step":step});
                }
                reviews.push(review);
                if reviews.len() == 100 {
                    break;
                }
            }
        }
        Ok(reviews)
    }

    pub(super) fn visible_jobs(
        &self,
        app: &str,
        actor: &Principal,
        accounts: &Accounts,
        shared: bool,
    ) -> Result<Vec<JobSummary>> {
        let db = self.connect(false)?;
        let mut rows = db.prepare(&format!(
            "SELECT {SUMMARY_FIELDS},
                    workflow
             FROM scheduled_jobs WHERE app_id=?1
               AND NOT EXISTS (SELECT 1 FROM authored_workflow_runs WHERE job=scheduled_jobs.id)
               AND coalesce(
                 subject=?2,
                 (SELECT subject=?2 FROM workflows WHERE id=scheduled_jobs.workflow), ?3
             ) ORDER BY created_at DESC,id"
        ))?;
        let mut visible = Vec::new();
        for candidate in rows.query_map(params![app, actor.subject(), shared], |row| {
            Ok((
                JobSummary::from_row(row)?,
                row.get::<_, Option<String>>("workflow")?,
            ))
        })? {
            let (summary, workflow) = candidate?;
            if let Some(workflow) = workflow
                && !RunIdentity::workflow(&db, &workflow)?.visible_to(accounts, actor, shared)?
            {
                continue;
            }
            visible.push(summary);
            if visible.len() == 100 {
                break;
            }
        }
        Ok(visible)
    }
}

#[test]
fn revocation_sweep_is_atomic_and_preserves_possible_dispatches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jobs.sqlite");
    let store = JobStore::open(&path).unwrap();
    let db = store.connect(false).unwrap();
    db.execute_batch(
        "INSERT INTO workflows VALUES('plan','doc',0,NULL,'old',1);
         INSERT INTO scheduled_jobs
           (id,app_id,version,tool,effect,due_at,created_at,state,input,subject,workflow,ordinal,dispatched_at) VALUES
           ('outbound','post','v','send','external',0,0,'dispatched','{}','old',NULL,NULL,1),
           ('claimed','doc','v','add','local',0,0,'claimed','{}','old',NULL,NULL,NULL),
           ('step','doc','v','read','local',0,0,'pending','{}',NULL,'plan',0,NULL),
           ('later','post','v','send','external',0,0,'awaiting_approval','{}',NULL,'plan',1,NULL),
           ('independent','doc','v','read','local',0,0,'pending','{}',NULL,NULL,NULL,NULL),
           ('other','doc','v','read','local',0,0,'pending','{}','other',NULL,NULL,NULL);
         INSERT INTO managed_webhooks VALUES
           ('on-app','doc','v','add','a','','shared','k','callback',X'','active',1),
           ('on-user','doc','v','add','a','old','personal','k','callback',X'','active',1),
           ('keep','doc','v','add','a','other','unrelated','k','callback',X'','active',1);
         CREATE TRIGGER interrupted BEFORE UPDATE ON managed_webhooks BEGIN SELECT RAISE(FAIL,'interrupted'); END;"
    ).unwrap();
    let revoked = || {
        Some(crate::access::users::Revocations {
            subjects: r#"["old"]"#.into(),
            accounts: r#"["shared"]"#.into(),
        })
    };
    let count = |state: &str| {
        db.query_row(
            "SELECT count(*) FROM scheduled_jobs WHERE state=?1",
            [state],
            |row| row.get::<_, u32>(0),
        )
        .unwrap()
    };
    let work = store.member_work("old", r#"["shared"]"#).unwrap();
    assert_eq!((work.queued, work.in_flight, work.subscriptions), (3, 1, 2));
    assert!(store.stop_revoked_work(revoked(), 4).is_err());
    assert_eq!(count("cancelled"), 0);
    db.execute_batch("DROP TRIGGER interrupted").unwrap();
    let reopened = JobStore::open(&path).unwrap();
    for now in [5, 6] {
        reopened.stop_revoked_work(revoked(), now).unwrap();
        assert_eq!(
            (count("cancelled"), count("pending"), count("dispatched")),
            (3, 2, 1)
        );
        assert_eq!(
            db.query_row("SELECT max(finished_at) FROM scheduled_jobs", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            5
        );
    }
    assert_eq!(reopened.recover(7).unwrap().uncertain, 1);
    assert_eq!(count("uncertain"), 1);
    let remaining: String = db
        .query_row(
            "SELECT group_concat(id) FROM managed_webhooks WHERE status='active'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, "keep");
}
