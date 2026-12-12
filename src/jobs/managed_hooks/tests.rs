use std::{path::Path, sync::Arc};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tower::ServiceExt;
use zeroize::Zeroizing;

use crate::{
    access::{
        Accounts, AgentPermissions, GrantScope, Principal, ToolAccess, Transport, VaultKey,
        oauth::resource,
        users::{Users, now_secs},
    },
    jobs::JobStore,
    mcp::{self, PublishedTools},
    net::PublicHttp,
    service::{Profile, hosted_test_state, router},
};

const APP: &str = "/api/apps/managed-fixture";
const HOOKS: &str = "/api/apps/managed-fixture/managed-webhooks";

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    session: Option<&str>,
    body: &str,
    signature: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "runtap.test")
        .header("origin", "https://runtap.test")
        .header("content-type", "application/json");
    if let Some(session) = session {
        request = request.header("cookie", format!("__Host-runtap={session}"));
    }
    if let Some(signature) = signature {
        request = request.header("x-fixture-signature", signature);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let result =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
    (status, result)
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    session: &str,
    body: Value,
    expected: StatusCode,
) -> Value {
    let (status, result) = request(app, method, path, Some(session), &body.to_string(), None).await;
    assert_eq!(status, expected, "{path}: {result}");
    result
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires approved runner assets and the local HTTPS provider fixture"]
async fn managed_provider_webhook_registers_retries_and_handles_signed_delivery() {
    let assets = std::env::var("RUNTAP_TEST_ASSETS").unwrap();
    let port: u16 = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let ca = std::fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture(
        ([127, 0, 0, 1], port).into(),
        reqwest::Certificate::from_pem(&ca).unwrap(),
    );
    let provider = format!("https://remote.runtap.test:{port}");
    let path = tempfile::tempdir().unwrap();
    let profile = Profile::open(Some(path.path().join("profile"))).unwrap();
    let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([12; 32])))
        .unwrap();
    let users = Arc::new(Users::open(profile.dir()).unwrap());
    let invitation = users.provision_operator("Owner", now_secs()).unwrap();
    let owner = users
        .enroll(&invitation.subject, &invitation.token, now_secs())
        .unwrap();
    let session = users
        .sign_in(&invitation.subject, &owner.sign_in_key, now_secs())
        .unwrap()
        .token;
    let principal = Principal::new(invitation.subject.clone());
    let invite = users
        .invite_member(&principal, "Member", now_secs())
        .unwrap();
    let member = users
        .enroll(&invite.subject, &invite.token, now_secs())
        .unwrap();
    let member = users
        .sign_in(&invite.subject, &member.sign_in_key, now_secs())
        .unwrap()
        .token;
    let store = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
    let mut host = hosted_test_state(
        profile,
        accounts,
        users,
        http.clone(),
        Some(Path::new(&assets)),
        "https://runtap.test",
    );
    let mutable = Arc::get_mut(&mut host).unwrap();
    mutable.jobs = Some(store.clone());
    mutable.runtime = mutable
        .runtime
        .take()
        .map(|runtime| runtime.with_jobs(Some(store)));
    let dispatch = Arc::new(
        PublishedTools::new(
            host.profile_dir(),
            host.accounts.clone(),
            host.runtime.clone(),
            host.jobs.clone(),
            host.remote.clone(),
            host.apps.clone(),
            http.clone(),
        )
        .unwrap(),
    );
    let event_db = host.profile_dir().join("events.sqlite");
    let app_store = host.apps.clone();
    let app = router(
        host.clone(),
        mcp::routes(
            host.accounts.clone(),
            dispatch.clone(),
            Arc::from(host.origin()),
        ),
    );
    let receiver = format!("{provider}/test-mcp-events");
    let secret = format!("whsec_{}", STANDARD.encode([11; 32]));
    assert!(
        http.client()
            .post(format!("{provider}/test-mcp-event-keys"))
            .json(&json!({"keys":[secret]}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    call(
        &app,
        Method::POST,
        "/api/apps",
        &session,
        json!({"id":"managed-fixture"}),
        StatusCode::CREATED,
    )
    .await;
    let source = include_str!("../../../tests/fixtures/managed-webhook.ts")
        .replace("FIXTURE_PORT", &port.to_string());
    let saved = call(
        &app,
        Method::PUT,
        &format!("{APP}/source"),
        &session,
        json!({"files":[{"path":"app.ts","base64":STANDARD.encode(&source)}]}),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        Method::POST,
        &format!("{APP}/deploy"),
        &session,
        saved.clone(),
        StatusCode::OK,
    )
    .await;
    call(
        &app,
        Method::PUT,
        &format!("{APP}/members/{}", invite.subject),
        &session,
        json!({"role":"user"}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let account = call(
        &app,
        Method::POST,
        "/api/accounts",
        &session,
        json!({"origin":provider,"label":"Fixture source","token":"managed-fixture-token"}),
        StatusCode::CREATED,
    )
    .await;
    call(
        &app,
        Method::PUT,
        &format!("{APP}/accounts/service"),
        &session,
        json!({"account":account["id"]}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let pending = call(
        &app,
        Method::POST,
        HOOKS,
        &session,
        json!({"name":"events","config":{"project":"example"}}),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(pending["status"], "register_failed");
    assert!(pending.get("secret").is_none());
    let id = pending["id"].as_str().unwrap();
    let control = format!("{HOOKS}/{id}");
    assert_eq!(
        request(&app, Method::GET, &control, Some(&member), "", None)
            .await
            .0,
        StatusCode::NOT_FOUND,
    );
    let ready = call(
        &app,
        Method::POST,
        &format!("{control}/retry"),
        &session,
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ready["status"], "active");
    assert_eq!(ready["callback"], pending["callback"]);
    assert_eq!(ready["id"], pending["id"]);
    let callback = format!("/api/webhooks/managed-fixture/{id}");
    let grant = host
        .accounts
        .issue_agent_grant(
            &principal,
            &resource(&host),
            Transport::Http,
            GrantScope {
                tools: &[ToolAccess {
                    app: "managed-fixture".into(),
                    tool: "deliveries".into(),
                }],
                permissions: AgentPermissions {
                    subscribe: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            std::time::Duration::from_secs(120),
        )
        .unwrap();
    let rpc = Request::builder().method(Method::POST).uri("/mcp")
        .header("host","runtap.test").header("accept","application/json, text/event-stream")
        .header("content-type","application/json").header("mcp-protocol-version","2026-07-28")
        .header("mcp-method","events/subscribe").header("authorization",format!("Bearer {}",grant.token()))
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"events/subscribe","params":{
            "name":"managed-fixture.delivery.recorded",
            "delivery":{"mode":"webhook","url":receiver,"secret":secret},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}
        }}).to_string())).unwrap();
    let response = app.clone().oneshot(rpc).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let subscription = result["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"))
        .to_owned();
    let worker = dispatch.spawn_event_delivery();
    let receipt = || async {
        http.client()
            .get(&receiver)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Vec<Value>>()
            .await
            .unwrap()
    };
    let raw = r#"{ "message": "provider note" }"#;
    assert_eq!(
        request(&app, Method::POST, &callback, None, raw, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            &callback,
            None,
            &" ".repeat(128 * 1024),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            &callback,
            None,
            &" ".repeat(1024 * 1024 + 1),
            None
        )
        .await
        .0,
        StatusCode::PAYLOAD_TOO_LARGE,
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            &callback,
            None,
            raw,
            Some(&"0".repeat(64))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let signature: Value = http
        .client()
        .post(format!("{provider}/test-managed-hooks/{id}/signature"))
        .body(raw)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let signature = signature["signature"].as_str().unwrap();
    let (status, output) = request(&app, Method::POST, &callback, None, raw, Some(signature)).await;
    assert_eq!(status, StatusCode::OK, "{output}");
    assert_eq!(output, "accepted");
    let runs = host
        .jobs
        .as_ref()
        .unwrap()
        .list(Some("managed-fixture"), 10)
        .unwrap();
    assert_eq!(runs.len(), 1);
    let deliveries = call(
        &app,
        Method::POST,
        &format!("{APP}/tools/deliveries"),
        &session,
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(deliveries, json!([{"message":"example: provider note"}]));

    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            if let Some(message) = receipt()
                .await
                .into_iter()
                .find(|msg| msg["kind"] == "event" && msg["subscription"] == subscription)
            {
                assert_eq!(message["body"]["name"], "managed-fixture.delivery.recorded");
                assert_eq!(message["body"]["data"], json!({"message":"provider note"}));
                assert_eq!(message["valid"], json!([0]));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    eprintln!(
        "PASS signed inbound managed webhook committed an event that the app-scoped MCP connection received over signed TLS."
    );
    drop(worker);

    let updated = call(
        &app, Method::PUT, &format!("{APP}/source"), &session,
        json!({"revision":saved["revision"],"files":[{"path":"app.ts","base64":STANDARD.encode(source.replace("Webhook ledger", "Updated webhook ledger"))}]}),
        StatusCode::OK,
    ).await;
    let review = call(
        &app,
        Method::POST,
        &format!("{APP}/deploy"),
        &session,
        updated,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(review["review"]["affected"]["webhooks"]["count"], 1);
    let active = call(
        &app,
        Method::POST,
        &format!("{APP}/activation-review"),
        &session,
        json!({"token":review["review"]["token"]}),
        StatusCode::OK,
    )
    .await;
    let migrated = call(
        &app,
        Method::GET,
        HOOKS,
        &session,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(migrated[0]["version"], active["digest"]);
    assert_eq!(migrated[0]["callback"], ready["callback"]);
    assert_eq!(
        request(&app, Method::POST, &callback, None, raw, Some(signature))
            .await
            .0,
        StatusCode::OK
    );

    let stopped = call(
        &app,
        Method::DELETE,
        &control,
        &session,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(
        request(&app, Method::POST, &callback, None, raw, Some(signature))
            .await
            .0,
        StatusCode::GONE
    );
    let provider_receipt: Value = http
        .client()
        .get(format!("{provider}/test-managed-hooks/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        provider_receipt,
        json!({"registered":false,"attempts":2,"deletes":1})
    );

    let another = call(
        &app,
        Method::POST,
        HOOKS,
        &session,
        json!({"name":"events","config":{"project":"cleanup-fails"}}),
        StatusCode::CREATED,
    )
    .await;
    let second_id = another["id"].as_str().unwrap();
    let control = format!("{HOOKS}/{second_id}");
    let ready = call(
        &app,
        Method::POST,
        &format!("{control}/retry"),
        &session,
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ready["status"], "active");
    let account_bound = r#"{ "message":"recorded before unlink" }"#;
    let provider_signature: Value = http
        .client()
        .post(format!(
            "{provider}/test-managed-hooks/{second_id}/signature"
        ))
        .body(account_bound)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        request(
            &app,
            Method::POST,
            &format!("/api/webhooks/managed-fixture/{second_id}"),
            None,
            account_bound,
            provider_signature["signature"].as_str()
        )
        .await
        .0,
        StatusCode::OK
    );
    let last_event = app_store.event_head("managed-fixture").unwrap();

    assert_eq!(
        request(
            &app,
            Method::DELETE,
            &format!("/api/accounts/{}", account["id"].as_str().unwrap()),
            Some(&session),
            "",
            None,
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(
            &app,
            Method::POST,
            &format!("/api/webhooks/managed-fixture/{second_id}"),
            None,
            raw,
            None
        )
        .await
        .0,
        StatusCode::GONE,
    );
    let manual = call(
        &app,
        Method::GET,
        &format!("{control}/setup"),
        &session,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(manual["status"], "removal_required");
    let impact = host
        .jobs
        .as_ref()
        .unwrap()
        .deployment_impact("managed-fixture", active["digest"].as_str().unwrap())
        .unwrap();
    assert_eq!(impact.webhooks.count, 0);
    assert!(manual["secret"].is_null());
    assert_eq!(
        call(
            &app,
            Method::POST,
            &format!("{control}/setup"),
            &session,
            json!({"action":"removed","confirmed":true}),
            StatusCode::OK
        )
        .await["status"],
        "stopped",
    );
    let _worker = dispatch.spawn_event_delivery();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            let position: i64 = rusqlite::Connection::open(&event_db).unwrap().query_row(
                "SELECT position FROM event_subscription_cursors WHERE subscription=?1 AND app='managed-fixture'",
                [&subscription], |row| row.get(0),
            ).unwrap();
            if position >= last_event { break; }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }).await.unwrap();
    assert_eq!(
        receipt()
            .await
            .into_iter()
            .filter(|msg| msg["kind"] == "event" && msg["subscription"] == subscription)
            .count(),
        1
    );
    eprintln!(
        "PASS after account removal the restarted worker skipped the persisted managed-hook event without delivering it."
    );
}
