mod account_policy;
mod accounts;
pub(crate) mod cli;
mod grants;
mod groups;
pub(crate) mod hosted;
pub mod oauth;
mod pairing;
mod provider_oauth;
mod sso;
mod tool_scope;
pub mod users;

pub use pairing::Principal;
pub(crate) use pairing::{Pairing, digest, local_routes, random_secret, secret_syntax};

pub use account_policy::ConnectionAccount;
pub(crate) use accounts::AccountSelection;
pub use accounts::{
    Account, AccountError, Accounts, AppRole, Caller, ResolvedAccount, Slot, SlotScope, VaultKey,
};
pub(crate) use accounts::{
    AccountHealth, HealthBinding, HealthCheck, HealthState, JobLinks, LinkedAccount,
    PersonalLabels, ReviewLink,
};
pub(crate) use accounts::{AppAccess, can_use};
pub(crate) use accounts::{
    DeployScope, DeployToken, DeployTokenInfo, IssuedDeployToken, Publication, ResultSources,
    SourceAccount,
};
pub(crate) use provider_oauth::server::OAuthAccount;

pub(crate) use grants::CONNECTION_TTL_MS;
pub use grants::{
    AgentPermission, AgentPermissions, AuthorizedAgent, GrantScope, IssuedGrant, ToolAccess,
    Transport,
};
pub use tool_scope::{AppToolMode, AppToolScope};

pub(crate) mod web;

fn initialize(db: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    db.pragma_update(None, "journal_mode", "WAL")?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for schema in [users::SCHEMA, users::profile::SCHEMA, groups::SCHEMA]
        .into_iter()
        .chain(accounts::SCHEMAS.iter().copied())
        .chain(grants::SCHEMAS.iter().copied())
    {
        tx.execute_batch(schema)?;
    }
    tx.commit()
}
