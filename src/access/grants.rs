mod renewal;
mod summary;
pub(crate) use renewal::CONNECTION_TTL_MS;
pub(super) use renewal::{OAuthTokens, RefreshOutcome};

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, UNIX_EPOCH},
};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{AccountError, Accounts, AppToolMode, AppToolScope, Principal, digest, random_secret};

type Result<T> = std::result::Result<T, AccountError>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Http,
    Stdio,
}

impl Transport {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Stdio => "stdio",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolAccess {
    pub app: String,
    pub tool: String,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentPermissions {
    pub schedule: bool,
    pub read: bool,
    pub subscribe: bool,
}

#[derive(Clone, Copy)]
pub enum AgentPermission {
    Schedule,
    ReadRun,
    SubscribeEvents,
}

impl AgentPermission {
    fn column(self) -> i32 {
        match self {
            Self::Schedule => 0,
            Self::ReadRun => 1,
            Self::SubscribeEvents => 2,
        }
    }
}

#[derive(Default)]
pub struct GrantScope<'a> {
    pub tools: &'a [ToolAccess],
    pub app_tools: &'a [AppToolScope],
    pub connector_revisions: &'a [(String, i64)],
    pub permissions: AgentPermissions,
}

pub struct IssuedGrant {
    pub id: String,
    token: Zeroizing<String>,
}

impl IssuedGrant {
    pub fn token(&self) -> &str {
        &self.token
    }
}

#[derive(Clone)]
pub struct AuthorizedAgent {
    grant: String,
    caller: Principal,
    selection: BTreeMap<String, String>,
}

impl AuthorizedAgent {
    pub(crate) fn select_account(&self, app: &str, account: &str) -> Self {
        self.select_accounts(BTreeMap::from([(app.into(), account.into())]))
    }

    pub(crate) fn select_accounts(&self, selection: BTreeMap<String, String>) -> Self {
        Self {
            selection,
            ..self.clone()
        }
    }

    pub(crate) fn selected_account(&self, app: &str) -> Option<&str> {
        self.selection.get(app).map(String::as_str)
    }

    pub fn principal(&self) -> &Principal {
        &self.caller
    }

    pub fn grant_id(&self) -> &str {
        &self.grant
    }
}

pub(super) const SCHEMAS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS agent_grants (
                id TEXT PRIMARY KEY NOT NULL, token_hash BLOB UNIQUE NOT NULL,
                subject TEXT NOT NULL, audience TEXT NOT NULL, transport TEXT NOT NULL,
                expires_at INTEGER NOT NULL, schedule INTEGER NOT NULL CHECK(schedule IN (0,1)),
                read INTEGER NOT NULL CHECK(read IN (0,1)),
                subscribe INTEGER NOT NULL CHECK(subscribe IN (0,1))
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS agent_grants_by_subject ON agent_grants(subject,expires_at);
             CREATE TABLE IF NOT EXISTS workspace_grants (
                grant_id TEXT PRIMARY KEY NOT NULL REFERENCES agent_grants(id) ON DELETE CASCADE
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS workspace_apps (
                grant_id TEXT NOT NULL REFERENCES workspace_grants(grant_id) ON DELETE CASCADE,
                app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
                version TEXT NOT NULL, maintenance INTEGER NOT NULL,
                PRIMARY KEY(grant_id,app)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS tool_access (
                grant_id TEXT NOT NULL REFERENCES agent_grants(id) ON DELETE CASCADE,
                app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
                tool TEXT NOT NULL, PRIMARY KEY(grant_id,app,tool)
             ) WITHOUT ROWID;",
    renewal::SCHEMA,
    super::tool_scope::SCHEMA,
];

impl Accounts {
    pub fn issue_agent_grant(
        &self,
        caller: &Principal,
        audience: &str,
        transport: Transport,
        scope: GrantScope<'_>,
        ttl: Duration,
    ) -> Result<IssuedGrant> {
        if ttl.is_zero() || ttl > Duration::from_secs(30 * 24 * 60 * 60) {
            return Err(AccountError::Invalid);
        }
        self.write(|tx| {
            let grant = write_agent_grant(
                tx,
                caller,
                audience,
                transport,
                Some(scope),
                now() + ttl.as_millis() as i64,
            )?;
            Ok(grant)
        })
    }

    pub(crate) fn issue_workspace(
        &self,
        caller: &Principal,
        audience: &str,
        transport: Transport,
        ttl: Duration,
    ) -> Result<IssuedGrant> {
        if ttl.is_zero() || ttl > Duration::from_secs(30 * 24 * 60 * 60) {
            return Err(AccountError::Invalid);
        }
        self.write(|tx| {
            write_agent_grant(
                tx,
                caller,
                audience,
                transport,
                None,
                now() + ttl.as_millis() as i64,
            )
        })
    }

    pub(crate) fn workspace_allowed(&self, actor: &AuthorizedAgent) -> Result<bool> {
        let db = self.db()?;
        require_current_principal(&db, &actor.caller)?;
        workspace_current(&db, actor)
    }

    pub(crate) fn workspace_info(&self, actor: &AuthorizedAgent) -> Result<serde_json::Value> {
        let db = self.db()?;
        if !workspace_current(&db, actor)? {
            return Err(AccountError::Forbidden);
        }
        Ok(db.query_row(
            "SELECT g.id,g.transport,g.expires_at,c.name
             FROM agent_grants g
             LEFT JOIN oauth_grant_sessions s ON s.grant_id=g.id
             LEFT JOIN oauth_clients c ON c.id=s.client_id
             WHERE g.id=?1",
            [actor.grant_id()],
            |row| {
                Ok(serde_json::json!({
                    "id": row.get::<_, String>(0)?,
                    "transport": row.get::<_, String>(1)?,
                    "expires_at": row.get::<_, i64>(2)?,
                    "client": row.get::<_, Option<String>>(3)?,
                }))
            },
        )?)
    }

    pub(crate) fn check_workspace_version(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        version: &str,
    ) -> Result<()> {
        let db = self.db()?;
        let valid: bool = db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM workspace_grants WHERE grant_id=?1)
             OR EXISTS(SELECT 1 FROM workspace_apps WHERE grant_id=?1 AND app=?2 AND version=?3)",
            params![actor.grant_id(), app, version],
            |r| r.get(0),
        )?;
        valid.then_some(()).ok_or(AccountError::Forbidden)
    }

    pub(crate) fn workspace_covers(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        version: &str,
        tools: &[&str],
        edit: bool,
    ) -> Result<bool> {
        let granted = self.workspace_tools(actor, app, version, edit)?;
        Ok(!tools.is_empty() && tools.iter().all(|tool| granted.contains(*tool)))
    }

    pub(crate) fn workspace_tools(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        version: &str,
        edit: bool,
    ) -> Result<BTreeSet<String>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        if !workspace_current(&tx, actor)?
            || !super::accounts::can_use(&tx, app, actor.principal().subject(), edit)?
        {
            return Ok(BTreeSet::new());
        }
        let mut query = tx.prepare(
            "SELECT t.tool FROM workspace_apps w JOIN tool_access t USING(grant_id,app)
             WHERE w.grant_id=?1 AND w.app=?2 AND w.version=?3 AND (w.maintenance OR NOT ?4)",
        )?;
        Ok(query
            .query_map(params![actor.grant_id(), app, version, edit], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn workspace_editor(&self, actor: &AuthorizedAgent, app: &str) -> Result<bool> {
        let db = self.db()?;
        Ok(workspace_current(&db,actor)? && super::accounts::can_use(&db,app,actor.principal().subject(),true)?
            && db.query_row("SELECT EXISTS(SELECT 1 FROM workspace_apps WHERE grant_id=?1 AND app=?2 AND maintenance=1)",params![actor.grant_id(),app],|r|r.get(0))?)
    }

    pub(crate) fn check_workspace_capacity(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        tools: &[String],
    ) -> Result<()> {
        let (current, _) = self.agent_scope(actor)?;
        if current
            .iter()
            .filter(|t| t.app != app || !tools.contains(&t.tool))
            .count()
            + tools.len()
            > 256
        {
            return Err(AccountError::Invalid);
        }
        Ok(())
    }

    pub(crate) fn grant_workspace_tools(
        &self,
        actor: &AuthorizedAgent,
        reviewer: &Principal,
        target: (&str, &str),
        tools: &[String],
        edit: bool,
        personal: Option<(&crate::runner::Manifest, &super::AccountSelection)>,
    ) -> Result<()> {
        let (app, version) = target;
        self.write(|tx| {
            require_current_principal(tx, reviewer)?;
            if actor.principal().subject() != reviewer.subject() || !workspace_current(tx, actor)? {
                return Err(AccountError::Forbidden);
            }
            if !super::accounts::can_use(tx,app,reviewer.subject(),edit)? {return Err(AccountError::Forbidden);}
            if let Some((manifest, selection)) = personal {
                let options = Self::account_options(tx, actor, app, manifest)?
                    .ok_or(AccountError::StaleApproval)?;
                if selection.revision != options.revision || !selection.ids.iter().all(|id| options.choices.iter().any(|option| &option.id == id)) {
                    return Err(AccountError::StaleApproval);
                }
                let additions = selection.ids.iter().map(|account| super::ConnectionAccount { app:app.to_owned(), account:account.clone() }).collect::<Vec<_>>();
                super::account_policy::add_selection(tx, reviewer, actor.grant_id(), &additions)?;
            }
            tx.execute("DELETE FROM tool_access WHERE grant_id=?1 AND app=?2 AND EXISTS(SELECT 1 FROM workspace_apps
                WHERE grant_id=?1 AND app=?2 AND version<>?3)",params![actor.grant_id(),app,version])?;
            tx.execute("INSERT INTO workspace_apps VALUES (?1,?2,?3,?4)
                ON CONFLICT(grant_id,app) DO UPDATE SET version=excluded.version,maintenance=max(maintenance,excluded.maintenance)",
                params![actor.grant_id(),app,version,edit])?;
            for tool in tools {
                validate_tool_scope(
                    tx,
                    reviewer,
                    &ToolAccess {
                        app: app.to_owned(),
                        tool: tool.clone(),
                    },
                    &[],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO tool_access VALUES (?1,?2,?3)",
                    params![actor.grant, app, tool],
                )?;
            }
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM tool_access WHERE grant_id=?1",
                [&actor.grant],
                |r| r.get(0),
            )?;
            if count > 256 {
                return Err(AccountError::Invalid);
            }
            Ok(())
        })
    }

    pub fn authenticate_agent(
        &self,
        token: &str,
        audience: &str,
        transport: Transport,
    ) -> Result<AuthorizedAgent> {
        if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(AccountError::Forbidden);
        }
        let db = self.db()?;
        let agent = db
            .query_row(
                "SELECT g.id, g.subject FROM agent_grants g
                 WHERE g.id IN (
                    SELECT grant_id FROM oauth_grant_sessions WHERE access_hash=?1 AND access_expires_at>?4
                    UNION ALL
                    SELECT id FROM agent_grants WHERE token_hash=?1
                       AND NOT EXISTS (SELECT 1 FROM oauth_grant_sessions WHERE grant_id=agent_grants.id)
                 ) AND g.audience=?2 AND g.transport=?3 AND g.expires_at>?4",
                params![
                    digest(token.as_bytes()),
                    audience,
                    transport.as_str(),
                    now()
                ],
                |row| {
                    Ok(AuthorizedAgent {
                        grant: row.get(0)?,
                        selection: BTreeMap::new(),
                        caller: Principal::new(row.get(1)?),
                    })
                },
            )
            .optional()?
            .ok_or(AccountError::Forbidden)?;
        require_current_principal(&db, &agent.caller)?;
        Ok(agent)
    }

    #[cfg(test)]
    pub fn agent_tools(&self, agent: &AuthorizedAgent) -> Result<Vec<ToolAccess>> {
        self.agent_scope(agent).map(|(tools, _)| tools)
    }

    pub(crate) fn agent_scope(
        &self,
        agent: &AuthorizedAgent,
    ) -> Result<(Vec<ToolAccess>, Vec<AppToolScope>)> {
        let db = self.db()?;
        if !super::users::user_active(&db, agent.caller.subject())? {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut stmt = db.prepare(
            "SELECT t.app,t.tool,t.mode FROM agent_tool_scope t
             JOIN agent_grants g ON g.id=t.grant_id
             WHERE g.id=?1 AND g.subject=?2 AND expires_at>?3
             AND EXISTS(SELECT 1 FROM app_permissions AS p WHERE p.app=t.app AND p.subject=g.subject) ORDER BY t.app,t.tool",
        )?;
        let mut rows = stmt.query(params![agent.grant, agent.caller.subject(), now()])?;
        let mut tools = Vec::new();
        let mut app_tools = Vec::new();
        while let Some(row) = rows.next()? {
            let app = row.get(0)?;
            if let Some(mode) = row.get(2)? {
                app_tools.push(AppToolScope {
                    app,
                    mode: AppToolMode::read(mode)?,
                });
            } else {
                tools.push(ToolAccess {
                    app,
                    tool: row.get(1)?,
                });
            }
        }
        Ok((tools, app_tools))
    }

    #[cfg(test)]
    pub fn require_agent_tool(&self, agent: &AuthorizedAgent, app: &str, tool: &str) -> Result<()> {
        self.check_agent_tool(agent, app, tool, Some(false))
    }

    pub(crate) fn check_agent_tool(
        &self,
        agent: &AuthorizedAgent,
        app: &str,
        tool: &str,
        read_only: Option<bool>,
    ) -> Result<()> {
        let db = self.db()?;
        require_tool(&db, agent, app, tool, read_only)
    }

    pub fn require_agent_permission(
        &self,
        agent: &AuthorizedAgent,
        access: AgentPermission,
    ) -> Result<i64> {
        let db = self.db()?;
        require_permission(&db, agent, access)
    }

    pub(crate) fn resume_workspace(
        &self,
        owner: &Principal,
        grant: String,
    ) -> Result<AuthorizedAgent> {
        let actor = AuthorizedAgent {
            grant,
            selection: BTreeMap::new(),
            caller: Principal::new(owner.subject().to_owned()),
        };
        if !self.workspace_allowed(&actor)? {
            return Err(AccountError::Forbidden);
        }
        Ok(actor)
    }

    pub(crate) fn resume_agent(
        &self,
        owner: &Principal,
        grant: &str,
        app: &str,
        tool: &str,
    ) -> Result<AuthorizedAgent> {
        let actor = AuthorizedAgent {
            grant: grant.to_owned(),
            selection: BTreeMap::new(),
            caller: Principal::new(owner.subject().to_owned()),
        };
        self.check_agent_tool(&actor, app, tool, None)?;
        Ok(actor)
    }

    pub(crate) fn resume_event_agent(
        &self,
        owner: String,
        grant: String,
    ) -> Result<AuthorizedAgent> {
        let actor = AuthorizedAgent {
            grant,
            selection: BTreeMap::new(),
            caller: Principal::new(owner),
        };
        self.require_agent_permission(&actor, AgentPermission::SubscribeEvents)?;
        Ok(actor)
    }

    pub fn revoke_agent(&self, principal: &Principal, grant: &str) -> Result<()> {
        let deleted = self.db()?.execute(
            "DELETE FROM agent_grants WHERE id=?1 AND subject=?2",
            params![grant, principal.subject()],
        )?;
        (deleted == 1).then_some(()).ok_or(AccountError::Forbidden)
    }
}

pub(super) fn require_permission(
    db: &rusqlite::Connection,
    agent: &AuthorizedAgent,
    access: AgentPermission,
) -> Result<i64> {
    db.query_row(
        "SELECT g.expires_at FROM agent_grants g
             WHERE g.id=?1 AND g.subject=?2 AND g.expires_at>?3
                AND CASE ?4 WHEN 0 THEN g.schedule WHEN 1 THEN g.read ELSE g.subscribe END",
        params![agent.grant, agent.caller.subject(), now(), access.column()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(AccountError::Forbidden)
}

pub(super) fn require_tool(
    db: &rusqlite::Connection,
    agent: &AuthorizedAgent,
    app: &str,
    tool: &str,
    read_only: Option<bool>,
) -> Result<()> {
    let approved: bool = db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agent_grants g
             WHERE g.id=?1 AND g.subject=?2 AND g.expires_at>?5 AND coalesce(
                 (SELECT a.mode='all' OR ?6 IS NULL OR ?6 FROM grant_app_access a
                  WHERE a.grant_id=g.id AND a.app=?3),
                 EXISTS(SELECT 1 FROM tool_access t WHERE t.grant_id=g.id AND t.app=?3 AND t.tool=?4)
             )
         )",
        params![agent.grant, agent.caller.subject(), app, tool, now(), read_only],
        |row| row.get(0),
    )?;
    if approved && super::accounts::can_use(db, app, agent.caller.subject(), false)? {
        return Ok(());
    }
    Err(AccountError::Forbidden)
}

pub(super) fn workspace_current(
    db: &rusqlite::Connection,
    actor: &AuthorizedAgent,
) -> Result<bool> {
    Ok(workspace_active(
        db,
        actor.grant_id(),
        actor.principal().subject(),
    )?)
}

pub(super) fn workspace_active(
    db: &rusqlite::Connection,
    grant: &str,
    subject: &str,
) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_grants w JOIN agent_grants g ON g.id=w.grant_id
             WHERE g.id=?1 AND g.subject=?2 AND g.expires_at>?3)",
        params![grant, subject, now()],
        |r| r.get(0),
    )
}

fn write_agent_grant(
    db: &rusqlite::Connection,
    caller: &Principal,
    audience: &str,
    transport: Transport,
    scope: Option<GrantScope<'_>>,
    expires_at: i64,
) -> Result<IssuedGrant> {
    let workspace = scope.is_none();
    let GrantScope {
        tools,
        app_tools,
        connector_revisions,
        permissions,
    } = scope.unwrap_or_default();
    let count = tools.len() + app_tools.len();
    if audience.is_empty() || audience.len() > 512 || (!workspace && !(1..=256).contains(&count)) {
        return Err(AccountError::Invalid);
    }
    let scopes = tools.iter().collect::<BTreeSet<_>>();
    let mode_apps = app_tools
        .iter()
        .map(|scope| scope.app.as_str())
        .collect::<BTreeSet<_>>();
    if mode_apps.len() != app_tools.len()
        || scopes
            .iter()
            .any(|tool| mode_apps.contains(tool.app.as_str()))
    {
        return Err(AccountError::Invalid);
    }
    require_current_principal(db, caller)?;
    for entry in &scopes {
        validate_tool_scope(db, caller, entry, connector_revisions)?;
    }
    for mode in app_tools {
        mode.validate(db, caller, connector_revisions)?;
    }
    let id = random_secret().map_err(|_| AccountError::Store)?;
    let token = Zeroizing::new(random_secret().map_err(|_| AccountError::Store)?);
    let token_hash = digest(token.as_bytes());
    db.execute(
        "INSERT INTO agent_grants VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            token_hash,
            caller.subject(),
            audience,
            transport.as_str(),
            expires_at,
            permissions.schedule,
            permissions.read,
            permissions.subscribe
        ],
    )?;
    for entry in scopes {
        db.execute(
            "INSERT INTO tool_access VALUES (?1,?2,?3)",
            params![id, entry.app, entry.tool],
        )?;
    }
    for scope in app_tools {
        db.execute(
            "INSERT INTO grant_app_access VALUES (?1,?2,?3)",
            params![id, scope.app, scope.mode.as_str()],
        )?;
    }
    if workspace {
        db.execute("INSERT INTO workspace_grants VALUES (?1)", [&id])?;
    }
    Ok(IssuedGrant { id, token })
}

pub(super) fn validate_tool_scope(
    db: &rusqlite::Connection,
    caller: &Principal,
    entry: &ToolAccess,
    connector_revisions: &[(String, i64)],
) -> Result<()> {
    if crate::remote::connector_id(&entry.app) {
        let expected = connector_revisions
            .iter()
            .find(|(id, _)| id == &entry.app)
            .ok_or(AccountError::Forbidden)?;
        let current: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_connectors r WHERE r.app=?1 AND r.revision=?2
                   AND EXISTS(SELECT 1 FROM json_each(r.tools) t WHERE json_extract(t.value,'$.name')=?3))",
                params![entry.app, expected.1, entry.tool], |row| row.get(0),
            )?;
        if !current {
            return Err(AccountError::Forbidden);
        }
    }
    if entry.tool.is_empty() || entry.tool.len() > 128 {
        return Err(AccountError::Invalid);
    }
    if !super::accounts::can_use(db, &entry.app, caller.subject(), false)? {
        return Err(AccountError::Forbidden);
    }
    Ok(())
}

pub(super) fn require_current_principal(
    db: &rusqlite::Connection,
    caller: &Principal,
) -> Result<()> {
    (super::users::user_active(db, caller.subject())? && caller.session_current(db)?)
        .then_some(())
        .ok_or(AccountError::Forbidden)
}

pub(super) fn now() -> i64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::AppRole;

    #[test]
    fn workspace_consent_requires_one_current_version_with_every_tool() {
        let home = tempfile::tempdir().unwrap();
        let db = Accounts::open(home.path()).unwrap();
        let user = crate::access::users::fixture_principal(home.path(), "owner");
        db.register_app("journal", &user).unwrap();
        let url = "https://runtap.example/mcp";
        let grant = db
            .issue_workspace(&user, url, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let agent = db
            .authenticate_agent(grant.token(), url, Transport::Http)
            .unwrap();
        let covers = |version: &str, tools: &[&str], edit: bool| {
            db.workspace_covers(&agent, "journal", version, tools, edit)
                .unwrap()
        };
        let approve = |version: &str, name: &str, edit: bool| {
            db.grant_workspace_tools(
                &agent,
                &user,
                ("journal", version),
                &[name.to_owned()],
                edit,
                None,
            )
            .unwrap()
        };
        assert!(!covers("one", &["record"], false));
        approve("one", "record", false);
        assert!(covers("one", &["record"], false));
        assert!(!covers("one", &["record"], true));
        assert!(!covers("one", &["record", "erase"], false));
        approve("two", "list", true);
        assert!(!covers("one", &["record"], false));
        assert!(!covers("two", &["record"], false));
        assert!(covers("two", &["list"], true));
        db.revoke_agent(&user, &grant.id).unwrap();
        assert!(!covers("two", &["list"], false));
    }

    #[test]
    fn workspace_discovery_is_explicit_and_revocable_without_installed_apps() {
        let profile = tempfile::tempdir().unwrap();
        let db = Accounts::open(profile.path()).unwrap();
        let owner = crate::access::users::fixture_principal(profile.path(), "owner");
        let audience = "https://runtap.example/mcp";
        let ttl = Duration::from_secs(60);
        assert!(
            db.issue_agent_grant(
                &owner,
                audience,
                Transport::Http,
                GrantScope::default(),
                ttl
            )
            .is_err()
        );
        let grant = db
            .issue_workspace(&owner, audience, Transport::Http, ttl)
            .unwrap();
        let actor = db
            .authenticate_agent(grant.token(), audience, Transport::Http)
            .unwrap();
        assert!(db.workspace_allowed(&actor).unwrap());
        assert!(db.active_grants(&owner).unwrap()[0].workspace);
        assert!(db.agent_tools(&actor).unwrap().is_empty());
        assert!(
            db.require_agent_permission(&actor, AgentPermission::Schedule)
                .is_err()
        );
        db.revoke_agent(&owner, &grant.id).unwrap();
        assert!(!db.workspace_allowed(&actor).unwrap());
    }

    #[test]
    fn browser_lists_only_own_active_grants_and_current_scopes() {
        let profile = tempfile::tempdir().unwrap();
        let accounts = Accounts::open(profile.path()).unwrap();
        let owner = crate::access::users::fixture_principal(profile.path(), "owner");
        let member = crate::access::users::fixture_principal(profile.path(), "member");
        accounts.register_app("notes", &owner).unwrap();
        accounts
            .set_role("notes", &owner, &member, Some(AppRole::User))
            .unwrap();
        let tools = [ToolAccess {
            app: "notes".to_owned(),
            tool: "read".to_owned(),
        }];
        let audience = "https://runtap.example/mcp";
        let owner_grant = accounts
            .issue_agent_grant(
                &owner,
                audience,
                Transport::Http,
                GrantScope {
                    tools: &tools,
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let member_grant = accounts
            .issue_agent_grant(
                &member,
                audience,
                Transport::Http,
                GrantScope {
                    tools: &tools,
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let metadata = serde_json::to_value(accounts.active_grants(&member).unwrap()).unwrap();
        assert_eq!(metadata[0]["id"], member_grant.id);
        assert!(metadata[0].get("client_id").is_none());
        assert_eq!(metadata[0]["tools"][0]["tool"], "read");
        assert!(metadata[0].get("token").is_none());
        assert!(metadata[0].get("token_hash").is_none());
        assert_eq!(metadata.as_array().unwrap().len(), 1);
        assert_eq!(
            accounts.active_grants(&owner).unwrap()[0].id,
            owner_grant.id
        );
        assert!(accounts.revoke_agent(&owner, &member_grant.id).is_err());
        accounts.set_role("notes", &owner, &member, None).unwrap();
        assert!(accounts.active_grants(&member).unwrap()[0].tools.is_empty());
        accounts
            .db()
            .unwrap()
            .execute(
                "UPDATE agent_grants SET expires_at=0 WHERE id=?1",
                [&member_grant.id],
            )
            .unwrap();
        assert!(accounts.active_grants(&member).unwrap().is_empty());
    }

    #[test]
    fn token_scope_audience_transport_and_revocation_are_distinct() {
        let profile = tempfile::tempdir().unwrap();
        let db = Accounts::open(profile.path()).unwrap();
        let local = crate::access::users::fixture_principal(profile.path(), "local");
        let visitor = crate::access::users::fixture_principal(profile.path(), "visitor");
        db.register_app("ledger", &local).unwrap();
        db.set_role("ledger", &local, &visitor, Some(AppRole::User))
            .unwrap();
        let write = ToolAccess {
            app: "ledger".to_owned(),
            tool: "record".to_owned(),
        };
        let read = ToolAccess {
            app: "ledger".to_owned(),
            tool: "read".to_owned(),
        };
        let http = "https://runtap.example/mcp";
        let reader = db
            .issue_agent_grant(
                &visitor,
                http,
                Transport::Http,
                GrantScope {
                    tools: std::slice::from_ref(&read),
                    permissions: AgentPermissions {
                        schedule: false,
                        read: true,
                        ..AgentPermissions::default()
                    },
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let writer = db
            .issue_agent_grant(
                &visitor,
                http,
                Transport::Http,
                GrantScope {
                    tools: std::slice::from_ref(&write),
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let real = db
            .authenticate_agent(reader.token(), http, Transport::Http)
            .unwrap();
        let distinct = db
            .authenticate_agent(writer.token(), http, Transport::Http)
            .unwrap();
        assert_eq!(db.agent_tools(&real).unwrap(), [read]);
        assert_eq!(db.agent_tools(&distinct).unwrap(), [write]);
        db.require_agent_permission(&real, AgentPermission::ReadRun)
            .unwrap();
        assert!(
            db.require_agent_permission(&real, AgentPermission::Schedule)
                .is_err()
        );
        assert!(
            db.require_agent_permission(&distinct, AgentPermission::ReadRun)
                .is_err()
        );
        assert!(db.require_agent_tool(&real, "ledger", "record").is_err());
        assert!(
            db.authenticate_agent(reader.token(), http, Transport::Stdio)
                .is_err()
        );
        assert!(
            db.authenticate_agent(
                reader.token(),
                "https://elsewhere.invalid/mcp",
                Transport::Http
            )
            .is_err()
        );
        assert!(db.revoke_agent(&local, &reader.id).is_err());
        db.revoke_agent(&visitor, &reader.id).unwrap();
        assert!(
            db.authenticate_agent(reader.token(), http, Transport::Http)
                .is_err()
        );
        assert!(db.require_agent_tool(&real, "ledger", "read").is_err());
        db.set_role("ledger", &local, &visitor, None).unwrap();
        assert!(db.agent_tools(&distinct).unwrap().is_empty());
        assert!(
            db.require_agent_tool(&distinct, "ledger", "record")
                .is_err()
        );
    }
}
