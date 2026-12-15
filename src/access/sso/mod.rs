mod oidc;
pub(super) mod web;

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use subtle::ConstantTimeEq;
use tokio::sync::{OnceCell, Semaphore};
use url::Url;
use zeroize::Zeroizing;

use crate::net::PublicHttp;

use super::{digest, random_secret};
use oidc::{Configuration, Discovery};

const CALLBACK: &str = "/api/sso/callback";
pub(super) const LIFETIME: Duration = Duration::from_secs(600);

#[derive(Debug)]
enum Error {
    Disabled,
    Invalid,
    Rejected,
    Busy,
    Unavailable,
}

type Result<T> = std::result::Result<T, Error>;

pub(super) struct CompanyIdentity {
    pub(super) issuer: String,
    pub(super) subject: String,
    pub(super) email: String,
}

pub(super) struct CompanySso {
    configuration: Option<Configuration>,
    discovery: OnceCell<Discovery>,
    pending: Mutex<HashMap<[u8; 32], Flow>>,
    starts: Semaphore,
    exchanges: Semaphore,
}

struct Flow {
    browser: [u8; 32],
    discovery: Discovery,
    nonce: Zeroizing<String>,
    verifier: Zeroizing<String>,
    redirect: String,
    page: String,
    started: Instant,
}

impl CompanySso {
    pub(super) fn from_env() -> Self {
        Self::new(Configuration::from_env())
    }

    fn new(configuration: Option<Configuration>) -> Self {
        Self {
            configuration,
            discovery: OnceCell::new(),
            pending: Mutex::default(),
            starts: Semaphore::new(4),
            exchanges: Semaphore::new(8),
        }
    }

    pub(super) fn configured(&self) -> bool {
        self.configuration.is_some()
    }

    async fn start(
        &self,
        http: &PublicHttp,
        origin: &str,
        page: String,
    ) -> Result<(Url, String, Zeroizing<String>)> {
        let configuration = self.configuration.as_ref().ok_or(Error::Disabled)?;
        let _permit = self.starts.try_acquire().map_err(|_| Error::Busy)?;
        let discovery = self
            .discovery
            .get_or_try_init(|| configuration.discover(http))
            .await?
            .clone();
        let state = random_secret().map_err(|_| Error::Unavailable)?;
        let browser = Zeroizing::new(random_secret().map_err(|_| Error::Unavailable)?);
        let nonce = Zeroizing::new(random_secret().map_err(|_| Error::Unavailable)?);
        let verifier = Zeroizing::new(random_secret().map_err(|_| Error::Unavailable)?);
        let redirect = format!("{origin}{CALLBACK}");
        let mut destination = discovery.authorize.clone();
        destination.query_pairs_mut().extend_pairs([
            ("client_id", configuration.client_id.as_str()),
            ("response_type", "code"),
            ("scope", "openid email"),
            ("redirect_uri", redirect.as_str()),
            ("state", state.as_str()),
            ("nonce", nonce.as_str()),
            (
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(digest(verifier.as_bytes())),
            ),
            ("code_challenge_method", "S256"),
        ]);
        let mut pending = self.pending.lock().map_err(|_| Error::Unavailable)?;
        pending.retain(|_, flow| flow.started.elapsed() < LIFETIME);
        if pending.len() >= 128 {
            let oldest = pending
                .iter()
                .min_by_key(|(_, flow)| flow.started)
                .map(|(key, _)| *key)
                .ok_or(Error::Busy)?;
            pending.remove(&oldest);
        }
        pending.insert(
            digest(state.as_bytes()),
            Flow {
                browser: digest(browser.as_bytes()),
                discovery,
                nonce,
                verifier,
                redirect,
                page,
                started: Instant::now(),
            },
        );
        Ok((destination, state, browser))
    }

    async fn finish(
        &self,
        http: &PublicHttp,
        state: &str,
        browser: &str,
        code: Option<Zeroizing<String>>,
        issuer: Option<&str>,
    ) -> Result<(CompanyIdentity, String)> {
        let configuration = self.configuration.as_ref().ok_or(Error::Disabled)?;
        if issuer.is_some_and(|issuer| issuer != configuration.issuer)
            || state.len() != 64
            || browser.len() != 64
        {
            return Err(Error::Invalid);
        }
        let _permit = self.exchanges.try_acquire().map_err(|_| Error::Busy)?;
        let flow = self.consume(state, browser)?;
        let code = code
            .filter(|code| oidc::valid_field(code, 8192))
            .ok_or(Error::Rejected)?;
        let identity = configuration.exchange(http, &flow, &code).await?;
        Ok((identity, flow.page))
    }

    fn consume(&self, state: &str, browser: &str) -> Result<Flow> {
        let key = digest(state.as_bytes());
        let mut pending = self.pending.lock().map_err(|_| Error::Unavailable)?;
        let flow = pending.get(&key).ok_or(Error::Invalid)?;
        if !bool::from(flow.browser.ct_eq(&digest(browser.as_bytes()))) {
            return Err(Error::Invalid);
        }
        let flow = pending.remove(&key).ok_or(Error::Invalid)?;
        if flow.started.elapsed() >= LIFETIME {
            return Err(Error::Invalid);
        }
        Ok(flow)
    }
}

#[cfg(test)]
mod tests;
