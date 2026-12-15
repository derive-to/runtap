use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{
    AccountError, Accounts, AppRole, Principal,
    accounts::{require_current_browser_session, require_owner},
    random_secret, users,
};

type Result<T> = std::result::Result<T, AccountError>;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS access_groups (
        id TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE
    ) STRICT;
    CREATE TABLE IF NOT EXISTS group_members (
        group_id TEXT NOT NULL REFERENCES access_groups(id) ON DELETE CASCADE,
        subject TEXT NOT NULL,
        PRIMARY KEY (group_id,subject)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS group_members_subject ON group_members(subject,group_id);
    CREATE TABLE IF NOT EXISTS app_group_access (
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        group_id TEXT NOT NULL REFERENCES access_groups(id) ON DELETE CASCADE,
        editor INTEGER NOT NULL CHECK(editor IN (0,1)),
        PRIMARY KEY (app,group_id)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS app_group_access_group ON app_group_access(group_id,app);
    CREATE VIEW IF NOT EXISTS app_permissions (app,subject,editor,group_id,source) AS
        SELECT app,owner,1,NULL,'ownership' FROM apps
        UNION ALL SELECT app,subject,editor,NULL,'direct access' FROM app_access
        UNION ALL SELECT g.app,m.subject,g.editor,g.group_id,NULL
            FROM app_group_access AS g JOIN group_members AS m ON m.group_id=g.group_id
        UNION ALL SELECT sharing.app,member.id,0,NULL,'Everyone' FROM apps AS sharing
            CROSS JOIN hosted_users AS member WHERE sharing.everyone=1 AND member.revoked_at IS NULL;
";

#[derive(Debug, Serialize)]
pub(super) struct Group {
    pub(super) id: String,
    name: String,
    members: Vec<String>,
    can_manage_members: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct AppGroup {
    id: String,
    name: String,
    role: Option<AppRole>,
}

pub(super) enum RoleCheck {
    New,
    Reviewed(String),
}

#[derive(Debug, Serialize)]
pub(super) struct MemberAccess {
    direct: Option<AppRole>,
    effective: Option<AppRole>,
    everyone: bool,
    groups: Vec<GroupRole>,
}

#[derive(Debug, Serialize)]
struct GroupRole {
    name: Option<String>,
    role: AppRole,
}

fn role(editor: bool) -> AppRole {
    if editor {
        AppRole::Editor
    } else {
        AppRole::User
    }
}

impl Accounts {
    pub(super) fn everyone_access(&self, actor: &Principal, app: &str) -> Result<bool> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        require_owner(&tx, app, actor.subject())?;
        Ok(
            tx.query_row("SELECT everyone FROM apps WHERE app=?1", [app], |row| {
                row.get(0)
            })?,
        )
    }

    pub(super) fn share_with_everyone(
        &self,
        actor: &Principal,
        app: &str,
        enabled: bool,
    ) -> Result<()> {
        self.write(|tx| {
            require_current_browser_session(tx, actor)?;
            require_owner(tx, app, actor.subject())?;
            let changed = tx.execute(
                "UPDATE apps SET everyone=?2 WHERE app=?1 AND everyone<>?2",
                params![app, enabled],
            )?;
            if !enabled && changed != 0 {
                prune_access(tx, Some(app), None)?;
            }
            Ok(())
        })
    }

    pub(super) fn groups(&self, actor: &Principal) -> Result<Vec<Group>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        let operator = require_admin(&tx, actor)?;
        let mut query = tx.prepare("SELECT id,name FROM access_groups ORDER BY name,id")?;
        let mut memberships =
            tx.prepare("SELECT subject FROM group_members WHERE group_id=?1 ORDER BY subject")?;
        let groups = query.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        groups
            .map(|row| {
                let (id, name) = row?;
                let members = memberships
                    .query_map([&id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let can_manage_members = operator || !group_grants_access(&tx, &id)?;
                Ok(Group {
                    id,
                    name,
                    members,
                    can_manage_members,
                })
            })
            .collect()
    }

    pub(super) fn create_group(&self, actor: &Principal, name: &str) -> Result<Group> {
        let name = group_name(name)?;
        let id = random_secret().map_err(|_| AccountError::Store)?;
        self.write(|tx| {
            require_admin(tx, actor)?;
            let inserted = tx.execute(
                "INSERT INTO access_groups (id,name) VALUES (?1,?2) ON CONFLICT(name) DO NOTHING",
                params![id, name],
            )?;
            if inserted == 0 {
                return Err(AccountError::Invalid);
            }
            Ok(Group {
                id,
                name: name.into(),
                members: Vec::new(),
                can_manage_members: true,
            })
        })
    }

    pub(super) fn rename_group(&self, actor: &Principal, id: &str, name: &str) -> Result<()> {
        let name = group_name(name)?;
        self.write(|tx| {
            require_admin(tx, actor)?;
            let changed = tx.execute(
                "UPDATE OR IGNORE access_groups SET name=?2 WHERE id=?1",
                params![id, name],
            )?;
            if changed != 1 {
                return Err(AccountError::Invalid);
            }
            Ok(())
        })
    }

    pub(super) fn remove_group(
        &self,
        actor: &Principal,
        id: &str,
        expected: Option<&str>,
    ) -> Result<()> {
        self.write(|tx| {
            require_group_manager(tx, actor, id)?;
            let expected = expected.ok_or(AccountError::GroupReviewRequired)?;
            if review::removal(tx, actor, id)?.revision != expected {
                return Err(AccountError::StaleApproval);
            }
            tx.execute(
                "UPDATE provider_oauth_clients SET revision=revision+1 WHERE id IN (
                    SELECT client FROM provider_oauth_client_access a
                    JOIN provider_oauth_client_groups g ON a.id=g.access WHERE g.group_id=?1
                )",
                [id],
            )?;
            if tx.execute("DELETE FROM access_groups WHERE id=?1", [id])? != 0 {
                tx.execute(
                    "UPDATE provider_oauth_client_access SET audience='private'
                     WHERE audience='groups' AND NOT EXISTS (
                         SELECT 1 FROM provider_oauth_client_groups WHERE access=provider_oauth_client_access.id
                     )", [],
                )?;
                prune_access(tx, None, None)?;
            }
            Ok(())
        })
    }

    pub(super) fn set_group_member(
        &self,
        actor: &Principal,
        group: &str,
        member: &str,
        include: bool,
        expected: Option<&str>,
    ) -> Result<()> {
        self.write(|tx| {
            require_group_manager(tx, actor, group)?;
            let name = require_group(tx, group)?;
            if include && !users::user_active(tx, member)? {
                return Err(AccountError::Forbidden);
            }
            if let Some(revision) = expected {
                let current = review::snapshot(tx, actor, group, &name, Some(member))?;
                if current.revision.as_deref() != Some(revision) || current.included == Some(include) {
                    return Err(AccountError::StaleApproval);
                }
            }
            if include {
                tx.execute("INSERT INTO group_members (group_id,subject) VALUES (?1,?2) ON CONFLICT DO NOTHING", params![group,member])?;
            } else if tx.execute(
                "DELETE FROM group_members WHERE group_id=?1 AND subject=?2",
                params![group, member],
            )? != 0
            {
                prune_access(tx, None, Some(member))?;
            }
            Ok(())
        })
    }

    pub(super) fn member_access(
        &self,
        actor: &Principal,
        app: &str,
        subject: &str,
    ) -> Result<MemberAccess> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        require_owner(&tx, app, actor.subject())?;
        if actor.subject() == subject || !users::user_active(&tx, subject)? {
            return Err(AccountError::Forbidden);
        }
        let (direct, effective, everyone) = tx.query_row(
            "SELECT (SELECT editor FROM app_access WHERE app=?1 AND subject=?2),
                    (SELECT max(editor) FROM app_permissions WHERE app=?1 AND subject=?2),
                    everyone FROM apps WHERE app=?1",
            params![app, subject],
            |row| {
                Ok((
                    row.get::<_, Option<bool>>(0)?.map(role),
                    row.get::<_, Option<bool>>(1)?.map(role),
                    row.get(2)?,
                ))
            },
        )?;
        let show_names = users::admin_role(&tx, actor.subject())?.is_some();
        let mut query = tx.prepare(
            "SELECT CASE WHEN ?3 THEN g.name END, max(p.editor)
             FROM app_permissions p JOIN access_groups g ON g.id=p.group_id
             WHERE p.app=?1 AND p.subject=?2 GROUP BY 1 ORDER BY 1 COLLATE NOCASE",
        )?;
        let groups = query
            .query_map(params![app, subject, show_names], |row| {
                Ok(GroupRole {
                    name: row.get(0)?,
                    role: role(row.get(1)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(MemberAccess {
            direct,
            effective,
            everyone,
            groups,
        })
    }

    pub(super) fn app_groups(&self, actor: &Principal, app: &str) -> Result<Vec<AppGroup>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        require_owner(&tx, app, actor.subject())?;
        let mut query = tx.prepare(
            "SELECT g.id,g.name,a.editor FROM access_groups AS g
             LEFT JOIN app_group_access AS a ON a.group_id=g.id AND a.app=?1 ORDER BY g.name,g.id",
        )?;
        Ok(query
            .query_map([app], |row| {
                Ok(AppGroup {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    role: row.get::<_, Option<bool>>(2)?.map(role),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn set_group_role(
        &self,
        actor: &Principal,
        app: &str,
        group: &str,
        role: Option<AppRole>,
        expected: Option<RoleCheck>,
    ) -> Result<()> {
        self.write(|tx| {
            require_current_browser_session(tx, actor)?;
            require_owner(tx, app, actor.subject())?;
            require_group(tx, group)?;
            let changed = match expected {
                Some(RoleCheck::New) => tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM app_group_access WHERE app=?1 AND group_id=?2)",
                    params![app, group],
                    |row| row.get(0),
                )?,
                Some(RoleCheck::Reviewed(revision)) => {
                    review::role_review(tx, actor, app, group)?.revision != revision
                }
                None => false,
            };
            if changed {
                return Err(AccountError::StaleApproval);
            }
            if let Some(role) = role {
                tx.execute(
                    "INSERT INTO app_group_access VALUES (?1,?2,?3)
                 ON CONFLICT(app,group_id) DO UPDATE SET editor=excluded.editor",
                    params![app, group, role == AppRole::Editor],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM app_group_access WHERE app=?1 AND group_id=?2",
                    params![app, group],
                )?;
            }
            if role != Some(AppRole::Editor) {
                prune_access(tx, Some(app), None)?;
            }
            Ok(())
        })
    }
}

fn group_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if !(1..=96).contains(&name.len()) || name.chars().any(char::is_control) {
        return Err(AccountError::Invalid);
    }
    Ok(name)
}

fn require_group(db: &Connection, group: &str) -> Result<String> {
    let found = db
        .query_row(
            "SELECT name FROM access_groups WHERE id=?1",
            [group],
            |row| row.get(0),
        )
        .optional()?;
    found.ok_or(AccountError::Forbidden)
}

fn require_admin(db: &Connection, actor: &Principal) -> Result<bool> {
    require_current_browser_session(db, actor)?;
    users::admin_role(db, actor.subject())?
        .map(|role| role == users::UserRole::Operator)
        .ok_or(AccountError::Forbidden)
}

fn require_group_manager(db: &Connection, actor: &Principal, id: &str) -> Result<()> {
    let operator = require_admin(db, actor)?;
    if operator || !group_grants_access(db, id)? {
        return Ok(());
    }
    Err(AccountError::Forbidden)
}

fn group_grants_access(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_group_access WHERE group_id=?1)
            OR EXISTS(SELECT 1 FROM provider_oauth_client_groups WHERE group_id=?1)",
        [id],
        |row| row.get(0),
    )
}

pub(super) fn prune_access(
    db: &Connection,
    app: Option<&str>,
    subject: Option<&str>,
) -> Result<()> {
    db.execute(
        "DELETE FROM account_links
         WHERE (?1 IS NULL OR app=?1) AND EXISTS (
            SELECT 1 FROM provider_accounts AS owner WHERE owner.id=account_links.account
            AND (?2 IS NULL OR owner.owner=?2)
            AND NOT EXISTS (SELECT 1 FROM app_permissions AS p WHERE p.app=account_links.app
                AND p.subject=owner.owner AND (account_links.subject<>'' OR p.editor=1))
         )",
        params![app, subject],
    )?;
    db.execute(
        "DELETE FROM tool_access
         WHERE (?1 IS NULL OR app=?1) AND EXISTS (
            SELECT 1 FROM agent_grants AS grant WHERE grant.id=tool_access.grant_id
            AND (?2 IS NULL OR grant.subject=?2)
            AND NOT EXISTS (SELECT 1 FROM app_permissions AS p WHERE p.app=tool_access.app AND p.subject=grant.subject)
         )",
        params![app, subject],
    )?;
    db.execute(
        "DELETE FROM grant_app_access
         WHERE (?1 IS NULL OR app=?1) AND EXISTS (
            SELECT 1 FROM agent_grants AS grant WHERE grant.id=grant_app_access.grant_id
            AND (?2 IS NULL OR grant.subject=?2)
            AND NOT EXISTS (SELECT 1 FROM app_permissions AS p WHERE p.app=grant_app_access.app AND p.subject=grant.subject)
         )",
        params![app, subject],
    )?;
    db.execute(
        "DELETE FROM deploy_tokens
         WHERE (?1 IS NULL OR app=?1) AND (?2 IS NULL OR subject=?2)
         AND NOT EXISTS (SELECT 1 FROM app_permissions AS p WHERE p.app=deploy_tokens.app
             AND p.subject=deploy_tokens.subject AND p.editor=1)",
        params![app, subject],
    )?;
    Ok(())
}

mod review;
pub(super) mod web;

#[cfg(test)]
mod review_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use zeroize::Zeroizing;

    use crate::access::{
        AgentPermissions, Caller, GrantScope, Slot, SlotScope, ToolAccess, Transport, VaultKey,
    };

    use super::*;

    pub(super) fn browser(
        users: &users::Users,
        invite: users::Invite,
        now: i64,
    ) -> (Principal, Zeroizing<String>) {
        let enrollment = users.enroll(&invite.subject, &invite.token, now).unwrap();
        let session = users
            .sign_in(&invite.subject, &enrollment.sign_in_key, now)
            .unwrap();
        (
            users.browser_principal(&session.token, now).unwrap(),
            session.token,
        )
    }

    #[test]
    fn member_access_explains_direct_group_and_everyone_without_disclosing_a_directory() {
        let profile = tempfile::tempdir().unwrap();
        let users = users::Users::open(profile.path()).unwrap();
        let accounts = Accounts::open(profile.path()).unwrap();
        let now = users::now_secs();
        let (operator, _) = browser(
            &users,
            users.provision_operator("Operator", now).unwrap(),
            now,
        );
        let (member, _) = browser(
            &users,
            users.invite_member(&operator, "Reader", now).unwrap(),
            now,
        );
        let (owner, _) = browser(
            &users,
            users.invite_member(&operator, "Editor", now).unwrap(),
            now,
        );
        let group = accounts.create_group(&operator, "Design").unwrap();
        accounts
            .set_group_member(&operator, &group.id, member.subject(), true, None)
            .unwrap();
        for (app, actor) in [("notes", &operator), ("private", &owner)] {
            accounts.register_app(app, actor).unwrap();
            let inspect = || {
                accounts
                    .member_access(actor, app, member.subject())
                    .unwrap()
            };
            assert!(
                accounts
                    .member_access(&member, app, member.subject())
                    .is_err()
            );
            assert!(accounts.member_access(actor, app, "unknown").is_err());
            assert!(inspect().effective.is_none());
            accounts
                .set_role(app, actor, &member, Some(AppRole::User))
                .unwrap();
            accounts
                .set_group_role(actor, app, &group.id, Some(AppRole::Editor), None)
                .unwrap();
            accounts.share_with_everyone(actor, app, true).unwrap();
            let access = inspect();
            assert_eq!(access.direct, Some(AppRole::User));
            assert_eq!(access.effective, Some(AppRole::Editor));
            assert_eq!(
                access.groups[0].name.as_deref(),
                (app == "notes").then_some("Design")
            );
            accounts.set_role(app, actor, &member, None).unwrap();
            assert!(inspect().direct.is_none());
            assert_eq!(inspect().effective, Some(AppRole::Editor));
            assert!(accounts.can_edit(app, &member).unwrap());
            accounts
                .set_group_role(actor, app, &group.id, None, None)
                .unwrap();
            assert!(inspect().everyone);
            assert_eq!(inspect().effective, Some(AppRole::User));
            assert!(!accounts.can_edit(app, &member).unwrap());
            accounts.share_with_everyone(actor, app, false).unwrap();
            assert!(inspect().effective.is_none());
            assert!(!accounts.can_use(app, &member).unwrap());
        }
    }

    #[test]
    fn effective_group_roles_recheck_provider_links_and_old_exact_grants() {
        let dir = tempfile::tempdir().unwrap();
        let users = users::Users::open(dir.path()).unwrap();
        let accounts = Accounts::open(dir.path()).unwrap();
        let now = users::now_secs();
        let (operator, operator_session) = browser(
            &users,
            users.provision_operator("Operator", now).unwrap(),
            now,
        );
        let (member, _) = browser(
            &users,
            users.invite_member(&operator, "Maintainer", now).unwrap(),
            now,
        );
        accounts.register_app("ledger", &operator).unwrap();
        accounts
            .unlock(VaultKey::new(Zeroizing::new([1; 32])))
            .unwrap();
        let group = accounts.create_group(&operator, "Finance").unwrap();
        let readers = accounts.create_group(&operator, "Readers").unwrap();
        assert!(accounts.create_group(&member, "Unauthorized").is_err());
        assert!(!accounts.can_use("ledger", &member).unwrap());
        accounts
            .set_group_member(&operator, &group.id, member.subject(), true, None)
            .unwrap();
        accounts
            .set_group_role(&operator, "ledger", &group.id, Some(AppRole::Editor), None)
            .unwrap();
        assert!(accounts.can_edit("ledger", &member).unwrap());
        assert_eq!(accounts.visible_apps(&member).unwrap(), ["ledger"]);
        assert!(
            accounts
                .set_group_role(&member, "ledger", &group.id, Some(AppRole::User), None)
                .is_err()
        );

        let tool = ToolAccess {
            app: "ledger".into(),
            tool: "record".into(),
        };
        let audience = "https://runtap.test/mcp";
        let grant = |transport| {
            let issued = accounts
                .issue_agent_grant(
                    &member,
                    audience,
                    transport,
                    GrantScope {
                        app_tools: &[],
                        tools: std::slice::from_ref(&tool),
                        connector_revisions: &[],
                        permissions: AgentPermissions::default(),
                    },
                    Duration::from_secs(60),
                )
                .unwrap();
            accounts
                .authenticate_agent(issued.token(), audience, transport)
                .unwrap()
        };
        let http = grant(Transport::Http);
        let stdio = grant(Transport::Stdio);
        let issued = accounts
            .issue_workspace(&member, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let agent = accounts
            .authenticate_agent(issued.token(), audience, Transport::Http)
            .unwrap();
        accounts
            .grant_workspace_tools(
                &agent,
                &member,
                ("ledger", "one"),
                &["record".into()],
                true,
                None,
            )
            .unwrap();
        let maintenance = || accounts.workspace_editor(&agent, "ledger").unwrap();
        let record = || {
            accounts
                .workspace_covers(&agent, "ledger", "one", &["record"], false)
                .unwrap()
        };
        assert!(maintenance() && record());
        assert_eq!(
            accounts.agent_tools(&http).unwrap(),
            std::slice::from_ref(&tool)
        );
        assert_eq!(
            accounts.agent_tools(&stdio).unwrap(),
            std::slice::from_ref(&tool)
        );
        assert!(
            accounts
                .require_agent_tool(&http, "ledger", "list")
                .is_err()
        );

        let slot = Slot {
            name: "reports",
            oauth_origin: None,
            provider: "https://provider.test",
            scope: SlotScope::App,
            many: false,
        };
        let account = accounts
            .create_account(&member, slot.provider, "Mentions", b"fixture-token")
            .unwrap();
        accounts
            .link("ledger", &member, &slot, Some(&account.id))
            .unwrap();
        assert_eq!(
            accounts
                .resolve("ledger", Caller::Background, &slot)
                .unwrap()
                .broker_secret(),
            b"fixture-token"
        );

        accounts
            .set_group_role(&operator, "ledger", &readers.id, Some(AppRole::User), None)
            .unwrap();
        accounts
            .set_group_member(&operator, &readers.id, member.subject(), true, None)
            .unwrap();
        accounts
            .set_group_member(&operator, &group.id, member.subject(), false, None)
            .unwrap();
        assert!(accounts.can_use("ledger", &member).unwrap());
        assert!(!accounts.can_edit("ledger", &member).unwrap());
        assert!(!maintenance() && record());
        assert!(matches!(
            accounts.resolve("ledger", Caller::Background, &slot),
            Err(AccountError::MissingLink)
        ));
        assert!(
            accounts
                .require_agent_tool(&http, "ledger", "record")
                .is_ok()
        );

        let removal = accounts.group_removal(&operator, &readers.id).unwrap();
        accounts
            .remove_group(&operator, &readers.id, Some(&removal.revision))
            .unwrap();
        assert!(accounts.visible_apps(&member).unwrap().is_empty());
        assert!(accounts.agent_tools(&http).unwrap().is_empty());
        assert!(!maintenance() && !record());
        assert!(
            accounts
                .require_agent_tool(&stdio, "ledger", "record")
                .is_err()
        );
        accounts
            .set_group_member(&operator, &group.id, member.subject(), true, None)
            .unwrap();
        assert!(accounts.can_edit("ledger", &member).unwrap());
        assert!(maintenance() && !record());
        assert!(
            accounts
                .require_agent_tool(&http, "ledger", "record")
                .is_err()
        );
        assert!(matches!(
            accounts.resolve("ledger", Caller::Background, &slot),
            Err(AccountError::MissingLink)
        ));

        users
            .revoke_member(&operator, member.subject(), now)
            .unwrap();
        assert!(!accounts.can_use("ledger", &member).unwrap());
        assert!(accounts.groups(&operator).unwrap()[0].members.is_empty());
        users.sign_out(&operator_session).unwrap();
        assert!(accounts.create_group(&operator, "After sign-out").is_err());
    }
}
