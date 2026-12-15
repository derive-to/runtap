use super::*;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS oauth_consent_revision (
        account TEXT PRIMARY KEY NOT NULL REFERENCES native_oauth_accounts(account) ON DELETE CASCADE,
        revision INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS provider_account_health (
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        slot TEXT NOT NULL,
        account TEXT NOT NULL REFERENCES provider_accounts(id) ON DELETE CASCADE,
        version TEXT NOT NULL,
        binding TEXT NOT NULL,
        checked_at INTEGER NOT NULL,
        state TEXT NOT NULL,
        display_name TEXT,
        PRIMARY KEY(app,slot,account)
    ) WITHOUT ROWID;";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HealthState {
    Healthy,
    Rejected,
    MissingPermissions,
    Unavailable,
    Unverified,
}

#[derive(Serialize)]
pub(crate) struct AccountHealth {
    pub state: HealthState,
    pub display_name: Option<String>,
    pub checked_at: i64,
}

#[derive(PartialEq, Eq)]
pub(crate) struct HealthBinding {
    pub approval_key: String,
    consent_revision: i64,
}

impl HealthBinding {
    fn storage_key(&self) -> String {
        format!("{}:{}", self.approval_key, self.consent_revision)
    }
}

pub(super) fn revise_consent(db: &Connection, account: &str) -> Result<()> {
    db.execute(
        "INSERT INTO oauth_consent_revision VALUES (?1,1)
         ON CONFLICT(account) DO UPDATE SET revision=revision+1",
        [account],
    )?;
    Ok(())
}

pub(crate) struct HealthCheck<'a> {
    pub app: &'a str,
    pub actor: &'a Principal,
    pub account: &'a str,
    pub slot: Slot<'a>,
    pub version: &'a str,
}

impl Accounts {
    pub(crate) fn health_binding(&self, check: &HealthCheck<'_>) -> Result<HealthBinding> {
        let db = self.db()?;
        health_binding(&db, check)
    }

    pub(crate) fn account_health(&self, check: &HealthCheck<'_>) -> Result<Option<AccountHealth>> {
        let db = self.db()?;
        let binding = health_binding(&db, check)?.storage_key();
        let stored = db
            .query_row(
                "SELECT state,display_name,checked_at FROM provider_account_health
             WHERE app=?1 AND slot=?2 AND account=?3 AND version=?4 AND binding=?5",
                params![
                    check.app,
                    check.slot.name,
                    check.account,
                    check.version,
                    binding
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        stored
            .map(|(state, display_name, checked_at)| {
                Ok(AccountHealth {
                    state: serde_json::from_str(&state).map_err(|_| AccountError::Store)?,
                    display_name,
                    checked_at,
                })
            })
            .transpose()
    }

    pub(crate) fn save_account_health(
        &self,
        check: &HealthCheck<'_>,
        binding: &HealthBinding,
        health: &AccountHealth,
    ) -> Result<()> {
        self.write(|tx| {
            if binding != &health_binding(tx, check)? {
                return Err(AccountError::StaleApproval);
            }
            let state = serde_json::to_string(&health.state).map_err(|_| AccountError::Store)?;
            tx.execute(
                "INSERT INTO provider_account_health
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(app,slot,account) DO UPDATE SET version=excluded.version,
               binding=excluded.binding,checked_at=excluded.checked_at,state=excluded.state,
               display_name=excluded.display_name
             WHERE checked_at<=excluded.checked_at",
                params![
                    check.app,
                    check.slot.name,
                    check.account,
                    check.version,
                    binding.storage_key(),
                    health.checked_at,
                    state,
                    health.display_name
                ],
            )?;
            Ok(())
        })
    }
}

fn health_binding(db: &Connection, check: &HealthCheck<'_>) -> Result<HealthBinding> {
    require_app_access(
        db,
        check.app,
        check.actor,
        check.slot.scope == SlotScope::App,
    )?;
    let binding = Accounts::matching_bindings(
        db,
        check.app,
        Caller::User(check.actor),
        &check.slot,
        check.slot.many.then_some(check.account),
    )?
    .into_iter()
    .find(|binding| binding.account == check.account)
    .ok_or(AccountError::MissingLink)?;
    allowed(binding.owner == check.actor.subject())?;
    let consent_revision = if binding.oauth {
        db.query_row(
            "SELECT revision FROM oauth_consent_revision WHERE account=?1",
            [check.account],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default()
    } else {
        0
    };
    Ok(HealthBinding {
        approval_key: binding.approval_key(),
        consent_revision,
    })
}
