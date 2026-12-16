//! Stateless OAuth start, code exchange, and transparent mid-call token refresh.
//!
//! Zero server-side session storage in Runtap:
//! - `start_flow` seals the PKCE verifier + client metadata into `verifier_sealed` (`rtv1:...`).
//! - `exchange_code` opens `verifier_sealed`, swaps the auth code via `PublicHttp`, and returns a
//!   sealed `__runtap_oauth` credential blob stored in the host's database.
//! - On `/mcp`, if an OAuth bundle is within 60s of expiry and has a `refresh_token`, Runtap
//!   refreshes it via `PublicHttp`, re-seals the rotated tokens, and returns the new blob in
//!   the `x-runtap-refreshed-credential` response header for the host to persist.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Method,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::vault::Vault;
use crate::{access::OAuthAccount, net::PublicHttp};

const REFRESH_MARGIN_SECS: u64 = 60;
const MAX_OAUTH_REPLY: usize = 64 * 1024;

pub(super) struct StartParams<'a> {
    pub app: &'a str,
    pub slot: &'a str,
    pub oauth: &'a OAuthAccount,
    pub redirect_uri: &'a str,
    pub client_id: &'a str,
    pub client_secret: Option<String>,
    pub state: &'a str,
}

pub(super) struct ExchangeParams<'a> {
    pub owner: &'a str,
    pub app: &'a str,
    pub slot: &'a str,
    pub generation: u32,
    pub oauth: &'a OAuthAccount,
    pub code: &'a str,
    pub state: &'a str,
    pub verifier_sealed: &'a str,
}

pub(super) struct ResolveParams<'a> {
    pub owner: &'a str,
    pub app: &'a str,
    pub slot: &'a str,
    pub generation: u32,
    pub oauth: Option<&'a OAuthAccount>,
}

#[derive(Deserialize, Serialize)]
struct SealedVerifier {
    verifier: String,
    redirect_uri: String,
    client_id: String,
    client_secret: Option<String>,
    token_endpoint: String,
}

#[derive(Deserialize, Serialize)]
struct OAuthBundle {
    #[serde(rename = "__runtap_oauth")]
    marker: bool,
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<u64>,
    client_id: String,
    client_secret: Option<String>,
    token_endpoint: String,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn random_verifier() -> std::result::Result<String, StatusCode> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn resolve_endpoints(
    http: &PublicHttp,
    oauth: &OAuthAccount,
) -> std::result::Result<(String, String), (StatusCode, String)> {
    if let (Some(auth), Some(tok)) = (&oauth.authorization_endpoint, &oauth.token_endpoint) {
        return Ok((auth.clone(), tok.clone()));
    }
    let Some(issuer) = oauth.issuer.as_deref() else {
        return Err((
            StatusCode::BAD_REQUEST,
            "OAuth slot has no configured endpoints.".to_owned(),
        ));
    };
    let well_known = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let url = Url::parse(&well_known).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Invalid OAuth issuer URL.".to_owned(),
        )
    })?;
    let reply = http
        .request(
            &url,
            url.clone(),
            Method::GET,
            HeaderMap::new(),
            Vec::new(),
            MAX_OAUTH_REPLY,
        )
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "OAuth discovery failed.".to_owned(),
            )
        })?;
    if !reply.status.is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            "OAuth discovery returned an error.".to_owned(),
        ));
    }
    let doc: Value = serde_json::from_slice(&reply.body).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "Invalid OAuth discovery response.".to_owned(),
        )
    })?;
    let auth = oauth
        .authorization_endpoint
        .clone()
        .or_else(|| {
            doc.get("authorization_endpoint")?
                .as_str()
                .map(str::to_owned)
        })
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "Missing authorization endpoint.".to_owned(),
            )
        })?;
    let tok = oauth
        .token_endpoint
        .clone()
        .or_else(|| doc.get("token_endpoint")?.as_str().map(str::to_owned))
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "Missing token endpoint.".to_owned(),
            )
        })?;
    Ok((auth, tok))
}

pub(super) async fn start_flow(
    vault: &Vault,
    http: &PublicHttp,
    params: StartParams<'_>,
) -> std::result::Result<(String, String), (StatusCode, String)> {
    let (auth_endpoint, token_endpoint) = resolve_endpoints(http, params.oauth).await?;
    let verifier = random_verifier().map_err(|s| (s, "Random generator failed.".to_owned()))?;
    let challenge = pkce_challenge(&verifier);

    let mut url = Url::parse(&auth_endpoint).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Invalid authorization URL.".to_owned(),
        )
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", params.client_id);
        pairs.append_pair("redirect_uri", params.redirect_uri);
        pairs.append_pair("state", params.state);
        pairs.append_pair("code_challenge", &challenge);
        pairs.append_pair("code_challenge_method", "S256");
        if !params.oauth.scopes.is_empty() {
            pairs.append_pair(
                "scope",
                &params
                    .oauth
                    .scopes
                    .join(params.oauth.scope_separator.as_str()),
            );
        }
        for (k, v) in &params.oauth.authorization_parameters {
            pairs.append_pair(k, v);
        }
    }

    let pending = SealedVerifier {
        verifier,
        redirect_uri: params.redirect_uri.to_owned(),
        client_id: params.client_id.to_owned(),
        client_secret: params.client_secret,
        token_endpoint,
    };
    let pending_bytes = Zeroizing::new(serde_json::to_vec(&pending).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Serialization failed.".to_owned(),
        )
    })?);
    let verifier_sealed = vault
        .seal(params.state, params.app, params.slot, 1, &pending_bytes)
        .map_err(|s| (s, "Could not seal OAuth verifier.".to_owned()))?;
    Ok((url.into(), verifier_sealed))
}

async fn post_token(
    http: &PublicHttp,
    token_endpoint: &str,
    oauth: Option<&OAuthAccount>,
    params: &[(&str, &str)],
) -> std::result::Result<(String, Option<String>, Option<u64>), (StatusCode, String)> {
    let url = Url::parse(token_endpoint).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Invalid token endpoint.".to_owned(),
        )
    })?;
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(cfg) = oauth {
        for (k, v) in &cfg.token_headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
    }
    let use_form = oauth.is_none_or(|c| c.token_request_format.is_form());
    let body = if use_form {
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params.iter().copied())
            .finish()
            .into_bytes()
    } else {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let map: serde_json::Map<String, Value> = params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect();
        serde_json::to_vec(&Value::Object(map)).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Encoding error.".to_owned(),
            )
        })?
    };

    let reply = http
        .request(
            &url,
            url.clone(),
            Method::POST,
            headers,
            body,
            MAX_OAUTH_REPLY,
        )
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                "OAuth token request failed.".to_owned(),
            )
        })?;
    if !reply.status.is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!(
                "OAuth provider rejected token exchange (HTTP {}).",
                reply.status.as_u16()
            ),
        ));
    }
    let parsed: Value = serde_json::from_slice(&reply.body).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "Invalid OAuth token response.".to_owned(),
        )
    })?;
    let access_token = parsed
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "OAuth reply missing access_token.".to_owned(),
            )
        })?;
    let refresh_token = parsed
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expires_at = parsed
        .get("expires_in")
        .and_then(Value::as_u64)
        .map(|secs| now_secs().saturating_add(secs));
    Ok((access_token, refresh_token, expires_at))
}

pub(super) async fn exchange_code(
    vault: &Vault,
    http: &PublicHttp,
    params: ExchangeParams<'_>,
) -> std::result::Result<(String, Option<u64>, bool), (StatusCode, String)> {
    let raw_pending = vault
        .open(
            params.verifier_sealed,
            params.state,
            params.app,
            params.slot,
            1,
        )
        .map_err(|_| {
            (
                StatusCode::UNAUTHORIZED,
                "Invalid or expired OAuth verifier.".to_owned(),
            )
        })?;
    let pending: SealedVerifier = serde_json::from_slice(&raw_pending).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Corrupt OAuth verifier.".to_owned(),
        )
    })?;

    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", params.code),
        ("redirect_uri", pending.redirect_uri.as_str()),
        ("client_id", pending.client_id.as_str()),
        ("code_verifier", pending.verifier.as_str()),
    ];
    if let Some(secret) = pending.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }

    let (access_token, refresh_token, expires_at) =
        post_token(http, &pending.token_endpoint, Some(params.oauth), &form).await?;

    let bundle = OAuthBundle {
        marker: true,
        access_token,
        refresh_token,
        expires_at,
        client_id: pending.client_id,
        client_secret: pending.client_secret,
        token_endpoint: pending.token_endpoint,
    };
    let encoded = Zeroizing::new(serde_json::to_vec(&bundle).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Encoding error.".to_owned(),
        )
    })?);
    vault
        .seal(
            params.owner,
            params.app,
            params.slot,
            params.generation,
            &encoded,
        )
        .map(|blob| (blob, bundle.expires_at, bundle.refresh_token.is_some()))
        .map_err(|s| (s, "Could not seal OAuth bundle.".to_owned()))
}

pub(super) fn lifetime(raw: &[u8]) -> Option<(Option<u64>, bool)> {
    let bundle = serde_json::from_slice::<OAuthBundle>(raw).ok()?;
    bundle
        .marker
        .then_some((bundle.expires_at, bundle.refresh_token.is_some()))
}

pub(super) fn current(
    raw: Zeroizing<Vec<u8>>,
) -> std::result::Result<Zeroizing<Vec<u8>>, StatusCode> {
    match serde_json::from_slice::<OAuthBundle>(&raw) {
        Ok(bundle) if bundle.marker => {
            if bundle.expires_at.is_some_and(|t| t <= now_secs()) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(Zeroizing::new(bundle.access_token.into_bytes()))
        }
        _ => Ok(raw),
    }
}

/// If `raw_secret` is an embedded OAuth bundle, returns the active `access_token` (refreshing
/// automatically via `refresh_token` when within 60s of expiry) plus an optional freshly sealed
/// `rtv1:...` blob for the host to persist. Plain API-key / multi-field secrets pass through untouched.
pub(super) async fn resolve_secret(
    vault: &Vault,
    http: &PublicHttp,
    params: ResolveParams<'_>,
    raw_secret: Zeroizing<Vec<u8>>,
) -> std::result::Result<(Zeroizing<Vec<u8>>, Option<String>), StatusCode> {
    resolve(vault, http, params, raw_secret, false).await
}

pub(super) async fn resolve(
    vault: &Vault,
    http: &PublicHttp,
    params: ResolveParams<'_>,
    raw_secret: Zeroizing<Vec<u8>>,
    force_refresh: bool,
) -> std::result::Result<(Zeroizing<Vec<u8>>, Option<String>), StatusCode> {
    if !raw_secret.starts_with(b"{") {
        return Ok((raw_secret, None));
    }
    let Ok(mut bundle) = serde_json::from_slice::<OAuthBundle>(&raw_secret) else {
        return Ok((raw_secret, None));
    };
    if !bundle.marker {
        return Ok((raw_secret, None));
    }
    let needs_refresh = force_refresh
        || bundle
            .expires_at
            .is_some_and(|exp| now_secs().saturating_add(REFRESH_MARGIN_SECS) >= exp);
    if !needs_refresh {
        return Ok((Zeroizing::new(bundle.access_token.into_bytes()), None));
    }
    let Some(refresh_tok) = bundle.refresh_token.clone() else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_tok.as_str()),
        ("client_id", bundle.client_id.as_str()),
    ];
    if let Some(secret) = bundle.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let (new_access, maybe_new_refresh, new_expires) =
        post_token(http, &bundle.token_endpoint, params.oauth, &form)
            .await
            .map_err(|(status, _)| status)?;
    bundle.access_token = new_access.clone();
    if let Some(rotated_refresh) = maybe_new_refresh {
        bundle.refresh_token = Some(rotated_refresh);
    }
    bundle.expires_at = new_expires;

    let updated =
        Zeroizing::new(serde_json::to_vec(&bundle).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?);
    let resealed = vault.seal(
        params.owner,
        params.app,
        params.slot,
        params.generation,
        &updated,
    )?;
    Ok((Zeroizing::new(new_access.into_bytes()), Some(resealed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn resolve_secret_passes_plain_and_fresh_oauth_bundles() {
        let vault = Vault::parse_keyring(&hex::encode([0x33; 32])).unwrap();
        let http = PublicHttp::new().unwrap();
        let params = ResolveParams {
            owner: "owner-1",
            app: "slack",
            slot: "slack",
            generation: 1,
            oauth: None,
        };

        // Plain bearer token passes through untouched.
        let (tok, refreshed) = resolve_secret(
            &vault,
            &http,
            ResolveParams { ..params },
            Zeroizing::new(b"xoxb-plain".to_vec()),
        )
        .await
        .unwrap();
        assert_eq!(tok.as_slice(), b"xoxb-plain");
        assert!(refreshed.is_none());

        // Non-OAuth JSON multi-field secret passes through untouched.
        let fields = br#"{"email":"a@b.com","token":"secret"}"#.to_vec();
        let (raw_fields, refreshed) = resolve_secret(
            &vault,
            &http,
            ResolveParams { ..params },
            Zeroizing::new(fields.clone()),
        )
        .await
        .unwrap();
        assert_eq!(raw_fields.as_slice(), fields.as_slice());
        assert!(refreshed.is_none());

        // Fresh OAuth bundle extracts access_token without refreshing.
        let fresh = OAuthBundle {
            marker: true,
            access_token: "ya29-fresh-token".to_owned(),
            refresh_token: Some("rt-1".to_owned()),
            expires_at: Some(now_secs() + 3600),
            client_id: "cid".to_owned(),
            client_secret: None,
            token_endpoint: "https://oauth2.googleapis.com/token".to_owned(),
        };
        let (tok, refreshed) = resolve_secret(
            &vault,
            &http,
            ResolveParams { ..params },
            Zeroizing::new(serde_json::to_vec(&fresh).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(tok.as_slice(), b"ya29-fresh-token");
        assert!(refreshed.is_none());

        // Expired OAuth bundle without refresh_token fails closed with 401.
        let expired = OAuthBundle {
            marker: true,
            access_token: "ya29-old".to_owned(),
            refresh_token: None,
            expires_at: Some(1),
            client_id: "cid".to_owned(),
            client_secret: None,
            token_endpoint: "https://oauth2.googleapis.com/token".to_owned(),
        };
        let err = resolve_secret(
            &vault,
            &http,
            params,
            Zeroizing::new(serde_json::to_vec(&expired).unwrap()),
        )
        .await
        .unwrap_err();
        assert_eq!(err, StatusCode::UNAUTHORIZED);
    }
}
