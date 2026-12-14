use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{FromRequestParts, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::service::{HostState, Result};

const PAIR_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_PAIRINGS: usize = 32;

pub(crate) fn digest(value: &[u8]) -> [u8; 32] {
    Sha256::digest(value).into()
}

pub(crate) fn random_secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(hex::encode(bytes))
}

pub(crate) fn secret_syntax(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) struct Pairing {
    pending: Mutex<HashMap<[u8; 32], Instant>>,
    name: String,
}

impl Pairing {
    pub(crate) fn open(profile: &Path) -> Result<Self> {
        let name = hex::encode(&digest(profile.as_os_str().as_encoded_bytes())[..12]);
        Ok(Self {
            pending: Mutex::new(HashMap::new()),
            name: format!("runtap_{name}"),
        })
    }

    pub(crate) fn issue(&self) -> Result<String> {
        self.issue_with_ttl(PAIR_TTL)
    }

    fn issue_with_ttl(&self, ttl: Duration) -> Result<String> {
        let token = random_secret()?;
        let now = Instant::now();
        let mut pending = self.pending.lock().expect("pairing lock");
        pending.retain(|_, deadline| *deadline > now);
        if pending.len() == MAX_PAIRINGS
            && let Some(key) = pending
                .iter()
                .min_by_key(|(_, deadline)| *deadline)
                .map(|(key, _)| *key)
        {
            pending.remove(&key);
        }
        pending.insert(digest(token.as_bytes()), now + ttl);
        Ok(token)
    }

    fn consume(&self, token: &str) -> bool {
        if token.len() != 64 {
            return false;
        }
        self.pending
            .lock()
            .expect("pairing lock")
            .remove(&digest(token.as_bytes()))
            .is_some_and(|deadline| deadline > Instant::now())
    }

    pub(super) fn cookie_name(&self) -> &str {
        &self.name
    }
}

pub(super) fn cookie_value<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    let mut tokens = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(name, token)| (name == cookie_name).then_some(token));
    let token = tokens.next()?;
    tokens.next().is_none().then_some(token)
}

#[derive(Clone)]
pub struct Principal {
    pub(super) subject: String,
    pub(super) browser_session: Option<[u8; 32]>,
    pub(super) reviewing_grant: Option<String>,
    pub(crate) cli: Option<super::cli::AuthorizedCli>,
}

impl Principal {
    pub(crate) fn new(subject: String) -> Self {
        Self {
            subject,
            browser_session: None,
            reviewing_grant: None,
            cli: None,
        }
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub(super) fn current_browser(
        &self,
        db: &rusqlite::Connection,
    ) -> rusqlite::Result<Option<&[u8; 32]>> {
        match self.browser_session.as_ref() {
            Some(digest) if super::users::session_current(db, self.subject(), digest)? => {
                Ok(Some(digest))
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn reviewing(mut self, agent: &super::AuthorizedAgent) -> Self {
        self.reviewing_grant = Some(agent.grant_id().to_owned());
        self
    }

    pub(super) fn session_current(&self, db: &rusqlite::Connection) -> rusqlite::Result<bool> {
        if let Some(grant) = &self.reviewing_grant
            && !super::grants::workspace_active(db, grant, self.subject())?
        {
            return Ok(false);
        }
        Ok(super::cli::current(db, self)?
            && (self.browser_session.is_none() || self.current_browser(db)?.is_some()))
    }

    pub(crate) fn same_browser_session(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.browser_session.is_some()
            && self.browser_session == other.browser_session
    }
}

impl FromRequestParts<HostState> for Principal {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &HostState,
    ) -> std::result::Result<Self, StatusCode> {
        if parts.extensions.get::<crate::service::LocalCli>().is_some() {
            return Ok(Self::new(super::users::LOCAL_OPERATOR.into()));
        }
        if state.is_hosted()
            && let Some(token) = super::cli::bearer(&parts.headers)
        {
            return state
                .accounts
                .authenticate_cli(token, &parts.method, parts.uri.path());
        }
        if !parts.method.is_safe() && !state.matches_origin(&parts.headers) {
            return Err(StatusCode::FORBIDDEN);
        }
        super::hosted::authenticate(state, &parts.headers).await
    }
}

pub(crate) fn local_routes() -> Router<HostState> {
    Router::new().route("/api/pair", post(pair))
}

#[derive(Deserialize)]
struct PairRequest {
    token: String,
}

async fn pair(
    State(state): State<HostState>,
    headers: HeaderMap,
    Json(PairRequest { token }): Json<PairRequest>,
) -> std::result::Result<Response, StatusCode> {
    let pairing = state.local_pairing().ok_or(StatusCode::NOT_FOUND)?;
    if !state.matches_origin(&headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !pairing.consume(&token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let users = state.users().clone();
    let session =
        super::hosted::blocking(move || users.sign_in_local(super::users::now_secs())).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            super::hosted::session_cookie(&state, &session),
        )],
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_tokens_expire_and_are_single_use() {
        let profile = tempfile::tempdir().unwrap();
        let pairing = Pairing::open(profile.path()).unwrap();
        let expired = pairing.issue_with_ttl(Duration::ZERO).unwrap();
        assert!(!pairing.consume(&expired));
        let current = pairing.issue().unwrap();
        assert!(pairing.consume(&current));
        assert!(!pairing.consume(&current));
    }
}
