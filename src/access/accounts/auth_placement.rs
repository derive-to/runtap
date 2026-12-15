use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlacementError {
    #[error("Invalid account secret payload")]
    InvalidSecret,
    #[error("Invalid authorization placement scheme")]
    InvalidAuthorization,
    #[error("Invalid auth placement configuration")]
    InvalidPlacement,
    #[error("Missing account credential field: {0}")]
    MissingField(String),
    #[error("Unsafe auth header name: {0}")]
    UnsafeHeader(String),
    #[error("Invalid auth header value")]
    InvalidHeaderValue,
    #[error("Invalid path credential token")]
    InvalidPathToken,
    #[error("Invalid query parameter name")]
    InvalidQueryParam,
    #[error("Invalid Basic auth username")]
    InvalidBasicUsername,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountField {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub secret: bool,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum AuthPlacement {
    Bearer {
        field: String,
    },
    Bot {
        field: String,
    },
    #[serde(rename_all = "camelCase")]
    Basic {
        username_field: String,
        password_field: String,
    },
    Header {
        name: String,
        template: String,
    },
    Query {
        name: String,
        field: String,
    },
    Path {
        prefix: String,
        field: String,
    },
}

#[derive(Debug)]
pub enum AccountSecret {
    Single(Zeroizing<String>),
    Fields(BTreeMap<String, Zeroizing<String>>),
}

#[derive(Serialize)]
struct MultiFieldEnvelope<'a> {
    #[serde(rename = "$fields")]
    fields: BTreeMap<String, &'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedMultiFieldEnvelope {
    #[serde(rename = "$fields")]
    fields: BTreeMap<String, String>,
}

impl AccountSecret {
    pub fn parse(raw: &[u8]) -> Result<Self, PlacementError> {
        let text = std::str::from_utf8(raw).map_err(|_| PlacementError::InvalidSecret)?;
        if text.trim_start().starts_with('{')
            && let Ok(envelope) = serde_json::from_str::<OwnedMultiFieldEnvelope>(text)
        {
            let fields = envelope
                .fields
                .into_iter()
                .map(|(k, v)| (k, Zeroizing::new(v)))
                .collect();
            return Ok(Self::Fields(fields));
        }
        Ok(Self::Single(Zeroizing::new(text.to_owned())))
    }

    pub fn encode_fields(
        fields: &BTreeMap<String, String>,
    ) -> Result<Zeroizing<Vec<u8>>, PlacementError> {
        let borrowed: BTreeMap<String, &str> = fields
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str()))
            .collect();
        let bytes = serde_json::to_vec(&MultiFieldEnvelope { fields: borrowed })
            .map_err(|_| PlacementError::InvalidSecret)?;
        Ok(Zeroizing::new(bytes))
    }

    pub fn field(&self, name: &str) -> Result<&str, PlacementError> {
        match self {
            Self::Fields(map) => map
                .get(name)
                .map(|v| v.as_str())
                .ok_or_else(|| PlacementError::MissingField(name.to_owned())),
            Self::Single(_) => Err(PlacementError::MissingField(name.to_owned())),
        }
    }

    fn single_token(&self) -> Result<&str, PlacementError> {
        match self {
            Self::Single(value) => Ok(value.as_str()),
            Self::Fields(map) => {
                if let Some(value) = map.get("token") {
                    Ok(value.as_str())
                } else if map.len() == 1 {
                    Ok(map.values().next().unwrap().as_str())
                } else {
                    Err(PlacementError::MissingField("token".to_owned()))
                }
            }
        }
    }

    /// Extracts every non-empty secret value that must be blocked from leaking in provider responses.
    /// Any field explicitly declared with `secret: false` is excluded; undeclared fields fail closed
    /// and are treated as secret.
    pub fn extract_secret_values(
        &self,
        schema: Option<&BTreeMap<String, AccountField>>,
    ) -> Vec<Vec<u8>> {
        match self {
            Self::Single(value) => {
                if value.is_empty() {
                    Vec::new()
                } else {
                    vec![value.as_bytes().to_vec()]
                }
            }
            Self::Fields(map) => map
                .iter()
                .filter(|(key, value)| {
                    !value.is_empty()
                        && schema
                            .and_then(|fields| fields.get(*key))
                            .is_none_or(|field| field.secret)
                })
                .map(|(_, value)| value.as_bytes().to_vec())
                .collect(),
        }
    }
}

const UNSAFE_AUTH_HEADERS: &[&str] = &[
    "connection",
    "content-encoding",
    "content-length",
    "expect",
    "forwarded",
    "host",
    "keep-alive",
    "origin",
    "proxy-authorization",
    "proxy-connection",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
];

pub fn is_safe_auth_header(name: &str) -> bool {
    let Ok(parsed) = HeaderName::from_bytes(name.as_bytes()) else {
        return false;
    };
    !UNSAFE_AUTH_HEADERS.contains(&parsed.as_str())
}

pub fn is_valid_query_param(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn is_valid_field_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (1..=64).contains(&name.len())
        && (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn has_control_chars(value: &str) -> bool {
    value.bytes().any(|byte| byte.is_ascii_control())
}

fn insert_sensitive_header(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: &str,
) -> Result<(), PlacementError> {
    if has_control_chars(value) {
        return Err(PlacementError::InvalidHeaderValue);
    }
    let mut header =
        HeaderValue::from_str(value).map_err(|_| PlacementError::InvalidHeaderValue)?;
    header.set_sensitive(true);
    headers.insert(name, header);
    Ok(())
}

fn encode_basic(username: &str, password: &str) -> Result<Zeroizing<String>, PlacementError> {
    if username.contains(':') || has_control_chars(username) {
        return Err(PlacementError::InvalidBasicUsername);
    }
    if has_control_chars(password) {
        return Err(PlacementError::InvalidHeaderValue);
    }
    if username.is_empty() && password.is_empty() {
        return Err(PlacementError::InvalidSecret);
    }
    let combined = Zeroizing::new(format!("{username}:{password}"));
    Ok(Zeroizing::new(STANDARD.encode(combined.as_bytes())))
}

/// Parses and renders a header template containing `{{field}}` placeholders.
/// Rejects malformed braces, empty templates, control characters, and templates without placeholders.
pub fn render_header_template(
    template: &str,
    secret: &AccountSecret,
) -> Result<Zeroizing<String>, PlacementError> {
    if template.is_empty() || template.len() > 256 || has_control_chars(template) {
        return Err(PlacementError::InvalidPlacement);
    }
    let mut output = Zeroizing::new(String::with_capacity(template.len() + 32));
    let mut rest = template;
    let mut placeholders = 0usize;

    while let Some(open) = rest.find("{{") {
        let literal = &rest[..open];
        if literal.contains("}}") {
            return Err(PlacementError::InvalidPlacement);
        }
        output.push_str(literal);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(PlacementError::InvalidPlacement);
        };
        let field_name = &after_open[..close];
        if !is_valid_field_name(field_name) {
            return Err(PlacementError::InvalidPlacement);
        }
        let value = secret.field(field_name)?;
        if has_control_chars(value) {
            return Err(PlacementError::InvalidHeaderValue);
        }
        output.push_str(value);
        placeholders += 1;
        rest = &after_open[close + 2..];
    }
    if rest.contains("}}") || placeholders == 0 {
        return Err(PlacementError::InvalidPlacement);
    }
    output.push_str(rest);
    Ok(output)
}

#[cfg(test)]
/// Extracts all placeholder field names from a header template, verifying syntax.
pub fn template_fields(template: &str) -> Result<Vec<&str>, PlacementError> {
    if template.is_empty() || template.len() > 256 || has_control_chars(template) {
        return Err(PlacementError::InvalidPlacement);
    }
    let mut fields = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        if rest[..open].contains("}}") {
            return Err(PlacementError::InvalidPlacement);
        }
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(PlacementError::InvalidPlacement);
        };
        let field_name = &after_open[..close];
        if !is_valid_field_name(field_name) {
            return Err(PlacementError::InvalidPlacement);
        }
        fields.push(field_name);
        rest = &after_open[close + 2..];
    }
    if rest.contains("}}") || fields.is_empty() {
        return Err(PlacementError::InvalidPlacement);
    }
    Ok(fields)
}

/// Applies an explicit `AuthPlacement` descriptor using the parsed `AccountSecret`.
/// Returns any derived sensitive byte sequences (such as a Base64 Basic credential) that should
/// also be included in response leak redaction.
pub fn apply_placement(
    url: &mut Url,
    headers: &mut HeaderMap,
    placement: &AuthPlacement,
    secret: &AccountSecret,
) -> Result<Vec<Vec<u8>>, PlacementError> {
    match placement {
        AuthPlacement::Bearer { field } => {
            let token = secret.field(field)?;
            if token.is_empty() {
                return Err(PlacementError::InvalidSecret);
            }
            let header = Zeroizing::new(format!("Bearer {token}"));
            insert_sensitive_header(headers, AUTHORIZATION, &header)?;
            Ok(Vec::new())
        }
        AuthPlacement::Bot { field } => {
            let token = secret.field(field)?;
            if token.is_empty() {
                return Err(PlacementError::InvalidSecret);
            }
            let header = Zeroizing::new(format!("Bot {token}"));
            insert_sensitive_header(headers, AUTHORIZATION, &header)?;
            Ok(Vec::new())
        }
        AuthPlacement::Basic {
            username_field,
            password_field,
        } => {
            let username = secret.field(username_field)?;
            let password = secret.field(password_field)?;
            let encoded = encode_basic(username, password)?;
            let header = Zeroizing::new(format!("Basic {}", encoded.as_str()));
            insert_sensitive_header(headers, AUTHORIZATION, &header)?;
            Ok(vec![encoded.as_bytes().to_vec()])
        }
        AuthPlacement::Header { name, template } => {
            if !is_safe_auth_header(name) {
                return Err(PlacementError::UnsafeHeader(name.clone()));
            }
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| PlacementError::UnsafeHeader(name.clone()))?;
            let rendered = render_header_template(template, secret)?;
            insert_sensitive_header(headers, header_name, &rendered)?;
            Ok(Vec::new())
        }
        AuthPlacement::Query { name, field } => {
            if !is_valid_query_param(name) {
                return Err(PlacementError::InvalidQueryParam);
            }
            let value = secret.field(field)?;
            if value.is_empty() || has_control_chars(value) {
                return Err(PlacementError::InvalidSecret);
            }
            url.query_pairs_mut().append_pair(name, value);
            Ok(Vec::new())
        }
        AuthPlacement::Path { prefix, field } => {
            if !crate::runner::valid_path_prefix(prefix) {
                return Err(PlacementError::InvalidPlacement);
            }
            let value = secret.field(field)?;
            if !crate::runner::valid_path_token(value) {
                return Err(PlacementError::InvalidPathToken);
            }
            url.set_path(&format!("/{prefix}{value}{}", url.path()));
            Ok(Vec::new())
        }
    }
}

/// Applies an `authorization` placement string (`Bearer`, `Bot`, `Basic`, `header:<name>`,
/// `query:<param>`, `path:<prefix>`) using the parsed `AccountSecret`.
pub fn apply_authorization(
    url: &mut Url,
    headers: &mut HeaderMap,
    scheme: Option<&str>,
    secret: &AccountSecret,
) -> Result<Vec<Vec<u8>>, PlacementError> {
    let scheme = scheme.unwrap_or("Bearer");
    match scheme {
        "Bearer" | "Bot" => {
            let token = secret.single_token()?;
            if token.is_empty() {
                return Err(PlacementError::InvalidSecret);
            }
            let header = Zeroizing::new(format!("{scheme} {token}"));
            insert_sensitive_header(headers, AUTHORIZATION, &header)?;
            Ok(Vec::new())
        }
        "Basic" => {
            let (username, password) = match secret {
                AccountSecret::Fields(map) => {
                    let user = map
                        .get("username")
                        .map(|v| v.as_str())
                        .ok_or_else(|| PlacementError::MissingField("username".to_owned()))?;
                    let pass = map
                        .get("password")
                        .map(|v| v.as_str())
                        .ok_or_else(|| PlacementError::MissingField("password".to_owned()))?;
                    (user, pass)
                }
                AccountSecret::Single(raw) => {
                    raw.split_once(':').ok_or(PlacementError::InvalidSecret)?
                }
            };
            let encoded = encode_basic(username, password)?;
            let header = Zeroizing::new(format!("Basic {}", encoded.as_str()));
            insert_sensitive_header(headers, AUTHORIZATION, &header)?;
            Ok(vec![encoded.as_bytes().to_vec()])
        }
        other => {
            if let Some(header_name) = other.strip_prefix("header:") {
                if !is_safe_auth_header(header_name) {
                    return Err(PlacementError::UnsafeHeader(header_name.to_owned()));
                }
                let parsed = HeaderName::from_bytes(header_name.as_bytes())
                    .map_err(|_| PlacementError::UnsafeHeader(header_name.to_owned()))?;
                let token = secret.single_token()?;
                if token.is_empty() {
                    return Err(PlacementError::InvalidSecret);
                }
                insert_sensitive_header(headers, parsed, token)?;
                Ok(Vec::new())
            } else if let Some(param) = other.strip_prefix("query:") {
                if !is_valid_query_param(param) {
                    return Err(PlacementError::InvalidQueryParam);
                }
                let token = secret.single_token()?;
                if token.is_empty() || has_control_chars(token) {
                    return Err(PlacementError::InvalidSecret);
                }
                url.query_pairs_mut().append_pair(param, token);
                Ok(Vec::new())
            } else if let Some(prefix) = other.strip_prefix("path:") {
                if !crate::runner::valid_path_prefix(prefix) {
                    return Err(PlacementError::InvalidAuthorization);
                }
                let token = secret.single_token()?;
                if !crate::runner::valid_path_token(token) {
                    return Err(PlacementError::InvalidPathToken);
                }
                url.set_path(&format!("/{prefix}{token}{}", url.path()));
                Ok(Vec::new())
            } else {
                Err(PlacementError::InvalidAuthorization)
            }
        }
    }
}

/// Drop-in entry point for the HTTP broker (`src/apps/runtime.rs`):
/// 1. Parses the raw account secret (single-token or multi-field JSON).
/// 2. Applies either the explicit `placement` or the `authorization` scheme to `(url, headers)`.
/// 3. Returns all secret byte sequences (excluding `secret: false` fields) for response leak blocking.
pub fn apply_auth(
    url: &mut Url,
    headers: &mut HeaderMap,
    authorization: Option<&str>,
    placement: Option<&AuthPlacement>,
    fields: Option<&BTreeMap<String, AccountField>>,
    raw_secret: &[u8],
) -> Result<Vec<Vec<u8>>, PlacementError> {
    let secret = AccountSecret::parse(raw_secret)?;
    let mut redaction = secret.extract_secret_values(fields);
    let derived = match placement {
        Some(descriptor) => apply_placement(url, headers, descriptor, &secret)?,
        None => apply_authorization(url, headers, authorization, &secret)?,
    };
    for extra in derived {
        if !extra.is_empty() && !redaction.contains(&extra) {
            redaction.push(extra);
        }
    }
    Ok(redaction)
}

pub fn contains_secret(bytes: &[u8], secret: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    memchr::memmem::find(bytes, secret).is_some()
        || (bytes.contains(&b'%')
            && memchr::memmem::find(
                &percent_encoding::percent_decode(bytes).collect::<Vec<_>>(),
                secret,
            )
            .is_some())
}

pub fn contains_any_secret(bytes: &[u8], secrets: &[Vec<u8>]) -> bool {
    secrets.iter().any(|secret| contains_secret(bytes, secret))
}

pub fn response_leaks_secrets(body: &[u8], headers: &HeaderMap, secrets: &[Vec<u8>]) -> bool {
    contains_any_secret(body, secrets)
        || headers
            .values()
            .any(|value| contains_any_secret(value.as_bytes(), secrets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multi_fields(entries: &[(&str, &str)]) -> Zeroizing<Vec<u8>> {
        let map: BTreeMap<String, String> = entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        AccountSecret::encode_fields(&map).unwrap()
    }

    fn field(secret: bool) -> AccountField {
        AccountField {
            title: None,
            description: None,
            secret,
            required: true,
            placeholder: None,
        }
    }

    #[test]
    fn parses_plain_single_secret_and_multi_field_json() {
        let single = AccountSecret::parse(b"ghp_secret_token_123").unwrap();
        assert_eq!(
            single.extract_secret_values(None),
            vec![b"ghp_secret_token_123".to_vec()]
        );

        // Arbitrary JSON that is NOT a `$fields` envelope remains a single token
        let raw_json = AccountSecret::parse(br#"{"not_fields":"abc"}"#).unwrap();
        assert_eq!(
            raw_json.extract_secret_values(None),
            vec![br#"{"not_fields":"abc"}"#.to_vec()]
        );

        // Multi-field envelope extracts only secret fields when schema marks plain fields
        let encoded = multi_fields(&[
            ("email", "ada@example.com"),
            ("subdomain", "acme"),
            ("api_token", "tok_live_987"),
            ("signing_key", "sig_live_456"),
        ]);
        let parsed = AccountSecret::parse(&encoded).unwrap();
        let schema = BTreeMap::from([
            ("email".to_owned(), field(false)),
            ("subdomain".to_owned(), field(false)),
            ("api_token".to_owned(), field(true)),
            ("signing_key".to_owned(), field(true)),
        ]);
        let secrets = parsed.extract_secret_values(Some(&schema));
        assert_eq!(
            secrets,
            vec![b"tok_live_987".to_vec(), b"sig_live_456".to_vec()]
        );
    }

    #[test]
    fn bearer_and_bot_authorization_set_sensitive_header() {
        let mut url = Url::parse("https://api.example.com/v1/items").unwrap();
        let mut headers = HeaderMap::new();
        let secrets = apply_auth(&mut url, &mut headers, None, None, None, b"tok_abc").unwrap();
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer tok_abc");
        assert!(headers.get(AUTHORIZATION).unwrap().is_sensitive());
        assert_eq!(secrets, vec![b"tok_abc".to_vec()]);

        let mut headers = HeaderMap::new();
        apply_auth(&mut url, &mut headers, Some("Bot"), None, None, b"bot_xyz").unwrap();
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bot bot_xyz");
        assert!(headers.get(AUTHORIZATION).unwrap().is_sensitive());
    }

    #[test]
    fn basic_authorization_supports_single_and_multi_field_and_redacts_base64() {
        let mut url = Url::parse("https://api.jira.example/rest/api/3/issue").unwrap();
        let mut headers = HeaderMap::new();
        let raw = multi_fields(&[("email", "ada@example.com"), ("token", "jira_secret_42")]);
        let schema = BTreeMap::from([
            ("email".to_owned(), field(false)),
            ("token".to_owned(), field(true)),
        ]);
        let placement = AuthPlacement::Basic {
            username_field: "email".into(),
            password_field: "token".into(),
        };
        let secrets = apply_auth(
            &mut url,
            &mut headers,
            None,
            Some(&placement),
            Some(&schema),
            &raw,
        )
        .unwrap();
        let expected_b64 = STANDARD.encode("ada@example.com:jira_secret_42");
        assert_eq!(
            headers.get(AUTHORIZATION).unwrap(),
            format!("Basic {expected_b64}").as_str()
        );
        assert!(headers.get(AUTHORIZATION).unwrap().is_sensitive());
        // Must include raw secret token AND base64 credential, but NOT plain email
        assert!(secrets.contains(&b"jira_secret_42".to_vec()));
        assert!(secrets.contains(&expected_b64.as_bytes().to_vec()));
        assert!(!secrets.contains(&b"ada@example.com".to_vec()));

        // Shorthand `authorization: "Basic"` with single `user:pass` token (including empty password like Stripe)
        let mut headers = HeaderMap::new();
        apply_auth(
            &mut url,
            &mut headers,
            Some("Basic"),
            None,
            None,
            b"sk_live_stripe:",
        )
        .unwrap();
        assert_eq!(
            headers.get(AUTHORIZATION).unwrap(),
            format!("Basic {}", STANDARD.encode("sk_live_stripe:")).as_str()
        );
    }

    #[test]
    fn header_placement_rejects_unsafe_headers_and_renders_templates() {
        let mut url = Url::parse("https://api.example.com/v1").unwrap();
        for unsafe_name in [
            "Host",
            "host",
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Proxy-Authorization",
            "X-Forwarded-For",
        ] {
            let mut headers = HeaderMap::new();
            let scheme = format!("header:{unsafe_name}");
            assert!(matches!(
                apply_auth(&mut url, &mut headers, Some(&scheme), None, None, b"tok"),
                Err(PlacementError::UnsafeHeader(_))
            ));
            let placement = AuthPlacement::Header {
                name: unsafe_name.into(),
                template: "{{token}}".into(),
            };
            let raw = multi_fields(&[("token", "tok")]);
            assert!(matches!(
                apply_auth(&mut url, &mut headers, None, Some(&placement), None, &raw),
                Err(PlacementError::UnsafeHeader(_))
            ));
        }

        // Valid custom header shorthand
        let mut headers = HeaderMap::new();
        apply_auth(
            &mut url,
            &mut headers,
            Some("header:X-API-Key"),
            None,
            None,
            b"key_123",
        )
        .unwrap();
        assert_eq!(headers.get("x-api-key").unwrap(), "key_123");
        assert!(headers.get("x-api-key").unwrap().is_sensitive());

        // Valid templated header placement with multiple fields
        let mut headers = HeaderMap::new();
        let raw = multi_fields(&[("key_id", "ak_1"), ("secret", "sk_2")]);
        let placement = AuthPlacement::Header {
            name: "Authorization".into(),
            template: "HMAC {{key_id}}:{{secret}}".into(),
        };
        apply_auth(&mut url, &mut headers, None, Some(&placement), None, &raw).unwrap();
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "HMAC ak_1:sk_2");
        assert!(headers.get(AUTHORIZATION).unwrap().is_sensitive());
    }

    #[test]
    fn query_and_path_placements_rewrite_url_safely() {
        let mut url = Url::parse("https://maps.example.com/geocode?address=NYC").unwrap();
        let mut headers = HeaderMap::new();
        apply_auth(
            &mut url,
            &mut headers,
            Some("query:api_key"),
            None,
            None,
            b"gm_key_99",
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            "https://maps.example.com/geocode?address=NYC&api_key=gm_key_99"
        );

        let mut url = Url::parse("https://api.telegram.org/getMe").unwrap();
        let raw = multi_fields(&[("bot_token", "123456:ABC-DEF_xyz")]);
        let placement = AuthPlacement::Path {
            prefix: "bot".into(),
            field: "bot_token".into(),
        };
        apply_auth(&mut url, &mut headers, None, Some(&placement), None, &raw).unwrap();
        assert_eq!(
            url.as_str(),
            "https://api.telegram.org/bot123456:ABC-DEF_xyz/getMe"
        );

        // Path traversal token is rejected
        let mut bad_url = Url::parse("https://api.telegram.org/getMe").unwrap();
        assert!(matches!(
            apply_auth(
                &mut bad_url,
                &mut headers,
                Some("path:bot"),
                None,
                None,
                b"../admin"
            ),
            Err(PlacementError::InvalidPathToken)
        ));
    }

    #[test]
    fn leak_scanner_catches_raw_and_percent_encoded_multi_field_secrets() {
        let encoded = multi_fields(&[
            ("email", "ada@example.com"),
            ("api_key", "sk_live_alpha"),
            ("secondary", "sec/beta"),
        ]);
        let schema = BTreeMap::from([
            ("email".to_owned(), field(false)),
            ("api_key".to_owned(), field(true)),
            ("secondary".to_owned(), field(true)),
        ]);
        let secrets = AccountSecret::parse(&encoded)
            .unwrap()
            .extract_secret_values(Some(&schema));
        let empty_headers = HeaderMap::new();

        // Plain field in response body is NOT flagged as a leak
        assert!(!response_leaks_secrets(
            b"Signed in as ada@example.com",
            &empty_headers,
            &secrets
        ));
        // Any secret field in body IS flagged
        assert!(response_leaks_secrets(
            b"echo: sk_live_alpha",
            &empty_headers,
            &secrets
        ));
        // Percent-encoded secret field IS flagged
        assert!(response_leaks_secrets(
            b"url=https://x.test?s=sec%2Fbeta",
            &empty_headers,
            &secrets
        ));
        // Secret echoed in response header IS flagged
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert("x-debug", HeaderValue::from_static("tok=sk_live_alpha"));
        assert!(response_leaks_secrets(b"ok", &resp_headers, &secrets));
    }

    #[test]
    fn rejects_malformed_templates_and_header_injection() {
        let raw = multi_fields(&[("tok", "good\r\nX-Injected: 1")]);
        let secret = AccountSecret::parse(&raw).unwrap();
        let placement = AuthPlacement::Header {
            name: "X-Auth".into(),
            template: "Token {{tok}}".into(),
        };
        let mut url = Url::parse("https://api.example.com/").unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(
            apply_placement(&mut url, &mut headers, &placement, &secret),
            Err(PlacementError::InvalidHeaderValue)
        );

        for bad_tpl in [
            "static-no-placeholder",
            "Token {{unclosed",
            "Token {{}} empty",
            "Token {{bad.name}}",
            "Token }}backwards{{tok}}",
        ] {
            assert_eq!(
                template_fields(bad_tpl),
                Err(PlacementError::InvalidPlacement),
                "expected template {bad_tpl:?} to fail"
            );
        }
    }
}
