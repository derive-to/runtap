use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{
    AccountError, Accounts, AppRole, Principal, Result, require_admin, require_group,
    require_group_manager, role, users,
};
use crate::access::{
    accounts::provider_clients::{GroupIntegration, group_integrations},
    digest,
};

#[derive(Serialize)]
pub(super) struct GroupAccess {
    apps: Vec<GroupApp>,
    integrations: Vec<GroupIntegration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) included: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<String>,
}

#[derive(Serialize)]
struct GroupApp {
    app: String,
    name: String,
    role: AppRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<Option<Remaining>>,
}

#[derive(Serialize)]
struct Remaining {
    role: AppRole,
    via: Vec<String>,
}

impl Accounts {
    pub(super) fn group_access(
        &self,
        actor: &Principal,
        group: &str,
        member: Option<&str>,
    ) -> Result<GroupAccess> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        if let Some(subject) = member {
            require_group_manager(&tx, actor, group)?;
            if !users::user_active(&tx, subject)? {
                return Err(AccountError::Forbidden);
            }
        } else {
            require_admin(&tx, actor)?;
        }
        let name = require_group(&tx, group)?;
        snapshot(&tx, actor, group, &name, member)
    }
}

pub(super) fn snapshot(
    db: &Connection,
    actor: &Principal,
    group: &str,
    name: &str,
    member: Option<&str>,
) -> Result<GroupAccess> {
    let included = member
        .map(|subject| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM group_members WHERE group_id=?1 AND subject=?2)",
                params![group, subject],
                |row| row.get(0),
            )
        })
        .transpose()?;
    let mut access = GroupAccess {
        apps: group_apps(db, actor, group, member)?,
        integrations: group_integrations(db, actor, group, member)?,
        included,
        revision: None,
    };
    if let Some(subject) = member {
        let bytes = serde_json::to_vec(&(actor.subject(), group, name, subject, &access))
            .map_err(|_| AccountError::Store)?;
        access.revision = Some(hex::encode(digest(&bytes)));
    }
    Ok(access)
}

fn group_apps(
    db: &Connection,
    actor: &Principal,
    group: &str,
    member: Option<&str>,
) -> Result<Vec<GroupApp>> {
    let mut apps = db.prepare(
        "SELECT a.app,coalesce(a.name,a.app),g.editor
         FROM app_group_access g JOIN apps a USING(app)
         WHERE g.group_id=?1 AND a.owner=?2 ORDER BY 2 COLLATE NOCASE,a.app",
    )?;
    let mut remaining = db.prepare(
        "SELECT p.editor,json_group_array(
            CASE WHEN g.name IN ('Everyone','direct access','ownership') THEN 'the ‘'||g.name||'’ group'
                 ELSE coalesce(p.source,g.name) END
            ORDER BY p.group_id IS NOT NULL,p.source,g.name)
         FROM app_permissions p LEFT JOIN access_groups g ON g.id=p.group_id
         WHERE p.app=?1 AND p.subject=?2 AND p.group_id IS NOT ?3
         GROUP BY p.editor ORDER BY p.editor DESC LIMIT 1",
    )?;
    let rows = apps.query_map(params![group, actor.subject()], |row| {
        let app: String = row.get(0)?;
        let remaining = member
            .map(|subject| {
                remaining
                    .query_row(params![app, subject, group], |row| {
                        Ok(Remaining {
                            role: role(row.get(0)?),
                            via: crate::sqlite::json(row, 1)?,
                        })
                    })
                    .optional()
            })
            .transpose()?;
        Ok(GroupApp {
            app,
            name: row.get(1)?,
            role: role(row.get(2)?),
            remaining,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
