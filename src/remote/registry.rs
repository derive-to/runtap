use std::{collections::BTreeMap, path::Path, sync::Mutex, time::Duration};

use rmcp::model::Tool;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use url::Url;

use super::{Authorization, Connector, RemoteError, Result};
use crate::access::{Principal, ToolAccess, can_use, random_secret};

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS remote_connectors (
                 app TEXT PRIMARY KEY NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
                 url TEXT NOT NULL, oauth TEXT, tools TEXT NOT NULL, revision INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE TRIGGER IF NOT EXISTS verified_remote_grant BEFORE INSERT ON tool_access
             WHEN EXISTS(SELECT 1 FROM remote_connectors WHERE app=NEW.app)
             AND NOT EXISTS(
                 SELECT 1 FROM remote_connectors r, json_each(r.tools) t
                 WHERE r.app=NEW.app AND json_extract(t.value,'$.name')=NEW.tool
             )
             BEGIN SELECT RAISE(ABORT, 'remote tool unverified'); END;";

pub(super) struct Registry(Mutex<Connection>);

#[derive(Clone)]
pub(super) struct Stored {
    pub id: String,
    pub url: Url,
    pub oauth: Option<Authorization>,
    pub tools: Vec<Tool>,
    pub revision: i64,
}

impl From<Stored> for Connector {
    fn from(entry: Stored) -> Self {
        Self {
            id: entry.id,
            url: entry.url.into(),
            oauth: entry.oauth.is_some(),
            tools: entry.tools,
        }
    }
}

impl Registry {
    pub fn open(profile: &Path) -> Result<Self> {
        let db = sql(crate::storage::open_profile(&profile.join("host.sqlite")))?;
        sql(db.busy_timeout(Duration::from_secs(2)))?;
        sql(db.pragma_update(None, "foreign_keys", true))?;
        sql(db.execute_batch(SCHEMA))?;
        Ok(Self(Mutex::new(db)))
    }

    pub fn get(&self, id: &str) -> Result<Stored> {
        if !super::connector_id(id) {
            return Err(RemoteError::Forbidden);
        }
        let db = self.0.lock().map_err(|_| RemoteError::Store)?;
        let (url, oauth, tools, revision): (String, Option<String>, String, i64) = sql(db
            .query_row(
                "SELECT url, oauth, tools, revision FROM remote_connectors WHERE app=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional())?
        .ok_or(RemoteError::Forbidden)?;
        Ok(Stored {
            id: id.to_owned(),
            url: Url::parse(&url).map_err(|_| RemoteError::Store)?,
            oauth: oauth
                .map(|data| serde_json::from_str(&data))
                .transpose()
                .map_err(|_| RemoteError::Store)?,
            tools: serde_json::from_str(&tools).map_err(|_| RemoteError::Store)?,
            revision,
        })
    }

    pub fn list(&self, ids: &[String]) -> Result<Vec<Connector>> {
        ids.iter()
            .filter(|id| super::connector_id(id))
            .filter_map(|id| match self.get(id) {
                Ok(value) => Some(Ok(value.into())),
                Err(RemoteError::Forbidden) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    pub fn insert(
        &self,
        owner: &Principal,
        url: &Url,
        oauth: Option<Authorization>,
        tools: Vec<Tool>,
    ) -> Result<Connector> {
        let suffix = random_secret().map_err(|_| RemoteError::Store)?;
        let id = format!("remote-{}", &suffix[..32]);
        let encoded_oauth = oauth
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| RemoteError::Store)?;
        let encoded_tools = encode_tools(&tools)?;
        let mut db = self.0.lock().map_err(|_| RemoteError::Store)?;
        let tx = sql(db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate))?;
        let count: u32 = sql(tx.query_row(
            "SELECT count(*) FROM remote_connectors r JOIN apps o ON o.app=r.app WHERE o.owner=?1",
            [owner.subject()],
            |row| row.get(0),
        ))?;
        if count >= 64 {
            return Err(RemoteError::Store);
        }
        sql(tx.execute(
            "INSERT INTO apps(app,owner) VALUES (?1,?2)",
            params![id, owner.subject()],
        ))?;
        sql(tx.execute(
            "INSERT INTO remote_connectors VALUES (?1,?2,?3,?4,0)",
            params![id, url.as_str(), encoded_oauth, encoded_tools],
        ))?;
        sql(tx.commit())?;
        Ok(Connector {
            id,
            url: url.to_string(),
            oauth: oauth.is_some(),
            tools,
        })
    }

    pub fn publish(
        &self,
        expected: &Stored,
        actor: &Principal,
        tools: Vec<Tool>,
    ) -> Result<Connector> {
        self.replace(
            expected,
            actor,
            expected.url.clone(),
            expected.oauth.clone(),
            tools,
        )
    }

    pub fn replace(
        &self,
        expected: &Stored,
        actor: &Principal,
        url: Url,
        oauth: Option<Authorization>,
        tools: Vec<Tool>,
    ) -> Result<Connector> {
        let encoded = encode_tools(&tools)?;
        let mut db = self.0.lock().map_err(|_| RemoteError::Store)?;
        let tx = sql(db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate))?;
        if !can_use(&tx, &expected.id, actor.subject(), true)? {
            return Err(RemoteError::Forbidden);
        }
        if revision(&tx, &expected.id)? != Some(expected.revision) {
            return Err(RemoteError::Changed);
        }
        let authority_changed = url != expected.url || oauth != expected.oauth;
        if authority_changed || tools != expected.tools {
            let encoded_oauth = oauth
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| RemoteError::Store)?;
            sql(tx.execute(
                "UPDATE remote_connectors SET url=?1,oauth=?2,tools=?3,revision=revision+1 WHERE app=?4",
                params![url.as_str(), encoded_oauth, encoded, expected.id],
            ))?;
            if authority_changed {
                sql(tx.execute("DELETE FROM tool_access WHERE app=?1", [&expected.id]))?;
                sql(tx.execute("DELETE FROM grant_app_access WHERE app=?1", [&expected.id]))?;
                sql(tx.execute(
                    "DELETE FROM provider_accounts WHERE provider=?1 AND id IN (
                        SELECT account FROM account_links WHERE app=?1 AND slot='remote-oauth'
                    )",
                    [&expected.id],
                ))?;
            } else {
                retire_grants(&tx, expected, &tools)?;
            }
        }
        sql(tx.commit())?;
        Ok(Connector {
            id: expected.id.clone(),
            url: url.into(),
            oauth: oauth.is_some(),
            tools,
        })
    }

    pub fn is_current(&self, app: &str, expected: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|db| revision(&db, app).ok().flatten())
            == Some(expected)
    }

    pub fn scope_revisions(
        &self,
        tools: &[ToolAccess],
        apps: &[crate::access::AppToolScope],
    ) -> Result<Vec<(String, i64)>> {
        let db = self.0.lock().map_err(|_| RemoteError::Store)?;
        let mut query = sql(db.prepare_cached(
            "SELECT revision, ?2 IS NULL OR EXISTS(
                 SELECT 1 FROM json_each(r.tools) t WHERE json_extract(t.value,'$.name')=?2
             ) FROM remote_connectors r WHERE app=?1",
        ))?;
        let mut revisions = BTreeMap::new();
        let scopes = tools
            .iter()
            .map(|tool| (tool.app.as_str(), Some(tool.tool.as_str())))
            .chain(apps.iter().map(|app| (app.app.as_str(), None)));
        for (app, tool) in scopes.filter(|(app, _)| super::connector_id(app)) {
            let remote: Option<(i64, bool)> = sql(query
                .query_row(params![app, tool], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional())?;
            let Some((revision, true)) = remote else {
                return Err(RemoteError::Forbidden);
            };
            revisions.insert(app.to_owned(), revision);
        }
        Ok(revisions.into_iter().collect())
    }
}

fn encode_tools(tools: &[Tool]) -> Result<String> {
    let encoded = serde_json::to_string(tools).map_err(|_| RemoteError::InvalidTools)?;
    if encoded.len() > 512 * 1024 {
        return Err(RemoteError::InvalidTools);
    }
    Ok(encoded)
}

fn revision(db: &Connection, id: &str) -> Result<Option<i64>> {
    sql(db
        .query_row(
            "SELECT revision FROM remote_connectors WHERE app=?1",
            [id],
            |row| row.get(0),
        )
        .optional())
}

fn retire_grants(tx: &Transaction<'_>, expected: &Stored, tools: &[Tool]) -> Result<()> {
    let mut retire = sql(tx.prepare_cached("DELETE FROM tool_access WHERE app=?1 AND tool=?2"))?;
    for old in &expected.tools {
        if !tools.iter().any(|tool| tool == old) {
            sql(retire.execute(params![expected.id, old.name.as_ref()]))?;
        }
    }
    Ok(())
}

fn sql<T>(result: rusqlite::Result<T>) -> Result<T> {
    result.map_err(|_| RemoteError::Store)
}
