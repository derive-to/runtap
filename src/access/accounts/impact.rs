use std::{
    collections::{BTreeMap, BTreeSet},
    ops::ControlFlow,
};

use axum::{
    Json,
    extract::{Path, State},
};
use serde::Serialize;

use super::{Accounts, Principal, Slot, SlotScope};
use crate::{
    jobs::{ApprovalBindings, RecurringSchedule, RunMode, web::visit_automations},
    runner::Manifest,
    service::{
        HostState,
        api::{ApiError, Reply, blocking},
    },
};

#[derive(Default, Serialize)]
pub(in crate::access) struct Impact {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unlinked: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pending_runs: bool,
    integrations: Vec<Integration>,
    schedules: Vec<Schedule>,
    partial: bool,
}

#[derive(Default, Serialize)]
struct Integration {
    app: String,
    name: Option<String>,
    personal: Vec<String>,
    shared: Vec<String>,
}

#[derive(Serialize)]
struct Schedule {
    app: String,
    id: String,
    name: String,
    shared: bool,
    pinned: bool,
}

type ToolLinks = BTreeMap<String, BTreeMap<String, Vec<SlotScope>>>;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Dependency {
    Linked,
    Pinned,
}

fn schedule_dependency(
    rule: &RecurringSchedule,
    tools: &ToolLinks,
    approval_key: &str,
) -> Option<Dependency> {
    let dependency = |app: &str, tool: &str, pins: Option<&ApprovalBindings>| {
        let personal = rule.run_as == RunMode::Personal;
        if personal && pins.is_some_and(|pins| pins.values().any(|pin| pin == approval_key)) {
            return Some(Dependency::Pinned);
        }
        tools
            .get(app)?
            .get(tool)?
            .iter()
            .any(|scope| *scope == SlotScope::App || (personal && pins.is_none()))
            .then_some(Dependency::Linked)
    };
    if rule.steps.is_empty() {
        dependency(&rule.app_id, &rule.tool, None)
    } else {
        rule.steps
            .iter()
            .filter_map(|step| dependency(&step.app_id, &step.tool, step.selected_accounts()))
            .max()
    }
}

impl Accounts {
    fn linked_apps(&self, id: &str) -> super::Result<BTreeSet<String>> {
        let db = self.db()?;
        let mut query = db.prepare("SELECT app FROM account_links WHERE account=?1")?;
        Ok(query
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

pub(in crate::access) async fn read(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Impact>> {
    blocking(move || preview(&state, &actor, &id).map(Json)).await
}

fn preview(state: &HostState, actor: &Principal, id: &str) -> Reply<Impact> {
    let accounts = &state.accounts;
    let (_, approval_key) = accounts
        .personal_labels(actor)?
        .remove(id)
        .ok_or_else(ApiError::not_found)?;
    let apps = accounts.linked_apps(id)?;
    let mut impact = Impact {
        unlinked: apps.is_empty(),
        ..Default::default()
    };
    let mut tools = ToolLinks::new();
    for app in accounts.app_access(actor, None)? {
        if !apps.contains(&app.id) {
            continue;
        }
        let mut integration = Integration {
            app: app.id.clone(),
            name: app.name,
            ..Default::default()
        };
        if crate::remote::connector_id(&app.id) {
            integration.personal.push("Remote MCP".into());
            impact.integrations.push(integration);
            continue;
        }
        let Ok(Some((_, manifest))) = state.apps.active_manifest::<Manifest>(&app.id) else {
            impact.partial = true;
            continue;
        };
        integration.name = integration.name.or(manifest.name);
        let mut allowed = BTreeMap::<String, Vec<SlotScope>>::new();
        for (name, declaration) in &manifest.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope == SlotScope::App && !app.editable {
                continue;
            }
            let linked = accounts.linked_accounts(&app.id, actor, &slot)?;
            let Some(account) = linked.iter().find(|link| link.id == id) else {
                continue;
            };
            match slot.scope {
                SlotScope::App => integration.shared.push(name.clone()),
                SlotScope::Personal => {
                    integration.personal.push(name.clone());
                    if account.alternative {
                        continue;
                    }
                }
            }
            for tool in &manifest.tools {
                if tool.permits_account(name) {
                    allowed
                        .entry(tool.name.clone())
                        .or_default()
                        .push(slot.scope);
                }
            }
        }
        if !allowed.is_empty() {
            tools.insert(app.id, allowed);
        }
        if !integration.personal.is_empty() || !integration.shared.is_empty() {
            impact.integrations.push(integration);
        }
    }
    let Some(jobs) = &state.jobs else {
        impact.partial = true;
        return Ok(impact);
    };
    impact.pending_runs = jobs
        .has_pending_pin(accounts, actor, &approval_key, |app, version| {
            match state.apps.active_manifest::<Manifest>(app) {
                Ok(Some((active, _))) => active == version,
                _ => {
                    impact.partial = true;
                    false
                }
            }
        })
        .map_err(|_| ApiError::internal())?;
    visit_automations(state, actor, Default::default(), |row| {
        let rule = row.rule;
        if row.retired || rule.version_unavailable {
            impact.partial |= rule.version_unavailable;
            return ControlFlow::Continue(());
        }
        if let Some(usage) = schedule_dependency(&rule, &tools, &approval_key) {
            impact.schedules.push(Schedule {
                app: rule.app_id,
                id: rule.id,
                name: rule.name.unwrap_or(rule.tool),
                shared: rule.run_as == RunMode::App,
                pinned: usage == Dependency::Pinned,
            });
        }
        ControlFlow::Continue(())
    })?;
    impact.schedules.sort_by_key(|schedule| !schedule.pinned);
    Ok(impact)
}
