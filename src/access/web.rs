use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::Deserialize;
use std::collections::BTreeMap;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    runner::{AccountSlot, valid_path_prefix, valid_path_token},
    service::HostState,
    service::api::{ApiError, Reply},
};

use super::{
    Account, AccountError, AppRole, Principal, Slot, SlotScope,
    accounts::{LinkChange, bot::BotEdit},
    auth_placement::{AccountField, AccountSecret, AuthPlacement},
};

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .merge(super::provider_oauth::web::routes())
        .route("/api/accounts", get(list).post(add))
        .route("/api/accounts/{id}", put(update).delete(remove))
        .route("/api/apps/{id}/accounts", put(edit_bot))
        .route(
            "/api/accounts/{id}/impact",
            get(super::accounts::impact::read),
        )
        .route(
            "/api/apps/{id}/accounts/{slot}",
            get(linked).put(link).post(connect),
        )
        .route(
            "/api/apps/{id}/accounts/{slot}/health/{account}",
            get(account_health).post(check_account),
        )
        .route(
            "/api/apps/{id}/members/{member}",
            get(member_access).put(share),
        )
}

#[derive(Deserialize)]
struct AccountsQuery {
    origin: Option<String>,
}

async fn list(
    State(state): State<HostState>,
    actor: Principal,
    Query(filter): Query<AccountsQuery>,
) -> Reply<Json<Vec<Account>>> {
    Ok(Json(
        state
            .accounts
            .list_for_origin(&actor, filter.origin.as_deref())?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    origin: String,
    label: String,
    token: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    path_prefix: Option<String>,
}

async fn add(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Add>,
) -> Reply<(StatusCode, Json<Account>)> {
    let url = Url::parse(&input.origin).map_err(|_| bad_origin())?;
    if url.scheme() != "https" || url.origin().ascii_serialization() != input.origin {
        return Err(bad_origin());
    }
    let path_token = input.path_prefix.is_some();
    let provider = match input.path_prefix {
        Some(prefix) if valid_path_prefix(&prefix) => format!("{}#path:{prefix}", input.origin),
        Some(_) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Enter a valid path token prefix.",
            ));
        }
        None => input.origin,
    };
    let secret = encode_secret(input.token, input.fields, None, path_token, None)?;
    let account = state
        .accounts
        .create_account(&actor, &provider, &input.label, &secret)?;
    Ok((StatusCode::CREATED, Json(account)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    label: Option<String>,
    token: Option<String>,
    fields: Option<BTreeMap<String, String>>,
}

async fn update(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Update>,
) -> Reply<StatusCode> {
    match (input.label, input.token, input.fields) {
        (Some(label), None, None) => state.accounts.rename(&actor, &id, &label)?,
        (None, Some(token), None) => {
            let secret = encode_secret(Some(token), None, None, false, None)?;
            state.accounts.reconnect(&actor, &id, &secret)?;
        }
        (None, None, Some(fields)) => {
            let secret = encode_secret(None, Some(fields), None, false, None)?;
            state.accounts.reconnect(&actor, &id, &secret)?;
        }
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Change one account field at a time.",
            ));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Removal {
    unlinked: bool,
}

async fn remove(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Query(review): Query<Removal>,
) -> Reply<StatusCode> {
    if !state
        .accounts
        .list(&actor)?
        .iter()
        .any(|account| account.id == id)
    {
        return Err(ApiError::not_found());
    }
    if review.unlinked {
        if let Some(jobs) = &state.jobs
            && !jobs
                .managed_for_lifecycle(None, Some(&id))
                .map_err(|_| ApiError::internal())?
                .is_empty()
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "A webhook still uses this account. Review it in Connections.",
            ));
        }
        if !state.accounts.remove_owned(&actor, &id, true)? {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "This account is linked again. Review it in Connections.",
            ));
        }
    } else {
        crate::jobs::managed_hooks::web::before_account_revoke(&state, &id).await?;
        state.accounts.revoke(&actor, &id)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connect {
    label: String,
    token: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    version: String,
}

async fn connect(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, slot)): Path<(String, String)>,
    Json(input): Json<Connect>,
) -> Reply<(StatusCode, Json<Account>)> {
    let _change = state.lock_app_lifecycle(&id).await;
    let (version, declaration) = account_slot(&state, &actor, &id, &slot)?;
    if version != input.version {
        return Err(crate::apps::StoreError::StaleVersion.into());
    }
    if declaration.oauth.is_some() || declaration.provider() != declaration.origin {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Open account setup to choose a sign-in method.",
        ));
    }
    let path_field = match &declaration.placement {
        Some(AuthPlacement::Path { field, .. }) => Some(field.as_str()),
        _ => None,
    };
    let secret = encode_secret(
        input.token,
        input.fields,
        declaration.fields.as_ref(),
        false,
        path_field,
    )?;
    let target = slot_for(&slot, &declaration);
    let account = state.apps.pin_versions([(id.clone(), version)], || {
        state
            .accounts
            .connect_token(&id, &actor, &target, &input.label, &secret)
            .map_err(link_error)
    })??;
    tokio::spawn(crate::jobs::managed_hooks::web::after_link(
        state, actor, id, slot,
    ));
    Ok((StatusCode::CREATED, Json(account)))
}

fn link_error(error: super::AccountError) -> ApiError {
    match error {
        super::AccountError::StaleApproval => ApiError(
            StatusCode::CONFLICT,
            "The linked account changed. Refresh the account list and review your selection.",
        ),
        other => other.into(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    version: Option<String>,
    #[serde(flatten)]
    change: LinkChange,
    expected_link: Option<String>,
}

async fn link(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, slot)): Path<(String, String)>,
    Json(input): Json<Link>,
) -> Reply<StatusCode> {
    let _change = state.lock_app_lifecycle(&id).await;
    let (version, declaration) = account_slot(&state, &actor, &id, &slot)?;
    if input
        .version
        .as_deref()
        .is_some_and(|expected| version != expected)
    {
        return Err(crate::apps::StoreError::StaleVersion.into());
    }
    let target = slot_for(&slot, &declaration);
    let expected = input.expected_link.as_deref();
    let save = || {
        state
            .apps
            .pin_versions([(id.clone(), version.clone())], || {
                state
                    .accounts
                    .change_link(&id, &actor, &target, &input.change, expected)
                    .map_err(link_error)
            })?
    };
    if target.many || matches!(input.change, LinkChange::Add(_)) {
        return save().map(|()| StatusCode::NO_CONTENT);
    }
    let current = state.accounts.linked_accounts(&id, &actor, &target)?;
    let linked = current
        .iter()
        .find(|link| !link.alternative)
        .map(|link| link.id.as_str());
    if expected.is_some_and(|expected| linked.unwrap_or_default() != expected) {
        return Err(link_error(super::AccountError::StaleApproval));
    }
    let next = match &input.change {
        LinkChange::Account(id) => id.as_deref(),
        LinkChange::Default(id)
            if target.scope == SlotScope::Personal && current.iter().any(|link| link.id == *id) =>
        {
            Some(id.as_str())
        }
        LinkChange::Unlink(id)
            if target.scope == SlotScope::Personal && linked == Some(id.as_str()) =>
        {
            None
        }
        _ => return save().map(|()| StatusCode::NO_CONTENT),
    };
    let changing = linked != next;
    let eligible = next.is_none_or(|id| {
        state
            .accounts
            .list_for_origin(&actor, target.oauth_origin)
            .is_ok_and(|accounts| {
                accounts.iter().any(|account| {
                    account.id == id
                        && (account.provider == target.provider
                            || account.grants.iter().any(|grant| grant == target.provider))
                })
            })
    });
    if changing && eligible && declaration.shared_bot() {
        let removed = linked
            .map(|id| (slot.as_str(), id.to_owned()))
            .into_iter()
            .collect();
        let added = next.map(|_| slot.as_str()).into_iter().collect();
        return change_bot(&state, &actor, &id, removed, added, async { save() })
            .await
            .map(|()| StatusCode::NO_CONTENT);
    }
    let saved = if changing && eligible {
        crate::jobs::managed_hooks::web::change_links(&state, &actor, &id, &[&slot], async {
            save()
        })
        .await
    } else {
        save()
    };
    if saved.is_ok() && next.is_some() || saved.is_err() && changing && eligible && linked.is_some()
    {
        tokio::spawn(crate::jobs::managed_hooks::web::after_link(
            state, actor, id, slot,
        ));
    }
    saved.map(|()| StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BotSelection {
    version: String,
    account_id: Option<String>,
    bot: BotEdit,
}

async fn edit_bot(
    State(state): State<HostState>,
    actor: Principal,
    Path(app): Path<String>,
    Json(input): Json<BotSelection>,
) -> Reply<StatusCode> {
    if !state.accounts.can_edit(&app, &actor)? {
        return Err(ApiError::not_found());
    }
    let _change = state.lock_app_lifecycle(&app).await;
    let (version, manifest) = state.runtime()?.active_manifest(&app)?;
    if version != input.version {
        return Err(crate::apps::StoreError::StaleVersion.into());
    }
    let plan = input.bot.prepare(&manifest)?;
    let accounts = &state.accounts;
    let id = input.account_id.as_deref();
    let removed = plan
        .check_links(accounts, &*accounts.db()?, &app, &actor)
        .map_err(link_error)?;
    plan.check_saved(accounts, &actor, id)?;
    change_bot(
        &state,
        &actor,
        &app,
        removed,
        plan.added().collect(),
        async {
            state.apps.pin_versions([(app.clone(), version)], || {
                accounts
                    .write(|tx| {
                        plan.check_links(accounts, tx, &app, &actor)?;
                        plan.apply(accounts, tx, &app, &actor, id)
                    })
                    .map_err(link_error)
            })?
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn change_bot<T, E: From<AccountError>>(
    state: &HostState,
    actor: &Principal,
    app: &str,
    removed: BTreeMap<&str, String>,
    added: Vec<&str>,
    save: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    use crate::jobs::managed_hooks::web::{after_link, change_links};
    if !state.accounts.can_edit(app, actor)? {
        return Err(AccountError::Forbidden.into());
    }
    for slot in &added {
        state
            .jobs
            .as_ref()
            .ok_or(AccountError::Store)?
            .retire_unlinked_hooks(app, slot, removed.get(slot).map(String::as_str))
            .map_err(|_| AccountError::Store)?;
    }
    let removed = removed.into_keys().collect::<Vec<_>>();
    let result = change_links(state, actor, app, &removed, save).await;
    for name in if result.is_ok() { added } else { removed } {
        tokio::spawn(after_link(
            state.clone(),
            actor.clone(),
            app.to_owned(),
            name.to_owned(),
        ));
    }
    result
}

#[derive(Deserialize)]
struct LinkQuery {
    #[serde(default)]
    all: bool,
}

async fn linked(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, slot)): Path<(String, String)>,
    Query(query): Query<LinkQuery>,
) -> Reply<Json<serde_json::Value>> {
    let (_, declaration) = account_slot(&state, &actor, &id, &slot)?;
    let links = state
        .accounts
        .linked_accounts(&id, &actor, &slot_for(&slot, &declaration))?;
    Ok(Json(if declaration.many || query.all {
        serde_json::json!(links)
    } else {
        serde_json::json!(links.iter().find(|link| !link.alternative))
    }))
}

async fn account_health(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, slot, account)): Path<(String, String, String)>,
) -> Reply<Json<Option<super::AccountHealth>>> {
    let runtime = state.runtime()?;
    Ok(Json(runtime.account_health(&app, &slot, &account, &actor)?))
}

async fn check_account(
    State(state): State<HostState>,
    actor: Principal,
    Path((app, slot, account)): Path<(String, String, String)>,
) -> Reply<Json<super::AccountHealth>> {
    let runtime = state.runtime()?;
    Ok(Json(
        runtime.check_account(&app, &slot, &account, &actor).await?,
    ))
}

fn account_slot(
    state: &HostState,
    actor: &Principal,
    app: &str,
    slot: &str,
) -> Reply<(String, AccountSlot)> {
    if !state.accounts.can_use(app, actor)? {
        return Err(ApiError::not_found());
    }
    let (version, manifest) = state.runtime()?.active_manifest(app)?;
    let declaration = manifest
        .get("accounts")
        .and_then(|accounts| accounts.get(slot))
        .cloned()
        .ok_or_else(ApiError::not_found)?;
    let slot = serde_json::from_value(declaration).map_err(|_| ApiError::internal())?;
    Ok((version, slot))
}

pub(super) fn slot_for<'a>(name: &'a str, declaration: &'a AccountSlot) -> Slot<'a> {
    Slot::for_account(name, declaration)
}

async fn member_access(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, member)): Path<(String, String)>,
) -> Reply<Json<super::groups::MemberAccess>> {
    Ok(Json(state.accounts.member_access(&actor, &id, &member)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Share {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    role: Option<AppRole>,
}

async fn share(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, member)): Path<(String, String)>,
    Json(input): Json<Share>,
) -> Reply<StatusCode> {
    let users = state.users();
    let member = users
        .active_user(&member)
        .map_err(|_| ApiError::internal())?
        .map(|user| user.principal())
        .ok_or_else(ApiError::not_found)?;
    state.accounts.set_role(&id, &actor, &member, input.role)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn encode_secret(
    token: Option<String>,
    fields: Option<BTreeMap<String, String>>,
    declared: Option<&BTreeMap<String, AccountField>>,
    path_token: bool,
    path_field: Option<&str>,
) -> Reply<Zeroizing<Vec<u8>>> {
    match (token, fields) {
        (Some(token), None) => {
            if declared.is_some() {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Enter the credential fields required by this account slot.",
                ));
            }
            let token = Zeroizing::new(token);
            check_bearer(&token)?;
            if path_token && !valid_path_token(&token) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Enter a valid URL path token.",
                ));
            }
            Ok(Zeroizing::new(token.as_bytes().to_vec()))
        }
        (None, Some(fields)) => {
            if fields.is_empty() || fields.len() > 16 {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Enter between 1 and 16 credential fields.",
                ));
            }
            for (name, value) in &fields {
                if name.is_empty()
                    || name.len() > 64
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Enter valid credential field names.",
                    ));
                }
                if value.len() > 8192 || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Enter valid credential field values.",
                    ));
                }
            }
            if let Some(schema) = declared {
                for key in fields.keys() {
                    if !schema.contains_key(key) {
                        return Err(ApiError(
                            StatusCode::BAD_REQUEST,
                            "Credential includes an undeclared field.",
                        ));
                    }
                }
                for (name, spec) in schema {
                    if spec.required
                        && fields
                            .get(name)
                            .map(|v| v.as_str())
                            .unwrap_or("")
                            .is_empty()
                    {
                        return Err(ApiError(
                            StatusCode::BAD_REQUEST,
                            "Fill in all required credential fields.",
                        ));
                    }
                }
            } else if fields.values().all(String::is_empty) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Enter at least one non-empty credential field.",
                ));
            }
            if let Some(field) = path_field {
                let value = fields.get(field).map(|v| v.as_str()).unwrap_or("");
                if !valid_path_token(value) {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Enter a valid URL path token.",
                    ));
                }
            } else if path_token {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "URL path token accounts require a single path token.",
                ));
            }
            AccountSecret::encode_fields(&fields).map_err(|_| {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "Enter valid credential field values.",
                )
            })
        }
        _ => Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Provide either an access token or credential fields.",
        )),
    }
}

fn check_bearer(token: &str) -> Reply<()> {
    if token.is_empty()
        || token.len() > 8192
        || !token.bytes().all(|byte| matches!(byte, b'!'..=b'~'))
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Enter a valid provider access token.",
        ));
    }
    Ok(())
}

fn bad_origin() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "Enter the provider HTTPS origin without a path.",
    )
}
