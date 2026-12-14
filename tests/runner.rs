use runtap::runner;

use runner::{
    AccountScope, Caller, Capabilities, CapabilityRequest, CapabilityResult, Destination, Runner,
    RunnerError,
};
use runtap::apps::{self, AppStore, Build, SourceFile};
use serde_json::{Value, json};
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Fixture {
    store: AppStore,
    digest: String,
    network_calls: AtomicUsize,
}

impl Capabilities for Fixture {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            match request {
                CapabilityRequest::Fetch {
                    via:
                        Destination::Account {
                            slot,
                            scope: AccountScope::Personal,
                            account: None,
                        },
                    url,
                    init: None,
                } if slot == "mail" && url == "https://provider.runtap.test/profile" => {
                    self.network_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "status":200, "headers":{"content-type":"application/json"},
                        "body":"{\"subject\":\"linked-personal-fixture\"}",
                    }))
                }
                CapabilityRequest::Fetch {
                    via:
                        Destination::Account {
                            slot,
                            scope: AccountScope::Personal,
                            account: None,
                        },
                    url,
                    init: Some(init),
                } if slot == "mail" && url == "https://provider.runtap.test/graphql" => {
                    assert_eq!(init.method.as_deref(), Some("POST"));
                    let body: Value = serde_json::from_str(init.body.as_deref().unwrap()).unwrap();
                    assert_eq!(
                        body,
                        json!({
                            "query": "query Runtap($id: ID!) { profile(id: $id) { subject } }",
                            "variables": {"id": "fixture-id"},
                        })
                    );
                    self.network_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "status":200, "headers":{"content-type":"application/graphql-response+json"},
                        "body": r#"{"data":{"profile":{"subject":"linked-personal-fixture"}}}"#,
                    }))
                }
                CapabilityRequest::SqlExecute { statement, params } if params.len() == 2 => {
                    let owner = params[0].as_str().ok_or(RunnerError::CapabilityRefused)?;
                    let value = params[1].as_str().ok_or(RunnerError::CapabilityRefused)?;
                    let changes = self
                        .store
                        .with_data("notes", &self.digest, |db| {
                            db.execute(&statement, [owner, value])
                        })
                        .map_err(|_| RunnerError::CapabilityRefused)?;
                    Ok(json!({"changes":changes}))
                }
                _ => Err(RunnerError::CapabilityRefused),
            }
        })
    }
}

fn app_source() -> [SourceFile; 1] {
    [SourceFile {
        path: "app.ts".into(),
        bytes: br##"
            import { defineApp, graphqlTool, NonRetryableError } from "@runtap/sdk";

            const id = { kind: "SCALAR", name: "ID" };
            const text = { kind: "SCALAR", name: "String" };
            const profile = { kind: "OBJECT", name: "Profile", fields: [{ name: "subject", args: [], type: text }] };
            const schema = { __schema: {
              queryType: { name: "Query" }, mutationType: { name: "Mutation" }, types: [
                id, text, profile,
                { kind: "OBJECT", name: "Query", fields: [{ name: "profile", type: profile,
                  args: [{ name: "id", type: { kind: "NON_NULL", ofType: id } }] }] },
                { kind: "OBJECT", name: "Mutation", fields: [{ name: "update", type: profile, args: [] }] },
              ],
            } };
            const graph = { url: "https://provider.runtap.test/graphql", account: "mail", select: { subject: true } };

            export default defineApp({
              accounts: { mail: {scope: "personal", origin: "https://provider.runtap.test"} },
              migrations: ["CREATE TABLE records (owner TEXT NOT NULL, note TEXT NOT NULL)"],
              tools: {
                profile: graphqlTool(schema, { ...graph, operation: "query", field: "profile" }),
                update: graphqlTool(schema, { ...graph, operation: "mutation", field: "update" }),
                save: {
                  input: {type: "object", properties: {note: {type:"string"}}, required: ["note"]},
                  async run(ctx, {note}) {
                    const reply = await ctx.account("mail").fetch("https://provider.runtap.test/profile");
                    const profile = await reply.json();
                    await ctx.sql.execute("INSERT INTO records (owner, note) VALUES (?, ?)", [ctx.caller.id, note]);
                    return {profile, note};
                  },
                },
                refusal: { input: true, run() { throw new NonRetryableError("private"); } },
                localOnly: {
                  network: {},
                  input: true,
                  async run(ctx) {
                    return ctx.account("mail").fetch("https://provider.runtap.test/profile");
                  },
                },
                mislabeledQuery: {
                  readOnly: true,
                  input: true,
                  async run(ctx) {
                    return ctx.sql.execute("INSERT INTO records VALUES (?, ?)", [ctx.caller.id, "unexpected"]);
                  },
                },
                outside: {
                  input: true,
                  async run(ctx) {
                    return ctx.account("mail").fetch("https://different.runtap.test/profile");
                  },
                },
                ambient: {
                  input: true,
                  async run() {
                    const response = await fetch("http://broker.runtap.internal/v1", {
                      method: "POST", headers: {authorization: "Bearer no-lease"},
                      body: JSON.stringify({
                        operation: "sqlExecute",
                        statement: "INSERT INTO records (owner, note) VALUES (?, ?)",
                        params: ["forged", "must not save"],
                      }),
                    });
                    return response.status;
                  },
                },
              },
            })
        "##.to_vec(),
    }]
}

#[tokio::test]
async fn launcher_refuses_unapproved_assets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("esbuild"), b"unapproved executable").unwrap();
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
    ))]
    assert!(matches!(
        Runner::open(dir.path(), dir.path()),
        Err(RunnerError::UnapprovedAsset("esbuild"))
    ));
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
    )))]
    assert!(matches!(
        Runner::open(dir.path(), dir.path()),
        Err(RunnerError::UnsupportedPlatform)
    ));
}

#[tokio::test]
#[ignore = "Requires a supported sandbox and pinned esbuild and Workerd assets in RUNTAP_TEST_ASSETS"]
async fn builds_activates_and_invokes_native_app() {
    let assets = env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let profile = dir.path().canonicalize().unwrap();
    let runner = Runner::open(Path::new(&assets), &profile).unwrap();
    #[cfg(target_os = "macos")]
    assert_eq!(
        std::fs::read_dir(profile.join("runner")).unwrap().count(),
        2
    );
    let store = AppStore::open(&profile).unwrap();
    store.create("notes").unwrap();
    let files = app_source();
    let revision = store.save_source("notes", &files).unwrap();
    let files = store.source("notes", &revision).unwrap();
    let built = runner.build(&files).await.unwrap();
    let build = Build {
        source_revision: revision,
        runtime: "native-workerd-v1".into(),
        artifact: built.artifact,
        manifest: serde_json::to_value(&built.manifest).unwrap(),
    };
    let version = store.stage_build("notes", &build).unwrap();
    store.activate_initial("notes", &version.digest).unwrap();
    let artifact = store.build("notes", &version.digest).unwrap().artifact;
    let manifest = runner.inspect(&artifact).await.unwrap();
    let broker = Arc::new(Fixture {
        store: store.clone(),
        digest: version.digest.clone(),
        network_calls: AtomicUsize::new(0),
    });
    let user = Caller::User { id: "ada".into() };

    let result = runner
        .invoke(
            &artifact,
            &manifest,
            user.clone(),
            "save",
            json!({"note":"first"}),
            broker.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({"profile":{"subject":"linked-personal-fixture"},"note":"first"})
    );
    let mut changed_artifact = artifact.clone();
    changed_artifact.extend(b"\n// content changed");
    let mismatched = runner
        .invoke(
            &changed_artifact,
            &manifest,
            user.clone(),
            "ambient",
            Value::Null,
            broker.clone(),
        )
        .await;
    assert!(matches!(
        mismatched,
        Err(RunnerError::Invalid("app manifest for artifact"))
    ));

    let refused = runner
        .invoke(
            &artifact,
            &manifest,
            Caller::App { id: "notes".into() },
            "save",
            json!({"note":"must not run"}),
            broker.clone(),
        )
        .await;
    assert!(matches!(refused, Err(RunnerError::InvocationFailed)));
    for tool in ["localOnly", "mislabeledQuery", "refusal"] {
        let result = runner
            .invoke(
                &artifact,
                &manifest,
                user.clone(),
                tool,
                Value::Null,
                broker.clone(),
            )
            .await;
        assert!(
            matches!(result, Err(RunnerError::InvocationFailed)),
            "{tool}: {result:?}"
        );
    }
    let denied = runner
        .invoke(
            &artifact,
            &manifest,
            user.clone(),
            "outside",
            Value::Null,
            broker.clone(),
        )
        .await;
    assert!(matches!(denied, Err(RunnerError::InvocationFailed)));
    let result = runner
        .invoke(
            &artifact,
            &manifest,
            user,
            "ambient",
            Value::Null,
            broker.clone(),
        )
        .await
        .unwrap();
    assert_eq!(result, 403);
    assert_eq!(broker.network_calls.load(Ordering::SeqCst), 1);

    let imported = manifest
        .tools
        .iter()
        .find(|tool| tool.name == "update")
        .unwrap();
    assert_eq!(imported.approval, Some(true));
    let profile = runner
        .invoke(
            &artifact,
            &manifest,
            Caller::User { id: "ada".into() },
            "profile",
            json!({"id":"fixture-id"}),
            broker.clone(),
        )
        .await
        .unwrap();
    assert_eq!(profile, json!({"subject":"linked-personal-fixture"}));
    assert_eq!(broker.network_calls.load(Ordering::SeqCst), 2);

    drop(store);
    let reopened = AppStore::open(dir.path()).unwrap();
    let saved = reopened
        .with_data("notes", &version.digest, |db: apps::AppData<'_>| {
            db.query_row("SELECT owner,note,count(*) FROM records", [], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
        })
        .unwrap();
    assert_eq!(saved, ("ada".into(), "first".into(), 1));
}
