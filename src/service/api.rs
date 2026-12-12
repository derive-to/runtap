use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub(crate) type Reply<T> = Result<T, ApiError>;

pub(crate) struct ApiError(pub StatusCode, pub &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl ApiError {
    pub(crate) fn internal() -> Self {
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The app store is unavailable.",
        )
    }

    pub(crate) fn not_found() -> Self {
        Self(StatusCode::NOT_FOUND, "App not found.")
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| ApiError::internal())?
}

impl super::Host {
    pub(crate) fn runtime(&self) -> Reply<&super::AppRuntime> {
        self.runtime.as_ref().ok_or_else(unconfigured)
    }

    pub(crate) fn jobs(&self) -> Reply<&super::JobStore> {
        self.jobs.as_ref().ok_or_else(unconfigured)
    }
}

fn unconfigured() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Configure the approved runner assets to build and call apps.",
    )
}

pub(crate) fn expected_version(headers: &axum::http::HeaderMap) -> Reply<Option<String>> {
    headers
        .get("if-match")
        .map(|tag| {
            tag.to_str()
                .ok()
                .and_then(|tag| tag.strip_prefix('"')?.strip_suffix('"'))
                .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_owned)
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "Invalid app version."))
        })
        .transpose()
}
