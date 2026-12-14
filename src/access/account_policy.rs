use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    AccountError, Accounts, AuthorizedAgent, Principal,
    accounts::{advance_event_epoch, can_use, require_current_browser_session},
    digest,
    grants::now,
    users::user_active,
};

type Result<T> = std::result::Result<T, AccountError>;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS oauth_account_policies (
        client_id TEXT PRIMARY KEY NOT NULL REFERENCES oauth_clients(id) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS oauth_account_access (
        client_id TEXT NOT NULL REFERENCES oauth_account_policies(client_id) ON DELETE CASCADE,
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        account TEXT NOT NULL REFERENCES provider_accounts(id) ON DELETE CASCADE,
        PRIMARY KEY(client_id, app, account)
    ) WITHOUT ROWID;";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionAccount {
    pub app: String,
    pub account: String,
}

#[derive(Serialize)]
pub struct ConnectionAccountChoice {
    pub app: String,
    pub account: String,
    pub label: String,
    pub slots: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PersonalAccountPolicy {
    Linked {},
    Selected { accounts: Vec<ConnectionAccount> },
}

#[derive(Serialize)]
pub(crate) struct ConnectionAccountsView {
    pub revision: String,
    pub policy: PersonalAccountPolicy,
    pub choices: Vec<ConnectionAccountChoice>,
}

impl PersonalAccountPolicy {
    fn revision(&self) -> Result<String> {
        let json = serde_json::to_vec(self).map_err(|_| AccountError::Store)?;
        Ok(hex::encode(digest(&json)))
    }
}

impl ConnectionAccountsView {
    pub(crate) fn read(db: &Connection, actor: &Principal, client: &str) -> Result<Self> {
        require_owner(db, actor, client)?;
        let policy = read_policy(db, client)?;
        let mut rows = db.prepare(
            "SELECT l.app,a.id,a.label,group_concat(l.slot, ', ' ORDER BY l.slot)
             FROM account_links l JOIN provider_accounts a ON a.id=l.account
             WHERE l.subject=?1 AND a.owner=?1 AND EXISTS (
                  SELECT 1 FROM oauth_client_apps c WHERE c.client_id=?2 AND c.app=l.app
             ) GROUP BY l.app,a.id,a.label ORDER BY l.app,a.label,a.id",
        )?;
        let candidates = rows.query_map(params![actor.subject(), client], |row| {
            Ok(ConnectionAccountChoice {
                app: row.get(0)?,
                account: row.get(1)?,
                label: row.get(2)?,
                slots: row.get(3)?,
            })
        })?;
        let mut choices = Vec::new();
        for choice in candidates {
            let choice = choice?;
            if can_use(db, &choice.app, actor.subject(), false)? {
                choices.push(choice);
            }
        }
        let revision = policy.revision()?;
        Ok(Self {
            revision,
            policy,
            choices,
        })
    }

    pub(crate) fn selected_choices(&self) -> Vec<&ConnectionAccountChoice> {
        let PersonalAccountPolicy::Selected { accounts } = &self.policy else {
            return Vec::new();
        };
        self.choices
            .iter()
            .filter(|choice| {
                accounts
                    .iter()
                    .any(|entry| choice.app == entry.app && choice.account == entry.account)
            })
            .collect()
    }

    pub(crate) fn consent_snapshot(&self) -> Result<[u8; 32]> {
        let json = serde_json::to_vec(&(&self.revision, self.selected_choices()))
            .map_err(|_| AccountError::Store)?;
        Ok(digest(&json))
    }
}

impl Accounts {
    pub(crate) fn oauth_account_settings(
        &self,
        actor: &Principal,
        client: &str,
    ) -> Result<ConnectionAccountsView> {
        let mut db = self.db()?;
        let read = db.transaction()?;
        ConnectionAccountsView::read(&read, actor, client)
    }

    #[cfg(test)]
    pub(crate) fn oauth_account_policy(
        &self,
        actor: &Principal,
        client: &str,
    ) -> Result<PersonalAccountPolicy> {
        let mut db = self.db()?;
        let read = db.transaction()?;
        require_owner(&read, actor, client)?;
        read_policy(&read, client)
    }

    pub(crate) fn update_oauth_account_policy(
        &self,
        actor: &Principal,
        client: &str,
        expected: &str,
        policy: &PersonalAccountPolicy,
    ) -> Result<String> {
        self.write(|tx| {
            require_owner(tx, actor, client)?;
            let previous = read_policy(tx, client)?;
            if previous.revision()? != expected {
                return Err(AccountError::PolicyChanged);
            }
            tx.execute(
                "DELETE FROM oauth_account_policies WHERE client_id=?1",
                [client],
            )?;
            if let PersonalAccountPolicy::Selected { accounts } = policy {
                save_selection(tx, actor, client, accounts)?;
            }
            let narrowed = match (&previous, policy) {
                (PersonalAccountPolicy::Linked {}, PersonalAccountPolicy::Selected { .. }) => true,
                (
                    PersonalAccountPolicy::Selected { accounts: before },
                    PersonalAccountPolicy::Selected { accounts: after },
                ) => before.iter().any(|account| !after.contains(account)),
                (_, PersonalAccountPolicy::Linked {}) => false,
            };
            if narrowed {
                advance_event_epoch(tx, client)?;
            }
            read_policy(tx, client)?.revision()
        })
    }

    #[cfg(test)]
    pub(crate) fn replace_oauth_account_policy(
        &self,
        actor: &Principal,
        client: &str,
        selected: &[ConnectionAccount],
    ) -> Result<()> {
        let revision = self.oauth_account_policy(actor, client)?.revision()?;
        self.update_oauth_account_policy(
            actor,
            client,
            &revision,
            &PersonalAccountPolicy::Selected {
                accounts: selected.to_vec(),
            },
        )
        .map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn reset_oauth_account_policy(&self, actor: &Principal, client: &str) -> Result<()> {
        let revision = self.oauth_account_policy(actor, client)?.revision()?;
        self.update_oauth_account_policy(
            actor,
            client,
            &revision,
            &PersonalAccountPolicy::Linked {},
        )
        .map(|_| ())
    }
}

fn save_selection(
    tx: &Connection,
    actor: &Principal,
    client: &str,
    accounts: &[ConnectionAccount],
) -> Result<()> {
    if accounts.len() > 128 {
        return Err(AccountError::Invalid);
    }
    tx.execute("INSERT INTO oauth_account_policies VALUES (?1)", [client])?;
    for item in accounts {
        if !can_use(tx, &item.app, actor.subject(), false)? {
            return Err(AccountError::Invalid);
        }
        let inserted = tx.execute(
            "INSERT INTO oauth_account_access (client_id,app,account)
                 SELECT ?1,?2,?3 WHERE EXISTS (
                     SELECT 1 FROM account_links l JOIN provider_accounts a ON a.id=l.account
                     WHERE l.app=?2 AND l.account=?3 AND l.subject=?4 AND a.owner=?4
                     AND EXISTS (
                         SELECT 1 FROM oauth_client_apps c WHERE c.client_id=?1 AND c.app=?2
                     )
                 ) ON CONFLICT DO NOTHING",
            params![client, item.app, item.account, actor.subject()],
        )?;
        if inserted != 1 {
            return Err(AccountError::Invalid);
        }
    }
    Ok(())
}

fn read_policy(db: &Connection, client: &str) -> Result<PersonalAccountPolicy> {
    let restricted = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM oauth_account_policies WHERE client_id=?1)",
        [client],
        |row| row.get::<_, bool>(0),
    )?;
    if !restricted {
        return Ok(PersonalAccountPolicy::Linked {});
    }
    let mut rows = db.prepare(
        "SELECT app,account FROM oauth_account_access WHERE client_id=?1 ORDER BY app,account",
    )?;
    let accounts = rows
        .query_map([client], |row| {
            Ok(ConnectionAccount {
                app: row.get(0)?,
                account: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(PersonalAccountPolicy::Selected { accounts })
}

#[cfg(test)]
mod tests;

fn require_owner(db: &Connection, actor: &Principal, client: &str) -> Result<()> {
    if actor.browser_session.is_some() {
        require_current_browser_session(db, actor)?;
    }
    let owned = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM oauth_clients WHERE id=?1 AND owner=?2)",
        params![client, actor.subject()],
        |row| row.get::<_, bool>(0),
    )?;
    if owned && user_active(db, actor.subject())? {
        Ok(())
    } else {
        Err(AccountError::Forbidden)
    }
}

pub(super) fn agent_selection(
    db: &Connection,
    actor: &AuthorizedAgent,
) -> Result<Option<Vec<ConnectionAccount>>> {
    let client = db
        .query_row(
            "SELECT client_id FROM oauth_grant_sessions WHERE grant_id=?1",
            [actor.grant_id()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(
        match client
            .as_deref()
            .map(|id| read_policy(db, id))
            .transpose()?
        {
            Some(PersonalAccountPolicy::Selected { accounts }) => Some(accounts),
            _ => None,
        },
    )
}

pub(super) fn agent_can_use(
    db: &Connection,
    actor: &AuthorizedAgent,
    app: &str,
    account: &str,
) -> Result<bool> {
    db.query_row(
        "SELECT p.client_id IS NULL OR EXISTS (
                SELECT 1 FROM oauth_account_access a
                WHERE a.client_id=p.client_id AND a.app=?4 AND a.account=?5
            )
            FROM agent_grants g
            LEFT JOIN oauth_grant_sessions s ON s.grant_id=g.id
            LEFT JOIN oauth_account_policies p ON p.client_id=s.client_id
            WHERE g.id=?1 AND g.subject=?2 AND g.expires_at>?3",
        params![
            actor.grant_id(),
            actor.principal().subject(),
            now(),
            app,
            account
        ],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(AccountError::Forbidden)
}
