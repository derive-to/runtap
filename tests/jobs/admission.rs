use super::*;

async fn deploy(host: &Host, source: &str) -> Value {
    value(
        host.admin(Method::POST, "/api/apps", Some(json!({"id":"policy"})))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let saved = value(
        host.admin(
            Method::PUT,
            "/api/apps/policy/source",
            Some(json!({"files":[{"path":"app.ts","base64":STANDARD.encode(source)}]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    value(
        host.admin(Method::POST, "/api/apps/policy/deploy", Some(saved))
            .await,
        StatusCode::OK,
    )
    .await
}

const POLICY: &str = r#"
    import { defineApp } from "@runtap/sdk";
    export default defineApp({
      tools: {
        report: {
          input: {type:"object", properties:{amount:{type:"integer"}}, required:["amount"]},
          approval: async ({ toolInput: { amount } }) =>
            amount < 0 ? "denied" : amount >= 100 ? "user-approval" : "approved",
          run: async (_, input) => input,
        },
      },
      schedules: {
        denied: {tool:"report", run_as:"personal", input:{amount:-1}, cadence:{every_seconds:3600}},
      }
    });
"#;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn tool_policy_applies_with_and_without_a_version_precondition() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let version = deploy(&host, POLICY).await;
    let due = runtap::jobs::now_millis() + 3600000;
    for route in ["jobs", "schedules"] {
        let path = format!("/api/apps/policy/{route}");
        let mut body =
            json!({"tool":"report","input":{"amount":-1},"due_at":due,"run_as":"personal"});
        if route == "schedules" {
            body["every_seconds"] = json!(3600);
        }
        let post = |tag: Option<&str>, body: &Value| {
            let req = host
                .client
                .post(format!("{}{path}", host.origin))
                .header(ORIGIN, &host.origin)
                .header(COOKIE, &host.cookie)
                .json(body);
            match tag {
                Some(version) => req.header("If-Match", format!("\"{version}\"")),
                None => req,
            }
            .send()
        };
        let stale = post(Some(&"0".repeat(64)), &body).await.unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        for tag in [version["digest"].as_str(), None] {
            let result = value(post(tag, &body).await.unwrap(), StatusCode::FORBIDDEN).await;
            assert_eq!(
                result["error"],
                "The app's approval rule denied this input."
            );
        }
        let saved = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
        assert_eq!(saved, json!([]));
        for (amount, review) in [(100, true), (50, false)] {
            body["input"]["amount"] = json!(amount);
            let accepted = value(post(None, &body).await.unwrap(), StatusCode::CREATED).await;
            if route == "jobs" {
                assert_eq!(
                    accepted["state"],
                    if review {
                        "awaiting_approval"
                    } else {
                        "pending"
                    }
                );
            } else {
                assert_eq!(accepted["approval_required"], review);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn automatic_approval_cannot_enable_a_denied_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let version = deploy(&host, POLICY).await;
    let body = json!({"name":"denied","version":version["digest"],"browser_approval":false});
    let response = host
        .admin(
            Method::POST,
            "/api/apps/policy/declared-schedules/enable",
            Some(body),
        )
        .await;
    let result = value(response, StatusCode::FORBIDDEN).await;
    assert_eq!(
        result["error"],
        "The app's approval rule denied this input."
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn literal_workflow_steps_apply_policy_before_the_first_run() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    deploy(&host, POLICY).await;
    let path = "/api/apps/policy/workflows";
    let mut body = json!({
        "due_at":runtap::jobs::now_millis() + 3_600_000,
        "steps":[
            {"tool":"report","input":{"amount":1}},
            {"tool":"report","input":{"amount":-1},"approval_required":true}
        ]
    });
    let denied = value(
        host.admin(Method::POST, path, Some(body.clone())).await,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(
        denied["error"],
        "The app's approval rule denied this input."
    );
    body["steps"][1] = json!({"tool":"report","input":{"amount":100}});
    let accepted = value(
        host.admin(Method::POST, path, Some(body)).await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(accepted["steps"][0]["state"], "pending");
    assert_eq!(accepted["steps"][1]["state"], "awaiting_approval");
}

async fn ledger(host: &Host) {
    value(
        host.admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"ledger"})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn impossible_destinations_never_start_the_first_ledger_write() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    ledger(&host).await;
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({tools:{
            deliver: {
                input:{ type:"object", allOf:[{required:["recipient"]}] },
                run: (_, input) => input,
            },
            contact: {
                input:{ type:"object", anyOf:[{required:["email"]}, {required:["phone"]}] },
                run: (_, input) => input,
            },
            priority: {
                input:{ type:"object", properties:{ priority:{oneOf:[{type:"number"}, {type:"integer"}]} } },
                run: (_, input) => input,
            },
            address: {
                input:{ type:"object", oneOf:[{required:["person"]}, {required:["team"]}] },
                run: (_, input) => input,
            }
        }});
    "#;
    deploy(&host, source).await;
    let path = "/api/apps/ledger/workflows";
    for (input, field) in [
        (json!({}), "mesage"),
        (json!({"message":"literal"}), "extra"),
    ] {
        let plan = json!({"due_at":0,"steps":[
            {"tool":"record","input":{"message":"first"}},
            {"tool":"record","input":input,"from_previous":{(field):"/saved"}}
        ]});
        let reply = host.admin(Method::POST, path, Some(plan)).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    }
    for (tool, input) in [
        ("deliver", json!({})),
        ("contact", json!({})),
        ("address", json!({})),
        ("address", json!({"person":"Sam","team":"Support"})),
        ("priority", json!({"priority":1})),
    ] {
        let incomplete = json!({"due_at":0,"steps":[
            {"tool":"record","input":{"message":"first"}},
            {"app_id":"policy","tool":tool,"input":input,"from_previous":{"message":"/saved"}}
        ]});
        let rejected = host.admin(Method::POST, path, Some(incomplete)).await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{tool}");
    }
    let runs = value(host.admin(Method::GET, path, None).await, StatusCode::OK).await;
    assert_eq!(runs, json!([]));
    let list = host
        .admin(Method::POST, "/api/apps/ledger/tools/list", Some(json!({})))
        .await;
    assert_eq!(value(list, StatusCode::OK).await, json!({"notes":[]}));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn mapped_inputs_still_check_literals_and_allow_dynamic_fields() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
          tools: {
            nonnull: {
              input: {
                type: "object",
                anyOf: [{required:["channel"]}, {properties:{extra:{type:"string"}}}],
                oneOf: [{properties:{extra:{type:["null","string"]}}}, {properties:{extra:{type:"null"}}}],
                propertyNames: { pattern: "^extra" },
                additionalProperties: { if: { type: "null" }, then: false }
              },
              run: async (_,input) => input,
            },
            copy: {
              input: {
                type: "object",
                properties: { title: { type: "string", minLength: 1 } },
                required: ["title"],
                patternProperties: { "^item-": { type: "string" } },
                additionalProperties: false,
                if: { properties: {"item-a": {type:"null"}}, required: ["item-a"] },
                then: { required: ["other"] }
              },
              run: async (_,input) => input,
            }
          }
        });
    "#;
    deploy(&host, source).await;
    let path = "/api/apps/policy/workflows";
    let mut plan = json!({"due_at":0,"steps":[
        {"tool":"copy","input":{"title":"mapped"}},
        {"tool":"copy","input":{},"from_previous":{"item-a":"/title"}},
        {"tool":"nonnull","input":{},"from_previous":{"extra":"/item-a"}}
    ]});
    for input in [json!({"title":""}), json!({})] {
        plan["steps"][1]["input"] = input;
        let reply = host.admin(Method::POST, path, Some(plan.clone())).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    }
    plan["steps"][1]["input"] = json!({"title":"kept"});
    let mut invalid_name = plan.clone();
    invalid_name["steps"][2]["from_previous"] = json!({"typo":"/item-a"});
    let reply = host.admin(Method::POST, path, Some(invalid_name)).await;
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    let created = value(
        host.admin(Method::POST, path, Some(plan)).await,
        StatusCode::CREATED,
    )
    .await;
    let job = format!(
        "/api/apps/policy/jobs/{}",
        created["steps"][1]["id"].as_str().unwrap()
    );
    let done = wait_workflow(&host, &job, |v| v["job"]["state"] == "completed").await;
    assert_eq!(done["result"], json!({"title":"kept","item-a":"mapped"}));
    let job = format!(
        "/api/apps/policy/jobs/{}",
        created["steps"][2]["id"].as_str().unwrap()
    );
    let done = wait_workflow(&host, &job, |v| v["job"]["state"] == "completed").await;
    assert_eq!(done["result"], json!({"extra":"mapped"}));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn invalid_resolved_input_never_reaches_a_review() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    ledger(&host).await;
    let plan = json!({"due_at":0,"steps":[
        {"tool":"record","input":{"message":"first"}},
        {"tool":"record","input":{},"from_previous":{"message":"/id"},"approval_required":true},
        {"tool":"record","input":{"message":"last"}}
    ]});
    let path = "/api/apps/ledger/workflows";
    let created = value(
        host.admin(Method::POST, path, Some(plan)).await,
        StatusCode::CREATED,
    )
    .await;
    let run = format!("{path}/{}", created["id"].as_str().unwrap());
    let done = wait_workflow(&host, &run, |v| v["steps"][0]["state"] == "completed").await;
    assert_eq!(done["steps"][1]["state"], "failed");
    assert_eq!(done["steps"][2]["state"], "cancelled");
    let step = format!(
        "/api/apps/ledger/jobs/{}",
        created["steps"][1]["id"].as_str().unwrap()
    );
    let job = value(host.admin(Method::GET, &step, None).await, StatusCode::OK).await;
    assert_eq!(job["failure"], "invalid_input");
    assert!(job["input_json"].is_null());
    assert_eq!(
        host.admin(Method::GET, &format!("{step}/approval"), None)
            .await
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn unreadable_destination_does_not_hold_completed_writes_or_starve_other_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let sources = ["first", "second", "third", "fourth"];
    for app in sources.into_iter().chain(["handoff", "other"]) {
        value(
            host.admin(
                Method::POST,
                "/api/catalog/install",
                Some(json!({"entry":"ledger","id":app})),
            )
            .await,
            StatusCode::OK,
        )
        .await;
    }
    let mut runs = Vec::new();
    for app in sources {
        let path = format!("/api/apps/{app}/workflows");
        let plan = json!({"due_at":0,"steps":[
            {"tool":"record","input":{"message":app},"approval_required":true},
            {"app_id":"handoff","tool":"record","input":{},"from_previous":{"message":"/saved"},"approval_required":true}
        ]});
        let run = value(
            host.admin(Method::POST, &path, Some(plan)).await,
            StatusCode::CREATED,
        )
        .await;
        let first = run["steps"][0]["id"].as_str().unwrap();
        let second = run["steps"][1]["id"].as_str().unwrap();
        runs.push((
            app,
            format!("/api/apps/{app}/jobs/{first}"),
            format!("/api/apps/handoff/jobs/{second}"),
        ));
    }
    let destination = rusqlite::Connection::open(profile.join("apps/handoff.sqlite3")).unwrap();
    destination
        .execute_batch("ALTER TABLE __runtap_builds RENAME COLUMN manifest TO unavailable")
        .unwrap();
    for (_, first, _) in &runs {
        assert_eq!(host.approve(first).await.status(), StatusCode::NO_CONTENT);
    }
    let jobs = "/api/apps/other/jobs";
    let healthy = value(
        host.admin(
            Method::POST,
            jobs,
            Some(json!({"tool":"record","input":{"message":"independent"},"due_at":1})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    wait_job(&host, jobs, &healthy["id"]).await;
    for (app, first, _) in &runs {
        let saved = wait_workflow(&host, first, |v| v["job"]["state"] == "completed").await;
        assert_eq!(saved["result"], json!({"id":1,"saved":app}));
    }
    drop(host.daemon);
    destination
        .execute_batch("ALTER TABLE __runtap_builds RENAME COLUMN unavailable TO manifest")
        .unwrap();
    drop(destination);
    let host = Host::start(&profile).await;
    for (app, first, second) in runs {
        let saved = value(host.admin(Method::GET, &first, None).await, StatusCode::OK).await;
        assert_eq!(saved["job"]["state"], "completed");
        assert_eq!(saved["result"], json!({"id":1,"saved":app}));
        let failed = value(host.admin(Method::GET, &second, None).await, StatusCode::OK).await;
        assert_eq!(failed["failure"], "version_unavailable");
        assert!(failed["job"]["dispatched_at"].is_null());
        let list = format!("/api/apps/{app}/tools/list");
        let notes = value(
            host.admin(Method::POST, &list, Some(json!({}))).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(notes, json!({"notes":[{"id":1,"message":app}]}));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn recurring_handoff_waits_for_all_manifests_before_the_first_write() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    ledger(&host).await;
    deploy(&host, POLICY).await;
    let path = "/api/apps/ledger/workflows";
    let plan = json!({"due_at":runtap::jobs::now_millis()+3600000, "every_seconds":3600,"steps":[
        {"tool":"record","input":{"message":"source"}},
        {"app_id":"policy","tool":"report","input":{},"from_previous":{"amount":"/id"}}
    ]});
    let rule = value(
        host.admin(Method::POST, path, Some(plan)).await,
        StatusCode::CREATED,
    )
    .await;
    let destination = rusqlite::Connection::open(profile.join("apps/policy.sqlite3")).unwrap();
    destination
        .execute_batch("ALTER TABLE __runtap_builds RENAME COLUMN manifest TO unavailable")
        .unwrap();
    let run = format!(
        "/api/apps/ledger/schedules/{}/run",
        rule["id"].as_str().unwrap()
    );
    value(
        host.admin(Method::POST, &run, None).await,
        StatusCode::CONFLICT,
    )
    .await;
    let queue = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
    let jobs = "/api/apps/ledger/jobs";
    for due in [1, 3600001] {
        assert_eq!(
            queue
                .execute(
                    "UPDATE recurring_schedules SET next_due=?2 WHERE id=?1",
                    rusqlite::params![rule["id"].as_str().unwrap(), due]
                )
                .unwrap(),
            1
        );
        let heartbeat = value(
            host.admin(
                Method::POST,
                jobs,
                Some(json!({"tool":"list","input":{},"due_at":due+1})),
            )
            .await,
            StatusCode::CREATED,
        )
        .await;
        wait_job(&host, jobs, &heartbeat["id"]).await;
        let runs = value(host.admin(Method::GET, path, None).await, StatusCode::OK).await;
        assert_eq!(runs, json!([]));
        let list = host
            .admin(Method::POST, "/api/apps/ledger/tools/list", Some(json!({})))
            .await;
        assert_eq!(value(list, StatusCode::OK).await, json!({"notes":[]}));
    }
    let rules = value(
        host.admin(Method::GET, "/api/automations", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(rules[0]["issue"], "Version unavailable");
    destination
        .execute_batch("ALTER TABLE __runtap_builds RENAME COLUMN unavailable TO manifest")
        .unwrap();
    let done = wait_workflow(&host, path, |runs| {
        runs[0]["steps"][1]["state"] == "completed"
    })
    .await;
    assert_eq!(done.as_array().unwrap().len(), 1);
    let list = host
        .admin(Method::POST, "/api/apps/ledger/tools/list", Some(json!({})))
        .await;
    assert_eq!(
        value(list, StatusCode::OK).await["notes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
