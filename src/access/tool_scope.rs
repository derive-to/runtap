use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{AccountError, Principal};

type Result<T> = std::result::Result<T, AccountError>;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS oauth_client_app_scope (
        client_id TEXT NOT NULL REFERENCES oauth_clients(id) ON DELETE CASCADE,
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        mode TEXT NOT NULL CHECK(mode IN ('all', 'read_only')),
        PRIMARY KEY(client_id,app)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS grant_app_access (
        grant_id TEXT NOT NULL REFERENCES agent_grants(id) ON DELETE CASCADE,
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        mode TEXT NOT NULL CHECK(mode IN ('all', 'read_only')),
        PRIMARY KEY(grant_id,app)
    ) WITHOUT ROWID;
    CREATE VIEW IF NOT EXISTS oauth_client_apps AS
        SELECT client_id,app FROM oauth_client_app_scope
        UNION
        SELECT c.id,json_extract(t.value,'$.app') FROM oauth_clients c, json_each(c.tools) t
        UNION
        SELECT c.id,l.app FROM oauth_clients c
        JOIN account_links l ON l.subject=c.owner WHERE c.workspace=1;
    CREATE VIEW IF NOT EXISTS agent_tool_scope AS
        SELECT grant_id,app,tool,NULL AS mode FROM tool_access
        UNION ALL
        SELECT grant_id,app,NULL AS tool,mode FROM grant_app_access;";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppToolMode {
    All,
    ReadOnly,
}

impl AppToolMode {
    pub(crate) fn includes(self, read_only: bool) -> bool {
        self == Self::All || read_only
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::ReadOnly => "read_only",
        }
    }

    pub(super) fn read(value: String) -> rusqlite::Result<Self> {
        match value.as_str() {
            "all" => Ok(Self::All),
            "read_only" => Ok(Self::ReadOnly),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppToolScope {
    pub app: String,
    pub mode: AppToolMode,
}

impl AppToolScope {
    pub(super) fn client_scopes(db: &Connection, client: &str) -> Result<Vec<Self>> {
        let mut query = db.prepare(
            "SELECT app,mode FROM oauth_client_app_scope WHERE client_id=?1 ORDER BY app",
        )?;
        Ok(query
            .query_map([client], Self::read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            app: row.get(0)?,
            mode: AppToolMode::read(row.get(1)?)?,
        })
    }

    pub(super) fn validate(
        &self,
        db: &Connection,
        caller: &Principal,
        revisions: &[(String, i64)],
    ) -> Result<()> {
        if self.app.is_empty() || self.app.len() > 128 {
            return Err(AccountError::Invalid);
        }
        if !super::accounts::can_use(db, &self.app, caller.subject(), false)? {
            return Err(AccountError::Forbidden);
        }
        if crate::remote::connector_id(&self.app) {
            let (_, revision) = revisions
                .iter()
                .find(|(app, _)| app == &self.app)
                .ok_or(AccountError::Forbidden)?;
            let current: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_connectors WHERE app=?1 AND revision=?2)",
                params![self.app, revision],
                |row| row.get(0),
            )?;
            if !current {
                return Err(AccountError::Forbidden);
            }
        }
        Ok(())
    }
}
