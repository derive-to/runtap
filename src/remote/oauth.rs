use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Method,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    access::{Principal, random_secret},
    net::{PublicHttp, check_destination},
};

use super::{Credential, RemoteError, Result, public_url};

const MAX_METADATA: usize = 32 * 1024;
const STATE_LIFETIME: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Authorization {
    issuer: UrlString,
    resource: UrlString,
    authorize: UrlString,
    token: UrlString,
    scope: Option<String>,
    response_issuer: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct UrlString(String);

impl UrlString {
    fn new(url: Url) -> Self {
        Self(url.into())
    }

    fn as_url(&self) -> Result<Url> {
        public_url(&self.0)
    }
}

#[derive(Deserialize)]
struct ResourceMetadata {
    resource: String,
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Deserialize)]
struct ServerMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

pub(super) async fn discover(
    http: &PublicHttp,
    resource: &Url,
    challenge: &str,
) -> Result<Authorization> {
    let params = bearer_params(challenge)?;
    let path_metadata = well_known(resource, "oauth-protected-resource", false);
    let mut origin_metadata = path_metadata.clone();
    origin_metadata.set_path("/.well-known/oauth-protected-resource");
    let metadata: ResourceMetadata = if let Some(raw) = params.get("resource_metadata") {
        let metadata_url = public_url(raw)?;
        get_json(http, resource, metadata_url)
            .await?
            .ok_or(RemoteError::OAuth)?
    } else {
        match get_json(http, resource, path_metadata.clone()).await? {
            Some(info) => info,
            None if path_metadata != origin_metadata => get_json(http, resource, origin_metadata)
                .await?
                .ok_or(RemoteError::OAuth)?,
            None => return Err(RemoteError::OAuth),
        }
    };
    if public_url(&metadata.resource)? != *resource || metadata.authorization_servers.len() != 1 {
        return Err(RemoteError::OAuth);
    }
    let issuer = public_url(&metadata.authorization_servers[0])?;
    if issuer.query().is_some() {
        return Err(RemoteError::OAuth);
    }
    let metadata = &metadata;
    let paths = [
        well_known(&issuer, "oauth-authorization-server", false),
        well_known(&issuer, "openid-configuration", false),
        well_known(&issuer, "openid-configuration", true),
    ];
    let mut server: Option<ServerMetadata> = None;
    for url in paths {
        if let Some(document) = get_json(http, &issuer, url).await? {
            server = Some(document);
            break;
        }
    }
    let server = server.ok_or(RemoteError::OAuth)?;
    if public_url(&server.issuer)? != issuer
        || !server
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == "S256")
        || !server
            .token_endpoint_auth_methods_supported
            .iter()
            .any(|method| method == "none")
    {
        return Err(RemoteError::OAuth);
    }
    let authorize = public_url(&server.authorization_endpoint)?;
    let token = public_url(&server.token_endpoint)?;
    check_destination(&issuer, &authorize)?;
    check_destination(&issuer, &token)?;
    if authorize.query_pairs().any(|(name, _)| {
        matches!(
            name.as_ref(),
            "client_id"
                | "redirect_uri"
                | "response_type"
                | "state"
                | "code_challenge"
                | "code_challenge_method"
                | "resource"
                | "scope"
        )
    }) {
        return Err(RemoteError::OAuth);
    }
    let scope = params.get("scope").cloned().or_else(|| {
        (!metadata.scopes_supported.is_empty()).then(|| metadata.scopes_supported.join(" "))
    });
    if scope.as_deref().is_some_and(|value| {
        value.len() > 1024
            || !value.split(' ').all(|token| {
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
            })
    }) {
        return Err(RemoteError::OAuth);
    }
    Ok(Authorization {
        issuer: UrlString(server.issuer),
        resource: UrlString::new(resource.clone()),
        authorize: UrlString::new(authorize),
        token: UrlString::new(token),
        scope,
        response_issuer: server.authorization_response_iss_parameter_supported,
    })
}

pub(super) fn now() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}

async fn get_json<T: DeserializeOwned>(
    http: &PublicHttp,
    origin: &Url,
    url: Url,
) -> Result<Option<T>> {
    let reply = http
        .get(origin, url, HeaderMap::new(), MAX_METADATA)
        .await?;
    if matches!(reply.status.as_u16(), 404 | 405 | 410) {
        return Ok(None);
    }
    if !reply.status.is_success() {
        return Err(RemoteError::OAuth);
    }
    serde_json::from_slice(&reply.body)
        .map(Some)
        .map_err(|_| RemoteError::OAuth)
}

fn well_known(url: &Url, name: &str, suffix: bool) -> Url {
    let path = url.path().trim_end_matches('/');
    let mut result = url.clone();
    result.set_path(&if suffix {
        format!("{path}/.well-known/{name}")
    } else {
        format!("/.well-known/{name}{path}")
    });
    result.set_query(None);
    result
}

fn bearer_params(challenge: &str) -> Result<HashMap<String, String>> {
    if challenge.len() > 4096 {
        return Err(RemoteError::OAuth);
    }
    let challenge = challenge.trim();
    let (scheme, parameters) = challenge.split_once(' ').unwrap_or((challenge, ""));
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(RemoteError::OAuth);
    }
    let mut parts = HashMap::new();
    let mut remaining = parameters.trim();
    while !remaining.is_empty() {
        let (key, after_eq) = remaining.split_once('=').ok_or(RemoteError::OAuth)?;
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(RemoteError::OAuth);
        }
        let after_eq = after_eq.trim_start();
        let (value, rest) = if let Some(quoted) = after_eq.strip_prefix('"') {
            let mut end = None;
            let mut escape = false;
            let mut value = String::new();
            for (index, ch) in quoted.char_indices() {
                if ch == '"' && !escape {
                    end = Some(index + 1);
                    break;
                }
                if ch == '\\' && !escape {
                    escape = true;
                } else {
                    value.push(ch);
                    escape = false;
                }
            }
            (value, &quoted[end.ok_or(RemoteError::OAuth)?..])
        } else {
            let (value, _) = after_eq.split_once(',').unwrap_or((after_eq, ""));
            (value.trim().to_owned(), &after_eq[value.len()..])
        };
        if parts.insert(key, value).is_some() {
            return Err(RemoteError::OAuth);
        }
        let rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        remaining = rest
            .strip_prefix(',')
            .ok_or(RemoteError::OAuth)?
            .trim_start();
    }
    Ok(parts)
}

#[derive(Default)]
pub(super) struct Pending(Mutex<HashMap<String, Flow>>);

pub(super) struct Flow {
    owner: String,
    pub app: String,
    created: Instant,
    verifier: Zeroizing<String>,
    client_id: String,
    redirect: String,
    oauth: Authorization,
}

impl Pending {
    pub fn start(
        &self,
        actor: &Principal,
        app: &str,
        oauth: Authorization,
        client_id: &str,
        redirect: &str,
    ) -> Result<Url> {
        if client_id.is_empty()
            || client_id.len() > 512
            || client_id.chars().any(char::is_control)
            || redirect.len() > super::MAX_URL
        {
            return Err(RemoteError::OAuth);
        }
        let parsed = Url::parse(redirect).map_err(|_| RemoteError::OAuth)?;
        let local = parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
            && parsed.port().is_some();
        if parsed.path() != "/api/remote/oauth/callback"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || (!local && public_url(redirect).is_err())
        {
            return Err(RemoteError::OAuth);
        }
        let state = random_secret().map_err(|_| RemoteError::Store)?;
        let verifier = Zeroizing::new(random_secret().map_err(|_| RemoteError::Store)?);
        let mut authorize = oauth.authorize.as_url()?;
        authorize
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect)
            .append_pair("state", &state)
            .append_pair("code_challenge_method", "S256")
            .append_pair(
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            )
            .append_pair("resource", &oauth.resource.0);
        if let Some(scope) = &oauth.scope {
            authorize.query_pairs_mut().append_pair("scope", scope);
        }
        let mut pending = self.0.lock().map_err(|_| RemoteError::Store)?;
        pending.retain(|_, flow| {
            flow.created.elapsed() < STATE_LIFETIME
                && !(flow.owner == actor.subject() && flow.app == app)
        });
        if pending.len() >= 128
            || pending
                .values()
                .filter(|flow| flow.owner == actor.subject())
                .count()
                >= 8
        {
            return Err(RemoteError::Busy);
        }
        pending.insert(
            state,
            Flow {
                owner: actor.subject().to_owned(),
                app: app.to_owned(),
                created: Instant::now(),
                verifier,
                client_id: client_id.to_owned(),
                redirect: redirect.to_owned(),
                oauth,
            },
        );
        Ok(authorize)
    }

    pub fn take(&self, actor: &Principal, state: &str) -> Result<Flow> {
        if state.len() != 64 {
            return Err(RemoteError::State);
        }
        let mut pending = self.0.lock().map_err(|_| RemoteError::Store)?;
        if pending.get(state).is_none_or(|flow| {
            flow.owner != actor.subject() || flow.created.elapsed() >= STATE_LIFETIME
        }) {
            return Err(RemoteError::State);
        }
        pending.remove(state).ok_or(RemoteError::State)
    }
}

impl Flow {
    pub fn matches(&self, oauth: Option<&Authorization>) -> bool {
        oauth == Some(&self.oauth)
    }

    pub async fn exchange(
        &self,
        http: &PublicHttp,
        code: &str,
        resource: &Url,
        issuer: Option<&str>,
    ) -> Result<Credential> {
        if code.is_empty()
            || code.len() > 2048
            || code.chars().any(char::is_control)
            || self.oauth.resource.as_url()? != *resource
            || (self.oauth.response_issuer && issuer.is_none())
            || issuer.is_some_and(|issuer| issuer != self.oauth.issuer.0)
        {
            return Err(RemoteError::OAuth);
        }
        let url = self.oauth.token.as_url()?;
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.extend_pairs([
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", &self.client_id),
                ("redirect_uri", &self.redirect),
                ("code_verifier", self.verifier.as_str()),
                ("resource", resource.as_str()),
            ]);
            form.finish().into_bytes()
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let reply = http
            .request(
                &self.oauth.issuer.as_url()?,
                url,
                Method::POST,
                headers,
                body,
                MAX_METADATA,
            )
            .await?;
        if !reply.status.is_success() {
            return Err(RemoteError::OAuth);
        }
        let token: Token =
            serde_json::from_slice(&Zeroizing::new(reply.body)).map_err(|_| RemoteError::OAuth)?;
        let access_token = Zeroizing::new(token.access_token);
        if !token.token_type.eq_ignore_ascii_case("bearer")
            || !access_token.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
            })
        {
            return Err(RemoteError::OAuth);
        }
        let expiry = now().saturating_add(token.expires_in.unwrap_or(3600).min(30 * 24 * 3600));
        let mut bytes = Zeroizing::new(Vec::with_capacity(8 + access_token.len()));
        bytes.extend(expiry.to_be_bytes());
        bytes.extend(access_token.as_bytes());
        let credential = Credential {
            bytes,
            account: None,
        };
        credential.token()?;
        Ok(credential)
    }
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    token_type: String,
    expires_in: Option<u64>,
}
