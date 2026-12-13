mod custom;
mod request;
pub(super) mod server;
mod token;
pub(super) mod web;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::sync::Semaphore;
use url::Url;
use zeroize::Zeroizing;

use crate::net::PublicHttp;

use super::{
    AccountError, Accounts, Caller, Principal, ResolvedAccount, Slot, accounts::AccountCredential,
    digest, random_secret,
};
use custom::CustomPending;
use server::{Discovery, GrantKind, ServerDeclaration, reject_host_origin};
pub(super) use token::TokenBundle;

const FLOW_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 256;
const MAX_EXCHANGES: u32 = 16;
const MAX_DISCOVERIES: u32 = 8;

#[derive(Debug)]
enum Error {
    Unconfigured,
    State,
    Version,
    ConfigurationChanged,
    EndpointsChanged,
    UnexpectedPermissions,
    Rejected,
    Unavailable,
    Busy,
    Identity,
    Account(AccountError),
}

impl From<AccountError> for Error {
    fn from(error: AccountError) -> Self {
        Self::Account(error)
    }
}

type Result<T> = std::result::Result<T, Error>;

pub(super) struct ProviderOAuth {
    pending: Mutex<HashMap<[u8; 32], Pending>>,
    exchanges: Arc<Semaphore>,
    discoveries: Semaphore,
    refreshes: [Arc<tokio::sync::Mutex<()>>; 16],
    registrations: [tokio::sync::Mutex<()>; 16],
}

struct Pending {
    provider: CustomPending,
    subject: String,
    session: [u8; 32],
    verifier: Zeroizing<String>,
    redirect: String,
    issued: Instant,
    target: Target,
}

pub(super) enum Target {
    New(String),
    Existing(String),
}

impl ProviderOAuth {
    async fn discover(
        &self,
        http: &PublicHttp,
        server: &ServerDeclaration,
        grant: GrantKind,
        host: &str,
    ) -> Result<Discovery> {
        if let Some(issuer) = &server.issuer {
            reject_host_origin(host, issuer)?;
        }
        let _permit = self.discoveries.try_acquire().map_err(|_| Error::Busy)?;
        let discovery = server.resolve(http, grant).await?;
        discovery.reject_host(host)?;
        Ok(discovery)
    }

    pub(super) fn new() -> Self {
        Self {
            pending: Mutex::default(),
            exchanges: Arc::new(Semaphore::new(MAX_EXCHANGES as usize)),
            discoveries: Semaphore::new(MAX_DISCOVERIES as usize),
            refreshes: std::array::from_fn(|_| Arc::default()),
            registrations: std::array::from_fn(|_| tokio::sync::Mutex::default()),
        }
    }

    fn store_flow(
        &self,
        actor: &Principal,
        provider: CustomPending,
        target: Target,
        redirect: String,
        authorization_url: impl FnOnce(&str, &str, &str) -> Url,
    ) -> Result<Url> {
        let session = actor.browser_session.ok_or(Error::Unconfigured)?;
        let state = random_secret().map_err(|_| AccountError::Store)?;
        let verifier = Zeroizing::new(random_secret().map_err(|_| AccountError::Store)?);
        let challenge = URL_SAFE_NO_PAD.encode(digest(verifier.as_bytes()));
        let url = authorization_url(&redirect, &state, &challenge);
        let mut pending = self.pending.lock().map_err(|_| AccountError::Store)?;
        pending.retain(|_, flow| flow.issued.elapsed() < FLOW_TTL);
        if pending.len() >= MAX_PENDING
            || pending
                .values()
                .filter(|flow| flow.session == session)
                .count()
                >= 4
        {
            return Err(Error::Busy);
        }
        pending.insert(
            digest(state.as_bytes()),
            Pending {
                provider,
                subject: actor.subject().into(),
                session,
                redirect,
                verifier,
                issued: Instant::now(),
                target,
            },
        );
        Ok(url)
    }

    fn consume(&self, actor: &Principal, callback: &str, state: &str) -> Result<Pending> {
        if state.len() != 64 || !state.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::State);
        }
        let key = digest(state.as_bytes());
        let mut pending = self.pending.lock().map_err(|_| AccountError::Store)?;
        let flow = pending.get(&key).ok_or(Error::State)?;
        if flow.provider.callback_key != callback
            || flow.subject != actor.subject()
            || Some(flow.session) != actor.browser_session
        {
            return Err(Error::State);
        }
        let flow = pending.remove(&key).ok_or(Error::State)?;
        if flow.issued.elapsed() >= FLOW_TTL {
            return Err(Error::State);
        }
        Ok(flow)
    }
}

impl Accounts {
    pub(crate) async fn wait_for_provider_requests(&self) {
        let _drained = tokio::join!(
            self.provider_oauth.exchanges.acquire_many(MAX_EXCHANGES),
            self.provider_oauth
                .discoveries
                .acquire_many(MAX_DISCOVERIES),
        );
    }

    pub(crate) async fn resolve_for_broker(
        self: &Arc<Self>,
        http: &PublicHttp,
        app: &str,
        caller: Caller<'_>,
        slot: &Slot<'_>,
        selected: Option<&str>,
        approved: Option<&str>,
    ) -> std::result::Result<ResolvedAccount, AccountError> {
        let initial = self.resolve_credential(app, caller, slot, selected, approved)?;
        let (id, bundle) = match initial {
            AccountCredential::Bearer(account) => return Ok(account),
            AccountCredential::OAuth { version, encoded } => {
                (version.id, TokenBundle::decode(&encoded)?)
            }
        };
        if !bundle.expires_soon(now()) {
            return Ok(bundle.for_broker(id));
        }
        let oauth = &self.provider_oauth;
        let operation = oauth.refreshes[stripe(&id)?].clone().lock_owned().await;
        let current = self.resolve_credential(app, caller, slot, selected, approved)?;
        let (version, bundle) = match current {
            AccountCredential::OAuth { version, encoded } if version.id == id => {
                (version, TokenBundle::decode(&encoded)?)
            }
            _ => return Err(AccountError::MissingLink),
        };
        if !bundle.expires_soon(now()) {
            return Ok(bundle.for_broker(id));
        }
        let resource = slot.provider.to_owned();
        let permit = oauth
            .exchanges
            .clone()
            .try_acquire_owned()
            .map_err(|_| AccountError::ProviderUnavailable)?;
        let accounts = Arc::clone(self);
        let http = http.clone();
        tokio::spawn(async move {
            let _operation = operation;
            let _permit = permit;
            if bundle.grant.provider != resource {
                return Err(AccountError::Cipher);
            }
            let fresh = bundle.grant
                .refresh(&http, bundle.refresh_token(), bundle.identity()).await
                .map_err(|error| match error {
                    Error::Unavailable | Error::Busy => AccountError::ProviderUnavailable,
                    _ => AccountError::Reconnect,
                })?;
            let encoded = fresh.encode()?;
            let stored = accounts.replace_oauth(&resource, &version, &encoded);
            if matches!(&stored, Err(AccountError::Sql(rusqlite::Error::SqliteFailure(error, _))) if matches!(error.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)) {
                accounts.replace_oauth(&resource, &version, &encoded)?;
            } else {
                stored?;
            }
            Ok::<_, AccountError>(())
        })
        .await
        .map_err(|_| AccountError::Store)??;
        match self.resolve_credential(app, caller, slot, selected, approved)? {
            AccountCredential::OAuth { version, encoded } if version.id == id => {
                let bundle = TokenBundle::decode(&encoded)?;
                if bundle.expired(now()) {
                    return Err(AccountError::Reconnect);
                }
                Ok(bundle.for_broker(id))
            }
            _ => Err(AccountError::MissingLink),
        }
    }
}

fn stripe(id: &str) -> std::result::Result<usize, AccountError> {
    usize::from_str_radix(id.get(..1).ok_or(AccountError::Cipher)?, 16)
        .map_err(|_| AccountError::Cipher)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests;
