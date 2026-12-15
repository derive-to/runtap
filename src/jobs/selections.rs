use serde::Serialize;
use std::collections::{BTreeMap, btree_map::Entry};

use super::{ApprovalBindings, Failure, JobError, JobStore, Result};
use crate::{
    access::{Accounts, PersonalLabels, Principal},
    runner::Manifest,
    service::HostState,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccountChange {
    Relink,
    Replace,
}

#[derive(Debug, Serialize)]
pub(super) struct StepAccount {
    slot: String,
    label: Option<String>,
    hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) change: Option<AccountChange>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct AccountIssue {
    pub(crate) account_change: AccountChange,
    account_purpose: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_label: Option<String>,
}

#[derive(Serialize)]
pub(super) struct BlockedStep {
    app: String,
    tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    change: Option<AccountChange>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    version_unavailable: bool,
}

fn account_id(pin: &str) -> &str {
    pin.split_once(':').map_or(pin, |(id, _)| id)
}

impl JobStore {
    pub(crate) fn has_pending_pin(
        &self,
        accounts: &Accounts,
        actor: &Principal,
        approval_key: &str,
        mut current: impl FnMut(&str, &str) -> bool,
    ) -> Result<bool> {
        let db = self.connect(false)?;
        let mut query = db.prepare(
            "SELECT job.id, authored.job IS NOT NULL AND job.state='pending' AND job.approval_bindings IS NULL
             FROM scheduled_jobs job
             LEFT JOIN workflows flow ON flow.id=job.workflow
             LEFT JOIN authored_workflow_runs authored ON authored.job=job.id
             WHERE job.finished_at IS NULL AND job.state IN ('pending','awaiting_approval')
               AND coalesce(job.subject,flow.subject)=?1
               AND (
                 EXISTS (SELECT 1 FROM json_each(job.selected_accounts) WHERE value=?2)
                 OR EXISTS (SELECT 1 FROM json_each(job.approval_bindings) WHERE value=?2)
                 OR (job.selected_accounts IS NULL AND EXISTS (
                   SELECT 1 FROM json_each(authored.bindings) WHERE value=?3
                 ))
               )",
        )?;
        let mut rows = query.query([actor.subject(), approval_key, account_id(approval_key)])?;
        while let Some(row) = rows.next()? {
            let job = self.get_from(&db, &row.get::<_, String>(0)?)?;
            let runs_on_retained_build: bool = row.get(1)?;
            let app = &job.summary.app_id;
            if !accounts.app_access(actor, Some(app))?.is_empty()
                && job.identity.visible_to(accounts, actor, false)?
                && (runs_on_retained_build || current(app, &job.summary.version))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

type AppLinks = BTreeMap<(String, String), String>;

pub(super) struct Selections<'a> {
    state: &'a HostState,
    actor: &'a Principal,
    apps: BTreeMap<String, Option<AppLinks>>,
    owned: Option<PersonalLabels>,
}

impl<'a> Selections<'a> {
    pub(super) fn new(state: &'a HostState, actor: &'a Principal) -> Self {
        Self {
            state,
            actor,
            apps: BTreeMap::new(),
            owned: None,
        }
    }

    pub(super) fn resolve(
        &mut self,
        app: &str,
        pins: &ApprovalBindings,
    ) -> Result<Vec<StepAccount>> {
        let current = match self.apps.entry(app.into()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                entry.insert(match self.state.apps.active_manifest::<Manifest>(app) {
                    Ok(Some((_, manifest))) if !manifest.accounts.is_empty() => Some(
                        self.state
                            .accounts
                            .personal_links(app, self.actor, &manifest)?,
                    ),
                    Ok(Some(_)) => Some(AppLinks::new()),
                    Ok(None) | Err(_) => None,
                })
            }
        }
        .as_ref()
        .ok_or(JobError::Rejected(Failure::VersionUnavailable))?;
        let mut accounts = Vec::with_capacity(pins.len());
        for (key, pin) in pins {
            let slot = key.split('/').next().unwrap_or(key).to_owned();
            let label = current.get(&(slot.clone(), pin.clone())).cloned();
            let (current_label, change) = if label.is_some() {
                (None, None)
            } else {
                let owned = match &self.owned {
                    Some(labels) => labels,
                    None => self
                        .owned
                        .insert(self.state.accounts.personal_labels(self.actor)?),
                };
                let original = owned.get(account_id(pin));
                let change = if original.is_some_and(|(_, key)| key == pin) {
                    AccountChange::Relink
                } else {
                    AccountChange::Replace
                };
                (original.map(|(label, _)| label.clone()), Some(change))
            };
            accounts.push(StepAccount {
                slot,
                label,
                hint: pin.chars().take(8).collect(),
                current_label,
                change,
            });
        }
        Ok(accounts)
    }

    pub(super) fn blocked_successor(
        &mut self,
        store: &super::JobStore,
        id: &str,
    ) -> Result<Option<BlockedStep>> {
        let db = store.connect(false)?;
        let mut query = db.prepare(
            "SELECT later.app_id, later.tool, later.selected_accounts
             FROM scheduled_jobs current
             JOIN scheduled_jobs later ON later.workflow=current.workflow AND later.ordinal>current.ordinal
             WHERE current.id=?1 AND later.state IN ('pending','awaiting_approval')
               AND later.selected_accounts IS NOT NULL ORDER BY later.ordinal",
        )?;
        let mut rows = query.query([id])?;
        while let Some(row) = rows.next()? {
            let app: String = row.get(0)?;
            let (issue, version_unavailable) =
                self.review_issue(&app, &crate::sqlite::json(row, 2)?)?;
            if issue.is_some() || version_unavailable {
                return Ok(Some(BlockedStep {
                    app,
                    tool: row.get(1)?,
                    change: issue.map(|issue| issue.account_change),
                    version_unavailable,
                }));
            }
        }
        Ok(None)
    }

    fn review_issue(
        &mut self,
        app: &str,
        pins: &ApprovalBindings,
    ) -> Result<(Option<AccountIssue>, bool)> {
        match self.issue(app, pins) {
            Ok(issue) => Ok((issue, false)),
            Err(JobError::Rejected(Failure::VersionUnavailable)) => Ok((None, true)),
            Err(error) => Err(error),
        }
    }

    pub(super) fn change(
        &mut self,
        app: &str,
        pins: &ApprovalBindings,
    ) -> Result<Option<AccountChange>> {
        Ok(self.issue(app, pins)?.map(|issue| issue.account_change))
    }

    fn issue(&mut self, app: &str, pins: &ApprovalBindings) -> Result<Option<AccountIssue>> {
        Ok(self
            .resolve(app, pins)?
            .into_iter()
            .filter_map(|account| {
                Some(AccountIssue {
                    account_change: account.change?,
                    account_purpose: account.slot,
                    current_label: account.current_label,
                })
            })
            .max_by_key(|issue| issue.account_change))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PlanPosition {
    step: u32,
    total: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct ReviewContext {
    #[serde(flatten)]
    pub(crate) issue: Option<AccountIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) plan: Option<PlanPosition>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) version_unavailable: bool,
}

pub(crate) fn review_contexts<'a>(
    state: &HostState,
    actor: &Principal,
    ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, ReviewContext>> {
    let ids = ids.collect::<Vec<_>>();
    let mut contexts = BTreeMap::new();
    if ids.is_empty() {
        return Ok(contexts);
    }
    let db = state
        .jobs
        .as_ref()
        .ok_or(JobError::ExecutorStopped)?
        .connect(false)?;
    let mut query = db.prepare(
        "SELECT target.value, job.app_id, job.selected_accounts, job.ordinal,
                (SELECT count(*) FROM scheduled_jobs WHERE workflow=job.workflow),
                (SELECT series.name FROM recurring_schedules AS series JOIN scheduled_jobs AS anchor
                 ON anchor.id=series.last_job WHERE series.app_id=flow.app_id AND anchor.workflow=job.workflow)
         FROM json_each(?1) AS target
         LEFT JOIN authored_workflow_runs AS step ON step.review_id=target.value
         JOIN scheduled_jobs AS job ON job.id=coalesce(step.job,target.value)
         LEFT JOIN workflows AS flow ON flow.id=job.workflow
         WHERE job.state='awaiting_approval' OR
               (job.state='pending' AND (job.selected_accounts IS NOT NULL OR job.workflow IS NOT NULL))",
    )?;
    let mut rows = query.query([serde_json::to_string(&ids)?])?;
    let mut selections = Selections::new(state, actor);
    while let Some(row) = rows.next()? {
        let pins = crate::sqlite::optional_json::<ApprovalBindings>(row, 2)?.unwrap_or_default();
        let (issue, version_unavailable) =
            selections.review_issue(&row.get::<_, String>(1)?, &pins)?;
        let total = row.get(4)?;
        let name: Option<String> = row.get(5)?;
        let plan = if total > 1 || name.is_some() {
            Some(PlanPosition {
                step: row.get::<_, u32>(3)? + 1,
                total,
                name,
            })
        } else {
            None
        };
        if issue.is_some() || plan.is_some() || version_unavailable {
            contexts.insert(
                row.get(0)?,
                ReviewContext {
                    issue,
                    plan,
                    version_unavailable,
                },
            );
        }
    }
    Ok(contexts)
}
