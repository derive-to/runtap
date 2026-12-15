use std::collections::BTreeMap;

use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    access::accounts::provider_clients::Authentication,
    net::{PublicHttp, check_destination},
    runner::RunnerError,
};

use super::{AccountError, Error, Result, digest};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OAuthAccount {
    #[serde(default, skip_serializing_if = "GrantKind::is_code")]
    pub(super) grant: GrantKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) client_authentication: Option<Authentication>,
    pub(crate) issuer: Option<String>,
    pub(crate) authorization_endpoint: Option<String>,
    pub(crate) token_endpoint: Option<String>,
    #[serde(default)]
    pub(crate) scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) optional_scopes: Vec<String>,
    pub(super) profile_endpoint: Option<String>,
    pub(super) identity_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) allowed_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) authorization_parameters: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "ScopeSeparator::is_space")]
    pub(crate) scope_separator: ScopeSeparator,
    #[serde(default, skip_serializing_if = "TokenRequestFormat::is_form")]
    pub(crate) token_request_format: TokenRequestFormat,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) token_request_scopes: bool,
    #[serde(default, skip_serializing_if = "TokenType::is_bearer")]
    pub(super) token_type: TokenType,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) token_headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) token_identity_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) token_workspace_field: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) require_https_callback: bool,
}

impl OAuthAccount {
    pub(crate) fn prepare(&mut self, origin: &str) -> std::result::Result<String, RunnerError> {
        let invalid = |_| RunnerError::Invalid("OAuth account declaration");
        self.issuer = self
            .issuer
            .as_deref()
            .map(endpoint)
            .transpose()
            .map_err(invalid)?
            .map(Into::into);
        self.authorization_endpoint = self
            .authorization_endpoint
            .as_deref()
            .map(endpoint)
            .transpose()
            .map_err(invalid)?
            .map(Into::into);
        self.token_endpoint = self
            .token_endpoint
            .as_deref()
            .map(endpoint)
            .transpose()
            .map_err(invalid)?
            .map(Into::into);
        self.server().validate(self.grant).map_err(invalid)?;
        if !self.grant.is_code() && matches!(self.client_authentication, Some(Authentication::None))
        {
            return Err(RunnerError::Invalid(
                "OAuth service account requires a client secret",
            ));
        }
        normalize_scopes(&mut self.scopes)
            .map_err(|_| RunnerError::Invalid("OAuth account scopes"))?;
        normalize_scopes(&mut self.optional_scopes)
            .map_err(|_| RunnerError::Invalid("OAuth account optional scopes"))?;
        if self
            .optional_scopes
            .iter()
            .any(|scope| self.scopes.binary_search(scope).is_err())
        {
            return Err(RunnerError::Invalid(
                "OAuth optional scope was not requested",
            ));
        }
        if self.allowed_origins.len() > 16 {
            return Err(RunnerError::Invalid("OAuth account origins"));
        }
        for allowed in &mut self.allowed_origins {
            *allowed = resource(allowed).map_err(invalid)?;
        }
        self.allowed_origins.sort_unstable();
        self.allowed_origins.dedup();
        let origin = resource(origin).map_err(invalid)?;
        if !self.allowed_origins.is_empty() && !self.allowed_origins.contains(&origin) {
            return Err(RunnerError::Invalid("OAuth slot outside allowed origins"));
        }
        if self.allowed_origins.len() == 1 {
            self.allowed_origins.clear();
        }
        if self.authorization_parameters.len() > 16
            || self.authorization_parameters.iter().any(|(key, value)| {
                key.is_empty()
                    || key.len() > 64
                    || !key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    || matches!(
                        key.to_ascii_lowercase().as_str(),
                        "client_id"
                            | "client_secret"
                            | "redirect_uri"
                            | "state"
                            | "scope"
                            | "response_type"
                            | "response_mode"
                            | "code_challenge"
                            | "code_challenge_method"
                            | "resource"
                            | "request"
                            | "request_uri"
                    )
                    || value.is_empty()
                    || value.len() > 512
                    || value.chars().any(char::is_control)
            })
        {
            return Err(RunnerError::Invalid("OAuth authorization parameters"));
        }
        if self.scope_separator.as_str() == ","
            && self.scopes.iter().any(|scope| scope.contains(','))
        {
            return Err(RunnerError::Invalid("OAuth account scopes"));
        }
        if let Some(profile) = &self.profile_endpoint {
            let profile = endpoint(profile).map_err(invalid)?;
            let profile_origin = profile.origin().ascii_serialization();
            if profile_origin != origin && !self.allowed_origins.contains(&profile_origin) {
                return Err(RunnerError::Invalid("OAuth profile origin"));
            }
            self.profile_endpoint = Some(profile.into());
            let field = self.identity_field.get_or_insert_with(|| "sub".into());
            if field.is_empty() || field.len() > 128 || field.chars().any(char::is_control) {
                return Err(RunnerError::Invalid("OAuth profile field"));
            }
        } else if self.identity_field.is_some() {
            return Err(RunnerError::Invalid("OAuth profile field without endpoint"));
        }
        let mut token_headers = BTreeMap::new();
        if self.token_headers.len() > 8 {
            return Err(RunnerError::Invalid("OAuth token version headers"));
        }
        for (name, value) in std::mem::take(&mut self.token_headers) {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| RunnerError::Invalid("OAuth token version header name"))?;
            if !name.as_str().ends_with("-version")
                || value.is_empty()
                || value.len() > 128
                || HeaderValue::from_str(&value).is_err()
                || token_headers.insert(name.to_string(), value).is_some()
            {
                return Err(RunnerError::Invalid("OAuth token version headers"));
            }
        }
        self.token_headers = token_headers;
        if self.token_identity_field.as_deref().is_some_and(|field| {
            self.profile_endpoint.is_some()
                || !field.starts_with('/')
                || field.len() > 128
                || field.chars().any(char::is_control)
        }) {
            return Err(RunnerError::Invalid("OAuth token identity field"));
        }
        if self.token_workspace_field.as_deref().is_some_and(|field| {
            self.token_identity_field.is_none()
                || !field.starts_with('/')
                || field.len() > 128
                || field.chars().any(char::is_control)
        }) {
            return Err(RunnerError::Invalid("OAuth token workspace field"));
        }
        let origin = self.allowed_origins.is_empty().then_some(origin);
        let identity = serde_json::to_vec(&(origin, self.credential_contract()))
            .map_err(|_| RunnerError::Protocol)?;
        Ok(format!("oauth:v1:{}", hex::encode(digest(&identity))))
    }

    fn credential_contract(&self) -> Self {
        Self {
            client_authentication: None,
            ..self.clone()
        }
    }

    pub(super) fn family(&self, origin: &str) -> Result<String> {
        let mut contract = self.credential_contract();
        contract.scopes.clear();
        contract.optional_scopes.clear();
        let origin = self.allowed_origins.is_empty().then_some(origin);
        let identity = serde_json::to_vec(&(origin, contract)).map_err(|_| Error::Rejected)?;
        Ok(format!("oauth:family:{}", hex::encode(digest(&identity))))
    }

    pub(super) fn server(&self) -> ServerDeclaration {
        ServerDeclaration {
            issuer: self.issuer.clone(),
            authorization_endpoint: self.authorization_endpoint.clone(),
            token_endpoint: self.token_endpoint.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub(crate) enum ScopeSeparator {
    #[default]
    #[serde(rename = " ")]
    Space,
    #[serde(rename = ",")]
    Comma,
}

impl ScopeSeparator {
    fn is_space(&self) -> bool {
        matches!(self, Self::Space)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Space => " ",
            Self::Comma => ",",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TokenRequestFormat {
    #[default]
    Form,
    Json,
}

impl TokenRequestFormat {
    pub(crate) fn is_form(&self) -> bool {
        matches!(self, Self::Form)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TokenType {
    #[default]
    Bearer,
    Bot,
}

impl TokenType {
    fn is_bearer(&self) -> bool {
        matches!(self, Self::Bearer)
    }

    pub(super) fn matches(self, value: &str) -> bool {
        value.eq_ignore_ascii_case(match self {
            Self::Bearer => "bearer",
            Self::Bot => "bot",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GrantKind {
    #[default]
    AuthorizationCode,
    ClientCredentials,
}

impl GrantKind {
    pub(super) fn is_code(&self) -> bool {
        *self == Self::AuthorizationCode
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ServerDeclaration {
    pub(super) issuer: Option<String>,
    pub(super) authorization_endpoint: Option<String>,
    pub(super) token_endpoint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(in crate::access) struct Server {
    pub(in crate::access) issuer: String,
    pub(in crate::access) authorization_endpoint: String,
    pub(in crate::access) token_endpoint: String,
}

pub(super) struct Discovery {
    pub(super) server: Server,
    pub(super) registration_endpoint: Option<Url>,
    pub(super) response_issuer: bool,
}

pub(super) fn reject_host_origin(host: &str, destination: &str) -> Result<()> {
    let host = Url::parse(host).map_err(|_| Error::Rejected)?;
    if host.origin() == endpoint(destination)?.origin() {
        return Err(Error::Rejected);
    }
    Ok(())
}

impl Discovery {
    pub(super) fn reject_host(&self, host: &str) -> Result<()> {
        for destination in [
            Some(self.server.issuer.as_str()),
            Some(self.server.authorization_endpoint.as_str()),
            Some(self.server.token_endpoint.as_str()),
            self.registration_endpoint.as_ref().map(Url::as_str),
        ]
        .into_iter()
        .flatten()
        .filter(|destination| !destination.is_empty())
        {
            reject_host_origin(host, destination)?;
        }
        Ok(())
    }
}

impl Server {
    pub(super) fn callback_key(&self) -> String {
        let identity = serde_json::to_vec(self).expect("OAuth endpoint strings serialize");
        hex::encode(digest(&identity))
    }

    pub(super) fn callback(&self, origin: &str) -> String {
        format!(
            "{origin}/api/provider-oauth/custom/callback/{}",
            self.callback_key()
        )
    }
}

impl ServerDeclaration {
    fn validate(&self, grant: GrantKind) -> Result<()> {
        if let Some(issuer) = &self.issuer {
            endpoint(issuer)?;
        }
        match (
            &self.issuer,
            &self.authorization_endpoint,
            &self.token_endpoint,
        ) {
            (None, Some(authorize), Some(token)) if grant.is_code() => {
                endpoint(authorize)?;
                endpoint(token)?;
                Ok(())
            }
            (None, None, Some(token)) if !grant.is_code() => {
                endpoint(token)?;
                Ok(())
            }
            (Some(_), None, None) => Ok(()),
            _ => Err(Error::Rejected),
        }
    }

    pub(super) async fn resolve(&self, http: &PublicHttp, grant: GrantKind) -> Result<Discovery> {
        self.validate(grant)?;
        if let Some(token) = &self.token_endpoint {
            let token_endpoint = endpoint(token)?.to_string();
            return Ok(Discovery {
                server: Server {
                    issuer: token_endpoint.clone(),
                    authorization_endpoint: self
                        .authorization_endpoint
                        .as_deref()
                        .map(endpoint)
                        .transpose()?
                        .map_or_else(String::new, Into::into),
                    token_endpoint,
                },
                registration_endpoint: None,
                response_issuer: false,
            });
        }
        let issuer = endpoint(self.issuer.as_deref().ok_or(Error::Rejected)?)?;
        let path = issuer.path().trim_end_matches('/');
        for path in [
            format!("/.well-known/oauth-authorization-server{path}"),
            format!("{path}/.well-known/openid-configuration"),
        ] {
            let mut metadata_url = issuer.clone();
            metadata_url.set_path(&path);
            let reply = http
                .request(
                    &issuer,
                    metadata_url,
                    Method::GET,
                    HeaderMap::new(),
                    Vec::new(),
                    32 * 1024,
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            if reply.status.as_u16() == 404 {
                continue;
            }
            if !reply.status.is_success() {
                return Err(Error::Unavailable);
            }
            #[derive(Deserialize)]
            struct Metadata {
                issuer: String,
                authorization_endpoint: Option<String>,
                token_endpoint: String,
                code_challenge_methods_supported: Option<Vec<String>>,
                registration_endpoint: Option<String>,
                #[serde(default)]
                authorization_response_iss_parameter_supported: bool,
            }
            let metadata: Metadata =
                serde_json::from_slice(&reply.body).map_err(|_| Error::Rejected)?;
            if endpoint(&metadata.issuer)? != issuer
                || grant.is_code()
                    && metadata
                        .code_challenge_methods_supported
                        .as_ref()
                        .is_some_and(|methods| !methods.iter().any(|method| method == "S256"))
            {
                return Err(Error::Rejected);
            }
            let authorization_endpoint = if grant.is_code() {
                endpoint(
                    metadata
                        .authorization_endpoint
                        .as_deref()
                        .ok_or(Error::Rejected)?,
                )?
                .into()
            } else {
                String::new()
            };
            let registration_endpoint = metadata
                .registration_endpoint
                .as_deref()
                .map(endpoint)
                .transpose()?;
            return Ok(Discovery {
                server: Server {
                    issuer: issuer.into(),
                    authorization_endpoint,
                    token_endpoint: endpoint(&metadata.token_endpoint)?.into(),
                },
                registration_endpoint,
                response_issuer: metadata.authorization_response_iss_parameter_supported,
            });
        }
        Err(Error::Unconfigured)
    }
}

pub(in crate::access) fn normalize_scopes(
    scopes: &mut Vec<String>,
) -> std::result::Result<(), AccountError> {
    if scopes.len() > 32
        || scopes.iter().any(|scope| {
            scope.is_empty()
                || scope.len() > 256
                || !scope
                    .bytes()
                    .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
        })
    {
        return Err(AccountError::Invalid);
    }
    scopes.sort_unstable();
    scopes.dedup();
    Ok(())
}

pub(super) fn resource(value: &str) -> Result<String> {
    let url = endpoint(value)?;
    if url.path() != "/" {
        return Err(Error::Rejected);
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) fn endpoint(value: &str) -> Result<Url> {
    if value.len() > 2048 || value.trim() != value {
        return Err(Error::Rejected);
    }
    let url = Url::parse(value).map_err(|_| Error::Rejected)?;
    if url.query().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err(Error::Rejected);
    }
    check_destination(&url, &url).map_err(|_| Error::Rejected)?;
    Ok(url)
}
