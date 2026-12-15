use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AccountError, Accounts, Caller, LinkedAccount, Principal, Result, Slot, clear_default,
    require_app_access, write_link,
};
use crate::{access::digest, runner::AccountSlot};

pub(in crate::access) fn installation(account: &str, client: &str) -> String {
    hex::encode(digest(format!("{account}\0{client}").as_bytes()))
}

pub(in crate::access) fn registration(client: &str) -> String {
    hex::encode(digest(client.as_bytes()))
}

#[derive(Serialize)]
pub(crate) struct LinkedBot {
    pub(crate) account: LinkedAccount,
    installation: String,
    owned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
}

impl Accounts {
    pub(crate) fn linked_bot(
        &self,
        app: &str,
        actor: &Principal,
        slot: &Slot<'_>,
    ) -> Result<Option<LinkedBot>> {
        let db = self.db()?;
        require_app_access(&db, app, actor, true)?;
        self.bot_link(&db, app, actor, slot)
    }

    fn bot_link(
        &self,
        db: &Connection,
        app: &str,
        actor: &Principal,
        slot: &Slot<'_>,
    ) -> Result<Option<LinkedBot>> {
        let Some(row) = Self::matching_bindings(db, app, Caller::User(actor), slot, None)?.pop()
        else {
            return Ok(None);
        };
        let (_, grant) =
            self.open_grant(db, &row.account, &row.owner, slot.provider, row.sealed)?;
        let owned = row.owner == actor.subject();
        Ok(Some(LinkedBot {
            installation: installation(&row.account, grant.client_id()),
            owned,
            workspace: grant.workspace().filter(|_| owned).map(str::to_owned),
            account: LinkedAccount {
                id: row.account,
                label: row.label,
                alternative: false,
            },
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::access) struct BotEdit {
    before: BTreeMap<String, String>,
    enabled: BTreeSet<String>,
    installation: Option<String>,
}

pub(in crate::access) struct BotPlan {
    pub(in crate::access) edit: BotEdit,
    slots: BTreeMap<String, AccountSlot>,
}

impl BotEdit {
    pub(in crate::access) fn prepare(self, manifest: &Value) -> Result<BotPlan> {
        let slots = serde_json::from_value(manifest["accounts"].clone())
            .map_err(|_| AccountError::Invalid)?;
        if !AccountSlot::bot_group(&slots)
            || self
                .before
                .keys()
                .chain(&self.enabled)
                .any(|name| !slots.contains_key(name))
        {
            return Err(AccountError::Invalid);
        }
        let mut sources = self.before.values();
        let source = sources.next();
        if sources.any(|key| Some(key) != source) {
            return Err(AccountError::Invalid);
        }
        Ok(BotPlan { edit: self, slots })
    }
}

impl BotPlan {
    pub(in crate::access) fn check_consent(
        &self,
        primary: &str,
        include: &[String],
        target: Option<(&str, &str)>,
    ) -> Result<()> {
        if !self.edit.enabled.contains(primary)
            || self
                .edit
                .enabled
                .iter()
                .any(|name| name != primary && !include.contains(name))
            || self.edit.installation
                != target.map(|(account, client)| installation(account, client))
        {
            return Err(AccountError::Invalid);
        }
        Ok(())
    }

    pub(in crate::access) fn check_links(
        &self,
        accounts: &Accounts,
        db: &Connection,
        app: &str,
        actor: &Principal,
    ) -> Result<BTreeMap<&str, String>> {
        require_app_access(db, app, actor, true)?;
        let mut removed = BTreeMap::new();
        let source = self.edit.before.values().next();
        let entire_bot = self.edit.enabled.is_empty() || source == self.edit.installation.as_ref();
        for (name, declaration) in &self.slots {
            let expected = self.edit.before.get(name);
            let touched = expected.is_some() || self.edit.enabled.contains(name);
            if !touched && (!entire_bot || source.is_none()) {
                continue;
            }
            let slot = Slot::for_account(name, declaration);
            let link = accounts.bot_link(db, app, actor, &slot)?;
            let current = link.as_ref().map(|bot| &bot.installation);
            if (touched && current != expected) || (!touched && current == source) {
                return Err(AccountError::StaleApproval);
            }
            if touched
                && !self.retained(name)
                && let Some(bot) = link
            {
                removed.insert(name.as_str(), bot.account.id);
            }
        }
        Ok(removed)
    }

    fn retained(&self, name: &str) -> bool {
        self.edit.enabled.contains(name)
            && self
                .edit
                .before
                .get(name)
                .is_some_and(|key| Some(key) == self.edit.installation.as_ref())
    }

    pub(in crate::access) fn added(&self) -> impl Iterator<Item = &str> {
        self.edit
            .enabled
            .iter()
            .filter(|name| !self.retained(name))
            .map(String::as_str)
    }

    pub(in crate::access) fn check_saved(
        &self,
        accounts: &Accounts,
        actor: &Principal,
        account: Option<&str>,
    ) -> Result<()> {
        let (id, key) = match (
            account,
            &self.edit.installation,
            self.edit.enabled.is_empty(),
        ) {
            (None, None, true) => return Ok(()),
            (Some(id), Some(key), false) => (id, key),
            _ => return Err(AccountError::Invalid),
        };
        if self.added().next().is_none() {
            return Ok(());
        }
        let bots = accounts.bot_grants(actor, id)?;
        let (_, grants) = bots
            .iter()
            .find(|(client, _)| installation(id, client) == *key)
            .ok_or(AccountError::Forbidden)?;
        let covered = self.added().all(|name| {
            grants
                .providers
                .iter()
                .any(|grant| grant == self.slots[name].provider())
        });
        super::allowed(covered)
    }

    pub(in crate::access) fn apply(
        &self,
        accounts: &Accounts,
        tx: &Connection,
        app: &str,
        actor: &Principal,
        account: Option<&str>,
    ) -> Result<()> {
        for name in self.edit.before.keys() {
            if !self.edit.enabled.contains(name) {
                clear_default(tx, app, name, "")?;
            }
        }
        for name in self.added() {
            let slot = Slot::for_account(name, &self.slots[name]);
            let id = account.ok_or(AccountError::Invalid)?;
            write_link(tx, app, actor, &slot, id, false)?;
            if let Some(expected) = &self.edit.installation
                && accounts
                    .bot_link(tx, app, actor, &slot)?
                    .is_none_or(|link| link.installation != *expected)
            {
                return Err(AccountError::StaleApproval);
            }
        }
        Ok(())
    }
}
