use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::access::{AccountError, Accounts, AgentPermission, AuthorizedAgent, Principal};

use super::{Job, JobError, JobStore, JobSummary, Result, SUMMARY_FIELDS};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
            } if subject == actor.subject() => {
                Ok(accounts.can_run_workflow(apps, actor, !personal)?)
            }
            Self::Workflow { .. } => Ok(false),
            other => Ok(other.subject() == Some(actor.subject())),
        }
    }

    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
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
            "SELECT app_id FROM workflows WHERE id=?1 UNION
             SELECT app_id FROM scheduled_jobs WHERE workflow=?1 ORDER BY app_id",
        )?;
        let apps = targets
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self::Workflow {
            subject,
            personal,
            apps,
        })
    }
}

impl JobStore {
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
        if job.identity != RunIdentity::agent(actor) {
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
            "SELECT id,app_id,tool,subject,grant_id,workflow FROM scheduled_jobs
             WHERE state='awaiting_approval' AND pending_inputs IS NULL
               AND coalesce(subject, (SELECT subject FROM workflows WHERE id=scheduled_jobs.workflow), ?1)=?1
               AND NOT EXISTS (SELECT 1 FROM authored_workflow_runs WHERE job=scheduled_jobs.id)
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
                reviews.push(serde_json::json!({"id": row.get::<_,String>(0)?, "app":app, "tool":row.get::<_,String>(2)?}));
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
                row.get::<_, Option<String>>(11)?,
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
