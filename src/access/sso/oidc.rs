use std::{env, fs::File, io::Read, os::unix::fs::MetadataExt};

use base64::{Engine, engine::general_purpose::STANDARD};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{AlgorithmParameters, JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use reqwest::{
    Method,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use subtle::ConstantTimeEq;
use url::{Url, form_urlencoded::byte_serialize};
use zeroize::Zeroizing;

use crate::{
    access::users::now_secs,
    net::{PublicHttp, check_destination},
};

use super::{CompanyIdentity, Error, Flow, Result, digest};

pub(super) struct Configuration {
    pub(super) issuer: String,
    pub(super) client_id: String,
    client_secret: Zeroizing<String>,
    domain: String,
    token_auth: Option<Authentication>,
}

#[derive(Clone)]
pub(super) struct Discovery {
    pub(super) authorize: Url,
    token: Url,
    jwks: Url,
    auth: Authentication,
}

#[derive(Clone, Copy)]
pub(super) enum Authentication {
    Basic,
    Body,
}

impl Authentication {
    fn name(self) -> &'static str {
        match self {
            Self::Basic => "client_secret_basic",
            Self::Body => "client_secret_post",
        }
    }
}

#[derive(Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    id_token_signing_alg_values_supported: Vec<String>,
    response_types_supported: Vec<String>,
    code_challenge_methods_supported: Option<Vec<String>>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    aud: Audience,
    nonce: String,
    email: String,
    email_verified: bool,
    iat: i64,
    azp: Option<String>,
}

impl Configuration {
    pub(super) fn from_env() -> Option<Self> {
        let issuer = env::var("RUNTAP_OIDC_ISSUER").ok()?;
        let client_id = env::var("RUNTAP_OIDC_CLIENT_ID").ok()?;
        let domain = env::var("RUNTAP_OIDC_DOMAIN").ok()?;
        let file = File::open(env::var_os("RUNTAP_OIDC_CLIENT_SECRET_FILE")?).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.mode() & 0o077 != 0 {
            return None;
        }
        let mut secret = Zeroizing::new(String::new());
        file.take(8193).read_to_string(&mut secret).ok()?;
        let length = secret.trim_end_matches(['\r', '\n']).len();
        secret.truncate(length);
        let token_auth = match env::var("RUNTAP_OIDC_TOKEN_AUTH_METHOD").ok().as_deref() {
            None | Some("") => None,
            Some("client_secret_basic") => Some(Authentication::Basic),
            Some("client_secret_post") => Some(Authentication::Body),
            Some(_) => return None,
        };
        Self::new(issuer, client_id, secret, domain, token_auth)
    }

    pub(super) fn new(
        issuer: String,
        client_id: String,
        client_secret: Zeroizing<String>,
        domain: String,
        token_auth: Option<Authentication>,
    ) -> Option<Self> {
        let host = matches!(url::Host::parse(&domain), Ok(url::Host::Domain(host)) if host.eq_ignore_ascii_case(&domain));
        let _issuer = https_url(&issuer).ok()?;
        if !host
            || !domain.contains('.')
            || !valid_field(&client_id, 512)
            || !valid_field(&client_secret, 8192)
        {
            return None;
        }
        Some(Self {
            issuer,
            client_id,
            client_secret,
            domain: domain.to_ascii_lowercase(),
            token_auth,
        })
    }

    pub(super) async fn discover(&self, http: &PublicHttp) -> Result<Discovery> {
        let url = https_url(&format!(
            "{}/.well-known/openid-configuration",
            self.issuer.trim_end_matches('/')
        ))?;
        let metadata: Metadata =
            request(http, &url, Method::GET, HeaderMap::new(), Vec::new()).await?;
        if metadata.issuer != self.issuer
            || !contains(&metadata.id_token_signing_alg_values_supported, "RS256")
            || !contains(&metadata.response_types_supported, "code")
            || metadata
                .code_challenge_methods_supported
                .as_ref()
                .is_some_and(|methods| !contains(methods, "S256"))
        {
            return Err(Error::Unavailable);
        }
        let supported = |auth: Authentication| {
            metadata
                .token_endpoint_auth_methods_supported
                .as_ref()
                .map_or_else(
                    || matches!(auth, Authentication::Basic),
                    |methods| contains(methods, auth.name()),
                )
        };
        let auth = match self.token_auth {
            Some(auth) if supported(auth) => auth,
            Some(_) => return Err(Error::Unavailable),
            None => [Authentication::Basic, Authentication::Body]
                .into_iter()
                .find(|&auth| supported(auth))
                .ok_or(Error::Unavailable)?,
        };
        Ok(Discovery {
            authorize: https_url(&metadata.authorization_endpoint)?,
            token: https_url(&metadata.token_endpoint)?,
            jwks: https_url(&metadata.jwks_uri)?,
            auth,
        })
    }

    pub(super) async fn exchange(
        &self,
        http: &PublicHttp,
        flow: &Flow,
        code: &str,
    ) -> Result<CompanyIdentity> {
        let mut fields = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", flow.redirect.as_str()),
            ("code_verifier", flow.verifier.as_str()),
        ];
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        match flow.discovery.auth {
            Authentication::Basic => {
                let password = Zeroizing::new(
                    byte_serialize(self.client_secret.as_bytes()).collect::<String>(),
                );
                let id = byte_serialize(self.client_id.as_bytes()).collect::<String>();
                let pair = Zeroizing::new(format!("{id}:{}", password.as_str()));
                let encoded = Zeroizing::new(format!("Basic {}", STANDARD.encode(pair.as_bytes())));
                let mut value = HeaderValue::from_str(&encoded).map_err(|_| Error::Unavailable)?;
                value.set_sensitive(true);
                headers.insert(AUTHORIZATION, value);
            }
            Authentication::Body => fields.extend([
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
            ]),
        }
        let body = serde_urlencoded::to_string(fields).map_err(|_| Error::Unavailable)?;
        let tokens: TokenResponse = request(
            http,
            &flow.discovery.token,
            Method::POST,
            headers,
            body.into_bytes(),
        )
        .await?;
        let id_token = Zeroizing::new(tokens.id_token);
        let keys: JwkSet = request(
            http,
            &flow.discovery.jwks,
            Method::GET,
            HeaderMap::new(),
            Vec::new(),
        )
        .await?;
        self.identity(&id_token, &keys, &flow.nonce)
    }

    fn identity(&self, id_token: &str, keys: &JwkSet, nonce: &str) -> Result<CompanyIdentity> {
        let header = decode_header(id_token).map_err(|_| Error::Rejected)?;
        if header.alg != Algorithm::RS256 {
            return Err(Error::Rejected);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|kid| valid_field(kid, 256))
            .ok_or(Error::Rejected)?;
        let mut matching = keys
            .keys
            .iter()
            .filter(|key| key.common.key_id.as_deref() == Some(kid));
        let key = matching.next().ok_or(Error::Rejected)?;
        if matching.next().is_some()
            || !matches!(key.algorithm, AlgorithmParameters::RSA(_))
            || key
                .common
                .public_key_use
                .as_ref()
                .is_some_and(|usage| *usage != PublicKeyUse::Signature)
            || key
                .common
                .key_operations
                .as_ref()
                .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
            || key
                .common
                .key_algorithm
                .is_some_and(|alg| alg != KeyAlgorithm::RS256)
        {
            return Err(Error::Rejected);
        }
        let key = DecodingKey::from_jwk(key).map_err(|_| Error::Rejected)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_required_spec_claims(&["exp", "sub", "iss", "aud"]);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.client_id]);
        validation.validate_nbf = true;
        validation.leeway = 30;
        let claims = decode::<Claims>(id_token, &key, &validation)
            .map_err(|_| Error::Rejected)?
            .claims;
        let audience = match &claims.aud {
            Audience::Single(id) => id == &self.client_id,
            Audience::Multiple(ids) => ids.as_slice() == [self.client_id.as_str()],
        };
        let age = now_secs().saturating_sub(claims.iat);
        if claims.iss != self.issuer
            || !audience
            || claims
                .azp
                .as_ref()
                .is_some_and(|azp| azp != &self.client_id)
            || !bool::from(digest(nonce.as_bytes()).ct_eq(&digest(claims.nonce.as_bytes())))
            || !(-30..=630).contains(&age)
            || !valid_field(&claims.sub, 255)
            || !claims.email_verified
            || !email_in_domain(&claims.email, &self.domain)
        {
            return Err(Error::Rejected);
        }
        Ok(CompanyIdentity {
            issuer: self.issuer.clone(),
            subject: claims.sub,
            email: claims.email,
        })
    }
}

async fn request<T: DeserializeOwned>(
    http: &PublicHttp,
    url: &Url,
    method: Method,
    headers: HeaderMap,
    body: Vec<u8>,
) -> Result<T> {
    let reply = http
        .request(url, url.clone(), method, headers, body, 128 * 1024)
        .await
        .map_err(|_| Error::Unavailable)?;
    if reply.status.as_u16() == 429 || reply.status.is_server_error() {
        return Err(Error::Unavailable);
    }
    if !reply.status.is_success() {
        return Err(Error::Rejected);
    }
    let payload = Zeroizing::new(reply.body);
    serde_json::from_slice(&payload).map_err(|_| Error::Unavailable)
}

fn https_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| Error::Unavailable)?;
    check_destination(&url, &url).map_err(|_| Error::Unavailable)?;
    if url.query().is_some() {
        return Err(Error::Unavailable);
    }
    Ok(url)
}

fn email_in_domain(email: &str, want: &str) -> bool {
    valid_field(email, 96)
        && email
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && domain.eq_ignore_ascii_case(want))
}

pub(super) fn valid_field(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn contains(values: &[String], target: &str) -> bool {
    values.iter().any(|value| value == target)
}
