use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    service::HostState,
    service::api::{ApiError, Reply},
};

use super::{CALLBACK, Error, LIFETIME};
use crate::access::{hosted, pairing::cookie_value, users::now_secs};

const COOKIE: &str = "__Host-runtap-sso";

pub(in crate::access) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/sso", get(configured))
        .route("/api/sso/start", post(start))
        .route(CALLBACK, get(callback).post(finish))
}

async fn configured(State(state): State<HostState>) -> Json<Value> {
    Json(json!({"configured": state.is_hosted() && state.users().company_sso.configured()}))
}

#[derive(Deserialize)]
struct Dashboard {
    page: String,
    selection: Vec<(String, String)>,
}

impl Dashboard {
    fn destination(self) -> String {
        let keys: &[&str] = match self.page.as_str() {
            "/connection" => &["request", "approval", "grant", "app", "view"],
            "/apps" => &["app", "view", "purpose", "tool", "run", "schedule"],
            "/catalog" => &["review", "install", "tool"],
            "/activity" => &["view"],
            "/automations" => &["connection"],
            "/accounts" | "/device" => &[],
            _ => return "/apps".into(),
        };
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for &key in keys {
            if let Some((_, value)) = self.selection.iter().find(|(name, _)| name == key)
                && crate::runner::valid_name(value)
            {
                query.append_pair(key, value);
            }
        }
        let query = query.finish();
        if query.is_empty() {
            self.page
        } else {
            format!("{}?{query}", self.page)
        }
    }
}

async fn start(
    State(state): State<HostState>,
    headers: HeaderMap,
    dashboard: Option<Json<Dashboard>>,
) -> Reply<Response> {
    if !state.is_hosted() {
        return Err(Error::Disabled.into());
    }
    let users = hosted::check_origin(&state, &headers).map_err(request_error)?;
    let page = dashboard.map_or_else(|| "/apps".into(), |Json(view)| view.destination());
    let (destination, browser) = users
        .company_sso
        .start(&state.public_http, state.origin(), page)
        .await?;
    Ok((
        [(
            header::SET_COOKIE,
            browser_cookie(&browser, LIFETIME.as_secs()),
        )],
        Json(json!({"authorization_url": destination.as_str()})),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizationResponse {
    state: String,
    code: Option<String>,
    iss: Option<String>,
}

async fn finish(
    State(state): State<HostState>,
    headers: HeaderMap,
    Json(response): Json<AuthorizationResponse>,
) -> Reply<Response> {
    if !state.is_hosted() {
        return Err(Error::Disabled.into());
    }
    let users = hosted::check_origin(&state, &headers).map_err(request_error)?;
    let browser = cookie_value(&headers, COOKIE).ok_or(Error::Invalid)?;
    let (identity, page) = users
        .company_sso
        .finish(
            &state.public_http,
            &response.state,
            browser,
            response.code.map(Zeroizing::new),
            response.iss.as_deref(),
        )
        .await?;
    let signed = hosted::blocking(move || users.sign_in_company(identity, now_secs()))
        .await
        .map_err(request_error)?;
    let mut headers = HeaderMap::new();
    for value in [
        hosted::session_cookie(&state, &signed),
        browser_cookie("", 0),
    ] {
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&value).map_err(|_| ApiError::internal())?,
        );
    }
    Ok((headers, Json(json!({"page": page}))).into_response())
}

fn browser_cookie(browser: &str, seconds: u64) -> String {
    format!("{COOKIE}={browser}; Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age={seconds}")
}

async fn callback(State(state): State<HostState>) -> Reply<Html<&'static str>> {
    if !state.is_hosted() {
        return Err(Error::Disabled.into());
    }
    Ok(Html(crate::service::web::SSO_CALLBACK))
}

fn request_error(status: StatusCode) -> ApiError {
    match status {
        StatusCode::UNAUTHORIZED => ApiError(
            status,
            "This company identity cannot sign in to this instance.",
        ),
        StatusCode::FORBIDDEN => ApiError(status, "Start company sign-in from this instance."),
        StatusCode::NOT_FOUND => ApiError::not_found(),
        _ => ApiError::internal(),
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Disabled => Self(
                StatusCode::NOT_FOUND,
                "Company sign-in is unavailable on this instance.",
            ),
            Error::Invalid => Self(
                StatusCode::BAD_REQUEST,
                "Start company sign-in again in the same browser.",
            ),
            Error::Rejected => Self(
                StatusCode::UNAUTHORIZED,
                "Use a verified account from this instance’s company domain.",
            ),
            Error::Busy => Self(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many sign-ins are in progress. Try again in a moment.",
            ),
            Error::Unavailable => Self(
                StatusCode::BAD_GATEWAY,
                "The company identity provider is unavailable. Try again in a moment.",
            ),
        }
    }
}
