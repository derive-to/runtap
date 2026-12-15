use std::{fs, net::SocketAddr, os::unix::fs::PermissionsExt, process::Command, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use reqwest::Certificate;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use crate::{
    access::{
        Accounts,
        oauth::OAuth,
        users::{User, UserError, UserRole, Users, now_secs},
    },
    mcp,
    service::{Profile, hosted_test_state, router},
};

use super::*;

fn operator(users: &Users) -> User {
    let now = now_secs();
    let invite = users.provision_operator("Operator", now).unwrap();
    users
        .enroll(&invite.subject, &invite.token, now)
        .unwrap()
        .user
}

fn employee(issuer: &str, subject: &str, email: &str) -> CompanyIdentity {
    CompanyIdentity {
        issuer: issuer.into(),
        subject: subject.into(),
        email: email.into(),
    }
}

#[test]
fn company_identity_is_stable_separate_from_manual_users_and_revocable() {
    let directory = tempfile::tempdir().unwrap();
    let users = Users::open(directory.path()).unwrap();
    let operator = operator(&users);
    let password = users
        .invite_member(&operator.principal(), "employee@example.test", now_secs())
        .unwrap();
    users
        .enroll(&password.subject, &password.token, now_secs())
        .unwrap();
    let sign_company = |issuer, subject, email| {
        users.sign_in_company(employee(issuer, subject, email), now_secs())
    };
    let session =
        sign_company("https://company.test", "opaque-id", "employee@example.test").unwrap();
    assert_ne!(session.user.id, password.subject);
    assert_eq!(session.user.role, UserRole::Member);
    assert_eq!(
        users.authenticate(&session.token, now_secs()).unwrap(),
        session.user
    );
    let renamed =
        sign_company("https://company.test", "opaque-id", "renamed@example.test").unwrap();
    assert_eq!(renamed.user.id, session.user.id);
    let different = sign_company(
        "https://other-company.test",
        "opaque-id",
        "employee@example.test",
    )
    .unwrap();
    assert_ne!(different.user.id, session.user.id);
    assert!(matches!(
        users.reset_member_sign_in(&operator.principal(), &session.user.id, now_secs()),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.renew_member_invite(&operator.principal(), &session.user.id, None, now_secs()),
        Err(UserError::Denied)
    ));
    users
        .revoke_member(&operator.principal(), &session.user.id, now_secs())
        .unwrap();
    assert!(matches!(
        users.authenticate(&session.token, now_secs()),
        Err(UserError::Denied)
    ));
    let reopened = Users::open(directory.path()).unwrap();
    assert!(matches!(
        reopened.sign_in_company(
            employee("https://company.test", "opaque-id", "renamed@example.test"),
            now_secs()
        ),
        Err(UserError::Denied)
    ));
    assert!(reopened.active_user(&session.user.id).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the independent HTTPS OIDC provider and Chromium"]
async fn oidc_provider_and_chromium() {
    let port = std::env::var("RUNTAP_SSO_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let root = fs::read(std::env::var_os("RUNTAP_SSO_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture_with_hosts(
        SocketAddr::from(([127, 0, 0, 1], port)),
        Certificate::from_pem(&root).unwrap(),
        &["remote.runtap.test", "runtap.test"],
    );
    let provider = format!("https://remote.runtap.test:{port}");
    let origin = format!("https://runtap.test:{port}");
    let issuer = format!("{provider}/company");
    let config = Configuration::new(
        issuer.clone(),
        "fixture-company".into(),
        Zeroizing::new("fixture-secret".into()),
        "example.test".into(),
        None,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let profile = Profile::open(Some(directory.path().into())).unwrap();
    let accounts = Arc::new(Accounts::open(directory.path()).unwrap());
    let mut users = Users::open(directory.path()).unwrap();
    users.company_sso = CompanySso::new(Some(config));
    let users = Arc::new(users);
    let sso = &users.company_sso;
    select_scenario(&http, &provider, "bad-discovery").await;
    assert!(matches!(
        sso.start(&http, &origin, "/apps".into()).await,
        Err(Error::Unavailable)
    ));
    for scenario in [
        "wrong-issuer",
        "issuer-array",
        "wrong-audience",
        "extra-audience",
        "wrong-nonce",
        "unverified",
        "subdomain",
        "suffix",
        "expired",
        "unknown-key",
        "bad-signature",
        "bad-algorithm",
    ] {
        let flow = begin(sso, &http, &origin, &provider, scenario).await;
        assert!(
            matches!(
                sso.finish(
                    &http,
                    &flow.state,
                    &flow.cookie,
                    Some(flow.code),
                    Some(&issuer)
                )
                .await,
                Err(Error::Rejected)
            ),
            "{scenario}"
        );
    }

    let flow = begin(sso, &http, &origin, &provider, "success").await;
    let wrong = random_secret().unwrap();
    assert!(matches!(
        sso.finish(
            &http,
            &flow.state,
            &wrong,
            Some(flow.code.clone()),
            Some(&issuer)
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        sso.finish(
            &http,
            &flow.state,
            &flow.cookie,
            Some(flow.code.clone()),
            Some(&provider)
        )
        .await,
        Err(Error::Invalid)
    ));
    let (employee, _) = sso
        .finish(
            &http,
            &flow.state,
            &flow.cookie,
            Some(flow.code.clone()),
            Some(&issuer),
        )
        .await
        .unwrap();
    let employee = users.sign_in_company(employee, now_secs()).unwrap();
    assert_eq!(employee.user.label, "employee@example.test");
    assert!(matches!(
        sso.finish(
            &http,
            &flow.state,
            &flow.cookie,
            Some(flow.code),
            Some(&issuer)
        )
        .await,
        Err(Error::Invalid)
    ));
    let next = begin(sso, &http, &origin, &provider, "new-email").await;
    let (changed, _) = sso
        .finish(
            &http,
            &next.state,
            &next.cookie,
            Some(next.code),
            Some(&issuer),
        )
        .await
        .unwrap();
    assert_eq!(changed.email, "renamed@example.test");
    assert_eq!(
        users.sign_in_company(changed, now_secs()).unwrap().user.id,
        employee.user.id
    );
    let expired = begin(sso, &http, &origin, &provider, "success").await;
    sso.pending
        .lock()
        .unwrap()
        .get_mut(&digest(expired.state.as_bytes()))
        .unwrap()
        .started -= LIFETIME;
    assert!(matches!(
        sso.finish(
            &http,
            &expired.state,
            &expired.cookie,
            Some(expired.code),
            Some(&issuer)
        )
        .await,
        Err(Error::Invalid)
    ));

    let registered_post = Configuration::new(
        issuer.clone(),
        "fixture-company".into(),
        Zeroizing::new("fixture-secret".into()),
        "example.test".into(),
        Some(oidc::Authentication::Body),
    )
    .unwrap();
    let registered_post = CompanySso::new(Some(registered_post));
    let flow = begin(
        &registered_post,
        &http,
        &origin,
        &provider,
        "registered-post",
    )
    .await;
    assert!(
        registered_post
            .finish(
                &http,
                &flow.state,
                &flow.cookie,
                Some(flow.code),
                Some(&issuer)
            )
            .await
            .is_ok()
    );

    let now = now_secs();
    let invite = users.provision_operator("Operator", now).unwrap();
    let enrollment = users.enroll(&invite.subject, &invite.token, now).unwrap();
    let admin = users
        .sign_in(&invite.subject, &enrollment.sign_in_key, now)
        .unwrap();
    let company = users
        .sign_in_company(
            CompanyIdentity {
                issuer: issuer.clone(),
                subject: "browser-employee".into(),
                email: "employee@example.test".into(),
            },
            now,
        )
        .unwrap();
    accounts
        .register_app("company-ledger", &admin.user.principal())
        .unwrap();
    let jobs = crate::jobs::JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
    let mut state = hosted_test_state(
        profile,
        accounts.clone(),
        users.clone(),
        http.clone(),
        None,
        &origin,
    );
    Arc::get_mut(&mut state).unwrap().jobs = Some(jobs);
    state.apps.create("company-ledger").unwrap();
    let dispatch = Arc::new(mcp::PublishedTools::for_host(&state).unwrap());
    let routes = router(
        state,
        mcp::routes(accounts.clone(), dispatch, origin.as_str().into())
            .merge(OAuth::new(accounts.clone()).routes()),
    );
    rusqlite::Connection::open(directory.path().join("host.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO mcp_approvals(id,owner,grant_id,app,tool,version,input,state,created_at)
             VALUES(?1,?2,'','company-ledger','record','v1','{}','waiting',unixepoch()*1000)",
            rusqlite::params!["a".repeat(64), company.user.id],
        )
        .unwrap();
    let request = |method: Method, path: &str, body: Value| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("runtap.test:{port}"))
            .header("origin", &origin)
            .header("cookie", format!("__Host-runtap={}", admin.token.as_str()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let members = routes
        .clone()
        .oneshot(request(Method::GET, "/api/members", Value::Null))
        .await
        .unwrap();
    assert_eq!(members.status(), StatusCode::OK);
    let members: Value =
        serde_json::from_slice(&to_bytes(members.into_body(), 16_384).await.unwrap()).unwrap();
    assert!(
        members
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == company.user.id && entry["active"] == true)
    );
    let group = routes
        .clone()
        .oneshot(request(
            Method::POST,
            "/api/groups",
            json!({"name":"Company readers"}),
        ))
        .await
        .unwrap();
    assert_eq!(group.status(), StatusCode::CREATED);
    let group: Value =
        serde_json::from_slice(&to_bytes(group.into_body(), 16_384).await.unwrap()).unwrap();
    let group_id = group["id"].as_str().unwrap();
    let membership = format!("/api/groups/{group_id}/members/{}", company.user.id);
    let role = format!("/api/apps/company-ledger/groups/{group_id}");
    for (path, body) in [(&membership, Value::Null), (&role, json!({"role":"user"}))] {
        let saved = routes
            .clone()
            .oneshot(request(Method::PUT, path, body))
            .await
            .unwrap();
        assert_eq!(saved.status(), StatusCode::NO_CONTENT);
    }

    let request = Request::post("/api/sso/start")
        .header("host", format!("runtap.test:{port}"))
        .header("origin", "https://unrelated.test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        routes.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        accounts
            .can_run_personal_job("company-ledger", &company.user.principal())
            .unwrap()
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::write(
        std::env::var_os("RUNTAP_SSO_FIXTURE_BACKEND").unwrap(),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    select_scenario(&http, &provider, "browser").await;
    let result = tokio::task::spawn_blocking(move || {
        let websocket = Command::new("node")
            .args(["-p", "typeof WebSocket"])
            .output()
            .unwrap();
        let mut node = Command::new("node");
        if websocket.stdout != b"function\n" {
            node.arg("--experimental-websocket");
        }
        node.arg("tests/journeys/sso/chromium.mjs")
            .arg(origin)
            .arg(std::env::var_os("RUNTAP_TEST_CHROMIUM").unwrap())
            .arg(std::env::var_os("RUNTAP_SSO_FIXTURE_CERT_SPKI").unwrap())
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    server.abort();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    print!("{}", String::from_utf8_lossy(&result.stdout));
}

struct Consent {
    state: String,
    code: Zeroizing<String>,
    cookie: Zeroizing<String>,
}

async fn begin(
    sso: &CompanySso,
    http: &PublicHttp,
    origin: &str,
    provider: &str,
    scenario: &str,
) -> Consent {
    select_scenario(http, provider, scenario).await;
    let (destination, state, cookie) = sso.start(http, origin, "/apps".into()).await.unwrap();
    let response = http.client().get(destination).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let callback = Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let values: HashMap<_, _> = callback.query_pairs().collect();
    assert_eq!(values["state"], state);
    Consent {
        state,
        code: Zeroizing::new(values["code"].to_string()),
        cookie,
    }
}

async fn select_scenario(http: &PublicHttp, base: &str, scenario: &str) {
    let response = http
        .client()
        .get(format!("{base}/fixture/scenario?mode={scenario}"))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
}
