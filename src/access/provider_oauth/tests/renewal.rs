use super::*;

const REPORTS: &str = "/api/apps/reports/accounts/work";
const ARCHIVE: &str = "/api/apps/archive/accounts/work";
const EDITOR: &str = "/api/apps/editor/accounts/work";

async fn linked_apis(host: &HostFixture, base: &Url) -> (Value, Value) {
    let owner = &host.owner;
    let origin = base.origin().ascii_serialization();
    let related = format!("https://related.runtap.test:{}", base.port().unwrap());
    let issuer = base.join("tenant").unwrap();
    for (app, api, scopes) in [
        ("reports", &origin, vec!["work:read"]),
        ("archive", &related, vec!["work:read"]),
        ("editor", &related, vec!["work:read", "work:write"]),
    ] {
        deploy_custom_app(
            host,
            app,
            json!({"origin":api,"scope":"personal","oauth":{
                "issuer":issuer.as_str(),"allowedOrigins":[origin,related],"scopes":scopes,
                "profileEndpoint":format!("{origin}/custom/profile")
            }}),
        )
        .await;
    }
    let register = async |mut client: Value| {
        client["access"] = json!([
            {"resource":origin,"scopes":["work:read","work:write"]},
            {"resource":related,"profile_origin":origin,"scopes":["work:read","work:write"]}
        ]);
        let (status, saved) = host
            .post(
                "/api/provider-oauth/clients",
                owner,
                json!({"server":{"issuer":issuer.as_str()},"client":client}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        json!({"id":saved["id"],"revision":saved["revision"]})
    };
    let original = register(json!({"label":"Original","client_id":"public-custom"})).await;
    let replacement = register(json!({
        "label":"Replacement","client_id":"custom-client",
        "client_secret":"custom-fixture-secret","authentication":"client_secret_basic"
    }))
    .await;
    let connect = json!({"label":"Work","client":original});
    let (path, response) = consent_for(host, owner, REPORTS, connect, "ok").await;
    let (status, saved) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let id = &saved["account"]["id"];
    let link = json!({"account":id});
    assert_eq!(
        host.request(Method::PUT, ARCHIVE, Some(owner), ORIGIN, link)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    (
        json!({"account_id":id,"client":original}),
        json!({"account_id":id,"client":replacement}),
    )
}

async fn profiles(host: &HostFixture) -> [(StatusCode, Value); 2] {
    [
        host.post("/api/apps/reports/tools/whoami", &host.owner, json!({}))
            .await,
        host.post("/api/apps/archive/tools/whoami", &host.owner, json!({}))
            .await,
    ]
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn delayed_renewal_cannot_replace_a_newer_consent() {
    let (host, base) = related_provider_host();
    let owner = &host.owner;
    let (original, replacement) = linked_apis(&host, &base).await;
    let requests = base.join("requests").unwrap();
    let counts = || get(&host.http, &requests);
    let (late, response) = consent_for(&host, owner, REPORTS, original, "permanent").await;
    let (extra, incremental) = consent_for(&host, owner, EDITOR, replacement.clone(), "ok").await;
    let (current, ok) = consent_for(&host, owner, ARCHIVE, replacement, "ok").await;
    let before = counts().await["refresh_token"].as_u64().unwrap();
    assert_eq!(profiles(&host).await[0].1["sub"], "first-fixture-user");
    assert_eq!(counts().await["refresh_token"], before + 1);
    let (status, connected) = host.post(&current, owner, ok).await;
    assert_eq!(status, StatusCode::OK, "{connected}");
    let exchanged = counts().await["authorization_code"].clone();
    let (stale, _) = host.post(&late, owner, response).await;
    let after = counts().await;
    let results = profiles(&host).await;
    let refreshes = counts().await["refresh_token"].as_u64().unwrap() - before;
    assert_eq!((stale, refreshes), (StatusCode::CONFLICT, 2));
    assert_eq!(after["authorization_code"], exchanged);
    for (status, profile) in results {
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["scope"], "work:read");
    }
    let (status, added) = host.post(&extra, owner, incremental).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let (_, profile) = host
        .post("/api/apps/editor/tools/whoami", owner, json!({}))
        .await;
    assert_eq!(profile["scope"], "work:read work:write");
}

#[tokio::test]
#[ignore = "requires the HTTPS provider fixture and runner assets"]
async fn short_sign_in_without_refresh_cannot_discard_a_renewable_grant() {
    let (host, base) = related_provider_host();
    let owner = &host.owner;
    let (_, replacement) = linked_apis(&host, &base).await;
    let (path, response) =
        consent_for(&host, owner, ARCHIVE, replacement.clone(), "short_lived").await;
    let (status, result) = host.post(&path, owner, response).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let profiles = profiles(&host).await;
    assert_eq!(
        (status, profiles.each_ref().map(|(s, _)| *s)),
        (StatusCode::CONFLICT, [StatusCode::OK; 2]),
        "{result} {profiles:?}"
    );
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("separate account")
    );
    for (_, profile) in profiles {
        assert_eq!(profile["sub"], "first-fixture-user");
        assert_eq!(profile["scope"], "work:read");
    }

    let separate = json!({
        "label":"Temporary", "client":replacement["client"], "expected_link":replacement["account_id"]
    });
    let (path, response) = consent_for(&host, owner, ARCHIVE, separate, "short_lived").await;
    let (status, added) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let other = &added["account"]["id"];
    assert_ne!(other, &replacement["account_id"]);
    let renew = json!({"account_id":other,"client":replacement["client"]});
    let (path, response) = consent_for(&host, owner, ARCHIVE, renew, "short_lived").await;
    let (status, renewed) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["account"]["id"], *other);

    let (path, response) =
        consent_for(&host, owner, REPORTS, replacement.clone(), "permanent").await;
    let (status, restored) = host.post(&path, owner, response).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["account"]["id"], replacement["account_id"]);
}
