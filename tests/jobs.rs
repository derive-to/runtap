use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Client, Method, Response, StatusCode,
    header::{COOKIE, ORIGIN, SET_COOKIE},
};
use serde_json::{Value, json};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Host {
    daemon: Daemon,
    client: Client,
    origin: String,
    cookie: String,
}

impl Host {
    async fn start(profile: &Path) -> Self {
        let assets = std::env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
        let (daemon, origin, token) = tokio::task::spawn_blocking({
            let profile = profile.to_owned();
            move || {
                let mut daemon = Daemon(
                    Command::new(env!("CARGO_BIN_EXE_runtap"))
                        .env("HOME", profile.parent().unwrap())
                        .env_remove("RUNTAP_VAULT_KEY_FILE")
                        .arg("--profile")
                        .arg(profile)
                        .arg("serve")
                        .env("RUNTAP_RUNNER_ASSETS", assets)
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap(),
                );
                let mut stdout = BufReader::new(daemon.0.stdout.take().unwrap());
                let mut ready = String::new();
                let mut pairing = String::new();
                stdout.read_line(&mut ready).unwrap();
                stdout.read_line(&mut pairing).unwrap();
                let origin = ready
                    .strip_prefix("Ready ")
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .to_owned();
                let token = pairing.trim().split_once("#pair=").unwrap().1.to_owned();
                (daemon, origin, token)
            }
        })
        .await
        .unwrap();
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let paired = client
            .post(format!("{origin}/api/pair"))
            .header(ORIGIN, &origin)
            .json(&json!({"token":token}))
            .send()
            .await
            .unwrap();
        assert_eq!(paired.status(), StatusCode::NO_CONTENT);
        let cookie = paired
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        Self {
            daemon,
            client,
            origin,
            cookie,
        }
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let request = self
            .client
            .request(method, format!("{}{path}", self.origin))
            .header(ORIGIN, &self.origin)
            .header(COOKIE, &self.cookie);
        match body {
            Some(body) => request.json(&body),
            None => request,
        }
        .send()
        .await
        .unwrap()
    }

    async fn decide(&self, run: &str, token: &Value) -> StatusCode {
        self.admin(
            Method::POST,
            &format!("{run}/approve"),
            Some(json!({"token":token})),
        )
        .await
        .status()
    }

    async fn approve(&self, run: &str) -> Response {
        let reviewed = value(
            self.admin(Method::GET, &format!("{run}/approval"), None)
                .await,
            StatusCode::OK,
        )
        .await;
        self.admin(
            Method::POST,
            &format!("{run}/approve"),
            Some(json!({"token": reviewed["token"]})),
        )
        .await
    }

    async fn push(&self, path: &str, key: &str, delivery: &str, body: Value) -> Response {
        self.client
            .post(format!("{}{path}", self.origin))
            .bearer_auth(key)
            .header("Idempotency-Key", delivery)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
}

async fn value(reply: Response, expected: StatusCode) -> Value {
    if reply.status() != expected {
        let status = reply.status();
        let url = reply.url().path().to_owned();
        let body = reply.text().await.unwrap();
        panic!("{url} expected {expected}, received {status}: {body}");
    }
    reply.json().await.unwrap()
}

async fn wait_workflow(host: &Host, path: &str, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view = value(host.admin(Method::GET, path, None).await, StatusCode::OK).await;
            if predicate(&view) {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("workflow reaches the expected state")
}

async fn wait_job(host: &Host, jobs: &str, job: &Value) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view = value(host.admin(Method::GET, jobs, None).await, StatusCode::OK).await;
            if view
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == *job && entry["state"] == "completed")
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("delivery job completes");
}

async fn deploy_authored(host: &Host, app: &str) -> Value {
    let source = include_str!("fixtures/authored-workflow.ts");
    value(
        host.admin(
            Method::POST,
            "/api/apps",
            Some(json!({"id":"workflow-ledger"})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let saved = value(
        host.admin(
            Method::PUT,
            &format!("{app}/source"),
            Some(json!({
                "files":[{"path":"app.ts","base64":STANDARD.encode(source)}],
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    value(
        host.admin(
            Method::POST,
            &format!("{app}/deploy"),
            Some(json!({"revision":saved["revision"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_reviews_expire_on_termination_and_never_offer_oversized_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let mut host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let runs = format!("{app}/workflow-runs");
    for via_sdk in [false, true] {
        let start = json!({"workflow":"gated","input":{"text":"draft"}});
        let run = value(
            host.admin(Method::POST, &runs, Some(start)).await,
            StatusCode::CREATED,
        )
        .await;
        let path = format!("{runs}/{}", run["id"].as_str().unwrap());
        let waiting = wait_workflow(&host, &path, |r| r["review"].is_object()).await;
        let decision = format!("{app}/jobs/{}", waiting["review"]["id"].as_str().unwrap());
        let preview = value(
            host.admin(Method::GET, &format!("{decision}/approval"), None)
                .await,
            StatusCode::OK,
        )
        .await;
        let closed = if via_sdk {
            host.admin(
                Method::POST,
                &format!("{app}/tools/stop"),
                Some(json!({"run":run["id"]})),
            )
            .await
        } else {
            host.admin(Method::DELETE, &path, None).await
        };
        let stopped = value(closed, StatusCode::OK).await;
        assert_eq!(stopped["status"], "terminated");
        assert!(stopped.get("review").is_none());
        drop(host.daemon);
        host = Host::start(&profile).await;
        assert_eq!(
            value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await,
            stopped
        );
        assert_eq!(
            host.decide(&decision, &preview["token"]).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            value(
                host.admin(Method::GET, "/api/mcp/pending", None).await,
                StatusCode::OK
            )
            .await["jobs"],
            json!([])
        );
    }
    let body = json!({"workflow":"expanded","input":{"text":"A".repeat(25*1024)}});
    let run = value(
        host.admin(Method::POST, &runs, Some(body)).await,
        StatusCode::CREATED,
    )
    .await;
    let path = format!("{runs}/{}", run["id"].as_str().unwrap());
    let refused = wait_workflow(&host, &path, |r| {
        r["review"].is_object() || r["status"] == "errored"
    })
    .await;
    assert_eq!(refused["error"], "step input too large or deeply nested");
    assert!(refused.get("review").is_none());
    assert_eq!(
        value(
            host.admin(Method::GET, "/api/mcp/pending", None).await,
            StatusCode::OK
        )
        .await["jobs"],
        json!([])
    );
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 0);
}

async fn personal_reporter(host: &Host, label: &str) -> String {
    let source = json!({"label":label, "origin":"https://reporter.example.test", "token":format!("synthetic-{label}")});
    let account = value(
        host.admin(Method::POST, "/api/accounts", Some(source))
            .await,
        StatusCode::CREATED,
    )
    .await;
    account["id"].as_str().unwrap().to_owned()
}

async fn link_reporter(host: &Host, id: &str) {
    let reply = host
        .admin(
            Method::PUT,
            "/api/apps/workflow-ledger/accounts/reporter",
            Some(json!({"account":id})),
        )
        .await;
    assert_eq!(reply.status(), StatusCode::NO_CONTENT);
}

fn mutation_receipts(profile: &Path) -> i64 {
    rusqlite::Connection::open(profile.join("apps/workflow-ledger.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT count(*) FROM __runtap_job_receipts WHERE job GLOB 'workflow-*'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn withhold_checkpoint(profile: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER unavailable_checkpoint BEFORE INSERT ON authored_workflow_checkpoints
        BEGIN SELECT RAISE(ABORT,'checkpoint unavailable'); END;",
    )
    .unwrap();
    db
}

async fn wait_for_committed_write(host: &Host, profile: &Path, run: &str) {
    let count = "/api/apps/workflow-ledger/tools/count";
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let committed = value(
                host.admin(Method::POST, count, Some(json!({}))).await,
                StatusCode::OK,
            )
            .await;
            if committed["total"] == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mutation committed before checkpoint");
    let interrupted = value(host.admin(Method::GET, run, None).await, StatusCode::OK).await;
    assert_eq!(interrupted["status"], "running");
    assert_eq!(interrupted["step"], "save");
    assert_eq!(mutation_receipts(profile), 1);
}

fn crash_before_checkpoint(host: Host, db: &rusqlite::Connection) {
    drop(host.daemon);
    db.execute_batch("DROP TRIGGER unavailable_checkpoint")
        .unwrap();
}

async fn interrupt_reviewed_write(
    host: Host,
    profile: &Path,
    run: &str,
    save: &str,
    token: &Value,
    replacement: &str,
) -> Host {
    let db = withhold_checkpoint(profile);
    let (a, b) = tokio::join!(host.decide(save, token), host.decide(save, token));
    assert_ne!(a.is_success(), b.is_success());
    wait_for_committed_write(&host, profile, run).await;
    link_reporter(&host, replacement).await;
    crash_before_checkpoint(host, &db);
    Host::start(profile).await
}

async fn start_fixture_workflow(host: &Host, name: &str) -> String {
    let path = "/api/apps/workflow-ledger/workflow-runs";
    let request = json!({"workflow": name, "input":{"text":"A"}});
    let run = value(
        host.admin(Method::POST, path, Some(request)).await,
        StatusCode::CREATED,
    )
    .await;
    format!("{path}/{}", run["id"].as_str().unwrap())
}

fn step_review(run: &Value) -> String {
    format!(
        "/api/apps/workflow-ledger/jobs/{}",
        run["review"]["id"].as_str().unwrap()
    )
}

async fn rotate_reporter_token(host: &Host, work: &str) {
    let rotated = host
        .admin(
            Method::PUT,
            &format!("/api/accounts/{work}"),
            Some(json!({"token":"synthetic-replacement"})),
        )
        .await;
    assert_eq!(rotated.status(), StatusCode::NO_CONTENT);
}

fn set_workflow_due(profile: &Path, run: &Value, state: &str, due: i64) {
    let db = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE scheduled_jobs SET due_at=?3 WHERE id=?1 AND state=?2",
            rusqlite::params![run["id"].as_str().unwrap(), state, due],
        )
        .unwrap(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn termination_waits_for_a_local_commit_that_passed_its_final_live_check() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    deploy_authored(&host, "/api/apps/workflow-ledger").await;
    drop(host.daemon);
    let app = profile.join("apps/workflow-ledger.sqlite3");
    let mut reader = Daemon(
        Command::new("node")
            .args([
                "--input-type=module",
                "-e",
                r#"
                import { DatabaseSync } from "node:sqlite";
                const db = new DatabaseSync(process.argv[1]);
                db.exec("PRAGMA journal_mode=DELETE; BEGIN");
                console.log(db.prepare("SELECT count(*) AS total FROM records").get().total);
                process.stdin.resume();
            "#,
            ])
            .arg(&app)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(reader.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "0");
    let host = Host::start(&profile).await;
    let probe = rusqlite::Connection::open(&app).unwrap();
    probe.busy_timeout(Duration::ZERO).unwrap();
    let path = start_fixture_workflow(&host, "quick").await;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match probe.query_row("SELECT count(*) FROM records", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Err(error)
                    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) =>
                {
                    break;
                }
                count => assert_eq!(count.unwrap(), 0),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the mutation needs an exclusive commit lock while the reader holds its snapshot");
    let stop = value(
        host.admin(Method::DELETE, &path, None).await,
        StatusCode::OK,
    )
    .await;
    drop(reader);
    probe.busy_timeout(Duration::from_secs(3)).unwrap();
    let done = wait_workflow(&host, &path, |r| r["status"] == "terminated").await;
    assert_eq!(done["step"], "save");
    assert_eq!(
        probe
            .query_row("SELECT count(*) FROM records", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(stop["status"], "terminating");
    assert_eq!(mutation_receipts(&profile), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn full_history_stops_a_child_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    deploy_authored(&host, "/api/apps/workflow-ledger").await;
    let path = start_fixture_workflow(&host, "filled").await;
    let run = wait_workflow(&host, &path, |r| {
        matches!(r["status"].as_str(), Some("complete" | "errored"))
    })
    .await;
    assert_eq!(run["error"], "checkpoint size", "{run}");
    assert_eq!(run["step"], "start");
    let db = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
    let (history, runs): (i64, i64) = db
        .query_row(
            "SELECT length(receipt)+2, (SELECT count(*) FROM authored_workflow_runs)
         FROM authored_workflow_checkpoints WHERE job=?1",
            [run["id"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(history, 1024 * 1024);
    assert_eq!(runs, 1, "the only run should be the parent");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn interrupted_mutation_survives_repeated_receipt_read_failures() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let db = withhold_checkpoint(&profile);
    let path = start_fixture_workflow(&host, "quick").await;
    wait_for_committed_write(&host, &profile, &path).await;
    crash_before_checkpoint(host, &db);
    let app_db = rusqlite::Connection::open(profile.join("apps/workflow-ledger.sqlite3")).unwrap();
    app_db
        .execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN result TO unavailable")
        .unwrap();
    db.execute_batch(
        "CREATE TABLE reads (at INTEGER);
         CREATE TRIGGER count_reads AFTER UPDATE OF due_at ON scheduled_jobs
         WHEN OLD.state='dispatched' AND NEW.state IN ('pending','failed')
         BEGIN INSERT INTO reads VALUES (NEW.due_at); END;",
    )
    .unwrap();
    let host = Host::start(&profile).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while db
            .query_row("SELECT count(*) FROM reads", [], |row| row.get::<_, i64>(0))
            .unwrap()
            < 4
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("four attempts to recover the receipt");
    drop(host.daemon);
    assert_eq!(mutation_receipts(&profile), 1);
    app_db
        .execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN unavailable TO result")
        .unwrap();
    let host = Host::start(&profile).await;
    let done = wait_workflow(&host, &path, |r| {
        matches!(r["status"].as_str(), Some("complete" | "errored"))
    })
    .await;
    assert_eq!(done["status"], "complete", "{done}");
    assert_eq!(done["output"], json!({"text":"A"}));
    assert_eq!(mutation_receipts(&profile), 0);
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn interrupted_mutation_stopped_before_restart_keeps_only_the_committed_step() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    link_reporter(&host, &personal_reporter(&host, "Work").await).await;
    let path = start_fixture_workflow(&host, "followup").await;
    let waiting = wait_workflow(&host, &path, |r| r["review"].is_object()).await;
    let decision = format!("{app}/jobs/{}", waiting["review"]["id"].as_str().unwrap());
    let db = withhold_checkpoint(&profile);
    assert_eq!(
        host.approve(&decision).await.status(),
        StatusCode::NO_CONTENT
    );
    wait_for_committed_write(&host, &profile, &path).await;
    let stopped = value(
        host.admin(Method::DELETE, &path, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(stopped["status"], "terminating");
    assert_eq!(
        value(
            host.admin(Method::DELETE, &path, None).await,
            StatusCode::OK
        )
        .await,
        stopped
    );
    crash_before_checkpoint(host, &db);
    let app_db = rusqlite::Connection::open(profile.join("apps/workflow-ledger.sqlite3")).unwrap();
    let result: String = app_db
        .query_row("SELECT result FROM __runtap_job_receipts", [], |row| {
            row.get(0)
        })
        .unwrap();
    app_db
        .execute_batch("UPDATE __runtap_job_receipts SET result='{}'")
        .unwrap();
    let due = || {
        db.query_row("SELECT due_at FROM scheduled_jobs", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let initial = due();
    let recovering = Host::start(&profile).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        while due() == initial {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("first recovery attempt finishes");
    assert_eq!(
        value(
            recovering.admin(Method::GET, &path, None).await,
            StatusCode::OK
        )
        .await,
        stopped
    );
    drop(recovering.daemon);
    app_db
        .execute("UPDATE __runtap_job_receipts SET result=?1", [result])
        .unwrap();
    let host = Host::start(&profile).await;
    let done = wait_workflow(&host, &path, |view| {
        if view["status"] == "terminated" {
            return true;
        }
        assert_eq!(view, &stopped);
        false
    })
    .await;
    assert_eq!(done["step"], "save");
    assert!(done.get("output").is_none());
    assert_eq!(
        db.query_row("SELECT state FROM scheduled_jobs", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "cancelled"
    );
    let history: String = db
        .query_row(
            "SELECT json_group_array(json(receipt)) FROM authored_workflow_checkpoints",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&history).unwrap(),
        json!([{"step":{"name":"save","kind":"mutation"},"output":{"text":"A"}}])
    );
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 1);
    assert_eq!(mutation_receipts(&profile), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_step_needs_fresh_approval_after_a_token_change_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let work = personal_reporter(&host, "Work").await;
    link_reporter(&host, &work).await;
    let run = start_fixture_workflow(&host, "gated").await;
    let waiting = wait_workflow(&host, &run, |r| r["review"].is_object()).await;
    let original = step_review(&waiting);
    let proposal = value(
        host.admin(Method::GET, &format!("{original}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    set_workflow_due(&profile, &waiting, "awaiting_approval", i64::MAX);
    assert_eq!(
        host.decide(&original, &proposal["token"]).await,
        StatusCode::NO_CONTENT
    );
    rotate_reporter_token(&host, &work).await;
    drop(host.daemon);
    set_workflow_due(&profile, &waiting, "pending", 0);

    let host = Host::start(&profile).await;
    let next = wait_workflow(&host, &run, |r| {
        matches!(
            r["status"].as_str(),
            Some("waiting" | "errored" | "complete")
        )
    })
    .await;
    assert_eq!(next["status"], "waiting", "{next}");
    assert_eq!(next["step"], waiting["step"]);
    assert_eq!(next["review"]["tool"], "restricted");
    let renewed = step_review(&next);
    assert_ne!(renewed, original);
    assert_eq!(
        host.decide(&original, &proposal["token"]).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        host.decide(&renewed, &proposal["token"]).await,
        StatusCode::CONFLICT
    );
    let fresh = value(
        host.admin(Method::GET, &format!("{renewed}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(fresh["input"], json!({"text":"A"}));
    assert_eq!(fresh["accounts"][0]["label"], "Work");
    assert_eq!(fresh["accounts"], proposal["accounts"]);
    let count = format!("{app}/tools/count");
    let rows = host.admin(Method::POST, &count, Some(json!({}))).await;
    assert_eq!(value(rows, StatusCode::OK).await["total"], 0);
    drop(host.daemon);

    let host = Host::start(&profile).await;
    assert_eq!(
        host.decide(&renewed, &fresh["token"]).await,
        StatusCode::NO_CONTENT
    );
    let done = wait_workflow(&host, &run, |r| r["status"] == "complete").await;
    assert_eq!(done["output"], json!({"text":"A"}));
    let rows = host.admin(Method::POST, &count, Some(json!({}))).await;
    assert_eq!(value(rows, StatusCode::OK).await["total"], 1);
    assert_eq!(mutation_receipts(&profile), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn renewed_approval_preserves_the_remaining_step_retries() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let work = personal_reporter(&host, "Work").await;
    link_reporter(&host, &work).await;
    rusqlite::Connection::open(profile.join("apps/workflow-ledger.sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_write BEFORE INSERT ON records
             BEGIN SELECT RAISE(ABORT, 'temporarily unavailable'); END;",
        )
        .unwrap();
    let run = start_fixture_workflow(&host, "retrySave").await;
    let first = wait_workflow(&host, &run, |r| r["review"].is_object()).await;
    assert_eq!(
        host.approve(&step_review(&first)).await.status(),
        StatusCode::NO_CONTENT
    );
    wait_workflow(&host, &run, |r| {
        r["status"] == "waiting" && r.get("review").is_none()
    })
    .await;
    rotate_reporter_token(&host, &work).await;
    drop(host.daemon);
    set_workflow_due(&profile, &first, "pending", 0);

    let host = Host::start(&profile).await;
    let renewed = wait_workflow(&host, &run, |r| {
        r["review"].is_object() || r["status"] == "errored"
    })
    .await;
    assert_eq!(renewed["review"]["tool"], "restricted", "{renewed}");
    assert_ne!(step_review(&first), step_review(&renewed));
    assert_eq!(failed_attempts(&host, "restricted").await, 1);
    assert_eq!(
        host.approve(&step_review(&renewed)).await.status(),
        StatusCode::NO_CONTENT
    );
    let remaining = wait_workflow(&host, &run, |r| {
        r["status"] == "waiting" || r["status"] == "errored"
    })
    .await;
    assert_eq!(remaining["status"], "waiting");
    assert!(remaining.get("review").is_none());
    assert_eq!(failed_attempts(&host, "restricted").await, 2);
    drop(host.daemon);
    set_workflow_due(&profile, &first, "pending", 0);

    let host = Host::start(&profile).await;
    let failed = wait_workflow(&host, &run, |r| {
        r["review"].is_object() || r["status"] == "errored"
    })
    .await;
    assert_eq!(failed["status"], "errored", "{failed}");
    assert_eq!(failed["error"], "app operation", "{failed}");
    assert!(failed.get("review").is_none());
    assert_eq!(failed_attempts(&host, "restricted").await, 3);
    assert_eq!(mutation_receipts(&profile), 0);
}

async fn failed_attempts(host: &Host, tool: &str) -> usize {
    let activity = host.admin(Method::GET, "/api/activity", None).await;
    value(activity, StatusCode::OK)
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["tool"] == tool && r["outcome"] == "failed")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn non_retryable_tool_errors_stop_workflow_retries() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let mut attempts = Vec::new();
    for tool in ["refuseRead", "refuseWrite", "retryRead"] {
        let path = start_fixture_workflow(&host, tool).await;
        let run = wait_workflow(&host, &path, |r| r["status"] == "errored").await;
        assert_eq!(run["error"], "app operation", "{run}");
        attempts.push((tool, failed_attempts(&host, tool).await));
    }
    assert_eq!(
        attempts,
        [("refuseRead", 1), ("refuseWrite", 1), ("retryRead", 3)]
    );
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 0);
    assert_eq!(mutation_receipts(&profile), 0);

    let path = start_fixture_workflow(&host, "deniedRead").await;
    let denied = wait_workflow(&host, &path, |r| r["status"] == "errored").await;
    assert_eq!(denied["error"], "access denied");
    assert_eq!(failed_attempts(&host, "deniedRead").await, 1);

    for (tool, state, failure) in [
        ("refuseRead", "failed", json!("invocation_failed")),
        ("refuseLocalWrite", "failed", json!("invocation_failed")),
        ("refuseWrite", "uncertain", Value::Null),
    ] {
        let job = json!({"tool":tool,"input":{"text":"A"},"due_at":runtap::jobs::now_millis()});
        let scheduled = value(
            host.admin(Method::POST, &format!("{app}/jobs"), Some(job))
                .await,
            StatusCode::CREATED,
        )
        .await;
        let path = format!("{app}/jobs/{}", scheduled["id"].as_str().unwrap());
        let failed = wait_workflow(&host, &path, |r| r["job"]["state"] == state).await;
        assert_eq!(failed["failure"], failure);
        assert_eq!(failed["input_json"], r#"{"text":"A"}"#);
        if tool == "refuseLocalWrite" {
            assert_eq!(failed_attempts(&host, tool).await, 1);
            let count = host
                .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
                .await;
            assert_eq!(value(count, StatusCode::OK).await["total"], 0);
        } else {
            assert_eq!(failed_attempts(&host, tool).await, 2);
        }
    }
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 1);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn oversized_history_rolls_back_the_mutation_and_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let path = start_fixture_workflow(&host, "batch").await;
    let run = wait_workflow(&host, &path, |r| {
        matches!(r["status"].as_str(), Some("complete" | "errored"))
    })
    .await;
    assert_eq!(run["error"], "checkpoint size", "{run}");
    assert_eq!(run["step"], "save");
    drop(host.daemon);
    let restored = Host::start(&profile).await;
    let count = restored
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 0);
    assert_eq!(mutation_receipts(&profile), 0);
}

async fn update_workflow_schema(host: &Host, waiting: &Value, changed: bool) {
    let app = "/api/apps/workflow-ledger";
    let code = include_str!("fixtures/authored-workflow.ts");
    let update = if changed {
        code.replace(
            r#"NOT NULL)"]"#,
            r#"NOT NULL)", "ALTER TABLE records RENAME COLUMN text TO recipient"]"#,
        )
    } else {
        code.replace("Workflow ledger", "Updated ledger")
    };
    assert_ne!(code, update);
    let source = format!("{app}/source");
    let mut files = value(host.admin(Method::GET, &source, None).await, StatusCode::OK).await;
    files["files"][0]["base64"] = json!(STANDARD.encode(update));
    let saved = value(
        host.admin(Method::PUT, &source, Some(files)).await,
        StatusCode::OK,
    )
    .await;
    let deploy = host
        .admin(Method::POST, &format!("{app}/deploy"), Some(saved))
        .await;
    assert_eq!(deploy.status(), StatusCode::ACCEPTED);
    let preview = value(deploy, StatusCode::ACCEPTED).await;
    let expected = if changed {
        json!(["ALTER TABLE records RENAME COLUMN text TO recipient"])
    } else {
        json!([])
    };
    assert_eq!(preview["review"]["migrations"], expected);
    let jobs = &preview["review"]["affected"]["jobs"];
    assert_eq!(jobs["count"], 1);
    assert_eq!(jobs["sample"][0]["id"], waiting["id"]);
    let approve = json!({"token":preview["review"]["token"]});
    value(
        host.admin(
            Method::POST,
            &format!("{app}/activation-review"),
            Some(approve),
        )
        .await,
        StatusCode::OK,
    )
    .await;
}

async fn wake_delayed_step(workflow: &str, changed: bool, intermediate: bool) -> (Value, Value) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let path = start_fixture_workflow(&host, workflow).await;
    let waiting = wait_workflow(&host, &path, |r| {
        r["status"] == "waiting" && r["step"] == "wait"
    })
    .await;
    if intermediate {
        update_workflow_schema(&host, &waiting, false).await;
    }
    update_workflow_schema(&host, &waiting, changed).await;
    drop(host.daemon);
    assert_eq!(
        rusqlite::Connection::open(profile.join("jobs.sqlite"))
            .unwrap()
            .execute(
                "UPDATE scheduled_jobs SET due_at=0 WHERE id=?1 AND state='pending'",
                [waiting["id"].as_str().unwrap()]
            )
            .unwrap(),
        1
    );
    let resumed = Host::start(&profile).await;
    let outcome = wait_workflow(&resumed, &path, |r| {
        matches!(r["status"].as_str(), Some("complete" | "errored"))
    })
    .await;
    let count = resumed
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    let total = value(count, StatusCode::OK).await;
    (outcome, total)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn delayed_query_cannot_hide_a_schema_change() {
    let (unchanged, _) = wake_delayed_step("delayedRead", false, false).await;
    assert_eq!(unchanged["output"], json!({"rows":[]}));
    let (changed, _) = wake_delayed_step("delayedRead", true, false).await;
    assert_eq!(changed["error"], "app schema changed", "{changed}");
    assert_eq!(changed["step"], "read");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn delayed_mutation_keeps_the_reviewed_schema_after_activation() {
    for (changed, intermediate) in [(false, false), (true, false), (true, true)] {
        let (outcome, total) = wake_delayed_step("delayed", changed, intermediate).await;
        if changed {
            assert_eq!(total["total"], 0, "{outcome}");
            assert_eq!(outcome["error"], "app schema changed");
        } else {
            assert_eq!(outcome["output"], json!({"text":"A"}));
            assert_eq!(total["total"], 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn inactive_workflow_steps_never_offer_new_reviews_or_retry_an_obsolete_decision() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let sleeping = start_fixture_workflow(&host, "delayedReview").await;
    let wait = wait_workflow(&host, &sleeping, |r| {
        r["status"] == "waiting" && r["step"] == "wait"
    })
    .await;
    let queued = start_fixture_workflow(&host, "retrySave").await;
    let review = wait_workflow(&host, &queued, |r| r["review"].is_object()).await;
    set_workflow_due(&profile, &review, "awaiting_approval", i64::MAX);
    assert_eq!(
        host.approve(&step_review(&review)).await.status(),
        StatusCode::NO_CONTENT
    );

    let updated =
        include_str!("fixtures/authored-workflow.ts").replace("Workflow ledger", "Updated ledger");
    let migrated = updated.replace(
        r#"NOT NULL)"]"#,
        r#"NOT NULL)", "CREATE INDEX by_text ON records(text)"]"#,
    );
    let path = format!("{app}/source");
    for (code, migrations) in [
        (updated, json!([])),
        (migrated, json!(["CREATE INDEX by_text ON records(text)"])),
    ] {
        let mut files = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
        files["files"][0]["base64"] = json!(STANDARD.encode(code));
        let saved = value(
            host.admin(Method::PUT, &path, Some(files)).await,
            StatusCode::OK,
        )
        .await;
        let proposal = value(
            host.admin(Method::POST, &format!("{app}/deploy"), Some(saved))
                .await,
            StatusCode::ACCEPTED,
        )
        .await;
        assert_eq!(proposal["review"]["migrations"], migrations);
        let token = json!({"token":proposal["review"]["token"]});
        let active = host
            .admin(
                Method::POST,
                &format!("{app}/activation-review"),
                Some(token),
            )
            .await;
        assert_eq!(active.status(), StatusCode::OK);
    }
    drop(host.daemon);
    set_workflow_due(&profile, &wait, "pending", 0);
    set_workflow_due(&profile, &review, "pending", 0);

    let host = Host::start(&profile).await;
    for run in [&sleeping, &queued] {
        let failed = wait_workflow(&host, run, |r| {
            matches!(
                r["status"].as_str(),
                Some("waiting" | "errored" | "complete")
            )
        })
        .await;
        assert_eq!(failed["error"], "app version unavailable", "{failed}");
        assert_eq!(failed["step"], "save");
        assert!(failed.get("review").is_none());
    }
    let pending = host.admin(Method::GET, "/api/mcp/pending", None).await;
    assert_eq!(value(pending, StatusCode::OK).await["jobs"], json!([]));
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn interrupted_mutation_recovers_its_receipt_without_starting_another_child() {
    enum Recovery {
        Live,
        Restart,
        RotateAndRestart,
    }
    for (recovery, committed, expected) in [
        (Recovery::Live, false, "errored"),
        (Recovery::Restart, false, "errored"),
        (Recovery::RotateAndRestart, false, "errored"),
        (Recovery::RotateAndRestart, true, "complete"),
        (Recovery::Live, false, "terminated"),
        (Recovery::Restart, false, "terminated"),
        (Recovery::Restart, true, "terminated"),
    ] {
        let stopped = expected == "terminated";
        let interrupted = !matches!(recovery, Recovery::Live);
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let host = Host::start(&profile).await;
        let app = "/api/apps/workflow-ledger";
        deploy_authored(&host, app).await;
        let work = personal_reporter(&host, "Work").await;
        link_reporter(&host, &work).await;
        let run = start_fixture_workflow(&host, "delegate").await;
        let first = wait_workflow(&host, &run, |r| r["review"].is_object()).await;
        let jobs = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
        if interrupted || stopped {
            jobs.execute_batch(
                "CREATE TRIGGER withhold_result BEFORE UPDATE OF state ON scheduled_jobs
                 WHEN OLD.tool='delegate' AND OLD.state='dispatched'
                 BEGIN SELECT RAISE(ABORT,'storage unavailable'); END;",
            )
            .unwrap();
        }
        let data =
            rusqlite::Connection::open(profile.join("apps/workflow-ledger.sqlite3")).unwrap();
        if !committed {
            data.execute_batch(
                "CREATE TRIGGER reject_write BEFORE INSERT ON records
                 BEGIN SELECT RAISE(ABORT,'write unavailable'); END;",
            )
            .unwrap();
        }
        assert_eq!(
            host.approve(&step_review(&first)).await.status(),
            StatusCode::NO_CONTENT
        );
        wait_workflow(&host, "/api/activity", |rows| {
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["tool"] == "startReport")
        })
        .await;
        let children = format!("{app}/workflow-runs?workflow=later");
        let child = value(
            host.admin(Method::GET, &children, None).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(child["items"].as_array().unwrap().len(), 1);
        assert_eq!(mutation_receipts(&profile), i64::from(committed));
        if matches!(recovery, Recovery::RotateAndRestart) {
            rotate_reporter_token(&host, &work).await;
        }
        if stopped {
            let stop = host.admin(Method::DELETE, &run, None).await;
            assert_eq!(value(stop, StatusCode::OK).await["status"], "terminating");
        }
        let host = if interrupted {
            drop(host.daemon);
            jobs.execute_batch("DROP TRIGGER withhold_result").unwrap();
            if !committed {
                data.execute_batch("DROP TRIGGER reject_write").unwrap();
            }
            Host::start(&profile).await
        } else {
            if stopped {
                jobs.execute_batch("DROP TRIGGER withhold_result").unwrap();
            }
            host
        };
        let result = wait_workflow(&host, &run, |r| {
            matches!(
                r["status"].as_str(),
                Some("waiting" | "errored" | "complete" | "terminated")
            )
        })
        .await;
        assert_eq!(result["status"], expected, "{result}");
        assert_eq!(result["step"], "report");
        let history: String = jobs
            .query_row(
                "SELECT json_group_array(json(receipt)) FROM authored_workflow_checkpoints WHERE job=?1",
                [result["id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let history: Value = serde_json::from_str(&history).unwrap();
        if committed {
            assert_eq!(
                history,
                json!([{"step":{"name":"report","kind":"mutation"},"output":{"text":"A"}}])
            );
            assert!(result.get("error").is_none());
            if !stopped {
                assert_eq!(result["output"], json!({"text":"A"}), "{result}");
            }
        } else {
            assert_eq!(history, json!([]));
            let message = if stopped {
                "A child workflow started before this run stopped. Check that run before trying again."
            } else {
                "A child workflow started before this step failed. Check that run before trying again."
            };
            assert_eq!(result["error"], message);
        }
        assert!(result.get("review").is_none());
        let current = wait_workflow(&host, &children, |runs| {
            runs["items"][0]["status"] == "waiting"
        })
        .await;
        assert_eq!(current["items"].as_array().unwrap().len(), 1);
        assert_eq!(current["items"][0]["id"], child["items"][0]["id"]);
        let count = host
            .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
            .await;
        assert_eq!(
            value(count, StatusCode::OK).await["total"],
            u8::from(committed)
        );
        assert_eq!(mutation_receipts(&profile), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn receipt_recovery_does_not_authorize_another_workflow_step() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let work = personal_reporter(&host, "Work").await;
    let personal = personal_reporter(&host, "Personal").await;
    link_reporter(&host, &work).await;
    let runs = format!("{app}/workflow-runs");
    let input = json!({"text":"save once"});
    let request = json!({"workflow":"followup","input":input});
    let started = value(
        host.admin(Method::POST, &runs, Some(request)).await,
        StatusCode::CREATED,
    )
    .await;
    let run = format!("{runs}/{}", started["id"].as_str().unwrap());
    let saved = wait_workflow(&host, &run, |r| r["review"].is_object()).await;
    let path = format!("{app}/jobs/{}", saved["review"]["id"].as_str().unwrap());
    let proposal = value(
        host.admin(Method::GET, &format!("{path}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    let host =
        interrupt_reviewed_write(host, &profile, &run, &path, &proposal["token"], &personal).await;
    let stopped = wait_workflow(&host, &run, |r| {
        r["status"] == "errored" || r["status"] == "complete"
    })
    .await;
    assert_eq!(stopped["error"], "account access changed");
    assert_eq!(stopped["step"], "copy");
    assert_eq!(mutation_receipts(&profile), 0);
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 1);
    let latest = host
        .admin(
            Method::POST,
            &format!("{app}/tools/latest"),
            Some(json!({})),
        )
        .await;
    assert_eq!(value(latest, StatusCode::OK).await, input);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_approvals_bind_each_resolved_step_once_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    let runs = format!("{app}/workflow-runs");
    let jobs = format!("{app}/jobs");
    let deployed = deploy_authored(&host, app).await;
    let work = personal_reporter(&host, "Work").await;
    let personal = personal_reporter(&host, "Personal").await;
    link_reporter(&host, &work).await;
    let input = json!({"text":"prepared ✓"});
    let resolved = json!({"text":"PREPARED ✓"});
    let record = json!({"workflow":"reviewed","input":input,"key":"review"});
    let start = value(
        host.admin(Method::POST, &runs, Some(record.clone())).await,
        StatusCode::CREATED,
    )
    .await;
    let run = format!("{runs}/{}", start["id"].as_str().unwrap());
    let first = wait_workflow(&host, &run, |receipt| receipt["status"] == "waiting").await;
    assert_eq!(first["step"], "preview");
    assert_eq!(first["version"], deployed["digest"]);
    let id = first["review"]["id"].as_str().unwrap();
    let path = format!("{jobs}/{id}");
    let review = value(
        host.admin(Method::GET, &format!("{path}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(review["input"], input);
    assert_eq!(review["accounts"], json!([]));
    assert_eq!(
        serde_json::from_str::<Value>(review["input_json"].as_str().unwrap()).unwrap(),
        input
    );
    let list = value(host.admin(Method::GET, &jobs, None).await, StatusCode::OK).await;
    assert_eq!(
        list,
        json!([]),
        "authored approvals stay on their parent run"
    );
    let listed = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
    assert_eq!(listed["job"]["id"], id);
    assert_eq!(listed["job"]["tool"], "inspect");
    assert_eq!(first["review"]["tool"], "inspect");
    let inbox = value(
        host.admin(Method::GET, "/api/mcp/pending", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        inbox["jobs"],
        json!([{"id":id,"app":"workflow-ledger","tool":"inspect","workflow":{"id":start["id"],"step":"preview"}}])
    );
    let parent = format!("{jobs}/{}/approval", start["id"].as_str().unwrap());
    assert_eq!(
        host.admin(Method::GET, &parent, None).await.status(),
        StatusCode::CONFLICT
    );
    drop(host.daemon);

    let host = Host::start(&profile).await;
    assert_eq!(
        host.decide(&path, &review["token"]).await,
        StatusCode::NO_CONTENT
    );
    let second = wait_workflow(&host, &run, |r| {
        r["status"] == "waiting" && r["step"] == "confirm"
    })
    .await;
    let second_path = format!("{jobs}/{}", second["review"]["id"].as_str().unwrap());
    assert_ne!(second_path, path);
    assert_eq!(
        host.decide(&path, &review["token"]).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        host.admin(Method::DELETE, &path, None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        host.decide(&second_path, &review["token"]).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.approve(&second_path).await.status(),
        StatusCode::NO_CONTENT
    );
    let final_step = wait_workflow(&host, &run, |r| {
        r["step"] == "save" && r["status"] == "waiting"
    })
    .await;
    let save = format!("{jobs}/{}", final_step["review"]["id"].as_str().unwrap());
    let proposal = value(
        host.admin(Method::GET, &format!("{save}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(proposal["input"], resolved);
    assert_eq!(proposal["accounts"][0]["label"], "Work");
    link_reporter(&host, &personal).await;
    assert_eq!(
        host.decide(&save, &proposal["token"]).await,
        StatusCode::CONFLICT
    );
    let stale = value(
        host.admin(Method::GET, &format!("{save}/approval"), None)
            .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .contains("Restore the original account")
    );
    link_reporter(&host, &work).await;
    let rotated = host
        .admin(
            Method::PUT,
            &format!("/api/accounts/{work}"),
            Some(json!({"token":"rotated-credential"})),
        )
        .await;
    assert_eq!(rotated.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        host.decide(&save, &proposal["token"]).await,
        StatusCode::CONFLICT
    );
    let refreshed = value(
        host.admin(Method::GET, &format!("{save}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_ne!(proposal["token"], refreshed["token"]);
    assert_eq!(refreshed["accounts"], proposal["accounts"]);
    assert_eq!(refreshed["input"], resolved);
    assert!(!refreshed.to_string().contains("rotated-credential"));
    let count = format!("{app}/tools/count");
    assert_eq!(
        value(
            host.admin(Method::POST, &count, Some(json!({}))).await,
            StatusCode::OK
        )
        .await,
        json!({"total":0})
    );
    let host =
        interrupt_reviewed_write(host, &profile, &run, &save, &refreshed["token"], &personal).await;
    let done = wait_workflow(&host, &run, |r| {
        r["status"] == "complete" || r["status"] == "errored"
    })
    .await;
    assert_eq!(done["status"], "complete", "{done}");
    assert_eq!(done["output"], resolved);
    assert_eq!(mutation_receipts(&profile), 0);
    link_reporter(&host, &work).await;
    assert!(done.get("review").is_none());
    assert_eq!(
        value(
            host.admin(Method::POST, &runs, Some(record)).await,
            StatusCode::CREATED
        )
        .await,
        done
    );
    assert_eq!(
        host.decide(&save, &proposal["token"]).await,
        StatusCode::NOT_FOUND
    );

    let denied = value(
        host.admin(
            Method::POST,
            &runs,
            Some(json!({"workflow":"gated","input":{"text":"never"}})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let denied_run = format!("{runs}/{}", denied["id"].as_str().unwrap());
    let waiting = wait_workflow(&host, &denied_run, |r| r["status"] == "waiting").await;
    let deny = format!("{jobs}/{}", waiting["review"]["id"].as_str().unwrap());
    assert_eq!(
        host.admin(Method::DELETE, &deny, None).await.status(),
        StatusCode::NO_CONTENT
    );
    let cancelled = wait_workflow(&host, &denied_run, |r| r["status"] == "terminated").await;
    assert!(cancelled.get("review").is_none());
    let inbox = value(
        host.admin(Method::GET, "/api/mcp/pending", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(inbox["jobs"], json!([]));
    assert_eq!(
        value(
            host.admin(Method::POST, &count, Some(json!({}))).await,
            StatusCode::OK
        )
        .await,
        json!({"total":1})
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_workflow_runs_through_app_tool_and_resumes_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    let routes = format!("{app}/workflow-runs");
    let deployed = deploy_authored(&host, app).await;
    let manifest = value(
        host.admin(Method::GET, &format!("{app}/manifest"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        manifest["workflows"]["deliver"]["description"],
        "Save a note after review time"
    );
    assert_eq!(
        host.admin(
            Method::POST,
            &routes,
            Some(json!({"workflow":"deliver","input":{}}))
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let start = format!("{app}/tools/start");
    let first = value(
        host.admin(Method::POST, &start, Some(json!({"text":"durable"})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(first["version"], deployed["digest"]);
    let duplicate = value(
        host.admin(Method::POST, &start, Some(json!({"text":"durable"})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(duplicate["id"], first["id"]);
    let run = format!("{routes}/{}", first["id"].as_str().unwrap());
    let sleeping = wait_workflow(&host, &run, |receipt| receipt["status"] == "waiting").await;
    assert_eq!(sleeping["step"], "wait");
    assert_eq!(mutation_receipts(&profile), 0);
    drop(host.daemon);

    let host = Host::start(&profile).await;
    let complete = wait_workflow(&host, &run, |receipt| receipt["status"] == "complete").await;
    assert_eq!(complete["output"], json!({"text":"DURABLE"}));
    let count = format!("{app}/tools/count");
    assert_eq!(
        value(
            host.admin(Method::POST, &count, Some(json!({}))).await,
            StatusCode::OK
        )
        .await,
        json!({"total":1})
    );

    let gated = value(
        host.admin(
            Method::POST,
            &routes,
            Some(json!({
                "workflow":"gated","run_as":"app","input":{"text":"must not run"},
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let gated_path = format!("{routes}/{}", gated["id"].as_str().unwrap());
    let rejected =
        wait_workflow(&host, &gated_path, |receipt| receipt["status"] == "errored").await;
    assert_eq!(rejected["error"], "approval required");
    assert_eq!(
        value(
            host.admin(Method::POST, &count, Some(json!({}))).await,
            StatusCode::OK
        )
        .await,
        json!({"total":1})
    );

    let later = value(
        host.admin(
            Method::POST,
            &routes,
            Some(json!({
                "workflow":"later","input":{"text":"cancel me"},
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let later_path = format!("{routes}/{}", later["id"].as_str().unwrap());
    wait_workflow(&host, &later_path, |receipt| receipt["status"] == "waiting").await;
    let cancelled = value(
        host.admin(Method::DELETE, &later_path, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled["status"], "terminated");
    let page = value(
        host.admin(Method::GET, &format!("{routes}?limit=1"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["items"][0]["id"], later["id"]);
    let older = format!("{routes}?limit=1&cursor={}", page["next"].as_str().unwrap());
    let page = value(host.admin(Method::GET, &older, None).await, StatusCode::OK).await;
    assert_eq!(page["items"][0]["id"], gated["id"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn localhost_workflow_approval_and_webhook_survive_process_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let jobs = "/api/apps/ledger/jobs";
    let workflows = "/api/apps/ledger/workflows";
    let webhooks = "/api/apps/ledger/webhooks";
    let installed = host
        .admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"ledger"})),
        )
        .await;
    assert_eq!(installed.status(), StatusCode::OK);
    let queued = value(
        host.admin(
            Method::POST,
            workflows,
            Some(json!({
                "due_at":runtap::jobs::now_millis(),
                "steps":[
                    {"tool":"record","input":{"message":"first step"},"approval_required":true},
                    {"tool":"record","input":{"message":"cancelled step"},"approval_required":true}
                ]
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(queued["state"], "waiting");
    let workflow_path = format!("{workflows}/{}", queued["id"].as_str().unwrap());
    let first = queued["steps"][0]["id"].as_str().unwrap();
    let first_run = format!("{jobs}/{first}");
    let issued = value(
        host.admin(Method::POST, webhooks, Some(json!({"tool":"record"})))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let webhook_path = issued["path"].as_str().unwrap();
    let key = issued["key"].as_str().unwrap();
    let input = json!({"message":"webhook"});
    assert_eq!(
        host.push(webhook_path, &"1".repeat(64), "delivery-1", input.clone())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        host.push(webhook_path, key, "delivery-1", json!({"message":1}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let delivery = value(
        host.push(webhook_path, key, "delivery-1", input.clone())
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(delivery["replayed"], false);
    let delivery_id = &delivery["job"]["id"];
    wait_job(&host, jobs, delivery_id).await;
    drop(host.daemon);

    let host = Host::start(&profile).await;
    let pending = value(
        host.admin(Method::GET, &workflow_path, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["steps"][0]["id"], first);
    assert_eq!(pending["steps"][0]["state"], "awaiting_approval");
    let reviewed = value(
        host.admin(Method::GET, &format!("{first_run}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(reviewed["input"], json!({"message":"first step"}));
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{first_run}/approve"),
            Some(json!({"token": reviewed["token"]})),
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let running = wait_workflow(&host, &workflow_path, |view| {
        view["steps"][0]["state"] == "completed"
    })
    .await;
    assert_eq!(running["steps"][1]["state"], "awaiting_approval");
    let cancelled = value(
        host.admin(Method::DELETE, &workflow_path, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["steps"][1]["state"], "cancelled");

    let replayed = value(
        host.push(webhook_path, key, "delivery-1", input.clone())
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["job"]["id"], *delivery_id);
    assert_eq!(
        host.push(
            webhook_path,
            key,
            "delivery-1",
            json!({"message":"different"})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let source_path = "/api/apps/ledger/source";
    let mut source = value(
        host.admin(Method::GET, source_path, None).await,
        StatusCode::OK,
    )
    .await;
    let script = source["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|file| file["path"] == "app.ts")
        .unwrap();
    let source_bytes = STANDARD.decode(script["base64"].as_str().unwrap()).unwrap();
    let bytes = String::from_utf8(source_bytes).unwrap().replace(
        "Save a note to this ledger.",
        "Append a note to the ledger.",
    );
    script["base64"] = json!(STANDARD.encode(bytes));
    let saved = value(
        host.admin(Method::PUT, source_path, Some(source)).await,
        StatusCode::OK,
    )
    .await;
    let candidate = value(
        host.admin(Method::POST, "/api/apps/ledger/deploy", Some(saved))
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(candidate["review"]["affected"]["webhooks"]["count"], 1);
    assert_eq!(
        candidate["review"]["affected"]["webhooks"]["sample"][0]["id"],
        issued["webhook"]["id"]
    );
    let replacement = value(
        host.admin(
            Method::POST,
            "/api/apps/ledger/activation-review",
            Some(json!({"token":candidate["review"]["token"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_ne!(replacement["digest"], delivery["job"]["version"]);
    assert_eq!(
        host.push(webhook_path, key, "delivery-2", input.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let retry = value(
        host.push(webhook_path, key, "delivery-1", input.clone())
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(retry["job"]["id"], *delivery_id);
    let revocation = format!("{webhooks}/{}", issued["webhook"]["id"].as_str().unwrap());
    assert_eq!(
        host.admin(Method::DELETE, &revocation, None).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        host.push(webhook_path, key, "delivery-2", input)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let records = value(
        host.admin(Method::POST, "/api/apps/ledger/tools/list", Some(json!({})))
            .await,
        StatusCode::OK,
    )
    .await;
    let messages: Vec<_> = records["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["message"].as_str().unwrap())
        .collect();
    assert_eq!(messages, ["first step", "webhook"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn recurring_schedule_resumes_after_its_build_is_reactivated() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let app = "/api/apps/ledger";
    let jobs = format!("{app}/jobs");
    let schedules = format!("{app}/schedules");
    let source_path = format!("{app}/source");
    let review_path = format!("{app}/activation-review");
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
    let rule = value(
        host.admin(
            Method::POST,
            &schedules,
            Some(json!({
                "tool":"record","input":{"message":"after rollback"},
                "due_at":runtap::jobs::now_millis() + 4_000,"every_seconds":60,
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;

    let mut source = value(
        host.admin(Method::GET, &source_path, None).await,
        StatusCode::OK,
    )
    .await;
    let script = source["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|file| file["path"] == "app.ts")
        .unwrap();
    let code =
        String::from_utf8(STANDARD.decode(script["base64"].as_str().unwrap()).unwrap()).unwrap();
    let revised = code.replace("record: {", "record: { approval: true,");
    assert_ne!(code, revised);
    script["base64"] = json!(STANDARD.encode(revised));
    let saved = value(
        host.admin(Method::PUT, &source_path, Some(source)).await,
        StatusCode::OK,
    )
    .await;
    let candidate = value(
        host.admin(Method::POST, &format!("{app}/deploy"), Some(saved))
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(
        candidate["review"]["affected"]["schedules"]["sample"][0]["id"],
        rule["id"]
    );
    let replacement = value(
        host.admin(
            Method::POST,
            &review_path,
            Some(json!({"token":candidate["review"]["token"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_ne!(replacement["digest"], rule["version"]);
    let next_due = rule["next_due"].as_i64().unwrap();
    assert!(
        runtap::jobs::now_millis() < next_due,
        "activate before the first occurrence"
    );
    tokio::time::sleep(Duration::from_millis(
        (next_due - runtap::jobs::now_millis() + 500).max(0) as u64,
    ))
    .await;
    let retired = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(retired[0]["last_job"], Value::Null);
    let rollback = value(
        host.admin(
            Method::POST,
            &format!("{app}/active"),
            Some(json!({"digest":rule["version"]})),
        )
        .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(
        rollback["review"]["resumes"]["schedules"]["sample"][0]["id"],
        rule["id"]
    );
    let restored = value(
        host.admin(
            Method::POST,
            &review_path,
            Some(json!({"token":rollback["review"]["token"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(restored["digest"], rule["version"]);
    let resumed = wait_workflow(&host, &schedules, |view| {
        view[0]["last_state"] == "completed"
    })
    .await;
    let id = resumed[0]["last_job"].as_str().unwrap();
    let completed = value(
        host.admin(Method::GET, &format!("{jobs}/{id}"), None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(completed["job"]["version"], rule["version"]);
    assert_eq!(completed["result"]["saved"], "after rollback");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn recurring_ledger_jobs_retain_approval_and_schedule_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/ledger";
    let schedules = format!("{app}/schedules");
    let jobs = format!("{app}/jobs");
    assert_eq!(
        host.admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"ledger"}))
        )
        .await
        .status(),
        StatusCode::OK,
    );
    let source_path = format!("{app}/source");
    let mut source = value(
        host.admin(Method::GET, &source_path, None).await,
        StatusCode::OK,
    )
    .await;
    let script = source["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|file| file["path"] == "app.ts")
        .unwrap();
    let code =
        String::from_utf8(STANDARD.decode(script["base64"].as_str().unwrap()).unwrap()).unwrap();
    let approved = code.replace("record: {", "record: { approval: true,");
    assert_ne!(code, approved);
    script["base64"] = json!(STANDARD.encode(approved));
    let saved = value(
        host.admin(Method::PUT, &source_path, Some(source)).await,
        StatusCode::OK,
    )
    .await;
    let candidate = value(
        host.admin(Method::POST, &format!("{app}/deploy"), Some(saved))
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert!(
        candidate["review"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| { change["name"] == "record" && change["after"] == "approval required" })
    );
    let active = value(
        host.admin(
            Method::POST,
            &format!("{app}/activation-review"),
            Some(json!({"token":candidate["review"]["token"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;

    let rule = value(
        host.admin(
            Method::POST,
            &schedules,
            Some(json!({
                "tool":"record","input":{"message":"recurring note"},
                "due_at":runtap::jobs::now_millis() - 59_000,"every_seconds":60,"run_as":"personal",
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(rule["approval_required"], true);
    assert_eq!(rule["run_as"], "personal");
    assert_eq!(rule["version"], active["digest"]);
    let seeded = wait_workflow(&host, &schedules, |view| {
        view[0]["last_state"] == "awaiting_approval"
    })
    .await;
    let first = seeded[0]["last_job"].clone();
    drop(host.daemon);

    let host = Host::start(&profile).await;
    let resumed = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(resumed[0]["last_job"], first);
    assert_eq!(resumed[0]["last_state"], "awaiting_approval");
    assert_eq!(
        host.approve(&format!("{jobs}/{}", first.as_str().unwrap()))
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    wait_job(&host, &jobs, &first).await;
    let finished = value(
        host.admin(
            Method::GET,
            &format!("{jobs}/{}", first.as_str().unwrap()),
            None,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(finished["run_as"], "personal");
    assert_eq!(finished["result"]["saved"], "recurring note");
    let second = wait_workflow(&host, &schedules, |view| {
        view[0]["last_state"] == "awaiting_approval" && view[0]["last_job"] != first
    })
    .await;
    assert!(second[0]["last_job"].is_string());
    assert_eq!(
        host.admin(
            Method::DELETE,
            &format!("{schedules}/{}", rule["id"].as_str().unwrap()),
            None
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );
    let cancelled = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled[0]["last_state"], "cancelled");
    let issued = value(
        host.admin(
            Method::POST,
            &format!("{app}/webhooks"),
            Some(json!({"tool":"record"})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let path = issued["path"].as_str().unwrap();
    let key = issued["key"].as_str().unwrap();
    let webhook_input = json!({"message":"webhook still waiting"});
    let delivery = value(
        host.push(path, key, "needs-approval", webhook_input.clone())
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(delivery["job"]["state"], "awaiting_approval");
    let replayed = value(
        host.push(path, key, "needs-approval", webhook_input).await,
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(replayed["job"]["id"], delivery["job"]["id"]);
    assert_eq!(replayed["replayed"], true);

    // Seed a runnable job directly to verify dispatch refuses a missing manifest approval receipt.
    drop(host.daemon);
    let store = runtap::jobs::JobStore::open(profile.join("jobs.sqlite")).unwrap();
    let now = runtap::jobs::now_millis();
    let seeded = store
        .schedule(
            runtap::jobs::Schedule {
                app_id: "ledger".into(),
                version: active["digest"].as_str().unwrap().into(),
                tool: "record".into(),
                input: json!({"message":"unapproved dispatch fixture"}),
                due_at: now,
                effect: runtap::jobs::Effect::Local,
            },
            now,
        )
        .unwrap();
    let host = Host::start(&profile).await;
    let job_path = format!("{jobs}/{}", seeded.id);
    let waiting = wait_workflow(&host, &job_path, |view| {
        view["job"]["state"] == "awaiting_approval"
    })
    .await;
    assert!(waiting["job"]["dispatched_at"].is_null());
    let records = value(
        host.admin(Method::POST, &format!("{app}/tools/list"), Some(json!({})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(records["notes"].as_array().unwrap().len(), 1);
    assert_eq!(records["notes"][0]["message"], "recurring note");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn a_cross_app_workflow_reviews_and_records_the_previous_native_result() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/ledger";
    let workflows = format!("{app}/workflows");
    let destination = "/api/apps/handoff";
    assert_eq!(
        host.admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"ledger"}))
        )
        .await
        .status(),
        StatusCode::OK,
    );
    assert_eq!(
        host.admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"handoff"}))
        )
        .await
        .status(),
        StatusCode::OK,
    );
    let source_path = format!("{destination}/source");
    let mut source = value(
        host.admin(Method::GET, &source_path, None).await,
        StatusCode::OK,
    )
    .await;
    let script = source["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|file| file["path"] == "app.ts")
        .unwrap();
    let code =
        String::from_utf8(STANDARD.decode(script["base64"].as_str().unwrap()).unwrap()).unwrap();
    let handoff_code = code.replace(
        "return { saved, id:",
        "return { saved, caller:ctx.caller, id:",
    );
    assert_ne!(code, handoff_code);
    script["base64"] = json!(STANDARD.encode(handoff_code));
    let saved = value(
        host.admin(Method::PUT, &source_path, Some(source)).await,
        StatusCode::OK,
    )
    .await;
    let active = value(
        host.admin(Method::POST, &format!("{destination}/deploy"), Some(saved))
            .await,
        StatusCode::OK,
    )
    .await;
    let queued = value(host.admin(Method::POST, &workflows, Some(json!({
        "due_at":runtap::jobs::now_millis(),
        "steps":[
            {"tool":"record","input":{"message":"  from prior result  "},"approval_required":true},
            {"app_id":"handoff","tool":"record","input":{},"from_previous":{"message":"/saved"},"approval_required":true}
        ]
    }))).await, StatusCode::CREATED).await;
    let first = queued["steps"][0]["id"].as_str().unwrap();
    let second = queued["steps"][1]["id"].as_str().unwrap();
    let workflow_path = format!("{workflows}/{}", queued["id"].as_str().unwrap());
    assert_eq!(queued["steps"][0]["app_id"], "ledger");
    assert_eq!(queued["steps"][1]["app_id"], "handoff");
    assert_eq!(queued["steps"][1]["version"], active["digest"]);
    assert_ne!(queued["steps"][0]["version"], queued["steps"][1]["version"]);
    let review = format!("{destination}/jobs/{second}/approval");
    let approve = format!("{destination}/jobs/{second}/approve");
    assert_eq!(
        host.admin(Method::GET, &format!("{app}/jobs/{second}/approval"), None)
            .await
            .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        host.admin(Method::GET, &review, None).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.admin(
            Method::POST,
            &approve,
            Some(json!({"token":"0".repeat(64)}))
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.approve(&format!("{app}/jobs/{first}")).await.status(),
        StatusCode::NO_CONTENT,
    );
    wait_workflow(&host, &workflow_path, |view| {
        view["steps"][0]["state"] == "completed"
    })
    .await;
    drop(host.daemon);

    let host = Host::start(&profile).await;
    let proposal = value(host.admin(Method::GET, &review, None).await, StatusCode::OK).await;
    assert_eq!(proposal["input"], json!({"message":"from prior result"}));
    assert_eq!(
        host.admin(
            Method::POST,
            &approve,
            Some(json!({"token":proposal["token"]}))
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    wait_workflow(&host, &workflow_path, |view| view["state"] == "completed").await;
    let outcome = value(
        host.admin(Method::GET, &format!("{destination}/jobs/{second}"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(outcome["result"]["saved"], "from prior result");
    assert_eq!(outcome["run_as"], "app");
    assert_eq!(outcome["result"]["id"], 1);
    assert_eq!(
        outcome["result"]["caller"],
        json!({"kind":"app","id":"handoff"})
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn cron_pause_and_run_now_execute_an_approved_native_job_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/ledger";
    let schedules = format!("{app}/schedules");
    let jobs = format!("{app}/jobs");
    let installed = value(
        host.admin(
            Method::POST,
            "/api/catalog/install",
            Some(json!({"entry":"ledger","id":"ledger"})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let cron = json!({"expression":"0 0 29 FEB *","timezone":"America/New_York"});
    let created = value(
        host.admin(
            Method::POST,
            &schedules,
            Some(json!({
                "name":"Leap day check-in","tool":"record","input":{"message":"cron run now"},"cron":cron,
                "approval_required":true,"run_as":"personal",
            })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(created["cron"], cron);
    assert_eq!(created["name"], "Leap day check-in");
    assert_eq!(created["version"], installed["version"]["digest"]);
    assert_eq!(created["run_as"], "personal");
    assert!(created["next_due"].as_i64().unwrap() > runtap::jobs::now_millis());

    let summary = "/api/automations/summary";
    assert_eq!(
        value(host.admin(Method::GET, summary, None).await, StatusCode::OK).await,
        json!({"total":1,"attention":0,"next_due": created["next_due"]})
    );
    let schedule = format!("{schedules}/{}", created["id"].as_str().unwrap());
    let run_path = format!("{schedule}/run");
    let paused = value(
        host.admin(Method::PATCH, &schedule, Some(json!({"paused":true})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(paused["manually_paused"], true);
    assert!(paused["next_due"].is_null());
    assert_eq!(
        value(host.admin(Method::GET, summary, None).await, StatusCode::OK).await,
        json!({"total":1,"attention":0,"next_due":null})
    );
    assert_eq!(
        host.admin(Method::POST, &run_path, None).await.status(),
        StatusCode::CONFLICT
    );
    drop(host.daemon);

    let host = Host::start(&profile).await;
    let restored = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(restored[0], paused);
    let enabled = value(
        host.admin(Method::PATCH, &schedule, Some(json!({"paused":false})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(enabled["next_due"], created["next_due"]);

    let (a, b) = tokio::join!(
        host.admin(Method::POST, &run_path, None),
        host.admin(Method::POST, &run_path, None),
    );
    let (accepted, conflict) = if a.status() == StatusCode::ACCEPTED {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let job = value(accepted, StatusCode::ACCEPTED).await;
    assert_eq!(job["state"], "awaiting_approval");
    assert_eq!(
        value(host.admin(Method::GET, summary, None).await, StatusCode::OK).await,
        json!({"total":1,"attention":1,"next_due":null})
    );
    assert_eq!(job["version"], restored[0]["version"]);
    let job_path = format!("{jobs}/{}", job["id"].as_str().unwrap());
    let review = value(
        host.admin(Method::GET, &format!("{job_path}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(review["input"], json!({"message":"cron run now"}));
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{job_path}/approve"),
            Some(json!({"token":review["token"]})),
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    wait_job(&host, &jobs, &job["id"]).await;
    let result = value(
        host.admin(Method::GET, &job_path, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(result["run_as"], "personal");
    assert_eq!(result["result"]["saved"], "cron run now");
    let schedules = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(schedules[0]["next_due"], created["next_due"]);
    let stored_jobs = value(host.admin(Method::GET, &jobs, None).await, StatusCode::OK).await;
    assert_eq!(stored_jobs.as_array().unwrap().len(), 1);
}

async fn deploy_declared_ledger(host: &Host, source: &str) -> (Value, Value) {
    let app = "/api/apps/declared-ledger";
    value(
        host.admin(
            Method::POST,
            "/api/apps",
            Some(json!({"id":"declared-ledger"})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let saved = value(
        host.admin(
            Method::PUT,
            &format!("{app}/source"),
            Some(json!({
                "files":[{"path":"app.ts","base64":STANDARD.encode(source)}],
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let original = value(
        host.admin(
            Method::POST,
            &format!("{app}/deploy"),
            Some(json!({
                "revision":saved["revision"],
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    (saved, original)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn declared_browser_approval_gates_each_personal_write_even_when_the_tool_allows_it() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let app = "/api/apps/declared-ledger";
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        const schedule = (note, tool = "record", run_as = "personal") =>
          ({ tool, input: { note }, run_as, cadence: { every_seconds: 3600 } });
        const record = {
          input: { type: "object", properties: { note: { type: "string" } }, required: ["note"] },
          async run(ctx, { note }) {
            await ctx.sql.execute("INSERT INTO records VALUES (?)", [note]);
            return { note };
          },
        };
        export default defineApp({
          migrations: ["CREATE TABLE records (note TEXT)"],
          tools: {
            record,
            checked: { ...record, approval: async ({ toolInput }) => toolInput.note === "denied" ? "denied" : "approved" },
            list: { input: true, readOnly: true, run: ctx => ctx.sql.query("SELECT note FROM records ORDER BY rowid") },
          },
          schedules: {
            browser: schedule("browser"), implicit: schedule("implicit"),
            automatic: schedule("automatic"), shared: schedule("shared", "record", "app"),
            allowed: schedule("allowed", "checked"), denied: schedule("denied", "checked"),
          },
        });
    "#;
    let (_, version) = deploy_declared_ledger(&host, source).await;
    let enable = async |mut request: Value, status| {
        request["version"] = version["digest"].clone();
        value(
            host.admin(
                Method::POST,
                &format!("{app}/declared-schedules/enable"),
                Some(request),
            )
            .await,
            status,
        )
        .await
    };
    let run_now = async |rule: &Value| {
        let path = format!("{app}/schedules/{}/run", rule["id"].as_str().unwrap());
        let job = value(
            host.admin(Method::POST, &path, None).await,
            StatusCode::ACCEPTED,
        )
        .await;
        format!("{app}/jobs/{}", job["id"].as_str().unwrap())
    };
    let records = async || {
        value(
            host.admin(Method::POST, &format!("{app}/tools/list"), Some(json!({})))
                .await,
            StatusCode::OK,
        )
        .await
    };

    let browser = enable(
        json!({"name":"browser","browser_approval":true}),
        StatusCode::CREATED,
    )
    .await;
    for prior in [json!([]), json!([{"note":"browser"}])] {
        let run = run_now(&browser).await;
        let view = wait_workflow(&host, &run, |v| {
            matches!(
                v["job"]["state"].as_str(),
                Some("awaiting_approval" | "completed")
            )
        })
        .await;
        assert_eq!(records().await, prior);
        assert_eq!(view["job"]["state"], "awaiting_approval");
        assert!(view["job"]["dispatched_at"].is_null());
        assert_eq!(host.approve(&run).await.status(), StatusCode::NO_CONTENT);
        wait_workflow(&host, &run, |v| v["job"]["state"] == "completed").await;
    }
    for request in [
        json!({"name":"implicit"}),
        json!({"name":"allowed","browser_approval":true}),
    ] {
        let rule = enable(request, StatusCode::CREATED).await;
        let run = run_now(&rule).await;
        let view = value(host.admin(Method::GET, &run, None).await, StatusCode::OK).await;
        assert_eq!(view["job"]["state"], "awaiting_approval");
    }
    for request in [
        json!({"name":"automatic","browser_approval":false}),
        json!({"name":"shared","browser_approval":true}),
    ] {
        let rule = enable(request, StatusCode::CREATED).await;
        let run = run_now(&rule).await;
        wait_workflow(&host, &run, |v| v["job"]["state"] == "completed").await;
    }
    for browser in [true, false] {
        let denied = enable(
            json!({"name":"denied","browser_approval":browser}),
            StatusCode::FORBIDDEN,
        )
        .await;
        assert_eq!(
            denied["error"],
            "The app's approval rule denied this input."
        );
    }
    assert_eq!(
        records().await,
        json!([{"note":"browser"},{"note":"browser"},{"note":"automatic"},{"note":"shared"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn app_declared_schedules_start_paused_and_apply_personal_approval_preference() {
    let dir = tempfile::tempdir().unwrap();
    let host = Host::start(&dir.path().join("profile")).await;
    let app = "/api/apps/declared-ledger";
    let path = format!("{app}/declared-schedules");
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        const schema = { type: "object", properties: { note: { type: "string" } }, required: ["note"] };
        export default defineApp({
          migrations: ["CREATE TABLE records (note TEXT)"],
          tools: {
            record: { input: schema, approval: async () => "user-approval",
              async run(ctx, { note }) {
                await ctx.sql.execute("INSERT INTO records VALUES (?)", [note]);
                return { note };
              },
            },
            list: { input: true, readOnly: true, run: ctx => ctx.sql.query("SELECT note FROM records ORDER BY rowid") },
          },
          schedules: {
            automatic: { tool: "record", input: { note: "automatic" }, run_as: "personal", cadence: { every_seconds: 3600 } },
            reviewed: { tool: "record", input: { note: "reviewed" }, run_as: "personal", cadence: { cron: { expression: "0 9 * * *" } } },
          },
        });
    "#;
    let (saved, original) = deploy_declared_ledger(&host, source).await;
    let choices = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
    assert_eq!(choices.as_array().unwrap().len(), 2);
    assert!(
        choices
            .as_array()
            .unwrap()
            .iter()
            .all(|choice| choice["schedule"].is_null())
    );
    assert_eq!(
        value(
            host.admin(Method::GET, &format!("{app}/jobs"), None).await,
            StatusCode::OK
        )
        .await,
        json!([])
    );

    assert!(
        choices
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["version"] == original["digest"])
    );
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{path}/enable"),
            Some(json!({"name":"automatic","browser_approval":false}))
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for (name, browser) in [("automatic", false), ("reviewed", true)] {
        let body = json!({"name":name,"version":original["digest"],"browser_approval":browser});
        let rule = value(
            host.admin(Method::POST, &format!("{path}/enable"), Some(body.clone()))
                .await,
            StatusCode::CREATED,
        )
        .await;
        assert_eq!(rule["automatic_approval"], !browser);
        let settings = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
        let saved = settings
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(saved["schedule"]["automatic_approval"], !browser);
        assert_eq!(
            host.admin(Method::POST, &format!("{path}/enable"), Some(body))
                .await
                .status(),
            StatusCode::CONFLICT,
        );
        let run = value(
            host.admin(
                Method::POST,
                &format!("{app}/schedules/{}/run", rule["id"].as_str().unwrap()),
                None,
            )
            .await,
            StatusCode::ACCEPTED,
        )
        .await;
        let run = format!("{app}/jobs/{}", run["id"].as_str().unwrap());
        if browser {
            let waiting = wait_workflow(&host, &run, |value| {
                value["job"]["state"] == "awaiting_approval"
            })
            .await;
            assert!(waiting["job"]["dispatched_at"].is_null());
            let proposed = value(
                host.admin(Method::GET, &format!("{run}/approval"), None)
                    .await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(proposed["input"], json!({"note":name}));
            assert_eq!(host.approve(&run).await.status(), StatusCode::NO_CONTENT);
        }
        let complete =
            wait_workflow(&host, &run, |value| value["job"]["state"] == "completed").await;
        assert_eq!(complete["result"], json!({"note":name}));
    }
    let notes = value(
        host.admin(Method::POST, &format!("{app}/tools/list"), Some(json!({})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(notes, json!([{"note":"automatic"},{"note":"reviewed"}]));

    let schedules = format!("{app}/schedules");
    for i in 0..201 {
        value(host.admin(Method::POST,&schedules,Some(json!({
            "tool":"record","input":{"note":format!("later {i}")},
            "due_at":runtap::jobs::now_millis()+3_600_000,"every_seconds":3600,"run_as":"personal",
        }))).await,StatusCode::CREATED).await;
    }
    let summary = value(
        host.admin(Method::GET, "/api/automations/summary", None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(summary["total"], 203);
    assert_eq!(summary["attention"], 0);
    let automations = value(
        host.admin(Method::GET, "/api/automations", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(automations.as_array().unwrap().len(), 200);
    assert!(
        automations
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.get("input").is_none())
    );
    let recent = value(
        host.admin(Method::GET, &schedules, None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(recent.as_array().unwrap().len(), 100);
    let configured = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
    for declaration in configured.as_array().unwrap() {
        let id = declaration["schedule"]["id"].as_str().unwrap();
        assert_eq!(declaration["schedule"]["name"], declaration["name"]);
        assert!(recent.as_array().unwrap().iter().all(|row| row["id"] != id));
    }
    let reviewed = configured
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "reviewed")
        .unwrap();
    let run_path = format!(
        "{app}/schedules/{}/run",
        reviewed["schedule"]["id"].as_str().unwrap()
    );
    let stale = value(
        host.admin(Method::POST, &run_path, None).await,
        StatusCode::ACCEPTED,
    )
    .await;
    let stale = format!("{app}/jobs/{}", stale["id"].as_str().unwrap());
    wait_workflow(&host, &stale, |row| {
        row["job"]["state"] == "awaiting_approval"
    })
    .await;
    let stale_review = value(
        host.admin(Method::GET, &format!("{stale}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    let before = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
    let revision = source
        .replace("migrations:", "name: 'Renamed', migrations:")
        .replace("list: { input:", "archive: { input: schema, approval: async () => 'user-approval', run: (_ctx, input) => input }, list: { input:")
        .replace(r#"reviewed: { tool: "record", input: { note: "reviewed" }"#, r#"reviewed: { tool: "archive", input: { note: "replacement" }"#);
    let revised = value(
        host.admin(
            Method::PUT,
            &format!("{app}/source"),
            Some(json!({
                "revision":saved["revision"],
                "files":[{"path":"app.ts","base64":STANDARD.encode(revision)}],
            })),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let review = value(
        host.admin(
            Method::POST,
            &format!("{app}/deploy"),
            Some(json!({"revision":revised["revision"]})),
        )
        .await,
        StatusCode::ACCEPTED,
    )
    .await;
    let active = value(
        host.admin(
            Method::POST,
            &format!("{app}/activation-review"),
            Some(json!({"token":review["review"]["token"]})),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{path}/enable"),
            Some(json!({
                "name":"reviewed","version":original["digest"],"browser_approval":false
            }))
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    let after = value(host.admin(Method::GET, &path, None).await, StatusCode::OK).await;
    let revised = after
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "reviewed")
        .unwrap();
    assert_eq!(revised["tool"], "archive");
    assert_eq!(revised["input"], json!({"note":"replacement"}));
    assert_eq!(revised["version"], active["digest"]);
    assert_eq!(after.as_array().unwrap().len(), 2);
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["schedule"].is_null())
    );
    for old in before.as_array().unwrap() {
        let run = format!(
            "{app}/schedules/{}/run",
            old["schedule"]["id"].as_str().unwrap()
        );
        assert_eq!(
            host.admin(Method::POST, &run, None).await.status(),
            StatusCode::CONFLICT
        );
    }
    let unchanged = value(
        host.admin(Method::POST, &format!("{app}/tools/list"), Some(json!({})))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(unchanged, notes);
    let replacement = value(
        host.admin(
            Method::POST,
            &format!("{path}/enable"),
            Some(json!({"name":"reviewed","version":revised["version"]})),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_ne!(replacement["id"], reviewed["schedule"]["id"]);
    assert_eq!(replacement["version"], active["digest"]);
    let run_path = format!(
        "{app}/schedules/{}/run",
        replacement["id"].as_str().unwrap()
    );
    let retired = value(host.admin(Method::GET, &stale, None).await, StatusCode::OK).await;
    assert_eq!(retired["job"]["state"], "cancelled");
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{stale}/approve"),
            Some(json!({"token": stale_review["token"]})),
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    let next = value(
        host.admin(Method::POST, &run_path, None).await,
        StatusCode::ACCEPTED,
    )
    .await;
    let next = format!("{app}/jobs/{}", next["id"].as_str().unwrap());
    let waiting = wait_workflow(&host, &next, |row| {
        row["job"]["state"] == "awaiting_approval"
    })
    .await;
    assert_eq!(waiting["job"]["version"], active["digest"]);
    assert_eq!(waiting["job"]["tool"], "archive");
    let approval = value(
        host.admin(Method::GET, &format!("{next}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(approval["input"], revised["input"]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn recurring_workflow_approves_each_handoff_and_stops_pending_work() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    for id in ["digest", "handoff"] {
        let response = host
            .admin(
                Method::POST,
                "/api/catalog/install",
                Some(json!({"entry":"ledger","id":id})),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let schedule_path = "/api/apps/digest/schedules";
    let created=value(host.admin(Method::POST,"/api/apps/digest/workflows",Some(json!({
        "due_at":runtap::jobs::now_millis(),
        "every_seconds":604800,
        "steps":[
            {"tool":"record","input":{"message":"  This week  "}},
            {"app_id":"handoff","tool":"record","input":{},"from_previous":{"message":"/saved"},"approval_required":true}
        ]
    }))).await,StatusCode::CREATED).await;
    let control = format!("{schedule_path}/{}", created["id"].as_str().unwrap());
    assert_eq!(created["steps"][1]["app_id"], "handoff");
    assert_eq!(created["run_as"], "app");
    assert!(created["steps"][0].get("input").is_none());
    let waiting = wait_workflow(&host, schedule_path, |view| {
        view[0]["last_state"] == "awaiting_approval"
    })
    .await;
    let review = format!(
        "/api/apps/handoff/jobs/{}",
        waiting[0]["last_job"].as_str().unwrap()
    );
    drop(host.daemon);
    let host = Host::start(&profile).await;
    let proposal = value(
        host.admin(Method::GET, &format!("{review}/approval"), None)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(proposal["input"], json!({"message":"This week"}));
    assert_eq!(
        host.admin(Method::POST, &format!("{control}/run"), None)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(host.approve(&review).await.status(), StatusCode::NO_CONTENT);
    wait_workflow(&host, schedule_path, |view| {
        view[0]["last_state"] == "completed"
    })
    .await;
    assert_eq!(
        host.admin(Method::POST, &format!("{control}/run"), None)
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    let again = wait_workflow(&host, schedule_path, |view| {
        view[0]["last_state"] == "awaiting_approval"
    })
    .await;
    assert_ne!(again[0]["last_workflow"], waiting[0]["last_workflow"]);
    let second = format!(
        "/api/apps/handoff/jobs/{}",
        again[0]["last_job"].as_str().unwrap()
    );
    assert_eq!(
        host.admin(
            Method::POST,
            &format!("{second}/approve"),
            Some(json!({"token":proposal["token"]}))
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        host.admin(Method::DELETE, &control, None).await.status(),
        StatusCode::NO_CONTENT
    );
    let stopped = value(host.admin(Method::GET, &second, None).await, StatusCode::OK).await;
    assert_eq!(stopped["job"]["state"], "cancelled");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_final_checkpoint_survives_an_identity_change_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let work = personal_reporter(&host, "Work").await;
    let personal = personal_reporter(&host, "Personal").await;
    link_reporter(&host, &work).await;
    let db = rusqlite::Connection::open(profile.join("jobs.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER pause_after_checkpoint AFTER INSERT ON authored_workflow_checkpoints
        BEGIN UPDATE scheduled_jobs SET due_at=due_at+3600000 WHERE id=NEW.job; END;",
    )
    .unwrap();
    let path = format!("{app}/workflow-runs");
    let request = json!({"workflow":"summary","input":{"text":"last confirmed result"}});
    let started = value(
        host.admin(Method::POST, &path, Some(request)).await,
        StatusCode::CREATED,
    )
    .await;
    let run = format!("{path}/{}", started["id"].as_str().unwrap());
    wait_workflow(&host, &run, |r| {
        r["status"] == "queued"
            && r["step"] == "format"
            && db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM authored_workflow_checkpoints
                     WHERE job=?1 AND receipt->>'$.output.text'=?2)",
                    [started["id"].as_str().unwrap(), "LAST CONFIRMED RESULT"],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
    })
    .await;
    link_reporter(&host, &personal).await;
    drop(host.daemon);
    db.execute_batch(
        "DROP TRIGGER pause_after_checkpoint; UPDATE scheduled_jobs SET due_at=created_at;",
    )
    .unwrap();
    drop(db);
    let host = Host::start(&profile).await;
    let done = wait_workflow(&host, &run, |r| {
        r["status"] == "complete" || r["status"] == "errored"
    })
    .await;
    assert_eq!(done["status"], "complete", "{done}");
    assert_eq!(done["output"], json!({"text":"LAST CONFIRMED RESULT"}));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn authored_final_sql_result_is_independent_of_activity_write_delay() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let host = Host::start(&profile).await;
    let app = "/api/apps/workflow-ledger";
    deploy_authored(&host, app).await;
    let db = rusqlite::Connection::open(profile.join("activity.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let path = format!("{app}/workflow-runs");
    let input = json!({"text":"saved despite delayed trace"});
    let request = json!({"workflow":"quick","input":input});
    let started = value(
        host.admin(Method::POST, &path, Some(request)).await,
        StatusCode::CREATED,
    )
    .await;
    let run = format!("{path}/{}", started["id"].as_str().unwrap());
    let done = wait_workflow(&host, &run, |r| {
        r["status"] == "complete" || r["status"] == "errored"
    })
    .await;
    db.execute_batch("ROLLBACK").unwrap();
    let count = host
        .admin(Method::POST, &format!("{app}/tools/count"), Some(json!({})))
        .await;
    assert_eq!(value(count, StatusCode::OK).await["total"], 1);
    assert_eq!(done["status"], "complete", "{done}");
    assert_eq!(done["output"], input);
}

#[path = "jobs/admission.rs"]
mod admission;

#[path = "jobs/restore.rs"]
mod restore;
