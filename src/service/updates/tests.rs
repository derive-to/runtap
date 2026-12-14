use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use zeroize::Zeroizing;

use crate::access::{Accounts, users::Users};

use super::*;

fn versions(input: Value) -> Releases {
    serde_json::from_value(input).unwrap()
}

fn feed() -> Url {
    Url::parse("https://releases.runtap.test/channel/feed.json").unwrap()
}

#[test]
fn selects_a_semver_update_for_the_running_channel() {
    let releases = versions(json!({
        "latest": {"version":"0.2.10", "notes":"../notes#v0.2.10"},
        "beta": {"version":"0.3.0-beta.9"}
    }));
    assert!(releases.valid());
    assert_eq!(
        releases
            .notice(&feed(), &Version::parse("0.1.0").unwrap())
            .unwrap()
            .notes
            .as_deref(),
        Some("https://releases.runtap.test/notes#v0.2.10")
    );
    let available = |version: &str| {
        releases
            .notice(&feed(), &Version::parse(version).unwrap())
            .map(|notice| notice.available)
    };
    assert_eq!(available("0.2.9").as_deref(), Some("0.2.10"));
    assert_eq!(available("0.2.10"), None);
    assert_eq!(available("0.2.10+0123456789ab"), None);
    assert_eq!(available("0.2.9+dev").as_deref(), Some("0.2.10"));
    assert_eq!(available("0.3.0-beta.2").as_deref(), Some("0.3.0-beta.9"));
    assert_eq!(available("0.3.0-beta.10"), None);
    let stable = versions(json!({"latest":{"version":"0.3.0"}}));
    assert_eq!(
        stable
            .notice(&feed(), &Version::parse("0.3.0-beta.10").unwrap())
            .unwrap()
            .available,
        "0.3.0"
    );
}

#[test]
fn release_feed_rejects_nonpublic_urls_credentials_and_foreign_notes() {
    for value in [
        "http://releases.runtap.test/feed.json",
        "https://127.0.0.1/feed.json",
        "https://169.254.169.254/feed.json",
        "https://user:password@releases.runtap.test/feed.json",
        "https://releases.runtap.test/feed.json?secret=invalid",
        "https://releases.runtap.test/feed.json#fragment",
    ] {
        assert!(feed_url(value).is_none());
    }
    assert!(feed_url(feed().as_str()).is_some());
    for feed_json in [
        json!({"latest":{"version":"0.2.0-beta.1"}}),
        json!({"beta":{"version":"0.2.0"}}),
        json!({"latest":{"version":"0.2.0+build"}}),
    ] {
        assert!(!versions(feed_json).valid());
    }
    for target in ["https://another.runtap.test/notes", "javascript:void(0)"] {
        let releases = versions(json!({"latest":{"version":"0.2.0","notes":target}}));
        let notice = releases
            .notice(&feed(), &Version::parse("0.1.0").unwrap())
            .unwrap();
        assert_eq!(notice.available, "0.2.0");
        assert!(notice.notes.is_none());
    }
    assert!(serde_json::from_value::<Releases>(json!({"unrelated":"1.0.0"})).is_err());
}

fn hosted_routes(
    profile: Profile,
    receiver: watch::Receiver<Check>,
) -> (Router, Zeroizing<String>, Zeroizing<String>) {
    let accounts = std::sync::Arc::new(Accounts::open(profile.dir()).unwrap());
    let users = std::sync::Arc::new(Users::open(profile.dir()).unwrap());
    let now = now_secs();
    let sign_in = |invite: crate::access::users::Invite| {
        let registration = users.enroll(&invite.subject, &invite.token, now).unwrap();
        users
            .sign_in(&invite.subject, &registration.sign_in_key, now)
            .unwrap()
    };
    let operator = sign_in(users.provision_operator("Operator", now).unwrap());
    let member = sign_in(
        users
            .invite_member(&operator.user.principal(), "Member", now)
            .unwrap(),
    );
    let mut host = super::super::hosted_test_state(
        profile,
        accounts,
        users,
        PublicHttp::new().unwrap(),
        None,
        "https://runtap.test",
    );
    std::sync::Arc::get_mut(&mut host).unwrap().updates = Some(receiver);
    (
        super::super::router(host, Router::new()),
        operator.token,
        member.token,
    )
}

fn notice_request(credential: Option<&str>) -> Request<Body> {
    let mut request = Request::get("/api/self-host/update").header(header::HOST, "runtap.test");
    if let Some(credential) = credential {
        request = request.header(header::COOKIE, format!("__Host-runtap={credential}"));
    }
    request.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn only_a_current_hosted_operator_can_read_the_update_notice() {
    let fixture = tempfile::tempdir().unwrap();
    let profile = Profile::open(Some(fixture.path().join("profile"))).unwrap();
    let (sender, receiver) = watch::channel(Check::Pending);
    let (router, operator, member) = hosted_routes(profile, receiver);
    let read = |credential| router.clone().oneshot(notice_request(credential));
    assert_eq!(read(None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        read(Some(&member)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let first = read(Some(&operator));
    tokio::pin!(first);
    assert!(
        timeout(Duration::from_millis(50), &mut first)
            .await
            .is_err(),
        "the first operator request returned before the initial check finished"
    );
    sender.send_replace(Check::Ready(Some(Notice {
        current: "0.1.0".into(),
        available: "0.2.0".into(),
        notes: None,
    })));
    let status = first.await.unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    assert_eq!(status.headers()[header::CACHE_CONTROL], "no-store");
    let payload: Value =
        serde_json::from_slice(&to_bytes(status.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(payload["update"]["available"], "0.2.0");
    sender.send_replace(Check::Ready(None));
    let status = read(Some(&operator)).await.unwrap();
    let payload: Value =
        serde_json::from_slice(&to_bytes(status.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(payload, json!({"update":null}));
}

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn tls_fixture(root: &Path) -> (Fixture, PublicHttp, Url) {
    let mut child = Fixture(
        Command::new("python3")
            .arg(format!(
                "{}/tests/fixtures/release-feed.py",
                env!("CARGO_MANIFEST_DIR")
            ))
            .arg(root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let ready = BufReader::new(child.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let address = ready.parse().unwrap();
    let ca = reqwest::Certificate::from_pem(&std::fs::read(root.join("ca.pem")).unwrap()).unwrap();
    let http = PublicHttp::fixture_with_hosts(address, ca, &["releases.runtap.test"]);
    let feed = Url::parse(&format!(
        "https://releases.runtap.test:{}/feed.json",
        address.port()
    ))
    .unwrap();
    (child, http, feed)
}

#[tokio::test]
async fn a_pending_check_has_a_bounded_wait_and_a_closed_worker_returns_none() {
    let (send, receive) = watch::channel(Check::Pending);
    assert!(
        read_notice(receive.clone(), Duration::from_millis(10))
            .await
            .is_none()
    );
    drop(send);
    assert!(
        timeout(
            Duration::from_millis(100),
            read_notice(receive, FIRST_NOTICE_WAIT)
        )
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
async fn shutdown_releases_initial_notice_waiters() {
    let (state, receiver) = watch::channel(Check::Pending);
    let (stop, closed) = oneshot::channel();
    let worker = Worker {
        state,
        stop,
        task: tokio::spawn(async { closed.await.unwrap() }),
    };
    let first = read_notice(receiver, FIRST_NOTICE_WAIT);
    tokio::pin!(first);
    assert!(
        timeout(Duration::from_millis(10), &mut first)
            .await
            .is_err()
    );
    worker.release_waiters();
    assert!(
        timeout(Duration::from_millis(100), first)
            .await
            .unwrap()
            .is_none()
    );
    worker.stop().await;
}

#[tokio::test]
#[ignore = "Requires Python 3 and openssl for the isolated HTTPS release fixture"]
async fn first_operator_request_receives_the_initial_https_feed_result() {
    let fixture_dir = tempfile::tempdir().unwrap();
    let root = fixture_dir.path();
    let profile = Profile::open(Some(root.join("profile"))).unwrap();
    std::fs::write(
        root.join("response.json"),
        json!({
            "status": 200,
            "body": {"latest":{"version":"0.2.0","notes":"/notes/0.2.0"}},
            "delay_seconds": 0.5,
        })
        .to_string(),
    )
    .unwrap();
    let (_fixture, http, feed) = tls_fixture(root);
    let (receiver, worker) = start_for_feed(&profile, &http, feed.clone(), Version::new(0, 1, 0));
    assert!(matches!(&*receiver.borrow(), Check::Pending));
    let (router, operator, _) = hosted_routes(profile.clone(), receiver);
    let first = router
        .oneshot(notice_request(Some(&operator)))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(first.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(payload["update"]["available"], "0.2.0");
    assert_eq!(
        payload["update"]["notes"],
        feed.join("/notes/0.2.0").unwrap().as_str()
    );
    worker.stop().await;

    let mut overdue = Record::load(&profile, &feed).unwrap();
    overdue.checked_at = now_secs() - DAILY;
    overdue.save(&profile).await.unwrap();
    let (receiver, worker) = start_for_feed(&profile, &http, feed, Version::new(0, 1, 0));
    let notice = timeout(
        Duration::from_millis(400),
        read_notice(receiver, FIRST_NOTICE_WAIT),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(notice.available, "0.2.0");
    worker.stop().await;
}

#[tokio::test]
#[ignore = "Requires Python 3 and openssl for the isolated HTTPS release fixture"]
async fn release_notice_https_cache_offline_and_write_gate() {
    let fixture_dir = tempfile::tempdir().unwrap();
    let root = fixture_dir.path();
    let profile = Profile::open(Some(root.join("profile"))).unwrap();
    let response_path = root.join("response.json");
    let serve = |status: u16, body: Value| {
        std::fs::write(
            &response_path,
            json!({"status":status,"body":body}).to_string(),
        )
        .unwrap();
    };
    serve(
        200,
        json!({"latest":{"version":"0.2.0","notes":"/notes/0.2.0"}}),
    );

    let (_fixture, http, feed) = tls_fixture(root);
    let start = 10;
    let current = Version::parse("0.1.0").unwrap();
    let mut record = Record {
        feed: feed.to_string(),
        checked_at: 0,
        releases: Releases::default(),
    };
    let calls = || std::fs::read_to_string(root.join("requests.log")).unwrap();

    record.check(&profile, &http, &feed, start).await.unwrap();
    assert_eq!(
        record.releases.notice(&feed, &current).unwrap().available,
        "0.2.0"
    );
    let mut record = Record::load(&profile, &feed).unwrap();
    assert_eq!(record.checked_at, start);
    assert!(Record::load(&profile, &feed.join("other.json").unwrap()).is_none());

    serve(503, json!({}));
    record
        .check(&profile, &http, &feed, start + DAILY - 1)
        .await
        .unwrap();
    assert_eq!(calls(), "/feed.json anonymous Runtap\n");
    record
        .check(&profile, &http, &feed, start + DAILY)
        .await
        .unwrap();
    assert_eq!(
        record.releases.notice(&feed, &current).unwrap().available,
        "0.2.0"
    );
    assert_eq!(
        Record::load(&profile, &feed).unwrap().checked_at,
        start + DAILY
    );

    for (offset, status, payload) in [
        (2, 302, json!({})),
        (3, 200, json!({"invalid": true})),
        (
            4,
            200,
            json!({"latest":{"version":"0.2.0","notes":"https://other.invalid"}}),
        ),
    ] {
        serve(status, payload);
        record
            .check(&profile, &http, &feed, start + offset * DAILY)
            .await
            .unwrap();
        assert_eq!(
            record.releases.notice(&feed, &current).unwrap().available,
            "0.2.0"
        );
    }
    assert!(
        record
            .releases
            .notice(&feed, &current)
            .unwrap()
            .notes
            .is_none()
    );
    std::fs::write(
        &response_path,
        json!({
            "status": 200, "body": {"latest":{"version":"0.4.0"}}, "padding_bytes": FEED_LIMIT
        })
        .to_string(),
    )
    .unwrap();
    record
        .check(&profile, &http, &feed, start + 5 * DAILY)
        .await
        .unwrap();
    assert_eq!(
        record.releases.notice(&feed, &current).unwrap().available,
        "0.2.0"
    );
    assert_eq!(calls(), "/feed.json anonymous Runtap\n".repeat(6));
    serve(200, json!({"latest":{"version":"0.1.0"}}));
    record
        .check(&profile, &http, &feed, start + 6 * DAILY)
        .await
        .unwrap();
    assert!(record.releases.notice(&feed, &current).is_none());

    std::fs::write(
        &response_path,
        json!({
            "status": 200, "body": {"latest":{"version":"0.4.0"}}, "delay_seconds": 9
        })
        .to_string(),
    )
    .unwrap();
    let elapsed = std::time::Instant::now();
    record
        .check(&profile, &http, &feed, start + 7 * DAILY)
        .await
        .unwrap();
    assert!(elapsed.elapsed() >= REQUEST_TIMEOUT && elapsed.elapsed() < Duration::from_secs(8));
    assert!(record.releases.notice(&feed, &current).is_none());

    std::fs::create_dir(profile.dir().join(".release-check.json.tmp")).unwrap();
    assert!(
        record
            .check(&profile, &http, &feed, start + 8 * DAILY)
            .await
            .is_err()
    );
    assert_eq!(calls(), "/feed.json anonymous Runtap\n".repeat(8));
}
