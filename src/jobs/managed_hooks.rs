use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{JobError, JobStore, Result, lower_hex, read_label};

#[cfg(test)]
mod tests;
pub(crate) mod web;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS managed_webhooks (
    id TEXT PRIMARY KEY NOT NULL,
    app TEXT NOT NULL,
    version TEXT NOT NULL,
    name TEXT NOT NULL,
    slot TEXT NOT NULL,
    subject TEXT NOT NULL,
    account TEXT NOT NULL,
    subscription_key TEXT NOT NULL,
    callback TEXT NOT NULL,
    sealed BLOB NOT NULL,
    status TEXT NOT NULL CHECK(status IN (
        'pending','registering','register_failed','setup_required','active',
        'removing','remove_failed','removal_required','stopped'
    )),
    created_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS managed_webhook_keys
    ON managed_webhooks(app,name,subject,subscription_key) WHERE status<>'stopped';
CREATE INDEX IF NOT EXISTS managed_webhooks_by_app ON managed_webhooks(app,subject,created_at);
";

const COLUMNS: &str =
    "id,app,version,name,slot,subject,account,subscription_key,callback,sealed,status,created_at";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HookStatus {
    Pending,
    Registering,
    RegisterFailed,
    SetupRequired,
    Active,
    Removing,
    RemoveFailed,
    RemovalRequired,
    Stopped,
}

impl HookStatus {
    fn text(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Registering => "registering",
            Self::RegisterFailed => "register_failed",
            Self::SetupRequired => "setup_required",
            Self::Active => "active",
            Self::Removing => "removing",
            Self::RemoveFailed => "remove_failed",
            Self::RemovalRequired => "removal_required",
            Self::Stopped => "stopped",
        }
    }

    fn from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        read_label(
            row.get_ref(column)?.as_str()?,
            column,
            "managed webhook status",
        )
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct ManagedHook {
    pub id: String,
    pub app: String,
    pub version: String,
    pub name: String,
    pub slot: String,
    #[serde(skip)]
    pub subject: String,
    pub account: String,
    pub key: String,
    pub callback: String,
    #[serde(skip)]
    pub sealed: Vec<u8>,
    pub status: HookStatus,
    pub created_at: i64,
}

impl ManagedHook {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            app: row.get(1)?,
            version: row.get(2)?,
            name: row.get(3)?,
            slot: row.get(4)?,
            subject: row.get(5)?,
            account: row.get(6)?,
            key: row.get(7)?,
            callback: row.get(8)?,
            sealed: row.get(9)?,
            status: HookStatus::from_row(row, 10)?,
            created_at: row.get(11)?,
        })
    }
}

impl JobStore {
    pub(crate) fn count_managed_hooks(&self, app: &str) -> Result<i64> {
        Ok(self.connect(false)?.query_row(
            "SELECT count(*) FROM managed_webhooks WHERE app=?1 AND status<>'stopped'",
            [app],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn add_managed_hook(&self, hook: &ManagedHook) -> Result<ManagedHook> {
        if hook.key.len() > 128 {
            return Err(JobError::Invalid("webhook subscription key"));
        }
        let db = self.connect(false)?;
        db.execute(
            "INSERT INTO managed_webhooks VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT DO NOTHING",
            params![
                hook.id,
                hook.app,
                hook.version,
                hook.name,
                hook.slot,
                hook.subject,
                hook.account,
                hook.key,
                hook.callback,
                hook.sealed,
                hook.status.text(),
                hook.created_at
            ],
        )?;
        let existing = db.query_row(
            &format!("SELECT {COLUMNS} FROM managed_webhooks
                WHERE app=?1 AND name=?2 AND subject=?3 AND subscription_key=?4 AND status<>'stopped'"),
            params![hook.app, hook.name, hook.subject, hook.key],
            ManagedHook::from_row,
        ).optional()?.ok_or(JobError::Conflict)?;
        if existing.account != hook.account || existing.slot != hook.slot {
            return Err(JobError::ScheduleConflict(
                "Remove the previous subscription before changing its account.",
            ));
        }
        Ok(existing)
    }

    pub(crate) fn managed_hook(&self, app: &str, id: &str) -> Result<ManagedHook> {
        if id.len() != 32 || !lower_hex(id) {
            return Err(JobError::NotFound);
        }
        self.connect(false)?
            .query_row(
                &format!("SELECT {COLUMNS} FROM managed_webhooks WHERE app=?1 AND id=?2"),
                params![app, id],
                ManagedHook::from_row,
            )
            .optional()?
            .ok_or(JobError::NotFound)
    }

    pub(crate) fn managed_hooks(
        &self,
        app: &str,
        subject: &str,
        shared: bool,
        slot: Option<&str>,
    ) -> Result<Vec<ManagedHook>> {
        let db = self.connect(false)?;
        let mut rows = db.prepare(&format!(
            "SELECT {COLUMNS} FROM managed_webhooks
            WHERE app=?1 AND (subject=?2 OR (?3 AND subject=''))
              AND (?4 IS NULL OR slot=?4) AND status<>'stopped'
            ORDER BY created_at DESC,id LIMIT 100"
        ))?;
        Ok(rows
            .query_map(params![app, subject, shared, slot], ManagedHook::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn managed_transition(
        &self,
        hook: &ManagedHook,
        status: HookStatus,
        sealed: Option<&[u8]>,
    ) -> Result<ManagedHook> {
        self.connect(false)?
            .query_row(
                &format!(
                    "UPDATE managed_webhooks SET status=?3, sealed=coalesce(?4,sealed)
                 WHERE id=?1 AND status=?2 RETURNING {COLUMNS}"
                ),
                params![hook.id, hook.status.text(), status.text(), sealed],
                ManagedHook::from_row,
            )
            .optional()?
            .ok_or(JobError::Conflict)
    }

    pub(crate) fn managed_for_lifecycle(
        &self,
        app: Option<&str>,
        account: Option<&str>,
    ) -> Result<Vec<ManagedHook>> {
        let db = self.connect(false)?;
        let mut rows = db.prepare(&format!(
            "SELECT {COLUMNS} FROM managed_webhooks WHERE (?1 IS NULL OR app=?1)
             AND (?2 IS NULL OR account=?2) AND status NOT IN ('stopped','removal_required')
             ORDER BY created_at,id LIMIT 100"
        ))?;
        Ok(rows
            .query_map(params![app, account], ManagedHook::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn disable_managed_account(&self, account: &str) -> Result<()> {
        self.connect(false)?.execute(
            "UPDATE managed_webhooks SET status='removal_required'
             WHERE account=?1 AND status NOT IN ('stopped','removal_required')",
            [account],
        )?;
        Ok(())
    }

    pub(crate) fn retire_unlinked_hooks(
        &self,
        app: &str,
        slot: &str,
        linked: Option<&str>,
    ) -> Result<()> {
        self.connect(false)?.execute(
            "UPDATE managed_webhooks SET status='removal_required'
             WHERE app=?1 AND slot=?2 AND subject='' AND account IS NOT ?3
             AND status NOT IN ('stopped','removal_required')",
            params![app, slot, linked],
        )?;
        Ok(())
    }

    pub(crate) fn managed_version(&self, hook: &ManagedHook, version: &str) -> Result<ManagedHook> {
        self.connect(false)?
            .query_row(
                &format!(
                    "UPDATE managed_webhooks SET version=?4
                WHERE id=?1 AND version=?2 AND status=?3 RETURNING {COLUMNS}"
                ),
                params![hook.id, hook.version, hook.status.text(), version],
                ManagedHook::from_row,
            )
            .optional()?
            .ok_or(JobError::Conflict)
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct HookData {
    pub config: Value,
    pub state: Value,
    pub secret: String,
}
