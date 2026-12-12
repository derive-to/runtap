use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::{
    access::{
        Accounts,
        users::{Invite, Users},
    },
    net::PublicHttp,
    service::{Profile, hosted_test_state, router},
};

const API: &str = "/api/instance/activity";

#[tokio::test]
async fn instance_activity_is_operator_only_bounded_and_redacted() {
    let directory = tempfile::tempdir().unwrap();
    let profile = Profile::open(Some(directory.path().join("profile"))).unwrap();
    let users = Arc::new(Users::open(profile.dir()).unwrap());
    let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
    let now = now_millis();
    let seconds = now / 1000;
    let sign_in = |invite: Invite| {
        let registration = users
            .enroll(&invite.subject, &invite.token, seconds)
            .unwrap();
        users
            .sign_in(&invite.subject, &registration.sign_in_key, seconds)
            .unwrap()
    };
    let operator = sign_in(users.provision_operator("Operator", seconds).unwrap());
    let member = sign_in(
        users
            .invite_member(&operator.user.principal(), "Member", seconds)
            .unwrap(),
    );
    accounts
        .register_app("member-app", &member.user.principal())
        .unwrap();
    accounts
        .register_app("operator-app", &operator.user.principal())
        .unwrap();
    let host = hosted_test_state(
        profile,
        accounts,
        users.clone(),
        PublicHttp::new().unwrap(),
        None,
        "https://runtap.test",
    );
    let member_run = "b3".repeat(32);
    let expired = "fe".repeat(32);
    let shared = "8d".repeat(32);
    let operator_run = "10".repeat(32);
    let account_id = "private-provider-account-id";
    let job_id = "private-scheduled-run-id";
    {
        let mut db = host.activity.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        let write = |id: &str, app: &str, caller: Option<&str>, started, outcome| {
            tx.execute(
                "INSERT INTO tool_runs VALUES (?1,?2,'check','user',?3,9,?4)",
                params![id, app, started, outcome],
            )
            .unwrap();
            let trace = json!({
                "version": "verified-build",
                "caller": caller,
                "job": job_id,
                "accounts": [account_id],
                "capabilities": [{"operation":"account HTTP","offset_ms":2,"duration_ms":6,"completed":false}],
                "omitted": 1,
                "request": {"body": "synthetic-request-secret"},
                "account_label": "Private provider label"
            }).to_string();
            tx.execute(
                "INSERT INTO run_traces VALUES (?1,?2,?3)",
                params![id, caller, trace],
            )
            .unwrap();
        };
        write(
            &member_run,
            "member-app",
            Some(&member.user.id),
            now - 100,
            "failed",
        );
        write(
            &operator_run,
            "operator-app",
            Some(&operator.user.id),
            now - 200,
            "completed",
        );
        write(
            &shared,
            "operator-app",
            None,
            now - 2 * HOUR_MS,
            "cancelled",
        );
        write(
            &expired,
            "operator-app",
            None,
            now - MAX_AGE_MS - 1,
            "failed",
        );
        for index in 0..110 {
            write(
                &format!("{index:064x}"),
                "operator-app",
                Some(&operator.user.id),
                now - 300,
                "completed",
            );
        }
        tx.commit().unwrap();
    }
    assert!(matches!(
        require_operator(&host, &operator.user.principal()),
        Err(ApiError(StatusCode::FORBIDDEN, _))
    ));
    let router = router(host, Router::new());
    let read = |credential: Option<&str>, path: String| {
        let mut request = Request::get(path).header(header::HOST, "runtap.test");
        if let Some(credential) = credential {
            request = request.header(header::COOKIE, format!("__Host-runtap={credential}"));
        }
        router.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let parse = |response: axum::response::Response| async {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 128 * 1024).await.unwrap())
            .unwrap()
    };
    assert_eq!(
        read(None, API.into()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    for path in [
        API.to_owned(),
        format!("{API}/{member_run}"),
        format!("{API}?hours=1000"),
    ] {
        assert_eq!(
            read(Some(&member.token), path).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let result = |query: String| read(Some(&operator.token), format!("{API}{query}"));
    let recent = parse(result(String::new()).await.unwrap()).await;
    assert_eq!(recent.as_array().unwrap().len(), 100);
    assert_eq!(recent[0]["id"], member_run);
    assert_eq!(recent[0]["caller"], "other_user");
    assert_eq!(recent[1]["caller"], "current_user");
    assert!(!recent.to_string().contains(&member.user.id));
    let filtered = parse(
        result(format!(
            "?reference={}&app=member-app&caller={}&outcome=failed&hours=1",
            &member_run[..32],
            member.user.id,
        ))
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(filtered.as_array().unwrap(), &[recent[0].clone()]);
    for query in [
        "?app=member-app".to_owned(),
        format!("?caller={}", member.user.id),
        "?outcome=failed".to_owned(),
        format!("?reference={}", &member_run[..32]),
    ] {
        let single_filter = parse(result(query).await.unwrap()).await;
        assert_eq!(single_filter.as_array().unwrap(), &[recent[0].clone()]);
    }
    for query in [
        format!("?reference={member_run}&app=operator-app"),
        format!("?reference={member_run}&caller=me"),
        format!("?reference={member_run}&outcome=completed"),
        format!("?reference={shared}&hours=1"),
    ] {
        assert_eq!(parse(result(query).await.unwrap()).await, json!([]));
    }
    let own = parse(
        result(format!("?reference={operator_run}&caller=me"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(own.as_array().unwrap().len(), 1);
    let shared_recent = parse(result("?caller=shared".into()).await.unwrap()).await;
    assert_eq!(shared_recent, json!([]));
    let shared_week = parse(result("?caller=shared&hours=168".into()).await.unwrap()).await;
    assert_eq!(shared_week.as_array().unwrap().len(), 1);
    assert_eq!(shared_week[0]["id"], shared);
    assert_eq!(shared_week[0]["caller"], "shared_app");
    let detail = parse(result(format!("/{member_run}")).await.unwrap()).await;
    assert_eq!(detail["run"], recent[0]);
    assert_eq!(
        detail["trace"],
        json!({
            "version": "verified-build",
            "capabilities": [{"operation":"account HTTP","offset_ms":2,"duration_ms":6,"completed":false}],
            "omitted": 1,
        })
    );
    assert_eq!(
        result(format!("/{expired}")).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    for invalid in [
        "hours=169",
        "hours=0",
        "outcome=done",
        "caller=unknown",
        "reference=b3",
        "app=NOT-ID",
        "unrecognized=1",
    ] {
        assert_eq!(
            result(format!("?{invalid}")).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        read(Some(&operator.token), format!("/api/activity/{member_run}"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let personal = parse(
        read(Some(&member.token), format!("/api/activity/{member_run}"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(personal["trace"]["accounts"], json!([account_id]));
    assert_eq!(personal["trace"]["job"], job_id);

    users.sign_out(&operator.token).unwrap();
    assert_eq!(
        result(String::new()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}
