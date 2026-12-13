use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    access::{
        AgentPermissions, GrantScope, Principal, Transport, VaultKey,
        oauth::{ClientRegistration, OAuth},
    },
    apps::{
        SourceFile,
        runtime::{AppRuntime, InvokeAs},
    },
    jobs::{JobStore, Schedule, Scheduler, State},
};

use super::*;

const APP: &[u8] = br#"
    import { defineApp } from "@runtap/sdk";
    export default defineApp({
      migrations: ["CREATE TABLE records (note TEXT NOT NULL)"],
      events: {
        "note.recorded": {payload: {type:"object", properties:{note:{type:"string"}}, required:["note"]}},
        "note.archived": {payload: {type:"object"}},
      },
      tools: {
        write: {
          input: {type:"object", properties:{note:{type:"string"},fail:{type:"boolean"}},required:["note"]},
          async run(ctx,{note,fail}) {
            await ctx.sql.execute("INSERT INTO records VALUES (?)", [note]);
            await ctx.emit("note.recorded", {note});
            if(fail) throw new Error("rollback");
            return {note};
          },
        },
      },
    });
"#;

#[test]
fn rejects_unsafe_event_receivers() {
    for url in [
        "http://example.test/events",
        "https://127.0.0.1/events",
        "https://[::1]/events",
        "https://user:token@example.test/events",
        "https://example.test/events#preview",
    ] {
        assert!(callback_url(url).is_err(), "{url}");
    }
    assert!(callback_url("https://example.test/events").is_ok());
}

async fn event_receiver() -> (PublicHttp, String, String) {
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let certificate =
        std::fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture(
        address,
        reqwest::Certificate::from_pem(&certificate).unwrap(),
    );
    let client = http.client();
    let callback = format!("https://remote.runtap.test:{port}/test-mcp-events");
    let key = format!("whsec_{}", STANDARD.encode([1; 32]));
    assert!(
        client
            .post(format!(
                "https://remote.runtap.test:{port}/test-mcp-event-keys"
            ))
            .json(&json!({"keys":[key]}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    (http, callback, key)
}

fn event_grant(
    accounts: &Accounts,
    owner: &Principal,
    tools: &[ToolAccess],
    subscribe: bool,
) -> AuthorizedAgent {
    let grant = accounts
        .issue_agent_grant(
            owner,
            "runtap:stdio:local",
            Transport::Stdio,
            GrantScope {
                tools,
                permissions: AgentPermissions {
                    subscribe,
                    ..AgentPermissions::default()
                },
                ..GrantScope::default()
            },
            Duration::from_secs(60),
        )
        .unwrap();
    accounts
        .authenticate_agent(grant.token(), "runtap:stdio:local", Transport::Stdio)
        .unwrap()
}

async fn received_events(client: &reqwest::Client, callback: &str) -> Vec<Value> {
    client
        .get(callback)
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap()
        .into_iter()
        .filter(|message| message["kind"] == "event")
        .collect::<Vec<_>>()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned runner assets and the local HTTPS receiver in tests/journeys/provider-oauth"]
async fn signed_event_delivery_survives_retry_and_drops_rolled_back_events() {
    let root = tempfile::tempdir().unwrap();
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let (http, callback, key) = event_receiver().await;
    let client = http.client();
    let selector = || {
        json!({
            "name":"sender.note.recorded",
            "delivery":{"mode":"webhook","url":callback,"secret":key}
        })
    };
    let deliveries = || received_events(&client, &callback);
    let accounts = Arc::new(Accounts::open(root.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([9; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(root.path(), "operator");
    let app = "sender";
    let access = ToolAccess {
        app: app.into(),
        tool: "write".into(),
    };
    let apps = AppStore::open(root.path()).unwrap();
    apps.create(app).unwrap();
    accounts.register_app(app, &owner).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone()).unwrap();
    let revision = apps
        .save_source(
            app,
            &[SourceFile {
                path: "app.ts".into(),
                bytes: APP.to_vec(),
            }],
        )
        .unwrap();
    let version = runtime.deploy_new(app, &revision, &owner).await.unwrap();
    let grants =
        |subscribe| event_grant(&accounts, &owner, std::slice::from_ref(&access), subscribe);
    let allowed = grants(true);
    let denied = grants(false);
    let events =
        Arc::new(Subscriptions::open(root.path(), apps.clone(), accounts.clone(), http).unwrap());
    assert!(events.call(&denied, "events/list", None).await.is_err());
    let list = events.call(&allowed, "events/list", None).await.unwrap();
    assert_eq!(list["events"][1]["name"], "sender.note.archived");
    assert_eq!(list["events"][2]["name"], "sender.note.recorded");
    let entry = events
        .call(&allowed, "events/subscribe", Some(selector()))
        .await
        .unwrap();
    let id = entry["id"].as_str().unwrap();
    events
        .call(&grants(true), "events/unsubscribe", Some(selector()))
        .await
        .unwrap();

    let jobs = JobStore::open(root.path().join("jobs.sqlite")).unwrap();
    let scheduler = Scheduler::spawn(jobs.clone(), runtime.clone()).unwrap();
    let schedule = |note: &str, fail: bool| {
        let now = now_millis();
        jobs.schedule(
            Schedule {
                app_id: app.into(),
                version: version.digest.clone(),
                tool: "write".into(),
                input: json!({"note":note,"fail":fail}),
                due_at: now,
                effect: runtime
                    .scheduled_effect(app, &version.digest, "write")
                    .unwrap(),
            },
            now,
        )
        .unwrap()
        .id
    };
    let failed = schedule("not delivered", true);
    let successful = schedule("written and delivered", false);
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if jobs.get(&successful).unwrap().summary.state == State::Completed
                && jobs.get(&failed).unwrap().summary.state == State::Failed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    scheduler.stop().await;
    let count = apps
        .with_data(app, &version.digest, |data| {
            data.query_row("SELECT count(*) FROM records", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(count, 1);

    let worker = events.start();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let attempts: i64 = events.db().unwrap().query_row(
                "SELECT attempts FROM event_subscription_cursors WHERE subscription=?1 AND app=?2",
                params![id, app],
                |row| row.get(0),
            ).unwrap();
            if attempts == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let first = deliveries().await;
    assert_eq!(first.len(), 1);
    drop(worker);

    let reopened = Arc::new(
        Subscriptions::open(
            root.path(),
            apps.clone(),
            accounts.clone(),
            events.http.clone(),
        )
        .unwrap(),
    );
    drop(events);
    let worker = reopened.start();
    let delivered: Vec<Value> = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let attempts = deliveries().await;
            if attempts.len() >= 2 {
                break attempts;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[0], first[0]);
    assert_eq!(delivered[0], delivered[1]);
    assert_eq!(
        delivered[0]["body"]["data"]["note"],
        "written and delivered"
    );
    let renewed = reopened
        .call(&allowed, "events/subscribe", Some(selector()))
        .await
        .unwrap();
    assert_eq!(renewed["id"], id);
    accounts.revoke_agent(&owner, allowed.grant_id()).unwrap();
    let before = apps.event_head(app).unwrap();
    assert!(
        runtime
            .invoke(
                app,
                "write",
                json!({"note":"rolled back direct","fail":true}),
                InvokeAs::User(owner.clone())
            )
            .await
            .is_err()
    );
    assert_eq!(apps.event_head(app).unwrap(), before);
    let count = apps
        .with_data(app, &version.digest, |data| {
            data.query_row("SELECT count(*) FROM records", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(count, 1);
    runtime
        .invoke(
            app,
            "write",
            json!({"note":"after revocation"}),
            InvokeAs::User(owner.clone()),
        )
        .await
        .unwrap();
    let own = apps
        .next_event(app, Some("note.recorded"), owner.subject(), before)
        .unwrap()
        .unwrap();
    assert_eq!(own.payload["note"], "after revocation");
    assert!(
        apps.next_event(app, Some("note.recorded"), "another member", before)
            .unwrap()
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if reopened
                .db()
                .unwrap()
                .query_row("SELECT count(*) FROM event_subscriptions", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
                == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(deliveries().await, delivered);
    drop(worker);

    let registration = OAuth::new(accounts.clone())
        .register_client(
            &owner,
            ClientRegistration {
                app_tools: Vec::new(),
                name: "Signed callback".into(),
                redirect_uri: "http://127.0.0.1:53201/callback".into(),
                tools: vec![ToolAccess {
                    app: app.into(),
                    tool: "write".into(),
                }],
                permissions: AgentPermissions {
                    subscribe: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let audience = "https://runtap.test/mcp";
    let issued = accounts
        .issue_oauth_fixture_grant(&owner, &registration, audience, &[])
        .unwrap();
    let connected = accounts
        .authenticate_agent(issued.access.token(), audience, Transport::Http)
        .unwrap();
    let entry = reopened
        .call(&connected, "events/subscribe", Some(selector()))
        .await
        .unwrap();
    let id = entry["id"].as_str().unwrap();
    let pending = reopened
        .pending()
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == id)
        .unwrap();
    let host = rusqlite::Connection::open(root.path().join("host.sqlite")).unwrap();
    host.execute(
        "UPDATE oauth_clients SET epoch=1,selection=?2 WHERE id=?1",
        params![
            registration,
            json!([{"app":app,"event":"note.archived"}]).to_string()
        ],
    )
    .unwrap();
    assert!(matches!(
        accounts.require_agent_event(&connected, &access, "note.recorded", false),
        Err(AccountError::Forbidden)
    ));
    runtime
        .invoke(
            app,
            "write",
            json!({"note":"queued while access was removed"}),
            InvokeAs::User(owner.clone()),
        )
        .await
        .unwrap();
    host.execute(
        "UPDATE oauth_clients SET selection=NULL WHERE id=?1",
        [&registration],
    )
    .unwrap();
    assert_eq!(
        accounts
            .require_agent_event(&connected, &access, "note.recorded", false)
            .unwrap(),
        1
    );
    reopened.deliver(pending).await.unwrap();
    assert!(
        reopened
            .db()
            .unwrap()
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM event_subscriptions WHERE id=?1)",
                [id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
    let fresh = reopened
        .call(&connected, "events/subscribe", Some(selector()))
        .await
        .unwrap();
    assert!(fresh["id"].is_string());
    assert_ne!(fresh["id"], id);
    assert_eq!(deliveries().await, delivered);

    let fresh_id = fresh["id"].as_str().unwrap();
    reopened
        .db()
        .unwrap()
        .execute(
            "UPDATE event_subscriptions SET expires_at=?2 WHERE id=?1",
            params![fresh_id, now_millis()],
        )
        .unwrap();
    assert!(reopened.pending().unwrap().is_empty());
    assert_eq!(reopened.next_check().unwrap(), None);
    assert_eq!(deliveries().await, delivered);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned runner assets and the local HTTPS receiver in tests/journeys/provider-oauth"]
async fn shared_sql_handoff_rechecks_source_access_after_restart() {
    use crate::{
        access::{AppRole, users::fixture_principal},
        jobs::{WorkflowOwner, WorkflowRequest, WorkflowStep},
    };

    let (http, callback, key) = event_receiver().await;
    let root = tempfile::tempdir().unwrap();
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let owner = fixture_principal(root.path(), "owner");
    let member = fixture_principal(root.path(), "member");
    let accounts = Arc::new(Accounts::open(root.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([9; 32])))
        .unwrap();
    let apps = AppStore::open(root.path()).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone()).unwrap();
    let now = now_millis();
    let mut steps = Vec::new();
    let mut tools = Vec::new();
    for (app, tool, source) in [
        (
            "records",
            "read",
            r#"
          import { defineApp } from "@runtap/sdk";
          export default defineApp({
            migrations:["CREATE TABLE records (note TEXT)", "INSERT INTO records VALUES ('from records')"],
            tools:{read:{input:{type:"object"},readOnly:true,run:async ctx=>
              (await ctx.sql.query("SELECT note FROM records"))[0]}}
          });
        "#,
        ),
        (
            "reports",
            "publish",
            r#"
          import { defineApp } from "@runtap/sdk";
          const input = {type:"object",properties:{note:{type:"string"}},required:["note"]};
          export default defineApp({
            events:{posted:{visibility:"app",payload:input}},
            tools:{publish:{input,run:async (ctx,data)=>{await ctx.emit("posted",data); return data}}}
          });
        "#,
        ),
    ] {
        apps.create(app).unwrap();
        accounts.register_app(app, &owner).unwrap();
        accounts
            .set_role(app, &owner, &member, Some(AppRole::User))
            .unwrap();
        let revision = apps
            .save_source(
                app,
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: source.as_bytes().to_vec(),
                }],
            )
            .unwrap();
        let version = runtime
            .deploy_new(app, &revision, &owner)
            .await
            .unwrap()
            .digest;
        let effect = runtime.scheduled_effect(app, &version, tool).unwrap();
        steps.push(WorkflowStep {
            target: Schedule {
                app_id: app.into(),
                tool: tool.into(),
                input: json!({}),
                due_at: now,
                effect,
                version,
            },
            selected_accounts: None,
            approval_required: false,
            from_previous: Default::default(),
        });
        tools.push(ToolAccess {
            app: app.into(),
            tool: tool.into(),
        });
    }
    let open = || {
        Arc::new(
            Subscriptions::open(root.path(), apps.clone(), accounts.clone(), http.clone()).unwrap(),
        )
    };
    let events = open();
    let mut ids = Vec::new();
    for (who, scope) in [
        (&owner, &tools[..]),
        (&owner, &tools[1..]),
        (&member, &tools[..]),
    ] {
        let actor = event_grant(&accounts, who, scope, true);
        let selector = json!({"name":"reports.posted","delivery":{"mode":"webhook","url":callback,"secret":key}});
        let subscribed = events
            .call(&actor, "events/subscribe", Some(selector))
            .await
            .unwrap();
        ids.push(subscribed["id"].as_str().unwrap().to_owned());
    }
    drop(events);

    steps[1].from_previous.insert("note".into(), "/note".into());
    let jobs = JobStore::open(root.path().join("jobs.sqlite")).unwrap();
    let plan = jobs
        .create_workflow(
            WorkflowRequest {
                app_id: "records".into(),
                steps,
                owner: Some(WorkflowOwner {
                    subject: owner.subject().into(),
                    personal: true,
                }),
            },
            now,
        )
        .unwrap();
    let scheduler = Scheduler::spawn(jobs.clone(), runtime.clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        while jobs.get(&plan.steps[1].id).unwrap().summary.state != State::Completed {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    scheduler.stop().await;
    accounts.set_role("records", &owner, &member, None).unwrap();
    runtime
        .invoke(
            "reports",
            "publish",
            json!({"note":"local"}),
            InvokeAs::User(owner),
        )
        .await
        .unwrap();

    let restarted = open();
    let _worker = restarted.start();
    let client = http.client();
    let messages = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let messages = received_events(&client, &callback).await;
            if ids.iter().all(|id| {
                messages.iter().any(|message| {
                    message["subscription"] == *id && message["body"]["data"]["note"] == "local"
                })
            }) {
                break messages;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let origins = ids
        .iter()
        .map(|id| {
            messages
                .iter()
                .filter(|message| message["subscription"] == *id)
                .map(|message| message["body"]["data"]["note"].as_str().unwrap())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        origins,
        [vec!["from records", "local"], vec!["local"], vec!["local"]]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires the packaged Workerd assets and local TLS provider fixture"]
async fn events_over_hosted_mcp() {
    use crate::{
        access::{oauth::resource, users::Users},
        mcp::PublishedTools,
        remote::Remote,
        service::{Profile, hosted_test_state},
    };
    use std::time::Instant;

    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
    let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let port = std::env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let ca = std::fs::read(std::env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let http = PublicHttp::fixture(
        std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        reqwest::Certificate::from_pem(&ca).unwrap(),
    );
    let receiver = format!("https://remote.runtap.test:{port}/test-mcp-events");
    let first = format!("whsec_{}", STANDARD.encode([1; 32]));
    let next = format!("whsec_{}", STANDARD.encode([2; 32]));
    let tls = http.client();
    let response = tls
        .post(format!(
            "https://remote.runtap.test:{port}/test-mcp-event-keys"
        ))
        .json(&json!({"keys":[first,next]}))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());

    let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([9; 32])))
        .unwrap();
    let users = Arc::new(Users::open(profile.dir()).unwrap());
    let apps = AppStore::open(profile.dir()).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone()).unwrap();
    let time = now_millis() / 1000;
    let invite = users.provision_operator("Event Operator", time).unwrap();
    users.enroll(&invite.subject, &invite.token, time).unwrap();
    let owner = Principal::new(invite.subject);
    let source = br#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
          migrations:["CREATE TABLE records (note TEXT NOT NULL)"],
          events:{"note.recorded":{
            payload:{type:"object",properties:{note:{type:"string"}},required:["note"]},
            filters:{bucket:{type:"string"},rank:{type:"number"}},
          }},
          tools:{write:{
            input:{type:"object",properties:{note:{type:"string"},fail:{type:"boolean"}},required:["note"]},
            async run(ctx,{note,fail}) {
              await ctx.sql.execute("INSERT INTO records VALUES (?)",[note]);
              await ctx.emit("note.recorded",{note},{bucket:note.split(":")[0],rank:1});
              if(fail) throw new Error("rollback");
              return {note};
            },
          }},
        });
    "#;
    for name in ["sender", "private-sender"] {
        apps.create(name).unwrap();
        accounts.register_app(name, &owner).unwrap();
        let revision = apps
            .save_source(
                name,
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: source.to_vec(),
                }],
            )
            .unwrap();
        runtime.deploy_new(name, &revision, &owner).await.unwrap();
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{address}");
    let host = hosted_test_state(
        profile.clone(),
        accounts.clone(),
        users,
        http.clone(),
        Some(Path::new(&assets)),
        &origin,
    );
    let tokens = |allowed| {
        accounts
            .issue_agent_grant(
                &owner,
                &resource(&host),
                Transport::Http,
                GrantScope {
                    tools: &[ToolAccess {
                        app: "sender".into(),
                        tool: "write".into(),
                    }],
                    permissions: AgentPermissions {
                        subscribe: allowed,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Duration::from_secs(120),
            )
            .unwrap()
    };
    let grant = tokens(true);
    let other = tokens(true);
    let denied = tokens(false);
    let dispatch = Arc::new(
        PublishedTools::new(
            profile.dir(),
            accounts.clone(),
            Some(runtime.clone()),
            None,
            Remote::open(profile.dir(), accounts.clone()).unwrap(),
            apps.clone(),
            http.clone(),
        )
        .unwrap(),
    );
    let worker = dispatch.spawn_event_delivery();
    let routes = crate::mcp::routes(accounts.clone(), dispatch, Arc::from(origin.as_str()));
    let router = crate::service::router(host, routes);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http_client = reqwest::Client::new();
    let endpoint = format!("http://{address}/mcp");
    let rpc = |token: &str, method: &str, mut params: Value| {
        let version = "2026-07-28";
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{}});
        let mut request = http_client
            .post(&endpoint)
            .bearer_auth(token)
            .header("MCP-Protocol-Version", version)
            .header("Mcp-Method", method)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        if method == "tools/call" {
            request = request.header("Mcp-Name", params["name"].as_str().unwrap());
        }
        async move {
            let response = request.send().await.unwrap();
            let code = response.status();
            let raw = response.text().await.unwrap();
            serde_json::from_str::<Value>(&raw)
                .unwrap_or_else(|_| panic!("MCP returned {code}: {raw}"))
        }
    };
    let subscribe = |name: &str, key: &str, arguments: Value| {
        json!({
            "name":name,"arguments":arguments,
            "delivery":{"mode":"webhook","url":receiver,"secret":key},"ttlMs":5000
        })
    };
    let messages = || async {
        tls.get(&receiver)
            .send()
            .await
            .unwrap()
            .json::<Vec<Value>>()
            .await
            .unwrap()
    };
    let tool = |note: &str, fail| {
        rpc(
            grant.token(),
            "tools/call",
            json!({"name":"sender.write","arguments":{"note":note,"fail":fail}}),
        )
    };
    let await_event = |id: String, note: &'static str| async move {
        let start = Instant::now();
        loop {
            let seen = messages().await;
            if let Some(item) = seen.into_iter().find(|msg| {
                msg["kind"] == "event"
                    && msg["subscription"] == id
                    && (msg["body"]["data"]["note"] == note
                        || msg["body"]["data"]["data"]["note"] == note)
            }) {
                return item;
            }
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "no signed event for {note}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };

    let discover = rpc(grant.token(), "server/discover", json!({})).await;
    assert!(
        discover["result"]["capabilities"]["events"].is_object(),
        "{discover}"
    );
    let list = rpc(grant.token(), "events/list", json!({})).await;
    let discovered = list["result"]["events"].as_array().unwrap();
    assert_eq!(discovered.len(), 2);
    assert_eq!(discovered[0]["name"], "runtap.app_event");
    assert_eq!(discovered[1]["name"], "sender.note.recorded");
    assert_eq!(
        discovered[1]["inputSchema"]["properties"]["rank"]["type"],
        "number"
    );
    assert_eq!(
        discovered[1]["payloadSchema"]["properties"]["note"]["type"],
        "string"
    );
    let tools = rpc(grant.token(), "tools/list", json!({})).await;
    assert!(
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "__runtap.events")
    );
    assert_eq!(
        rpc(denied.token(), "events/list", json!({})).await["error"]["code"],
        -32012
    );
    assert_eq!(
        rpc(
            grant.token(),
            "events/subscribe",
            subscribe("private-sender.note.recorded", &first, json!({}))
        )
        .await["error"]["code"],
        -32011
    );
    assert_eq!(
        rpc(
            grant.token(),
            "events/subscribe",
            subscribe("sender.note.recorded", &first, json!({"bucket":3}))
        )
        .await["error"]["code"],
        -32602
    );
    let invalid = format!("whsec_{}", STANDARD.encode([3; 32]));
    assert_eq!(
        rpc(
            grant.token(),
            "events/subscribe",
            subscribe(
                "sender.note.recorded",
                &invalid,
                json!({"bucket":"shipping","rank":1})
            )
        )
        .await["error"]["code"],
        -32015
    );
    assert!(messages().await.is_empty());
    let direct = subscribe(
        "sender.note.recorded",
        &first,
        json!({"bucket":"shipping","rank":1}),
    );
    let subscribed = rpc(grant.token(), "events/subscribe", direct.clone()).await;
    let id = subscribed["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{subscribed}"))
        .to_owned();
    let deadline: jiff::Timestamp = subscribed["result"]["refreshBefore"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((57_000..=60_000).contains(&(deadline.as_millisecond() - now_millis())));
    let mut renewed_params = direct;
    renewed_params["arguments"]["rank"] = json!(1.0);
    let renewed = rpc(grant.token(), "events/subscribe", renewed_params).await;
    assert_eq!(renewed["result"]["id"], id);
    assert_eq!(messages().await.len(), 1);
    let broad = rpc(
        grant.token(),
        "events/subscribe",
        subscribe("runtap.app_event", &first, json!({})),
    )
    .await;
    let broad_id = broad["result"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{broad}"))
        .to_owned();
    let candidate = subscribe(
        "sender.note.recorded",
        &first,
        json!({"bucket":"preflight"}),
    );
    let before_lock = messages().await.len();
    accounts.lock().unwrap();
    let locked = rpc(other.token(), "events/subscribe", candidate.clone()).await;
    let locked_challenges = messages().await.len() - before_lock;
    accounts
        .unlock(VaultKey::new(Zeroizing::new([9; 32])))
        .unwrap();
    let mut additional = Vec::new();
    for index in 0..MAX_PER_SUBJECT - 2 {
        let params = subscribe(
            "sender.note.recorded",
            &first,
            json!({"bucket":format!("quota-{index}")}),
        );
        let registered = rpc(grant.token(), "events/subscribe", params.clone()).await;
        assert!(registered["result"]["id"].is_string(), "{registered}");
        additional.push(params);
    }
    let before_quota = messages().await.len();
    let at_quota = rpc(other.token(), "events/subscribe", candidate).await;
    let quota_challenges = messages().await.len() - before_quota;
    eprintln!(
        "Event registration HTTPS challenges with a locked vault: {locked_challenges}; at subject quota: {quota_challenges}"
    );
    assert_eq!((locked_challenges, quota_challenges), (0, 0));
    assert_eq!(
        locked["error"]["message"],
        "Unlock the account vault before subscribing."
    );
    assert_eq!(
        at_quota["error"]["message"],
        "The event subscription limit was reached."
    );
    let renewed_at_quota = rpc(
        grant.token(),
        "events/subscribe",
        subscribe(
            "sender.note.recorded",
            &first,
            json!({"bucket":"shipping","rank":1}),
        ),
    )
    .await;
    assert_eq!(renewed_at_quota["result"]["id"], id);
    assert_eq!(messages().await.len(), before_quota);
    for params in additional {
        assert_eq!(
            rpc(grant.token(), "events/unsubscribe", params).await["result"]["resultType"],
            "complete"
        );
    }

    let result = tool("other:filtered", false).await;
    assert_eq!(
        result["result"]["structuredContent"]["note"], "other:filtered",
        "{result}"
    );
    let failed = tool("shipping:rollback", true).await;
    assert_eq!(
        failed["error"]["data"]["reason"], "app_rejected",
        "{failed}"
    );
    let result = tool("shipping:first", false).await;
    assert_eq!(
        result["result"]["structuredContent"]["note"], "shipping:first",
        "{result}"
    );
    let direct = await_event(id.clone(), "shipping:first").await;
    assert_eq!(direct["body"]["name"], "sender.note.recorded");
    assert_eq!(direct["valid"], json!([0]));
    let wrapped = await_event(broad_id.clone(), "other:filtered").await;
    assert_eq!(wrapped["body"]["data"]["app"], "sender");
    assert_eq!(wrapped["body"]["data"]["event"], "note.recorded");
    assert!(
        messages()
            .await
            .iter()
            .all(|msg| msg["body"]["data"]["note"] != "other:filtered"
                && msg["body"]["data"]["data"]["note"] != "shipping:rollback")
    );
    eprintln!(
        "PASS MCP event discovery, selector validation and denied scope, HTTPS challenge, TTL clamp/renewal, direct and broad filtered delivery, and failed invocation rollback"
    );

    let rotate = rpc(
        grant.token(),
        "events/subscribe",
        subscribe(
            "sender.note.recorded",
            &next,
            json!({"bucket":"shipping","rank":1}),
        ),
    )
    .await;
    assert_eq!(rotate["result"]["id"], id);
    assert!(
        messages()
            .await
            .iter()
            .any(|msg| msg["kind"] == "verification"
                && msg["subscription"] == id
                && msg["valid"] == json!([0, 1]))
    );
    let remove = json!({"name":"sender.note.recorded","arguments":{"bucket":"shipping","rank":1},"delivery":{"mode":"webhook","url":receiver}});
    assert_eq!(
        rpc(other.token(), "events/unsubscribe", remove.clone()).await["result"]["resultType"],
        "complete"
    );
    let _ = tool("shipping:rotated", false).await;
    assert_eq!(
        await_event(id.clone(), "shipping:rotated").await["valid"],
        json!([0, 1])
    );
    assert_eq!(
        rpc(grant.token(), "events/unsubscribe", remove.clone()).await["result"]["resultType"],
        "complete"
    );
    assert_eq!(
        rpc(grant.token(), "events/unsubscribe", remove).await["result"]["resultType"],
        "complete"
    );
    let _ = tool("shipping:after-revoke", false).await;
    let _ = await_event(broad_id.clone(), "shipping:after-revoke").await;
    assert!(
        messages()
            .await
            .iter()
            .all(|msg| !(msg["subscription"] == id
                && msg["body"]["data"]["note"] == "shipping:after-revoke"))
    );
    eprintln!(
        "PASS Standard Webhooks dual-key rotation, unsubscribe ownership and idempotence, and stopped direct delivery while broad remained active"
    );
    drop(worker);
    server.abort();
}
