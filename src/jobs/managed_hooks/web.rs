use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{OriginalUri, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::{
    access::{Caller, Principal, SlotScope},
    apps::{
        StoreError,
        runtime::{
            AppRuntime, HookAction, InvocationError, managed_definition, managed_slot,
            validate_schema,
        },
    },
    runner::{Manifest, SigningSecret},
    service::api::{ApiError, Reply},
    service::{Host, HostState},
};

use super::{HookData, HookStatus, ManagedHook};
use crate::jobs::{JobError, JobStore, now_millis, random_id};

const BODY_LIMIT: usize = 1024 * 1024;
const SETTINGS_LIMIT: usize = 40 * 1024;
static DELIVERIES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/apps/{app}/managed-webhooks", get(list).post(create))
        .route(
            "/api/apps/{app}/managed-webhooks/{id}",
            get(read).delete(remove),
        )
        .route("/api/apps/{app}/managed-webhooks/{id}/retry", post(retry))
        .route(
            "/api/apps/{app}/managed-webhooks/{id}/setup",
            get(setup).post(confirm_setup),
        )
        .route("/api/webhooks/{app}/{id}", any(deliver))
}

fn services(host: &Host) -> Reply<(&JobStore, &AppRuntime)> {
    Ok((host.jobs()?, host.runtime()?))
}

fn scope(host: &Host, app: &str, actor: &Principal) -> Reply<bool> {
    if !host.accounts.can_use(app, actor)? {
        return Err(ApiError::not_found());
    }
    Ok(host.accounts.can_edit(app, actor)?)
}

fn owned(host: &Host, app: &str, id: &str, actor: &Principal) -> Reply<ManagedHook> {
    let shared = scope(host, app, actor)?;
    let (jobs, _) = services(host)?;
    let hook = jobs.managed_hook(app, id).map_err(api_error)?;
    if hook.subject != actor.subject() && !(shared && hook.subject.is_empty()) {
        return Err(ApiError::not_found());
    }
    Ok(hook)
}

async fn list(
    State(host): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
) -> Reply<Json<Vec<ManagedHook>>> {
    let shared = scope(&host, &app, &actor)?;
    let (jobs, runtime) = services(&host)?;
    let rows = jobs
        .managed_hooks(&app, actor.subject(), shared, None)
        .map_err(api_error)?;
    Ok(Json(
        rows.into_iter()
            .map(|hook| {
                if matches!(
                    hook.status,
                    HookStatus::Active | HookStatus::SetupRequired | HookStatus::Pending
                ) {
                    runtime
                        .reconcile_hook_version(jobs, hook.clone())
                        .unwrap_or(hook)
                } else {
                    hook
                }
            })
            .collect(),
    ))
}

async fn read(
    State(host): State<HostState>,
    actor: Principal,
    Path((app, id)): Path<(String, String)>,
) -> Reply<Json<ManagedHook>> {
    Ok(Json(owned(&host, &app, &id, &actor)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    config: Value,
    #[serde(default)]
    key: String,
}

async fn create(
    State(host): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
    Json(input): Json<Create>,
) -> Reply<(StatusCode, Json<ManagedHook>)> {
    let _change = host.lock_app_lifecycle(&app).await;
    let hook = configure(&host, &actor, &app, input)?;
    let hook = if hook.status == HookStatus::Pending {
        lifecycle(&host, hook, false).await?
    } else {
        hook
    };
    Ok((StatusCode::CREATED, Json(hook)))
}

fn current(runtime: &AppRuntime, app: &str) -> Reply<(String, Manifest)> {
    let (version, manifest) = runtime.active_manifest(app)?;
    Ok((
        version,
        serde_json::from_value(manifest).map_err(StoreError::from)?,
    ))
}

fn configure(host: &Host, actor: &Principal, app: &str, input: Create) -> Reply<ManagedHook> {
    let shared = scope(host, app, actor)?;
    let (jobs, runtime) = services(host)?;
    let (version, manifest) = current(runtime, app)?;
    let definition = managed_definition(&manifest, &input.name)?;
    let slot = managed_slot(&manifest, &definition.account)?;
    let (subject, caller) = match slot.scope {
        SlotScope::Personal => (actor.subject(), Caller::User(actor)),
        SlotScope::App if shared && input.key.is_empty() => ("", Caller::Background),
        SlotScope::App => return Err(ApiError::not_found()),
    };
    validate_schema(&definition.config, &input.config)?;
    let id = random_id::<16>().map_err(api_error)?;
    let secret = if definition
        .setup
        .as_ref()
        .is_some_and(|setup| setup.signing_secret == SigningSecret::Provider)
    {
        String::new()
    } else {
        random_id::<32>().map_err(api_error)?
    };
    let sealed = seal(
        host,
        &id,
        &HookData {
            config: input.config.clone(),
            state: Value::Null,
            secret,
        },
    )?;
    let origin = callback_origin(host)?;
    let configured = host
        .apps
        .pin_versions([(app.to_owned(), version.clone())], || {
            host.accounts.with_workflow_links(
                app,
                Some(actor),
                caller,
                std::slice::from_ref(&slot),
                None,
                |bindings, _| {
                    let account = bindings
                        .get(slot.name)
                        .cloned()
                        .ok_or_else(missing_account)?;
                    let hook = ManagedHook {
                        callback: format!("{origin}/api/webhooks/{app}/{id}"),
                        id,
                        app: app.into(),
                        version,
                        name: input.name,
                        slot: slot.name.into(),
                        subject: subject.into(),
                        account,
                        key: input.key,
                        sealed,
                        created_at: now_millis(),
                        status: if definition.setup.is_some() {
                            HookStatus::SetupRequired
                        } else {
                            HookStatus::Pending
                        },
                    };
                    jobs.add_managed_hook(&hook).map_err(api_error)
                },
            )
        })???;
    if input.config != unseal(host, &configured)?.config {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Remove the previous subscription before changing its configuration.",
        ));
    }
    Ok(configured)
}

async fn retry(
    State(host): State<HostState>,
    actor: Principal,
    Path((app, id)): Path<(String, String)>,
) -> Reply<Json<ManagedHook>> {
    let _change = host.lock_app_lifecycle(&app).await;
    let hook = owned(&host, &app, &id, &actor)?;
    let removing = match hook.status {
        HookStatus::RegisterFailed | HookStatus::Pending => false,
        HookStatus::RemoveFailed => true,
        _ => return Err(conflict()),
    };
    Ok(Json(lifecycle(&host, hook, removing).await?))
}

async fn lifecycle(host: &Host, hook: ManagedHook, removing: bool) -> Reply<ManagedHook> {
    let (jobs, runtime) = services(host)?;
    let hook = if removing {
        hook
    } else {
        runtime.reconcile_hook_version(jobs, hook)?
    };
    let mut data = unseal(host, &hook)?;
    let (phase, action, success, failure) = if removing {
        (
            HookStatus::Removing,
            HookAction::Unregister,
            HookStatus::Stopped,
            HookStatus::RemoveFailed,
        )
    } else {
        (
            HookStatus::Registering,
            HookAction::Register,
            HookStatus::Active,
            HookStatus::RegisterFailed,
        )
    };
    let hook = jobs
        .managed_transition(&hook, phase, None)
        .map_err(api_error)?;
    let sealed = match runtime
        .invoke_managed_hook(jobs.clone(), hook.clone(), action, envelope(&hook, &data))
        .await
    {
        Ok(_) if removing => Some(Vec::new()),
        Ok(state) => {
            data.state = state;
            seal(host, &hook.id, &data).ok()
        }
        Err(_) => None,
    };
    let status = if sealed.is_some() { success } else { failure };
    jobs.managed_transition(&hook, status, sealed.as_deref())
        .map_err(api_error)
}

async fn remove(
    State(host): State<HostState>,
    actor: Principal,
    Path((app, id)): Path<(String, String)>,
) -> Reply<Json<ManagedHook>> {
    let _change = host.lock_app_lifecycle(&app).await;
    let hook = owned(&host, &app, &id, &actor)?;
    Ok(Json(disable(&host, hook).await?))
}

async fn disable(host: &Host, hook: ManagedHook) -> Reply<ManagedHook> {
    let (jobs, runtime) = services(host)?;
    let manifest = runtime.managed_hook_manifest(&hook.app, &hook.version)?;
    let definition = managed_definition(&manifest, &hook.name)?;
    match hook.status {
        HookStatus::Stopped | HookStatus::RemovalRequired => Ok(hook),
        HookStatus::Removing => Err(conflict()),
        HookStatus::Registering => jobs
            .managed_transition(&hook, HookStatus::RemoveFailed, None)
            .map_err(api_error),
        _ if definition.setup.is_some() => jobs
            .managed_transition(&hook, HookStatus::RemovalRequired, None)
            .map_err(api_error),
        HookStatus::Pending => jobs
            .managed_transition(&hook, HookStatus::Stopped, Some(&[]))
            .map_err(api_error),
        _ => lifecycle(host, hook, true).await,
    }
}

async fn setup(
    State(host): State<HostState>,
    actor: Principal,
    Path((app, id)): Path<(String, String)>,
) -> Reply<Json<Value>> {
    let hook = owned(&host, &app, &id, &actor)?;
    let (_, runtime) = services(&host)?;
    let manifest = runtime.managed_hook_manifest(&app, &hook.version)?;
    let definition = managed_definition(&manifest, &hook.name)?;
    if hook.status == HookStatus::RemovalRequired && definition.setup.is_none() {
        return Ok(Json(json!({
            "status":hook.status,"callback":hook.callback,
            "setup":{"instructions":"Remove this callback from the provider, then confirm removal."},
            "state_schema":definition.state,"secret":null,
        })));
    }
    let setup = definition.setup.as_ref().ok_or_else(ApiError::not_found)?;
    let data = unseal(&host, &hook)?;
    let secret = (hook.status == HookStatus::SetupRequired
        && setup.signing_secret == SigningSecret::Runtap)
        .then_some(data.secret);
    Ok(Json(json!({
        "status":hook.status,"callback":hook.callback,"setup":setup,"state_schema":definition.state,
        "secret":secret,
    })))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Confirm {
    Finish {
        confirmed: bool,
        secret: Option<String>,
        state: Value,
    },
    Removed {
        confirmed: bool,
    },
}

async fn confirm_setup(
    State(host): State<HostState>,
    actor: Principal,
    Path((app, id)): Path<(String, String)>,
    Json(confirmation): Json<Confirm>,
) -> Reply<Json<ManagedHook>> {
    let _change = host.lock_app_lifecycle(&app).await;
    let hook = owned(&host, &app, &id, &actor)?;
    let (jobs, runtime) = services(&host)?;
    let result = match confirmation {
        Confirm::Finish {
            confirmed: true,
            secret,
            state,
        } if hook.status == HookStatus::SetupRequired => {
            let hook = runtime.reconcile_hook_version(jobs, hook)?;
            let manifest = runtime.managed_hook_manifest(&app, &hook.version)?;
            let definition = managed_definition(&manifest, &hook.name)?;
            let slot = managed_slot(&manifest, &hook.slot)?;
            let caller = if hook.subject.is_empty() {
                Caller::Background
            } else {
                Caller::User(&actor)
            };
            host.accounts
                .workflow_approval_key(&app, caller, &slot, &hook.account)?;
            let setup = definition.setup.as_ref().ok_or_else(conflict)?;
            validate_schema(&definition.state, &state)?;
            let mut data = unseal(&host, &hook)?;
            data.state = state;
            match (setup.signing_secret, secret) {
                (SigningSecret::Runtap, None) => {}
                (SigningSecret::Provider, Some(secret)) if (1..=4096).contains(&secret.len()) => {
                    data.secret = secret
                }
                _ => {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Enter the provider signing secret for this webhook.",
                    ));
                }
            }
            jobs.managed_transition(
                &hook,
                HookStatus::Active,
                Some(&seal(&host, &hook.id, &data)?),
            )
        }
        Confirm::Removed { confirmed: true } if hook.status == HookStatus::RemovalRequired => {
            jobs.managed_transition(&hook, HookStatus::Stopped, Some(&[]))
        }
        _ => return Err(conflict()),
    };
    Ok(Json(result.map_err(api_error)?))
}

async fn deliver(
    State(host): State<HostState>,
    Path((app, id)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Response {
    let Ok(Ok(_slot)) =
        tokio::time::timeout(std::time::Duration::from_millis(200), DELIVERIES.acquire()).await
    else {
        let mut reply = unavailable().into_response();
        reply
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
        return reply;
    };
    let (parts, input) = request.into_parts();
    let body = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        to_bytes(input, BODY_LIMIT),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    match deliver_inner(
        &host,
        &app,
        &id,
        uri.query(),
        parts.method,
        parts.headers,
        body,
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => error.into_response(),
    }
}

async fn deliver_inner(
    host: &Host,
    app: &str,
    id: &str,
    query: Option<&str>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Reply<Response> {
    if !matches!(
        method,
        Method::GET | Method::POST | Method::PUT | Method::PATCH | Method::DELETE | Method::HEAD
    ) {
        return Err(ApiError(
            StatusCode::METHOD_NOT_ALLOWED,
            "This callback does not accept that HTTP method.",
        ));
    }
    let (jobs, runtime) = services(host)?;
    let hook = jobs.managed_hook(app, id).map_err(api_error)?;
    if hook.status != HookStatus::Active {
        return Err(gone());
    }
    let hook = runtime
        .reconcile_hook_version(jobs, hook)
        .map_err(|_| gone())?;
    let data = unseal(host, &hook).map_err(|_| unavailable())?;
    let mut url = Url::parse(&hook.callback).map_err(|_| ApiError::internal())?;
    url.set_query(query);
    let headers = headers
        .iter()
        .filter_map(|(name, value)| {
            (!matches!(
                name.as_str(),
                "cookie" | "authorization" | "proxy-authorization" | "set-cookie"
            ) && !name.as_str().starts_with("x-forwarded-"))
            .then(|| value.to_str().ok().map(|value| (name.as_str(), value)))
            .flatten()
        })
        .collect::<Vec<_>>();
    if headers.len() > 128
        || headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum::<usize>()
            > 16 * 1024
        || query.is_some_and(|query| query.len() > 4096)
    {
        return Err(ApiError(
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
            "Webhook metadata exceeds its size limit.",
        ));
    }
    let request = json!({"method":method.as_str(), "url":url.as_str(), "headers":headers, "body":STANDARD.encode(body)});
    let response = runtime
        .invoke_managed_hook(
            jobs.clone(),
            hook.clone(),
            HookAction::Handle(request),
            envelope(&hook, &data),
        )
        .await
        .map_err(|error| match error {
            InvocationError::Forbidden
            | InvocationError::Account(_)
            | InvocationError::Store(StoreError::StaleVersion) => gone(),
            _ => unavailable(),
        })?;
    let status = response["status"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .filter(|status| (200..600).contains(&status.as_u16()))
        .ok_or_else(unavailable)?;
    let body = response["body"]
        .as_str()
        .and_then(|body| STANDARD.decode(body).ok())
        .ok_or_else(unavailable)?;
    let mut reply = (status, body).into_response();
    if let Some(media_type) = response["mediaType"]
        .as_str()
        .filter(|value| {
            matches!(
                value.split(';').next().unwrap_or_default(),
                "application/json" | "text/plain"
            )
        })
        .and_then(|value| HeaderValue::from_str(value).ok())
    {
        reply.headers_mut().insert(header::CONTENT_TYPE, media_type);
    }
    Ok(reply)
}

pub(crate) async fn after_link(host: HostState, actor: Principal, app: String, slot: String) {
    let _change = host.lock_app_lifecycle(&app).await;
    let Ok((_, runtime)) = services(&host) else {
        return;
    };
    let Ok((_, manifest)) = current(runtime, &app) else {
        return;
    };
    let empty = json!({});
    for (name, definition) in manifest.webhooks {
        if definition.account != slot || validate_schema(&definition.config, &empty).is_err() {
            continue;
        }
        let configured = configure(
            &host,
            &actor,
            &app,
            Create {
                name,
                config: empty.clone(),
                key: String::new(),
            },
        );
        if let Ok(hook) = configured
            && hook.status == HookStatus::Pending
        {
            let _ = lifecycle(&host, hook, false).await;
        }
    }
}

pub(crate) async fn after_activation(host: HostState, actor: Principal, app: String) {
    let change = host.lock_app_lifecycle(&app).await;
    let Ok((jobs, runtime)) = services(&host) else {
        return;
    };
    if !scope(&host, &app, &actor).unwrap_or(false) {
        return;
    }
    if let Ok(rows) = jobs.managed_for_lifecycle(Some(&app), None) {
        for hook in rows {
            if matches!(
                hook.status,
                HookStatus::Active | HookStatus::SetupRequired | HookStatus::Pending
            ) && matches!(
                runtime.reconcile_hook_version(jobs, hook.clone()),
                Err(InvocationError::Store(StoreError::StaleVersion) | InvocationError::Forbidden)
            ) {
                let _ = disable(&host, hook).await;
            }
        }
    }
    drop(change);
    let Ok((_, manifest)) = current(runtime, &app) else {
        return;
    };
    let slots = manifest
        .webhooks
        .values()
        .map(|hook| hook.account.clone())
        .collect::<std::collections::BTreeSet<_>>();
    for slot in slots {
        after_link(host.clone(), actor.clone(), app.clone(), slot).await;
    }
}

pub(crate) async fn before_app_retirement(host: &Host, app: &str) -> Reply<i64> {
    let jobs = host.jobs()?;
    if host.runtime.is_some() {
        let rows = jobs
            .managed_for_lifecycle(Some(app), None)
            .map_err(api_error)?;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            for hook in rows {
                let _ = disable(host, hook).await;
            }
        })
        .await;
    }
    jobs.count_managed_hooks(app).map_err(api_error)
}

pub(crate) async fn change_links<T, E>(
    host: &Host,
    actor: &Principal,
    app: &str,
    slots: &[&str],
    save: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let Ok(shared) = scope(host, app, actor) else {
        return save.await;
    };
    let Ok((jobs, runtime)) = services(host) else {
        return save.await;
    };
    let mut rows = Vec::new();
    for slot in slots {
        let Ok(current) = jobs.managed_hooks(app, actor.subject(), shared, Some(slot)) else {
            return save.await;
        };
        rows.extend(current);
    }
    let mut manual = Vec::new();
    for hook in rows {
        let configured = runtime
            .managed_hook_manifest(app, &hook.version)
            .is_ok_and(|manifest| {
                manifest
                    .webhooks
                    .get(&hook.name)
                    .is_some_and(|definition| definition.setup.is_some())
            });
        if configured {
            manual.push(hook);
        } else {
            disable_for_disconnect(host, jobs, hook).await;
        }
    }
    let result = save.await?;
    for hook in manual {
        disable_for_disconnect(host, jobs, hook).await;
    }
    Ok(result)
}

pub(crate) async fn before_account_revoke(host: &Host, account: &str) -> Reply<()> {
    let Some(jobs) = host.jobs.as_ref() else {
        return Ok(());
    };
    let rows = jobs
        .managed_for_lifecycle(None, Some(account))
        .map_err(api_error)?;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        for hook in rows {
            disable_for_disconnect(host, jobs, hook).await;
        }
    })
    .await;
    jobs.disable_managed_account(account).map_err(api_error)
}

async fn disable_for_disconnect(host: &Host, jobs: &JobStore, hook: ManagedHook) {
    let _ = disable(host, hook.clone()).await;
    if let Ok(latest) = jobs.managed_hook(&hook.app, &hook.id)
        && latest.account == hook.account
        && !matches!(
            latest.status,
            HookStatus::Stopped | HookStatus::RemovalRequired
        )
    {
        let _ = jobs.managed_transition(&latest, HookStatus::RemovalRequired, None);
    }
}
fn seal(host: &Host, id: &str, data: &HookData) -> Reply<Vec<u8>> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(data).map_err(StoreError::from)?);
    if bytes.len() > SETTINGS_LIMIT {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Webhook configuration and state exceed 40 KiB.",
        ));
    }
    Ok(host.accounts.seal_webhook(id, &bytes)?)
}

fn unseal(host: &Host, hook: &ManagedHook) -> Reply<HookData> {
    let bytes = host.accounts.open_webhook(&hook.id, &hook.sealed)?;
    Ok(serde_json::from_slice(&bytes).map_err(StoreError::from)?)
}

fn envelope(hook: &ManagedHook, data: &HookData) -> Value {
    json!({"config":data.config,"state":data.state,"secret":data.secret,"subscriptionId":hook.id,"callbackUrl":hook.callback})
}

fn callback_origin(host: &Host) -> Reply<String> {
    if host.is_hosted() {
        return Ok(host.origin().into());
    }
    let Ok(origin) = std::env::var("RUNTAP_WEBHOOK_ORIGIN") else {
        return Ok(host.origin().into());
    };
    if Url::parse(&origin)
        .is_ok_and(|url| url.scheme() == "https" && url.origin().ascii_serialization() == origin)
    {
        Ok(origin)
    } else {
        Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Set RUNTAP_WEBHOOK_ORIGIN to an HTTPS origin without a path.",
        ))
    }
}

fn missing_account() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "Link the webhook's account slot before configuring it.",
    )
}

fn conflict() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "The webhook no longer has the expected state. Refresh and retry.",
    )
}

fn gone() -> ApiError {
    ApiError(
        StatusCode::GONE,
        "This webhook is inactive or its account is unavailable.",
    )
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "The webhook could not process this delivery.",
    )
}

fn api_error(error: JobError) -> ApiError {
    match error {
        JobError::NotFound => ApiError::not_found(),
        JobError::Conflict => conflict(),
        JobError::ScheduleConflict(message) => ApiError(StatusCode::CONFLICT, message),
        JobError::Invalid(_) => ApiError(StatusCode::BAD_REQUEST, "Invalid webhook configuration."),
        _ => ApiError::internal(),
    }
}
