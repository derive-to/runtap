use super::*;

const AUTHORIZE: &str = "/api/apps/chat/accounts/slack/authorize";
const PUBLISH: &str = "/api/apps/chat/accounts/slack/authorize?include=publishing";
const REACT: &str = "/api/apps/chat/accounts/slack/authorize?include=reactions";
const MANIFEST: &str = "/api/apps/chat/manifest";
const ACCOUNTS: &str = "/api/apps/chat/accounts";

const SHARED: &str = r#"
    slack: read,
    publishing: bot("Post and edit messages", ["chat:write"], [
        { method: "POST", path: "/api/chat.postMessage", requireApproval: true, contentType: "application/json" },
        { method: "POST", path: "/api/chat.update", requireApproval: true, contentType: "application/json" },
    ]),
    reactions: bot("Add reactions", ["reactions:write"], [
        { method: "POST", path: "/api/reactions.add", requireApproval: true, contentType: "application/json" },
    ]),
"#;

fn slack_source(slots: &str) -> String {
    [
        r#"
        import { defineApp, webhook, workflow, type AccountHealthContext, type AllowedRequest } from "@runtap/sdk";

        function bot(
            purpose: string, scopes: string[], allowedRequests: readonly AllowedRequest[] = [],
            origin = "https://slack.com",
            tokenRequestFormat: "form" | "json" = "form",
        ) {
            return {
                origin, purpose, scope: "app",
                healthPath: "/api/auth.test",
                ...(allowedRequests.length > 0 ? { allowedRequests } : {}),
                oauth: {
                    authorizationEndpoint: origin + "/oauth/v2/authorize",
                    tokenEndpoint: origin + "/api/oauth.v2.access",
                    clientAuthentication: "client_secret_basic", tokenRequestFormat,
                    tokenType: "bot", tokenIdentityField: "/team/id", tokenWorkspaceField: "/team/name",
                    requireHttpsCallback: true, scopeSeparator: ",", scopes,
                },
                async health({ account }: AccountHealthContext) {
                    const reply = await account.fetch(origin + "/api/auth.test");
                    return {displayName: (await reply.json() as {user: string}).user};
                },
            } as const;
        }

        const read = bot("Read conversations", [
            "channels:read", "channels:history", "groups:read", "groups:history",
            "im:read", "im:history", "users:read",
        ], [
            { method: "GET", path: "/api/conversations.list" },
            { method: "GET", path: "/api/conversations.info" },
            { method: "GET", path: "/api/conversations.history" },
            { method: "GET", path: "/api/conversations.replies" },
            { method: "GET", path: "/api/users.info" },
            { method: "GET", path: "/api/chat.getPermalink" },
        ]);
        export default defineApp({
            name: "Slack",
            accounts: {
        "#,
        slots,
        r#"
            },
            webhooks: {
                messages: webhook({
                    account: "slack",
                    config: {type:"object", properties:{channel:{type:"string"}}, required:["channel"]},
                    state: {type:"null"},
                    setup: {signingSecret:"provider", instructions:"Enter the signing secret."},
                    verify: ({request, secret}) => request.headers.get("x-fixture") === secret,
                    handle: async (_, {config}) => new Response(config.channel),
                }),
            },
            workflows: {
                watch: workflow({input:{type:"object"}}, async ({step}) =>
                    step.do("read", async ctx => {
                        const reply = await ctx.account("slack").fetch("https://slack.com/api/conversations.list");
                        return reply.json();
                    })),
            },
            tools: {
                channels: {
                    readOnly: true, input: {type: "object"}, network: {accounts: ["slack"]},
                    async run(ctx) {
                        const reply = await ctx.account("slack").fetch("https://slack.com/api/conversations.list");
                        return reply.json();
                    },
                },
            },
        });
    "#,
    ]
    .concat()
}

async fn slack_host(http: PublicHttp, extra_slots: &str) -> HostFixture {
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
    let host = HostFixture::open(http, Some(Path::new(&assets)));
    deploy_source(
        &host,
        "chat",
        &slack_source(&format!("{SHARED}{extra_slots}")),
    )
    .await;
    host
}

fn consent(review: &Value, account: Option<&str>) -> Value {
    let mut input = json!({
        "version": review["version"], "configuration": review["configuration"],
        "client": {
            "client_id": "fixture", "client_secret": "fixture", "authentication": "client_secret_basic",
        },
    });
    match account {
        Some(id) => input["account_id"] = json!(id),
        None => input["label"] = json!("Team"),
    }
    input
}

#[tokio::test]
#[ignore = "requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn slack_requests_only_the_reviewed_bot_scopes() {
    let host = slack_host(PublicHttp::new().unwrap(), "").await;
    let read = [
        "channels:history",
        "channels:read",
        "groups:history",
        "groups:read",
        "im:history",
        "im:read",
        "users:read",
    ];
    let mut combined = read.to_vec();
    combined.push("chat:write");
    combined.sort_unstable();

    for (path, expected) in [(AUTHORIZE, read.as_slice()), (PUBLISH, combined.as_slice())] {
        let (status, review) = host
            .request(Method::GET, path, Some(&host.owner), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{review}");
        assert_eq!(review["scopes"], json!(expected));

        let mut input = consent(&review, None);
        if path == PUBLISH {
            input["include"] = json!(["publishing"]);
        }
        let (status, result) = host.post(AUTHORIZE, &host.owner, input).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let url = Url::parse(result["authorization_url"].as_str().unwrap()).unwrap();
        assert_eq!(
            &url[..url::Position::AfterPath],
            "https://slack.com/oauth/v2/authorize"
        );
        let scopes = url
            .query_pairs()
            .filter(|(key, _)| key == "scope" || key == "user_scope")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        assert_eq!(scopes, [("scope".to_owned(), expected.join(","))]);
    }
}

#[tokio::test]
#[ignore = "requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn only_editors_can_combine_reviewed_slack_purposes() {
    let host = slack_host(
        PublicHttp::new().unwrap(),
        r#"
        other: bot("Other workspace", ["chat:write"], [{ method: "POST", path: "/api/chat.postMessage", requireApproval: true, contentType: "application/json" }], "https://other.test"),
        incompatible: bot("Different OAuth setup", ["chat:write"], [{ method: "POST", path: "/api/chat.postMessage", requireApproval: true, contentType: "application/json" }], "https://slack.com", "json"),
        files: bot("Upload files", ["files:write"]),
    "#,
    )
    .await;
    let review = async |path: &str, login: &Login| {
        host.request(Method::GET, path, Some(login), ORIGIN, Value::Null)
            .await
    };
    let (status, options) = review(PUBLISH, &host.owner).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let mut input = consent(&options, None);
    input["include"] = json!(["publishing"]);
    assert_eq!(review(PUBLISH, &host.member).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        host.post(AUTHORIZE, &host.member, input.clone()).await.0,
        StatusCode::NOT_FOUND
    );

    input["include"] = json!(["reactions"]);
    let (status, error) = host.post(AUTHORIZE, &host.owner, input.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");

    for purpose in ["other", "incompatible", "files"] {
        let path = format!("{AUTHORIZE}?include={purpose}");
        let (status, error) = review(&path, &host.owner).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{purpose}: {error}");
        input["include"] = json!([purpose]);
        let (status, error) = host.post(AUTHORIZE, &host.owner, input.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{purpose}: {error}");
    }
}

async fn connect(
    host: &HostFixture,
    path: &str,
    input: Value,
    scenario: &str,
) -> (StatusCode, Value) {
    connect_as(host, &host.owner, path, input, scenario).await
}

async fn connect_as(
    host: &HostFixture,
    actor: &Login,
    path: &str,
    input: Value,
    scenario: &str,
) -> (StatusCode, Value) {
    let (status, started) = host.post(path, actor, input).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let mut url = Url::parse(started["authorization_url"].as_str().unwrap()).unwrap();
    assert_eq!(
        &url[..url::Position::AfterPath],
        "https://slack.com/oauth/v2/authorize"
    );
    let callback = url
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .map(|(_, value)| Url::parse(&value).unwrap())
        .unwrap();
    url.query_pairs_mut().append_pair("scenario", scenario);
    let response = get(&host.http, &url).await;
    host.post(callback.path(), actor, response).await
}

fn slack_provider() -> PublicHttp {
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let ca = fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    PublicHttp::fixture_with_hosts(
        SocketAddr::from(([127, 0, 0, 1], port)),
        Certificate::from_pem(&ca).unwrap(),
        &["slack.com"],
    )
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture, runner assets and Chromium"]
async fn hosted_slack_consent() {
    let node = std::env::var_os("RUNTAP_PROVIDER_BROWSER_NODE").unwrap();
    let host = slack_host(slack_provider(), "").await;
    deploy_source(&host, "team-slack", &slack_source(SHARED)).await;
    host.accounts
        .set_role(
            "team-slack",
            &host.owner.principal,
            &host.member.principal,
            Some(AppRole::Editor),
        )
        .unwrap();
    let provider = Url::parse("https://slack.com").unwrap();
    run_provider_browser(
        &host,
        &provider,
        &node,
        json!({"slackMember": &*host.member.cookie}),
    )
    .await;
}

async fn read_channels(host: &HostFixture, app: &str, actor: &Login) {
    let path = format!("/api/apps/{app}/tools/channels");
    let (status, channels) = host.post(&path, actor, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{app}: {channels}");
    assert_eq!(
        channels,
        json!({"ok": true, "channels": [{"id":"C1","name":"support"}]})
    );
}

fn installation<'a>(manifest: &'a Value, action: &str) -> &'a str {
    manifest["bot"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == action)
        .unwrap()["installation"]
        .as_str()
        .unwrap()
}

async fn edit_bot(host: &HostFixture, actor: &Login, input: &Value) -> StatusCode {
    host.request(Method::PUT, ACCOUNTS, Some(actor), ORIGIN, input.clone())
        .await
        .0
}

fn switch_to_new_bot(review: &Value, id: &str, before: Value, client: &str) -> Value {
    let mut switch = consent(review, None);
    switch["label"] = json!("Replacement");
    switch["client"]["client_id"] = json!(client);
    switch["expected_link"] = json!(id);
    switch["include"] = json!(["reactions"]);
    switch["bot"] = json!({"before":before, "enabled":["slack","reactions"], "installation":null});
    switch
}

fn account_sql(host: &HostFixture, sql: &str) {
    host.accounts.db().unwrap().execute_batch(sql).unwrap();
}

async fn active_messages(host: &HostFixture) -> (String, Url) {
    let hooks = "/api/apps/chat/managed-webhooks";
    let (status, hook) = host
        .post(
            hooks,
            &host.owner,
            json!({"name":"messages","config":{"channel":"C1"}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{hook}");
    let control = format!("{hooks}/{}", hook["id"].as_str().unwrap());
    let (status, active) = host
        .post(
            &format!("{control}/setup"),
            &host.owner,
            json!({
                "action":"finish", "confirmed":true, "secret":"test-only", "state":null
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{active}");
    assert_eq!(active["status"], "active");
    let callback = Url::parse(active["callback"].as_str().unwrap()).unwrap();
    (control, callback)
}

async fn deliver_message(host: &HostFixture, callback: &Url) -> (StatusCode, Value) {
    host.send(
        Request::post(callback.path()).header("x-fixture", "test-only"),
        None,
        ORIGIN,
        json!({}),
    )
    .await
}

fn reject_hook_cleanup(host: &HostFixture) -> rusqlite::Connection {
    let jobs = rusqlite::Connection::open(host.path.path().join("jobs.sqlite")).unwrap();
    jobs.execute_batch(
        "CREATE TRIGGER reject_cleanup BEFORE UPDATE ON managed_webhooks
         BEGIN SELECT RAISE(FAIL,'fixture');END;",
    )
    .unwrap();
    jobs
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn switching_back_to_a_bot_requires_retiring_its_dormant_subscription() {
    let host = slack_host(slack_provider(), "").await;
    let owner = &host.owner;
    let api = async |path: &str| {
        let (status, body) = host
            .request(Method::GET, path, Some(owner), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let mut setup = consent(&api(AUTHORIZE).await, None);
    setup["client"]["client_id"] = json!("slack-browser-0000000000000008");
    let (status, original) = connect(&host, AUTHORIZE, setup, "ok").await;
    assert_eq!(status, StatusCode::OK, "{original}");
    let manifest = api(MANIFEST).await;
    let (control, callback) = active_messages(&host).await;
    let mut replace = consent(&api(AUTHORIZE).await, None);
    replace["expected_link"] = original["account"]["id"].clone();
    replace["label"] = json!("Other bot");
    replace["client"]["client_id"] = json!("slack-browser-0000000000000009");
    let jobs = reject_hook_cleanup(&host);
    let (status, other) = connect(&host, AUTHORIZE, replace, "ok").await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(api(&control).await["status"], "active");
    assert!(!deliver_message(&host, &callback).await.0.is_success());
    let restore = json!({
        "version": manifest["digest"], "account_id": original["account"]["id"],
        "bot":{"before":{"slack":installation(&api(MANIFEST).await,"slack")},
             "enabled":["slack"],"installation":installation(&manifest,"slack")}
    });
    let status = edit_bot(&host, owner, &restore).await;
    assert!(!deliver_message(&host, &callback).await.0.is_success());
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        api("/api/apps/chat/accounts/slack").await["id"],
        other["account"]["id"]
    );
    jobs.execute_batch("DROP TRIGGER reject_cleanup").unwrap();
    assert_eq!(
        edit_bot(&host, owner, &restore).await,
        StatusCode::NO_CONTENT
    );
    read_channels(&host, "chat", owner).await;
    assert_eq!(deliver_message(&host, &callback).await.0, StatusCode::GONE);
    assert_eq!(api(&control).await["status"], "removal_required");
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn restoring_access_to_a_saved_bot_does_not_restore_an_old_webhook() {
    let host = slack_host(slack_provider(), "").await;
    let member = &host.member;
    let role = |role| {
        host.accounts
            .set_role("chat", &host.owner.principal, &member.principal, Some(role))
            .unwrap()
    };
    let api = async |path: &str| {
        let (status, body) = host
            .request(Method::GET, path, Some(member), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    role(AppRole::Editor);
    let mut read = consent(&api(PUBLISH).await, None);
    read["client"]["client_id"] = json!("slack-browser-0000000000000007");
    read["include"] = json!(["publishing"]);
    let (status, saved) = connect_as(&host, member, AUTHORIZE, read, "ok").await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let manifest = api(MANIFEST).await;
    let restore = json!({
        "version": manifest["digest"], "account_id": saved["account"]["id"],
        "bot":{"before":{}, "enabled":["slack"], "installation":installation(&manifest,"slack")}
    });
    let (control, callback) = active_messages(&host).await;
    let mut keep_read = restore.clone();
    let key = installation(&manifest, "slack");
    keep_read["bot"]["before"] = json!({"slack":key, "publishing":key});
    assert_eq!(
        edit_bot(&host, member, &keep_read).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        deliver_message(&host, &callback).await,
        (StatusCode::OK, json!("C1"))
    );
    role(AppRole::User);
    assert!(!deliver_message(&host, &callback).await.0.is_success());
    role(AppRole::Editor);
    assert_eq!(api("/api/apps/chat/accounts/slack").await, Value::Null);
    let jobs = reject_hook_cleanup(&host);
    assert_eq!(
        edit_bot(&host, member, &restore).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(api("/api/apps/chat/accounts/slack").await, Value::Null);
    jobs.execute_batch("DROP TRIGGER reject_cleanup").unwrap();
    assert_eq!(
        edit_bot(&host, member, &restore).await,
        StatusCode::NO_CONTENT
    );
    read_channels(&host, "chat", member).await;
    assert_eq!(deliver_message(&host, &callback).await.0, StatusCode::GONE);
    assert_eq!(api(&control).await["status"], "removal_required");
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn independent_bots_on_the_same_team_can_renew_and_switch_without_downtime() {
    let host = slack_host(slack_provider(), "").await;
    let owner = &host.owner;
    let api = async |path: &str| {
        let (status, body) = host
            .request(Method::GET, path, Some(owner), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let read = "slack-browser-0000000000000001";
    let post = "slack-browser-0000000000000002";
    let mut initial = consent(&api(AUTHORIZE).await, None);
    initial["client"]["client_id"] = json!(read);
    let (status, saved) = connect(&host, AUTHORIZE, initial, "ok").await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = saved["account"]["id"].as_str().unwrap();
    let personal = slack_source(
        r#"
        slack: read,
        publishing: {...bot("Publish", ["chat:write"]), scope: "personal"},
    "#,
    );
    deploy_source(&host, "inbox", &personal).await;
    let publish = "/api/apps/chat/accounts/publishing/authorize";
    for (endpoint, client) in [
        ("/api/apps/inbox/accounts/publishing/authorize", post),
        (publish, post),
        (AUTHORIZE, read),
    ] {
        let review = api(endpoint).await;
        if endpoint.starts_with("/api/apps/chat/") {
            assert_eq!(review["bots"].as_array().unwrap().len(), 1);
            assert_eq!(review["bots"][0]["grants"], json!([review["provider"]]));
        }
        let mut input = consent(&review, Some(id));
        input["client"]["client_id"] = json!(client);
        let (status, result) = connect(&host, endpoint, input, "ok").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["account"]["id"], id);
    }

    let manifest = api(MANIFEST).await;
    let reading = installation(&manifest, "slack");
    let publishing = installation(&manifest, "publishing");
    host.accounts.lock().unwrap();
    let inventory = api("/api/apps?connections=true").await;
    assert!(
        inventory
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "chat" && entry["connection"]["linked"] == 2)
    );
    host.accounts
        .unlock(VaultKey::new(Zeroizing::new(KEY)))
        .unwrap();
    assert_ne!(reading, publishing);
    assert!(!reading.contains(read));
    assert!(!publishing.contains(post));
    for (path, key) in [(AUTHORIZE, reading), (publish, publishing)] {
        let review = api(path).await;
        assert_eq!(review["bots"][0]["account"], id);
        assert_eq!(review["bots"][0]["installation"], key);
        assert_eq!(review["bots"][0]["workspace"], "Acme Labs");
    }
    let mixed = json!({
        "version": manifest["digest"], "account_id": null,
        "bot": {"before":{"slack":reading, "publishing":publishing}, "enabled":[], "installation":null}
    });
    assert!(edit_bot(&host, owner, &mixed).await.is_client_error());
    assert_eq!(api(MANIFEST).await["bot"], manifest["bot"]);

    let inbox = "/api/apps/inbox/accounts/publishing/authorize";
    let mut mismatch = consent(&api(inbox).await, Some(id));
    mismatch["client"]["client_id"] = json!(read);
    assert_eq!(
        host.post(inbox, owner, mismatch).await.0,
        StatusCode::CONFLICT
    );

    let mut switch = consent(&api(AUTHORIZE).await, None);
    switch["expected_link"] = json!(id);
    switch["label"] = json!("Another bot");
    switch["client"]["client_id"] = json!("slack-browser-0000000000000003");
    assert_eq!(
        host.post(AUTHORIZE, owner, switch.clone()).await.0,
        StatusCode::OK
    );
    read_channels(&host, "chat", owner).await;
    assert_eq!(
        connect(&host, AUTHORIZE, switch.clone(), "excess_scope")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(api("/api/apps/chat/accounts/slack").await["id"], id);
    let (control, callback) = active_messages(&host).await;
    let deliver = || deliver_message(&host, &callback);
    assert_eq!(deliver().await, (StatusCode::OK, json!("C1")));
    let before = api("/api/accounts").await;
    let grouped = switch_to_new_bot(
        &api(REACT).await,
        id,
        json!({"slack":reading}),
        "slack-browser-0000000000000004",
    );
    account_sql(
        &host,
        "CREATE TRIGGER reject_second BEFORE INSERT ON account_links
         WHEN NEW.app='chat' AND EXISTS (
             SELECT 1 FROM account_links WHERE app='chat' AND account=NEW.account AND slot<>NEW.slot
         ) BEGIN SELECT RAISE(FAIL,'fixture');END;",
    );
    let (status, error) = connect(&host, AUTHORIZE, grouped.clone(), "ok").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    account_sql(&host, "DROP TRIGGER reject_second");
    assert_eq!(api("/api/accounts").await, before);
    assert_eq!(api(MANIFEST).await["bot"], manifest["bot"]);
    assert_eq!(api(&control).await["status"], "active");
    assert_eq!(deliver().await, (StatusCode::OK, json!("C1")));

    host.accounts
        .db()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_switch BEFORE INSERT ON account_links
         BEGIN SELECT RAISE(FAIL,'fixture');END;",
        )
        .unwrap();
    assert!(
        !connect(&host, AUTHORIZE, switch.clone(), "ok")
            .await
            .0
            .is_success()
    );
    host.accounts
        .db()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_switch")
        .unwrap();
    assert_eq!(api("/api/accounts").await, before);
    assert_eq!(api("/api/apps/chat/accounts/slack").await["id"], id);
    read_channels(&host, "chat", owner).await;
    assert_eq!(deliver().await, (StatusCode::OK, json!("C1")));
    assert_eq!(api(&control).await["status"], "active");
    let (status, result) = connect(&host, AUTHORIZE, switch, "ok").await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_ne!(result["account"]["id"], id);
    assert_eq!(
        api("/api/apps/chat/accounts/slack").await["id"],
        result["account"]["id"]
    );
    assert_eq!(api("/api/apps/chat/accounts/publishing").await["id"], id);
    assert_eq!(api(&control).await["status"], "removal_required");
    assert_eq!(deliver().await.0, StatusCode::GONE);
    assert_eq!(
        host.post(AUTHORIZE, owner, grouped).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn expanding_a_slack_installation_preserves_the_editors_links() {
    let host = slack_host(slack_provider(), "").await;
    let owner = &host.owner;
    let api = async |path: &str| {
        let (status, body) = host
            .request(Method::GET, path, Some(owner), ORIGIN, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let read = consent(&api(AUTHORIZE).await, None);
    let (status, first) = connect(&host, AUTHORIZE, read, "ok").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let id = first["account"]["id"].as_str().unwrap();
    let team = json!({"id": id, "label": "Team"});
    let publishing = "/api/apps/chat/accounts/publishing";
    let check = async |account: &Value, post: &Value| {
        assert_eq!(api("/api/accounts").await, json!([account]));
        assert_eq!(api("/api/apps/chat/accounts/slack").await, team);
        assert_eq!(&api(publishing).await, post);
        assert_eq!(api("/api/apps/chat/accounts/reactions").await, Value::Null);
    };
    assert_eq!(first["account"]["grants"].as_array().unwrap().len(), 1);
    assert!(!first["account"].to_string().contains("Acme Labs"));
    assert!(
        api(MANIFEST).await["bot"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "slack" && entry["workspace"] == "Acme Labs")
    );
    check(&first["account"], &Value::Null).await;
    let personal = slack_source(r#"slack: {...read, scope: "personal"}"#);
    deploy_source(&host, "inbox", &personal).await;
    let inbox = "/api/apps/inbox/accounts/slack";
    let (status, result) = host
        .request(
            Method::PUT,
            inbox,
            Some(owner),
            ORIGIN,
            json!({"account": id}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    read_channels(&host, "inbox", owner).await;
    read_channels(&host, "chat", &host.member).await;
    let scheduler = crate::jobs::Scheduler::spawn(
        host.host.jobs.clone().unwrap(),
        host.runtime.clone().unwrap(),
    )
    .unwrap();
    let watch = async || {
        let path = "/api/apps/inbox/workflow-runs";
        let (status, started) = host
            .post(path, owner, json!({"workflow":"watch","input":{}}))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        let run = format!("{path}/{}", started["id"].as_str().unwrap());
        for _ in 0..100 {
            let result = api(&run).await;
            assert!(result["error"].is_null(), "{result}");
            if let Some(output) = result.get("output") {
                assert_eq!(output["channels"][0]["id"], "C1");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("Slack workflow did not finish: {}", api(&run).await);
    };
    watch().await;

    let post = "/api/apps/chat/accounts/publishing/authorize";
    let alone = consent(&api(post).await, Some(id));
    let (status, error) = connect(&host, post, alone, "ok").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("additional permissions"));
    assert!(message.contains("saved connection"));
    check(&first["account"], &Value::Null).await;

    let review = api(&format!("{post}?include=slack")).await;
    let mut expand = consent(&review, Some(id));
    expand["include"] = json!(["slack"]);
    let mut other = expand.clone();
    other["client"]["client_id"] = json!("another-client");
    let (status, error) = host.post(post, owner, other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    for (scenario, expected) in [
        ("missing_scope", StatusCode::BAD_REQUEST),
        ("partial_scope", StatusCode::BAD_REQUEST),
        ("excess_scope", StatusCode::BAD_REQUEST),
        ("different_identity", StatusCode::CONFLICT),
    ] {
        let (status, error) = connect(&host, post, expand.clone(), scenario).await;
        assert_eq!(status, expected, "{scenario}: {error}");
        check(&first["account"], &Value::Null).await;
    }
    let (status, saved) = connect(&host, post, expand, "rotate").await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["account"]["id"], id);
    assert_eq!(saved["account"]["grants"].as_array().unwrap().len(), 2);
    check(&saved["account"], &team).await;

    let requests = Url::parse("https://slack.com/requests").unwrap();
    let refreshes = async || {
        get(&host.http, &requests).await["slack_refresh"]
            .as_u64()
            .unwrap()
    };
    let before = refreshes().await;
    read_channels(&host, "inbox", owner).await;
    assert_eq!(refreshes().await, before + 1);
    assert_eq!(api(AUTHORIZE).await["bots"][0]["workspace"], "Acme Labs");
    let health = format!("{publishing}/health/{id}");
    let (status, verified) = host.post(&health, owner, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["display_name"], "Updates");
    read_channels(&host, "chat", &host.member).await;
    assert_eq!(refreshes().await, before + 1);
    watch().await;
    scheduler.stop().await;
    let member_link = host
        .request(Method::GET, inbox, Some(&host.member), ORIGIN, Value::Null)
        .await;
    assert_eq!(member_link, (StatusCode::OK, Value::Null));

    let unlink = json!({"account": null, "expected_link": id, "version": review["version"]});
    let (status, result) = host
        .request(Method::PUT, publishing, Some(owner), ORIGIN, unlink)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{result}");
    let mut renew = consent(&api(PUBLISH).await, Some(id));
    renew["include"] = json!(["publishing"]);
    let (status, renewed) = connect(&host, AUTHORIZE, renew, "ok").await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    check(&saved["account"], &Value::Null).await;

    let manifest = api(MANIFEST).await;
    let key = installation(&manifest, "slack");
    let both = json!({"slack":key, "publishing":key});
    let edit = |before: Value, enabled: &[&str]| {
        let connected = !enabled.is_empty();
        json!({
            "version":manifest["digest"], "account_id":connected.then_some(id),
            "bot":{"before":before, "enabled":enabled, "installation":connected.then_some(key)}
        })
    };
    let restore = edit(json!({"slack":key}), &["slack", "publishing"]);
    let disable = edit(both.clone(), &["slack"]);
    let disconnect = edit(both.clone(), &[]);
    let apply = async |input: &Value| edit_bot(&host, owner, input).await;
    let member = &host.member;
    let (status, preview) = host
        .request(Method::GET, MANIFEST, Some(member), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(preview.get("bot").is_none());
    assert_eq!(
        edit_bot(&host, member, &restore).await,
        StatusCode::NOT_FOUND
    );
    host.accounts
        .set_role(
            "chat",
            &owner.principal,
            &member.principal,
            Some(AppRole::Editor),
        )
        .unwrap();
    assert!(edit_bot(&host, member, &restore).await.is_client_error());
    let (status, editor) = host
        .request(Method::GET, MANIFEST, Some(member), ORIGIN, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(installation(&editor, "slack"), key);
    assert!(!editor.to_string().contains("Acme Labs"));
    let mut stale = restore.clone();
    stale["version"] = json!("0".repeat(64));
    assert_eq!(apply(&stale).await, StatusCode::CONFLICT);
    check(&saved["account"], &Value::Null).await;

    assert_eq!(apply(&restore).await, StatusCode::NO_CONTENT);
    let linked = api(MANIFEST).await;
    assert_eq!(installation(&linked, "publishing"), key);
    assert_eq!(installation(&linked, "slack"), key);
    let old_disconnect = edit(json!({"slack":key}), &[]);
    assert_eq!(apply(&old_disconnect).await, StatusCode::CONFLICT);
    check(&saved["account"], &team).await;
    assert_eq!(apply(&disable).await, StatusCode::NO_CONTENT);
    assert_eq!(apply(&disconnect).await, StatusCode::CONFLICT);
    check(&saved["account"], &Value::Null).await;
    assert_eq!(apply(&restore).await, StatusCode::NO_CONTENT);
    account_sql(
        &host,
        "CREATE TRIGGER reject_last BEFORE DELETE ON account_links
         WHEN OLD.app='chat' AND (SELECT count(*) FROM account_links WHERE app='chat')=1
         BEGIN SELECT RAISE(FAIL,'fixture');END;",
    );
    assert_eq!(apply(&disconnect).await, StatusCode::INTERNAL_SERVER_ERROR);
    account_sql(&host, "DROP TRIGGER reject_last");
    check(&saved["account"], &team).await;
    assert_eq!(
        edit_bot(&host, member, &disconnect).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(api("/api/apps/chat/accounts/slack").await, Value::Null);
    assert_eq!(api(publishing).await, Value::Null);
    assert_eq!(api("/api/accounts").await, json!([saved["account"]]));
    read_channels(&host, "inbox", owner).await;
    assert_eq!(api(AUTHORIZE).await["bots"][0]["installation"], key);
    assert_eq!(api(AUTHORIZE).await["bots"][0]["workspace"], "Acme Labs");
    let relink = edit(json!({}), &["slack", "publishing"]);
    assert_eq!(apply(&relink).await, StatusCode::NO_CONTENT);
    check(&saved["account"], &team).await;

    let mut manage = consent(&api(&format!("{PUBLISH},reactions")).await, Some(id));
    manage["expected_link"] = json!(id);
    manage["include"] = json!(["publishing", "reactions"]);
    manage["bot"] = json!({"before":both, "enabled":["slack","reactions"], "installation":key});
    let (status, changed) = connect(&host, AUTHORIZE, manage, "ok").await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["account"]["grants"].as_array().unwrap().len(), 3);
    assert_eq!(api(publishing).await, Value::Null);
    let reactions = "/api/apps/chat/accounts/reactions";
    assert_eq!(api(reactions).await, team);
    assert_eq!(api("/api/apps/chat/accounts/slack").await, team);

    let mut publisher = consent(&api(post).await, None);
    publisher["label"] = json!("Publisher");
    publisher["client"]["client_id"] = json!("slack-browser-0000000000000006");
    let (status, separate) = connect(&host, post, publisher, "ok").await;
    assert_eq!(status, StatusCode::OK, "{separate}");
    let switch = switch_to_new_bot(
        &api(REACT).await,
        id,
        json!({"slack":key, "reactions":key}),
        "slack-browser-0000000000000005",
    );
    let (status, switched) = connect(&host, AUTHORIZE, switch, "ok").await;
    assert_eq!(status, StatusCode::OK, "{switched}");
    let next = &switched["account"]["id"];
    assert_ne!(next, id);
    assert_eq!(api("/api/apps/chat/accounts/slack").await["id"], *next);
    assert_eq!(api(reactions).await["id"], *next);
    assert_eq!(api(publishing).await["id"], separate["account"]["id"]);
    read_channels(&host, "chat", owner).await;
    read_channels(&host, "inbox", owner).await;
}
