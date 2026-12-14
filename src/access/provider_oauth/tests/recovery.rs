use super::*;

const CLIENTS: &str = "/api/provider-oauth/clients";
const VERIFIED: &str = "/api/apps/calendar/accounts/work";
const UNVERIFIED: &str = "/api/apps/reports/accounts/work";

async fn connect(
    host: &HostFixture,
    actor: &Login,
    slot: &str,
    body: Value,
    scenario: &str,
) -> Value {
    let (callback, response) = consent_for(host, actor, slot, body, scenario).await;
    let (status, connected) = host.post(&callback, actor, response).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    connected["account"]["id"].clone()
}

fn reports_grant(host: &HostFixture) -> crate::access::IssuedGrant {
    host.accounts
        .issue_agent_grant(
            &host.owner.principal,
            "https://runtap.test/mcp",
            Transport::Http,
            crate::access::GrantScope {
                tools: &[ToolAccess {
                    app: "reports".into(),
                    tool: "whoami".into(),
                }],
                ..Default::default()
            },
            std::time::Duration::from_secs(120),
        )
        .unwrap()
}

pub(super) async fn mcp_call(
    host: &HostFixture,
    grant: &crate::access::IssuedGrant,
    name: &str,
) -> Value {
    let version = "2026-07-28";
    let payload = json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":name,"arguments":{},
            "_meta":{"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{}}
        }
    });
    let request = Request::post("/mcp")
        .header("host", "runtap.test")
        .header("authorization", format!("Bearer {}", grant.token()))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", name)
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = host.routes.clone().oneshot(request).await.unwrap();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn shared_setup_recovery() {
    let (host, base) = provider_host();
    let owner = &host.owner;
    let member = &host.member;
    let origin = base.origin().ascii_serialization();
    let issuer = base.join("tenant").unwrap();
    let reports = json!({"origin":origin, "scope":"personal", "oauth":{
        "issuer":issuer.as_str(), "scopes":["work:read"],
        "allowedOrigins":[origin,format!("https://related.runtap.test:{}", base.port().unwrap())]
    }});
    let mut calendar = reports.clone();
    calendar["oauth"]["profileEndpoint"] = json!(base.join("custom/profile").unwrap().as_str());
    for (app, slot) in [("reports", reports), ("calendar", calendar)] {
        let source = custom_app_source(slot).replacen(
            "whoami: {",
            "whoami: { readOnly: true, network: { accounts: ['work'] },",
            1,
        );
        deploy_source(&host, app, &source).await;
    }
    let registration = json!({
        "server":{"issuer":issuer.as_str()},
        "client":{"label":"Shared setup","client_id":"shared-client","client_secret":"original",
            "authentication":"client_secret_basic",
            "access":[{"resource":origin,"scopes":["work:read"],"audience":{"type":"everyone"}}]}
    });
    let (status, setup) = host.post(CLIENTS, owner, registration.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{setup}");
    let id = setup["id"].as_str().unwrap();
    let item = format!("{CLIENTS}/{id}");
    let original = json!({"label":"Work","client":{"id":id,"revision":setup["revision"]}});
    let first = connect(&host, owner, VERIFIED, original.clone(), "ok").await;
    let second = connect(
        &host,
        member,
        VERIFIED,
        original.clone(),
        "different_identity",
    )
    .await;
    let unverified = connect(&host, owner, UNVERIFIED, original, "ok").await;
    assert_ne!(first, second);
    let revised = host
        .request(
            Method::PATCH,
            &item,
            Some(owner),
            ORIGIN,
            json!({"revision":setup["revision"],"client_secret":"replacement"}),
        )
        .await;
    assert_eq!(revised.0, StatusCode::OK);
    let client = json!({"id":id,"revision":revised.1["revision"]});
    let counts = base.join("requests").unwrap();
    let refreshes = || get(&host.http, &counts);
    let before = refreshes().await["refresh_token"].as_u64().unwrap();
    let who = |actor| host.post("/api/apps/calendar/tools/whoami", actor, json!({}));
    assert_eq!(who(owner).await.1["sub"], "first-fixture-user");
    assert_eq!(who(member).await.1["sub"], "second-fixture-user");
    assert_eq!(refreshes().await["refresh_token"], before + 2);
    get(&host.http, &base.join("test-retire-shared-secret").unwrap()).await;
    let (status, failure) = who(member).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let grant = reports_grant(&host);
    let mcp = &mcp_call(&host, &grant, "reports.whoami").await["error"];
    assert_eq!(mcp["data"]["reason"], "account_reconnect", "{mcp}");
    assert_eq!(
        mcp["data"]["action_url"],
        "https://runtap.test/apps?app=reports&view=access&tool=whoami"
    );
    for (slot, id) in [(VERIFIED, &first), (UNVERIFIED, &unverified)] {
        let path = format!("{slot}/health/{}", id.as_str().unwrap());
        let (status, health) = host.post(&path, owner, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["state"], "rejected");
    }
    let access = format!("{UNVERIFIED}/authorize");
    let read = |slot, actor| host.request(Method::GET, slot, Some(actor), ORIGIN, Value::Null);
    let (_, options) = read(&access, owner).await;
    assert_eq!(options["accounts"], json!([]));
    let reconnect = |account: &Value| json!({"account_id":account,"client":client});
    let refused = host.authorize(&access, owner, reconnect(&unverified)).await;
    assert_eq!(refused.0, StatusCode::CONFLICT);
    assert_eq!(read(UNVERIFIED, owner).await.1["id"], unverified);
    connect(&host, owner, VERIFIED, reconnect(&first), "ok").await;
    assert_eq!(read(VERIFIED, owner).await.1["id"], first);
    assert_eq!(who(owner).await.1["sub"], "first-fixture-user");
    assert_eq!(who(member).await.0, StatusCode::CONFLICT);

    let member_options = format!("{VERIFIED}/authorize");
    let (_, choices) = read(&member_options, member).await;
    assert_eq!(choices["clients"][0]["id"], id);
    assert_eq!(choices["clients"][0]["revision"], client["revision"]);
    let browser = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE");
    if let Some(node) = &browser {
        run_provider_browser(
            &host,
            &base,
            node,
            json!({"member":&*member.cookie, "recovery":second}),
        )
        .await;
    } else {
        connect(
            &host,
            member,
            VERIFIED,
            reconnect(&second),
            "different_identity",
        )
        .await;
        connect(
            &host,
            owner,
            UNVERIFIED,
            json!({"label":"New","client":client,"expected_link":unverified}),
            "different_identity",
        )
        .await;
    }
    assert_eq!(read(VERIFIED, member).await.1["id"], second);
    let (status, linked) = read(UNVERIFIED, owner).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(linked["id"], unverified);
    let response = mcp_call(&host, &grant, "reports.whoami").await;
    assert_eq!(
        response["result"]["structuredContent"]["sub"], "second-fixture-user",
        "{response}"
    );
    assert_eq!(
        host.request(Method::DELETE, &item, Some(owner), ORIGIN, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let reports = || host.post("/api/apps/reports/tools/whoami", owner, json!({}));
    let before = refreshes().await["refresh_token"].as_u64().unwrap();
    assert_eq!(who(owner).await.1["sub"], "first-fixture-user");
    assert_eq!(who(member).await.1["sub"], "second-fixture-user");
    assert_eq!(reports().await.1["sub"], "second-fixture-user");
    assert_eq!(refreshes().await["refresh_token"], before + 3);

    get(
        &host.http,
        &base.join("test-restore-shared-secret").unwrap(),
    )
    .await;
    let original = json!({"account":unverified,"expected_link":linked["id"]});
    let (status, _) = host
        .request(Method::PUT, UNVERIFIED, Some(owner), ORIGIN, original)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(reports().await.1["sub"], "first-fixture-user");
    assert_eq!(read(&member_options, member).await.1["clients"], json!([]));
    assert_eq!(who(member).await.0, StatusCode::CONFLICT);
    if let Some(node) = &browser {
        run_provider_browser(
            &host,
            &base,
            node,
            json!({"member":&*member.cookie, "recovery":second, "restore":registration}),
        )
        .await;
        assert_eq!(read(VERIFIED, member).await.1["id"], second);
        assert_eq!(who(member).await.1["sub"], "second-fixture-user");
    }
    assert!(failure["error"].as_str().unwrap().contains("if offered"));
    let message = mcp["message"].as_str().unwrap();
    assert!(message.contains("new account") && message.contains("if offered"));
    assert!(refused.1["error"].as_str().unwrap().contains("verify"));
}
