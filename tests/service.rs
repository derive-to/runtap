use std::{
    io::{BufRead, BufReader},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use tempfile::TempDir;

fn command(profile: &Path) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_runtap"));
    cli.arg("--profile")
        .arg(profile)
        .env("HOME", profile.parent().unwrap())
        .env_remove("RUNTAP_VAULT_KEY_FILE");
    cli
}

fn cli(profile: &Path, args: &[&str]) -> Output {
    command(profile).args(args).output().unwrap()
}

fn successful(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn origin(output: &str) -> &str {
    output
        .lines()
        .find_map(|line| line.strip_prefix("Ready "))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn foreground(path: &Path) -> (ChildGuard, String, String) {
    foreground_command(&mut command(path))
}

fn foreground_command(command: &mut Command) -> (ChildGuard, String, String) {
    let mut process = ChildGuard(command.arg("serve").stdout(Stdio::piped()).spawn().unwrap());
    let mut stdout = BufReader::new(process.0.stdout.take().unwrap());
    let mut ready = String::new();
    let mut pairing = String::new();
    stdout.read_line(&mut ready).unwrap();
    stdout.read_line(&mut pairing).unwrap();
    let address = origin(&ready).to_owned();
    let token = pairing.trim().split_once("#pair=").unwrap().1.to_owned();
    (process, address, token)
}

#[test]
fn concurrent_background_start_uses_one_service() {
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("profile");
    let a = command(&profile)
        .arg("start")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let b = command(&profile)
        .arg("start")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    let status = cli(&profile, &["status"]);
    let stop = cli(&profile, &["stop"]);
    let stopped = cli(&profile, &["status"]);

    let a = successful(a);
    let b = successful(b);
    let status = successful(status);
    assert_eq!(origin(&a), origin(&b));
    assert_eq!(origin(&a), origin(&status));
    assert_eq!(successful(stop).trim(), "Stopped");
    assert_eq!(successful(stopped).trim(), "Stopped");
    assert!(
        TcpStream::connect(origin(&a).strip_prefix("http://").unwrap()).is_err(),
        "the old listener still accepts connections"
    );
}

#[test]
fn killed_profile_reopens_without_discarding_state() {
    let temporary = TempDir::new().unwrap();
    let profile = temporary.path().join("profile");
    let (mut child, _, _) = foreground(&profile);
    let terminal = profile.join("host.sqlite");
    let db = rusqlite::Connection::open(&terminal).unwrap();
    db.execute_batch("CREATE TABLE fixture (value TEXT); INSERT INTO fixture VALUES ('retained');")
        .unwrap();
    drop(db);
    child.0.kill().unwrap();
    child.0.wait().unwrap();

    let (replacement, _, _) = foreground(&profile);
    drop(replacement);
    assert_eq!(
        rusqlite::Connection::open(&terminal)
            .unwrap()
            .query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "retained"
    );
}

fn http(addr: &str, headers: &str, method: &str, path: &str, body: &str) -> String {
    use std::io::{Read, Write};

    let mut stream = TcpStream::connect(addr.strip_prefix("http://").unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(
        format!(
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        ).as_bytes()
    ).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

#[test]
fn http_process_without_app_runner_is_live_but_unready() {
    let directory = tempfile::tempdir().unwrap();
    let mut cli = command(&directory.path().join("profile"));
    let (_daemon, address, _) = foreground_command(cli.env_remove("RUNTAP_RUNNER_ASSETS"));
    let headers = format!("Host: {}\r\n", address.strip_prefix("http://").unwrap());
    assert!(http(&address, &headers, "GET", "/health", "").starts_with("HTTP/1.1 204"));
    assert!(http(&address, &headers, "GET", "/ready", "").starts_with("HTTP/1.1 503"));
}

#[test]
fn dashboard_and_callback_pages_use_the_embedded_bundle() {
    let directory = tempfile::tempdir().unwrap();
    let (_daemon, address, _) = foreground(&directory.path().join("profile"));
    let request_headers = format!("Host: {}\r\n", address.strip_prefix("http://").unwrap());
    let get = |path: &str| http(&address, &request_headers, "GET", path, "");
    for path in [
        "/",
        "/apps",
        "/api/provider-oauth/custom/callback/test",
        "/api/remote/oauth/callback",
    ] {
        let response = get(path);
        assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
        let (headers, page) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("cache-control: no-store"));
        assert!(headers.contains("script-src 'self'"));
        let assets: Vec<_> = page
            .split('"')
            .filter(|value| {
                value.starts_with("/assets/") && (value.ends_with(".js") || value.ends_with(".css"))
            })
            .collect();
        assert!(assets.iter().any(|asset| asset.ends_with(".js")), "{path}");
        assert!(assets.iter().any(|asset| asset.ends_with(".css")), "{path}");
        for asset in assets {
            let response = get(asset);
            assert!(response.starts_with("HTTP/1.1 200"), "{asset}");
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            assert!(headers.contains("cache-control: public, max-age=31536000, immutable"));
            assert!(headers.contains("x-content-type-options: nosniff"));
            let media_type = if asset.ends_with(".js") {
                "text/javascript"
            } else {
                "text/css"
            };
            assert!(headers.contains(&format!("content-type: {media_type}")));
            assert!(!body.is_empty());
        }
    }
    assert!(get("/assets/missing.js").starts_with("HTTP/1.1 404"));
    assert!(get("/dashboard.js").starts_with("HTTP/1.1 404"));
}

#[test]
fn pairing_rejects_foreign_origin_and_replay_and_cookie_is_profile_scoped() {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let (_left, address, token) = foreground(&left.path().join("left"));
    let (_right, other, _) = foreground(&right.path().join("right"));
    let host = address.strip_prefix("http://").unwrap();
    let good = format!("Host: {host}\r\nOrigin: {address}\r\n");
    let wrong = format!("Host: {host}\r\nOrigin: http://untrusted.invalid\r\n");
    let body = serde_json::json!({"token": token}).to_string();
    assert!(http(&address, &wrong, "POST", "/api/pair", &body).starts_with("HTTP/1.1 403"));
    let paired = http(&address, &good, "POST", "/api/pair", &body);
    assert!(paired.starts_with("HTTP/1.1 204"), "{paired}");
    let cookie = paired
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Secure")
    );
    let cookie = cookie.split(';').next().unwrap();
    assert!(http(&address, &good, "POST", "/api/pair", &body).starts_with("HTTP/1.1 401"));
    assert!(
        http(
            &address,
            "Host: untrusted.invalid\r\n",
            "GET",
            "/api/session",
            ""
        )
        .starts_with("HTTP/1.1 421")
    );
    let authenticated = format!("Host: {host}\r\nCookie: {cookie}\r\n");
    let session = http(&address, &authenticated, "GET", "/api/session", "");
    assert!(
        session.contains("\"subject\":\"local-operator\""),
        "{session}"
    );
    let other_headers = format!(
        "Host: {}\r\nCookie: {cookie}\r\n",
        other.strip_prefix("http://").unwrap()
    );
    assert!(http(&other, &other_headers, "GET", "/api/session", "").starts_with("HTTP/1.1 401"));
    assert!(
        http(&address, &authenticated, "DELETE", "/api/session", "").starts_with("HTTP/1.1 403")
    );
    let same_origin = format!("{good}Cookie: {cookie}\r\n");
    assert!(http(&address, &same_origin, "DELETE", "/api/session", "").starts_with("HTTP/1.1 204"));
    assert!(http(&address, &authenticated, "GET", "/api/session", "").starts_with("HTTP/1.1 401"));
}

fn expect_service_draining(profile: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while profile.join("service.json").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let lock = std::fs::File::open(profile.join("service.lock")).unwrap();
    assert!(matches!(
        lock.try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
}

#[test]
fn stop_waits_for_the_last_activity_writer() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let (_daemon, address, _) = foreground(&profile);
    let headers = format!("Host: {}\r\n", address.strip_prefix("http://").unwrap());
    let db = rusqlite::Connection::open(profile.join("activity.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(http(&address, &headers, "GET", "/api/session", "").starts_with("HTTP/1.1 401"));

    let stop = command(&profile)
        .arg("stop")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    expect_service_draining(&profile, Duration::from_secs(2));
    db.execute_batch("ROLLBACK").unwrap();
    successful(stop.wait_with_output().unwrap());
    let count: u32 = db
        .query_row(
            "SELECT count(*) FROM request_spans WHERE route='/api/session'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn service_lease_outlasts_a_writer_blocked_past_http_shutdown() {
    use std::io::Write;

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let (_daemon, address, token) = foreground(&profile);
    let host = address.strip_prefix("http://").unwrap();
    let headers = format!("Host: {host}\r\nOrigin: {address}\r\n");
    let paired = http(
        &address,
        &headers,
        "POST",
        "/api/pair",
        &serde_json::json!({"token":token}).to_string(),
    );
    let cookie = paired
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let body = r#"{"label":"Updated while draining"}"#;
    let mut stream = TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(stream, "PATCH /api/profile HTTP/1.1\r\n{headers}Cookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n", body.len()).unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 100"), "{line}");

    let db = rusqlite::Connection::open(profile.join("host.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let stop = command(&profile)
        .arg("stop")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    stream.write_all(body.as_bytes()).unwrap();
    expect_service_draining(&profile, Duration::from_secs(5));
    db.execute_batch("ROLLBACK").unwrap();
    successful(stop.wait_with_output().unwrap());
    let updated: u32 = db
        .query_row(
            "SELECT count(*) FROM hosted_users WHERE label='Updated while draining'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(updated, 1);
}

#[test]
fn stop_waits_for_profile_release_and_restart_uses_the_same_profile() {
    let temporary = TempDir::new().unwrap();
    let profile = temporary.path().join("profile");
    let initial = cli(&profile, &["start"]);
    let connection_path = profile.join("service.json");
    let old = std::fs::read(&connection_path).unwrap_or_default();
    let replacement = cli(&profile, &["restart"]);
    let current = std::fs::read(&connection_path).unwrap_or_default();
    let timer = Instant::now();
    let stop = cli(&profile, &["stop"]);

    assert!(successful(initial).contains("Pair http://127.0.0.1:"));
    assert!(successful(replacement).contains("Pair http://127.0.0.1:"));
    assert!(!old.is_empty() && !current.is_empty() && old != current);
    assert_eq!(successful(stop).trim(), "Stopped");
    assert!(!connection_path.exists());
    assert!(timer.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn deploy_bearer_only_reaches_its_apps_source_and_cannot_override_newer_edits() {
    use reqwest::{Client, Method, StatusCode, header};
    use serde_json::{Value, json};

    let dir = TempDir::new().unwrap();
    let (_daemon, origin, pair) = foreground(&dir.path().join("profile"));
    let client = Client::builder().no_proxy().build().unwrap();
    let paired = client
        .post(origin.clone() + "/api/pair")
        .header(header::ORIGIN, &origin)
        .json(&json!({"token":pair}))
        .send()
        .await
        .unwrap();
    let cookie = paired
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let browser = |method, path: &str| {
        client
            .request(method, format!("{origin}{path}"))
            .header(header::ORIGIN, &origin)
            .header(header::COOKIE, &cookie)
    };
    for id in ["release", "another"] {
        assert_eq!(
            browser(Method::POST, "/api/apps")
                .json(&json!({"id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CREATED
        );
    }
    let tokens = "/api/apps/release/deploy-tokens";
    assert_eq!(
        browser(Method::POST, tokens)
            .json(&json!({"label":"CI","days":1}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let issued = browser(Method::POST, tokens)
        .json(&json!({"label":"CI","days":1,"scope":"deploy"}))
        .send()
        .await
        .unwrap();
    assert_eq!(issued.status(), StatusCode::CREATED);
    let issued: Value = issued.json().await.unwrap();
    let token = issued["token"].as_str().unwrap();
    let ci = |method, path: &str| {
        client
            .request(method, format!("{origin}{path}"))
            .bearer_auth(token)
    };
    let source = "/api/deploy/release/source";
    assert_eq!(
        browser(Method::GET, source).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ci(Method::GET, "/api/deploy/another/source")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ci(Method::GET, "/api/apps/release/source")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ci(Method::POST, "/api/apps/release/activation-review")
            .header(header::ORIGIN, &origin)
            .json(&json!({"token":"invalid"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ci(Method::POST, tokens)
            .header(header::ORIGIN, &origin)
            .json(&json!({"label":"CI","days":1}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let duplicate = ci(Method::GET, source)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::UNAUTHORIZED);

    let latest: Value = ci(Method::GET, source)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest, json!({"revision":null}));
    let upload = json!({"revision":latest["revision"],"files":[{"path":"app.ts","base64":"eA=="}]});
    let saved = ci(Method::PUT, source).json(&upload).send().await.unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let saved: Value = saved.json().await.unwrap();
    assert!(saved["revision"].is_string());
    let latest: Value = ci(Method::GET, source)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest, saved);
    assert_eq!(
        ci(Method::PUT, source)
            .json(&upload)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let visible: Value = browser(Method::GET, tokens)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible[0]["id"], issued["id"]);
    assert!(visible[0].get("token").is_none());
    assert_eq!(
        browser(
            Method::DELETE,
            &format!("{tokens}/{}", issued["id"].as_str().unwrap())
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        ci(Method::GET, source).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn private_diagnostics_requires_an_existing_private_profile_and_regular_store() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("profile");
    let missing = cli(&profile, &["diagnostics", "health"]);
    assert!(!missing.status.success());
    assert!(!profile.exists());

    fs::create_dir(&profile).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();
    let public = cli(&profile, &["diagnostics", "health"]);
    assert!(!public.status.success());
    assert!(String::from_utf8_lossy(&public.stderr).contains("Profile must be private"));

    fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
    let empty = cli(&profile, &["diagnostics", "health"]);
    assert!(!empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stderr).contains("No Activity store"));
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);

    let outside = temporary.path().join("outside.sqlite");
    fs::write(&outside, []).unwrap();
    symlink(&outside, profile.join("activity.sqlite")).unwrap();
    let linked = cli(&profile, &["diagnostics", "health"]);
    assert!(!linked.status.success());
    assert!(String::from_utf8_lossy(&linked.stderr).contains("regular file"));
}

#[test]
fn private_diagnostics_projects_bounded_activity_through_the_cli() {
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use std::time::{SystemTime, UNIX_EPOCH};

    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().join("profile");
    let (_daemon, origin, _) = foreground(&profile);
    let list =
        |args: &[&str]| serde_json::from_str::<Value>(&successful(cli(&profile, args))).unwrap();
    assert_eq!(list(&["diagnostics", "health"]), json!({"status":"ok"}));
    assert_eq!(list(&["diagnostics", "traces"]), json!([]));
    let address = origin.strip_prefix("http://").unwrap();
    let host = format!("Host: {address}\r\n");
    assert!(http(&origin, &host, "GET", "/api/diagnostics", "").starts_with("HTTP/1.1 404"));

    let first = "12".repeat(32);
    let second = "34".repeat(32);
    let external = "ab".repeat(16);
    let expired = "fe".repeat(32);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let db = Connection::open(profile.join("activity.sqlite")).unwrap();
    let write = |id: &str, app: &str, time, trace_id: Option<&str>| {
        db.execute(
            "INSERT INTO tool_runs VALUES (?1,?2,'record','mcp',?3,7,'completed')",
            params![id, app, time],
        )
        .unwrap();
        let data = json!({
            "version": "fixture",
            "caller": "internal-user-id",
            "job": "private-job-id",
            "accounts": ["provider-account-id"],
            "request": {"body": "request-secret"},
            "capabilities": [{"operation":"database write","offset_ms":2,"duration_ms":5,"completed":true}],
            "omitted": 0,
            "trace_id": trace_id,
        });
        db.execute(
            "INSERT INTO run_traces VALUES (?1,'internal-user-id',?2)",
            params![id, data.to_string().replace('\u{99999}', "\\uda26\\udd99")],
        )
        .unwrap();
    };
    write(&first, "ledger", now - 100, Some(&external));
    write(&second, "another-app", now - 300, Some(&external));
    write(&expired, "ledger", now - 8 * 24 * 60 * 60 * 1000, None);
    let invalid_trace_id = format!("{external}\0private suffix");
    let noncanonical_trace_id = format!("{external}\u{99999}");
    for position in 0..110 {
        let id = format!("{position:064x}");
        write(
            &id,
            "ledger",
            now - 500,
            match position {
                1 => Some(invalid_trace_id.as_str()),
                2 => Some(noncanonical_trace_id.as_str()),
                _ => None,
            },
        );
    }
    drop(db);

    let results = list(&["diagnostics", "traces", "--reference", &external]);
    assert_eq!(results.as_array().unwrap().len(), 2);
    assert_eq!(results[0]["id"], first);
    assert_eq!(results[1]["id"], second);
    assert_eq!(results[0]["caller"], "user");
    let filtered = list(&[
        "diagnostics",
        "traces",
        "--reference",
        &external,
        "--app",
        "another-app",
    ]);
    assert_eq!(filtered, json!([results[1]]));
    assert_eq!(
        list(&["diagnostics", "traces", "--reference", &first[..32]]),
        json!([results[0]])
    );
    let recent = list(&["diagnostics", "traces", "--limit", "100"]);
    assert_eq!(recent.as_array().unwrap().len(), 100);
    assert_eq!(recent[0], results[0]);
    assert_eq!(
        list(&["diagnostics", "traces"]).as_array().unwrap().len(),
        20
    );
    assert_eq!(
        list(&[
            "diagnostics",
            "traces",
            "--reference",
            &expired,
            "--hours",
            "168"
        ]),
        json!([])
    );
    let detail = list(&["diagnostics", "trace", &first]);
    assert_eq!(
        detail,
        json!({
            "run": results[0],
            "trace": {
                "version": "fixture",
                "capabilities": [{"operation":"database write","offset_ms":2,"duration_ms":5,"completed":true}],
                "omitted": 0,
                "trace_id": external,
            }
        })
    );
    for invalid in [1, 2] {
        assert!(
            list(&["diagnostics", "trace", &format!("{invalid:064x}")])["trace"]
                .get("trace_id")
                .is_none()
        );
    }
    for args in [
        vec!["diagnostics", "trace", external.as_str()],
        vec!["diagnostics", "trace", expired.as_str()],
        vec!["diagnostics", "traces", "--limit", "101"],
        vec!["diagnostics", "traces", "--hours", "169"],
        vec!["diagnostics", "traces", "--reference", "abc"],
    ] {
        assert!(!cli(&profile, &args).status.success());
    }
    let malformed = format!("{:064x}", 1);
    let db = Connection::open(profile.join("activity.sqlite")).unwrap();
    db.execute(
        "INSERT INTO tool_runs VALUES (?1,'ledger','record','mcp',?2,7,'completed')",
        params![format!("{first}unexpected suffix"), now - 900],
    )
    .unwrap();
    assert_eq!(
        list(&["diagnostics", "traces", "--reference", &first]),
        json!([results[0]])
    );
    db.execute(
        "UPDATE run_traces SET detail=json_set(detail,'$.capabilities[0].duration_ms',?2) WHERE run=?1",
        params![malformed, "private conversion field"],
    ).unwrap();
    drop(db);
    let rejected = cli(&profile, &["diagnostics", "trace", &malformed]);
    assert!(!rejected.status.success());
    assert_eq!(
        String::from_utf8_lossy(&rejected.stderr).trim(),
        "Could not read the Activity store."
    );
    successful(cli(&profile, &["stop"]));
    assert_eq!(list(&["diagnostics", "trace", &first]), detail);
}

#[test]
fn local_profile_retains_origin_and_requires_its_original_vault() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let run = |args: &[&str]| {
        command(&profile)
            .args(args)
            .env("HOME", home.path())
            .env_remove("RUNTAP_VAULT_KEY_FILE")
            .output()
            .unwrap()
    };
    let first = successful(run(&["start"]));
    let id = std::fs::read_to_string(profile.join("vault-id")).unwrap();
    let key = home.path().join(".runtap-keys").join(id);
    let backup = home.path().join("backup");
    let running = successful(run(&["status"]));
    std::fs::rename(&key, &backup).unwrap();
    let refusal = run(&["restart"]);
    std::fs::rename(&backup, &key).unwrap();
    assert!(!refusal.status.success());
    assert_eq!(successful(run(&["status"])), running);
    let second = successful(run(&["restart"]));
    successful(run(&["stop"]));
    assert_eq!(origin(&first), origin(&second));
    std::fs::rename(&key, &backup).unwrap();
    let error = run(&["start"]);
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("Restore"));
    assert!(!key.exists());
    std::fs::rename(backup, key).unwrap();
    assert_eq!(origin(&first), origin(&successful(run(&["start"]))));
    successful(run(&["stop"]));
}

#[test]
fn hosted_vault_can_be_enabled_once_and_cannot_lose_its_binding() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let key = home.path().join("key");
    fs::write(&key, "af".repeat(32)).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let hosted = |keyed| {
        let mut cli = command(&profile);
        if keyed {
            cli.env("RUNTAP_VAULT_KEY_FILE", &key);
        }
        cli
    };
    let args = [
        "host",
        "--origin",
        "https://team.example",
        "--bind",
        "127.0.0.1:0",
    ];
    for keyed in [false, true, true] {
        let mut child = ChildGuard(
            hosted(keyed)
                .args(args)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut ready = String::new();
        BufReader::new(child.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "Ready https://team.example");
        if keyed {
            assert!(
                hosted(false)
                    .arg("operator-invite")
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            let wrong = home.path().join("other-key");
            fs::write(&wrong, "b0".repeat(32)).unwrap();
            fs::set_permissions(&wrong, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                !hosted(false)
                    .env("RUNTAP_VAULT_KEY_FILE", wrong)
                    .arg("operator-invite")
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        successful(
            Command::new("kill")
                .arg("-TERM")
                .arg(child.0.id().to_string())
                .output()
                .unwrap(),
        );
        assert!(child.0.wait().unwrap().success());
        successful(hosted(keyed).args(args).arg("--check").output().unwrap());
        if keyed {
            assert!(
                !hosted(false)
                    .arg("operator-invite")
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
    }
    assert!(
        !hosted(false)
            .args(args)
            .arg("--check")
            .output()
            .unwrap()
            .status
            .success()
    );
    let host = profile.join("host.sqlite");
    let db = rusqlite::Connection::open(&host).unwrap();
    db.execute("DELETE FROM vault_check", []).unwrap();
    drop(db);
    let before = fs::read(&host).unwrap();
    let check = ["host", "--origin", "https://team.example", "--check"];
    for action in [&check[..], &["operator-invite"], &["operator-reset"]] {
        let refused = hosted(true).args(action).output().unwrap();
        assert!(String::from_utf8_lossy(&refused.stderr).contains("original key"));
    }
    assert!(fs::read(host).unwrap() == before);
}

fn deployment_check(profile: &Path) -> Output {
    use std::fs;

    let check = ["host", "--origin", "https://team.example", "--check"];
    let marker = profile.join("instance-mode");
    let local = fs::read_to_string(&marker).unwrap();
    let hosted = format!(
        "{}https://team.example",
        local.strip_suffix("local").unwrap()
    );
    let key_id = fs::read_to_string(profile.join("vault-id")).unwrap();
    let key = profile.parent().unwrap().join(".runtap-keys").join(key_id);
    fs::write(&marker, hosted).unwrap();
    let output = command(profile)
        .args(check)
        .env("RUNTAP_VAULT_KEY_FILE", key)
        .output()
        .unwrap();
    fs::write(marker, local).unwrap();
    output
}

#[test]
fn deployment_requires_the_core_tables_in_each_store() {
    use std::fs;

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    successful(deployment_check(&profile));
    for (name, table) in [
        ("host.sqlite", "hosted_users"),
        ("host.sqlite", "instance_identity"),
        ("host.sqlite", "group_members"),
        ("host.sqlite", "app_permissions"),
        ("host.sqlite", "eligible_invites"),
        ("host.sqlite", "member_directory"),
        ("host.sqlite", "oauth_clients"),
        ("host.sqlite", "oauth_registrations"),
        ("host.sqlite", "oauth_grant_sessions"),
        ("host.sqlite", "provider_oauth_clients"),
        ("host.sqlite", "provider_oauth_client_access"),
        ("host.sqlite", "provider_oauth_client_groups"),
        ("jobs.sqlite", "scheduled_jobs"),
        ("jobs.sqlite", "recurring_workflows"),
        ("activity.sqlite", "tool_runs"),
        ("events.sqlite", "event_subscriptions"),
    ] {
        let path = profile.join(name);
        let original = fs::read(&path).unwrap();
        let kind = if matches!(
            table,
            "app_permissions" | "eligible_invites" | "member_directory"
        ) {
            "VIEW"
        } else {
            "TABLE"
        };
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; DROP {kind} {table}"))
            .unwrap();
        let broken = fs::read(&path).unwrap();
        let result = deployment_check(&profile);
        assert!(!result.status.success(), "accepted {name} without {table}");
        assert!(fs::read(&path).unwrap() == broken);
        fs::write(path, original).unwrap();
    }
    successful(deployment_check(&profile));
}

#[test]
fn deployment_checks_the_queue_before_startup_adds_new_tables() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    let jobs = profile.join("jobs.sqlite");
    rusqlite::Connection::open(&jobs)
        .unwrap()
        .execute_batch("DROP TABLE provider_failures; DROP TABLE schedule_receipts;")
        .unwrap();
    let before = std::fs::read(&jobs).unwrap();
    successful(deployment_check(&profile));
    assert!(std::fs::read(&jobs).unwrap() == before);
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    let db = rusqlite::Connection::open(&jobs).unwrap();
    assert!(db.table_exists(None, "provider_failures").unwrap());
    assert!(db.table_exists(None, "schedule_receipts").unwrap());
}

#[test]
fn deployment_requires_the_queue_recovery_schema() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    let jobs = profile.join("jobs.sqlite");
    let host = profile.join("host.sqlite");
    rusqlite::Connection::open(&host)
        .unwrap()
        .execute(
            "INSERT INTO hosted_users(id,label,operator,revoked_at) VALUES('departed','Test',0,1)",
            [],
        )
        .unwrap();
    successful(deployment_check(&profile));
    for (db, table, field) in [
        (&jobs, "authored_workflow_runs", "stopped"),
        (&jobs, "managed_webhooks", "account"),
        (&jobs, "workflows", "subject"),
        (&jobs, "recurring_workflows", "personal"),
        (&jobs, "provider_failures", "status"),
        (&jobs, "schedule_receipts", "previous_job"),
        (&host, "oauth_clients", "registration"),
        (&host, "instance_identity", "icon_version"),
        (&host, "oauth_registrations", "pending_at"),
        (&host, "provider_oauth_clients", "auth_method"),
        (&host, "provider_oauth_clients", "nonce"),
        (&host, "provider_oauth_clients", "client_id"),
        (&host, "account_links", "oauth_grant"),
        (&host, "account_links", "oauth_origin"),
        (&host, "provider_oauth_grants", "resources"),
    ] {
        rusqlite::Connection::open(db)
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN {field} TO renamed"
            ))
            .unwrap();
        let before = std::fs::read(db).unwrap();
        let result = deployment_check(&profile);
        assert!(
            !result.status.success(),
            "accepted a profile without {table}.{field}"
        );
        assert!(std::fs::read(db).unwrap() == before);
        rusqlite::Connection::open(db)
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN renamed TO {field}"
            ))
            .unwrap();
    }
    successful(deployment_check(&profile));
}

#[test]
fn a_dangling_active_build_fails_preflight_without_hiding_healthy_apps() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let (_daemon, _, _) = foreground(&profile);
    successful(cli(&profile, &["app", "create", "good"]));
    successful(cli(&profile, &["app", "create", "broken"]));
    let db = rusqlite::Connection::open(profile.join("apps/broken.sqlite3")).unwrap();
    db.execute_batch("PRAGMA foreign_keys=OFF; UPDATE __runtap_app SET active_digest='missing'")
        .unwrap();

    let check = deployment_check(&profile);
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stderr).contains("database for broken"));

    let list = successful(cli(&profile, &["app", "list"]));
    let apps: Vec<serde_json::Value> = serde_json::from_str(&list).unwrap();
    assert!(apps.iter().any(|app| app["id"] == "good"));
}

#[test]
fn deployment_reads_committed_wal_state_without_rewriting_the_profile() {
    use std::{collections::BTreeMap, fs};

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["app", "create", "notes"]));
    successful(cli(&profile, &["app", "copy", "notes", "draft"]));
    let files = || {
        fs::read_dir(profile.join("apps"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = files();
    successful(deployment_check(&profile));
    assert!(before == files());
    successful(cli(&profile, &["stop"]));
    let app = profile.join("apps/notes.sqlite3");
    let writer = rusqlite::Connection::open(&app).unwrap();
    writer
        .execute_batch("PRAGMA wal_autocheckpoint=0; DELETE FROM __runtap_app")
        .unwrap();
    let before = files();
    let check = deployment_check(&profile);
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stderr).contains("database for notes"));
    assert!(before == files());
    writer
        .execute("INSERT INTO __runtap_app(id) VALUES(1)", [])
        .unwrap();
    let before = files();
    successful(deployment_check(&profile));
    assert!(before == files());
}

#[test]
fn app_checks_require_a_recoverable_deployment() {
    use std::fs;

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["app", "create", "notes"]));
    successful(cli(&profile, &["stop"]));
    let path = profile.join("apps/notes.sqlite3");
    let draft = fs::read(&path).unwrap();
    successful(deployment_check(&profile));
    for change in [
        "DROP TABLE __runtap_app; CREATE TABLE __runtap_app(id); INSERT INTO __runtap_app VALUES(1)",
        "ALTER TABLE __runtap_app RENAME TO original; CREATE VIEW __runtap_app AS SELECT * FROM original",
        "UPDATE __runtap_app SET active_digest='missing'",
        "DROP TABLE __runtap_files",
        "DROP TABLE __runtap_copy_origin",
        "UPDATE __runtap_app SET schedule_predecessor='prior',active_digest='missing'",
    ] {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("PRAGMA foreign_keys=OFF; {change}"))
            .unwrap();
        let broken = fs::read(&path).unwrap();
        for check in [
            deployment_check(&profile),
            cli(&profile, &["diagnostics", "health"]),
        ] {
            assert!(!check.status.success(), "accepted {change}");
            assert!(String::from_utf8_lossy(&check.stderr).contains("database for notes"));
        }
        assert!(fs::read(&path).unwrap() == broken);
        fs::write(&path, &draft).unwrap();
    }
    successful(cli(&profile, &["diagnostics", "health"]));
}

#[test]
fn interrupted_app_preserves_its_id_but_cannot_pass_a_backup_check() {
    use std::{fs, os::unix::fs::symlink};

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["app", "create", "notes"]));
    successful(cli(&profile, &["stop"]));
    let health = ["diagnostics", "health"];
    successful(cli(&profile, &health));
    let app = profile.join("apps/notes.sqlite3");
    let backup = home.path().join("saved");
    fs::rename(&app, &backup).unwrap();
    for linked in [false, true] {
        if linked {
            symlink(&backup, &app).unwrap();
        }
        assert!(!cli(&profile, &["start"]).status.success());
        assert!(!cli(&profile, &health).status.success());
        assert!(!deployment_check(&profile).status.success());
        assert_eq!(app.is_symlink(), linked);
    }
    fs::remove_file(&app).unwrap();
    for len in [0, 512] {
        let truncated = &fs::read(&backup).unwrap()[..len];
        fs::write(&app, truncated).unwrap();
        for check in [cli(&profile, &health), deployment_check(&profile)] {
            assert!(!check.status.success());
            assert!(String::from_utf8_lossy(&check.stderr).contains("database for notes"));
        }
        if len == 0 {
            successful(cli(&profile, &["start"]));
            let reserved = cli(&profile, &["app", "create", "notes"]);
            successful(cli(&profile, &["stop"]));
            assert!(!reserved.status.success());
        }
        assert!(fs::read(&app).unwrap() == truncated);
    }
    fs::rename(backup, app).unwrap();
    successful(deployment_check(&profile));
    successful(cli(&profile, &health));
}

#[test]
fn remote_connectors_survive_restart_without_a_native_app_store() {
    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    let connector = "remote-1234567890abcdef1234567890abcdef";
    let db = rusqlite::Connection::open(profile.join("host.sqlite")).unwrap();
    db.execute(
        "INSERT INTO apps(app, owner) VALUES (?1, 'operator')",
        [connector],
    )
    .unwrap();
    db.execute(
        "INSERT INTO remote_connectors VALUES (?1, 'https://remote.runtap.test/mcp', NULL, '[]', 0)",
        [connector],
    )
    .unwrap();
    drop(db);
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    assert!(!profile.join(format!("apps/{connector}.sqlite3")).exists());
}

#[test]
fn incompatible_profiles_are_refused_before_any_store_changes() {
    use std::fs;

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let marker = profile.join("instance-mode");
    let check = ["host", "--origin", "https://team.example", "--check"];
    assert!(!cli(&profile, &check).status.success());
    assert!(!profile.exists());
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
    let local = fs::read(&marker).unwrap();
    let stores = || {
        ["host.sqlite", "jobs.sqlite", "activity.sqlite", "vault-id"]
            .map(|name| fs::read(profile.join(name)).unwrap())
    };
    let original = stores();
    for invalid in [
        None,
        Some("local"),
        Some("1\nlocal"),
        Some("runtap/1\nlocal"),
        Some("runtap/2\nlocal"),
        Some("runtap/3\nlocal"),
        Some("runtap/4\nlocal"),
        Some("runtap/5\nlocal"),
        Some("runtap/6\nlocal"),
        Some("runtap/7\nlocal"),
        Some("runtap/7\nhttps://team.example"),
        Some("runtap/9\nlocal"),
        Some("runtap/8\nhttps://host/path"),
    ] {
        match invalid {
            None => fs::remove_file(&marker).unwrap(),
            Some(value) => fs::write(&marker, value).unwrap(),
        }
        for args in [
            &["diagnostics", "health"][..],
            &["status"],
            &["start"],
            &["operator-invite"],
            &["operator-reset"],
            &check,
        ] {
            let result = cli(&profile, args);
            assert!(!result.status.success(), "{args:?} accepted {invalid:?}");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("profile format"),
                "{args:?}: {result:?}"
            );
        }
        assert_eq!(fs::read_to_string(&marker).ok().as_deref(), invalid);
        assert!(original == stores());
    }
    fs::write(&marker, "runtap/8\nhttps://team.example").unwrap();
    let id = fs::read_to_string(profile.join("vault-id")).unwrap();
    successful(
        command(&profile)
            .args(check)
            .env(
                "RUNTAP_VAULT_KEY_FILE",
                home.path().join(".runtap-keys").join(id),
            )
            .output()
            .unwrap(),
    );
    assert!(
        !cli(
            &profile,
            &["host", "--origin", "https://other.example", "--check"]
        )
        .status
        .success()
    );
    assert!(!cli(&profile, &["start"]).status.success());
    assert!(original == stores());
    fs::write(marker, local).unwrap();
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
}

#[test]
fn an_install_retry_accepts_only_fresh_or_matching_incomplete_setup() {
    use std::{fs, os::unix::fs::DirBuilderExt};

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    let probe = || {
        let mut check = command(&profile);
        check.args(["host", "--origin", "https://team.example", "--check"]);
        check
    };
    let retry = || probe().arg("--retry-install").output().unwrap();
    assert!(!probe().output().unwrap().status.success());
    successful(retry());
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);

    let marker = profile.join("instance-mode");
    fs::write(&marker, "runtap/8\ninitializing\nhttps://team.example").unwrap();
    assert!(!probe().output().unwrap().status.success());
    successful(retry());
    fs::write(&marker, "runtap/8\ninitializing\nhttps://other.example").unwrap();
    assert!(!retry().status.success());
    fs::write(&marker, "runtap/8\nhttps://team.example").unwrap();
    assert!(!retry().status.success());
}

#[test]
fn interrupted_setup_is_retryable_but_an_incomplete_restore_cannot_start() {
    use std::{fs, net::TcpListener};

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let marker = profile.join("instance-mode");
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();
    let first = cli(&profile, &["start", "--port", &port]);
    assert!(String::from_utf8_lossy(&first.stderr).contains("busy"));
    let pending = fs::read(&marker).unwrap();
    successful(cli(&profile, &["start"]));
    let ready = fs::read(&marker).unwrap();
    assert_ne!(ready, pending);
    let status = successful(cli(&profile, &["status"]));
    fs::write(&marker, "runtap/8\nhttps://team.example").unwrap();
    let refused = cli(&profile, &["restart"]);
    fs::write(&marker, ready).unwrap();
    let after = successful(cli(&profile, &["status"]));
    successful(cli(&profile, &["stop"]));
    assert!(!refused.status.success());
    assert_eq!(after, status);

    for name in [
        "host.sqlite",
        "jobs.sqlite",
        "events.sqlite",
        "activity.sqlite",
        "apps",
    ] {
        let saved = home.path().join(name);
        let path = profile.join(name);
        fs::rename(&path, &saved).unwrap();
        let start = cli(&profile, &["start"]);
        assert!(
            String::from_utf8_lossy(&start.stderr).contains("profile format"),
            "{name}"
        );
        assert!(!path.exists());
        fs::rename(saved, path).unwrap();
    }
    let queue = profile.join("jobs.sqlite");
    let saved = home.path().join("saved");
    let marker_value = fs::read(&marker).unwrap();
    fs::rename(&queue, &saved).unwrap();
    fs::write(&marker, pending).unwrap();
    let incomplete = cli(&profile, &["start"]);
    assert!(!incomplete.status.success());
    assert!(!queue.exists());
    fs::write(&marker, marker_value).unwrap();
    fs::rename(saved, queue).unwrap();

    let partial = home.path().join("partial");
    fs::create_dir(&partial).unwrap();
    fs::set_permissions(&partial, fs::metadata(&profile).unwrap().permissions()).unwrap();
    fs::copy(
        profile.join("activity.sqlite"),
        partial.join("activity.sqlite"),
    )
    .unwrap();
    assert!(!cli(&partial, &["start"]).status.success());
    assert!(!partial.join("instance-mode").exists());
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));
}

#[test]
fn restored_profiles_require_an_intact_queue_before_review_and_resume() {
    use std::fs;

    let home = TempDir::new().unwrap();
    let profile = home.path().join("profile");
    let queue = profile.join("jobs.sqlite");
    let saved = home.path().join("original");
    let hold = profile.join("restore-hold");
    let review = ["start", "--review-restored"];
    successful(cli(&profile, &["start"]));
    successful(cli(&profile, &["stop"]));

    for args in [&review[..], &["start"], &["resume-restored"]] {
        let held = hold.exists();
        fs::rename(&queue, &saved).unwrap();
        rusqlite::Connection::open(&queue)
            .unwrap()
            .execute_batch("CREATE TABLE unrelated (id INTEGER)")
            .unwrap();
        let before = fs::read(&queue).unwrap();
        let result = cli(&profile, args);
        if result.status.success() {
            successful(cli(&profile, &["stop"]));
            panic!("{args:?} accepted a database without a queue");
        }
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("no such table: recurring_schedules")
        );
        assert!(fs::read(&queue).unwrap() == before);
        assert_eq!(hold.exists(), held);
        fs::rename(&saved, &queue).unwrap();
        if !held {
            successful(cli(&profile, &review));
            successful(cli(&profile, &["stop"]));
            assert!(hold.exists());
        }
    }
    successful(cli(&profile, &["resume-restored"]));
    successful(cli(&profile, &["stop"]));
    assert!(!hold.exists());
}
