use super::*;
use axum::extract::rejection::JsonRejection;

pub(super) const REGISTER: &str = "/oauth/register";
const MAX_UNUSED: i64 = 512;

#[derive(Deserialize)]
pub(super) struct Metadata {
    client_name: Option<String>,
    client_id: Option<String>,
    client_secret: Option<serde::de::IgnoredAny>,
    client_secret_expires_at: Option<serde::de::IgnoredAny>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    scope: Option<String>,
}

impl Metadata {
    fn validate(mut self, document: bool) -> FlowResult<(String, Vec<String>)> {
        if self.redirect_uris.len() > 8 {
            return Err(OAuthError::Redirect);
        }
        self.redirect_uris.retain(|uri| valid_redirect(uri));
        if self.redirect_uris.is_empty() {
            return Err(OAuthError::Redirect);
        }
        let name = self.client_name.as_deref().unwrap_or("MCP client").trim();
        if name.is_empty()
            || name.len() > 100
            || name.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return Err(OAuthError::Metadata);
        }
        let public = match &self.token_endpoint_auth_methods_supported {
            Some(methods) if document => {
                methods.iter().any(|method| method == "none")
                    && self
                        .token_endpoint_auth_method
                        .as_ref()
                        .is_none_or(|method| methods.contains(method))
            }
            _ => self
                .token_endpoint_auth_method
                .as_deref()
                .is_none_or(|method| method == "none"),
        };
        if !public
            || self.client_secret.is_some()
            || self.client_secret_expires_at.is_some()
            || self
                .response_types
                .as_ref()
                .is_some_and(|v| !v.iter().any(|r| r == "code"))
            || self
                .grant_types
                .as_ref()
                .is_some_and(|v| !v.iter().any(|g| g == "authorization_code"))
        {
            return Err(OAuthError::Metadata);
        }
        Ok((name.to_owned(), self.redirect_uris))
    }
}

pub(super) fn document_url(id: &str) -> Option<url::Url> {
    let url = url::Url::parse(id).ok()?;
    (id.len() <= 512
        && url.as_str() == id
        && url.scheme() == "https"
        && url.path() != "/"
        && url.query().is_none()
        && crate::net::check_destination(&url, &url).is_ok())
    .then_some(url)
}

pub(super) async fn document(
    http: &crate::net::PublicHttp,
    url: &url::Url,
) -> FlowResult<(String, Vec<String>)> {
    let reply = http
        .get(
            url,
            url.clone(),
            HeaderMap::from_iter([(header::ACCEPT, HeaderValue::from_static("application/json"))]),
            16 * 1024,
        )
        .await
        .map_err(|_| OAuthError::Client)?;
    let content_type = reply
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if reply.status != StatusCode::OK
        || !(content_type == "application/json"
            || content_type.starts_with("application/") && content_type.ends_with("+json"))
    {
        return Err(OAuthError::Client);
    }
    let metadata: Metadata = serde_json::from_slice(&reply.body).map_err(|_| OAuthError::Client)?;
    if metadata.client_id.as_deref() != Some(url.as_str()) || metadata.client_name.is_none() {
        return Err(OAuthError::Client);
    }
    metadata.validate(true).map_err(|_| OAuthError::Client)
}

pub(super) async fn register(
    Extension(oauth): Extension<Arc<OAuth>>,
    body: Result<Json<Metadata>, JsonRejection>,
) -> FlowResult<(StatusCode, Json<Value>)> {
    let Json(metadata) = body.map_err(|_| OAuthError::Metadata)?;
    if metadata.client_id.is_some()
        || metadata
            .scope
            .as_deref()
            .is_some_and(|scope| scope != SCOPE)
        || metadata
            .response_types
            .as_deref()
            .is_some_and(|v| v != ["code"])
        || metadata.grant_types.as_ref().is_some_and(|v| {
            v.iter()
                .any(|g| !matches!(g.as_str(), "authorization_code" | "refresh_token"))
        })
    {
        return Err(OAuthError::Metadata);
    }
    let (name, redirect_uris) = metadata.validate(false)?;
    let id = random_secret().map_err(|_| OAuthError::Store)?;
    let redirects = serde_json::to_string(&redirect_uris).map_err(|_| OAuthError::Store)?;
    let inserted = oauth
        .accounts
        .write(|tx| {
            let unused: i64 = tx.query_row(
                "SELECT count(*) FROM oauth_registrations
                 WHERE NOT EXISTS (SELECT 1 FROM oauth_clients WHERE registration=oauth_registrations.id)",
                [],
                |row| row.get(0),
            )?;
            if unused >= MAX_UNUSED {
                let needed = unused - MAX_UNUSED + 1;
                let lifetime = crate::access::sso::LIFETIME + CONSENT_TTL + CODE_TTL;
                let removed = tx.execute(
                    "DELETE FROM oauth_registrations WHERE rowid IN (
                        SELECT rowid FROM oauth_registrations
                        WHERE NOT EXISTS (SELECT 1 FROM oauth_clients WHERE registration=oauth_registrations.id)
                        AND touched < unixepoch() - ?1 ORDER BY touched, rowid LIMIT ?2
                    )",
                    params![lifetime.as_secs() as i64, needed],
                )?;
                if removed < needed as usize {
                    return Ok(false);
                }
            }
            tx.execute(
                "INSERT INTO oauth_registrations(id,name,redirects) VALUES (?1,?2,?3)",
                params![id, name, redirects],
            )?;
            Ok(true)
        })
        .map_err(|_| OAuthError::Store)?;
    if !inserted {
        return Err(OAuthError::Busy);
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "client_id": id,
            "client_name": name,
            "redirect_uris": redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": SCOPE,
        })),
    ))
}

pub(super) fn registered(db: &Connection, id: &str) -> FlowResult<Option<(String, Vec<String>)>> {
    db.query_row(
        "UPDATE oauth_registrations SET touched=unixepoch() WHERE id=?1 RETURNING name,redirects",
        [id],
        |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(|_| OAuthError::Store)?
    .map(|(name, json)| {
        Ok((
            name,
            serde_json::from_str(&json).map_err(|_| OAuthError::Store)?,
        ))
    })
    .transpose()
}

pub(super) fn destination_key(value: &str, require_port: bool) -> Option<String> {
    if value.len() > 512 || value.contains(['#', '\\', '?', '*']) {
        return None;
    }
    let parsed = value.parse::<Uri>().ok()?;
    let authority = parsed.authority()?;
    if authority.as_str().contains('@') || authority.port_u16() == Some(0) {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    match url.scheme() {
        "https" => Some(value.to_owned()),
        "http" => {
            let host = authority.host();
            if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
                return None;
            }
            let path = parsed.path();
            let base = format!("http://{host}{path}");
            if !require_port && value == base {
                return Some(base);
            }
            let port = authority.port_u16()?;
            (value == format!("http://{host}:{port}{path}")).then_some(base)
        }
        _ => None,
    }
}

pub(super) fn destination(redirects: &[String], callback: &str) -> FlowResult<String> {
    let key = destination_key(callback, true).ok_or(OAuthError::Blocked)?;
    redirects
        .iter()
        .any(|r| destination_key(r, false).as_ref() == Some(&key))
        .then_some(key)
        .ok_or(OAuthError::Blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capacity_preserves_pending_sign_ins_and_recovers_expired_space() {
        use crate::service::{Profile, hosted_test_state};
        use axum::body::Body;
        use std::os::unix::fs::PermissionsExt;
        use tower::ServiceExt;

        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let oauth = OAuth::new(Arc::new(Accounts::open(home.path()).unwrap()));
        oauth
            .accounts
            .db()
            .unwrap()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO oauth_registrations(id,name,redirects)
             SELECT printf('%064x', i),'Agent','[\"http://localhost/cb\"]' FROM n",
                [MAX_UNUSED],
            )
            .unwrap();
        let more = || {
            let client = json!({
                "redirect_uris": ["http://localhost/cb"],
                "token_endpoint_auth_method": "none"
            });
            register(
                Extension(oauth.clone()),
                Ok(Json(serde_json::from_value(client).unwrap())),
            )
        };
        assert!(matches!(more().await, Err(OAuthError::Busy)));
        oauth
            .accounts
            .db()
            .unwrap()
            .execute("UPDATE oauth_registrations SET touched=unixepoch()-420", [])
            .unwrap();
        assert!(
            matches!(more().await, Err(OAuthError::Busy)),
            "an in-progress company sign-in must survive"
        );
        let first = format!("{:064x}", 1);
        let returning = format!("{:064x}", 2);
        {
            let db = oauth.accounts.db().unwrap();
            db.execute("UPDATE oauth_registrations SET touched=0", [])
                .unwrap();
            assert!(registered(&db, &first).unwrap().is_some());
        }
        let origin = "https://runtap.test";
        let host = hosted_test_state(
            Profile::open(Some(home.path().into())).unwrap(),
            oauth.accounts.clone(),
            Arc::new(crate::access::users::Users::open(home.path()).unwrap()),
            crate::net::PublicHttp::new().unwrap(),
            None,
            origin,
        );
        let request = Request::get(format!(
            "{AUTHORIZE}?client_id={returning}&resource={origin}/mcp&redirect_uri=http://localhost:4651/cb&response_type=code&code_challenge_method=S256&code_challenge={}",
            "A".repeat(43)
        ))
        .header(header::ACCEPT, "text/html")
        .header(header::HOST, "runtap.test")
        .body(Body::empty())
        .unwrap();
        let login = oauth
            .routes()
            .with_state(host)
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        assert!(more().await.is_ok());
        let db = oauth.accounts.db().unwrap();
        assert!(registered(&db, &first).unwrap().is_some());
        assert!(
            registered(&db, &returning).unwrap().is_some(),
            "returning client lost during sign-in"
        );
        let count: i64 = db
            .query_row("SELECT count(*) FROM oauth_registrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MAX_UNUSED);
    }

    #[test]
    fn registration_allows_variable_ports_only_on_the_same_loopback_destination() {
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            let base = format!("http://{host}/return");
            let requested = format!("http://{host}:51384/return");
            for registered in [base.clone(), format!("http://{host}:53102/return")] {
                assert!(valid_redirect(&registered));
                assert_eq!(
                    destination(std::slice::from_ref(&registered), &requested).unwrap(),
                    base
                );
                for wrong in [
                    base.clone(),
                    format!("{requested}/"),
                    format!("http://{host}:0/return"),
                ] {
                    assert!(destination(std::slice::from_ref(&registered), &wrong).is_err());
                }
            }
        }
        let https = "https://client.test/return";
        let redirects = ["http://localhost:45531/return".to_owned(), https.to_owned()];
        assert_eq!(destination(&redirects, https).unwrap(), https);
        for wrong in [
            "http://127.0.0.1:53102/return",
            "https://client.test:8080/return",
            "https://client.test/return?code=1",
            "https://client.test/return#foo",
            "http://localhost:65536/return",
            "http://localhost:53102/other",
        ] {
            assert!(destination(&redirects, wrong).is_err(), "{wrong}");
        }
    }
}
