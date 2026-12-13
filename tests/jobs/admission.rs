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
