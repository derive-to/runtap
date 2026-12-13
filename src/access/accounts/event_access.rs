use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{AccountError, Accounts, Result, can_use};
use crate::access::{
    AuthorizedAgent, ToolAccess, account_policy,
    grants::{now, require_tool},
    users::user_active,
};

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(untagged)]
pub(crate) enum ResultSource {
    App(String),
    Account {
        app: String,
        account: String,
        slot: String,
        personal: bool,
    },
}

impl ResultSource {
    pub(crate) fn app(&self) -> &str {
        match self {
            Self::App(app) | Self::Account { app, .. } => app,
        }
    }
}

impl Accounts {
    pub(crate) fn agent_can_read_sources(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        sources: &BTreeSet<ResultSource>,
    ) -> Result<bool> {
        if sources.is_empty() {
            return Ok(true);
        }
        let db = self.db()?;
        let read = db.unchecked_transaction()?;
        can_read_sources(&read, app, actor, sources)
    }

    pub(crate) fn event_grant_epoch(&self, actor: &AuthorizedAgent) -> Result<i64> {
        let db = self.db()?;
        if !user_active(&db, actor.principal().subject())? {
            return Err(AccountError::Forbidden);
        }
        db.query_row(
            "SELECT coalesce(e.epoch,0) FROM agent_grants g
             LEFT JOIN oauth_grant_sessions s ON s.grant_id=g.id
             LEFT JOIN oauth_clients e ON e.id=s.client_id
             WHERE g.id=?1 AND g.subject=?2 AND g.expires_at>?3 AND g.subscribe=1",
            params![actor.grant_id(), actor.principal().subject(), now()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(AccountError::Forbidden)
    }

    #[cfg(test)]
    pub(crate) fn require_agent_event(
        &self,
        recipient: &AuthorizedAgent,
        access: &ToolAccess,
        event: &str,
        read_only: bool,
    ) -> Result<i64> {
        let db = self.db()?;
        let read = db.unchecked_transaction()?;
        event_epoch(&read, recipient, access, event, read_only)
    }

    pub(crate) fn authorize_event_delivery(
        &self,
        recipient: &AuthorizedAgent,
        access: &ToolAccess,
        event: &str,
        epoch: i64,
        read_only: bool,
        bindings: &BTreeSet<ResultSource>,
    ) -> Result<bool> {
        let mut db = self.db()?;
        let read = db.transaction()?;
        if event_epoch(&read, recipient, access, event, read_only)? != epoch {
            return Err(AccountError::Forbidden);
        }
        can_read_sources(&read, &access.app, recipient, bindings)
    }

    pub(crate) fn require_agent_app_event(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        name: &str,
    ) -> Result<i64> {
        let db = self.db()?;
        let read = db.unchecked_transaction()?;
        app_event_epoch(&read, actor, app, name)
    }

    pub(crate) fn authorize_app_event_delivery(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        event: &str,
        epoch: i64,
        bindings: &BTreeSet<ResultSource>,
    ) -> Result<bool> {
        let mut db = self.db()?;
        let read = db.transaction()?;
        if app_event_epoch(&read, actor, app, event)? != epoch {
            return Err(AccountError::Forbidden);
        }
        can_read_sources(&read, app, actor, bindings)
    }

    pub(crate) fn seal_webhook_secret(&self, id: &str, secret: &[u8]) -> Result<Vec<u8>> {
        self.vault
            .seal_blob(format!("runtap-mcp-event-v1:{id}").as_bytes(), secret)
    }

    pub(crate) fn open_webhook_secret(
        &self,
        id: &str,
        bytes: Vec<u8>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        self.vault
            .open_blob(format!("runtap-mcp-event-v1:{id}").as_bytes(), &bytes)
    }
}

pub(in crate::access) fn advance_event_epoch(db: &Connection, client: &str) -> Result<()> {
    db.execute(
        "UPDATE oauth_clients SET epoch=epoch+1 WHERE id=?1",
        [client],
    )?;
    Ok(())
}

fn event_epoch(
    db: &Connection,
    actor: &AuthorizedAgent,
    access: &ToolAccess,
    event: &str,
    read_only: bool,
) -> Result<i64> {
    require_tool(db, actor, &access.app, &access.tool, Some(read_only))?;
    event_scope_epoch(db, actor, &access.app, event)
}

fn app_event_epoch(
    db: &Connection,
    actor: &AuthorizedAgent,
    app: &str,
    event: &str,
) -> Result<i64> {
    if !can_receive_from(db, actor, app)? {
        return Err(AccountError::Forbidden);
    }
    event_scope_epoch(db, actor, app, event)
}

fn can_receive_from(db: &Connection, actor: &AuthorizedAgent, app: &str) -> Result<bool> {
    let scoped: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_tool_scope WHERE grant_id=?1 AND app=?2)",
        params![actor.grant_id(), app],
        |row| row.get(0),
    )?;
    Ok(scoped && can_use(db, app, actor.principal().subject(), false)?)
}

fn event_scope_epoch(
    db: &Connection,
    actor: &AuthorizedAgent,
    app: &str,
    event: &str,
) -> Result<i64> {
    db.query_row(
        "SELECT coalesce(c.epoch,0) FROM agent_grants g
         LEFT JOIN oauth_grant_sessions s ON s.grant_id=g.id
         LEFT JOIN oauth_clients c ON c.id=s.client_id
         WHERE g.id=?1 AND g.subscribe=1 AND g.subject=?4 AND g.expires_at>?5
           AND (c.selection IS NULL OR EXISTS (
             SELECT 1 FROM json_each(c.selection) allowed
             WHERE json_extract(allowed.value, '$.app')=?2 AND json_extract(allowed.value, '$.event')=?3
           ))",
        params![actor.grant_id(), app, event, actor.principal().subject(), now()],
        |row| row.get(0),
    ).optional()?.ok_or(AccountError::Forbidden)
}

fn can_read_sources(
    db: &Connection,
    app: &str,
    recipient: &AuthorizedAgent,
    bindings: &BTreeSet<ResultSource>,
) -> Result<bool> {
    let member = recipient.principal().subject();
    for binding in bindings {
        let source = binding.app();
        if source != app && !can_receive_from(db, recipient, source)? {
            return Ok(false);
        }
        let ResultSource::Account {
            account,
            slot,
            personal,
            ..
        } = binding
        else {
            continue;
        };
        if *personal && !account_policy::agent_can_use(db, recipient, source, account)? {
            return Ok(false);
        }
        let subject = if *personal { member } else { "" };
        let owner = db
            .query_row(
                "SELECT a.owner FROM account_links l JOIN provider_accounts a ON a.id=l.account
             WHERE l.app=?1 AND l.slot=?2 AND l.account=?3 AND l.subject=?4",
                params![source, slot, account, subject],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(owner) = owner.filter(|owner| !*personal || owner == member) else {
            return Ok(false);
        };
        if !can_use(db, source, &owner, !*personal)? {
            return Ok(false);
        }
    }
    Ok(true)
}
