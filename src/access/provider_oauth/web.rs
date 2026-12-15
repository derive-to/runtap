use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Html,
    routing::{get, patch},
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    service::HostState,
    service::api::{ApiError, Reply},
};

use crate::access::{
    AccountError,
    accounts::bot::registration,
    accounts::provider_clients::{ClientAccess, ClientSummary, CreateClient, EditClient},
};

use super::{
    Error, Principal, custom,
    server::{GrantKind, ServerDeclaration, resource},
};

pub(in crate::access) fn routes() -> Router<HostState> {
    Router::new()
        .route(custom::CALLBACK, get(callback).post(complete_custom))
        .route("/api/provider-oauth/clients", get(clients).post(register))
        .route(
            "/api/provider-oauth/clients/{id}",
            patch(edit).delete(remove),
        )
        .route(
            "/api/apps/{app}/accounts/{slot}/authorize",
            get(options).post(start_custom),
        )
}

async fn clients(State(state): State<HostState>, actor: Principal) -> Reply<Json<Value>> {
    let clients: Vec<_> = state
        .accounts
        .provider_clients(&actor, None)?
        .into_iter()
        .map(|client| {
            if !client.can_manage {
                return json!({"id":client.id,"label":client.label,"can_manage":false});
            }
            let callback = client.server.callback(state.origin());
            let key = registration(&client.client_id);
            let mut client = json!(client);
            client["redirect_uri"] = json!(callback);
            client["registration"] = json!(key);
            client
        })
        .collect();
    Ok(Json(json!({ "clients": clients })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    server: ServerDeclaration,
    client: CreateClient,
    reviewed_callback: Option<String>,
    registration: Option<String>,
}

fn normalize_access(access: &mut [ClientAccess]) -> Reply<()> {
    for entry in access {
        entry.resource = resource(&entry.resource)?;
        if let Some(origin) = &entry.profile_origin {
            entry.profile_origin = Some(resource(origin)?);
        }
    }
    Ok(())
}

async fn register(
    State(state): State<HostState>,
    actor: Principal,
    Json(mut input): Json<Registration>,
) -> Reply<(StatusCode, Json<ClientSummary>)> {
    if actor.browser_session.is_none() {
        return Err(AccountError::Forbidden.into());
    }
    if input
        .registration
        .is_some_and(|key| key != registration(&input.client.client_id))
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Use the OAuth app that issued these permissions. To use a different app, switch connections.",
        ));
    }
    normalize_access(&mut input.client.access)?;
    let server = state
        .accounts
        .provider_oauth
        .discover(
            &state.public_http,
            &input.server,
            GrantKind::AuthorizationCode,
            state.origin(),
        )
        .await?
        .server;
    if input
        .reviewed_callback
        .is_some_and(|url| url != server.callback(state.origin()))
    {
        return Err(Error::EndpointsChanged.into());
    }
    let client = state
        .accounts
        .register_provider_client(&actor, server, input.client, false)?;
    Ok((StatusCode::CREATED, Json(client)))
}

async fn edit(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(mut input): Json<EditClient>,
) -> Reply<Json<ClientSummary>> {
    if let Some(access) = &mut input.access {
        normalize_access(access)?;
    }
    let client = state
        .accounts
        .edit_provider_client(&actor, &id, input)
        .map_err(Error::from)?;
    Ok(Json(client))
}

async fn remove(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<StatusCode> {
    state.accounts.remove_provider_client(&actor, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Purposes {
    include: Option<String>,
}

async fn options(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, slot)): Path<(String, String)>,
    Query(query): Query<Purposes>,
) -> Reply<Json<custom::Options>> {
    let include = query
        .include
        .as_deref()
        .into_iter()
        .flat_map(|names| names.split(','));
    Ok(Json(
        custom::options(&state, &actor, &app, &slot, include).await?,
    ))
}

async fn start_custom(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, slot)): Path<(String, String)>,
    Json(input): Json<custom::Connect>,
) -> Reply<Json<Value>> {
    let started = state
        .accounts
        .provider_oauth
        .begin_custom(&state, &actor, app, slot, input)
        .await?;
    Ok(Json(match started {
        custom::Started::Authorization(url) => json!({"authorization_url": url.as_str()}),
        custom::Started::Connected(account) => json!({"account": account}),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizationResponse {
    state: String,
    code: Option<String>,
    iss: Option<String>,
}

async fn complete_custom(
    State(state): State<HostState>,
    actor: Principal,
    Path(authority): Path<String>,
    Json(response): Json<AuthorizationResponse>,
) -> Reply<Json<custom::Connected>> {
    let connected = state
        .accounts
        .provider_oauth
        .complete_custom(
            &state,
            &actor,
            &authority,
            &response.state,
            response.code.map(Zeroizing::new),
            response.iss.as_deref(),
        )
        .await?;
    Ok(Json(connected))
}

async fn callback() -> Html<&'static str> {
    Html(crate::service::web::PROVIDER_CALLBACK)
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Unconfigured => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "This provider has not been configured for this workspace.",
            ),
            Error::EndpointsChanged => Self(
                StatusCode::CONFLICT,
                "The provider setup changed. Reopen the integration and review the current endpoints before connecting.",
            ),
            Error::ConfigurationChanged => Self(
                StatusCode::CONFLICT,
                "The connection changed while you were signing in. Reopen the integration to review your account and try again.",
            ),
            Error::Version => Self(
                StatusCode::CONFLICT,
                "The app version changed. Reopen it and review the current permissions.",
            ),
            Error::State => Self(
                StatusCode::BAD_REQUEST,
                "Start a new connection from Connections → Integrations and finish it in the same browser session.",
            ),
            Error::UnexpectedPermissions => Self(
                StatusCode::BAD_REQUEST,
                "The provider returned additional permissions. No account was saved. Ask your administrator to check the integration’s requested permissions.",
            ),
            Error::UnexpectedBotPermissions => Self(
                StatusCode::BAD_REQUEST,
                "The provider returned additional permissions. Your connections haven’t changed. Choose the saved connection and include its existing permissions, or use a dedicated OAuth app.",
            ),
            Error::Rejected => Self(
                StatusCode::BAD_REQUEST,
                "The provider did not grant the requested account access.",
            ),
            Error::Unavailable => Self(
                StatusCode::BAD_GATEWAY,
                "The provider is unavailable. Try again from Connections → Integrations.",
            ),
            Error::Busy => Self(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many connections are in progress. Try again in a moment.",
            ),
            Error::Identity => Self(
                StatusCode::CONFLICT,
                "This app can’t verify that a new sign-in matches this account. Connect a new account.",
            ),
            Error::Account(AccountError::IdentityMismatch) => Self(
                StatusCode::CONFLICT,
                "Authorize the same provider account or connect a new account.",
            ),
            Error::Account(AccountError::IncompleteGrant) => Self(
                StatusCode::CONFLICT,
                "This setup doesn’t cover all services using this account. Choose a setup that covers them or connect a separate account.",
            ),
            Error::Account(AccountError::MissingRenewal) => Self(
                StatusCode::CONFLICT,
                "This sign-in would stop automatic renewal. We kept your existing connection. Choose a setup with offline access or connect a separate account.",
            ),
            Error::Account(AccountError::PolicyChanged) => Self(
                StatusCode::CONFLICT,
                "The connection changed. Reopen the integration and try again.",
            ),
            Error::Account(error) => error.into(),
        }
    }
}
