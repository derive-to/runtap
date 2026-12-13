use serde::Serialize;
use std::collections::{BTreeMap, btree_map::Entry};

use super::{ApprovalBindings, Failure, JobError, Result};
use crate::{
    access::{PersonalLabels, Principal},
    apps::StoreError,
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
    change: AccountChange,
}

type AppLinks = BTreeMap<(String, String), String>;

pub(super) struct Selections<'a> {
    state: &'a HostState,
    actor: &'a Principal,
    apps: BTreeMap<String, AppLinks>,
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
        if pins.is_empty() {
            return Ok(vec![]);
        }
        let current = match self.apps.entry(app.into()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(match self.state.apps.active_manifest(app) {
                Ok(Some((_, manifest))) => self
                    .state
                    .accounts
                    .personal_links(app, self.actor, &manifest)?,
                Ok(None) | Err(StoreError::NotFound(_)) => AppLinks::new(),
                Err(_) => return Err(JobError::Rejected(Failure::VersionUnavailable)),
            }),
        };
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
                let original = owned.get(pin.split(':').next().unwrap_or(pin));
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
            if let Some(change) = self.change(&app, &crate::sqlite::json(row, 2)?)? {
                return Ok(Some(BlockedStep {
                    app,
                    tool: row.get(1)?,
                    change,
                }));
            }
        }
        Ok(None)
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

pub(crate) fn blocked_reviews<'a>(
    state: &HostState,
    actor: &Principal,
    ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, AccountIssue>> {
    let ids = ids.collect::<Vec<_>>();
    let mut changes = BTreeMap::new();
    if ids.is_empty() {
        return Ok(changes);
    }
    let db = state
        .jobs
        .as_ref()
        .ok_or(JobError::ExecutorStopped)?
        .connect(false)?;
    let mut query = db.prepare(
        "SELECT target.value, job.app_id, job.selected_accounts
         FROM json_each(?1) AS target
         LEFT JOIN authored_workflow_runs AS step ON step.review_id=target.value
         JOIN scheduled_jobs AS job ON job.id=coalesce(step.job,target.value)
         WHERE job.state IN ('awaiting_approval','pending') AND job.selected_accounts IS NOT NULL",
    )?;
    let mut rows = query.query([serde_json::to_string(&ids)?])?;
    let mut selections = Selections::new(state, actor);
    while let Some(row) = rows.next()? {
        let app: String = row.get(1)?;
        if let Some(change) = selections.issue(&app, &crate::sqlite::json(row, 2)?)? {
            changes.insert(row.get(0)?, change);
        }
    }
    Ok(changes)
}
