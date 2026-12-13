use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    access::{AccountError, Accounts, Caller, HealthCheck, HealthState, Slot, SlotScope},
    runner::{AccountSlot, ToolDefinition},
};

pub(crate) struct Tool<'a> {
    pub(crate) name: &'a str,
    pub(crate) definition: &'a Value,
}

impl Tool<'_> {
    pub(crate) fn read_only(&self) -> bool {
        self.definition["readOnly"].as_bool() == Some(true)
    }
}

pub(crate) fn tools(manifest: &Value) -> impl Iterator<Item = Tool<'_>> {
    manifest["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|definition| {
            Some(Tool {
                name: definition["name"].as_str()?,
                definition,
            })
        })
}

pub(crate) fn tool<'a>(manifest: &'a Value, name: &str) -> Option<Tool<'a>> {
    tools(manifest).find(|tool| tool.name == name)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Connection {
    NoAccount,
    MayUse,
    Shared,
    Connected,
    Choose,
    Unavailable,
    Connect,
    Reconnect,
}

#[derive(Default, Serialize)]
pub(crate) struct Connections {
    total: usize,
    linked: usize,
    reconnect: usize,
    #[serde(skip)]
    pub(crate) tools: BTreeMap<String, Connection>,
}

#[derive(Deserialize)]
pub(crate) struct Requirements {
    accounts: BTreeMap<String, AccountSlot>,
    tools: Vec<ToolDefinition>,
}

impl Requirements {
    pub(crate) fn account_free_reads(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|t| t.read_only && !self.accounts.keys().any(|key| t.permits_account(key)))
            .map(|t| t.name.as_str())
            .collect()
    }

    pub(crate) fn preview(&self, name: &str) -> Connection {
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return Connection::MayUse;
        };
        if !self.accounts.keys().any(|key| tool.permits_account(key)) {
            Connection::NoAccount
        } else if tool.network.is_none() {
            Connection::MayUse
        } else {
            Connection::Connect
        }
    }

    pub(crate) fn resolve(
        &self,
        accounts: &Accounts,
        caller: Caller<'_>,
        app: &str,
        version: &str,
        editable: bool,
    ) -> Result<Connections, AccountError> {
        use Connection::*;
        let actor = match caller {
            Caller::User(user) => user,
            Caller::Agent(agent) => agent.principal(),
            Caller::Background => return Err(AccountError::Forbidden),
        };
        let mut result = Connections::default();
        let mut states = Vec::new();
        for (name, declaration) in &self.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope == SlotScope::App && !editable {
                states.push((name, Shared));
                continue;
            }
            result.total += 1;
            let ids = match accounts.linked_account_ids(app, caller, &slot) {
                Err(AccountError::OutsideConnection) => Vec::new(),
                other => other?,
            };
            let state = if ids.is_empty() {
                if matches!(caller, Caller::Agent(_)) {
                    Unavailable
                } else {
                    Connect
                }
            } else {
                result.linked += 1;
                let mut rejected = 0;
                if declaration.health {
                    for id in &ids {
                        let check = HealthCheck {
                            app,
                            actor,
                            version,
                            account: id,
                            slot: Slot::for_account(name, declaration),
                        };
                        match accounts.account_health(&check) {
                            Ok(Some(health))
                                if matches!(
                                    health.state,
                                    HealthState::Rejected | HealthState::MissingPermissions
                                ) =>
                            {
                                rejected += 1
                            }
                            Ok(_) | Err(AccountError::Forbidden) => {}
                            Err(err) => return Err(err),
                        }
                    }
                }
                result.reconnect += usize::from(rejected > 0);
                if rejected == ids.len() {
                    Reconnect
                } else if ids.len() > 1 {
                    Choose
                } else {
                    Connected
                }
            };
            states.push((name, state));
        }
        for tool in &self.tools {
            let state = match self.preview(&tool.name) {
                Connect => states
                    .iter()
                    .filter(|(name, _)| tool.permits_account(name))
                    .map(|(_, status)| *status)
                    .max()
                    .unwrap_or(NoAccount),
                other => other,
            };
            result.tools.insert(tool.name.clone(), state);
        }
        Ok(result)
    }
}
