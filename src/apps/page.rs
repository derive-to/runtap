use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use crate::{
    access::{Principal, random_secret},
    service::{HostState, web::APP_PAGE},
};

use crate::service::api::{ApiError, blocking};

pub(crate) const ENTRY_FILE: &str = "page.html";
const SHELL_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; frame-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";
const ASSET_LEASE: Duration = Duration::from_secs(8 * 60 * 60);

#[derive(Default)]
pub(crate) struct PageAssets(Mutex<BTreeMap<String, AssetLease>>);

struct AssetLease {
    actor: Principal,
    app: String,
    version: String,
    created: Instant,
}

impl PageAssets {
    fn issue(&self, actor: Principal, app: String, version: String) -> Result<String, ApiError> {
        let mut leases = self.0.lock().map_err(|_| ApiError::internal())?;
        leases.retain(|_, entry| entry.created.elapsed() < ASSET_LEASE);
        if let Some((key, _)) = leases.iter().find(|(_, entry)| {
            entry.actor.same_browser_session(&actor) && entry.app == app && entry.version == version
        }) {
            return Ok(key.clone());
        }
        let same_user = leases
            .iter()
            .filter(|(_, entry)| entry.actor.subject() == actor.subject());
        if same_user.clone().count() >= 16
            && let Some(key) = same_user
                .min_by_key(|(_, entry)| entry.created)
                .map(|(key, _)| key.clone())
        {
            leases.remove(&key);
        }
        if leases.len() >= 2048
            && let Some(key) = leases
                .iter()
                .min_by_key(|(_, entry)| entry.created)
                .map(|(key, _)| key.clone())
        {
            leases.remove(&key);
        }
        let key = random_secret().map_err(|_| ApiError::internal())?;
        leases.insert(
            key.clone(),
            AssetLease {
                actor,
                app,
                version,
                created: Instant::now(),
            },
        );
        Ok(key)
    }

    fn actor(&self, app: &str, version: &str, key: &str) -> Option<Principal> {
        self.0
            .lock()
            .ok()?
            .get(key)
            .filter(|entry| {
                entry.app == app
                    && entry.version == version
                    && entry.created.elapsed() < ASSET_LEASE
            })
            .map(|entry| entry.actor.clone())
    }
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/apps/{id}/page", get(shell))
        .route("/apps/{id}/page-version", get(version))
        .route("/apps/{id}/page/{version}", get(render))
        .route("/apps/{id}/page/{version}/", get(render))
        .route("/apps/{id}/page/{version}/assets/{*path}", get(asset))
        .route("/apps/{id}/page/{version}/{key}/", get(isolated))
        .route(
            "/apps/{id}/page/{version}/{key}/assets/{*path}",
            get(leased_asset),
        )
}

async fn shell(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let (version, _) = locate(state.clone(), actor.clone(), id.clone(), None).await?;
    let key = state.page_assets.issue(actor, id, version.clone())?;
    let page = APP_PAGE
        .replace("VERSION_DIGEST", &version)
        .replace("ASSET_LEASE_KEY", &key);
    Ok((headers(SHELL_CSP), Html(page)))
}

async fn render(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, version)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    render_page(state, actor, id, version, None).await
}

async fn isolated(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, version, key)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    if !state
        .page_assets
        .actor(&id, &version, &key)
        .is_some_and(|owner| owner.same_browser_session(&actor))
    {
        return Err(ApiError::not_found());
    }
    render_page(state, actor, id, version, Some(&key)).await
}

async fn render_page(
    state: HostState,
    actor: Principal,
    id: String,
    version: String,
    key: Option<&str>,
) -> Result<Response, ApiError> {
    let origin = state.origin().to_owned();
    let request = Some((version.clone(), ENTRY_FILE.into()));
    let (_, page) = locate(state, actor, id.clone(), request).await?;
    let page = String::from_utf8(page).map_err(|_| ApiError::not_found())?;
    let path = key.map_or_else(|| version.clone(), |key| format!("{version}/{key}"));
    let assets = format!("{origin}/apps/{id}/page/{path}/assets/");
    let policy = format!(
        "default-src 'none'; script-src 'unsafe-inline' {assets}; style-src 'unsafe-inline' {assets}; img-src data: {assets}; font-src {assets}; media-src {assets}; connect-src 'none'; form-action 'none'; sandbox allow-scripts; frame-ancestors 'self'; base-uri 'none'"
    );
    let mut reply = (headers("default-src 'none'"), Html(page)).into_response();
    reply.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).map_err(|_| ApiError::internal())?,
    );
    Ok(reply)
}

#[derive(Deserialize)]
struct AssetQuery {
    key: String,
}

async fn version(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Query(query): Query<AssetQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let (version, _) = locate(state.clone(), actor.clone(), id.clone(), None).await?;
    let leased = state
        .page_assets
        .actor(&id, &version, &query.key)
        .is_some_and(|owner| owner.same_browser_session(&actor));
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(leased.then_some(version)),
    ))
}

async fn asset(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, version, path)): Path<(String, String, String)>,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    asset_data(state, actor, id, version, path, request).await
}

async fn leased_asset(
    State(state): State<HostState>,
    Path((id, version, key, path)): Path<(String, String, String, String)>,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = state
        .page_assets
        .actor(&id, &version, &key)
        .ok_or_else(ApiError::not_found)?;
    let mut reply = asset_data(state, actor, id, version, path, request).await?;
    reply.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("null"),
    );
    Ok(reply)
}

async fn asset_data(
    state: HostState,
    actor: Principal,
    id: String,
    version: String,
    path: String,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    if path.len() > 1024 || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(ApiError::not_found());
    }
    let kind = asset_type(&path).ok_or_else(ApiError::not_found)?;
    let request_path = Some((version, format!("page-assets/{path}")));
    let (_, bytes) = locate(state, actor, id, request_path).await?;
    let size = bytes.len();
    let with_range = request
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let (status, data, range) = match with_range {
        Some(raw) => match byte_range(raw, size) {
            Some((first, last)) => (
                StatusCode::PARTIAL_CONTENT,
                bytes[first..=last].to_vec(),
                Some(format!("bytes {first}-{last}/{size}")),
            ),
            None => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                Vec::new(),
                Some(format!("bytes */{size}")),
            ),
        },
        None => (StatusCode::OK, bytes, None),
    };
    let mut reply = (status, headers("default-src 'none'; sandbox"), data).into_response();
    let headers = reply.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(range) = range {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&range).map_err(|_| ApiError::internal())?,
        );
    }
    Ok(reply)
}

fn asset_type(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => return None,
    })
}

fn byte_range(raw: &str, size: usize) -> Option<(usize, usize)> {
    let end = size.checked_sub(1)?;
    let (first, last) = raw.strip_prefix("bytes=")?.split_once('-')?;
    let pair = if first.is_empty() {
        let len = last.parse::<usize>().ok()?;
        (size.saturating_sub(len), end)
    } else {
        let first = first.parse::<usize>().ok()?;
        let last = if last.is_empty() {
            end
        } else {
            last.parse::<usize>().ok()?.min(end)
        };
        (first, last)
    };
    (pair.0 <= pair.1).then_some(pair)
}

async fn locate(
    state: HostState,
    actor: Principal,
    id: String,
    request: Option<(String, String)>,
) -> Result<(String, Vec<u8>), ApiError> {
    blocking(move || {
        if !state.accounts.can_use(&id, &actor)? {
            return Err(ApiError::not_found());
        }
        let (version, path) = request
            .as_ref()
            .map_or((None, ENTRY_FILE), |(version, path)| {
                (Some(version.as_str()), path.as_str())
            });
        state
            .apps
            .app(&id)?
            .query_row(
                "SELECT b.digest,f.bytes FROM __runtap_app a
             JOIN __runtap_builds b ON b.digest=a.active_digest
             JOIN __runtap_files f ON f.revision=b.revision AND f.path=?1
             WHERE a.id=1 AND (?2 IS NULL OR b.digest=?2)",
                params![path, version],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(super::StoreError::from)?
            .ok_or_else(ApiError::not_found)
    })
    .await
}

fn headers(policy: &'static str) -> [(header::HeaderName, &'static str); 4] {
    [
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
}
