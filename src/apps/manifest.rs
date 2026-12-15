use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    access::{
        AccountError, Accounts, Caller, HealthCheck, HealthState, LinkedBot, Slot, SlotScope,
    },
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

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    optional: bool,
    #[serde(skip)]
    pub(crate) bot: Vec<BotPermission>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) tools: BTreeMap<String, Connection>,
    #[serde(skip)]
    pub(crate) replacements: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct BotPermission {
    name: String,
    #[serde(flatten)]
    linked: Option<LinkedBot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    reconnect: bool,
}

pub(crate) enum ConnectionView {
    Member,
    Summary { editable: bool },
    Detail { editable: bool },
}

#[derive(Deserialize)]
pub(crate) struct Requirements {
    accounts: BTreeMap<String, AccountSlot>,
    tools: Vec<ToolDefinition>,
}

pub(super) fn personal_slot<'a>(
    accounts: &'a BTreeMap<String, AccountSlot>,
    tool: &ToolDefinition,
) -> Option<Slot<'a>> {
    let mut slots = accounts
        .iter()
        .filter(|(name, _)| tool.permits_account(name))
        .map(|(name, declaration)| Slot::for_account(name, declaration))
        .filter(|slot| slot.scope == SlotScope::Personal && !slot.many);
    let slot = slots.next()?;
    slots.next().is_none().then_some(slot)
}

impl Requirements {
    pub(crate) fn personal_slot(&self, name: &str) -> Option<Slot<'_>> {
        personal_slot(&self.accounts, self.tools.iter().find(|t| t.name == name)?)
    }

    pub(crate) fn account_free_reads(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|t| t.read_only && !self.accounts.keys().any(|key| t.permits_account(key)))
            .map(|t| t.name.as_str())
            .collect()
    }

    pub(crate) fn permitted_accounts(&self, name: &str) -> impl Iterator<Item = &str> {
        let tool = self.tools.iter().find(|t| t.name == name);
        self.accounts
            .keys()
            .filter_map(move |slot| tool?.permits_account(slot).then_some(slot.as_str()))
    }

    pub(crate) fn preview(&self, name: &str) -> Connection {
        self.tools
            .iter()
            .find(|t| t.name == name)
            .map_or(Connection::MayUse, |t| {
                self.state(t, |_| Connection::Connect)
            })
    }

    fn state(&self, tool: &ToolDefinition, status: impl Fn(&str) -> Connection) -> Connection {
        let mut allowed = self
            .accounts
            .keys()
            .filter(|name| tool.permits_account(name));
        let Some(first) = allowed.next() else {
            return Connection::NoAccount;
        };
        if tool.network.is_none() {
            return Connection::MayUse;
        }
        let state = status(first);
        if allowed.all(|name| status(name) == state) {
            state
        } else {
            Connection::MayUse
        }
    }

    pub(crate) fn resolve(
        &self,
        accounts: &Accounts,
        caller: Caller<'_>,
        app: &str,
        version: &str,
        view: ConnectionView,
    ) -> Result<Connections, AccountError> {
        use Connection::*;
        let actor = match caller {
            Caller::User(user) => user,
            Caller::Agent(agent) => agent.principal(),
            Caller::Background | Caller::Selected(..) => return Err(AccountError::Forbidden),
        };
        let editable = match view {
            ConnectionView::Member => false,
            ConnectionView::Summary { editable } | ConnectionView::Detail { editable } => editable,
        };
        let mut result = Connections {
            optional: editable
                && matches!(caller, Caller::User(_))
                && AccountSlot::bot_group(&self.accounts),
            ..Default::default()
        };
        let mut states = BTreeMap::new();
        let show_bot = matches!(view, ConnectionView::Detail { .. }) && result.optional;
        for (name, declaration) in &self.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope == SlotScope::App && !editable {
                states.insert(name.as_str(), Shared);
                continue;
            }
            result.total += 1;
            let mut linked = None;
            let mut identity = None;
            let ids = if show_bot {
                linked = accounts.linked_bot(app, actor, &slot)?;
                linked.iter().map(|link| link.account.id.clone()).collect()
            } else {
                match accounts.linked_account_ids(app, caller, &slot) {
                    Err(AccountError::OutsideConnection) => Vec::new(),
                    other => other?,
                }
            };
            let state = if ids.is_empty() {
                if matches!(caller, Caller::Agent(_)) {
                    Unavailable
                } else {
                    if !slot.many && accounts.link_occupied(app, actor, &slot)? {
                        result.replacements.push(name.clone());
                    }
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
                                if show_bot && health.state == HealthState::Healthy =>
                            {
                                identity = health.display_name;
                            }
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
            if show_bot {
                result.bot.push(BotPermission {
                    name: name.clone(),
                    linked,
                    identity,
                    reconnect: state == Reconnect,
                });
            }
            states.insert(name.as_str(), state);
        }
        result
            .bot
            .sort_by_key(|item| self.accounts[&item.name].slack_permission());
        for tool in &self.tools {
            let state = self.state(tool, |name| states[name]);
            result.tools.insert(tool.name.clone(), state);
        }
        Ok(result)
    }
}
