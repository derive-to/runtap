use std::collections::BTreeMap;

use reqwest::{
    Method, StatusCode,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use url::Url;
use zeroize::Zeroizing;

use super::{Error, Result, server::TokenRequestFormat};
use crate::net::PublicHttp;

pub(super) async fn token(
    http: &PublicHttp,
    endpoint: &Url,
    form: Vec<(&str, &str)>,
    authorization: Option<HeaderValue>,
    format: TokenRequestFormat,
    version_headers: &BTreeMap<String, String>,
) -> Result<Zeroizing<Vec<u8>>> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    for (name, value) in version_headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| Error::Rejected)?;
        let value = HeaderValue::from_str(value).map_err(|_| Error::Rejected)?;
        headers.insert(name, value);
    }
    if let Some(authorization) = authorization {
        headers.insert(AUTHORIZATION, authorization);
    }
    let (content_type, body) = match format {
        TokenRequestFormat::Form => (
            "application/x-www-form-urlencoded",
            serde_urlencoded::to_string(form)
                .map_err(|_| Error::Rejected)?
                .into_bytes(),
        ),
        TokenRequestFormat::Json => (
            "application/json",
            serde_json::to_vec(&form.into_iter().collect::<BTreeMap<_, _>>())
                .map_err(|_| Error::Rejected)?,
        ),
    };
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    send(http, endpoint, Method::POST, headers, body, 64 * 1024).await
}

pub(super) async fn profile(
    http: &PublicHttp,
    endpoint: &Url,
    token: &str,
    mut headers: HeaderMap,
) -> Result<Zeroizing<Vec<u8>>> {
    let mut authorization =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Error::Rejected)?;
    authorization.set_sensitive(true);
    headers.insert(AUTHORIZATION, authorization);
    send(http, endpoint, Method::GET, headers, Vec::new(), 16 * 1024).await
}

pub(super) async fn send(
    http: &PublicHttp,
    endpoint: &Url,
    method: Method,
    headers: HeaderMap,
    body: Vec<u8>,
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>> {
    let reply = http
        .request(endpoint, endpoint.clone(), method, headers, body, limit)
        .await
        .map_err(|_| Error::Unavailable)?;
    let payload = Zeroizing::new(reply.body);
    if reply.status == StatusCode::TOO_MANY_REQUESTS || reply.status.is_server_error() {
        return Err(Error::Unavailable);
    }
    if !reply.status.is_success() {
        return Err(Error::Rejected);
    }
    Ok(payload)
}
