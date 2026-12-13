mod client;
mod oauth;
mod registry;
pub(crate) use registry::SCHEMA as HOST_SCHEMA;
#[cfg(test)]
mod tests;
pub(crate) mod web;

use std::{path::Path, sync::Arc, time::Duration};

use reqwest::header::HeaderValue;
use rmcp::model::{ErrorData, JsonObject, Tool};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Semaphore;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    access::{
        AccountError, Accounts, AppToolScope, AuthorizedAgent, Caller, Principal, Slot, SlotScope,
        ToolAccess, digest,
    },
    net::{NetworkError, PublicHttp, check_destination},
};

use client::Peer;
use oauth::{Authorization, Pending};
use registry::{Registry, Stored};

pub(crate) fn connector_id(id: &str) -> bool {
    id.strip_prefix("remote-").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_URL: usize = 2048;

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error("Enter a public HTTPS MCP URL")]
    Destination,
    #[error("You do not have permission to use this connector")]
    Forbidden,
    #[error("Connect a personal account for this connector")]
    Connect,
    #[error("The server's OAuth configuration is unsupported")]
    OAuth,
    #[error("The OAuth request expired or already finished")]
    State,
    #[error("The remote MCP server did not respond successfully")]
    Unavailable,
    #[error("The server returned an invalid tool list")]
    InvalidTools,
    #[error("The remote tool failed")]
    ToolFailed,
    #[error("Runtap did not receive a result. The remote tool may have run")]
    OutcomeUnknown,
    #[error("Input does not match the verified tool schema")]
    Input,
    #[error("The connector changed. Reload and try again")]
    Changed,
    #[error("Runtap is busy connecting to remote MCP servers")]
    Busy,
    #[error("Remote connector data is unavailable")]
    Store,
    #[error("The remote MCP server requires authorization")]
    Challenge(String),
    #[error(transparent)]
    Account(#[from] AccountError),
}

impl From<NetworkError> for RemoteError {
    fn from(error: NetworkError) -> Self {
        match error {
            NetworkError::Destination => Self::Destination,
            _ => Self::Unavailable,
        }
    }
}

type Result<T> = std::result::Result<T, RemoteError>;

#[derive(Clone, Debug, Serialize)]
pub struct Connector {
    pub id: String,
    pub url: String,
    pub oauth: bool,
    pub tools: Vec<Tool>,
}

pub(crate) struct VerifiedTool {
    pub definition: Tool,
    pub revision: i64,
}

#[derive(Clone)]
pub struct Remote {
    accounts: Arc<Accounts>,
    registry: Arc<Registry>,
    http: PublicHttp,
    pending: Arc<Pending>,
    outbound: Arc<Semaphore>,
}

impl Remote {
    pub fn open(profile: &Path, accounts: Arc<Accounts>) -> Result<Self> {
        Ok(Self {
            accounts,
            registry: Arc::new(Registry::open(profile)?),
            http: PublicHttp::new()?,
            pending: Arc::default(),
            outbound: Arc::new(Semaphore::new(8)),
        })
    }

    pub fn list(&self, actor: &Principal) -> Result<Vec<Connector>> {
        let ids = self.accounts.visible_apps(actor)?;
        self.registry.list(&ids)
    }

    pub async fn import(&self, actor: &Principal, url: &str) -> Result<Connector> {
        let _permit = self.outbound.try_acquire().map_err(|_| RemoteError::Busy)?;
        let (url, oauth, tools) = self.probe(url, Arc::new(|| true)).await?;
        self.registry.insert(actor, &url, oauth, tools)
    }

    pub async fn update(&self, actor: &Principal, id: &str, url: &str) -> Result<Connector> {
        if !self.accounts.can_edit(id, actor)? {
            return Err(RemoteError::Forbidden);
        }
        let stored = self.registry.get(id)?;
        if public_url(url)? == stored.url {
            return self.refresh(actor, id).await;
        }
        let _permit = self.outbound.try_acquire().map_err(|_| RemoteError::Busy)?;
        let guard = self.guard(&stored, Actor::Editor(actor.clone()), None);
        let (url, oauth, tools) = self.probe(url, guard).await?;
        self.registry.replace(&stored, actor, url, oauth, tools)
    }

    async fn probe(
        &self,
        url: &str,
        guard: client::Guard,
    ) -> Result<(Url, Option<Authorization>, Vec<Tool>)> {
        let url = public_url(url)?;
        if url.query().is_some() {
            return Err(RemoteError::Destination);
        }
        let (oauth, tools) = match self.discover(&url, None, guard.clone()).await {
            Ok(tools) => (None, tools),
            Err(RemoteError::Challenge(challenge)) => {
                if !guard() {
                    return Err(RemoteError::Forbidden);
                }
                let oauth = tokio::time::timeout(
                    NETWORK_TIMEOUT,
                    oauth::discover(&self.http, &url, &challenge),
                )
                .await
                .map_err(|_| RemoteError::Unavailable)??;
                (Some(oauth), Vec::new())
            }
            Err(error) => return Err(error),
        };
        Ok((url, oauth, tools))
    }

    pub async fn refresh(&self, actor: &Principal, id: &str) -> Result<Connector> {
        let _permit = self.outbound.try_acquire().map_err(|_| RemoteError::Busy)?;
        if !self.accounts.can_edit(id, actor)? {
            return Err(RemoteError::Forbidden);
        }
        let stored = self.registry.get(id)?;
        let credential = self.credential(&stored, Caller::User(actor))?;
        let guard = self.guard(&stored, Actor::Editor(actor.clone()), credential.as_ref());
        let tools = self
            .discover(&stored.url, credential.as_ref(), guard)
            .await?;
        self.registry.publish(&stored, actor, tools)
    }

    pub fn begin_oauth(
        &self,
        actor: &Principal,
        id: &str,
        client_id: &str,
        redirect_uri: &str,
    ) -> Result<Url> {
        if !self.accounts.can_use(id, actor)? {
            return Err(RemoteError::Forbidden);
        }
        let stored = self.registry.get(id)?;
        let oauth = stored.oauth.ok_or(RemoteError::OAuth)?;
        self.pending
            .start(actor, id, oauth, client_id, redirect_uri)
    }

    pub async fn complete_oauth(
        &self,
        actor: &Principal,
        state: &str,
        code: &str,
        issuer: Option<&str>,
    ) -> Result<Connector> {
        let _permit = self.outbound.try_acquire().map_err(|_| RemoteError::Busy)?;
        let pending = self.pending.take(actor, state)?;
        let stored = self.registry.get(&pending.app)?;
        if !self.accounts.can_use(&stored.id, actor)? {
            return Err(RemoteError::Forbidden);
        }
        if !pending.matches(stored.oauth.as_ref()) {
            return Err(RemoteError::Changed);
        }
        let token = pending
            .exchange(&self.http, code, &stored.url, issuer)
            .await?;
        let guard = self.guard(&stored, Actor::User(actor.clone()), None);
        let tools = self.discover(&stored.url, Some(&token), guard).await?;
        if !self.accounts.can_use(&stored.id, actor)? {
            return Err(RemoteError::Forbidden);
        }
        self.accounts.save_remote_account(
            &stored.id,
            stored.revision,
            actor,
            &oauth_slot(&stored.id),
            stored.url.host_str().ok_or(RemoteError::Store)?,
            &token.bytes,
        )?;
        if stored.tools.is_empty() && self.accounts.can_edit(&stored.id, actor)? {
            return self.registry.publish(&stored, actor, tools);
        }
        Ok(self.registry.get(&stored.id)?.into())
    }

    pub(crate) fn describe(&self, access: &ToolAccess) -> Option<VerifiedTool> {
        self.verified_tools(&access.app)?
            .into_iter()
            .find(|tool| tool.definition.name == access.tool)
    }

    pub(crate) fn verified_tools(&self, app: &str) -> Option<Vec<VerifiedTool>> {
        let stored = self.registry.get(app).ok()?;
        Some(
            stored
                .tools
                .into_iter()
                .map(|definition| VerifiedTool {
                    definition,
                    revision: stored.revision,
                })
                .collect(),
        )
    }

    pub fn grant_revisions(&self, tools: &[ToolAccess]) -> Result<Vec<(String, i64)>> {
        self.scope_revisions(tools, &[])
    }

    pub(crate) fn scope_revisions(
        &self,
        tools: &[ToolAccess],
        apps: &[AppToolScope],
    ) -> Result<Vec<(String, i64)>> {
        self.registry.scope_revisions(tools, apps)
    }

    pub async fn invoke(
        &self,
        actor: &AuthorizedAgent,
        access: &ToolAccess,
        input: JsonObject,
    ) -> std::result::Result<Value, ErrorData> {
        self.call(
            Actor::Agent(actor.clone(), access.tool.clone(), None),
            &access.app,
            &access.tool,
            input,
        )
        .await
        .map_err(|error| match error {
            RemoteError::Input => ErrorData::invalid_params(error.to_string(), None),
            RemoteError::Forbidden => ErrorData::invalid_params("Tool unavailable", None),
            RemoteError::Account(AccountError::OutsideConnection) => ErrorData::invalid_params(
                error.to_string(),
                Some(serde_json::json!({"reason":"account_outside_connection"})),
            ),
            _ => ErrorData::internal_error(error.to_string(), None),
        })
    }

    pub async fn call_user(
        &self,
        actor: &Principal,
        app: &str,
        tool: &str,
        input: JsonObject,
    ) -> Result<Value> {
        self.call(Actor::User(actor.clone()), app, tool, input)
            .await
    }

    async fn call(
        &self,
        mut actor: Actor,
        app: &str,
        name: &str,
        input: JsonObject,
    ) -> Result<Value> {
        let _permit = self.outbound.try_acquire().map_err(|_| RemoteError::Busy)?;
        if !actor.can_use(&self.accounts, app) {
            return Err(RemoteError::Forbidden);
        }
        let stored = self.registry.get(app)?;
        let tool = stored
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .ok_or(RemoteError::Forbidden)?;
        if let Actor::Agent(_, _, read_only) = &mut actor {
            *read_only = Some(false);
        }
        let verify_read_only = !actor.can_use(&self.accounts, app);
        if verify_read_only {
            if let Actor::Agent(_, _, read_only) = &mut actor {
                *read_only =
                    Some(tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true));
            }
            if !actor.can_use(&self.accounts, app) {
                return Err(RemoteError::Forbidden);
            }
        }
        let input = Value::Object(input);
        let schema = Value::Object((*tool.input_schema).clone());
        if !jsonschema::options()
            .offline()
            .build(&schema)
            .map_err(|_| RemoteError::InvalidTools)?
            .is_valid(&input)
        {
            return Err(RemoteError::Input);
        }
        let credential = self.credential(&stored, actor.account_caller())?;
        let guard = self.guard(&stored, actor, credential.as_ref());
        let Value::Object(input) = input else {
            return Err(RemoteError::Input);
        };
        let client = tokio::time::timeout(
            NETWORK_TIMEOUT,
            Peer::connect(&self.http, &stored.url, credential.as_ref(), guard.clone()),
        )
        .await
        .map_err(|_| RemoteError::Unavailable)??;
        if verify_read_only {
            let current = tokio::time::timeout(NETWORK_TIMEOUT, client.tools())
                .await
                .map_err(|_| RemoteError::Unavailable)??;
            if !current.iter().any(|entry| entry == tool) {
                return Err(RemoteError::Changed);
            }
        }
        let value = tokio::time::timeout(NETWORK_TIMEOUT, client.call(name, input))
            .await
            .map_err(|_| RemoteError::OutcomeUnknown)?;
        if !guard() {
            return Err(RemoteError::Forbidden);
        }
        value
    }

    async fn discover(
        &self,
        url: &Url,
        credential: Option<&Credential>,
        guard: client::Guard,
    ) -> Result<Vec<Tool>> {
        tokio::time::timeout(NETWORK_TIMEOUT, async {
            let client = Peer::connect(&self.http, url, credential, guard).await?;
            match client.tools().await {
                Err(RemoteError::Challenge(_)) if credential.is_some() => Err(RemoteError::Connect),
                result => result,
            }
        })
        .await
        .map_err(|_| RemoteError::Unavailable)?
    }

    fn credential(&self, stored: &Stored, caller: Caller<'_>) -> Result<Option<Credential>> {
        if stored.oauth.is_none() {
            return Ok(None);
        }
        self.resolve_credential(&stored.id, caller).map(Some)
    }

    fn resolve_credential(&self, app: &str, caller: Caller<'_>) -> Result<Credential> {
        let account = self
            .accounts
            .resolve(app, caller, &oauth_slot(app))
            .map_err(|error| match error {
                AccountError::MissingLink => RemoteError::Connect,
                error => error.into(),
            })?;
        let credential = Credential {
            bytes: Zeroizing::new(account.broker_secret().to_vec()),
            account: Some(account.id),
        };
        credential.token()?;
        Ok(credential)
    }

    fn guard(
        &self,
        stored: &Stored,
        actor: Actor,
        credential: Option<&Credential>,
    ) -> client::Guard {
        let service = self.clone();
        let app = stored.id.clone();
        let revision = stored.revision;
        let expected = credential
            .and_then(|credential| Some((credential.account.clone()?, digest(&credential.bytes))));
        Arc::new(move || {
            actor.can_use(&service.accounts, &app)
                && service.registry.is_current(&app, revision)
                && expected.as_ref().is_none_or(|(id, hash)| {
                    service
                        .resolve_credential(&app, actor.account_caller())
                        .is_ok_and(|credential| {
                            credential.account.as_ref() == Some(id)
                                && digest(&credential.bytes) == *hash
                        })
                })
        })
    }
}

#[derive(Clone)]
enum Actor {
    Editor(Principal),
    User(Principal),
    Agent(AuthorizedAgent, String, Option<bool>),
}

impl Actor {
    fn account_caller(&self) -> Caller<'_> {
        match self {
            Self::Editor(actor) | Self::User(actor) => Caller::User(actor),
            Self::Agent(actor, ..) => Caller::Agent(actor),
        }
    }

    fn can_use(&self, accounts: &Accounts, app: &str) -> bool {
        match self {
            Self::Editor(actor) => accounts.can_edit(app, actor).unwrap_or(false),
            Self::User(actor) => accounts.can_use(app, actor).unwrap_or(false),
            Self::Agent(actor, tool, read_only) => accounts
                .check_agent_tool(actor, app, tool, *read_only)
                .is_ok(),
        }
    }
}

struct Credential {
    bytes: Zeroizing<Vec<u8>>,
    account: Option<String>,
}

impl Credential {
    fn token(&self) -> Result<&str> {
        let (expiry, value) = self.bytes.split_at_checked(8).ok_or(RemoteError::Connect)?;
        let expiry = u64::from_be_bytes(expiry.try_into().map_err(|_| RemoteError::Connect)?);
        if expiry <= oauth::now() {
            return Err(RemoteError::Connect);
        }
        let value = std::str::from_utf8(value).map_err(|_| RemoteError::Connect)?;
        if value.is_empty() || value.len() > 8192 || HeaderValue::from_str(value).is_err() {
            return Err(RemoteError::Connect);
        }
        Ok(value)
    }
}

fn oauth_slot(id: &str) -> Slot<'_> {
    Slot {
        name: "remote-oauth",
        provider: id,
        scope: SlotScope::Personal,
        many: false,
    }
}

fn public_url(raw: &str) -> Result<Url> {
    if raw.len() > MAX_URL {
        return Err(RemoteError::Destination);
    }
    let url = Url::parse(raw).map_err(|_| RemoteError::Destination)?;
    check_destination(&url, &url)?;
    Ok(url)
}
