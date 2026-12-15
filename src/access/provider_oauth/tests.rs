use std::{fs, net::SocketAddr, os::unix::fs::PermissionsExt, path::Path};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use reqwest::{Certificate, Method, header::HeaderMap};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    access::{
        AgentPermissions, AppRole, ConnectionAccount, SlotScope, ToolAccess, Transport, VaultKey,
        oauth::{ClientRegistration, OAuth},
        users::{Users, now_secs},
    },
    apps::runtime::{AppRuntime, InvokeAs},
    jobs::JobStore,
    service::{Profile, hosted_test_state, router},
};

use super::*;

mod recovery;
mod renewal;
mod slack;

const ORIGIN: &str = "https://runtap.test";
const KEY: [u8; 32] = [1; 32];

#[test]
fn client_authentication_defaults_do_not_split_an_oauth_identity() {
    let contract = |method: Option<&str>| {
        let mut declaration = json!({
            "authorizationEndpoint": "https://provider.test/authorize",
            "tokenEndpoint": "https://provider.test/token",
            "scopes": ["read"]
        });
        if let Some(method) = method {
            declaration["clientAuthentication"] = json!(method);
        }
        let mut oauth: server::OAuthAccount = serde_json::from_value(declaration).unwrap();
        let provider = oauth.prepare(ORIGIN).unwrap();
        let family = oauth.family(ORIGIN).unwrap();
        if let Some(method) = method {
            assert_eq!(json!(oauth)["clientAuthentication"], method);
        }
        (provider, family)
    };
    assert_eq!(contract(None), contract(Some("client_secret_basic")));
    assert_eq!(contract(None), contract(Some("client_secret_post")));
    assert!(
        serde_json::from_value::<server::OAuthAccount>(json!({"clientAuthentication":"invalid"}))
            .is_err()
    );
}

struct HostFixture {
    host: crate::service::HostState,
    path: tempfile::TempDir,
    accounts: Arc<Accounts>,
    routes: Router,
    runtime: Option<AppRuntime>,
    http: PublicHttp,
    owner: Login,
    member: Login,
}

struct Login {
    cookie: Zeroizing<String>,
    principal: Principal,
}

impl HostFixture {
    fn open(http: PublicHttp, assets: Option<&Path>) -> Self {
        let path = tempfile::tempdir().unwrap();
        fs::set_permissions(path.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let profile = Profile::open(Some(path.path().into())).unwrap();
        let accounts = Accounts::open(path.path()).unwrap();
        accounts.unlock(VaultKey::new(Zeroizing::new(KEY))).unwrap();
        let accounts = Arc::new(accounts);
        let users = Arc::new(Users::open(path.path()).unwrap());
        let time = now_secs();
        let invite = users.provision_operator("Owner", time).unwrap();
        let owner = Login::enroll(&users, invite);
        let invite = users
            .invite_member(&owner.principal, "Member", time)
            .unwrap();
        let member = Login::enroll(&users, invite);
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users.clone(),
            http.clone(),
            assets,
            ORIGIN,
        );
        if assets.is_some() {
            Arc::get_mut(&mut host).unwrap().jobs =
                Some(JobStore::open(path.path().join("jobs.sqlite")).unwrap());
        }
        let runtime = host.runtime.clone();
        let dispatch = Arc::new(
            crate::mcp::PublishedTools::new(
                path.path(),
                accounts.clone(),
                runtime.clone(),
                host.jobs.clone(),
                host.remote.clone(),
                host.apps.clone(),
                http.clone(),
            )
            .unwrap(),
        );
        let routes = router(
            host.clone(),
            OAuth::new(accounts.clone())
                .routes()
                .merge(crate::mcp::routes(
                    accounts.clone(),
                    dispatch,
                    ORIGIN.into(),
                )),
        );
        Self {
            host,
            path,
            accounts,
            routes,
            runtime,
            http,
            owner,
            member,
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        login: Option<&Login>,
        origin: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        self.send(
            Request::builder().method(method).uri(path),
            login,
            origin,
            body,
        )
        .await
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        login: Option<&Login>,
        origin: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = request
            .header("host", "runtap.test")
            .header("origin", origin)
            .header("content-type", "application/json");
        if let Some(login) = login {
            request = request.header("cookie", format!("__Host-runtap={}", &*login.cookie));
        }
        let response = self
            .routes
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&body)
                .unwrap_or_else(|_| Value::String(String::from_utf8(body.to_vec()).unwrap())),
        )
    }

    async fn post(&self, path: &str, login: &Login, body: Value) -> (StatusCode, Value) {
        self.request(Method::POST, path, Some(login), ORIGIN, body)
            .await
    }
    async fn authorize(&self, path: &str, login: &Login, mut body: Value) -> (StatusCode, Value) {
        let (status, options) = self
            .request(Method::GET, path, Some(login), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{options}");
        assert_eq!(options["version"].as_str().unwrap().len(), 64);
        assert_eq!(options["configuration"].as_str().unwrap().len(), 64);
        body["version"] = options["version"].clone();
        body["configuration"] = options["configuration"].clone();
        self.post(path, login, body).await
    }
}

impl Login {
    fn enroll(users: &Users, invite: crate::access::users::Invite) -> Self {
        let enrolled = users
            .enroll(&invite.subject, &invite.token, now_secs())
            .unwrap();
        let session = users
            .sign_in(&invite.subject, &enrolled.sign_in_key, now_secs())
            .unwrap();
        let principal = users.browser_principal(&session.token, now_secs()).unwrap();
        Self {
            cookie: session.token,
            principal,
        }
    }
}

async fn get(http: &PublicHttp, url: &Url) -> Value {
    let reply = http
        .request(
            url,
            url.clone(),
            Method::GET,
            HeaderMap::new(),
            Vec::new(),
            16384,
        )
        .await
        .unwrap();
    assert!(
        reply.status.is_success(),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    serde_json::from_slice(&reply.body).unwrap()
}

#[tokio::test]
async fn path_token_registration_binds_only_the_requested_origin_and_prefix() {
    let host = HostFixture::open(PublicHttp::new().unwrap(), None);
    let account = json!({
        "origin":"https://provider.test",
        "label":"Path credential",
        "token":"sensitive-fixture-token",
        "path_prefix":"bot"
    });
    let (status, registered) = host
        .post("/api/accounts", &host.owner, account.clone())
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    assert_eq!(registered["provider"], "https://provider.test#path:bot");
    assert!(!registered.to_string().contains("sensitive-fixture-token"));

    let actor = &host.owner.principal;
    let id = registered["id"].as_str().unwrap();
    let path = format!("/api/accounts/{id}/impact");
    let impact = || host.request(Method::GET, &path, Some(&host.owner), ORIGIN, Value::Null);
    assert_eq!(impact().await.1["unlinked"], true);
    host.accounts.register_app("receiver", actor).unwrap();
    let mut slot = Slot {
        name: "target",
        oauth_origin: None,
        provider: "https://provider.test#path:bot",
        scope: SlotScope::Personal,
        many: false,
    };
    host.accounts
        .link("receiver", actor, &slot, Some(id))
        .unwrap();
    assert_eq!(
        impact().await.1,
        json!({"integrations": [], "schedules": [], "partial": true})
    );
    let remove_if_unused = format!("/api/accounts/{id}?unlinked=true");
    let remove = || {
        host.request(
            Method::DELETE,
            &remove_if_unused,
            Some(&host.owner),
            ORIGIN,
            Value::Null,
        )
    };
    assert_eq!(remove().await.0, StatusCode::CONFLICT);
    assert_eq!(host.accounts.list(actor).unwrap().len(), 1);
    for provider in [
        "https://provider.test",
        "https://provider.test#path:other",
        "https://elsewhere.test#path:bot",
    ] {
        slot.provider = provider;
        assert!(matches!(
            host.accounts.link("receiver", actor, &slot, Some(id)),
            Err(AccountError::Forbidden)
        ));
    }
    for prefix in ["", "/", "../other", "query?x=3"] {
        let mut invalid = account.clone();
        invalid["path_prefix"] = json!(prefix);
        assert_eq!(
            host.post("/api/accounts", &host.owner, invalid).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut invalid_token = account;
    invalid_token["token"] = json!("invalid/path");
    assert_eq!(
        host.post("/api/accounts", &host.owner, invalid_token)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let response = host
        .request(
            Method::PUT,
            &format!("/api/accounts/{id}"),
            Some(&host.owner),
            ORIGIN,
            json!({"token":"invalid/path"}),
        )
        .await;
    assert_eq!(response.0, StatusCode::BAD_REQUEST);
    assert_eq!(host.accounts.list(actor).unwrap().len(), 1);
    slot.provider = "https://provider.test#path:bot";
    host.accounts.link("receiver", actor, &slot, None).unwrap();
    assert_eq!(remove().await.0, StatusCode::NO_CONTENT);
    assert!(host.accounts.list(actor).unwrap().is_empty());
}

#[tokio::test]
async fn hosted_account_editor_requires_registration_owner() {
    let host = HostFixture::open(PublicHttp::new().unwrap(), None);
    host.accounts
        .register_app("ledger", &host.owner.principal)
        .unwrap();
    let (status, registration) = host
        .post(
            "/api/oauth/clients",
            &host.owner,
            json!({
                "name":"Owner's tool",
                "redirect_uri":"http://127.0.0.1:32891/callback",
                "tools":[{"app":"ledger","tool":"read"}],
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registration}");
    let path = format!(
        "/api/oauth/clients/{}/accounts",
        registration["client_id"].as_str().unwrap()
    );
    let empty = json!({"mode":"selected","accounts":[]});
    let update = json!({"revision":"fixture","policy":empty});
    for (method, body) in [(Method::GET, Value::Null), (Method::PUT, update)] {
        let (status, _) = host
            .request(method, &path, Some(&host.member), ORIGIN, body)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, settings) = host
        .request(Method::GET, &path, Some(&host.owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["policy"], json!({"mode":"linked"}));
    let revision = &settings["revision"];
    let saved = json!({"revision":revision,"policy":empty});
    let (status, _) = host
        .request(
            Method::PUT,
            &path,
            Some(&host.owner),
            "https://foreign.invalid",
            saved.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = host
        .request(Method::PUT, &path, Some(&host.owner), ORIGIN, saved)
        .await;
    assert_eq!(status, StatusCode::OK);
    let stale = json!({"revision":revision,"policy":{"mode":"linked"}});
    let (status, _) = host
        .request(Method::PUT, &path, Some(&host.owner), ORIGIN, stale)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, settings) = host
        .request(Method::GET, &path, Some(&host.owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["policy"], empty);
}

#[tokio::test]
async fn connection_owner_can_narrow_scope_with_an_unavailable_tool() {
    use crate::access::{GrantScope, ToolAccess};
    use std::time::Duration;

    let host = HostFixture::open(PublicHttp::new().unwrap(), None);
    let owner = &host.owner.principal;
    let member = &host.member.principal;
    let accounts = &host.accounts;
    let tool = ToolAccess {
        app: "ledger".into(),
        tool: "read".into(),
    };
    accounts.register_app("ledger", owner).unwrap();
    accounts.register_app("archive", member).unwrap();
    accounts
        .set_role("ledger", owner, member, Some(AppRole::User))
        .unwrap();
    let permissions = AgentPermissions {
        subscribe: true,
        ..Default::default()
    };
    let (status, registration) = host
        .post(
            "/api/oauth/clients",
            &host.member,
            json!({
                "name":"Member connection", "redirect_uri":"http://127.0.0.1:32891/callback",
                "tools":[tool, {"app":"archive","tool":"read"}], "permissions":permissions,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registration}");
    let id = registration["client_id"].as_str().unwrap();
    let path = format!("/api/oauth/clients/{id}/scope");
    let audience = "https://runtap.test/mcp";
    let issued = accounts
        .issue_oauth_fixture_grant(member, id, audience, &[])
        .unwrap();
    let actor = accounts
        .authenticate_agent(issued.access.token(), audience, Transport::Http)
        .unwrap();
    assert_eq!(accounts.agent_tools(&actor).unwrap().len(), 2);

    let issued = accounts
        .issue_agent_grant(
            owner,
            audience,
            Transport::Http,
            GrantScope {
                tools: std::slice::from_ref(&tool),
                permissions,
                ..Default::default()
            },
            Duration::from_secs(60),
        )
        .unwrap();
    let independent = accounts
        .authenticate_agent(issued.token(), audience, Transport::Http)
        .unwrap();
    accounts.set_role("ledger", owner, member, None).unwrap();

    let (status, current) = host
        .request(Method::GET, &path, Some(&host.member), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let body = json!({
        "revision":current["revision"], "tools":[tool],
        "events":{"mode":"selected","events":[{"app":"ledger","event":"note.recorded"}]},
    });
    let (status, _) = host
        .request(Method::PUT, &path, Some(&host.owner), ORIGIN, body.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, narrowed) = host
        .request(Method::PUT, &path, Some(&host.member), ORIGIN, body.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");
    assert_eq!(narrowed["suspended_tools"], json!([tool]));
    assert!(accounts.agent_tools(&actor).unwrap().is_empty());
    assert_eq!(
        accounts
            .require_agent_event(&independent, &tool, "note.recorded", false)
            .unwrap(),
        0
    );

    let mut restore = body;
    restore["revision"] = narrowed["revision"].clone();
    restore["restore_tools"] = json!(true);
    let (status, _) = host
        .request(Method::PUT, &path, Some(&host.member), ORIGIN, restore)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[test]
fn same_origin_uses_one_identity_even_when_the_origin_is_explicit() {
    let ids = |allowed: Value| {
        let origin = "https://api.example.com";
        let mut declaration: super::server::OAuthAccount = serde_json::from_value(json!({
            "issuer": "https://id.example.com", "allowedOrigins":allowed, "scopes":["read"],
            "profileEndpoint": "https://api.example.com/user",
        }))
        .unwrap();
        let grant = declaration.prepare(origin).unwrap();
        (grant, declaration.family(origin).unwrap())
    };
    let default = ids(json!([]));
    let single = ids(json!(["https://api.example.com/"]));
    let multiple = ids(json!([
        "https://api.example.com",
        "https://external.example.com"
    ]));
    assert_ne!(default.0, multiple.0);
    assert_ne!(default.1, multiple.1);
    assert_eq!(default, single);
}

#[tokio::test]
async fn administrators_can_share_their_setup_but_only_the_operator_manages_protected_membership() {
    let host = HostFixture::open(PublicHttp::new().unwrap(), None);
    let users = Users::open(host.path.path()).unwrap();
    let operator = &host.owner;
    let admin = |name| {
        Login::enroll(
            &users,
            users
                .invite_member_with_role(&operator.principal, name, true, now_secs())
                .unwrap(),
        )
    };
    let owner = admin("Provider administrator");
    let other = admin("Second administrator");
    let (status, group) = host
        .post("/api/groups", &owner, json!({"name":"Reporting"}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{group}");
    let id = group["id"].as_str().unwrap();
    let membership = format!(
        "/api/groups/{id}/members/{}",
        host.member.principal.subject()
    );
    let path = "/api/provider-oauth/clients";
    let setup = json!({
        "server":{"authorizationEndpoint":"https://accounts.example.com/authorize","tokenEndpoint":"https://accounts.example.com/token"},
        "client":{"label":"Reports","client_id":"test-admin",
            "access":[
                {"resource":"https://reports.example.com","audience":{"type":"groups","groups":[id]}},
                {"resource":"https://private.example.com"}
            ]}
    });
    let (status, created) = host.post(path, &owner, setup).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let key = created["id"].as_str().unwrap();
    let endpoint = format!("{path}/{key}");
    let list = |actor| host.request(Method::GET, path, Some(actor), ORIGIN, Value::Null);
    let add = |actor| host.request(Method::PUT, &membership, Some(actor), ORIGIN, Value::Null);
    let patch = |actor| {
        host.request(
            Method::PATCH,
            &endpoint,
            Some(actor),
            ORIGIN,
            json!({"revision":1,"label":"Reports team"}),
        )
    };
    assert_eq!(list(&host.member).await.1["clients"], json!([]));
    for actor in [&owner, &other] {
        assert_eq!(add(actor).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(add(operator).await.0, StatusCode::NO_CONTENT);
    assert_eq!(
        list(&host.member).await.1["clients"],
        json!([{"id":key,"label":"Reports","can_manage":false}])
    );
    for actor in [operator, &other, &host.member] {
        assert_eq!(patch(actor).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(patch(&owner).await.0, StatusCode::OK);
    let role = format!("/api/members/{}", owner.principal.subject());
    assert_eq!(
        host.request(
            Method::PATCH,
            &role,
            Some(operator),
            ORIGIN,
            json!({"role":"member"})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(list(&host.member).await.1["clients"], json!([]));
    let entry = &list(&owner).await.1["clients"][0];
    assert_eq!(entry["revision"], 3);
    let access = entry["access"].as_array().unwrap();
    assert_eq!(access.len(), 2);
    assert!(
        access
            .iter()
            .all(|item| item["audience"] == json!({"type":"private"}))
    );
    assert_eq!(
        host.request(
            Method::DELETE,
            &membership,
            Some(&other),
            ORIGIN,
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn removing_a_group_retires_only_its_last_permission_and_invalidates_open_forms() {
    let host = HostFixture::open(PublicHttp::new().unwrap(), None);
    let owner = &host.owner;
    let group = |name| host.post("/api/groups", owner, json!({"name": name}));
    let a = group("Research").await.1["id"].as_str().unwrap().to_owned();
    let b = group("Reporting").await.1["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = "/api/provider-oauth/clients";
    let setup = json!({
        "server":{"authorizationEndpoint":"https://accounts.example.com/authorize","tokenEndpoint":"https://accounts.example.com/token"},
        "client":{"label":"Work","client_id":"test-admin","access":[
            {"resource":"https://a.example.com","audience":{"type":"groups","groups":[a]}},
            {"resource":"https://b.example.com","audience":{"type":"groups","groups":[a,b]}},
            {"resource":"https://c.example.com","audience":{"type":"everyone"}}
        ]}
    });
    let (status, created) = host.post(path, owner, setup).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let endpoint = format!("{path}/{}", created["id"].as_str().unwrap());
    let patch = |body| host.request(Method::PATCH, &endpoint, Some(owner), ORIGIN, body);
    let group = format!("/api/groups/{a}");
    let direct = host
        .request(Method::DELETE, &group, Some(owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(direct.0, StatusCode::PRECONDITION_REQUIRED);
    let (status, review) = host
        .request(
            Method::GET,
            &format!("{group}/removal"),
            Some(owner),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        review["access"]["integrations"].as_array().unwrap().len(),
        2
    );
    let request = Request::delete(&group).header("if-match", review["revision"].to_string());
    let remove = host.send(request, Some(owner), ORIGIN, Value::Null).await;
    assert_eq!(remove.0, StatusCode::NO_CONTENT, "{remove:?}");
    let listed = host
        .request(Method::GET, path, Some(owner), ORIGIN, Value::Null)
        .await
        .1;
    let updated = &listed["clients"][0];
    assert_eq!(updated["revision"], 2, "{updated}");
    let access = &updated["access"];
    assert_eq!(access[0]["audience"], json!({"type":"private"}));
    assert_eq!(access[1]["audience"], json!({"type":"groups","groups":[b]}));
    assert_eq!(access[2]["audience"], json!({"type":"everyone"}));
    assert_eq!(
        patch(json!({"revision":1,"access":created["access"]}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        patch(json!({"revision":2,"access":access})).await.0,
        StatusCode::OK
    );
}

fn provider_host() -> (HostFixture, Url) {
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let root = fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture(
        SocketAddr::from(([127, 0, 0, 1], port)),
        Certificate::from_pem(&root).unwrap(),
    );
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
    let host = HostFixture::open(http, Some(Path::new(&assets)));
    let base = Url::parse(&format!("https://remote.runtap.test:{port}/")).unwrap();
    (host, base)
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn reviewed_registration_https_fixture() {
    let (host, base) = provider_host();
    let origin = base.origin().ascii_serialization();
    let related = format!("https://related.runtap.test:{}", base.port().unwrap());
    let issuer = base.join("tenant").unwrap();
    let owner = &host.owner;
    let member = &host.member;
    let path = "/api/provider-oauth/clients";
    let access = "/api/apps/reports/accounts/work/authorize";
    let extra = "/api/apps/archive/accounts/work/authorize";
    for (app, resource, scopes) in [
        ("reports", &origin, vec!["work:read"]),
        ("archive", &related, vec!["work:read", "work:write"]),
        ("crossed", &origin, vec!["work:write"]),
        ("defaults", &related, vec![]),
    ] {
        deploy_custom_app(
            &host,
            app,
            json!({
                "origin": resource, "scope":"personal",
                "oauth": {
                    "issuer": issuer.as_str(), "scopes": scopes,
                    "allowedOrigins":[origin, related],
                    "profileEndpoint": format!("{origin}/custom/profile"),
                }
            }),
        )
        .await;
    }
    let options = |url| host.request(Method::GET, url, Some(member), ORIGIN, Value::Null);
    let callback = options(access).await.1["redirect_uri"].clone();
    let reports = json!({"resource":origin,"scopes":["work:read"],"audience":{"type":"everyone"}});
    let archive = json!({"resource":related,"profile_origin":origin,"scopes":["work:read","work:write"],"audience":{"type":"everyone"}});
    let mut registration = json!({
        "server": {"issuer": issuer.as_str()},
        "reviewed_callback": "https://runtap.test/wrong",
        "client": {
            "label":"Team", "client_id":"custom-client", "client_secret":"custom-fixture-secret",
            "authentication":"client_secret_basic","access":[reports]
        },
    });
    assert_eq!(
        host.post(path, owner, registration.clone()).await.0,
        StatusCode::CONFLICT
    );
    registration["reviewed_callback"] = callback;
    let (status, saved) = host.post(path, owner, registration).await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    let id = saved["id"].as_str().unwrap();
    let item = format!("{path}/{id}");
    let directory = options(access).await.1;
    let offered = &directory["clients"][0];
    assert_eq!(offered["label"], "Team");
    assert_eq!(offered["revision"], 1);
    for field in [
        "client_id",
        "client_secret",
        "audience",
        "scopes",
        "access",
        "profile_origin",
        "resource",
    ] {
        assert!(offered.get(field).is_none());
    }
    assert_eq!(options(extra).await.1["clients"], json!([]));
    let edit = |login, patch| host.request(Method::PATCH, &item, Some(login), ORIGIN, patch);
    let extend = json!({"revision":1,"access":[reports,archive]});
    assert_eq!(edit(member, extend.clone()).await.0, StatusCode::NOT_FOUND);
    for invalid in [
        json!({"revision":1,"access":[]}),
        json!({"revision":1,"access":[{"resource":"http://other.test"}]}),
        json!({"revision":1,"access":[{"resource":origin,"profile_origin":"http://other.test"}]}),
        json!({"revision":1,"access":[{"resource":origin,"scopes":["not a scope"]}]}),
        json!({"revision":1,"access":vec![&reports;17]}),
    ] {
        assert_eq!(edit(owner, invalid).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(options(extra).await.1["clients"], json!([]));
    let (status, revised) = edit(owner, extend.clone()).await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["revision"], 2);
    assert_eq!(edit(owner, extend).await.0, StatusCode::CONFLICT);
    let stale = json!({"label":"Work","client":{"id":id,"revision":1}});
    assert_eq!(
        host.authorize(access, member, stale).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(options(extra).await.1["clients"][0]["id"], id);
    let fresh = json!({"label":"Work","client":{"id":id,"revision":2}});
    assert_eq!(host.authorize(extra, member, fresh).await.0, StatusCode::OK);
    for denied in ["crossed", "defaults"] {
        let path = format!("/api/apps/{denied}/accounts/work/authorize");
        let body = json!({"label":"Work","client":{"id":id,"revision":2}});
        let visible = host
            .request(Method::GET, &path, Some(member), ORIGIN, Value::Null)
            .await
            .1["clients"]
            .as_array()
            .unwrap()
            .len();
        let status = host.authorize(&path, member, body).await.0;
        assert_eq!((visible, status), (0, StatusCode::NOT_FOUND), "{denied}");
    }
    let contract = json!({"revision":2,"access":[reports,
        {"resource":related,"profile_origin":origin,"audience":{"type":"everyone"}}
    ]});
    assert_eq!(edit(owner, contract).await.0, StatusCode::OK);
    assert_eq!(options(extra).await.1["clients"], json!([]));
    assert_eq!(options(access).await.1["clients"][0]["revision"], 3);
    assert_eq!(
        options("/api/apps/defaults/accounts/work/authorize")
            .await
            .1["clients"][0]["revision"],
        3
    );
    let service = "/api/apps/defaults/accounts/work";
    let defaults = json!({"label":"Default grant","client":{"id":id,"revision":3}});
    let (callback, response) =
        consent_for(&host, member, service, defaults.clone(), "implicit_named").await;
    let (status, error) = host.post(&callback, member, response).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("additional permissions"),
        "{error}"
    );
    assert!(host.accounts.list(&member.principal).unwrap().is_empty());
    let (callback, response) = consent_for(&host, member, service, defaults, "implicit").await;
    let (status, account) = host.post(&callback, member, response).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    let target = format!(
        "/api/accounts/{}",
        account["account"]["id"].as_str().unwrap()
    );
    assert_eq!(
        host.request(Method::DELETE, &target, Some(member), ORIGIN, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let narrow = json!({"revision":3,"access":[
        {"resource":related,"scopes":["work:read","work:write"],"audience":{"type":"everyone"}},
        {"resource":related,"profile_origin":origin,"scopes":["work:read"],"audience":{"type":"everyone"}},
        {"resource":related,"profile_origin":origin,"scopes":["work:write"],"audience":{"type":"everyone"}},
        {"resource":related,"profile_origin":origin,"scopes":["work:read","work:write"]}
    ]});
    assert_eq!(edit(owner, narrow).await.0, StatusCode::OK);
    let body = json!({"label":"Work","client":{"id":id,"revision":4}});
    for path in [access, extra] {
        assert_eq!(options(path).await.1["clients"], json!([]));
        assert_eq!(
            host.authorize(path, member, body.clone()).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(host.authorize(extra, owner, body).await.0, StatusCode::OK);
    assert!(host.accounts.list(&member.principal).unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture, runner assets and Chromium"]
async fn team_consent_https_fixture() {
    let node = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE").expect("Chromium driver");
    let (host, base) = provider_host();
    let resource = base.origin().ascii_serialization();
    let (automatic, automatic_base) = provider_host();
    let declaration = json!({
        "origin": resource, "scope":"personal",
        "oauth":{"issuer":automatic_base.join("tenant").unwrap().as_str(),
                 "scopes":["work:read"],"profileEndpoint":format!("{resource}/custom/profile")}
    });
    let source =
        custom_app_source(declaration).replacen("accounts:", "name: \"Auto Inbox\", accounts:", 1);
    deploy_source(&automatic, "auto-inbox", &source).await;
    run_provider_browser(
        &automatic,
        &automatic_base,
        &node,
        json!({"automatic":true}),
    )
    .await;
    assert_eq!(
        automatic
            .accounts
            .list(&automatic.owner.principal)
            .unwrap()
            .len(),
        1
    );
    assert!(
        automatic
            .accounts
            .list(&automatic.member.principal)
            .unwrap()
            .is_empty()
    );
    let users = Users::open(host.path.path()).unwrap();
    let invite = users
        .invite_member(&host.owner.principal, "Morgan", now_secs())
        .unwrap();
    let second = Login::enroll(&users, invite);
    let account = json!({
        "origin": resource, "scope":"personal",
        "oauth": {
            "issuer": base.join("tenant").unwrap().as_str(),
            "allowedOrigins": [resource, format!("https://related.runtap.test:{}", base.port().unwrap())],
            "scopes": ["work:read"],
            "profileEndpoint": format!("{resource}/custom/profile"),
            "clientAuthentication": "client_secret_basic"
        }
    });
    for (app, name) in [("team-inbox", "Team Inbox"), ("team-report", "Report")] {
        let source = custom_app_source(account.clone()).replacen(
            "accounts:",
            &format!("name: {name:?}, accounts:"),
            1,
        );
        deploy_source(&host, app, &source).await;
        host.accounts
            .set_role(
                app,
                &host.owner.principal,
                &second.principal,
                Some(AppRole::User),
            )
            .unwrap();
    }
    run_provider_browser(
        &host,
        &base,
        &node,
        json!({
            "members": [&*host.member.cookie, &*second.cookie],
        }),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the independent HTTPS provider fixture and runner assets"]
async fn custom_https_fixture() {
    let (host, base) = provider_host();
    let resource = base.origin().ascii_serialization();
    let issuer = base.join("tenant").unwrap();
    let owner = &host.owner;
    let member = &host.member;
    let (status, group) = host
        .post("/api/groups", owner, json!({"name":"OAuth users"}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{group}");
    let group = group["id"].as_str().unwrap();
    let membership = format!("/api/groups/{group}/members/{}", member.principal.subject());
    let client_request = json!({
        "server": {"issuer": issuer.as_str()},
        "client": {
            "label": "Fixture OAuth", "client_id": "custom-client",
            "client_secret": "custom-fixture-secret", "authentication": "client_secret_basic",
            "access":[
                {"resource":resource,"scopes":["work:read"],"audience":{"type":"groups","groups":[group]}},
                {"resource":"https://other.example.com","scopes":["work:read"],"audience":{"type":"everyone"}}
            ],
        }
    });
    let clients = "/api/provider-oauth/clients";
    assert_eq!(
        host.post(clients, member, client_request.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    let mut invalid_setup = client_request.clone();
    invalid_setup["server"]["authorizationEndpoint"] =
        json!(base.join("authorize/custom").unwrap().as_str());
    invalid_setup["server"]["tokenEndpoint"] = json!(base.join("token/custom").unwrap().as_str());
    assert_eq!(
        host.post(clients, owner, invalid_setup).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, registry) = host.post(clients, owner, client_request).await;
    assert_eq!(status, StatusCode::CREATED, "{registry}");
    assert!(!registry.to_string().contains("custom-fixture-secret"));
    let id = registry["id"].as_str().unwrap();
    let registry_item = format!("{clients}/{id}");
    for (app, origin, scope) in [
        ("custom-oauth", resource.as_str(), "work:read"),
        ("custom-oauth-peer", resource.as_str(), "work:read"),
        ("custom-oauth-wide", resource.as_str(), "work:write"),
        ("custom-oauth-default", resource.as_str(), ""),
        (
            "custom-oauth-other",
            "https://separate.runtap.test",
            "work:read",
        ),
    ] {
        let declaration = json!({
            "origin": origin, "scope":"personal",
            "oauth": {
                "issuer": issuer.as_str(), "scopes": if scope.is_empty() { vec![] } else { vec![scope] },
                "profileEndpoint": format!("{origin}/custom/profile"),
            },
        });
        deploy_custom_app(&host, app, declaration).await;
    }

    let authorize = "/api/apps/custom-oauth/accounts/work/authorize";
    let options = |app: &str| format!("/api/apps/{app}/accounts/work/authorize");
    for app in [
        "custom-oauth",
        "custom-oauth-peer",
        "custom-oauth-wide",
        "custom-oauth-default",
        "custom-oauth-other",
    ] {
        let (_, directory) = host
            .request(Method::GET, &options(app), Some(owner), ORIGIN, Value::Null)
            .await;
        let expected = usize::from(matches!(app, "custom-oauth" | "custom-oauth-peer"));
        assert_eq!(
            directory["clients"].as_array().unwrap().len(),
            expected,
            "{app}: {directory}"
        );
    }
    for app in [
        "custom-oauth-wide",
        "custom-oauth-default",
        "custom-oauth-other",
    ] {
        assert_eq!(
            host.authorize(
                &options(app),
                owner,
                json!({"label":"Test","client":{"id":id,"revision":1}})
            )
            .await
            .0,
            StatusCode::NOT_FOUND,
        );
    }
    let saved = json!({"label":"Test", "client":{"id":id,"revision":1}});
    let entered = json!({"label":"Member", "client":{"client_id":"public-custom"}});
    let (_, directory) = host
        .request(Method::GET, authorize, Some(member), ORIGIN, Value::Null)
        .await;
    assert_eq!(directory["clients"], json!([]));
    assert_eq!(
        host.authorize(authorize, member, saved.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        host.request(
            Method::PUT,
            &membership,
            Some(owner),
            ORIGIN,
            json!({"include":true})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (stale_path, stale_consent) = custom_consent(&host, member, saved.clone(), "ok").await;
    assert_eq!(
        host.request(
            Method::DELETE,
            &membership,
            Some(owner),
            ORIGIN,
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let request_counts = base.join("requests").unwrap();
    let requests = || get(&host.http, &request_counts);
    let before = requests().await["authorization_code"].clone();
    assert_eq!(
        host.post(&stale_path, member, stale_consent).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(requests().await["authorization_code"], before);
    assert_eq!(
        host.request(Method::PUT, &membership, Some(owner), ORIGIN, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT,
    );
    let (path, response) = custom_consent(&host, member, saved.clone(), "pause_exchange").await;
    let release = base.join("release").unwrap();
    let ((status, result), ()) = tokio::join!(host.post(&path, member, response), async {
        tokio::time::timeout(Duration::from_secs(4), async {
            while requests().await["waiting"] == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("provider received the token exchange");
        assert_eq!(
            host.request(
                Method::DELETE,
                &membership,
                Some(owner),
                ORIGIN,
                Value::Null
            )
            .await
            .0,
            StatusCode::NO_CONTENT,
        );
        get(&host.http, &release).await;
    });
    assert_eq!(status, StatusCode::NOT_FOUND, "{result}");
    assert!(host.accounts.list(&member.principal).unwrap().is_empty());
    assert_eq!(
        host.request(
            Method::PATCH,
            &registry_item,
            Some(member),
            ORIGIN,
            json!({"revision":1,"label":"Changed"})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    let before = requests().await["authorization_code"].clone();
    let (callback, response) = custom_consent(&host, owner, saved.clone(), "ok").await;
    let (other_callback, other_response) = custom_consent(&host, owner, saved.clone(), "ok").await;
    let wrong_callback = format!("/api/provider-oauth/custom/callback/{}", "0".repeat(64));
    assert_eq!(
        host.post(&wrong_callback, owner, response.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        host.post(&callback, member, response.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(requests().await["authorization_code"], before);
    let (status, connected) = host.post(&callback, owner, response.clone()).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    assert_eq!(
        host.post(&callback, owner, response).await.0,
        StatusCode::BAD_REQUEST
    );
    let exchanges = requests().await["authorization_code"].clone();
    assert_eq!(
        host.post(&other_callback, owner, other_response).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(requests().await["authorization_code"], exchanges);
    let account = connected["account"]["id"].as_str().unwrap();
    let link = "/api/apps/custom-oauth/accounts/work";
    assert_eq!(
        host.request(Method::GET, link, Some(owner), ORIGIN, Value::Null)
            .await
            .1["id"],
        account
    );
    assert_eq!(
        host.request(Method::GET, link, Some(member), ORIGIN, Value::Null)
            .await
            .1,
        Value::Null
    );

    let (callback, response) =
        custom_consent(&host, member, entered.clone(), "different_identity").await;
    let (status, connected) = host.post(&callback, member, response).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    assert_ne!(connected["account"]["id"], account);

    let health = format!("{link}/health/{account}");
    let refresh_before_health = requests().await["refresh_token"].as_u64().unwrap();
    let (status, verified) = host.post(&health, owner, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["state"], "healthy");
    assert_eq!(verified["display_name"], "first-fixture-user");
    assert!(requests().await["refresh_token"].as_u64().unwrap() > refresh_before_health);
    let reconnect = json!({"account_id":account,"client":{"id":id,"revision":1}});
    let (path, response) =
        custom_consent(&host, owner, reconnect.clone(), "different_identity").await;
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.request(Method::GET, &health, Some(owner), ORIGIN, Value::Null)
            .await
            .1,
        verified,
    );
    let mut additional = saved.clone();
    additional["add"] = json!(true);
    additional["label"] = json!("Second");
    let (path, response) = custom_consent(&host, owner, additional, "different_identity").await;
    let (status, added) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let other = added["account"]["id"].as_str().unwrap();
    let primary = || host.request(Method::GET, link, Some(owner), ORIGIN, Value::Null);
    assert_eq!(primary().await.1["id"], account);
    let secondary_health = format!("{link}/health/{other}");
    assert_eq!(
        host.post(&secondary_health, owner, Value::Null).await.1["display_name"],
        "second-fixture-user"
    );
    let home = selected_grant(&host, "custom-oauth", "whoami", account);
    let work = selected_grant(&host, "custom-oauth", "whoami", other);
    let (personal, office) = tokio::join!(
        recovery::mcp_call(&host, &home, "custom-oauth.whoami"),
        recovery::mcp_call(&host, &work, "custom-oauth.whoami"),
    );
    assert_eq!(
        personal["result"]["structuredContent"]["sub"], "first-fixture-user",
        "{personal}"
    );
    assert_eq!(
        office["result"]["structuredContent"]["sub"], "second-fixture-user",
        "{office}"
    );
    let mut renew = reconnect.clone();
    renew["add"] = json!(true);
    renew["account_id"] = json!(other);
    renew["expected_link"] = json!(other);
    let (path, response) = custom_consent(&host, owner, renew.clone(), "different_identity").await;
    assert_eq!(host.post(&path, owner, response).await.0, StatusCode::OK);
    assert_eq!(primary().await.1["id"], account);
    let (path, response) = custom_consent(&host, owner, renew, "different_identity").await;
    assert_eq!(
        host.request(
            Method::PUT,
            link,
            Some(owner),
            ORIGIN,
            json!({"unlink":other, "expected_link":account})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::CONFLICT
    );
    let denied = recovery::mcp_call(&host, &work, "custom-oauth.whoami").await;
    assert_eq!(
        denied["error"]["data"]["reason"], "account_outside_connection",
        "{denied}"
    );
    let remaining = recovery::mcp_call(&host, &home, "custom-oauth.whoami").await;
    assert_eq!(
        remaining["result"]["structuredContent"]["sub"],
        "first-fixture-user"
    );
    assert_eq!(primary().await.1["id"], account);
    assert_eq!(
        host.request(
            Method::DELETE,
            &format!("/api/accounts/{other}"),
            Some(owner),
            ORIGIN,
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );

    let (path, response) = custom_consent(&host, owner, reconnect.clone(), "ok").await;
    let (status, reconnected) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{reconnected}");
    assert_eq!(reconnected["account"]["id"], account);
    assert_eq!(
        host.request(Method::GET, &health, Some(owner), ORIGIN, Value::Null)
            .await,
        (StatusCode::OK, Value::Null),
    );

    verify_unlink_during_reconnect(&host, &base, &reconnect).await;

    let (path, mut response) = custom_consent(&host, owner, saved.clone(), "ok").await;
    let before = requests().await["authorization_code"].clone();
    response["iss"] = json!("https://wrong.test");
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(requests().await["authorization_code"], before);
    let (path, mut response) = custom_consent(&host, owner, saved.clone(), "ok").await;
    response.as_object_mut().unwrap().remove("iss");
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(requests().await["authorization_code"], before);
    let (path, response) = custom_consent(&host, owner, saved.clone(), "excess_scope").await;
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(host.accounts.list(&owner.principal).unwrap().len(), 1);

    let (path, response) = custom_consent(&host, owner, saved, "ok").await;
    let (status, revised) = host
        .request(
            Method::PATCH,
            &registry_item,
            Some(owner),
            ORIGIN,
            json!({"revision":1,"client_secret":"custom-fixture-replacement"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["revision"], 2);
    assert_eq!(
        host.post(&path, owner, response).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        host.request(
            Method::PATCH,
            &registry_item,
            Some(owner),
            ORIGIN,
            json!({"revision":1,"label":"Stale edit"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.request(
            Method::DELETE,
            &registry_item,
            Some(owner),
            ORIGIN,
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        host.authorize(authorize, owner, reconnect).await.0,
        StatusCode::NOT_FOUND
    );
    let refresh_before = requests().await["refresh_token"].as_u64().unwrap();
    for (actor, identity) in [
        (owner, "first-fixture-user"),
        (member, "second-fixture-user"),
    ] {
        let (status, value) = host
            .post("/api/apps/custom-oauth/tools/whoami", actor, json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["sub"], identity);
    }
    assert_eq!(requests().await["refresh_token"], refresh_before + 2);
    for file in ["host.sqlite", "host.sqlite-wal"] {
        let data = fs::read(host.path.path().join(file)).unwrap();
        for value in [
            b"custom-fixture-secret".as_slice(),
            b"fixture-access-custom-",
            b"fixture-refresh-",
        ] {
            assert!(!data.windows(value.len()).any(|bytes| bytes == value));
        }
    }
    verify_automatic_and_machine(&host, &base).await;
    if let Some(node) = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE") {
        verify_provider_dashboard(&host, &base, &node, None).await;
    }
}

async fn verify_unlink_during_reconnect(host: &HostFixture, base: &Url, reconnect: &Value) {
    let owner = &host.owner;
    let origin = base.origin().ascii_serialization();
    deploy_custom_app(
        host,
        "multi-consent",
        json!({
            "origin": origin, "scope":"app", "many":true,
            "oauth": {
                "issuer": base.join("tenant").unwrap().as_str(), "scopes":["work:read"],
                "profileEndpoint": format!("{origin}/custom/profile"),
            },
        }),
    )
    .await;
    let slot = "/api/apps/multi-consent/accounts/work";
    let link = |body| host.request(Method::PUT, slot, Some(owner), ORIGIN, body);
    let account = &reconnect["account_id"];
    let mut reviewed = reconnect.clone();
    reviewed["expected_link"] = account.clone();
    let authorize = format!("{slot}/authorize");
    assert_eq!(
        link(json!({"account":account})).await.0,
        StatusCode::NO_CONTENT
    );
    let (status, options) = host
        .request(Method::GET, &authorize, Some(owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut stale = reviewed.clone();
    stale["version"] = options["version"].clone();
    stale["configuration"] = options["configuration"].clone();
    assert_eq!(
        link(json!({"unlink":account})).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        host.post(&authorize, owner, stale.clone()).await.0,
        StatusCode::CONFLICT
    );
    stale["expected_link"] = json!("");
    assert_eq!(host.post(&authorize, owner, stale).await.0, StatusCode::OK);
    for scenario in ["ok", "pause_exchange"] {
        assert_eq!(
            link(json!({"account":account})).await.0,
            StatusCode::NO_CONTENT
        );
        let (path, response) = consent_for(host, owner, slot, reviewed.clone(), scenario).await;
        let unlink = async {
            assert_eq!(
                link(json!({"unlink":account})).await.0,
                StatusCode::NO_CONTENT
            );
        };
        let callback = host.post(&path, owner, response);
        let result = if scenario == "pause_exchange" {
            tokio::join!(callback, async {
                wait_for_provider(host, base).await;
                unlink.await;
                get(&host.http, &base.join("release").unwrap()).await;
            })
            .0
        } else {
            unlink.await;
            callback.await
        };
        assert_eq!(result.0, StatusCode::CONFLICT, "{}", result.1);
        assert_eq!(
            host.request(Method::GET, slot, Some(owner), ORIGIN, Value::Null)
                .await
                .1,
            json!([])
        );
    }
}

#[tokio::test]
#[ignore = "requires independent HTTPS provider fixture and runner assets"]
async fn account_slots_and_health_https_fixture() {
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let ca = fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture(
        ([127, 0, 0, 1], port).into(),
        Certificate::from_pem(&ca).unwrap(),
    );
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let host = HostFixture::open(http, Some(Path::new(&assets)));
    let base = Url::parse(&format!("https://remote.runtap.test:{port}/")).unwrap();
    let origin = base.origin().ascii_serialization();
    let app = "account-slots";
    let tool = "read_accounts";
    let source = format!(
        r#"
        import {{ defineApp }} from '@runtap/sdk';
        const url = "{origin}/account-health";
        const health = async ({{account}}) => {{
            const result = await account.fetch(url);
            if (!result.ok) throw new Error("Provider rejected request");
            return {{displayName: (await result.json()).name}};
        }};
        export default defineApp({{
            accounts: {{
                personal: {{scope:"personal", origin:"{origin}", many:true, health}},
                shared: {{scope:"app", origin:"{origin}", many:true, health}},
                rejected: {{scope:"personal", origin:"{origin}", health}},
                unsafe: {{scope:"personal", origin:"{origin}", health: async ({{account}}) => {{
                    await account.fetch(url, {{method:"POST"}});
                }}}},
            }},
            tools: {{
                {tool}: {{
                    input: {{type:"object"}},
                    readOnly: true,
                    async run(ctx) {{
                        const read = async (slot) => {{
                            const values = await Promise.all((await ctx.accounts(slot)).map(async account => {{
                                const reply = await account.fetch(url);
                                if (!reply.ok) throw new Error("Unusable account");
                                return (await reply.json()).name;
                            }}));
                            return values.sort();
                        }};
                        return {{personal: await read("personal"), shared: await read("shared")}};
                    }},
                }},
            }},
        }});
    "#
    );
    deploy_source(&host, app, &source).await;
    let owner = &host.owner;
    let member = &host.member;
    let mut ids = Vec::new();
    for (actor, name) in [
        (owner, "Owner A"),
        (owner, "Owner B"),
        (member, "Member"),
        (owner, "Rejected"),
        (owner, "Browser"),
    ] {
        let (status, account) = host.post("/api/accounts", actor, json!({
            "origin": origin, "label": name, "token": format!("health-{}", name.replace(' ', "-")),
        })).await;
        assert_eq!(status, StatusCode::CREATED, "{account}");
        ids.push(account["id"].as_str().unwrap().to_owned());
    }
    let link = |actor, slot, body| {
        let host = &host;
        async move {
            host.request(
                Method::PUT,
                &format!("/api/apps/{app}/accounts/{slot}"),
                Some(actor),
                ORIGIN,
                body,
            )
            .await
        }
    };
    for (actor, slot, index) in [
        (owner, "personal", 0),
        (owner, "personal", 1),
        (member, "personal", 2),
        (owner, "shared", 0),
        (owner, "shared", 1),
        (owner, "rejected", 3),
        (owner, "unsafe", 0),
    ] {
        let (status, response) = link(actor, slot, json!({"account":ids[index]})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{response}");
    }
    let lifecycle = host.host.lock_app_lifecycle(app).await;
    let stale = link(
        owner,
        "rejected",
        json!({"account":ids[0], "expected_link":ids[1]}),
    );
    tokio::pin!(stale);
    assert!(futures::poll!(&mut stale).is_pending());
    drop(lifecycle);
    assert_eq!(stale.await.0, StatusCode::CONFLICT);
    assert_eq!(
        link(member, "personal", json!({"account":ids[0]})).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        link(member, "shared", json!({"unlink":ids[0]})).await.0,
        StatusCode::NOT_FOUND
    );
    let path = format!("/api/apps/{app}/tools/{tool}");
    for (actor, personal) in [
        (owner, json!(["Owner A", "Owner B"])),
        (member, json!(["Member"])),
    ] {
        let (status, result) = host.post(&path, actor, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(
            result,
            json!({"personal":personal,"shared":["Owner A","Owner B"]})
        );
    }
    let health = |method, actor, slot, index: usize| {
        let host = &host;
        let account = &ids[index];
        async move {
            host.request(
                method,
                &format!("/api/apps/{app}/accounts/{slot}/health/{account}"),
                Some(actor),
                ORIGIN,
                Value::Null,
            )
            .await
        }
    };
    assert_eq!(
        health(Method::GET, owner, "personal", 0).await,
        (StatusCode::OK, Value::Null)
    );
    let (status, checked) = health(Method::POST, owner, "personal", 0).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["state"], "healthy");
    assert_eq!(checked["display_name"], "Owner A");
    assert_eq!(health(Method::GET, owner, "personal", 0).await.1, checked);
    assert_eq!(
        health(Method::POST, owner, "rejected", 3).await.1["state"],
        "rejected"
    );
    assert_eq!(
        health(Method::POST, owner, "unsafe", 0).await.1["state"],
        "unverified"
    );
    assert_eq!(
        health(Method::POST, member, "shared", 0).await.0,
        StatusCode::NOT_FOUND
    );
    let role = format!("/api/apps/{app}/members/{}", member.principal.subject());
    assert_eq!(
        host.request(
            Method::PUT,
            &role,
            Some(owner),
            ORIGIN,
            json!({"role":"editor"})
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    let (status, _) = host
        .request(
            Method::GET,
            &format!("/api/apps/{app}/accounts/shared"),
            Some(member),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, checked) = health(Method::POST, owner, "shared", 0).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(checked["display_name"], "Owner A");
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            health(method, member, "shared", 0).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        host.request(
            Method::PUT,
            &role,
            Some(owner),
            ORIGIN,
            json!({"role":"user"})
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    let extra = json!({"add":ids[1], "expected_link":ids[3]});
    for _ in 0..2 {
        assert_eq!(
            link(owner, "rejected", extra.clone()).await.0,
            StatusCode::NO_CONTENT,
        );
    }
    let personal_slot = format!("/api/apps/{app}/accounts/rejected");
    let primary = || {
        host.request(
            Method::GET,
            &personal_slot,
            Some(owner),
            ORIGIN,
            Value::Null,
        )
    };
    assert_eq!(primary().await.1["id"], ids[3]);
    let list = format!("{personal_slot}?all=true");
    let choices = |actor| host.request(Method::GET, &list, Some(actor), ORIGIN, Value::Null);
    let links = choices(owner).await.1;
    assert_eq!(links[0]["id"], ids[3]);
    assert_eq!(links[1]["id"], ids[1]);
    assert_eq!(links[1]["alternative"], true);
    assert_eq!(choices(member).await.1, json!([]));
    let (status, checked) = health(Method::POST, owner, "rejected", 1).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["display_name"], "Owner B");
    assert_eq!(
        health(Method::GET, owner, "rejected", 3).await.1["state"],
        "rejected"
    );
    assert_eq!(
        link(
            owner,
            "rejected",
            json!({"default":ids[1], "expected_link":ids[3]})
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    assert_eq!(primary().await.1["id"], ids[1]);
    assert_eq!(link(owner, "rejected", extra).await.0, StatusCode::CONFLICT);
    assert_eq!(
        link(
            owner,
            "rejected",
            json!({"unlink":ids[1], "expected_link":ids[1]})
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    assert_eq!(primary().await.1, Value::Null);
    assert_eq!(choices(owner).await.1[0]["id"], ids[3]);
    assert_eq!(
        link(
            owner,
            "rejected",
            json!({"default":ids[3], "expected_link":""})
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    let attempts = get(&host.http, &base.join("test-account-health").unwrap()).await;
    assert_eq!(attempts["writes"], 0);

    verify_multilink_grant(&host, app, tool, &ids[0]).await;
    if let Some(node) = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE") {
        verify_provider_dashboard(&host, &base, &node, Some(app)).await;
    }

    let slot = Slot {
        name: "personal",
        oauth_origin: None,
        provider: &origin,
        scope: SlotScope::Personal,
        many: true,
    };
    let actor = &owner.principal;
    let caller = Caller::User(actor);
    let snapshot = host
        .accounts
        .with_review_links(app, actor, caller, std::slice::from_ref(&slot), |links| {
            links
                .into_iter()
                .flatten()
                .map(|link| (slot.binding_key(&link.account), link.approval_key))
                .collect()
        })
        .unwrap();
    assert!(
        host.accounts
            .approved_links_current(app, caller, std::slice::from_ref(&slot), &snapshot)
            .unwrap()
    );
    assert_eq!(
        link(owner, "personal", json!({"unlink":ids[1]})).await.0,
        StatusCode::NO_CONTENT
    );
    assert!(
        !host
            .accounts
            .approved_links_current(app, caller, std::slice::from_ref(&slot), &snapshot)
            .unwrap()
    );
    assert_eq!(
        host.post(&path, owner, json!({})).await.1["personal"],
        json!(["Owner A"])
    );
    assert_eq!(
        host.post(&path, member, json!({})).await.1["personal"],
        json!(["Member"])
    );
    assert_eq!(
        host.post(&path, owner, json!({})).await.1["shared"],
        json!(["Owner A", "Owner B"])
    );
    let digest = host.host.apps.active_digest(app).unwrap().unwrap();
    let shifted = source.replace(r#"unsafe: {scope:"personal""#, r#"unsafe: {scope:"app""#);
    assert_ne!(shifted, source);
    replace_source(&host, app, &shifted).await;
    assert_eq!(
        link(
            owner,
            "unsafe",
            json!({"account":ids[0], "expected_link":"", "version":digest})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, current) = host
        .request(
            Method::GET,
            &format!("/api/apps/{app}/accounts/unsafe"),
            Some(owner),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!((status, current), (StatusCode::OK, Value::Null));
    let collapsed = shifted.replace("many:true", "many:false");
    assert_ne!(collapsed, shifted);
    replace_source(&host, app, &collapsed).await;
    let version = host.host.apps.active_digest(app).unwrap().unwrap();
    let destination = format!("/api/apps/{app}/accounts/shared");
    let (status, current) = host
        .request(Method::GET, &destination, Some(owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(current, Value::Null);
    let (status, manifest) = host
        .request(
            Method::GET,
            &format!("/api/apps/{app}/manifest"),
            Some(owner),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(manifest["replacements"], json!(["shared"]));
    let (status, member_manifest) = host
        .request(
            Method::GET,
            &format!("/api/apps/{app}/manifest"),
            Some(member),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(member_manifest.get("replacements").is_none());
    assert_eq!(
        link(
            owner,
            "shared",
            json!({"account":ids[1], "expected_link":"", "version":version})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (status, selected) = host
        .request(Method::GET, &destination, Some(owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(selected["id"], ids[1]);
    println!(
        "Verified personal and shared multi-account links, agent grant and approval pin enforcement, authenticated health metadata, rejected credentials, and blocked health writes through hosted routes and the isolated worker."
    );
}

fn selected_grant(
    host: &HostFixture,
    app: &str,
    tool: &str,
    account: &str,
) -> crate::access::IssuedGrant {
    let audience = format!("{ORIGIN}/mcp");
    let actor = &host.owner.principal;
    let oauth = OAuth::new(host.accounts.clone());
    let client = oauth
        .register_client(
            actor,
            ClientRegistration {
                app_tools: Vec::new(),
                name: "One linked account".into(),
                redirect_uri: "http://127.0.0.1:32891/callback".into(),
                tools: vec![ToolAccess {
                    app: app.into(),
                    tool: tool.into(),
                }],
                permissions: AgentPermissions::default(),
            },
        )
        .unwrap();
    host.accounts
        .replace_oauth_account_policy(
            actor,
            &client,
            &[ConnectionAccount {
                app: app.into(),
                account: account.into(),
            }],
        )
        .unwrap();
    host.accounts
        .issue_oauth_fixture_grant(actor, &client, &audience, &[])
        .unwrap()
        .access
}

async fn verify_multilink_grant(host: &HostFixture, app: &str, tool: &str, account: &str) {
    let grant = selected_grant(host, app, tool, account);
    let agent = host
        .accounts
        .authenticate_agent(grant.token(), &format!("{ORIGIN}/mcp"), Transport::Http)
        .unwrap();
    let actual = host
        .runtime
        .as_ref()
        .unwrap()
        .invoke(app, tool, json!({}), InvokeAs::Agent(agent))
        .await
        .unwrap();
    assert_eq!(
        actual,
        json!({"personal":["Owner A"],"shared":["Owner A","Owner B"]})
    );
}

async fn verify_provider_dashboard(
    host: &HostFixture,
    base: &Url,
    node: &std::ffi::OsStr,
    slots_app: Option<&str>,
) {
    run_provider_browser(host, base, node, json!({"slotsApp": slots_app})).await;
}

async fn run_provider_browser(
    host: &HostFixture,
    base: &Url,
    node: &std::ffi::OsStr,
    mut payload: Value,
) {
    use std::process::Stdio;
    use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let routes = host.routes.clone();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/journeys/provider-oauth/browser.mjs");
    let mut browser = Command::new(node)
        .arg(script)
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    payload["cookie"] = json!(&*host.owner.cookie);
    payload["origin"] = json!(ORIGIN);
    payload["local"] = json!(format!("http://{local}"));
    payload["provider"] = json!(base.origin().ascii_serialization());
    let payload = Zeroizing::new(payload.to_string());
    browser
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .await
        .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(45), browser.wait())
        .await
        .unwrap()
        .unwrap();
    server.abort();
    assert!(outcome.success(), "Chromium fixture failed");
}

async fn verify_automatic_and_machine(host: &HostFixture, base: &Url) {
    let owner = &host.owner;
    let member = &host.member;
    let counts = base.join("requests").unwrap();
    let requests = || get(&host.http, &counts);
    let client_request = json!({"label":"Automatic account","client":{"automatic":true}});
    let primary = "/api/apps/custom-oauth/accounts/work/authorize";
    let (status, reviewed) = host
        .request(Method::GET, primary, Some(owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let mut stale = client_request.clone();
    stale["version"] = reviewed["version"].clone();
    stale["configuration"] = reviewed["configuration"].clone();
    get(
        &host.http,
        &base.join("test-oauth-discovery/registration").unwrap(),
    )
    .await;
    let (status, error) = host.post(primary, owner, stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(requests().await["unreviewed_endpoint"], Value::Null);
    get(
        &host.http,
        &base.join("test-oauth-discovery/original").unwrap(),
    )
    .await;
    let before = requests().await["registration"].as_u64().unwrap();
    assert_eq!(
        host.authorize(
            "/api/apps/custom-oauth-other/accounts/work/authorize",
            owner,
            client_request.clone()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
    );
    assert_eq!(requests().await["registration"], before);
    for (actor, identity) in [
        (owner, "first-fixture-user"),
        (member, "second-fixture-user"),
    ] {
        let scenario = if actor.principal.subject() == owner.principal.subject() {
            "ok"
        } else {
            "different_identity"
        };
        let (callback, response) =
            custom_consent(host, actor, client_request.clone(), scenario).await;
        let (status, account) = host.post(&callback, actor, response).await;
        assert_eq!(status, StatusCode::OK, "{account}");
        let (status, value) = host
            .post("/api/apps/custom-oauth/tools/whoami", actor, json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["sub"], identity);
    }
    let (callback, response) = custom_consent(host, owner, client_request, "ok").await;
    assert_eq!(
        host.post(&callback, owner, response).await.0,
        StatusCode::OK
    );
    assert_eq!(requests().await["registration"], before + 2);
    let (_, directory) = host
        .request(
            Method::GET,
            "/api/provider-oauth/clients",
            Some(owner),
            ORIGIN,
            Value::Null,
        )
        .await;
    let [client] = directory["clients"].as_array().unwrap().as_slice() else {
        panic!("one private automatic client per user");
    };
    assert_eq!(client["automatic"], true);
    assert_eq!(client["access"].as_array().unwrap().len(), 1);
    assert_eq!(client["access"][0]["audience"]["type"], "private");
    let id = client["id"].as_str().unwrap();
    assert_eq!(
        host.request(
            Method::PATCH,
            &format!("/api/provider-oauth/clients/{id}"),
            Some(owner),
            ORIGIN,
            json!({"revision":1,"label":"Cannot edit provider registration"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    let machine = "custom-oauth-machine";
    let resource = base.origin().ascii_serialization();
    deploy_custom_app(host, machine, json!({
        "origin": resource, "scope":"personal",
        "oauth": {
            "grant":"client_credentials", "issuer":base.join("tenant").unwrap().as_str(),
            "scopes":["work:read"], "profileEndpoint":base.join("custom/profile").unwrap().as_str(),
        }
    })).await;
    let path = "/api/apps/custom-oauth-machine/accounts/work/authorize";
    let (_, options) = host
        .request(Method::GET, path, Some(member), ORIGIN, Value::Null)
        .await;
    assert_eq!(options["grant"], "client_credentials");
    assert!(options.get("redirect_uri").is_none());
    assert_eq!(
        host.authorize(
            path,
            member,
            json!({"label":"Machine","client":{"id":id,"revision":1}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        host.authorize(
            path,
            member,
            json!({"label":"Machine","client":{"client_id":"public-custom"}})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let selected_client = json!({
        "client_id":"machine-custom",
        "client_secret":"machine-fixture-secret",
        "authentication":"client_secret_post",
    });
    let old = json!({
        "version":options["version"],
        "configuration":options["configuration"],
        "label":"Service account",
        "client":selected_client,
    });
    let missing_binding =
        json!({"version":options["version"], "label":"Service account", "client":selected_client});
    assert_eq!(
        host.post(path, member, missing_binding).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    get(
        &host.http,
        &base.join("test-oauth-discovery/token").unwrap(),
    )
    .await;
    let (status, error) = host.post(path, member, old).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("review the current endpoints")
    );
    let (_, changed) = host
        .request(Method::GET, path, Some(member), ORIGIN, Value::Null)
        .await;
    assert_eq!(changed["version"], options["version"]);
    assert_ne!(changed["configuration"], options["configuration"]);
    assert!(
        changed["token_endpoint"]
            .as_str()
            .unwrap()
            .ends_with("/changed-token")
    );
    assert_eq!(requests().await["unreviewed_endpoint"], Value::Null);
    get(
        &host.http,
        &base.join("test-oauth-discovery/original").unwrap(),
    )
    .await;
    let before = requests().await["client_credentials"].as_u64().unwrap();
    let (status, account) = host.authorize(path, member, json!({
        "label":"Service account",
        "client":{"client_id":"machine-custom","client_secret":"machine-fixture-secret","authentication":"client_secret_post"},
    })).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    assert!(account.get("authorization_url").is_none());
    assert!(!account.to_string().contains("machine-fixture-secret"));
    let (status, result) = host
        .post(
            "/api/apps/custom-oauth-machine/tools/whoami",
            member,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["sub"], "machine-fixture-user");
    assert_eq!(requests().await["client_credentials"], before + 2);

    let explicit = "custom-oauth-explicit";
    deploy_custom_app(
        host,
        explicit,
        json!({
            "origin": resource, "scope":"personal",
            "oauth": {
                "authorizationEndpoint":base.join("authorize/custom").unwrap().as_str(),
                "tokenEndpoint":base.join("token/custom").unwrap().as_str(),
                "profileEndpoint":base.join("custom/profile").unwrap().as_str(),
                "scopes":["work:read"],
            }
        }),
    )
    .await;
    let path = "/api/apps/custom-oauth-explicit/accounts/work/authorize";
    let (status, authorization) = host
        .authorize(
            path,
            member,
            json!({"label":"Explicit endpoint account","client":{"client_id":"public-custom"}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{authorization}");
    let authorize = Url::parse(authorization["authorization_url"].as_str().unwrap()).unwrap();
    let callback = authorize
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    let callback = Url::parse(&callback).unwrap();
    let issued = get(&host.http, &authorize).await;
    assert!(issued.get("iss").is_some());
    assert_eq!(
        host.post(callback.path(), member, issued).await.0,
        StatusCode::OK
    );
}

async fn deploy_custom_app(host: &HostFixture, app: &str, declaration: Value) {
    deploy_source(host, app, &custom_app_source(declaration)).await;
}

fn custom_app_source(declaration: Value) -> String {
    let origin = declaration["origin"].as_str().unwrap();
    let endpoint = format!("{origin}/custom/profile");
    let run = if declaration["many"] == true {
        r#"const users = await Promise.all((await ctx.accounts("work")).map(async account => {
            const reply = await account.fetch(endpoint);
            if (!reply.ok) throw new Error("Unusable account");
            return (await reply.json()).sub;
        }));
        return users.sort();"#
    } else {
        r#"const reply = await ctx.account("work").fetch(endpoint);
        if (!reply.ok) throw new Error("Unusable account");
        return reply.json();"#
    };
    format!(
        r#"
        import {{ defineApp }} from '@runtap/sdk';
        export default defineApp({{
            accounts: {{ work: {{
                ...{declaration},
                async health({{account}}) {{
                    const reply = await account.fetch("{endpoint}");
                    if (!reply.ok) throw new Error("Unusable account");
                    return {{displayName: (await reply.json()).sub}};
                }},
            }} }},
            tools: {{
                whoami: {{
                    input: {{type:"object"}},
                    async run(ctx) {{
                        const endpoint = "{endpoint}";
                        {run}
                    }},
                }},
            }},
        }});
    "#
    )
}

async fn deploy_source(host: &HostFixture, app: &str, source: &str) {
    let (status, created) = host.post("/api/apps", &host.owner, json!({"id":app})).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    replace_source(host, app, source).await;
    assert_eq!(
        host.request(
            Method::PUT,
            &format!(
                "/api/apps/{app}/members/{}",
                host.member.principal.subject()
            ),
            Some(&host.owner),
            ORIGIN,
            json!({"role":"user"})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

async fn replace_source(host: &HostFixture, app: &str, source: &str) -> Value {
    use base64::engine::general_purpose::STANDARD;
    let path = format!("/api/apps/{app}/source");
    let (status, former) = host
        .request(Method::GET, &path, Some(&host.owner), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{former}");
    let (status, revision) = host
        .request(
            Method::PUT,
            &path,
            Some(&host.owner),
            ORIGIN,
            json!({"revision":former["revision"], "files":[{"path":"app.ts","base64":STANDARD.encode(source)}]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revision}");
    let (status, deployed) = host
        .post(
            &format!("/api/apps/{app}/deploy"),
            &host.owner,
            json!({"revision":revision["revision"]}),
        )
        .await;
    if status == StatusCode::ACCEPTED {
        let (status, result) = host
            .post(
                &format!("/api/apps/{app}/activation-review"),
                &host.owner,
                json!({"token":deployed["review"]["token"]}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
    } else {
        assert_eq!(status, StatusCode::OK, "{deployed}");
    }
    deployed
}

#[tokio::test]
#[ignore = "requires the independent HTTPS provider fixture and runner assets"]
async fn changing_a_shared_api_preserves_each_editors_independent_links() {
    let (host, base) = related_provider_host();
    let owner = &host.owner;
    let member = &host.member;
    let first = base.origin().ascii_serialization();
    let next = format!("https://related.runtap.test:{}", base.port().unwrap());
    let issuer = base.join("tenant").unwrap();
    let app = "team-accounts";
    let link = "/api/apps/team-accounts/accounts/work";
    let read = || host.request(Method::GET, link, Some(owner), ORIGIN, Value::Null);
    let declaration = |origin: &str, scope: &str| {
        json!({
            "origin":origin, "scope":scope, "many":true,
            "oauth":{"issuer":issuer.as_str(),"allowedOrigins":[first,next],"scopes":["work:read"],
                "profileEndpoint":format!("{first}/custom/profile")}
        })
    };
    let source = |origin: &str| custom_app_source(declaration(origin, "app"));
    let who = || host.post("/api/apps/team-accounts/tools/whoami", member, json!({}));
    deploy_source(&host, app, &source(&first)).await;
    host.accounts
        .set_role(
            app,
            &owner.principal,
            &member.principal,
            Some(AppRole::Editor),
        )
        .unwrap();
    let access = |origin: &str| json!({"resource":origin,"profile_origin":first,"scopes":["work:read"],"audience":{"type":"everyone"}});
    let clients = "/api/provider-oauth/clients";
    let (status, saved) = host
        .post(
            clients,
            owner,
            json!({
                "server":{"issuer":issuer.as_str()},
                "client":{"label":"Reports","client_id":"public-custom","access":[access(&first)]},
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    let setup = |revision| json!({"id":saved["id"], "revision":revision});
    let mut ids = Vec::new();
    for (actor, name, scenario) in [
        (owner, "First", "ok"),
        (member, "Second", "different_identity"),
    ] {
        let input = json!({"label":name,"client":setup(1)});
        let (callback, response) = consent_for(&host, actor, link, input, scenario).await;
        let (status, result) = host.post(&callback, actor, response).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        ids.push(result["account"]["id"].clone());
    }
    assert_eq!(read().await.1.as_array().unwrap().len(), 2);
    assert_eq!(
        who().await.1,
        json!(["first-fixture-user", "second-fixture-user"])
    );
    let private = "/api/apps/private/accounts/work";
    deploy_custom_app(&host, "private", declaration(&first, "personal")).await;
    let (callback, response) = consent_for(
        &host,
        owner,
        private,
        json!({"label":"Old","client":setup(1)}),
        "ok",
    )
    .await;
    let (status, former) = host.post(&callback, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{former}");
    replace_source(&host, app, &source(&next)).await;
    assert_eq!(read().await.1, json!([]));
    let path = format!("{clients}/{}", saved["id"].as_str().unwrap());
    let restricted = json!({"revision":1,"access":[access(&next)]});
    assert_eq!(
        host.request(Method::PATCH, &path, Some(owner), ORIGIN, restricted)
            .await
            .0,
        StatusCode::OK
    );
    let renew = json!({"client":setup(2),"account_id":ids[0]});
    let (callback, response) =
        consent_for(&host, owner, link, renew.clone(), "missing_scope").await;
    let omitted = host.post(&callback, owner, response).await.0;
    assert_eq!(who().await.1, json!(["first-fixture-user"]));
    let mut single = declaration(&next, "app");
    single["many"] = json!(false);
    replace_source(&host, app, &custom_app_source(single)).await;
    let (callback, response) = consent_for(&host, owner, link, renew, "ok").await;
    let explicit = host.post(&callback, owner, response).await.0;
    assert_eq!(who().await.1["sub"], "first-fixture-user");
    replace_source(&host, app, &source(&next)).await;
    let visible = read().await.1;
    let (callback, response) = consent_for(
        &host,
        owner,
        link,
        json!({"label":"Third","client":setup(2)}),
        "ok",
    )
    .await;
    let (status, result) = host.post(&callback, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    replace_source(&host, app, &source(&first)).await;
    let restored = read().await.1;
    let kept = restored
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == ids[1]);
    let personal = declaration(&next, "personal");
    replace_source(&host, "private", &custom_app_source(personal.clone())).await;
    let (callback, response) = consent_for(
        &host,
        owner,
        private,
        json!({"label":"New","client":setup(2)}),
        "different_identity",
    )
    .await;
    assert_eq!(
        host.post(&callback, owner, response).await.0,
        StatusCode::OK
    );
    deploy_custom_app(&host, "notes", personal).await;
    let (reuse, _) = host
        .authorize(
            "/api/apps/notes/accounts/work/authorize",
            owner,
            json!({"account_id":former["account"]["id"],"client":setup(2)}),
        )
        .await;
    assert_eq!((reuse, kept), (StatusCode::OK, true));
    assert_eq!(
        (omitted, explicit, kept),
        (StatusCode::OK, StatusCode::OK, true)
    );
    assert_eq!(visible, json!([{"id":ids[0],"label":"First"}]));
    assert_eq!(restored, json!([{"id":ids[1],"label":"Second"}]));
    assert_eq!(who().await.1, json!(["second-fixture-user"]));
    replace_source(&host, app, &source(&next)).await;
    assert_eq!(read().await.1.as_array().unwrap().len(), 2);
}

fn related_provider_host() -> (HostFixture, Url) {
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let root = fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture_with_hosts(
        SocketAddr::from(([127, 0, 0, 1], port)),
        Certificate::from_pem(&root).unwrap(),
        &["remote.runtap.test", "related.runtap.test"],
    );
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
    let host = HostFixture::open(http, Some(Path::new(&assets)));
    let base = Url::parse(&format!("https://remote.runtap.test:{port}/")).unwrap();
    (host, base)
}

#[tokio::test]
#[ignore = "requires the independent HTTPS provider fixture and runner assets"]
async fn scoped_identity_https_fixture() {
    let (host, base) = related_provider_host();
    let port = base.port().unwrap();
    let origin = base.origin().ascii_serialization();
    let related = format!("https://related.runtap.test:{port}");
    for (app, api, scopes) in [
        ("reports", &origin, vec!["work:read"]),
        ("archive", &related, vec!["work:read"]),
        (
            "editor",
            &related,
            vec!["offline", "work:read", "work:write"],
        ),
    ] {
        deploy_custom_app(
            &host,
            app,
            json!({
                "origin": api, "scope":"personal",
                "oauth": {
                    "issuer": base.join("tenant").unwrap().as_str(),
                "authorizationParameters": {"access_type": "offline"},
                "tokenRequestFormat": "json",
                    "tokenRequestScopes": true,
                    "tokenHeaders": {"API-Version": "1"},
                    "allowedOrigins": [related, origin],
                    "scopes": scopes,
                    "optionalScopes": if app == "editor" { vec!["offline"] } else { vec![] },
                    "profileEndpoint": base.join("custom/profile").unwrap().as_str(),
                },
            }),
        )
        .await;
    }

    deploy_custom_app(
        &host,
        "self-origin",
        json!({
            "origin": origin, "scope":"personal",
            "oauth": {
                "issuer": base.join("tenant").unwrap().as_str(),
                "allowedOrigins": [origin, ORIGIN],
                "scopes": ["work:read"],
                "profileEndpoint": format!("{ORIGIN}/profile"),
            },
        }),
    )
    .await;
    assert_eq!(
        host.request(
            Method::GET,
            "/api/apps/self-origin/accounts/work/authorize",
            Some(&host.owner),
            ORIGIN,
            Value::Null
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    let actor = &host.owner;
    let reports = "/api/apps/reports/accounts/work";
    let archive = "/api/apps/archive/accounts/work";
    let editor = "/api/apps/editor/accounts/work";
    let authorize = |link: &str| format!("{link}/authorize");
    let (status, registration) = host
        .post(
            "/api/provider-oauth/clients",
            actor,
            json!({
                "server": {"issuer": base.join("tenant").unwrap().as_str()},
                "client": {
                    "label": "Reports client", "client_id": "public-custom",
                    "access": [
                      {"resource":origin,"scopes":["work:read","work:write","offline"]},
                      {"resource":related,"profile_origin":origin,"scopes":["work:read","work:write","offline"]}
                    ],
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registration}");
    let client = json!({"id":registration["id"], "revision":registration["revision"]});
    let new_account = json!({"label": "Reports", "client": client});
    assert_eq!(
        host.request(
            Method::POST,
            &authorize(reports),
            Some(actor),
            "https://foreign.test",
            new_account.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        host.request(
            Method::POST,
            &authorize(reports),
            None,
            ORIGIN,
            new_account.clone()
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (callback, response) = consent_for(&host, actor, reports, new_account.clone(), "ok").await;
    host.accounts
        .provider_oauth
        .pending
        .lock()
        .unwrap()
        .get_mut(&digest(response["state"].as_str().unwrap().as_bytes()))
        .unwrap()
        .issued -= FLOW_TTL;
    assert_eq!(
        host.post(&callback, actor, response).await.0,
        StatusCode::BAD_REQUEST
    );
    let (callback, response) =
        consent_for(&host, actor, reports, new_account, "pause_refresh").await;
    let (status, connected) = host.post(&callback, actor, response).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    let account = connected["account"]["id"].as_str().unwrap();
    let link_account = json!({"account":account});
    assert_eq!(
        host.request(
            Method::PUT,
            archive,
            Some(actor),
            ORIGIN,
            link_account.clone()
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        host.request(Method::PUT, editor, Some(actor), ORIGIN, link_account)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (_, options) = host
        .request(
            Method::GET,
            &authorize(editor),
            Some(actor),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(options["accounts"][0]["id"], account);
    assert_eq!(options["clients"][0]["id"], registration["id"]);
    let incremental = json!({"account_id":account,"client":client});
    for (scenario, expected) in [
        ("different_identity", StatusCode::CONFLICT),
        ("redirect", StatusCode::BAD_REQUEST),
        ("denied", StatusCode::BAD_REQUEST),
        ("unavailable", StatusCode::BAD_GATEWAY),
        ("wrong_type", StatusCode::BAD_REQUEST),
        ("missing_scope", StatusCode::BAD_REQUEST),
        ("wrong_scope", StatusCode::BAD_REQUEST),
        ("ok", StatusCode::OK),
    ] {
        let (callback, response) =
            consent_for(&host, actor, editor, incremental.clone(), scenario).await;
        let (status, result) = host.post(&callback, actor, response).await;
        assert_eq!(status, expected, "{result}");
        if status.is_success() {
            assert_eq!(result["account"]["id"], account);
            assert_eq!(result["account"]["grants"].as_array().unwrap().len(), 2);
        }
    }

    let read_scope = Slot {
        name: "work",
        oauth_origin: Some(&origin),
        provider: connected["account"]["grants"][0].as_str().unwrap(),
        scope: SlotScope::Personal,
        many: false,
    };
    let caller = Caller::User(&actor.principal);
    let resolve =
        host.accounts
            .resolve_for_broker(&host.http, "reports", caller, &read_scope, None, None);
    let relink = async {
        wait_for_provider(&host, &base).await;
        assert_eq!(
            host.request(
                Method::PUT,
                reports,
                Some(actor),
                ORIGIN,
                json!({"account":null})
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        get(&host.http, &base.join("release").unwrap()).await;
    };
    let (result, ()) = tokio::join!(resolve, relink);
    assert!(matches!(result, Err(AccountError::MissingLink)));

    let (callback, response) =
        consent_for(&host, actor, reports, incremental, "pause_refresh").await;
    assert_eq!(
        host.post(&callback, actor, response).await.0,
        StatusCode::OK
    );
    let mut canceled = Box::pin(host.accounts.resolve_for_broker(
        &host.http,
        "reports",
        caller,
        &read_scope,
        None,
        None,
    ));
    tokio::select! {
        _ = &mut canceled => panic!("refresh should wait for fixture release"),
        () = wait_for_provider(&host, &base) => {},
    }
    drop(canceled);
    let release_token = async {
        get(&host.http, &base.join("release").unwrap()).await;
    };
    tokio::join!(host.accounts.wait_for_provider_requests(), release_token);
    let resolved = host
        .accounts
        .resolve_for_broker(&host.http, "reports", caller, &read_scope, None, None)
        .await
        .unwrap();
    let reopened = Arc::new(Accounts::open(host.path.path()).unwrap());
    reopened.unlock(VaultKey::new(Zeroizing::new(KEY))).unwrap();
    let reopened = reopened
        .resolve_for_broker(&host.http, "reports", caller, &read_scope, None, None)
        .await
        .unwrap();
    assert_eq!(reopened.broker_secret(), resolved.broker_secret());
    let (status, result) = host
        .post("/api/apps/reports/tools/whoami", actor, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["scope"], "work:read");
    for (app, scopes) in [("archive", "work:read"), ("editor", "work:read work:write")] {
        let (status, result) = host
            .post(&format!("/api/apps/{app}/tools/whoami"), actor, json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["scope"], scopes);
        assert_eq!(result["sub"], "first-fixture-user");
    }

    let narrow = json!({"revision":1,"access":[{"resource":origin,"scopes":["work:read"]}]});
    let path = format!(
        "/api/provider-oauth/clients/{}",
        registration["id"].as_str().unwrap()
    );
    assert_eq!(
        host.request(Method::PATCH, &path, Some(actor), ORIGIN, narrow)
            .await
            .0,
        StatusCode::OK
    );
    let limited = json!({"id":registration["id"], "revision":2});
    let connect = |body| consent_for(&host, actor, reports, body, "ok");
    let refresh = json!({"account_id":account,"client":limited});
    let (status, error) = host
        .authorize(&authorize(reports), actor, refresh.clone())
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a known conflict should stop before sign-in"
    );
    assert!(error.get("authorization_url").is_none());
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("separate account")
    );
    let change = |id| {
        host.request(
            Method::PUT,
            archive,
            Some(actor),
            ORIGIN,
            json!({"account":id}),
        )
    };
    assert_eq!(change(None).await.0, StatusCode::NO_CONTENT);
    let (callback, response) = connect(refresh).await;
    assert_eq!(change(Some(account)).await.0, StatusCode::NO_CONTENT);
    let reconnect = host.post(&callback, actor, response).await;
    let (status, result) = host
        .post("/api/apps/archive/tools/whoami", actor, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["scope"], "work:read");
    let (callback, response) = connect(json!({"label":"Reports only","client":limited})).await;
    let (status, issued) = host.post(&callback, actor, response).await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    let other = json!({"account":issued["account"]["id"]});
    let link = host
        .request(Method::PUT, archive, Some(actor), ORIGIN, other)
        .await;
    assert_eq!(
        (reconnect.0, link.0),
        (StatusCode::CONFLICT, StatusCode::NOT_FOUND)
    );
    let restricted = host
        .request(
            Method::GET,
            &authorize(archive),
            Some(actor),
            ORIGIN,
            Value::Null,
        )
        .await
        .1;
    let candidate = restricted["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == issued["account"]["id"])
        .unwrap();
    assert!(candidate.get("grants").is_none());
    let delete = format!(
        "/api/accounts/{}",
        issued["account"]["id"].as_str().unwrap()
    );
    assert_eq!(
        host.request(Method::DELETE, &delete, Some(actor), ORIGIN, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let restore = json!({"revision":2,"access":registration["access"]});
    assert_eq!(
        host.request(Method::PATCH, &path, Some(actor), ORIGIN, restore)
            .await
            .0,
        StatusCode::OK
    );

    let client = json!({"id":registration["id"], "revision":3});
    let archive_declaration = json!({
        "origin": related, "scope":"personal",
        "oauth": {
            "issuer": base.join("tenant").unwrap().as_str(),
            "authorizationParameters": {"access_type": "offline"},
            "tokenRequestFormat": "json",
            "tokenRequestScopes": true,
            "tokenHeaders": {"API-Version": "1"},
            "allowedOrigins": [related, origin],
            "scopes": ["offline", "work:read", "work:write"],
            "optionalScopes": ["offline"],
            "profileEndpoint": base.join("custom/profile").unwrap().as_str(),
        },
    });
    let archive_options = authorize(archive);
    let (status, reviewed) = host
        .request(
            Method::GET,
            &archive_options,
            Some(actor),
            ORIGIN,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["origin"], related);
    assert_eq!(reviewed["scopes"], json!(["work:read"]));
    let updated = custom_app_source(archive_declaration);
    let review = replace_source(&host, "archive", &updated).await;
    assert_eq!(
        review["review"]["changes"][0]["before"],
        format!("personal access at {related} with OAuth scopes work:read")
    );
    assert_eq!(
        review["review"]["changes"][0]["after"],
        format!("personal access at {related} with OAuth scopes offline, work:read, work:write")
    );
    assert_eq!(
        host.request(Method::GET, archive, Some(actor), ORIGIN, Value::Null)
            .await
            .1,
        Value::Null
    );
    let stale = json!({"version": reviewed["version"], "configuration": reviewed["configuration"], "account_id": account, "client": client});
    let (status, error) = host.post(&archive_options, actor, stale).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("review the current permissions")
    );
    let (status, _) = host
        .post(
            &archive_options,
            actor,
            json!({
                "account_id": account, "client": client,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(host.accounts.list(&actor.principal).unwrap().len(), 1);
    if let Some(node) = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE") {
        deploy_source(&host, "path-credential", &format!(r#"
            import {{ defineApp }} from '@runtap/sdk';
            export default defineApp({{
                accounts: {{ provider: {{ scope: "personal", origin: "{origin}", authorization: "path:bot" }} }},
                tools: {{
                    identify: {{ input: {{type:"object"}}, async run(ctx) {{
                        return (await ctx.account("provider").fetch("{origin}/path-token")).json();
                    }} }},
                }},
            }});
        "#)).await;
        verify_provider_dashboard(&host, &base, &node, Some("path-credential")).await;
    }
}

async fn custom_consent(
    host: &HostFixture,
    actor: &Login,
    input: Value,
    scenario: &str,
) -> (String, Value) {
    consent_for(
        host,
        actor,
        "/api/apps/custom-oauth/accounts/work",
        input,
        scenario,
    )
    .await
}

async fn consent_for(
    host: &HostFixture,
    actor: &Login,
    link: &str,
    input: Value,
    scenario: &str,
) -> (String, Value) {
    let (status, authorization) = host
        .authorize(&format!("{link}/authorize"), actor, input)
        .await;
    assert_eq!(status, StatusCode::OK, "{authorization}");
    let mut authorize = Url::parse(authorization["authorization_url"].as_str().unwrap()).unwrap();
    let callback = authorize
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    let callback = Url::parse(&callback).unwrap();
    authorize
        .query_pairs_mut()
        .append_pair("scenario", scenario);
    (callback.path().into(), get(&host.http, &authorize).await)
}

async fn wait_for_provider(host: &HostFixture, base: &Url) {
    let requests = base.join("requests").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while get(&host.http, &requests).await["waiting"] != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
