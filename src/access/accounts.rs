mod app_lifecycle;
pub(super) mod bot;
mod deploy_tokens;
pub(crate) use deploy_tokens::{
    DeployScope, DeployToken, DeployTokenInfo, IssuedDeployToken, Publication,
};
mod event_access;
mod health;
pub(super) mod impact;
mod vault;
pub(crate) use health::{AccountHealth, HealthBinding, HealthCheck, HealthState};
pub use vault::VaultKey;
use vault::{Sealed, Vault};
pub(super) mod provider_clients;
pub(super) use event_access::advance_event_epoch;
pub(crate) use event_access::{ResultSources, SourceAccount};

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::Mutex,
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AuthorizedAgent, Principal, account_policy,
    provider_oauth::{ProviderOAuth, Target, TokenBundle},
    random_secret,
    users::user_active,
};

type Result<T> = std::result::Result<T, AccountError>;

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("Account access denied")]
    Forbidden,
    #[error("Account link is missing")]
    MissingLink,
    #[error("This personal account is outside the MCP connection policy")]
    OutsideConnection,
    #[error("Choose one personal account for this call")]
    ChooseAccount,
    #[error("The reviewed account changed")]
    StaleApproval,
    #[error("Review access before deleting this group")]
    GroupReviewRequired,
    #[error("The MCP connection account policy changed")]
    PolicyChanged,
    #[error("Reconnect this provider account in Connections")]
    Reconnect,
    #[error("Authorize the same provider account or connect a new account")]
    IdentityMismatch,
    #[error("The provider setup does not cover every linked service")]
    IncompleteGrant,
    #[error("This sign-in would disable automatic renewal")]
    MissingRenewal,
    #[error("The account provider is temporarily unavailable")]
    ProviderUnavailable,
    #[error("Account vault is locked")]
    Locked,
    #[error("Invalid account or app settings")]
    Invalid,
    #[error("That app already exists")]
    AppExists,
    #[error("Account data could not be authenticated")]
    Cipher,
    #[error("Account store unavailable")]
    Store,
    #[error("Account database unavailable")]
    Sql(#[from] rusqlite::Error),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppRole {
    Editor,
    User,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SlotScope {
    Personal,
    App,
}

pub struct Slot<'a> {
    pub name: &'a str,
    pub provider: &'a str,
    pub oauth_origin: Option<&'a str>,
    pub scope: SlotScope,
    pub many: bool,
}

impl<'a> Slot<'a> {
    pub(crate) fn for_account(name: &'a str, declaration: &'a crate::runner::AccountSlot) -> Self {
        Self {
            name,
            provider: declaration.provider(),
            oauth_origin: declaration
                .oauth
                .as_ref()
                .map(|_| declaration.origin.as_str()),
            scope: match declaration.scope {
                crate::runner::AccountScope::Personal => SlotScope::Personal,
                crate::runner::AccountScope::App => SlotScope::App,
            },
            many: declaration.many,
        }
    }

    pub(crate) fn binding_key(&self, account: &str) -> String {
        if self.many {
            format!("{}/{}", self.name, account)
        } else {
            self.name.into()
        }
    }
}

#[derive(Clone, Copy)]
pub enum Caller<'a> {
    User(&'a Principal),
    Selected(&'a Principal, &'a BTreeMap<String, String>),
    Agent(&'a AuthorizedAgent),
    Background,
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub oauth: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) grants: Vec<String>,
}

#[derive(Default)]
pub(super) struct BotGrants {
    pub providers: Vec<String>,
    pub workspaces: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LinkChange {
    Account(Option<String>),
    Add(String),
    Default(String),
    Unlink(String),
}

#[derive(Serialize)]
pub(crate) struct LinkedAccount {
    pub(crate) id: String,
    pub(crate) label: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) alternative: bool,
}

#[derive(Serialize)]
pub(crate) struct AccountOptions {
    pub revision: String,
    pub choices: Vec<LinkedAccount>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountSelection {
    pub revision: String,
    pub ids: Vec<String>,
}

impl From<Binding> for LinkedAccount {
    fn from(binding: Binding) -> Self {
        Self {
            id: binding.account,
            label: binding.label,
            alternative: binding.alternative,
        }
    }
}

pub struct ResolvedAccount {
    pub id: String,
    pub(crate) oauth: bool,
    pub(super) combined: bool,
    pub(super) secret: Zeroizing<Vec<u8>>,
}

pub(crate) struct JobLinks<'a> {
    pub accounts: BTreeMap<&'a str, Vec<Vec<ReviewLink>>>,
    pub selected: bool,
}

pub(crate) struct WorkflowLinks {
    pub identities: BTreeMap<String, String>,
    pub credentials: BTreeMap<String, String>,
}

pub(crate) struct ReviewLink {
    pub account: String,
    pub label: String,
    pub approval_key: String,
}

impl ResolvedAccount {
    pub fn broker_secret(&self) -> &[u8] {
        &self.secret
    }
}

pub(super) enum AccountCredential {
    Bearer(ResolvedAccount),
    OAuth {
        version: OAuthVersion,
        bundle: Box<TokenBundle>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredGrant {
    Shared { source: String },
    Token(Box<TokenBundle>),
}

pub(super) struct OAuthVersion {
    pub(super) id: String,
    owner: String,
    nonce: Vec<u8>,
}

pub(super) struct OAuthConsent<'a> {
    pub(super) additional: bool,
    pub(super) linked: Option<&'a str>,
    pub(super) app: &'a str,
    pub(super) slot: Slot<'a>,
    pub(super) included: Vec<(Slot<'a>, Option<&'a str>)>,
    pub(super) bot: bool,
    pub(super) edit: Option<&'a bot::BotPlan>,
    pub(super) target: &'a Target,
    pub(super) client_revision: Option<(&'a str, i64, &'a provider_clients::ClientAccess)>,
    pub(super) allowed_origins: &'a [String],
    pub(super) family: String,
}

struct Binding {
    account: String,
    alternative: bool,
    owner: String,
    label: String,
    sealed: Sealed,
    oauth: bool,
}

pub(crate) type PersonalLabels = BTreeMap<String, (String, String)>;

fn approval_key(account: &str, token_nonce: Option<&[u8]>) -> String {
    match token_nonce {
        Some(nonce) => format!("{account}:{}", hex::encode(nonce)),
        None => account.to_owned(),
    }
}

impl Binding {
    fn approval_key(&self) -> String {
        approval_key(&self.account, (!self.oauth).then_some(&self.sealed.nonce))
    }

    fn permitted(
        &self,
        policy: &account_policy::PersonalAccountPolicy,
        app: &str,
        choice: Option<&str>,
    ) -> bool {
        policy.allows(app, &self.account, self.alternative)
            && choice.is_none_or(|id| id == self.account)
    }
}

pub(crate) struct AppAccess {
    pub id: String,
    pub owned: bool,
    pub editable: bool,
    pub name: Option<String>,
}

const ACCOUNT_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

pub struct Accounts {
    db: Mutex<Connection>,
    vault: Vault,
    pub(super) oauth_retry_key: Zeroizing<[u8; 32]>,
    pub(super) provider_oauth: ProviderOAuth,
    pub(super) cli_devices: super::cli::Devices,
}

pub(super) const SCHEMAS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS apps (
                 app TEXT PRIMARY KEY NOT NULL, owner TEXT NOT NULL CHECK(owner <> ''),
                 name TEXT COLLATE NOCASE UNIQUE,
                 everyone INTEGER NOT NULL DEFAULT 0 CHECK(everyone IN (0,1))
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS pending_apps (
                 app TEXT PRIMARY KEY NOT NULL,
                 stage TEXT NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS app_access (
                 app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
                 subject TEXT NOT NULL CHECK(subject <> ''), editor INTEGER NOT NULL CHECK(editor IN (0,1)),
                 PRIMARY KEY(app,subject)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS vault_check (
                 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                 nonce BLOB, ciphertext BLOB,
                 CHECK ((nonce IS NULL) = (ciphertext IS NULL))
             );
             INSERT INTO vault_check(singleton) SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM vault_check);
             CREATE TABLE IF NOT EXISTS provider_accounts (
                 id TEXT PRIMARY KEY NOT NULL, owner TEXT NOT NULL CHECK(owner <> ''), provider TEXT NOT NULL,
                 label TEXT NOT NULL, nonce BLOB NOT NULL, ciphertext BLOB NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS native_oauth_accounts (
                 account TEXT PRIMARY KEY NOT NULL REFERENCES provider_accounts(id) ON DELETE CASCADE
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS provider_oauth_grants (
                 account TEXT NOT NULL REFERENCES native_oauth_accounts(account) ON DELETE CASCADE,
                 provider TEXT NOT NULL, resources TEXT NOT NULL,
                 nonce BLOB NOT NULL, ciphertext BLOB NOT NULL,
                 PRIMARY KEY(account,provider)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS account_links (
                 app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
                 slot TEXT NOT NULL, subject TEXT NOT NULL,
                 account TEXT NOT NULL REFERENCES provider_accounts(id) ON DELETE CASCADE,
                 oauth_grant TEXT, oauth_origin TEXT,
                 CHECK ((oauth_grant IS NULL) = (oauth_origin IS NULL)),
                 FOREIGN KEY(account,oauth_grant)
                     REFERENCES provider_oauth_grants(account,provider) ON DELETE CASCADE,
                 PRIMARY KEY(app,slot,subject,account)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS personal_alternatives (
                 app TEXT NOT NULL, slot TEXT NOT NULL,
                 subject TEXT NOT NULL CHECK(subject <> ''), account TEXT NOT NULL,
                 PRIMARY KEY(app,slot,subject,account),
                 FOREIGN KEY(app,slot,subject,account)
                     REFERENCES account_links(app,slot,subject,account) ON DELETE CASCADE
             ) WITHOUT ROWID;",
    app_lifecycle::SCHEMA,
    deploy_tokens::SCHEMA,
    provider_clients::SCHEMA,
    account_policy::SCHEMA,
    super::cli::SCHEMA,
    health::SCHEMA,
];

impl Accounts {
    pub fn open(profile: &Path) -> Result<Self> {
        let mut db = Connection::open(profile.join("host.sqlite"))?;
        db.busy_timeout(ACCOUNT_BUSY_TIMEOUT)?;
        db.pragma_update(None, "foreign_keys", true)?;
        super::initialize(&mut db)?;
        let mut oauth_retry_key = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *oauth_retry_key).map_err(|_| AccountError::Store)?;
        Ok(Self {
            oauth_retry_key,
            db: Mutex::new(db),
            vault: Vault::default(),
            provider_oauth: ProviderOAuth::new(),
            cli_devices: super::cli::Devices::default(),
        })
    }

    pub(super) fn db(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| AccountError::Store)
    }

    pub(super) fn write<T>(
        &self,
        action: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn has_vault(&self) -> Result<bool> {
        VaultKey::configured(&*self.db()?)
    }

    pub fn unlock(&self, key: VaultKey) -> Result<()> {
        let db = self.db()?;
        self.vault.unlock(&db, key)
    }

    pub fn lock(&self) -> Result<()> {
        self.vault.lock()
    }

    #[cfg(test)]
    pub fn register_app(&self, app: &str, owner: &Principal) -> Result<()> {
        required(app)?;
        required(owner.subject())?;
        let db = self.db.lock().map_err(|_| AccountError::Store)?;
        app_lifecycle::available_id(&db, app)?;
        db.execute(
            "INSERT INTO apps(app,owner)
             SELECT ?1,?2 WHERE NOT EXISTS (SELECT 1 FROM pending_apps WHERE app=?1)
             ON CONFLICT(app) DO NOTHING",
            params![app, owner.subject()],
        )?;
        require_owner(&db, app, owner.subject())
    }

    pub(crate) fn app_id_available(&self, app: &str, actor: &Principal) -> Result<bool> {
        let db = self.db()?;
        match check_app_id(&db, app, actor) {
            Ok(()) => Ok(true),
            Err(AccountError::AppExists | AccountError::Forbidden) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn check_app_copy(
        &self,
        source: &str,
        destination: &str,
        actor: &Principal,
    ) -> Result<()> {
        let db = self.db()?;
        check_new_app(&db, Some(source), destination, actor)
    }

    pub(crate) fn publish_app<T, E>(
        &self,
        source: Option<&str>,
        destination: &str,
        stage: &str,
        actor: &Principal,
        publish: impl FnOnce() -> std::result::Result<T, E>,
        discard: impl FnOnce() -> io::Result<()>,
    ) -> Result<std::result::Result<T, E>> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_new_app(&tx, source, destination, actor)?;
        tx.execute(
            "INSERT INTO pending_apps VALUES (?1,?2)",
            params![destination, stage],
        )?;
        tx.commit()?;

        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        allowed(app_claim_pending(&tx, destination, stage)?)?;
        if let Err(error) = require_publisher(&tx, source, actor) {
            clear_app_claim(&tx, destination, stage)?;
            tx.commit()?;
            return Err(error);
        }
        let result = publish();
        if result.is_ok() {
            tx.execute(
                "INSERT INTO apps(app,owner) VALUES (?1,?2)",
                params![destination, actor.subject()],
            )?;
        } else {
            discard().map_err(|error| {
                eprintln!("App publication cleanup failed: {error}");
                AccountError::Store
            })?;
        }
        clear_app_claim(&tx, destination, stage)?;
        tx.commit()?;
        Ok(result)
    }

    pub(crate) fn recover_app_claims(
        &self,
        discard: impl Fn(&str, &str) -> io::Result<()>,
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let claims = tx
            .prepare("SELECT app,stage FROM pending_apps")?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (app, stage) in claims {
            discard(&app, &stage).map_err(|error| {
                eprintln!("App publication recovery failed: {error}");
                AccountError::Store
            })?;
            clear_app_claim(&tx, &app, &stage)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn publication_pending(&self, app: &str, stage: &str) -> Result<bool> {
        let db = self.db()?;
        app_claim_pending(&db, app, stage)
    }

    pub fn set_role(
        &self,
        app: &str,
        admin: &Principal,
        member: &Principal,
        role: Option<AppRole>,
    ) -> Result<()> {
        required(member.subject())?;
        if member.subject() == admin.subject() {
            return Err(AccountError::Invalid);
        }
        self.write(|tx| {
            require_owner(tx, app, admin.subject())?;
            require_current_session(tx, admin)?;
            allowed(user_active(tx, admin.subject())? && user_active(tx, member.subject())?)?;
            match role {
                Some(role) => tx.execute(
                    "INSERT INTO app_access VALUES (?1,?2,?3)
                 ON CONFLICT(app,subject) DO UPDATE SET editor=excluded.editor",
                    params![app, member.subject(), role == AppRole::Editor],
                )?,
                None => tx.execute(
                    "DELETE FROM app_access WHERE app=?1 AND subject=?2",
                    params![app, member.subject()],
                )?,
            };
            super::groups::prune_access(tx, Some(app), Some(member.subject()))?;
            Ok(())
        })
    }

    pub fn can_use(&self, app: &str, principal: &Principal) -> Result<bool> {
        let db = self.db()?;
        Ok(principal.session_current(&db)? && can_use(&db, app, principal.subject(), false)?)
    }

    pub(crate) fn owns_app(&self, app: &str, actor: &Principal) -> Result<bool> {
        Ok(self
            .app_access(actor, Some(app))?
            .iter()
            .any(|entry| entry.owned))
    }

    pub fn can_edit(&self, app: &str, principal: &Principal) -> Result<bool> {
        let db = self.db()?;
        Ok(principal.session_current(&db)? && can_use(&db, app, principal.subject(), true)?)
    }

    pub(crate) fn personal_labels(&self, actor: &Principal) -> Result<PersonalLabels> {
        let db = self.db()?;
        require_current_session(&db, actor)?;
        let mut query = db.prepare(
            "SELECT id, label, CASE WHEN account IS NULL THEN nonce END
             FROM provider_accounts LEFT JOIN native_oauth_accounts ON account=id
             WHERE owner=?1",
        )?;
        let labels = query.query_map([actor.subject()], |row| {
            let account: String = row.get(0)?;
            let nonce: Option<Vec<u8>> = row.get(2)?;
            let key = approval_key(&account, nonce.as_deref());
            Ok((account, (row.get(1)?, key)))
        })?;
        Ok(labels.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn personal_links(
        &self,
        app: &str,
        actor: &Principal,
        manifest: &crate::runner::Manifest,
    ) -> Result<BTreeMap<(String, String), String>> {
        let db = self.db()?;
        let mut links = BTreeMap::new();
        for (name, declaration) in &manifest.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope == SlotScope::Personal {
                for link in Self::matching_bindings(&db, app, Caller::User(actor), &slot, None)? {
                    links.insert((name.clone(), link.approval_key()), link.label);
                }
            }
        }
        Ok(links)
    }

    pub(crate) fn with_job_access<'a, T>(
        &self,
        apps: impl IntoIterator<Item = (&'a str, &'a [Slot<'a>], Option<BTreeMap<String, String>>)>,
        actor: &Principal,
        editing: bool,
        workspace: Option<&AuthorizedAgent>,
        action: impl FnOnce(JobLinks<'a>) -> T,
    ) -> Result<T> {
        self.write(|tx| {
            require_current_session(tx, actor)?;
            if let Some(agent) = workspace {
                allowed(
                    agent.principal().subject() == actor.subject()
                        && super::grants::workspace_current(tx, agent)?,
                )?;
            }
            let agent = workspace.filter(|_| !editing);
            let policy = agent
                .map(|agent| account_policy::agent_policy(tx, agent))
                .transpose()?;
            let mut links = JobLinks {
                accounts: BTreeMap::new(),
                selected: matches!(
                    policy,
                    Some(account_policy::PersonalAccountPolicy::Selected { .. })
                ),
            };
            for (app, slots, pins) in apps {
                allowed(can_use(tx, app, actor.subject(), editing)?)?;
                if slots.is_empty() {
                    continue;
                }
                let caller = if editing {
                    Caller::Background
                } else if let Some(pins) = &pins {
                    Caller::Selected(actor, pins)
                } else {
                    agent.map_or(Caller::User(actor), Caller::Agent)
                };
                let mut reviewed = Vec::new();
                for slot in slots {
                    let rows = Self::read_bindings(tx, app, caller, slot, None)?;
                    if slot.scope == SlotScope::Personal
                        && pins.is_some()
                        && let (Some(agent), Some(policy)) = (agent, &policy)
                    {
                        let choice = agent.selected_account(app).filter(|_| !slot.many);
                        if rows.iter().any(|row| !row.permitted(policy, app, choice)) {
                            return Err(AccountError::OutsideConnection);
                        }
                    }
                    reviewed.push(Self::review_slot(slot, rows)?);
                }
                links.accounts.insert(app, reviewed);
            }
            Ok(action(links))
        })
    }

    pub(crate) fn can_run_personal_job(&self, app: &str, principal: &Principal) -> Result<bool> {
        self.can_run_work(std::iter::once(app), principal, false)
    }

    pub(crate) fn can_run_workflow(
        &self,
        apps: &[String],
        principal: &Principal,
        editing: bool,
    ) -> Result<bool> {
        self.can_run_work(apps.iter().map(String::as_str), principal, editing)
    }

    fn can_run_work<'a>(
        &self,
        apps: impl IntoIterator<Item = &'a str>,
        principal: &Principal,
        editing: bool,
    ) -> Result<bool> {
        let connection = self.db()?;
        let db = connection.unchecked_transaction()?;
        if !user_active(&db, principal.subject())? {
            return Ok(false);
        }
        for app in apps {
            if !can_use(&db, app, principal.subject(), editing)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn native_apps(&self, actor: &Principal) -> Result<Vec<AppAccess>> {
        let mut apps = self.app_access(actor, None)?;
        apps.retain(|app| !crate::remote::connector_id(&app.id));
        Ok(apps)
    }

    pub fn visible_apps(&self, principal: &Principal) -> Result<Vec<String>> {
        Ok(self
            .app_access(principal, None)?
            .into_iter()
            .map(|app| app.id)
            .collect())
    }

    pub(crate) fn app_access(
        &self,
        actor: &Principal,
        app: Option<&str>,
    ) -> Result<Vec<AppAccess>> {
        let connection = self.db()?;
        let db = connection.unchecked_transaction()?;
        if !actor.session_current(&db)? || !user_active(&db, actor.subject())? {
            return Ok(Vec::new());
        }
        let mut query = db.prepare_cached(
            "SELECT p.app, o.owner = ?1, max(p.editor), o.name
             FROM app_permissions p JOIN apps o USING(app)
             WHERE p.subject = ?1 AND (?2 IS NULL OR p.app = ?2)
             GROUP BY p.app ORDER BY p.app",
        )?;
        let rows = query.query_map(params![actor.subject(), app], |row| {
            Ok(AppAccess {
                id: row.get(0)?,
                owned: row.get(1)?,
                editable: row.get(2)?,
                name: row.get(3)?,
            })
        })?;
        let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if let Some(cli) = &actor.cli {
            entries.retain(|entry| cli.can_use(&entry.id));
        }
        Ok(entries)
    }

    pub fn create_account(
        &self,
        owner: &Principal,
        provider: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<Account> {
        let db = self.db()?;
        self.insert_account(&db, owner, provider, label, secret, false)
    }

    fn insert_account(
        &self,
        db: &Connection,
        owner: &Principal,
        provider: &str,
        label: &str,
        secret: &[u8],
        oauth: bool,
    ) -> Result<Account> {
        required(provider)?;
        required(label)?;
        required(owner.subject())?;
        let id = self.insert_encrypted(db, owner.subject(), provider, label, secret, oauth)?;
        if oauth {
            db.execute("INSERT INTO native_oauth_accounts VALUES (?1)", [&id])?;
        }
        Ok(Account {
            id,
            label: label.to_owned(),
            provider: provider.to_owned(),
            oauth,
            grants: Vec::new(),
        })
    }

    fn insert_encrypted(
        &self,
        db: &Connection,
        owner: &str,
        provider: &str,
        label: &str,
        secret: &[u8],
        oauth: bool,
    ) -> Result<String> {
        let id = random_secret().map_err(|_| AccountError::Store)?;
        let aad = associated_data(&id, owner, provider, oauth);
        let sealed = self.vault.seal(&aad, secret)?;
        db.execute(
            "INSERT INTO provider_accounts VALUES (?1,?2,?3,?4,?5,?6)",
            params![id, owner, provider, label, sealed.nonce, sealed.ciphertext],
        )?;
        Ok(id)
    }

    pub fn list(&self, owner: &Principal) -> Result<Vec<Account>> {
        self.list_for_origin(owner, None)
    }

    pub(super) fn list_for_origin(
        &self,
        owner: &Principal,
        origin: Option<&str>,
    ) -> Result<Vec<Account>> {
        let db = self.db.lock().map_err(|_| AccountError::Store)?;
        let mut stmt = db.prepare(
            "SELECT id, label, provider, EXISTS(SELECT 1 FROM native_oauth_accounts WHERE account=id)
             FROM provider_accounts WHERE owner=?1 ORDER BY label,id",
        )?;
        let mut accounts = stmt
            .query_map([owner.subject()], |row| {
                Ok(Account {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    provider: row.get(2)?,
                    oauth: row.get(3)?,
                    grants: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut grants = db.prepare(
            "SELECT provider FROM provider_oauth_grants WHERE account=?1
             AND (?2 IS NULL OR ?2 IN (SELECT value FROM json_each(resources))) ORDER BY provider",
        )?;
        for account in accounts.iter_mut().filter(|account| account.oauth) {
            account.grants = grants
                .query_map(params![account.id, origin], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(accounts)
    }

    pub(crate) fn save_remote_account(
        &self,
        app: &str,
        revision: i64,
        owner: &Principal,
        slot: &Slot<'_>,
        label: &str,
        secret: &[u8],
    ) -> Result<()> {
        self.write(|tx| {
            allowed(can_use(tx, app, owner.subject(), false)?)?;
            allowed(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_connectors WHERE app=?1 AND revision=?2)",
                params![app, revision],
                |row| row.get(0),
            )?)?;
            let former = tx
                .query_row(
                    "SELECT account FROM account_links WHERE app=?1 AND slot=?2 AND subject=?3",
                    params![app, slot.name, owner.subject()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let id =
                self.insert_encrypted(tx, owner.subject(), slot.provider, label, secret, false)?;
            write_link(tx, app, owner, slot, &id, false)?;
            if let Some(former) = former {
                tx.execute(
                    "DELETE FROM provider_accounts WHERE id=?1 AND owner=?2 AND provider=?3",
                    params![former, owner.subject(), slot.provider],
                )?;
            }
            Ok(())
        })
    }

    pub fn rename(&self, owner: &Principal, id: &str, label: &str) -> Result<()> {
        required(label)?;
        let changed = self.db.lock().map_err(|_| AccountError::Store)?.execute(
            "UPDATE provider_accounts SET label=?3 WHERE id=?1 AND owner=?2",
            params![id, owner.subject(), label],
        )?;
        allowed(changed == 1)
    }

    pub fn reconnect(&self, owner: &Principal, id: &str, secret: &[u8]) -> Result<()> {
        let db = self.db.lock().map_err(|_| AccountError::Store)?;
        let provider: String = db
            .query_row(
                "SELECT provider FROM provider_accounts WHERE id=?1 AND owner=?2
                 AND NOT EXISTS(SELECT 1 FROM native_oauth_accounts WHERE account=?1)",
                params![id, owner.subject()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(AccountError::Forbidden)?;
        if provider.contains("#path:")
            && !std::str::from_utf8(secret).is_ok_and(crate::runner::valid_path_token)
        {
            return Err(AccountError::Invalid);
        }
        let sealed = self.vault.seal(
            &associated_data(id, owner.subject(), &provider, false),
            secret,
        )?;
        db.execute(
            "UPDATE provider_accounts SET nonce=?3, ciphertext=?4 WHERE id=?1 AND owner=?2",
            params![id, owner.subject(), sealed.nonce, sealed.ciphertext],
        )?;
        Ok(())
    }

    pub fn revoke(&self, owner: &Principal, id: &str) -> Result<()> {
        allowed(self.remove_owned(owner, id, false)?)
    }

    pub(super) fn remove_owned(&self, owner: &Principal, id: &str, unlinked: bool) -> Result<bool> {
        let deleted = self.db()?.execute(
            "DELETE FROM provider_accounts WHERE id=?1 AND owner=?2
             AND (NOT ?3 OR NOT EXISTS (SELECT 1 FROM account_links WHERE account=?1))",
            params![id, owner.subject(), unlinked],
        )?;
        Ok(deleted == 1)
    }

    pub(crate) fn linked_accounts(
        &self,
        app: &str,
        principal: &Principal,
        slot: &Slot<'_>,
    ) -> Result<Vec<LinkedAccount>> {
        let db = self.db()?;
        let shared = slot.scope == SlotScope::App;
        require_app_access(&db, app, principal, shared)?;
        Ok(
            Self::matching_bindings(&db, app, Caller::User(principal), slot, None)?
                .into_iter()
                .map(LinkedAccount::from)
                .collect(),
        )
    }

    pub(crate) fn workspace_account_options(
        &self,
        agent: &AuthorizedAgent,
        app: &str,
        manifest: &crate::runner::Manifest,
    ) -> Result<Option<AccountOptions>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        Self::account_options(&tx, agent, app, manifest)
    }

    pub(super) fn account_options(
        db: &Connection,
        agent: &AuthorizedAgent,
        app: &str,
        manifest: &crate::runner::Manifest,
    ) -> Result<Option<AccountOptions>> {
        if !db
            .prepare_cached(
                "SELECT 1 FROM oauth_clients WHERE id=?1 AND owner=?2 AND registration IS NOT NULL",
            )?
            .exists(params![agent.grant_id(), agent.principal().subject()])?
        {
            return Ok(None);
        }
        let mut policy = account_policy::agent_policy(db, agent)?;
        let account_policy::PersonalAccountPolicy::Selected { accounts } = &mut policy else {
            return Ok(None);
        };
        accounts.retain(|entry| entry.app == app);
        let mut choices = BTreeMap::new();
        let mut keys = Vec::new();
        for (name, declaration) in &manifest.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope != SlotScope::Personal {
                continue;
            }
            for binding in
                Self::matching_bindings(db, app, Caller::User(agent.principal()), &slot, None)?
            {
                if !policy.allows(app, &binding.account, binding.alternative) {
                    keys.push((name, binding.approval_key()));
                    choices.insert(binding.account.clone(), LinkedAccount::from(binding));
                }
            }
        }
        if choices.is_empty() {
            return Ok(None);
        }
        let choices = choices.into_values().collect::<Vec<_>>();
        let snapshot = serde_json::to_vec(&(agent.grant_id(), app, policy, keys, &choices))
            .map_err(|_| AccountError::Store)?;
        Ok(Some(AccountOptions {
            revision: hex::encode(super::digest(&snapshot)),
            choices,
        }))
    }

    pub(crate) fn agent_account_choices(
        &self,
        agent: &AuthorizedAgent,
        app: &str,
        slot: &Slot<'_>,
    ) -> Result<Vec<LinkedAccount>> {
        let db = self.db()?;
        let read = db.unchecked_transaction()?;
        let policy = account_policy::agent_policy(&read, agent)?;
        if slot.scope != SlotScope::Personal
            || !matches!(
                policy,
                account_policy::PersonalAccountPolicy::Selected { .. }
            )
        {
            return Ok(vec![]);
        }
        Ok(
            Self::matching_bindings(&read, app, Caller::Agent(agent), slot, None)?
                .into_iter()
                .filter(|row| row.permitted(&policy, app, None))
                .map(LinkedAccount::from)
                .collect(),
        )
    }

    pub(crate) fn authorized_accounts(
        &self,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
    ) -> Result<Vec<LinkedAccount>> {
        let db = self.db()?;
        let read = db.unchecked_transaction()?;
        if slot.scope == SlotScope::App {
            let actor = match caller {
                Caller::Agent(agent) => agent.principal(),
                Caller::User(user) | Caller::Selected(user, _) => user,
                Caller::Background => return Err(AccountError::Forbidden),
            };
            require_app_access(&read, app, actor, true)?;
        }
        match Self::read_bindings(&read, app, caller, slot, None) {
            Err(AccountError::OutsideConnection) => Ok(Vec::new()),
            other => Ok(other?.into_iter().map(LinkedAccount::from).collect()),
        }
    }

    fn check_link(
        db: &Connection,
        app: &str,
        principal: &Principal,
        slot: &Slot<'_>,
        selected: Option<&str>,
        expected: &str,
    ) -> Result<()> {
        let current = Self::matching_bindings(db, app, Caller::User(principal), slot, selected)?;
        let current = current
            .iter()
            .find(|link| selected.is_some() || !link.alternative);
        if current.map_or("", |binding| binding.account.as_str()) != expected {
            return Err(AccountError::StaleApproval);
        }
        Ok(())
    }

    pub fn link(
        &self,
        app: &str,
        principal: &Principal,
        slot: &Slot<'_>,
        account: Option<&str>,
    ) -> Result<()> {
        self.change_link(
            app,
            principal,
            slot,
            &LinkChange::Account(account.map(str::to_owned)),
            None,
        )
    }

    fn occupied(db: &Connection, app: &str, user: &Principal, slot: &Slot<'_>) -> Result<bool> {
        Ok(db
            .prepare_cached(
                "SELECT 1 FROM account_links l
                LEFT JOIN personal_alternatives alt USING(app,slot,subject,account)
                WHERE l.app=?1 AND l.slot=?2 AND l.subject=?3 AND alt.account IS NULL",
            )?
            .exists(params![
                app,
                slot.name,
                subject_for(slot.scope, user.subject())
            ])?)
    }

    pub(crate) fn link_occupied(
        &self,
        app: &str,
        user: &Principal,
        slot: &Slot<'_>,
    ) -> Result<bool> {
        let db = self.db()?;
        require_app_access(&db, app, user, slot.scope == SlotScope::App)?;
        Self::occupied(&db, app, user, slot)
    }

    pub(super) fn connect_token(
        &self,
        app: &str,
        user: &Principal,
        slot: &Slot<'_>,
        label: &str,
        token: &[u8],
    ) -> Result<Account> {
        allowed(slot.scope == SlotScope::Personal && !slot.many)?;
        self.write(|tx| {
            require_app_access(tx, app, user, false)?;
            if Self::occupied(tx, app, user, slot)? {
                return Err(AccountError::StaleApproval);
            }
            let account = self.insert_account(tx, user, slot.provider, label, token, false)?;
            write_link(tx, app, user, slot, &account.id, false)?;
            Ok(account)
        })
    }

    pub(super) fn change_link(
        &self,
        app: &str,
        principal: &Principal,
        slot: &Slot<'_>,
        change: &LinkChange,
        expected_link: Option<&str>,
    ) -> Result<()> {
        required(slot.name)?;
        let personal = slot.scope == SlotScope::Personal && !slot.many;
        if slot.many && expected_link.is_some() {
            return Err(AccountError::Invalid);
        }
        self.write(|tx| {
            require_app_access(tx, app, principal, slot.scope == SlotScope::App)?;
            if let Some(expected) = expected_link {
                Self::check_link(tx, app, principal, slot, None, expected)?;
            }
            let subject = subject_for(slot.scope, principal.subject());
            match change {
                LinkChange::Account(Some(id)) => write_link(tx, app, principal, slot, id, false),
                LinkChange::Account(None) if !slot.many => clear_default(tx, app, slot.name, subject),
                LinkChange::Add(id) if personal => write_link(tx, app, principal, slot, id, true),
                LinkChange::Unlink(id) if slot.many || personal => {
                    required(id)?;
                    tx.execute(
                        "DELETE FROM account_links WHERE app=?1 AND slot=?2 AND subject=?3 AND account=?4",
                        params![app, slot.name, subject, id],
                    )?;
                    Ok(())
                }
                LinkChange::Default(id) if personal => {
                    let links = Self::matching_bindings(tx, app, Caller::User(principal), slot, None)?;
                    allowed(links.iter().any(|link| link.account == *id))?;
                    if let Some(previous) = links.iter().find(|link| !link.alternative && link.account != *id) {
                        mark_alternative(tx, app, slot.name, subject, &previous.account)?;
                    }
                    tx.execute(
                        "DELETE FROM personal_alternatives WHERE app=?1 AND slot=?2 AND subject=?3 AND account=?4",
                        params![app, slot.name, subject, id],
                    )?;
                    Ok(())
                }
                _ => Err(AccountError::Invalid),
            }
        })
    }

    pub fn resolve(
        &self,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
    ) -> Result<ResolvedAccount> {
        match self.resolve_credential(app, caller, slot, None, None)? {
            AccountCredential::Bearer(account) => Ok(account),
            AccountCredential::OAuth { .. } => Err(AccountError::Forbidden),
        }
    }

    pub(super) fn resolve_credential(
        &self,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        selected: Option<&str>,
        approved: Option<&str>,
    ) -> Result<AccountCredential> {
        let db = self.db.lock().map_err(|_| AccountError::Store)?;
        let binding = match Self::read_binding(&db, app, caller, slot, selected) {
            Err(AccountError::MissingLink) if approved.is_some() => {
                return Err(AccountError::StaleApproval);
            }
            result => result?,
        };
        if approved.is_some_and(|key| binding.approval_key() != key) {
            return Err(AccountError::StaleApproval);
        }
        if binding.oauth {
            let (nonce, bundle) = self.open_grant(
                &db,
                &binding.account,
                &binding.owner,
                slot.provider,
                binding.sealed,
            )?;
            Ok(AccountCredential::OAuth {
                version: OAuthVersion {
                    id: binding.account,
                    owner: binding.owner,
                    nonce,
                },
                bundle,
            })
        } else {
            let secret = self.vault.open(
                &associated_data(&binding.account, &binding.owner, slot.provider, false),
                &binding.sealed,
            )?;
            Ok(AccountCredential::Bearer(ResolvedAccount {
                id: binding.account,
                oauth: false,
                combined: false,
                secret,
            }))
        }
    }

    fn open_grant(
        &self,
        db: &Connection,
        account: &str,
        owner: &str,
        provider: &str,
        sealed: Sealed,
    ) -> Result<(Vec<u8>, Box<TokenBundle>)> {
        let open = |provider: &str, sealed: &Sealed| {
            self.vault
                .open(&associated_data(account, owner, provider, true), sealed)
        };
        let stored = open(provider, &sealed)?;
        let (source, nonce, bundle) =
            match serde_json::from_slice(&stored).map_err(|_| AccountError::Cipher)? {
                StoredGrant::Token(bundle) => (provider.to_owned(), sealed.nonce, bundle),
                StoredGrant::Shared { source } => {
                    let shared = sealed_grant(db, account, &source)?.ok_or(AccountError::Cipher)?;
                    let bundle = TokenBundle::decode(&open(&source, &shared)?)?;
                    (source, shared.nonce, Box::new(bundle))
                }
            };
        if bundle.provider() != source {
            return Err(AccountError::Cipher);
        }
        Ok((nonce, bundle))
    }

    pub(crate) fn with_review_links<T>(
        &self,
        app: &str,
        approver: &Principal,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        review: impl FnOnce(Vec<Vec<ReviewLink>>) -> T,
    ) -> Result<T> {
        self.write(|tx| {
            require_app_access(tx, app, approver, matches!(caller, Caller::Background))?;
            let links = Self::review_links(tx, app, caller, slots)?;
            let value = review(links);
            Ok(value)
        })
    }

    pub(crate) fn approved_links_current(
        &self,
        app: &str,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        approved: &BTreeMap<String, String>,
    ) -> Result<bool> {
        let db = self.db()?;
        let links = Self::review_links(&db, app, caller, slots)?;
        let current: BTreeMap<_, _> = slots
            .iter()
            .zip(links)
            .flat_map(|(slot, links)| {
                links
                    .into_iter()
                    .map(|link| (slot.binding_key(&link.account), link.approval_key))
            })
            .collect();
        Ok(&current == approved)
    }

    pub(crate) fn with_workflow_links<T>(
        &self,
        app: &str,
        actor: Option<&Principal>,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        origin: Option<&str>,
        use_links: impl FnOnce(BTreeMap<String, String>, BTreeMap<String, String>) -> T,
    ) -> Result<T> {
        self.write(|db| {
            if let Some(actor) = actor {
                require_app_access(db, app, actor, matches!(caller, Caller::Background))?;
            }
            let links = Self::read_workflow_links(db, app, caller, slots, origin)?;
            Ok(use_links(links.identities, links.credentials))
        })
    }

    pub(crate) fn try_dispatch_workflow<T>(
        &self,
        app: &str,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        origin: Option<&str>,
        dispatch: impl FnOnce(WorkflowLinks) -> T,
    ) -> Result<Option<T>> {
        use std::sync::TryLockError;
        let db = match self.db.try_lock() {
            Ok(db) => db,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err(AccountError::Store),
        };
        db.busy_timeout(Duration::ZERO)?;
        let tx = rusqlite::Transaction::new_unchecked(&db, TransactionBehavior::Immediate);
        db.busy_timeout(ACCOUNT_BUSY_TIMEOUT)?;
        let tx = match tx {
            Err(error) if crate::sqlite::busy(&error) => return Ok(None),
            other => other?,
        };
        let links = Self::read_workflow_links(&tx, app, caller, slots, origin)?;
        Ok(Some(dispatch(links)))
    }

    pub(crate) fn workflow_links(
        &self,
        app: &str,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        origin: Option<&str>,
    ) -> Result<WorkflowLinks> {
        let connection = self.db()?;
        let db = connection.unchecked_transaction()?;
        Self::read_workflow_links(&db, app, caller, slots, origin)
    }

    fn read_workflow_links(
        db: &Connection,
        app: &str,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
        origin: Option<&str>,
    ) -> Result<WorkflowLinks> {
        if let Caller::Agent(agent) = caller {
            super::grants::require_permission(db, agent, super::AgentPermission::Schedule)?;
            super::grants::require_tool(
                db,
                agent,
                app,
                origin.ok_or(AccountError::Forbidden)?,
                Some(false),
            )?;
        }
        let mut identities = BTreeMap::new();
        let mut credentials = BTreeMap::new();
        let visible = Self::review_links(db, app, caller, slots)?;
        for (slot, links) in slots.iter().zip(visible) {
            for link in links {
                let key = slot.binding_key(&link.account);
                credentials.insert(key.clone(), link.approval_key);
                identities.insert(key, link.account);
            }
        }
        Ok(WorkflowLinks {
            identities,
            credentials,
        })
    }

    pub(crate) fn workflow_approval_key(
        &self,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        account: &str,
    ) -> Result<String> {
        let db = self.db()?;
        let binding = Self::read_binding(&db, app, caller, slot, slot.many.then_some(account))?;
        allowed(binding.account == account)?;
        Ok(binding.approval_key())
    }

    pub(crate) fn linked_account_ids(
        &self,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
    ) -> Result<Vec<String>> {
        let db = self.db()?;
        match Self::read_bindings(&db, app, caller, slot, None) {
            Err(AccountError::OutsideConnection) if slot.many => Ok(Vec::new()),
            other => Ok(other?.into_iter().map(|binding| binding.account).collect()),
        }
    }

    fn review_slot(slot: &Slot<'_>, bindings: Vec<Binding>) -> Result<Vec<ReviewLink>> {
        if !slot.many && bindings.len() > 1 {
            return Err(AccountError::ChooseAccount);
        }
        Ok(bindings
            .into_iter()
            .map(|binding| ReviewLink {
                approval_key: binding.approval_key(),
                account: binding.account,
                label: binding.label,
            })
            .collect())
    }

    fn review_links(
        db: &Connection,
        app: &str,
        caller: Caller<'_>,
        slots: &[Slot<'_>],
    ) -> Result<Vec<Vec<ReviewLink>>> {
        let explicit =
            matches!(caller, Caller::Agent(agent) if agent.selected_account(app).is_some());
        slots
            .iter()
            .map(|slot| {
                let visible = match Self::read_bindings(db, app, caller, slot, None) {
                    Err(AccountError::OutsideConnection) if slot.many || !explicit => Vec::new(),
                    other => other?,
                };
                Self::review_slot(slot, visible)
            })
            .collect()
    }

    fn read_binding(
        db: &Connection,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        selected: Option<&str>,
    ) -> Result<Binding> {
        if slot.many != selected.is_some() {
            return Err(AccountError::MissingLink);
        }
        let mut bindings = Self::read_bindings(db, app, caller, slot, selected)?;
        if bindings.len() > 1 {
            return Err(AccountError::ChooseAccount);
        }
        bindings.pop().ok_or(AccountError::MissingLink)
    }

    fn read_bindings(
        db: &Connection,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        selected: Option<&str>,
    ) -> Result<Vec<Binding>> {
        let mut result = Self::matching_bindings(db, app, caller, slot, selected)?;
        if slot.scope == SlotScope::App {
            return Ok(result);
        }
        match caller {
            Caller::User(_) => result.retain(|row| !row.alternative),
            Caller::Agent(agent) => {
                let policy = account_policy::agent_policy(db, agent)?;
                let choice = agent.selected_account(app).filter(|_| !slot.many);
                let linked = !result.is_empty();
                result.retain(|row| row.permitted(&policy, app, choice));
                if result.is_empty() && (linked || choice.is_some()) {
                    return Err(AccountError::OutsideConnection);
                }
            }
            Caller::Selected(_, pins) => {
                result.retain(|link| {
                    pins.get(&slot.binding_key(&link.account))
                        .is_some_and(|key| *key == link.approval_key())
                });
                if selected.is_none()
                    && result.len()
                        != pins
                            .keys()
                            .filter(|key| key.split('/').next() == Some(slot.name))
                            .count()
                {
                    return Err(AccountError::StaleApproval);
                }
            }
            Caller::Background => return Err(AccountError::Forbidden),
        }
        Ok(result)
    }

    fn matching_bindings(
        db: &Connection,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        selected: Option<&str>,
    ) -> Result<Vec<Binding>> {
        let subject = match caller {
            Caller::User(principal) | Caller::Selected(principal, _) => {
                if principal.browser_session.is_some() {
                    require_current_browser_session(db, principal)?;
                }
                allowed(can_use(db, app, principal.subject(), false)?)?;
                subject_for(slot.scope, principal.subject())
            }
            Caller::Agent(agent) => {
                let principal = agent.principal();
                allowed(can_use(db, app, principal.subject(), false)?)?;
                subject_for(slot.scope, principal.subject())
            }
            Caller::Background if slot.scope == SlotScope::App => "",
            Caller::Background => return Err(AccountError::Forbidden),
        };
        let mut statement = db.prepare(
            "SELECT a.id,a.owner,COALESCE(g.nonce,a.nonce),COALESCE(g.ciphertext,a.ciphertext),
             a.label,g.account IS NOT NULL,alt.account IS NOT NULL
             FROM account_links l JOIN provider_accounts a ON a.id=l.account
             LEFT JOIN personal_alternatives alt USING(app,slot,subject,account)
             LEFT JOIN provider_oauth_grants g ON g.account=l.account AND g.provider=l.oauth_grant
             WHERE l.app=?1 AND l.slot=?2 AND l.subject=?3 AND l.oauth_origin IS ?6
             AND (g.provider=?4 OR (a.provider=?4 AND NOT EXISTS (
                 SELECT 1 FROM native_oauth_accounts WHERE account=a.id
             )))
             AND (?3='' OR a.owner=?3)
             AND (?5 IS NULL OR l.account=?5)
             ORDER BY alt.account IS NOT NULL,l.account",
        )?;
        let rows = statement.query_map(
            params![
                app,
                slot.name,
                subject,
                slot.provider,
                selected,
                slot.oauth_origin
            ],
            |row| {
                Ok(Binding {
                    account: row.get(0)?,
                    owner: row.get(1)?,
                    sealed: Sealed {
                        nonce: row.get(2)?,
                        ciphertext: row.get(3)?,
                    },
                    label: row.get(4)?,
                    oauth: row.get(5)?,
                    alternative: row.get(6)?,
                })
            },
        )?;
        let mut result = Vec::new();
        for row in rows {
            let binding = row?;
            if !can_use(db, app, &binding.owner, slot.scope == SlotScope::App)? {
                continue;
            }
            result.push(binding);
        }
        if !slot.many && result.iter().filter(|row| !row.alternative).count() > 1 {
            result.clear();
        }
        Ok(result)
    }

    pub(super) fn review_oauth(
        &self,
        actor: &Principal,
        consent: OAuthConsent<'_>,
    ) -> Result<Option<i64>> {
        let Target::Existing(id) = consent.target else {
            return Ok(None);
        };
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        owned_oauth_identity(&tx, actor, &consent.family, id)?;
        consent.check(&tx, actor)?;
        consent.grant_revision(&tx)
    }

    pub(super) fn bot_grants(
        &self,
        actor: &Principal,
        id: &str,
    ) -> Result<BTreeMap<String, BotGrants>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT g.provider,g.nonce,g.ciphertext FROM provider_oauth_grants g
             JOIN provider_accounts a ON g.account=a.id WHERE a.owner=?1 AND g.account=?2
             ORDER BY g.provider",
        )?;
        let mut groups = BTreeMap::<String, BotGrants>::new();
        let mut rows = query.query(params![actor.subject(), id])?;
        while let Some(row) = rows.next()? {
            let provider: String = row.get(0)?;
            let sealed = Sealed {
                nonce: row.get(1)?,
                ciphertext: row.get(2)?,
            };
            let (_, grant) = self.open_grant(&db, id, actor.subject(), &provider, sealed)?;
            let group = groups.entry(grant.client_id().into()).or_default();
            group.providers.push(provider);
            if let Some(name) = grant.workspace() {
                group.workspaces.insert(name.to_owned());
            }
        }
        Ok(groups)
    }

    pub(super) fn save_custom_oauth(
        &self,
        actor: &Principal,
        save: OAuthConsent<'_>,
        grant_revision: Option<i64>,
        bundle: &TokenBundle,
    ) -> Result<Account> {
        let identity = bundle.identity();
        let encoded = bundle.encode()?;
        self.write(|tx| {
            let resources = save.check(tx, actor)?;
            if let Some(plan) = save.edit {
                plan.check_links(self, tx, save.app, actor)?;
            }
            if save.grant_revision(tx)? != grant_revision {
                return Err(AccountError::StaleApproval);
            }
            let mut account = match save.target {
                Target::New(label) => {
                    let identity = Zeroizing::new(
                        serde_json::to_vec(identity).map_err(|_| AccountError::Cipher)?,
                    );
                    self.insert_account(tx, actor, &save.family, label, &identity, true)?
                }
                Target::Existing(id) => {
                    let (label, sealed) = owned_oauth_identity(tx, actor, &save.family, id)?;
                    let stored = self.vault.open(
                        &associated_data(id, actor.subject(), &save.family, true),
                        &sealed,
                    )?;
                    let former: String =
                        serde_json::from_slice(&stored).map_err(|_| AccountError::Cipher)?;
                    if former != identity {
                        return Err(AccountError::IdentityMismatch);
                    }
                    health::revise_consent(tx, id)?;
                    Account {
                        id: id.clone(),
                        label,
                        provider: save.family.clone(),
                        oauth: true,
                        grants: Vec::new(),
                    }
                }
            };
            let mut attach = Vec::new();
            for (slot, linked) in save.permissions() {
                let current = sealed_grant(tx, &account.id, slot.provider)?;
                let primary = slot.provider == save.slot.provider;
                if save.edit.is_none()
                    && linked != Some(&account.id)
                    && (primary || (current.is_none() && linked.is_none()))
                {
                    attach.push(slot);
                }
                if let Some(current) = current {
                    let (_, prior) =
                        self.open_grant(tx, &account.id, actor.subject(), slot.provider, current)?;
                    prior.check_replacement(bundle)?;
                }
            }
            let reference = serde_json::to_vec(&serde_json::json!({"source": save.slot.provider}))
                .map_err(|_| AccountError::Cipher)?;
            for (slot, _) in save.permissions() {
                let aad = associated_data(&account.id, actor.subject(), slot.provider, true);
                let data = if slot.provider == save.slot.provider {
                    &*encoded
                } else {
                    &reference
                };
                let sealed = self.vault.seal(&aad, data)?;
                tx.execute(
                    "INSERT INTO provider_oauth_grants VALUES (?1,?2,?3,?4,?5)
                     ON CONFLICT(account,provider) DO UPDATE SET resources=excluded.resources,
                         nonce=excluded.nonce, ciphertext=excluded.ciphertext",
                    params![
                        account.id,
                        slot.provider,
                        resources,
                        sealed.nonce,
                        sealed.ciphertext
                    ],
                )?;
            }
            for slot in attach {
                write_link(tx, save.app, actor, slot, &account.id, save.additional)?;
            }
            if let Some(plan) = save.edit {
                plan.apply(self, tx, save.app, actor, Some(&account.id))?;
            }
            account.grants = tx
                .prepare(
                    "SELECT provider FROM provider_oauth_grants WHERE account=?1 ORDER BY provider",
                )?
                .query_map([&account.id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(account)
        })
    }

    pub(super) fn replace_oauth(
        &self,
        provider: &str,
        version: &OAuthVersion,
        encoded: &[u8],
    ) -> Result<bool> {
        self.write(|tx| {
            let aad = associated_data(&version.id, &version.owner, provider, true);
            let sealed = self.vault.seal(&aad, encoded)?;
            let changed = tx.execute(
                "UPDATE provider_oauth_grants SET nonce=?4, ciphertext=?5
                 WHERE account=?1 AND provider=?2 AND nonce=?3",
                params![
                    version.id,
                    provider,
                    version.nonce,
                    sealed.nonce,
                    sealed.ciphertext
                ],
            )?;
            Ok(changed == 1)
        })
    }

    pub(crate) fn seal_webhook(&self, id: &str, data: &[u8]) -> Result<Vec<u8>> {
        self.vault
            .seal_blob(format!("runtap-managed-webhook-v1:{id}").as_bytes(), data)
    }

    pub(crate) fn open_webhook(&self, id: &str, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        self.vault
            .open_blob(format!("runtap-managed-webhook-v1:{id}").as_bytes(), blob)
    }
}

impl OAuthConsent<'_> {
    fn permissions(&self) -> impl Iterator<Item = (&Slot<'_>, Option<&str>)> {
        std::iter::once((&self.slot, self.linked))
            .chain(self.included.iter().map(|(slot, linked)| (slot, *linked)))
    }

    pub(super) fn grant_revision(&self, db: &Connection) -> Result<Option<i64>> {
        let Target::Existing(id) = self.target else {
            return Ok(None);
        };
        if self.bot {
            return Ok(Some(db.query_row(
                "SELECT COALESCE((SELECT revision FROM oauth_consent_revision WHERE account=?1),0)",
                [id],
                |row| row.get(0),
            )?));
        }
        Ok(db
            .query_row(
                "SELECT COALESCE(r.revision,0) FROM provider_oauth_grants g
             LEFT JOIN oauth_consent_revision r USING(account)
             WHERE g.account=?1 AND g.provider=?2",
                params![id, self.slot.provider],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn check(&self, tx: &Connection, actor: &Principal) -> Result<String> {
        require_current_browser_session(tx, actor)?;
        allowed(can_use(
            tx,
            self.app,
            actor.subject(),
            self.slot.scope == SlotScope::App,
        )?)?;
        let additive = self.slot.many || self.additional;
        let selected = match self.target {
            Target::Existing(id) if additive => Some(id.as_str()),
            _ => None,
        };
        if !additive || selected.is_some() {
            Accounts::check_link(
                tx,
                self.app,
                actor,
                &self.slot,
                selected,
                self.linked.unwrap_or_default(),
            )?;
        }
        for (slot, linked) in &self.included {
            Accounts::check_link(tx, self.app, actor, slot, None, linked.unwrap_or_default())?;
            if self.edit.is_none()
                && linked.is_some()
                && let Target::Existing(id) = self.target
                && sealed_grant(tx, id, slot.provider)?.is_none()
            {
                return Err(AccountError::StaleApproval);
            }
        }
        let origin = self.slot.oauth_origin.ok_or(AccountError::Invalid)?;
        let resources = if let Some((id, revision, request)) = self.client_revision {
            provider_clients::approved_resources(
                tx,
                actor,
                id,
                revision,
                request,
                self.allowed_origins,
            )?
        } else {
            vec![origin]
        };
        let resources = serde_json::to_string(&resources).map_err(|_| AccountError::Invalid)?;
        if let Target::Existing(id) = self.target {
            let other = tx
                .prepare_cached(
                    "SELECT 1 FROM account_links WHERE account=?1 AND oauth_grant=?2
                 AND oauth_origin NOT IN (SELECT value FROM json_each(?3))
                 AND NOT (app=?4 AND slot=?5 AND subject=?6)",
                )?
                .exists(params![
                    id,
                    self.slot.provider,
                    resources,
                    self.app,
                    self.slot.name,
                    subject_for(self.slot.scope, actor.subject()),
                ])?;
            if other {
                return Err(AccountError::IncompleteGrant);
            }
        }
        Ok(resources)
    }
}

fn sealed_grant(db: &Connection, account: &str, provider: &str) -> Result<Option<Sealed>> {
    Ok(db
        .query_row(
            "SELECT nonce,ciphertext FROM provider_oauth_grants WHERE account=?1 AND provider=?2",
            params![account, provider],
            |row| {
                Ok(Sealed {
                    nonce: row.get(0)?,
                    ciphertext: row.get(1)?,
                })
            },
        )
        .optional()?)
}

fn owned_oauth_identity(
    db: &Connection,
    actor: &Principal,
    family: &str,
    id: &str,
) -> Result<(String, Sealed)> {
    db.query_row(
        "SELECT a.label,a.nonce,a.ciphertext FROM provider_accounts a
         JOIN native_oauth_accounts n ON a.id=n.account
         WHERE a.id=?1 AND a.owner=?2 AND a.provider=?3",
        params![id, actor.subject(), family],
        |row| {
            Ok((
                row.get(0)?,
                Sealed {
                    nonce: row.get(1)?,
                    ciphertext: row.get(2)?,
                },
            ))
        },
    )
    .optional()?
    .ok_or(AccountError::Forbidden)
}

const MAX_LINKS: i64 = 32;

fn clear_default(db: &Connection, app: &str, slot: &str, subject: &str) -> Result<()> {
    db.execute(
        "DELETE FROM account_links WHERE app=?1 AND slot=?2 AND subject=?3
         AND account NOT IN (SELECT account FROM personal_alternatives WHERE app=?1 AND slot=?2 AND subject=?3)",
        params![app, slot, subject],
    )?;
    Ok(())
}

fn mark_alternative(
    db: &Connection,
    app: &str,
    slot: &str,
    subject: &str,
    account: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO personal_alternatives VALUES (?1,?2,?3,?4)",
        params![app, slot, subject, account],
    )?;
    Ok(())
}

fn write_link(
    db: &Connection,
    app: &str,
    actor: &Principal,
    slot: &Slot<'_>,
    account: &str,
    alternative: bool,
) -> Result<()> {
    let subject = subject_for(slot.scope, actor.subject());
    allowed(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_accounts a WHERE a.id=?1 AND a.owner=?2 AND
            ((?4 IS NULL AND a.provider=?3 AND NOT EXISTS(SELECT 1 FROM native_oauth_accounts WHERE account=a.id))
             OR EXISTS(SELECT 1 FROM provider_oauth_grants WHERE account=a.id AND provider=?3
                       AND ?4 IN (SELECT value FROM json_each(resources)))))",
        params![account, actor.subject(), slot.provider, slot.oauth_origin],
        |row| row.get(0),
    )?)?;
    if slot.scope == SlotScope::Personal {
        db.execute(
            "DELETE FROM account_links WHERE app=?1 AND slot=?2 AND subject=?3
             AND (oauth_origin IS NOT ?5 OR
                  COALESCE(oauth_grant,(SELECT provider FROM provider_accounts WHERE id=account))<>?4)",
            params![app, slot.name, subject, slot.provider, slot.oauth_origin],
        )?;
    }
    if !slot.many && !alternative {
        clear_default(db, app, slot.name, subject)?;
    }
    if slot.many || slot.scope == SlotScope::Personal {
        let count = db.query_row(
            "SELECT count(*) FROM account_links l JOIN provider_accounts a ON a.id=l.account
             WHERE l.app=?1 AND l.slot=?2 AND l.subject=?3 AND l.account<>?4
               AND l.oauth_origin IS ?5 AND COALESCE(l.oauth_grant,a.provider)=?6",
            params![
                app,
                slot.name,
                subject,
                account,
                slot.oauth_origin,
                slot.provider
            ],
            |row| row.get::<_, i64>(0),
        )?;
        if count >= MAX_LINKS {
            return Err(AccountError::Invalid);
        }
    }
    let written = db.execute(
        "INSERT INTO account_links VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(app,slot,subject,account) DO UPDATE SET
            oauth_grant=excluded.oauth_grant,oauth_origin=excluded.oauth_origin WHERE NOT ?7",
        params![
            app,
            slot.name,
            subject,
            account,
            slot.oauth_origin.map(|_| slot.provider),
            slot.oauth_origin,
            alternative,
        ],
    )?;
    if alternative {
        if written > 0 {
            mark_alternative(db, app, slot.name, subject, account)?;
        }
    } else if slot.scope == SlotScope::Personal {
        db.execute(
            "DELETE FROM personal_alternatives WHERE app=?1 AND slot=?2 AND subject=?3 AND account=?4",
            params![app, slot.name, subject, account],
        )?;
    }
    Ok(())
}

fn associated_data(id: &str, owner: &str, provider: &str, oauth: bool) -> Vec<u8> {
    let fields = [id, owner, provider, "native-oauth"];
    let count = if oauth { 4 } else { 3 };
    serde_json::to_vec(&fields[..count]).expect("string array serializes")
}

pub(super) fn require_current_browser_session(db: &Connection, actor: &Principal) -> Result<()> {
    allowed(actor.current_browser(db)?.is_some())
}

fn subject_for(scope: SlotScope, subject: &str) -> &str {
    match scope {
        SlotScope::Personal => subject,
        SlotScope::App => "",
    }
}

fn required(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 160 {
        return Err(AccountError::Invalid);
    }
    Ok(())
}

fn allowed(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(AccountError::Forbidden)
}

pub(super) fn require_owner(db: &Connection, app: &str, subject: &str) -> Result<()> {
    allowed(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM apps WHERE app=?1 AND owner=?2)",
        params![app, subject],
        |row| row.get(0),
    )?)
}

fn require_current_session(db: &Connection, actor: &Principal) -> Result<()> {
    allowed(actor.session_current(db)?)
}

fn require_app_access(db: &Connection, app: &str, actor: &Principal, editing: bool) -> Result<()> {
    require_current_session(db, actor)?;
    allowed(can_use(db, app, actor.subject(), editing)?)
}

fn require_publisher(db: &Connection, source: Option<&str>, actor: &Principal) -> Result<()> {
    match source {
        Some(app) => require_app_access(db, app, actor, true),
        None => require_current_session(db, actor),
    }
}

fn check_new_app(
    db: &Connection,
    source: Option<&str>,
    destination: &str,
    actor: &Principal,
) -> Result<()> {
    require_publisher(db, source, actor)?;
    check_app_id(db, destination, actor)
}

fn check_app_id(db: &Connection, destination: &str, actor: &Principal) -> Result<()> {
    app_lifecycle::available_id(db, destination)?;
    let owner = db
        .query_row(
            "SELECT owner FROM apps WHERE app=?1",
            [destination],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(owner) = owner {
        allowed(owner == actor.subject())?;
        return Err(AccountError::AppExists);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_apps WHERE app=?1)",
        [destination],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(AccountError::AppExists);
    }
    Ok(())
}

fn clear_app_claim(db: &Connection, app: &str, stage: &str) -> Result<()> {
    db.execute(
        "DELETE FROM pending_apps WHERE app=?1 AND stage=?2",
        params![app, stage],
    )?;
    Ok(())
}

fn app_claim_pending(db: &Connection, app: &str, stage: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_apps WHERE app=?1 AND stage=?2)",
        params![app, stage],
        |row| row.get(0),
    )?)
}

pub(crate) fn can_use(db: &Connection, app: &str, subject: &str, editing: bool) -> Result<bool> {
    if !user_active(db, subject)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_permissions WHERE app=?1 AND subject=?2 AND (editor=1 OR ?3=0))",
        params![app, subject, editing], |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERSONAL: Slot<'static> = Slot {
        name: "person",
        oauth_origin: None,
        provider: "fixture-provider",
        scope: SlotScope::Personal,
        many: false,
    };
    const APP: Slot<'static> = Slot {
        name: "service",
        oauth_origin: None,
        provider: "fixture-provider",
        scope: SlotScope::App,
        many: false,
    };

    #[test]
    fn personal_token_connection_requires_a_vacant_personal_destination() {
        let home = tempfile::tempdir().unwrap();
        let db = Accounts::open(home.path()).unwrap();
        db.unlock(VaultKey::new(Zeroizing::new([1; 32]))).unwrap();
        let user = crate::access::users::fixture_principal(home.path(), "owner");
        let guest = crate::access::users::fixture_principal(home.path(), "guest");
        db.register_app("journal", &user).unwrap();
        let connect = |actor: &Principal, slot: &Slot| {
            db.connect_token("journal", actor, slot, "Work", b"fixture")
        };
        assert!(connect(&guest, &PERSONAL).is_err());
        assert!(connect(&user, &APP).is_err());
        let id = connect(&user, &PERSONAL).unwrap().id;
        assert!(matches!(
            connect(&user, &PERSONAL),
            Err(AccountError::StaleApproval)
        ));
        assert_eq!(db.list(&user).unwrap().len(), 1);
        assert!(db.list(&guest).unwrap().is_empty());
        assert_eq!(
            db.resolve("journal", Caller::User(&user), &PERSONAL)
                .unwrap()
                .id,
            id
        );
        db.db().unwrap().execute_batch("CREATE TRIGGER reject_link BEFORE INSERT ON account_links BEGIN SELECT RAISE(FAIL,'fixture');END;").unwrap();
        db.link("journal", &user, &PERSONAL, None).unwrap();
        assert!(connect(&user, &PERSONAL).is_err());
        assert_eq!(db.list(&user).unwrap().len(), 1);
        assert!(
            db.linked_accounts("journal", &user, &PERSONAL)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn stale_slot_changes_preserve_the_newer_link() {
        let profile = tempfile::tempdir().unwrap();
        let db = Accounts::open(profile.path()).unwrap();
        db.unlock(VaultKey::new(Zeroizing::new([1; 32]))).unwrap();
        let owner = crate::access::users::fixture_principal(profile.path(), "owner");
        db.register_app("ledger", &owner).unwrap();
        let a = db.create_account(&owner, APP.provider, "A", b"a").unwrap();
        let b = db.create_account(&owner, APP.provider, "B", b"b").unwrap();
        for slot in [&APP, &PERSONAL] {
            let change = |expected: &str, next: Option<&str>| {
                db.change_link(
                    "ledger",
                    &owner,
                    slot,
                    &LinkChange::Account(next.map(str::to_owned)),
                    Some(expected),
                )
            };
            change("", Some(&a.id)).unwrap();
            assert!(matches!(
                change("", Some(&b.id)),
                Err(AccountError::StaleApproval)
            ));
            change(&a.id, Some(&b.id)).unwrap();
            assert!(matches!(
                change(&a.id, None),
                Err(AccountError::StaleApproval)
            ));
            change(&b.id, None).unwrap();
            assert!(matches!(
                change(&b.id, Some(&a.id)),
                Err(AccountError::StaleApproval)
            ));
        }
    }

    #[test]
    fn canonical_account_links_and_credentials_reopen() {
        let profile = tempfile::tempdir().unwrap();
        let db = Accounts::open(profile.path()).unwrap();
        let unlock = |accounts: &Accounts| {
            accounts
                .unlock(VaultKey::new(Zeroizing::new([1; 32])))
                .unwrap()
        };
        unlock(&db);
        let owner = crate::access::users::fixture_principal(profile.path(), "owner");
        let app = "ledger";
        db.register_app(app, &owner).unwrap();
        let first = db
            .create_account(&owner, PERSONAL.provider, "First", b"first")
            .unwrap();
        let second = db
            .create_account(&owner, PERSONAL.provider, "Second", b"second")
            .unwrap();
        db.link(app, &owner, &PERSONAL, Some(&first.id)).unwrap();
        db.link(app, &owner, &APP, Some(&second.id)).unwrap();
        drop(db);
        let db = Accounts::open(profile.path()).unwrap();
        unlock(&db);
        let caller = Caller::User(&owner);
        assert_eq!(
            db.resolve(app, caller, &PERSONAL).unwrap().broker_secret(),
            b"first"
        );
        assert_eq!(
            db.resolve(app, Caller::Background, &APP)
                .unwrap()
                .broker_secret(),
            b"second"
        );
        let many = Slot {
            many: true,
            ..PERSONAL
        };
        db.link(app, &owner, &many, Some(&second.id)).unwrap();
        drop(db);
        let db = Accounts::open(profile.path()).unwrap();
        unlock(&db);
        assert_eq!(db.linked_account_ids(app, caller, &many).unwrap().len(), 2);
        let labels = |provider: &str, many: bool| {
            let manifest = serde_json::from_value(serde_json::json!({
                "accounts":{"person":{"origin":provider,"scope":"personal","many":many}},
                "publicOrigins":[], "migrations":[], "skills":{}, "tools":[]
            }))
            .unwrap();
            db.personal_links(app, &owner, &manifest).unwrap()
        };
        assert_eq!(labels(PERSONAL.provider, true).len(), 2);
        assert!(labels(PERSONAL.provider, false).is_empty());
        assert!(labels("another-provider", true).is_empty());
        assert!(matches!(
            db.resolve(app, caller, &PERSONAL),
            Err(AccountError::MissingLink)
        ));
        assert!(matches!(
            db.connect_token(app, &owner, &PERSONAL, "Third", b"third"),
            Err(AccountError::StaleApproval)
        ));
        assert_eq!(db.list(&owner).unwrap().len(), 2);
        assert_eq!(db.linked_account_ids(app, caller, &many).unwrap().len(), 2);
        db.link(app, &owner, &PERSONAL, Some(&second.id)).unwrap();
        assert_eq!(
            labels(PERSONAL.provider, false)
                .into_values()
                .collect::<Vec<_>>(),
            ["Second"]
        );
        assert_eq!(
            db.resolve(app, caller, &PERSONAL).unwrap().broker_secret(),
            b"second"
        );
    }

    #[test]
    fn caller_and_app_links_are_separate_and_rechecked() {
        let profile = tempfile::tempdir().unwrap();
        let db = Accounts::open(profile.path()).unwrap();
        db.unlock(VaultKey::new(Zeroizing::new([1; 32]))).unwrap();
        let alice = crate::access::users::fixture_principal(profile.path(), "alice");
        let bob = crate::access::users::fixture_principal(profile.path(), "bob");
        let owner = crate::access::users::fixture_principal(profile.path(), "owner");
        let app = "ledger";
        db.register_app(app, &owner).unwrap();
        assert!(matches!(
            db.register_app(app, &bob),
            Err(AccountError::Forbidden)
        ));
        db.set_role(app, &owner, &alice, Some(AppRole::Editor))
            .unwrap();
        db.set_role(app, &owner, &bob, Some(AppRole::User)).unwrap();

        let a = db
            .create_account(&alice, PERSONAL.provider, "Alice", b"fixture Alice")
            .unwrap();
        let b = db
            .create_account(&bob, PERSONAL.provider, "Bob", b"fixture Bob")
            .unwrap();
        assert_eq!(db.list(&alice).unwrap()[0].id, a.id);
        assert!(matches!(
            db.link(app, &bob, &PERSONAL, Some(&a.id)),
            Err(AccountError::Forbidden)
        ));
        assert!(matches!(
            db.link(app, &bob, &APP, Some(&b.id)),
            Err(AccountError::Forbidden)
        ));
        db.link(app, &alice, &PERSONAL, Some(&a.id)).unwrap();
        db.link(app, &alice, &APP, Some(&a.id)).unwrap();
        let extra = db
            .create_account(&alice, PERSONAL.provider, "Work", b"fixture work")
            .unwrap();
        let add_work = || {
            db.change_link(
                app,
                &alice,
                &PERSONAL,
                &LinkChange::Add(extra.id.clone()),
                Some(&a.id),
            )
        };
        add_work().unwrap();
        assert_eq!(db.linked_accounts(app, &alice, &PERSONAL).unwrap().len(), 2);
        assert!(matches!(
            db.resolve(app, Caller::User(&bob), &PERSONAL),
            Err(AccountError::MissingLink)
        ));
        db.link(app, &bob, &PERSONAL, Some(&b.id)).unwrap();

        assert_eq!(
            db.resolve(app, Caller::User(&alice), &PERSONAL)
                .unwrap()
                .broker_secret(),
            b"fixture Alice"
        );
        assert_eq!(
            db.resolve(app, Caller::User(&bob), &PERSONAL)
                .unwrap()
                .broker_secret(),
            b"fixture Bob"
        );
        assert_eq!(
            db.resolve(app, Caller::User(&bob), &APP)
                .unwrap()
                .broker_secret(),
            b"fixture Alice"
        );
        assert_eq!(db.resolve(app, Caller::Background, &APP).unwrap().id, a.id);
        assert!(matches!(
            db.resolve(app, Caller::Background, &PERSONAL),
            Err(AccountError::Forbidden)
        ));

        db.set_role(app, &owner, &alice, Some(AppRole::User))
            .unwrap();
        assert!(matches!(
            db.resolve(app, Caller::User(&bob), &APP),
            Err(AccountError::MissingLink)
        ));
        db.set_role(app, &owner, &alice, None).unwrap();
        assert!(matches!(
            db.resolve(app, Caller::User(&alice), &PERSONAL),
            Err(AccountError::Forbidden)
        ));
        db.set_role(app, &owner, &alice, Some(AppRole::Editor))
            .unwrap();
        assert!(matches!(
            db.resolve(app, Caller::User(&alice), &PERSONAL),
            Err(AccountError::MissingLink)
        ));
        assert!(matches!(
            db.resolve(app, Caller::User(&bob), &APP),
            Err(AccountError::MissingLink)
        ));
        assert!(
            db.linked_accounts(app, &alice, &PERSONAL)
                .unwrap()
                .is_empty()
        );
        db.link(app, &alice, &PERSONAL, Some(&a.id)).unwrap();
        add_work().unwrap();
        db.revoke(&alice, &a.id).unwrap();
        assert!(matches!(
            db.resolve(app, Caller::User(&alice), &PERSONAL),
            Err(AccountError::MissingLink)
        ));
        assert_eq!(
            db.linked_accounts(app, &alice, &PERSONAL).unwrap()[0].id,
            extra.id
        );
        db.revoke(&bob, &b.id).unwrap();
        assert!(matches!(
            db.resolve(app, Caller::User(&bob), &PERSONAL),
            Err(AccountError::MissingLink)
        ));
    }

    #[test]
    fn app_copy_rolls_back_ownership_and_starts_without_account_links() {
        let profile = tempfile::tempdir().unwrap();
        let accounts = Accounts::open(profile.path()).unwrap();
        accounts
            .unlock(VaultKey::new(Zeroizing::new([1; 32])))
            .unwrap();
        let owner = crate::access::users::fixture_principal(profile.path(), "source owner");
        let editor = crate::access::users::fixture_principal(profile.path(), "source editor");
        accounts.register_app("source", &owner).unwrap();
        accounts
            .set_role("source", &owner, &editor, Some(AppRole::Editor))
            .unwrap();
        let account = accounts
            .create_account(&owner, APP.provider, "Source integration", b"fixture token")
            .unwrap();
        accounts
            .link("source", &owner, &APP, Some(&account.id))
            .unwrap();

        let failed: Result<Result<()>> = accounts.publish_app(
            Some("source"),
            "copy",
            "stage-a",
            &editor,
            || Err(AccountError::Store),
            || Ok(()),
        );
        assert!(matches!(failed, Ok(Err(AccountError::Store))));
        assert!(!accounts.owns_app("copy", &editor).unwrap());
        let published: Result<Result<()>> = accounts.publish_app(
            Some("source"),
            "copy",
            "stage-b",
            &editor,
            || Ok(()),
            || Ok(()),
        );
        published.unwrap().unwrap();
        accounts
            .db()
            .unwrap()
            .execute(
                "INSERT INTO pending_apps VALUES ('interrupted','stage-c')",
                [],
            )
            .unwrap();
        assert!(matches!(
            accounts.check_app_copy("source", "interrupted", &editor),
            Err(AccountError::AppExists)
        ));
        assert!(accounts.register_app("interrupted", &owner).is_err());
        assert!(!accounts.owns_app("interrupted", &owner).unwrap());
        accounts
            .recover_app_claims(|app, stage| {
                assert_eq!((app, stage), ("interrupted", "stage-c"));
                Ok(())
            })
            .unwrap();
        accounts
            .check_app_copy("source", "interrupted", &editor)
            .unwrap();
        assert!(accounts.owns_app("copy", &editor).unwrap());
        assert!(!accounts.can_use("copy", &owner).unwrap());
        assert!(matches!(
            accounts.resolve("copy", Caller::Background, &APP),
            Err(AccountError::MissingLink)
        ));
        assert_eq!(
            accounts
                .resolve("source", Caller::Background, &APP)
                .unwrap()
                .id,
            account.id
        );
    }

    #[test]
    fn encrypted_account_reconnect_and_lock_survive_restart() {
        let profile = tempfile::tempdir().unwrap();
        let alice = crate::access::users::fixture_principal(profile.path(), "alice");
        let db = Accounts::open(profile.path()).unwrap();
        db.unlock(VaultKey::new(Zeroizing::new([2; 32]))).unwrap();
        db.register_app("first", &alice).unwrap();
        db.register_app("second", &alice).unwrap();
        let account = db
            .create_account(&alice, PERSONAL.provider, "Saved", b"raw first credential")
            .unwrap();
        db.link("first", &alice, &APP, Some(&account.id)).unwrap();
        db.link("second", &alice, &PERSONAL, Some(&account.id))
            .unwrap();
        db.rename(&alice, &account.id, "Renamed").unwrap();
        db.reconnect(&alice, &account.id, b"raw second credential")
            .unwrap();
        db.lock().unwrap();
        assert!(matches!(
            db.resolve("first", Caller::Background, &APP),
            Err(AccountError::Locked)
        ));
        drop(db);

        let db = Accounts::open(profile.path()).unwrap();
        let ciphertext: Vec<u8> = db
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT ciphertext FROM provider_accounts WHERE id=?1",
                [&account.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            !ciphertext
                .windows(21)
                .any(|window| window == b"raw second credential")
        );
        assert!(matches!(
            db.unlock(VaultKey::new(Zeroizing::new([9; 32]))),
            Err(AccountError::Cipher)
        ));
        assert!(matches!(
            db.resolve("first", Caller::Background, &APP),
            Err(AccountError::Locked)
        ));
        db.unlock(VaultKey::new(Zeroizing::new([2; 32]))).unwrap();
        for (app, caller, slot) in [
            ("first", Caller::Background, &APP),
            ("second", Caller::User(&alice), &PERSONAL),
        ] {
            let resolved = db.resolve(app, caller, slot).unwrap();
            assert_eq!(resolved.id, account.id);
            assert_eq!(resolved.broker_secret(), b"raw second credential");
        }
        assert_eq!(db.list(&alice).unwrap()[0].label, "Renamed");
    }
}
