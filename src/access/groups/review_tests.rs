use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use zeroize::Zeroizing;

use crate::{
    access::provider_oauth::server::Server,
    net::PublicHttp,
    service::{Profile, hosted_test_state, router},
};

use super::{tests::browser, *};

const ORIGIN: &str = "https://runtap.test";

struct Fixture {
    accounts: Arc<Accounts>,
    users: Arc<users::Users>,
    routes: Router,
    group: String,
    operator: (Principal, Zeroizing<String>),
    admin: (Principal, Zeroizing<String>),
    member: (Principal, Zeroizing<String>),
}

fn host(dir: &tempfile::TempDir) -> Fixture {
    let profile = Profile::open(Some(dir.path().join("host"))).unwrap();
    let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
    let users = Arc::new(users::Users::open(profile.dir()).unwrap());
    let state = hosted_test_state(
        profile,
        accounts.clone(),
        users.clone(),
        PublicHttp::new().unwrap(),
        None,
        ORIGIN,
    );
    let now = users::now_secs();
    let operator = browser(
        &users,
        users.provision_operator("Operator", now).unwrap(),
        now,
    );
    let admin = users
        .invite_member_with_role(&operator.0, "Admin", true, now)
        .unwrap();
    let member = users.invite_member(&operator.0, "Reader", now).unwrap();
    Fixture {
        group: accounts.create_group(&operator.0, "Design").unwrap().id,
        routes: router(state, Router::new()),
        operator,
        admin: browser(&users, admin, now),
        member: browser(&users, member, now),
        accounts,
        users,
    }
}

async fn request(
    routes: &Router,
    token: &str,
    method: Method,
    path: &str,
    review: Option<&Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "runtap.test")
        .header("origin", ORIGIN)
        .header("cookie", format!("__Host-runtap={token}"));
    if let Some(review) = review {
        let revision = review["revision"].as_str().unwrap();
        request = request.header("if-match", format!("\"{revision}\""));
    }
    let response = routes
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, body)
}

#[tokio::test]
async fn group_read_only_shows_grants_the_viewer_controls() {
    let dir = tempfile::tempdir().unwrap();
    let Fixture {
        accounts,
        users,
        routes,
        group,
        operator: (operator, op),
        admin: (admin, admin_token),
        member: (member, member_token),
    } = host(&dir);
    let path = format!("/api/groups/{group}");
    let review = format!("{path}?member={}", member.subject());
    let (status, empty) = request(&routes, &admin_token, Method::GET, &review, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["included"], false);
    let other = accounts.create_group(&admin, "Other").unwrap().id;
    let other_path = format!("/api/groups/{other}/members/{}", member.subject());
    assert_eq!(
        request(
            &routes,
            &admin_token,
            Method::PUT,
            &other_path,
            Some(&empty)
        )
        .await
        .0,
        StatusCode::PRECONDITION_FAILED
    );
    for (app, owner) in [
        ("ledger", &operator),
        ("notes", &admin),
        ("personal", &member),
    ] {
        accounts.register_app(app, owner).unwrap();
        accounts
            .set_group_role(owner, app, &group, Some(AppRole::User), None)
            .unwrap();
    }
    accounts
        .rename_app("ledger", &operator, "Our Ledger")
        .unwrap();
    accounts
        .set_role("personal", &member, &operator, Some(AppRole::Editor))
        .unwrap();
    for (cookie, app, name) in [
        (&op, "ledger", "Our Ledger"),
        (&admin_token, "notes", "notes"),
    ] {
        let endpoint = format!("/api/apps/{app}/groups/{group}");
        let (status, review) = request(&routes, cookie, Method::GET, &endpoint, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(review["members"], json!({}));
        assert_eq!(review["role"], "user");
        assert_eq!(review["revision"].as_str().unwrap().len(), 64);
        assert_eq!(
            request(&routes, cookie, Method::GET, &path, None).await,
            (
                StatusCode::OK,
                json!({"apps":[{"app":app, "name":name, "role":"user"}],"integrations":[]})
            )
        );
    }
    let membership = format!("{path}/members/{}", member.subject());
    assert_eq!(
        request(
            &routes,
            &admin_token,
            Method::PUT,
            &membership,
            Some(&empty)
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    for (cookie, target) in [
        (&member_token, path.as_str()),
        (&member_token, &format!("/api/apps/personal/groups/{group}")),
        (&op, &format!("/api/apps/personal/groups/{group}")),
        (&admin_token, &format!("/api/apps/ledger/groups/{group}")),
        (&member_token, &review),
        (&admin_token, &review),
        (&op, &format!("{path}?member=unknown")),
        (&op, "/api/groups/unknown"),
    ] {
        assert_eq!(
            request(&routes, cookie, Method::GET, target, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    accounts
        .set_group_member(&operator, &group, member.subject(), true, None)
        .unwrap();
    users
        .reset_member_sign_in(&operator, member.subject(), users::now_secs())
        .unwrap();
    let (status, inactive) = request(&routes, &op, Method::GET, &review, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inactive["included"], true);
    assert_eq!(
        request(&routes, &op, Method::DELETE, &membership, Some(&inactive))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&routes, &op, Method::GET, &review, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&routes, &op, Method::PUT, &membership, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    users.sign_out(&op).unwrap();
    assert_eq!(
        request(&routes, &op, Method::GET, &review, None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn group_removal_during_recovery_preserves_personal_links_to_everyone_apps() {
    use crate::access::{Slot, SlotScope, VaultKey};
    let dir = tempfile::tempdir().unwrap();
    let Fixture {
        accounts,
        users,
        routes,
        group,
        operator: (operator, op),
        member: (member, _),
        ..
    } = host(&dir);
    accounts
        .unlock(VaultKey::new(Zeroizing::new([1; 32])))
        .unwrap();
    let slot = Slot {
        name: "reports",
        oauth_origin: None,
        provider: "https://provider.test",
        scope: SlotScope::Personal,
        many: false,
    };
    let account = accounts
        .create_account(&member, slot.provider, "Personal", b"fixture-token")
        .unwrap();
    let subject = member.subject();
    accounts
        .set_group_member(&operator, &group, subject, true, None)
        .unwrap();
    for app in ["everyone", "team", "both"] {
        accounts.register_app(app, &operator).unwrap();
        if app != "team" {
            accounts.share_with_everyone(&operator, app, true).unwrap();
        }
        if app != "everyone" {
            accounts
                .set_group_role(&operator, app, &group, Some(AppRole::User), None)
                .unwrap();
        }
        accounts
            .link(app, &member, &slot, Some(&account.id))
            .unwrap();
    }
    let now = users::now_secs();
    let role_review = format!("/api/apps/both/groups/{group}");
    let prior = request(&routes, &op, Method::GET, &role_review, None)
        .await
        .1;
    assert_eq!(prior["members"][subject]["active"], true);
    let path = format!("/api/groups/{group}");
    let removal = format!("{path}/removal");
    let before = request(&routes, &op, Method::GET, &removal, None).await.1;
    let invite = users.reset_member_sign_in(&operator, subject, now).unwrap();
    let after = request(&routes, &op, Method::GET, &removal, None).await.1;
    assert_ne!(before["revision"], after["revision"]);
    assert_eq!(
        after["members"][subject]["member"],
        json!({"label":"Reader","active":false})
    );
    let suspended = request(&routes, &op, Method::GET, &role_review, None)
        .await
        .1;
    assert_ne!(prior["revision"], suspended["revision"]);
    assert_eq!(suspended["members"][subject]["label"], "Reader");
    assert_eq!(suspended["members"][subject]["active"], false);
    assert_eq!(
        suspended["members"][subject]["remaining"],
        json!({"role":"user","via":["Everyone"]})
    );
    let (status, review) = request(
        &routes,
        &op,
        Method::GET,
        &format!("{path}?member={subject}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["member"], after["members"][subject]["member"]);
    assert_eq!(review["apps"][0]["app"], "both");
    assert_eq!(
        review["apps"][0]["remaining"],
        json!({"role":"user","via":["Everyone"]})
    );
    assert_eq!(review["apps"][1]["remaining"], Value::Null);
    assert!(accounts.app_access(&member, None).unwrap().is_empty());
    assert_eq!(
        request(
            &routes,
            &op,
            Method::DELETE,
            &format!("{path}/members/{subject}"),
            Some(&review)
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(!accounts.can_use("everyone", &member).unwrap());
    let (restored, _) = browser(&users, invite, now);
    for app in ["everyone", "both"] {
        assert!(
            accounts.link_occupied(app, &restored, &slot).unwrap(),
            "{app}"
        );
    }
    assert!(!accounts.can_use("team", &restored).unwrap());
    accounts
        .set_group_member(&operator, &group, subject, true, None)
        .unwrap();
    assert!(!accounts.link_occupied("team", &restored, &slot).unwrap());
}

#[tokio::test]
async fn membership_review_predicts_only_the_strongest_remaining_grants_and_guards_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let Fixture {
        accounts,
        users,
        routes,
        group,
        operator: (operator, op),
        member: (member, _),
        ..
    } = host(&dir);
    let other = accounts.create_group(&operator, "Engineering").unwrap().id;
    let subject = member.subject();
    accounts
        .set_group_member(&operator, &other, subject, true, None)
        .unwrap();
    for app in ["drop", "keep", "lose"] {
        accounts.register_app(app, &operator).unwrap();
        accounts
            .set_group_role(&operator, app, &group, Some(AppRole::Editor), None)
            .unwrap();
    }
    accounts
        .share_with_everyone(&operator, "drop", true)
        .unwrap();
    accounts
        .set_group_role(&operator, "drop", &other, Some(AppRole::User), None)
        .unwrap();
    accounts
        .set_role("keep", &operator, &member, Some(AppRole::Editor))
        .unwrap();
    accounts
        .share_with_everyone(&operator, "keep", true)
        .unwrap();

    let preview = format!("/api/groups/{group}?member={subject}");
    let membership = format!("/api/groups/{group}/members/{subject}");
    let read = || request(&routes, &op, Method::GET, &preview, None);
    let (status, before) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["included"], false);
    assert_eq!(
        before["apps"],
        json!([
            {"app":"drop","name":"drop","role":"editor","remaining":{"role":"user","via":["Everyone", "Engineering"]}},
            {"app":"keep","name":"keep","role":"editor","remaining":{"role":"editor","via":["direct access"]}},
            {"app":"lose","name":"lose","role":"editor","remaining":null}
        ])
    );
    assert!(!accounts.can_use("lose", &member).unwrap());
    let owner = format!("/api/groups/{group}?member={}", operator.subject());
    assert_eq!(
        request(&routes, &op, Method::GET, &owner, None).await.1["apps"][2]["remaining"],
        json!({"role":"editor","via":["ownership"]})
    );

    accounts.register_app("private", &member).unwrap();
    accounts
        .set_group_role(&member, "private", &group, Some(AppRole::Editor), None)
        .unwrap();
    assert_eq!(read().await.1, before);
    let wrong = format!("/api/groups/{group}/members/{}", operator.subject());
    assert_eq!(
        request(&routes, &op, Method::PUT, &wrong, Some(&before))
            .await
            .0,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        request(&routes, &op, Method::PUT, &membership, Some(&before))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(accounts.can_edit("lose", &member).unwrap());
    assert_eq!(
        request(&routes, &op, Method::DELETE, &membership, Some(&before))
            .await
            .0,
        StatusCode::PRECONDITION_FAILED
    );
    let included = read().await.1;
    assert_eq!(included["included"], true);
    assert_eq!(included["apps"], before["apps"]);
    accounts.set_role("keep", &operator, &member, None).unwrap();
    assert_eq!(
        request(&routes, &op, Method::DELETE, &membership, Some(&included))
            .await
            .0,
        StatusCode::PRECONDITION_FAILED
    );
    assert!(accounts.can_edit("keep", &member).unwrap());
    let fresh = read().await.1;
    assert_eq!(
        fresh["apps"][1]["remaining"],
        json!({"role":"user","via":["Everyone"]})
    );
    assert_eq!(
        request(&routes, &op, Method::DELETE, &membership, Some(&fresh))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&routes, &op, Method::DELETE, &membership, None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(!accounts.can_use("lose", &member).unwrap());
    assert!(accounts.can_use("drop", &member).unwrap());
    assert!(!accounts.can_edit("drop", &member).unwrap());
    let named_everyone = accounts.create_group(&operator, "Everyone").unwrap().id;
    accounts
        .set_group_member(&operator, &named_everyone, subject, true, None)
        .unwrap();
    accounts
        .set_group_role(
            &operator,
            "keep",
            &named_everyone,
            Some(AppRole::User),
            None,
        )
        .unwrap();
    assert_eq!(
        read().await.1["apps"][1]["remaining"],
        json!({"role":"user","via":["Everyone", "the ‘Everyone’ group"]})
    );
    users
        .revoke_member(&operator, subject, users::now_secs())
        .unwrap();
    assert_eq!(read().await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn integration_review_checks_each_complete_grant_on_the_same_registration() {
    let dir = tempfile::tempdir().unwrap();
    let Fixture {
        accounts,
        routes,
        group,
        operator: (operator, op),
        admin: (admin, admin_token),
        member: (member, _),
        ..
    } = host(&dir);
    let other = accounts.create_group(&operator, "Engineering").unwrap().id;
    let subject = member.subject();
    accounts
        .set_group_member(&operator, &group, subject, true, None)
        .unwrap();
    accounts
        .set_group_member(&operator, &other, subject, true, None)
        .unwrap();
    let server = Server {
        issuer: "https://provider.test".into(),
        authorization_endpoint: "https://provider.test/authorize".into(),
        token_endpoint: "https://provider.test/token".into(),
    };
    let register = |actor, label: &str, access: Value| {
        let input = serde_json::from_value(json!({
            "label":label, "client_id":format!("internal-{}", label.replace(' ', "-")), "access":access
        }))
        .unwrap();
        accounts
            .register_provider_client(actor, server.clone(), input, false)
            .unwrap()
    };
    let resource = "https://data.test";
    let profile = "https://profile.test";
    let design = json!({"type":"groups","groups":[group]});
    let everyone = json!({"type":"everyone"});
    let client = register(
        &operator,
        "Calendar",
        json!([
            {"resource":resource,"scopes":["read","write"],"audience":design},
            {"resource":resource,"scopes":["read"],"audience":design},
            {"resource":resource,"scopes":["read"],"profile_origin":profile,"audience":design},
            {"resource":resource,"scopes":[],"audience":design},
            {"resource":resource,"scopes":["list"],"audience":{"type":"groups","groups":[group,other]}},
            {"resource":resource,"scopes":["read","audit"],"audience":everyone},
            {"resource":resource,"scopes":["write"],"audience":everyone},
            {"resource":"https://other.test","scopes":["read","write"],"audience":everyone}
        ]),
    );
    register(
        &operator,
        "Other registration",
        json!([
            {"resource":resource,"scopes":["read","write"],"audience":everyone}
        ]),
    );
    let path = format!("/api/groups/{group}?member={subject}");
    let (status, review) = request(&routes, &op, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        review["integrations"],
        json!([
            {"label":"Calendar","resource":resource,"scopes":["read","write"],"retained":false},
            {"label":"Calendar","resource":resource,"scopes":["read"],"retained":true},
            {"label":"Calendar","resource":resource,"scopes":["read"],"profile_origin":profile,"retained":false},
            {"label":"Calendar","resource":resource,"scopes":[],"retained":false},
            {"label":"Calendar","resource":resource,"scopes":["list"],"retained":true}
        ])
    );
    register(
        &admin,
        "Private name",
        json!([
            {"resource":resource,"scopes":["personal"],"audience":design}
        ]),
    );
    assert_eq!(
        request(&routes, &op, Method::GET, &path, None).await.1,
        review
    );
    let summary = format!("/api/groups/{group}");
    assert_eq!(
        request(&routes, &admin_token, Method::GET, &summary, None).await,
        (
            StatusCode::OK,
            json!({"apps":[], "integrations":[{"label":"Private name","resource":resource,"scopes":["personal"]}]})
        )
    );
    let own = format!("{summary}?member={}", operator.subject());
    let (status, owner) = request(&routes, &op, Method::GET, &own, None).await;
    assert_eq!(status, StatusCode::OK);
    let retained = owner["integrations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["retained"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(retained, [true; 5]);
    accounts
        .db()
        .unwrap()
        .execute(
            "UPDATE provider_oauth_clients SET revision=revision+1,client_id='updated' WHERE id=?1",
            [&client.id],
        )
        .unwrap();
    let updated = request(&routes, &op, Method::GET, &path, None).await.1;
    assert_eq!(updated["integrations"], review["integrations"]);
    assert_ne!(updated["revision"], review["revision"]);
    assert!(!updated.to_string().contains(&client.id));
    assert_eq!(
        request(
            &routes,
            &op,
            Method::DELETE,
            &format!("{summary}/members/{subject}"),
            Some(&review)
        )
        .await
        .0,
        StatusCode::PRECONDITION_FAILED
    );
    accounts
        .set_group_member(&operator, &group, subject, false, None)
        .unwrap();
    for (target, expected) in client.access.iter().zip([false, true, false, false, true]) {
        let visible = accounts
            .provider_clients(&member, Some((&server, target)))
            .unwrap();
        assert_eq!(visible.iter().any(|entry| entry.id == client.id), expected);
    }
}

#[tokio::test]
async fn deleting_a_group_checks_the_reviewed_roster_and_remaining_access() {
    let dir = tempfile::tempdir().unwrap();
    let Fixture {
        accounts,
        routes,
        group,
        operator: (operator, op),
        admin: (_, admin),
        member: (member, guest),
        ..
    } = host(&dir);
    accounts.register_app("calendar", &operator).unwrap();
    accounts
        .set_group_role(&operator, "calendar", &group, Some(AppRole::Editor), None)
        .unwrap();
    let path = format!("/api/groups/{group}");
    let preview = format!("{path}/removal");
    for token in [&guest, &admin] {
        assert_eq!(
            request(&routes, token, Method::GET, &preview, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let read = || request(&routes, &op, Method::GET, &preview, None);
    let (status, empty) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["members"], json!({}));
    assert_eq!(empty["name"], "Design");
    let subject = member.subject();
    accounts
        .set_group_member(&operator, &group, subject, true, None)
        .unwrap();
    let delete = |review| request(&routes, &op, Method::DELETE, &path, review);
    assert_eq!(delete(None).await.0, StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(
        delete(Some(&empty)).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    let alone = read().await.1;
    assert_eq!(
        alone["members"][subject]["apps"][0]["remaining"],
        Value::Null
    );
    accounts
        .set_role("calendar", &operator, &member, Some(AppRole::User))
        .unwrap();
    assert_eq!(
        delete(Some(&alone)).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    assert!(accounts.can_edit("calendar", &member).unwrap());
    let updated = read().await.1;
    assert_eq!(
        updated["members"][subject]["apps"][0]["remaining"],
        json!({"role":"user","via":["direct access"]})
    );
    assert_eq!(delete(Some(&updated)).await.0, StatusCode::NO_CONTENT);
    assert!(accounts.can_use("calendar", &member).unwrap());
    assert!(!accounts.can_edit("calendar", &member).unwrap());
    assert_eq!(read().await.0, StatusCode::NOT_FOUND);
}
