use std::collections::BTreeSet;

use rusqlite::params;
use serde::Serialize;

use super::{
    Accounts, AgentPermissions, AppToolMode, AppToolScope, Principal, Result, ToolAccess, now,
    renewal,
};

#[derive(Serialize)]
pub(crate) struct GrantSummary {
    #[serde(skip)]
    versions: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    needs_review: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    unverified: BTreeSet<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) workspace: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    maintenance: Vec<String>,
    pub(super) id: String,
    transport: String,
    audience: String,
    expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_at: Option<i64>,
    client: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    automatic: bool,
    pub(super) tools: Vec<ToolAccess>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    app_tools: Vec<AppToolScope>,
    permissions: AgentPermissions,
}

impl GrantSummary {
    pub(crate) fn check_versions(
        &mut self,
        mut active: impl FnMut(&str) -> std::result::Result<Option<String>, ()>,
    ) {
        for (app, version) in &self.versions {
            match active(app) {
                Ok(current) if current.as_ref() == Some(version) => continue,
                Ok(_) => self.needs_review.insert(app.clone()),
                Err(()) => self.unverified.insert(app.clone()),
            };
        }
        self.tools.retain(|tool| {
            !self.needs_review.contains(&tool.app) && !self.unverified.contains(&tool.app)
        });
    }
}

impl Accounts {
    pub(crate) fn active_grants(&self, principal: &Principal) -> Result<Vec<GrantSummary>> {
        let db = self.db()?;
        if !crate::access::users::user_active(&db, principal.subject())? {
            return Ok(Vec::new());
        }
        let mut query = db.prepare(
            "SELECT g.id,g.transport,g.audience,g.expires_at,t.app,t.tool,
                    g.schedule,g.read,g.subscribe,c.name AS client,t.mode,
                    EXISTS(SELECT 1 FROM workspace_grants w WHERE w.grant_id=g.id) AS workspace,
                    CASE WHEN c.registration IS NULL THEN c.id END AS client_id,
                    wa.version,c.registration IS NOT NULL AS automatic
             FROM agent_grants g
             LEFT JOIN oauth_grant_sessions s ON s.grant_id=g.id
             LEFT JOIN oauth_clients c ON c.id=s.client_id
             LEFT JOIN agent_tool_scope t ON t.grant_id=g.id AND EXISTS(SELECT 1 FROM app_permissions AS allowed WHERE allowed.app=t.app AND allowed.subject=g.subject)
             LEFT JOIN workspace_apps wa ON wa.grant_id=g.id AND wa.app=t.app
             WHERE g.subject=?1 AND g.expires_at>?2
             ORDER BY g.expires_at DESC,g.id,t.app,t.tool",
        )?;
        let mut maintenance = db.prepare_cached(
            "SELECT w.app FROM workspace_apps w WHERE w.grant_id=?1 AND w.maintenance=1
             AND EXISTS (SELECT 1 FROM app_permissions p WHERE p.app=w.app AND p.subject=?2 AND p.editor=1)
             ORDER BY w.app",
        )?;
        let mut rows = query.query(params![principal.subject(), now()])?;
        let mut grants: Vec<GrantSummary> = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get("id")?;
            if grants.last().is_none_or(|grant| grant.id != id) {
                let expires_at = row.get("expires_at")?;
                let workspace = row.get("workspace")?;
                let client: Option<String> = row.get("client")?;
                grants.push(GrantSummary {
                    versions: Default::default(),
                    needs_review: Default::default(),
                    unverified: Default::default(),
                    workspace,
                    maintenance: if workspace {
                        maintenance
                            .query_map(params![id, principal.subject()], |row| {
                                row.get::<_, String>("app")
                            })?
                            .collect::<rusqlite::Result<_>>()?
                    } else {
                        Vec::new()
                    },
                    id,
                    transport: row.get("transport")?,
                    audience: row.get("audience")?,
                    expires_at,
                    approved_at: client
                        .as_ref()
                        .map(|_| expires_at - renewal::CONNECTION_TTL_MS),
                    client,
                    client_id: row.get("client_id")?,
                    automatic: row.get("automatic")?,
                    tools: Vec::new(),
                    app_tools: Vec::new(),
                    permissions: AgentPermissions {
                        schedule: row.get("schedule")?,
                        read: row.get("read")?,
                        subscribe: row.get("subscribe")?,
                    },
                });
            }
            if let Some(app) = row.get::<_, Option<String>>("app")?
                && let Some(grant) = grants.last_mut()
            {
                if let Some(version) = row.get("version")? {
                    grant.versions.insert(app.clone(), version);
                }
                if let Some(mode) = row.get("mode")? {
                    grant.app_tools.push(AppToolScope {
                        app,
                        mode: AppToolMode::read(mode)?,
                    });
                } else {
                    grant.tools.push(ToolAccess {
                        app,
                        tool: row.get("tool")?,
                    });
                }
            }
        }
        Ok(grants)
    }
}
