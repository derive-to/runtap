use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};

include!(concat!(env!("OUT_DIR"), "/dashboard_assets.rs"));

pub(crate) const APP_PAGE: &str = include_str!("../../web/dist/app-page.html");
pub(crate) const PROVIDER_CALLBACK: &str =
    include_str!("../../web/dist/provider-oauth-callback.html");
pub(crate) const SSO_CALLBACK: &str = include_str!("../../web/dist/sso-callback.html");
pub(crate) const OAUTH_CONSENT: &str = include_str!("../../web/dist/oauth-consent.html");

pub(super) async fn dashboard() -> Html<&'static str> {
    Html(include_str!("../../web/dist/index.html"))
}

pub(super) async fn asset(Path(name): Path<String>) -> Response {
    let Some((_, content_type, bytes)) = ASSETS.iter().find(|(file, _, _)| *file == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, *content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        *bytes,
    )
        .into_response()
}
