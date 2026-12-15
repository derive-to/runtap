use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::service::{Host, HostState};

use super::{
    Principal,
    pairing::cookie_value,
    users::{Invite, MemberView, Session, User, UserError, Users, now_secs},
};

mod profile;

const COOKIE: &str = "__Host-runtap";
type Reply<T> = Result<T, StatusCode>;

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .merge(super::sso::web::routes())
        .route("/api/enroll", post(enroll))
        .route("/api/sign-in", post(sign_in))
        .route("/api/session", get(session).delete(sign_out))
        .route("/api/members", get(members).post(invite))
        .route(
            "/api/members/{id}",
            get(member_impact).delete(revoke).patch(change_role),
        )
        .route("/api/members/{id}/apps/{app}", put(reassign))
        .route(
            "/api/members/{id}/invite",
            post(renew_invite).delete(cancel_invite),
        )
        .merge(super::groups::web::routes())
        .merge(profile::routes())
}

pub(super) async fn authenticate(state: &Host, headers: &HeaderMap) -> Reply<Principal> {
    let token = Zeroizing::new(
        cookie_value(headers, cookie_name(state))
            .ok_or(StatusCode::UNAUTHORIZED)?
            .to_owned(),
    );
    let users = state.users().clone();
    let actor = blocking(move || users.browser_principal(&token, now_secs())).await?;
    if let Some(expected) = headers.get("x-runtap-session")
        && browser_id(&actor).as_deref() != expected.to_str().ok()
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(actor)
}

fn browser_id(actor: &Principal) -> Option<String> {
    actor
        .browser_session
        .as_ref()
        .map(|digest| super::users::profile::session_id(digest))
}

#[derive(Deserialize)]
struct Credentials {
    subject: String,
    key: String,
}

async fn sign_in(
    State(state): State<HostState>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Reply<Response> {
    let users = check_origin(&state, &headers)?;
    let key = Zeroizing::new(input.key);
    let device = browser_device(&headers);
    let signed =
        blocking(move || users.sign_in_with_device(&input.subject, &key, now_secs(), device))
            .await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, session_cookie(&state, &signed))],
    )
        .into_response())
}

async fn enroll(
    State(state): State<HostState>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Reply<(StatusCode, Json<Value>)> {
    let users = check_origin(&state, &headers)?;
    let key = Zeroizing::new(input.key);
    let enrollment = blocking(move || users.enroll(&input.subject, &key, now_secs())).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"user": enrollment.user, "key": enrollment.sign_in_key.as_str()})),
    ))
}

async fn session(State(state): State<HostState>, actor: Principal) -> Reply<Json<Value>> {
    let users = state.users().clone();
    let browser = browser_id(&actor);
    let user: User = blocking(move || users.active_user(actor.subject()))
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let local_profile = if !state.is_hosted() && user.id == super::users::LOCAL_OPERATOR {
        state
            .profile_dir()
            .to_str()
            .filter(|path| !path.contains(char::is_control))
    } else {
        None
    };
    Ok(Json(json!({
        "catalog": crate::catalog::suggested(),
        "subject": user.id,
        "browser": browser,
        "profile": state.profile_name(),
        "local_profile": local_profile,
        "origin": state.origin(),
        "label": user.label,
        "role": user.role,
        "restoring": state.restoring,
    })))
}

async fn sign_out(
    State(state): State<HostState>,
    _: Principal,
    headers: HeaderMap,
) -> Reply<Response> {
    let users = check_origin(&state, &headers)?;
    let token = Zeroizing::new(
        cookie_value(&headers, cookie_name(&state))
            .ok_or(StatusCode::UNAUTHORIZED)?
            .to_owned(),
    );
    blocking(move || users.sign_out(&token)).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie(&state, "", 0))],
    )
        .into_response())
}

async fn members(State(state): State<HostState>, actor: Principal) -> Reply<Json<Vec<MemberView>>> {
    let users = state.users().clone();
    Ok(Json(member_admin(move || users.members(&actor)).await?))
}

#[derive(Deserialize)]
struct InviteMember {
    label: String,
    #[serde(default)]
    role: AssignableRole,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AssignableRole {
    #[default]
    Member,
    Admin,
}

async fn invite(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<InviteMember>,
) -> Reply<(StatusCode, Json<Value>)> {
    let users = state.users().clone();
    let issued = member_admin(move || {
        users.invite_member_with_role(
            &actor,
            &input.label,
            matches!(input.role, AssignableRole::Admin),
            now_secs(),
        )
    })
    .await?;
    Ok((StatusCode::CREATED, Json(invitation(&state, issued))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleChange {
    role: AssignableRole,
}

async fn change_role(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<RoleChange>,
) -> Reply<StatusCode> {
    let users = state.users().clone();
    member_admin(move || {
        users.change_role(&actor, &id, matches!(input.role, AssignableRole::Admin))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn browser_device(headers: &HeaderMap) -> &'static str {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Edg/") {
        "Microsoft Edge"
    } else if ua.contains("Chrome/") {
        "Chromium"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        "API client"
    }
}

async fn renew_invite(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let users = state.users().clone();
    let expected = invite_version(&headers)?;
    let issued = member_admin(move || {
        users.renew_member_invite(&actor, &id, expected.as_deref(), now_secs())
    })
    .await?;
    Ok((StatusCode::CREATED, Json(invitation(&state, issued))))
}

fn invite_version(headers: &HeaderMap) -> Reply<Option<String>> {
    crate::service::api::expected_version(headers).map_err(|_| StatusCode::BAD_REQUEST)
}

async fn cancel_invite(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let expected = invite_version(&headers)?.ok_or(StatusCode::PRECONDITION_REQUIRED)?;
    member_admin(move || {
        state
            .users()
            .cancel_member_invite(&actor, &id, &expected, now_secs())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn invitation(state: &Host, issued: Invite) -> Value {
    let link = format!(
        "{}/#enroll={}&invite={}",
        state.origin(),
        issued.subject,
        issued.token.as_str()
    );
    json!({"id": issued.subject, "link": link, "expires_at": issued.expires_at, "revision": issued.revision})
}

async fn member_impact(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Value>> {
    member_admin(move || {
        let access = state.users().member_impact(&actor, &id)?;
        let work = state
            .jobs
            .as_ref()
            .and_then(|store| store.member_work(&id, &access.account_ids).ok());
        Ok(Json(json!({"access":access, "work":work})))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reassign {
    owner: String,
}

async fn reassign(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, app)): Path<(String, String)>,
    Json(change): Json<Reassign>,
) -> Reply<StatusCode> {
    member_admin(move || state.users().reassign_app(&actor, &id, &app, &change.owner)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Response> {
    let cleaned = member_admin(move || {
        let users = state.users();
        users.revoke_member(&actor, &id, now_secs())?;
        Ok(state.jobs.as_ref().is_none_or(|store| {
            users.revoked_ids().is_ok_and(|ids| {
                store
                    .stop_revoked_work(ids, crate::jobs::now_millis())
                    .is_ok()
            })
        }))
    })
    .await?;
    if cleaned {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        eprintln!("Member access revoked. Restart Runtap to finish stopping their work.");
        Ok((StatusCode::ACCEPTED, Json(json!({"cleanup_pending":true}))).into_response())
    }
}

pub(super) fn check_origin(state: &Host, headers: &HeaderMap) -> Reply<Arc<Users>> {
    if !state.matches_origin(headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(state.users().clone())
}

pub(super) fn session_cookie(state: &Host, signed: &Session) -> String {
    cookie(
        state,
        &signed.token,
        (signed.expires_at - now_secs()).max(0),
    )
}

fn cookie_name(state: &Host) -> &str {
    state
        .local_pairing()
        .map_or(COOKIE, |pairing| pairing.cookie_name())
}

fn cookie(state: &Host, token: &str, max_age: i64) -> String {
    let name = cookie_name(state);
    format!("{name}={token}; Path=/; HttpOnly; SameSite=Strict; Secure; Max-Age={max_age}")
}

async fn member_admin<T: Send + 'static>(
    operation: impl FnOnce() -> super::users::Result<T> + Send + 'static,
) -> Reply<T> {
    blocking(operation).await.map_err(|status| match status {
        StatusCode::UNAUTHORIZED => StatusCode::FORBIDDEN,
        status => status,
    })
}

pub(super) async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> super::users::Result<T> + Send + 'static,
) -> Reply<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|error| match error {
            UserError::Denied => StatusCode::UNAUTHORIZED,
            UserError::Invalid => StatusCode::BAD_REQUEST,
            UserError::OperatorEnrolled | UserError::InviteChanged => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        })
}
