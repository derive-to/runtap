use std::{fs, sync::Arc, time::Duration};

use reqwest::{Certificate, StatusCode};
use rmcp::model::{JsonObject, Tool};
use serde_json::{Value, json};
use url::Url;
use zeroize::Zeroizing;

use crate::access::{
    Accounts, AppRole, AppToolMode, AppToolScope, ConnectionAccount, GrantScope, Principal,
    ToolAccess, Transport, VaultKey,
    oauth::{ClientRegistration, OAuth},
};

use super::{Remote, RemoteError};

const AUDIENCE: &str = "https://runtap.test/mcp";
const REDIRECT: &str = "http://127.0.0.1:32891/api/remote/oauth/callback";

fn test_remote() -> (tempfile::TempDir, Remote, Principal, Principal) {
    let path = tempfile::tempdir().unwrap();
    let accounts = Arc::new(Accounts::open(path.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([1; 32])))
        .unwrap();
    let one = crate::access::users::fixture_principal(path.path(), "one");
    let two = crate::access::users::fixture_principal(path.path(), "two");
    let remote = Remote::open(path.path(), accounts).unwrap();
    (path, remote, one, two)
}

fn access(app: &str, name: &str) -> ToolAccess {
    ToolAccess {
        app: app.to_owned(),
        tool: name.to_owned(),
    }
}

fn tool(name: &str, description: &str) -> Tool {
    serde_json::from_value(json!({
        "name": name, "description": description, "inputSchema": {"type":"object"}
    }))
    .unwrap()
}

fn grant(
    remote: &Remote,
    owner: &Principal,
    app: &str,
    names: &[&str],
) -> crate::access::AuthorizedAgent {
    let tools: Vec<_> = names.iter().map(|name| access(app, name)).collect();
    let revisions = remote.grant_revisions(&tools).unwrap();
    let issued = remote
        .accounts
        .issue_agent_grant(
            owner,
            AUDIENCE,
            Transport::Http,
            GrantScope {
                tools: &tools,
                connector_revisions: &revisions,
                ..GrantScope::default()
            },
            Duration::from_secs(60),
        )
        .unwrap();
    remote
        .accounts
        .authenticate_agent(issued.token(), AUDIENCE, Transport::Http)
        .unwrap()
}

#[test]
fn refresh_keeps_unchanged_grants_and_cannot_pregrant_a_future_tool() {
    let (_profile, remote, owner, member) = test_remote();
    let url = Url::parse("https://remote.runtap.test/mcp").unwrap();
    let a = tool("same", "unchanged");
    let b = tool("modified", "old definition");
    let c = tool("gone", "removed");
    let connector = remote
        .registry
        .insert(&owner, &url, None, vec![a.clone(), b, c])
        .unwrap();
    let app = connector.id;
    remote.accounts.register_app("journal", &owner).unwrap();
    let native = remote.accounts.native_apps(&owner).unwrap();
    assert_eq!(native.len(), 1);
    assert_eq!(native[0].id, "journal");
    assert_eq!(remote.list(&owner).unwrap()[0].id, app);
    assert!(remote.list(&member).unwrap().is_empty());
    assert!(
        remote
            .accounts
            .issue_agent_grant(
                &owner,
                AUDIENCE,
                Transport::Http,
                GrantScope {
                    tools: &[access(&app, "future")],
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .is_err()
    );
    let agent = grant(&remote, &owner, &app, &["same", "modified", "gone"]);
    let stored = remote.registry.get(&app).unwrap();
    let tools = vec![
        a.clone(),
        tool("modified", "new definition"),
        tool("future", "added"),
    ];
    assert!(matches!(
        remote.registry.publish(&stored, &member, tools.clone()),
        Err(RemoteError::Forbidden)
    ));
    remote.registry.publish(&stored, &owner, tools).unwrap();
    assert!(matches!(
        remote.registry.publish(&stored, &owner, vec![a]),
        Err(RemoteError::Changed)
    ));
    assert_eq!(
        remote.accounts.agent_tools(&agent).unwrap(),
        [access(&app, "same")]
    );
    let new_agent = grant(&remote, &owner, &app, &["future", "modified"]);
    assert_eq!(remote.accounts.agent_tools(&new_agent).unwrap().len(), 2);
    assert!(remote.describe(&access(&app, "gone")).is_none());
}

#[tokio::test]
async fn disallows_nonpublic_or_credential_bearing_endpoint_shapes() {
    let (_profile, remote, owner, _) = test_remote();
    for candidate in [
        "http://remote.runtap.test/mcp",
        "https://127.0.0.1/mcp",
        "https://remote.runtap.test/mcp?token=fixture",
        "https://remote.runtap.test/mcp#fragment",
        "https://user:fixture@remote.runtap.test/mcp",
    ] {
        assert!(
            matches!(
                remote.import(&owner, candidate).await,
                Err(RemoteError::Destination)
            ),
            "{candidate}"
        );
    }
    assert!(remote.list(&owner).unwrap().is_empty());
}

async fn connect(
    remote: &Remote,
    owner: &Principal,
    wrong_owner: &Principal,
    app: &str,
    persona: &str,
) {
    let mut authorize = remote
        .begin_oauth(owner, app, "fixture-client", REDIRECT)
        .unwrap();
    authorize
        .query_pairs_mut()
        .append_pair("fixture_persona", persona);
    let response = remote.http.client().get(authorize).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    let callback = Url::parse(
        response
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(callback.origin(), Url::parse(REDIRECT).unwrap().origin());
    let pairs = callback
        .query_pairs()
        .collect::<std::collections::BTreeMap<_, _>>();
    let state: &str = &pairs["state"];
    let code: &str = &pairs["code"];
    let issuer: &str = &pairs["iss"];
    assert!(matches!(
        remote
            .complete_oauth(wrong_owner, state, code, Some(issuer))
            .await,
        Err(RemoteError::State)
    ));
    remote
        .complete_oauth(owner, state, code, Some(issuer))
        .await
        .unwrap();
    assert!(matches!(
        remote
            .complete_oauth(owner, state, code, Some(issuer))
            .await,
        Err(RemoteError::State)
    ));
}

#[tokio::test]
#[ignore = "requires the local official MCP SDK TLS fixture"]
async fn official_tls_fixture() {
    let (path, mut remote, owner, member) = test_remote();
    let port = std::env::var("RUNTAP_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let root = fs::read(std::env::var_os("RUNTAP_FIXTURE_CA").unwrap()).unwrap();
    remote.http = crate::net::PublicHttp::fixture(
        std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Certificate::from_pem(&root).unwrap(),
    );
    let base = format!("https://remote.runtap.test:{port}");
    let direct = remote
        .import(&owner, &format!("{base}/anonymous"))
        .await
        .unwrap();
    assert!(!direct.oauth);
    assert_eq!(direct.tools.len(), 2);
    let identity = access(&direct.id, "identity");
    let first = remote.describe(&identity).unwrap();
    assert_eq!(
        first.definition.annotations.unwrap().read_only_hint,
        Some(true)
    );
    assert!(
        remote
            .describe(&access(&direct.id, "stable"))
            .unwrap()
            .definition
            .annotations
            .is_none()
    );
    let agent = grant(&remote, &owner, &direct.id, &["identity", "stable"]);
    let app_mode = |mode| {
        let scopes = [AppToolScope {
            app: direct.id.clone(),
            mode,
        }];
        let client = OAuth::new(remote.accounts.clone())
            .register_client(
                &owner,
                ClientRegistration {
                    name: format!("Remote tools {mode:?}"),
                    redirect_uri: REDIRECT.into(),
                    tools: Vec::new(),
                    app_tools: scopes.to_vec(),
                    permissions: Default::default(),
                },
            )
            .unwrap();
        let revisions = remote.scope_revisions(&[], &scopes).unwrap();
        let grant = remote
            .accounts
            .issue_oauth_fixture_grant(&owner, &client, AUDIENCE, &revisions)
            .unwrap();
        remote
            .accounts
            .authenticate_agent(grant.access.token(), AUDIENCE, Transport::Http)
            .unwrap()
    };
    let all = app_mode(AppToolMode::All);
    let reader = app_mode(AppToolMode::ReadOnly);
    assert_eq!(
        remote
            .invoke(&reader, &identity, JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"anonymous"})
    );
    assert!(
        remote
            .invoke(&reader, &access(&direct.id, "stable"), JsonObject::new())
            .await
            .is_err()
    );
    assert_eq!(
        remote
            .invoke(&agent, &access(&direct.id, "identity"), JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"anonymous"})
    );
    println!("Anonymous HTTPS import, grant and official SDK tool call passed");

    let protected = remote.import(&owner, &format!("{base}/mcp")).await.unwrap();
    assert!(protected.oauth);
    assert!(protected.tools.is_empty());
    assert!(matches!(
        remote.refresh(&owner, &protected.id).await,
        Err(RemoteError::Connect)
    ));
    assert!(remote.accounts.list(&owner).unwrap().is_empty());
    connect(&remote, &owner, &member, &protected.id, "alice").await;
    remote
        .accounts
        .set_role(&protected.id, &owner, &member, Some(AppRole::User))
        .unwrap();
    assert!(matches!(
        remote
            .call_user(&member, &protected.id, "identity", JsonObject::new())
            .await,
        Err(RemoteError::Connect)
    ));
    connect(&remote, &member, &owner, &protected.id, "bob").await;
    let owner_agent = grant(&remote, &owner, &protected.id, &["identity"]);
    let member_agent = grant(&remote, &member, &protected.id, &["identity"]);
    for (actor, name) in [(&owner_agent, "alice"), (&member_agent, "bob")] {
        assert_eq!(
            remote
                .invoke(actor, &access(&protected.id, "identity"), JsonObject::new())
                .await
                .unwrap(),
            json!({"value":name})
        );
    }
    assert_ne!(
        remote.accounts.list(&owner).unwrap()[0].id,
        remote.accounts.list(&member).unwrap()[0].id
    );
    verify_remote_connection_accounts(&remote, &owner, &protected.id).await;
    assert!(
        fs::read(path.path().join("host.sqlite-wal"))
            .unwrap()
            .windows(b"fixture-bearer-alice".len())
            .all(|bytes| bytes != b"fixture-bearer-alice")
    );
    let owner_account = remote.accounts.list(&owner).unwrap().remove(0);
    remote.accounts.revoke(&owner, &owner_account.id).unwrap();
    assert!(matches!(
        remote
            .call_user(&owner, &protected.id, "identity", JsonObject::new())
            .await,
        Err(RemoteError::Connect)
    ));
    assert_eq!(
        remote
            .invoke(
                &member_agent,
                &access(&protected.id, "identity"),
                JsonObject::new()
            )
            .await
            .unwrap(),
        json!({"value":"bob"})
    );
    println!(
        "Protected OAuth code + PKCE, subject/replay rejection, two personal accounts and revocation passed"
    );

    assert_eq!(
        remote
            .http
            .client()
            .post(format!("{base}/rotate"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        remote
            .invoke(&reader, &identity, JsonObject::new())
            .await
            .is_err()
    );
    let latest = remote.refresh(&owner, &direct.id).await.unwrap();
    assert!(latest.tools.iter().any(|tool| tool.name == "new"));
    let changed = remote.describe(&identity).unwrap();
    assert!(changed.revision > first.revision);
    assert_eq!(
        changed.definition.annotations.unwrap().read_only_hint,
        Some(false)
    );
    let added = remote.describe(&access(&direct.id, "new")).unwrap();
    assert_eq!(added.revision, changed.revision);
    assert_eq!(
        added.definition.annotations.unwrap().read_only_hint,
        Some(true)
    );
    assert!(
        remote
            .invoke(&reader, &identity, JsonObject::new())
            .await
            .is_err()
    );
    assert!(
        remote
            .invoke(&all, &identity, JsonObject::new())
            .await
            .is_ok()
    );
    assert_eq!(
        remote
            .invoke(&reader, &access(&direct.id, "new"), JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"new"})
    );
    assert_eq!(
        remote.accounts.agent_tools(&agent).unwrap(),
        [access(&direct.id, "stable")]
    );
    assert!(
        remote
            .invoke(&agent, &access(&direct.id, "identity"), JsonObject::new())
            .await
            .is_err()
    );
    let new_grant = grant(&remote, &owner, &direct.id, &["new"]);
    assert_eq!(
        remote
            .invoke(&new_grant, &access(&direct.id, "new"), JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"new"})
    );
    println!(
        "Exact grants stayed exact. All and Read-only scopes followed the verified descriptor revision"
    );

    let replacement = remote
        .update(&owner, &protected.id, &format!("{base}/anonymous"))
        .await
        .unwrap();
    assert!(!replacement.oauth);
    assert!(remote.accounts.list(&member).unwrap().is_empty());
    assert!(
        remote
            .accounts
            .agent_tools(&member_agent)
            .unwrap()
            .is_empty()
    );
    remote
        .update(&owner, &direct.id, &format!("{base}/mcp"))
        .await
        .unwrap();
    remote
        .update(&owner, &direct.id, &format!("{base}/anonymous"))
        .await
        .unwrap();
    for grant in [&all, &reader] {
        assert!(remote.accounts.agent_scope(grant).unwrap().1.is_empty());
        assert!(
            remote
                .invoke(grant, &access(&direct.id, "new"), JsonObject::new())
                .await
                .is_err()
        );
    }
    let reopened = Remote::open(path.path(), remote.accounts.clone()).unwrap();
    let entries = reopened.list(&owner).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| !entry.oauth));
    assert_ne!(serde_json::to_value(entries).unwrap(), Value::Null);
    println!(
        "Endpoint replacement retired grants and credentials; connector inventory survived reopen"
    );
}

async fn verify_remote_connection_accounts(remote: &Remote, owner: &Principal, app: &str) {
    let accounts = &remote.accounts;
    let client = OAuth::new(accounts.clone())
        .register_client(
            owner,
            ClientRegistration {
                app_tools: Vec::new(),
                name: "Restricted remote account".into(),
                redirect_uri: REDIRECT.into(),
                tools: vec![ToolAccess {
                    app: app.into(),
                    tool: "identity".into(),
                }],
                permissions: Default::default(),
            },
        )
        .unwrap();
    let tool = access(app, "identity");
    let tools = std::slice::from_ref(&tool);
    let revisions = remote.grant_revisions(tools).unwrap();
    let grant = accounts
        .issue_oauth_fixture_grant(owner, &client, AUDIENCE, &revisions)
        .unwrap();
    let agent = accounts
        .authenticate_agent(grant.access.token(), AUDIENCE, Transport::Http)
        .unwrap();
    let account = accounts.list(owner).unwrap().remove(0);
    accounts
        .replace_oauth_account_policy(
            owner,
            &client,
            &[ConnectionAccount {
                app: app.into(),
                account: account.id,
            }],
        )
        .unwrap();
    assert_eq!(
        remote
            .invoke(&agent, &tool, JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"alice"})
    );
    accounts
        .replace_oauth_account_policy(owner, &client, &[])
        .unwrap();
    let error = remote
        .invoke(&agent, &tool, JsonObject::new())
        .await
        .unwrap_err();
    assert_eq!(error.data.unwrap()["reason"], "account_outside_connection");
    assert_eq!(
        remote
            .call_user(owner, app, "identity", JsonObject::new())
            .await
            .unwrap(),
        json!({"value":"alice"})
    );
    println!("Scoped MCP connection enforced its live personal account policy for the remote tool");
}
