use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    AccountError, Accounts, Principal, Result, allowed, require_app_access,
    require_current_session, require_owner,
};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS retired_apps (
        app TEXT PRIMARY KEY, owner TEXT NOT NULL, cleanup_done INTEGER NOT NULL DEFAULT 0,
        provider_cleanup INTEGER NOT NULL CHECK(provider_cleanup>=0)
    ) WITHOUT ROWID;";

pub(super) fn available_id(db: &Connection, app: &str) -> Result<()> {
    let occupied = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retired_apps WHERE app=?1)
           OR EXISTS(SELECT 1 FROM apps WHERE app<>?1 AND name=?1 COLLATE NOCASE)",
        [app],
        |row| row.get::<_, bool>(0),
    )?;
    if occupied {
        Err(AccountError::AppExists)
    } else {
        Ok(())
    }
}

impl Accounts {
    pub(crate) fn rename_app(&self, app: &str, actor: &Principal, name: &str) -> Result<()> {
        let name = name.trim();
        if !crate::apps::valid_app_id(app)
            || name.is_empty()
            || name.len() > 128
            || name.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return Err(AccountError::Invalid);
        }
        self.write(|tx| {
            require_app_access(tx, app, actor, true)?;
            let taken = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM apps WHERE app<>?1 AND (app=?2 COLLATE NOCASE OR name=?2))",
                params![app, name],
                |row| row.get::<_, bool>(0),
            )?;
            if taken {
                return Err(AccountError::AppExists);
            }
            tx.execute(
                "UPDATE apps SET name=?2 WHERE app=?1",
                params![app, name],
            )?;
            Ok(())
        })
    }

    pub(crate) fn app_retirement(&self, app: &str, actor: &Principal) -> Result<Option<i64>> {
        let db = self.db()?;
        require_current_session(&db, actor)?;
        if let Some((owner, remaining)) = db
            .query_row(
                "SELECT owner,provider_cleanup FROM retired_apps WHERE app=?1",
                [app],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
            )
            .optional()?
        {
            allowed(owner == actor.subject())?;
            return Ok(Some(remaining));
        }
        require_owner(&db, app, actor.subject())?;
        Ok(None)
    }

    pub(crate) fn retire_app(
        &self,
        app: &str,
        actor: &Principal,
        provider_cleanup: i64,
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_current_session(&tx, actor)?;
        if let Some(owner) = tx
            .query_row(
                "SELECT owner FROM retired_apps WHERE app=?1",
                [app],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            return allowed(owner == actor.subject());
        }
        require_owner(&tx, app, actor.subject())?;
        tx.execute(
            "INSERT INTO retired_apps(app,owner,provider_cleanup) VALUES(?1,?2,?3)",
            params![app, actor.subject(), provider_cleanup],
        )?;
        tx.execute("DELETE FROM apps WHERE app=?1", [app])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn pending_app_cleanup(&self) -> Result<Vec<String>> {
        let db = self.db()?;
        let mut rows =
            db.prepare("SELECT app FROM retired_apps WHERE cleanup_done=0 ORDER BY app")?;
        Ok(rows
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn app_cleanup_done(&self, app: &str) -> Result<()> {
        self.db()?
            .execute("UPDATE retired_apps SET cleanup_done=1 WHERE app=?1", [app])?;
        Ok(())
    }

    pub(crate) fn app_exists(&self, app: &str) -> Result<bool> {
        Ok(self.db()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM apps WHERE app=?1)",
            [app],
            |row| row.get(0),
        )?)
    }
}
