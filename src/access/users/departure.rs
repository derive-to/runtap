use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{Principal, Result, UserError, UserRole, Users, admin_role, require_operator};

pub(crate) struct Revocations {
    pub subjects: String,
    pub accounts: String,
}

#[derive(Serialize)]
pub(in crate::access) struct Impact {
    apps: u32,
    groups: u32,
    agents: u32,
    shared_accounts: u32,
    shared_clients: u32,
    #[serde(skip)]
    pub(in crate::access) account_ids: String,
}

#[derive(Serialize)]
pub(super) struct Recovery {
    app: String,
    name: String,
    owners: Vec<String>,
}

pub(super) fn recoveries(
    db: &Connection,
    actor: &Principal,
    app: Option<&str>,
) -> Result<BTreeMap<String, Vec<Recovery>>> {
    let mut result = BTreeMap::<String, Vec<Recovery>>::new();
    if actor.current_browser(db)?.is_none()
        || admin_role(db, actor.subject())? != Some(UserRole::Operator)
    {
        return Ok(result);
    }
    let mut query = db.prepare(
        "SELECT a.owner,a.app,coalesce(a.name,a.app),
            (SELECT json_group_array(DISTINCT p.subject) FROM app_permissions p
             JOIN hosted_users u ON u.id=p.subject AND u.revoked_at IS NULL
             WHERE p.app=a.app AND p.editor=1)
         FROM apps a JOIN hosted_users old ON old.id=a.owner
         WHERE old.revoked_at IS NOT NULL AND (?1 IS NULL OR a.app=?1)
         ORDER BY 3 COLLATE NOCASE,a.app",
    )?;
    let mut rows = query.query([app])?;
    while let Some(row) = rows.next()? {
        let mut owners: Vec<String> = crate::sqlite::json(row, 3)?;
        if owners.is_empty() {
            owners.push(actor.subject().to_owned());
        }
        result.entry(row.get(0)?).or_default().push(Recovery {
            app: row.get(1)?,
            name: row.get(2)?,
            owners,
        });
    }
    Ok(result)
}

impl Users {
    pub(in crate::access) fn member_impact(
        &self,
        actor: &Principal,
        subject: &str,
    ) -> Result<Impact> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        require_operator(&tx, actor)?;
        if actor.subject() == subject {
            return Err(UserError::Denied);
        }
        tx.query_row(
            "SELECT
             (SELECT count(*) FROM apps WHERE owner=?1),
             (SELECT count(*) FROM group_members WHERE subject=?1),
             (SELECT count(*) FROM agent_grants WHERE subject=?1 AND expires_at>?2),
             (SELECT count(DISTINCT p.id) FROM provider_accounts p JOIN account_links l
                 ON p.id=l.account WHERE p.owner=?1 AND l.subject=''),
             (SELECT count(*) FROM provider_oauth_clients WHERE owner=?1
                AND id IN (SELECT client FROM provider_oauth_client_access WHERE audience<>'private')),
             (SELECT json_group_array(id) FROM provider_accounts WHERE owner=?1)
             FROM hosted_users WHERE id=?1 AND operator=0 AND revoked_at IS NULL",
            params![subject, crate::access::grants::now()],
            |row| {
                Ok(Impact {
                    apps: row.get(0)?,
                    groups: row.get(1)?,
                    agents: row.get(2)?,
                    shared_accounts: row.get(3)?,
                    shared_clients: row.get(4)?,
                    account_ids: row.get(5)?,
                })
            },
        )
        .optional()?
        .ok_or(UserError::Denied)
    }

    pub(in crate::access) fn reassign_app(
        &self,
        actor: &Principal,
        former: &str,
        app: &str,
        owner: &str,
    ) -> Result<()> {
        self.write(|tx| {
            let eligible = recoveries(tx, actor, Some(app))?;
            if !super::user_active(tx, owner)?
                || !eligible.get(former).is_some_and(|apps| {
                    apps.iter()
                        .any(|entry| entry.owners.iter().any(|id| id == owner))
                })
            {
                return Err(UserError::Denied);
            }
            tx.execute(
                "UPDATE apps SET owner=?3 WHERE app=?1 AND owner=?2",
                params![app, former, owner],
            )?;
            tx.execute(
                "DELETE FROM app_access WHERE app=?1 AND subject=?2",
                params![app, owner],
            )?;
            Ok(())
        })
    }

    pub(crate) fn revoked_ids(&self) -> Result<Option<Revocations>> {
        let db = self.connect(false)?;
        Ok(db
            .query_row(
                "SELECT json_group_array(DISTINCT u.id),
                    json_group_array(p.id) FILTER (WHERE p.id IS NOT NULL)
             FROM hosted_users u LEFT JOIN provider_accounts p ON p.owner=u.id
             WHERE u.revoked_at IS NOT NULL HAVING count(*)>0",
                [],
                |row| {
                    Ok(Revocations {
                        subjects: row.get(0)?,
                        accounts: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }
}
