use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{
    Method,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    access::{
        Account, AccountError, Principal,
        accounts::{
            CustomAccountSave, OAuthSaveTarget,
            provider_clients::{
                Audience, Authentication, ClientSummary, CreateClient, validate_client_id,
            },
            require_current_browser_session,
        },
        web::slot_for,
    },
    net::PublicHttp,
    runner::{AccountScope, AccountSlot},
    service::HostState,
};

use super::{
    Error, ProviderOAuth, Result, Target, digest, now, request,
    server::{
        Discovery, GrantKind, OAuthAccount, ScopeSeparator, Server, TokenRequestFormat, TokenType,
        endpoint, reject_host_origin,
    },
    stripe,
    token::{Grant, Material, TokenBundle, valid_token},
};

pub(super) const CALLBACK: &str = "/api/provider-oauth/custom/callback/{authority}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Connect {
    version: String,
    configuration: String,
    expected_link: Option<String>,
    client: Choice,
    label: Option<String>,
    account_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Choice {
    Saved(Saved),
    Automatic(Automatic),
    Entered(ClientCredential),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Automatic {
    automatic: bool,
}

struct AppAccount {
    linked: Option<String>,
    app: String,
    name: String,
    version: String,
    slot: AccountSlot,
}

impl AppAccount {
    fn load(state: &HostState, actor: &Principal, app: &str, slot_name: &str) -> Result<Self> {
        {
            let db = state.accounts.db()?;
            require_current_browser_session(&db, actor)?;
        }
        if !state.accounts.can_use(app, actor)? {
            return Err(AccountError::Forbidden.into());
        }
        let runtime = state.runtime.as_ref().ok_or(Error::Unconfigured)?;
        let (version, manifest) = runtime
            .active_manifest(app)
            .map_err(|_| Error::Unconfigured)?;
        let slot: AccountSlot = serde_json::from_value(
            manifest
                .get("accounts")
                .and_then(|accounts| accounts.get(slot_name))
                .cloned()
                .ok_or(AccountError::Forbidden)?,
        )
        .map_err(|_| Error::Unconfigured)?;
        let oauth = slot.oauth.as_ref().ok_or(Error::Unconfigured)?;
        for destination in std::iter::once(&slot.origin)
            .chain(&oauth.allowed_origins)
            .chain(&oauth.profile_endpoint)
        {
            reject_host_origin(state.origin(), destination)?;
        }
        if slot.scope == AccountScope::App && !state.accounts.can_edit(app, actor)? {
            return Err(AccountError::Forbidden.into());
        }
        let linked = if slot.many {
            None
        } else {
            state
                .accounts
                .linked_accounts(app, actor, &slot_for(slot_name, &slot))?
                .pop()
                .map(|account| account.id)
        };
        Ok(Self {
            linked,
            app: app.into(),
            name: slot_name.into(),
            version,
            slot,
        })
    }

    fn review_key(&self, discovery: &Discovery) -> String {
        let binding = serde_json::to_vec(&(
            &self.app,
            &self.name,
            &self.version,
            &self.linked,
            &discovery.server,
            discovery.registration_endpoint.as_ref().map(Url::as_str),
            discovery.response_issuer,
        ))
        .expect("OAuth review fields serialize");
        hex::encode(digest(&binding))
    }

    fn declaration(&self) -> Result<&OAuthAccount> {
        self.slot.oauth.as_ref().ok_or(Error::Unconfigured)
    }
}

#[derive(Serialize)]
pub(super) struct Options {
    version: String,
    configuration: String,
    registration_endpoint: Option<String>,
    origin: String,
    provider: String,
    profile_endpoint: Option<String>,
    #[serde(flatten)]
    grant: GrantOptions,
}

#[derive(Serialize)]
#[serde(tag = "grant", rename_all = "snake_case")]
enum GrantOptions {
    AuthorizationCode {
        redirect_uri: String,
        server: Server,
        scopes: Vec<String>,
        clients: Vec<ClientSummary>,
        automatic: bool,
        accounts: Vec<Account>,
    },
    ClientCredentials {
        token_endpoint: String,
        scopes: Vec<String>,
        accounts: Vec<Account>,
    },
}

pub(super) async fn options(
    state: &HostState,
    actor: &Principal,
    app: &str,
    slot: &str,
) -> Result<Options> {
    let account = AppAccount::load(state, actor, app, slot)?;
    let declaration = account.declaration()?;
    let reusable_accounts = if can_reconnect(declaration) {
        let family = declaration.family(&account.slot.origin)?;
        state
            .accounts
            .list(actor)?
            .into_iter()
            .filter(|candidate| candidate.provider == family)
            .collect()
    } else {
        Vec::new()
    };
    let discovery = state
        .accounts
        .provider_oauth
        .discover(
            &state.public_http,
            &declaration.server(),
            declaration.grant,
            state.origin(),
        )
        .await?;
    let configuration = account.review_key(&discovery);
    let registration_endpoint = discovery.registration_endpoint.as_ref().map(Url::to_string);
    let server = discovery.server;
    let grant = if declaration.grant == GrantKind::ClientCredentials {
        GrantOptions::ClientCredentials {
            token_endpoint: server.token_endpoint,
            scopes: declaration.scopes.clone(),
            accounts: reusable_accounts,
        }
    } else {
        let clients = state.accounts.provider_clients(
            actor,
            Some((&server, &account.slot.origin, &declaration.scopes)),
        )?;
        let mut eligible = Vec::new();
        for client in clients {
            if (!client.automatic || declaration.allowed_origins.len() <= 1)
                && saved_client_profile_is_trusted(&account, &server, Some(&client))?
            {
                eligible.push(client);
            }
        }
        GrantOptions::AuthorizationCode {
            redirect_uri: server.callback(state.origin()),
            clients: eligible,
            accounts: reusable_accounts,
            scopes: declaration.scopes.clone(),
            automatic: saved_client_profile_is_trusted(&account, &server, None)?
                && declaration.allowed_origins.len() <= 1
                && discovery.registration_endpoint.is_some()
                && same_origin(&server, &account.slot.origin)?,
            server,
        }
    };
    Ok(Options {
        profile_endpoint: declaration.profile_endpoint.clone(),
        provider: account.slot.provider().into(),
        origin: account.slot.origin,
        version: account.version,
        configuration,
        registration_endpoint,
        grant,
    })
}

pub(super) struct CustomPending {
    linked: Option<String>,
    app: String,
    slot: String,
    version: String,
    server: Server,
    pub(super) callback_key: String,
    response_issuer: bool,
    require_granted_scope: bool,
    client: PendingClient,
}

enum PendingClient {
    Saved {
        id: String,
        revision: i64,
        automatic: bool,
    },
    Entered(ClientCredential),
}

impl PendingClient {
    fn resource_indicator(&self, resource: &str) -> Option<String> {
        matches!(
            self,
            Self::Saved {
                automatic: true,
                ..
            }
        )
        .then(|| resource.to_owned())
    }
}

fn can_reconnect(declaration: &OAuthAccount) -> bool {
    !declaration.grant.is_code()
        || declaration.profile_endpoint.is_some()
        || declaration.token_identity_field.is_some()
}

fn same_origin(server: &Server, resource: &str) -> Result<bool> {
    Ok(endpoint(&server.issuer)?.origin() == endpoint(resource)?.origin())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ClientCredential {
    client_id: String,
    client_secret: Option<String>,
    #[serde(default)]
    authentication: Authentication,
}

impl Drop for ClientCredential {
    fn drop(&mut self) {
        self.client_secret.zeroize();
    }
}

impl ClientCredential {
    fn validate(&self) -> Result<()> {
        validate_client_id(&self.client_id)?;
        self.authentication
            .validate(self.client_secret.as_deref())?;
        Ok(())
    }
}

impl ProviderOAuth {
    async fn lock_consent(
        &self,
        target: &Target,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>> {
        match target {
            Target::New(_) => Ok(None),
            Target::Existing(id) => Ok(Some(self.refreshes[stripe(id)?].lock().await)),
        }
    }

    pub(super) async fn begin_custom(
        &self,
        state: &HostState,
        actor: &Principal,
        app: String,
        slot: String,
        input: Connect,
    ) -> Result<Started> {
        let account = AppAccount::load(state, actor, &app, &slot)?;
        if account.version != input.version {
            return Err(Error::Version);
        }
        if input.expected_link.as_deref().is_some_and(|expected| {
            account.slot.many || account.linked.as_deref().unwrap_or_default() != expected
        }) {
            return Err(Error::ConfigurationChanged);
        }
        let declaration = account.declaration()?;
        let machine = declaration.grant == GrantKind::ClientCredentials;
        let target = match (input.label, input.account_id) {
            (Some(label), None) if !label.trim().is_empty() && label.len() <= 160 => {
                Target::New(label)
            }
            (None, Some(id)) => {
                if !can_reconnect(declaration) {
                    return Err(Error::Identity);
                }
                state.accounts.oauth_target(
                    actor,
                    &declaration.family(&account.slot.origin)?,
                    &id,
                )?;
                Target::Existing(id)
            }
            _ => return Err(AccountError::Invalid.into()),
        };
        let require_granted_scope = match &target {
            Target::New(_) => false,
            Target::Existing(id) => !state.accounts.list(actor)?.into_iter().any(|candidate| {
                candidate.id == *id
                    && candidate
                        .grants
                        .iter()
                        .any(|grant| grant == account.slot.provider())
            }),
        };
        let scopes = &declaration.scopes;
        let discovery = self
            .discover(
                &state.public_http,
                &declaration.server(),
                declaration.grant,
                state.origin(),
            )
            .await?;
        if account.review_key(&discovery) != input.configuration {
            return Err(Error::ConfigurationChanged);
        }
        let server = discovery.server;
        if machine {
            let Choice::Entered(client) = input.client else {
                return Err(Error::Rejected);
            };
            client.validate()?;
            if matches!(client.authentication, Authentication::None) {
                return Err(Error::Rejected);
            }
            let _operation = self.lock_consent(&target).await?;
            let _permit = self.exchanges.try_acquire().map_err(|_| Error::Busy)?;
            let grant = CustomGrant {
                kind: GrantKind::ClientCredentials,
                provider: account.slot.provider().into(),
                token_endpoint: server.token_endpoint,
                client,
                scopes: scopes.clone(),
                optional_scopes: declaration.optional_scopes.clone(),
                scope_separator: declaration.scope_separator,
                token_request_format: declaration.token_request_format,
                token_request_scopes: declaration.token_request_scopes,
                token_type: declaration.token_type,
                token_headers: declaration.token_headers.clone(),
                resource_indicator: None,
            };
            let bundle = grant
                .issue(
                    &state.public_http,
                    declaration,
                    Grant::ClientCredentials,
                    require_granted_scope,
                )
                .await?;
            return self
                .save_custom_account(state, actor, &account, target, bundle, None)
                .map(Started::Connected);
        }
        let (client, client_id) = match input.client {
            Choice::Saved(Saved { id }) => saved_client(state, actor, &account, &server, &id)?,
            Choice::Automatic(Automatic { automatic: true }) => {
                if declaration.allowed_origins.len() > 1
                    || !saved_client_profile_is_trusted(&account, &server, None)?
                {
                    return Err(Error::Rejected);
                }
                let id = self
                    .automatic_client(
                        state,
                        actor,
                        &account,
                        &server,
                        discovery.registration_endpoint,
                    )
                    .await?;
                saved_client(state, actor, &account, &server, &id)?
            }
            Choice::Automatic(_) => return Err(Error::Rejected),
            Choice::Entered(credentials) => {
                credentials.validate()?;
                let client_id = credentials.client_id.clone();
                (PendingClient::Entered(credentials), client_id)
            }
        };
        let scopes = scopes.join(declaration.scope_separator.as_str());
        let resource = client.resource_indicator(&account.slot.origin);
        if resource.is_some() && !same_origin(&server, &account.slot.origin)? {
            return Err(Error::Rejected);
        }
        let mut authorize = endpoint(&server.authorization_endpoint)?;
        let redirect = server.callback(state.origin());
        let callback_key = server.callback_key();
        self.store_flow(
            actor,
            CustomPending {
                linked: account.linked.clone(),
                app,
                slot,
                server,
                client,
                callback_key,
                response_issuer: discovery.response_issuer,
                require_granted_scope,
                version: account.version.clone(),
            },
            target,
            redirect,
            |redirect, key, challenge| {
                let mut query = authorize.query_pairs_mut();
                query.extend_pairs([
                    ("client_id", client_id.as_str()),
                    ("redirect_uri", redirect),
                    ("response_type", "code"),
                    ("state", key),
                    ("code_challenge", challenge),
                    ("code_challenge_method", "S256"),
                ]);
                query.extend_pairs(&declaration.authorization_parameters);
                if !scopes.is_empty() {
                    query.append_pair("scope", &scopes);
                }
                if let Some(resource) = &resource {
                    query.append_pair("resource", resource);
                }
                drop(query);
                authorize
            },
        )
        .map(Started::Authorization)
    }

    async fn automatic_client(
        &self,
        state: &HostState,
        actor: &Principal,
        account: &AppAccount,
        server: &Server,
        registration_endpoint: Option<Url>,
    ) -> Result<String> {
        let declaration = account.declaration()?;
        if !same_origin(server, &account.slot.origin)? {
            return Err(Error::Rejected);
        }
        let key = format!(
            "{}\0{}\0{}",
            actor.subject(),
            server.issuer,
            account.slot.origin
        );
        let index = usize::from(digest(key.as_bytes())[0]) % self.registrations.len();
        let _registration = self.registrations[index]
            .try_lock()
            .map_err(|_| Error::Busy)?;
        if let Some(client) = state
            .accounts
            .provider_clients(
                actor,
                Some((server, &account.slot.origin, &declaration.scopes)),
            )?
            .into_iter()
            .find(|client| client.automatic && client.can_manage)
        {
            return Ok(client.id);
        }
        let registration_url = registration_endpoint.ok_or(Error::Unconfigured)?;
        let _permit = self.exchanges.try_acquire().map_err(|_| Error::Busy)?;
        let redirect = server.callback(state.origin());
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let body = serde_json::to_vec(&json!({
            "client_name": "Runtap",
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": declaration.scopes.join(" "),
        }))
        .map_err(|_| Error::Rejected)?;
        let body = request::send(
            &state.public_http,
            &registration_url,
            Method::POST,
            headers,
            body,
            32 * 1024,
        )
        .await?;
        #[derive(Deserialize)]
        struct DynamicClient {
            client_id: String,
            client_secret: Option<String>,
            token_endpoint_auth_method: Authentication,
            redirect_uris: Vec<String>,
        }
        let registered: DynamicClient =
            serde_json::from_slice(&body).map_err(|_| Error::Rejected)?;
        let DynamicClient {
            client_id,
            client_secret,
            token_endpoint_auth_method,
            redirect_uris,
        } = registered;
        let secret = client_secret.map(Zeroizing::new);
        if redirect_uris != [redirect] {
            return Err(Error::Rejected);
        }
        if !matches!(token_endpoint_auth_method, Authentication::None) || secret.is_some() {
            return Err(Error::Rejected);
        }
        Ok(state
            .accounts
            .register_provider_client(
                actor,
                server.clone(),
                CreateClient {
                    label: format!(
                        "Automatic client for {}",
                        endpoint(&server.issuer)?
                            .host_str()
                            .ok_or(Error::Rejected)?
                    ),
                    client_id,
                    client_secret: None,
                    authentication: token_endpoint_auth_method,
                    audience: Audience::Private,
                    resource: account.slot.origin.clone(),
                    additional_origins: Vec::new(),
                    scopes: declaration.scopes.clone(),
                },
                true,
            )?
            .id)
    }

    pub(super) async fn complete_custom(
        &self,
        state: &HostState,
        actor: &Principal,
        authority: &str,
        key: &str,
        code: Option<Zeroizing<String>>,
        issuer: Option<&str>,
    ) -> Result<(Account, String)> {
        let flow = self.consume(actor, authority, key)?;
        let pending = flow.provider;
        let code = code
            .filter(|code| valid_token(code))
            .ok_or(Error::Rejected)?;
        let accounts = &state.accounts;
        let context = AppAccount::load(state, actor, &pending.app, &pending.slot)?;
        if context.version != pending.version {
            return Err(Error::State);
        }
        let declaration = context.declaration()?;
        if pending.linked != context.linked {
            return Err(Error::ConfigurationChanged);
        }
        if pending.response_issuer && issuer.is_none() {
            return Err(Error::Rejected);
        }
        if declaration.issuer.is_some()
            && let Some(issuer) = issuer
            && endpoint(issuer)?.as_str() != pending.server.issuer
        {
            return Err(Error::Rejected);
        }
        let _operation = self.lock_consent(&flow.target).await?;
        let _permit = self.exchanges.try_acquire().map_err(|_| Error::Busy)?;
        let slot = slot_for(&pending.slot, &context.slot);
        let (client_revision, client) = match &pending.client {
            PendingClient::Saved { id, revision, .. } => {
                let record = accounts.provider_client(
                    actor,
                    id,
                    &pending.server,
                    &context.slot.origin,
                    &declaration.scopes,
                )?;
                if record.summary.revision != *revision {
                    return Err(Error::State);
                }
                (
                    Some((id.as_str(), *revision)),
                    ClientCredential {
                        client_id: record.summary.client_id,
                        client_secret: record.secret.as_ref().map(|secret| secret.to_string()),
                        authentication: record.summary.authentication,
                    },
                )
            }
            PendingClient::Entered(client) => (None, client.clone()),
        };
        let grant = CustomGrant {
            kind: GrantKind::AuthorizationCode,
            provider: slot.provider.into(),
            token_endpoint: pending.server.token_endpoint,
            client,
            scopes: declaration.scopes.clone(),
            optional_scopes: declaration.optional_scopes.clone(),
            scope_separator: declaration.scope_separator,
            token_request_format: declaration.token_request_format,
            token_request_scopes: declaration.token_request_scopes,
            token_type: declaration.token_type,
            token_headers: declaration.token_headers.clone(),
            resource_indicator: pending.client.resource_indicator(&context.slot.origin),
        };
        let bundle = grant
            .issue(
                &state.public_http,
                declaration,
                Grant::Code {
                    code: &code,
                    verifier: &flow.verifier,
                    redirect: &flow.redirect,
                },
                pending.require_granted_scope,
            )
            .await?;
        let account =
            self.save_custom_account(state, actor, &context, flow.target, bundle, client_revision)?;
        Ok((account, pending.app))
    }

    fn save_custom_account(
        &self,
        state: &HostState,
        actor: &Principal,
        context: &AppAccount,
        target: Target,
        bundle: TokenBundle,
        client_revision: Option<(&str, i64)>,
    ) -> Result<Account> {
        let accounts = &state.accounts;
        let slot = slot_for(&context.name, &context.slot);
        let encoded = bundle.encode()?;
        let family = context.declaration()?.family(&context.slot.origin)?;
        let save = |target, slot| {
            state
                .apps
                .pin_versions([(context.app.clone(), context.version.clone())], || {
                    accounts.save_custom_oauth(
                        actor,
                        CustomAccountSave {
                            app: &context.app,
                            linked: context.linked.as_deref(),
                            slot,
                            target,
                            client_revision,
                            family: &family,
                            identity: bundle.identity(),
                        },
                        &encoded,
                    )
                })
                .map_err(|_| Error::State)?
                .map_err(|error| match error {
                    AccountError::StaleApproval => Error::ConfigurationChanged,
                    other => other.into(),
                })
        };
        let account = match target {
            Target::New(label) => save(OAuthSaveTarget::New(&label), slot)?,
            Target::Existing(id) => save(OAuthSaveTarget::Existing(&id), slot)?,
        };
        Ok(account)
    }
}

fn saved_client_profile_is_trusted(
    account: &AppAccount,
    server: &Server,
    client: Option<&ClientSummary>,
) -> Result<bool> {
    let Some(profile) = &account.declaration()?.profile_endpoint else {
        return Ok(true);
    };
    let origin = endpoint(profile)?.origin();
    for trusted in [&account.slot.origin, &server.issuer, &server.token_endpoint]
        .into_iter()
        .chain(client.into_iter().map(|client| &client.resource))
        .chain(
            client
                .into_iter()
                .flat_map(|client| &client.additional_origins),
        )
    {
        if origin == endpoint(trusted)?.origin() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn saved_client(
    state: &HostState,
    actor: &Principal,
    account: &AppAccount,
    server: &Server,
    id: &str,
) -> Result<(PendingClient, String)> {
    let record = state.accounts.provider_client(
        actor,
        id,
        server,
        &account.slot.origin,
        &account.declaration()?.scopes,
    )?;
    if !saved_client_profile_is_trusted(account, server, Some(&record.summary))?
        || (record.summary.automatic && account.declaration()?.allowed_origins.len() > 1)
    {
        return Err(AccountError::Forbidden.into());
    }
    Ok((
        PendingClient::Saved {
            id: id.into(),
            revision: record.summary.revision,
            automatic: record.summary.automatic,
        },
        record.summary.client_id,
    ))
}

pub(super) enum Started {
    Authorization(Url),
    Connected(Account),
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct CustomGrant {
    #[serde(default, skip_serializing_if = "GrantKind::is_code")]
    kind: GrantKind,
    pub(super) provider: String,
    token_endpoint: String,
    client: ClientCredential,
    scopes: Vec<String>,
    optional_scopes: Vec<String>,
    #[serde(default)]
    scope_separator: ScopeSeparator,
    #[serde(default)]
    token_request_format: TokenRequestFormat,
    token_request_scopes: bool,
    #[serde(default)]
    token_type: TokenType,
    #[serde(default)]
    token_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource_indicator: Option<String>,
}

impl CustomGrant {
    pub(super) fn requires_refresh_token(&self) -> bool {
        self.kind.is_code()
    }

    async fn issue(
        self,
        http: &PublicHttp,
        declaration: &OAuthAccount,
        grant: Grant<'_>,
        require_granted_scope: bool,
    ) -> Result<TokenBundle> {
        let (material, expires_at, payload) =
            self.exchange(http, grant, require_granted_scope).await?;
        let identity = if let Some(pointer) = &declaration.token_identity_field {
            let value: Value = serde_json::from_slice(&payload).map_err(|_| Error::Rejected)?;
            identity_value(value.pointer(pointer))?
        } else if self.kind == GrantKind::ClientCredentials
            && declaration.profile_endpoint.is_none()
        {
            self.client.client_id.clone()
        } else {
            identity(http, declaration, &material.access_token).await?
        };
        Ok(TokenBundle {
            identity,
            expires_at,
            material,
            grant: self,
        })
    }

    async fn exchange(
        &self,
        http: &PublicHttp,
        grant: Grant<'_>,
        require_granted_scope: bool,
    ) -> Result<(Material, Option<u64>, Zeroizing<Vec<u8>>)> {
        let token_endpoint = endpoint(&self.token_endpoint)?;
        let mut form = Vec::new();
        let mut authorization = None;
        let client_id = self.client.client_id.as_str();
        let secret = self.client.client_secret.as_deref();
        match self.client.authentication {
            Authentication::None => form.push(("client_id", client_id)),
            Authentication::ClientSecretPost => {
                form.extend([
                    ("client_id", client_id),
                    ("client_secret", secret.ok_or(Error::Rejected)?),
                ]);
            }
            Authentication::ClientSecretBasic => {
                let encode = |value: &str| {
                    url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
                };
                let auth = Zeroizing::new(format!(
                    "{}:{}",
                    encode(client_id),
                    encode(secret.ok_or(Error::Rejected)?)
                ));
                let value = Zeroizing::new(format!("Basic {}", STANDARD.encode(auth.as_bytes())));
                let mut value = HeaderValue::from_str(&value).map_err(|_| Error::Rejected)?;
                value.set_sensitive(true);
                authorization = Some(value);
            }
        }
        let requested_scope = self
            .scopes
            .iter()
            .filter(|scope| self.optional_scopes.binary_search(scope).is_err())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(self.scope_separator.as_str());
        if (self.token_request_scopes || matches!(grant, Grant::ClientCredentials))
            && !requested_scope.is_empty()
        {
            form.push(("scope", &requested_scope));
        }
        if let Some(resource) = &self.resource_indicator {
            form.push(("resource", resource));
        }
        let former = match grant {
            Grant::Code {
                code,
                verifier,
                redirect,
            } => {
                form.extend([
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("code_verifier", verifier),
                    ("redirect_uri", redirect),
                ]);
                None
            }
            Grant::Refresh(token) => {
                form.extend([("grant_type", "refresh_token"), ("refresh_token", token)]);
                Some(token)
            }
            Grant::ClientCredentials => {
                form.push(("grant_type", "client_credentials"));
                None
            }
        };
        let payload = request::token(
            http,
            &token_endpoint,
            form,
            authorization,
            self.token_request_format,
            &self.token_headers,
        )
        .await?;
        #[derive(Deserialize)]
        struct Reply {
            token_type: String,
            ok: Option<bool>,
            error: Option<String>,
            scope: Option<String>,
            expires_in: Option<u64>,
            #[serde(flatten)]
            material: Material,
        }
        let mut reply: Reply = serde_json::from_slice(&payload).map_err(|_| Error::Rejected)?;
        if reply.ok == Some(false)
            || reply.error.is_some()
            || !self.token_type.matches(&reply.token_type)
            || !valid_token(&reply.material.access_token)
            || reply
                .material
                .refresh_token
                .as_deref()
                .is_some_and(|token| !valid_token(token))
        {
            return Err(Error::Rejected);
        }
        if require_granted_scope && reply.scope.is_none() {
            return Err(Error::Rejected);
        }
        if let Some(scope) = &reply.scope {
            let mut granted = scope
                .split(self.scope_separator.as_str())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>();
            granted.sort_unstable();
            if granted.iter().any(|scope| {
                self.scopes
                    .binary_search_by(|requested| requested.as_str().cmp(scope))
                    .is_err()
            }) || self.scopes.iter().any(|scope| {
                granted.binary_search(&scope.as_str()).is_err()
                    && self.optional_scopes.binary_search(scope).is_err()
            }) {
                return Err(Error::Rejected);
            }
        }
        let expires_at = match reply.expires_in {
            None => (self.kind == GrantKind::ClientCredentials).then(|| now() + 3600),
            Some(seconds) if (1..=31_536_000).contains(&seconds) => Some(now() + seconds),
            Some(_) => return Err(Error::Rejected),
        };
        if reply.material.refresh_token.is_none() {
            reply.material.refresh_token = former.map(str::to_owned);
        }
        Ok((reply.material, expires_at, payload))
    }

    pub(super) async fn refresh(
        &self,
        http: &PublicHttp,
        refresh_token: Option<&str>,
        identity: &str,
    ) -> Result<TokenBundle> {
        let grant = if self.kind == GrantKind::ClientCredentials {
            Grant::ClientCredentials
        } else {
            Grant::Refresh(refresh_token.ok_or(Error::Rejected)?)
        };
        let (material, expires_at, _) = self.exchange(http, grant, false).await?;
        Ok(TokenBundle {
            identity: identity.into(),
            material,
            expires_at,
            grant: self.clone(),
        })
    }
}

async fn identity(http: &PublicHttp, declaration: &OAuthAccount, token: &str) -> Result<String> {
    let Some(profile) = &declaration.profile_endpoint else {
        return Ok(String::new());
    };
    let profile = endpoint(profile)?;
    let body = request::profile(http, &profile, token, HeaderMap::new()).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| Error::Rejected)?;
    let field = declaration
        .identity_field
        .as_deref()
        .ok_or(Error::Rejected)?;
    identity_value(value.get(field))
}

fn identity_value(value: Option<&Value>) -> Result<String> {
    match value {
        Some(Value::String(id)) if !id.trim().is_empty() && id.len() <= 512 => Ok(id.clone()),
        Some(Value::Number(id)) if id.is_i64() || id.is_u64() => Ok(id.to_string()),
        _ => Err(Error::Rejected),
    }
}
