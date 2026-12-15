use std::{env, time::Duration};

use crate::{
    access::AppRole,
    apps::SourceFile,
    jobs::{Failure, JobStore, Schedule, Scheduler, State, now_millis},
};

use super::*;

const NOTES: &str = r#"
import { defineApp } from "@runtap/sdk";

export default defineApp({
    accounts: { mail: {scope:"personal", origin:"https://example.com"} },
    migrations: ["CREATE TABLE records (owner TEXT NOT NULL, note TEXT NOT NULL)"],
    tools: {
        save: {
            input: {type:"object", properties:{note:{type:"string"}}, required:["note"]},
            async run(ctx, {note}) {
                await ctx.sql.execute("INSERT INTO records VALUES (?, ?)", [ctx.caller.id, note]);
                return {caller:ctx.caller, note};
            },
        },
        reject: {
            input: true,
            async run(ctx) {
                await ctx.sql.execute("INSERT INTO records VALUES (?, ?)", [ctx.caller.id, "rolled back"]);
                throw new Error("fixture rejection");
            },
        },
        selected: {
            input: {type:"number", const:Date.now()},
            async run(ctx, token) {
                return {caller:ctx.caller, token};
            },
        },
    },
});
"#;

async fn deploy(runtime: &AppRuntime, owner: &Principal, app: &str, source: &str) -> Version {
    let revision = runtime
        .apps
        .save_source(
            app,
            &[SourceFile {
                path: "app.ts".into(),
                bytes: source.as_bytes().to_vec(),
            }],
        )
        .unwrap();
    runtime.deploy(app, &revision, owner).await.unwrap()
}

fn queue(
    store: &JobStore,
    runtime: &AppRuntime,
    app: &str,
    version: &Version,
    tool: &str,
    note: &str,
    delay: i64,
) -> String {
    let now = now_millis();
    store
        .schedule(
            Schedule {
                app_id: app.into(),
                version: version.digest.clone(),
                tool: tool.into(),
                effect: runtime
                    .scheduled_effect(app, &version.digest, tool)
                    .unwrap(),
                due_at: now + delay,
                input: json!({"note":note}),
            },
            now,
        )
        .unwrap()
        .id
}

async fn terminal(store: &JobStore, id: &str) -> Job {
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let job = store.get(id).unwrap();
            if matches!(
                job.summary.state,
                State::Completed | State::Cancelled | State::Failed | State::Uncertain
            ) {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scheduled job reaches a terminal state")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Requires the pinned macOS ARM64 esbuild and Workerd assets in RUNTAP_TEST_ASSETS"]
async fn scheduled_app_runs_recover_receipts_and_keep_app_identity() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").expect("RUNTAP_TEST_ASSETS");
    let profile = dir.path();
    let store = JobStore::open(profile.join("host.sqlite")).unwrap();
    let apps = AppStore::open(profile).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    let owner = crate::access::users::fixture_principal(profile, "person");
    for app in ["notes", "external"] {
        apps.create(app).unwrap();
        accounts.register_app(app, &owner).unwrap();
    }
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone()).unwrap();

    let first = deploy(&runtime, &owner, "notes", NOTES).await;
    assert_eq!(
        runtime
            .scheduled_effect("notes", &first.digest, "save")
            .unwrap(),
        Effect::Local
    );
    for mode in [RunMode::Personal, RunMode::Agent] {
        assert_eq!(
            runtime
                .scheduled_effect_for("notes", &first.digest, "save", mode)
                .unwrap(),
            Effect::External
        );
    }
    let advertised = runtime.manifest("notes").unwrap();
    let reviewed_input = advertised["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "selected")
        .unwrap()["input"]["const"]
        .clone();
    assert!(reviewed_input.is_number());
    let member = crate::access::users::fixture_principal(profile, "other-person");
    assert!(matches!(
        runtime
            .invoke(
                "notes",
                "selected",
                reviewed_input.clone(),
                InvokeAs::User(member.clone())
            )
            .await,
        Err(InvocationError::Forbidden)
    ));
    accounts
        .set_role("notes", &owner, &member, Some(AppRole::User))
        .unwrap();
    assert_eq!(
        runtime
            .invoke(
                "notes",
                "selected",
                reviewed_input.clone(),
                InvokeAs::User(member)
            )
            .await
            .unwrap(),
        json!({"caller":{"kind":"user","id":"other-person"},"token":reviewed_input})
    );
    let replayed = queue(&store, &runtime, "notes", &first, "save", "replayed", 0);
    let claim = store.claim_due(now_millis()).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, replayed);
    store.mark_dispatched(&claim, now_millis()).unwrap();
    assert!(claim.job().summary.dispatched_at.is_none());
    let prepared = runtime.prepare_job(claim.job()).unwrap();
    let reviewed = runtime
        .review_invocation(prepared)
        .await
        .unwrap()
        .without_approval()
        .unwrap();
    runtime.invoke_prepared(reviewed).await.unwrap();
    let prior_claim = claim;
    let stale = queue(&store, &runtime, "notes", &first, "save", "stale", 500);

    let second = deploy(
        &runtime,
        &owner,
        "notes",
        &NOTES.replace("return {caller", "return {version:2, caller"),
    )
    .await;
    assert_ne!(first.digest, second.digest);
    let external = deploy(
        &runtime,
        &owner,
        "external",
        &NOTES.replace(
            "migrations:",
            "publicOrigins: [\"https://example.com\"], migrations:",
        ),
    )
    .await;
    let uncertain = queue(
        &store,
        &runtime,
        "external",
        &external,
        "save",
        "must not run",
        0,
    );
    let claim = store.claim_due(now_millis()).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, uncertain);
    store.begin_external(&claim, now_millis()).unwrap();

    let scheduled = queue(&store, &runtime, "notes", &second, "save", "scheduled", 800);
    let denied = queue(&store, &runtime, "notes", &second, "reject", "", 800);
    let cancelled = queue(&store, &runtime, "notes", &second, "save", "cancelled", 800);
    store.cancel(&cancelled, now_millis()).unwrap();
    drop(runtime);
    drop(store);

    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts).unwrap();
    let store = JobStore::open(profile.join("host.sqlite")).unwrap();
    let scheduler = Scheduler::spawn(store.clone(), runtime).unwrap();
    let result = terminal(&store, &replayed).await;
    assert_eq!(
        result.result,
        Some(json!({"caller":{"kind":"app","id":"notes"},"note":"replayed"}))
    );
    assert_eq!(result.summary.state, State::Completed);
    let result = terminal(&store, &scheduled).await;
    assert_eq!(
        result.result,
        Some(json!({"version":2,"caller":{"kind":"app","id":"notes"},"note":"scheduled"}))
    );
    assert_eq!(result.summary.state, State::Completed);
    assert!(result.summary.dispatched_at.unwrap() >= result.summary.due_at);
    let outcome = terminal(&store, &denied).await;
    assert_eq!(outcome.summary.state, State::Failed);
    assert_eq!(outcome.failure, Some(Failure::InvocationFailed));
    let outcome = terminal(&store, &stale).await;
    assert_eq!(outcome.failure, Some(Failure::VersionUnavailable));
    assert_eq!(outcome.summary.dispatched_at, None);
    assert_eq!(
        terminal(&store, &cancelled).await.summary.state,
        State::Cancelled
    );
    assert_eq!(
        terminal(&store, &uncertain).await.summary.state,
        State::Uncertain
    );
    scheduler.stop().await;
    assert!(
        InvocationTransaction::receipt(&apps, "notes", &first.digest, &replayed)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.mark_dispatched(&prior_claim, now_millis()),
        Err(crate::jobs::JobError::Conflict)
    ));
    assert!(matches!(
        store.complete(&prior_claim, &json!("late"), now_millis()),
        Err(crate::jobs::JobError::Conflict)
    ));
    assert_eq!(store.recover(now_millis()).unwrap().queued, 0);
    assert!(store.claim_due(now_millis()).unwrap().is_none());
    assert_eq!(
        store.get(&replayed).unwrap().result.unwrap()["note"],
        "replayed"
    );

    let records = apps
        .with_data("notes", &second.digest, |db| {
            query::query(db, "SELECT owner,note FROM records ORDER BY rowid", &[])
        })
        .unwrap();
    assert_eq!(
        records,
        json!([
            {"owner":"notes","note":"replayed"},
            {"owner":"notes","note":"scheduled"}
        ])
    );
    let count = apps
        .with_data("external", &external.digest, |db| {
            db.query_row("SELECT count(*) FROM records", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn restoring_job_storage_finishes_pending_results_without_repeating_writes() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let path = dir.path().join("jobs.sqlite");
    let store = JobStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF state ON scheduled_jobs
         WHEN NEW.state='completed' BEGIN SELECT RAISE(FAIL, 'storage outage'); END;",
    )
    .unwrap();
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts).unwrap();
    let version = deploy(&runtime, &owner, "notes", NOTES).await;
    let first = queue(&store, &runtime, "notes", &version, "save", "first", 0);
    let next = queue(&store, &runtime, "notes", &version, "save", "next", 1);
    let scheduler = Scheduler::spawn(store.clone(), runtime).unwrap();
    let receipt =
        || InvocationTransaction::receipt(&apps, "notes", &version.digest, &first).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while receipt().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(store.get(&first).unwrap().summary.state, State::Dispatched);
    assert_eq!(store.get(&next).unwrap().summary.state, State::Pending);
    let received = receipt().unwrap();
    assert!(received.sources.is_empty());
    db.execute_batch("DROP TRIGGER reject_completion").unwrap();
    assert_eq!(terminal(&store, &first).await.result, Some(received.value));
    assert_eq!(
        terminal(&store, &next).await.summary.state,
        State::Completed
    );
    scheduler.stop().await;
    assert!(receipt().is_none());
    assert!(
        InvocationTransaction::receipt(&apps, "notes", &version.digest, &next)
            .unwrap()
            .is_none()
    );
    let rows = apps
        .with_data("notes", &version.digest, |db| {
            query::query(db, "SELECT note FROM records ORDER BY rowid", &[])
        })
        .unwrap();
    assert_eq!(rows, json!([{"note":"first"},{"note":"next"}]));
}

fn provider_fixture() -> (String, PublicHttp) {
    let port: u16 = env::var("RUNTAP_PROVIDER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let ca = std::fs::read(env::var_os("RUNTAP_PROVIDER_FIXTURE_CA").unwrap()).unwrap();
    let provider = format!("https://remote.runtap.test:{port}");
    let http = PublicHttp::fixture(
        ([127, 0, 0, 1], port).into(),
        reqwest::Certificate::from_pem(&ca).unwrap(),
    );
    (provider, http)
}

#[tokio::test]
#[ignore = "Requires approved runner assets and the local HTTPS provider fixture"]
async fn weekly_read_recovers_at_the_next_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let (provider, http) = provider_fixture();
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    apps.create("reports").unwrap();
    accounts.register_app("reports", &owner).unwrap();
    let runtime =
        AppRuntime::with_client(Path::new(&assets), apps.clone(), accounts, http).unwrap();
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
            publicOrigins: ["PROVIDER"],
            events: { posted: { payload:{type:"object"} } },
            tools: {
                report: { input: {type:"object"}, readOnly: true, async run({http}) {
                    const reply = await http.fetch("PROVIDER/weekly");
                    if (!reply.ok) throw new Error("Cannot fetch report");
                    return reply.json();
                } }
            }
        });
    "#
    .replace("PROVIDER", &provider);
    let version = deploy(&runtime, &owner, "reports", &source).await;
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let now = now_millis();
    let schedule = Schedule {
        app_id: "reports".into(),
        version: version.digest.clone(),
        tool: "report".into(),
        effect: runtime
            .scheduled_effect("reports", &version.digest, "report")
            .unwrap(),
        due_at: now,
        input: json!({}),
    };
    assert_eq!(schedule.effect, Effect::External);
    let week = 7 * 86400;
    let rule = store.create_recurring(schedule, week, false, now).unwrap();
    let scheduler = Scheduler::spawn(store.clone(), runtime.clone()).unwrap();
    let first = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(job) = store.list(Some("reports"), 1).unwrap().first() {
                break terminal(&store, &job.id).await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    scheduler.stop().await;
    let series = store.list_recurring("reports", 1).unwrap().remove(0);
    assert_eq!(series.id, rule.id);
    assert_eq!(
        (first.summary.state, first.failure, series.suspended),
        (State::Failed, Some(Failure::InvocationFailed), false)
    );
    let next = now + i64::from(week) * 1000;
    assert_eq!(series.next_due, Some(next));
    let claim = store.claim_due(next).unwrap().unwrap();
    assert_ne!(claim.job().summary.id, first.summary.id);
    assert!(claim.job().summary.dispatched_at.is_none());
    let prepared = runtime.prepare_job(claim.job()).unwrap();
    let call = runtime.admit_job(prepared, false).await.unwrap();
    store.mark_dispatched(&claim, next).unwrap();
    let writer =
        InvocationTransaction::begin(&apps, "reports", &version.digest, Mode::Active(None))
            .unwrap();
    let result = runtime.invoke_prepared(call).await.unwrap();
    drop(writer);
    assert_eq!(result, json!({"attempt":2}));
    store.complete(&claim, &result, next).unwrap();
    assert_eq!(
        store.list_recurring("reports", 1).unwrap()[0].last_state,
        Some(State::Completed)
    );
}

#[tokio::test]
#[ignore = "Requires approved runner assets and the local HTTPS provider fixture"]
async fn access_lost_during_provider_write_cannot_be_reported_as_a_denied_job() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let (provider, http) = provider_fixture();
    let client = http.client();
    let writes = || async {
        let reply = client
            .get(format!("{provider}/requests"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&reply).unwrap()["published"]
            .as_u64()
            .unwrap_or(0)
    };
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    accounts
        .unlock(crate::access::VaultKey::new(zeroize::Zeroizing::new(
            [2; 32],
        )))
        .unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    let member = crate::access::users::fixture_principal(dir.path(), "member");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    accounts
        .set_role("notes", &owner, &member, Some(AppRole::User))
        .unwrap();
    let runtime =
        AppRuntime::with_client(Path::new(&assets), apps, accounts.clone(), http).unwrap();
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
            accounts: {publisher: {scope:"app", origin:"PROVIDER"}},
            tools: {
                publish: { input: {type:"object"}, async run(ctx) {
                    const reply = await ctx.account("publisher").fetch("PROVIDER/test-publish", {method:"POST"});
                    return {status:reply.status};
                }},
            },
        });
    "#
    .replace("PROVIDER", &provider);
    let version = deploy(&runtime, &owner, "notes", &source).await;
    let slot = Slot {
        name: "publisher",
        oauth_origin: None,
        provider: &provider,
        scope: SlotScope::App,
        many: false,
    };
    let connect = || {
        let account = accounts
            .create_account(&owner, &provider, "Publisher", b"fixture-token")
            .unwrap();
        accounts
            .link("notes", &owner, &slot, Some(&account.id))
            .unwrap();
        account
    };
    let account = connect();
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let schedule = |actor: &Principal| {
        let now = now_millis();
        store
            .schedule_as(
                Schedule {
                    app_id: "notes".into(),
                    version: version.digest.clone(),
                    tool: "publish".into(),
                    effect: Effect::External,
                    due_at: now,
                    input: json!({}),
                },
                now,
                false,
                RunIdentity::personal(actor),
            )
            .unwrap()
            .id
    };
    let scheduler = Scheduler::spawn(store.clone(), runtime.clone()).unwrap();
    let prior = writes().await;
    for (actor, count) in [(&member, 1), (&owner, 2), (&owner, 3)] {
        let job = schedule(actor);
        tokio::time::timeout(Duration::from_secs(5), async {
            while writes().await == prior + count - 1 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        if count == 1 {
            accounts.set_role("notes", &owner, &member, None).unwrap();
        } else if count == 2 {
            accounts.revoke(&owner, &account.id).unwrap();
            connect();
        } else {
            deploy(
                &runtime,
                &owner,
                "notes",
                &source.replace("status:reply.status", "status:reply.status, version:2"),
            )
            .await;
        }
        client
            .get(format!("{provider}/release"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let outcome = terminal(&store, &job).await;
        assert_eq!(outcome.summary.state, State::Uncertain);
        assert!(outcome.result.is_none());
        assert_eq!(writes().await, prior + count);
        if count == 1 {
            let denied = terminal(&store, &schedule(&member)).await;
            assert_eq!(denied.failure, Some(Failure::AccessDenied));
            assert!(denied.summary.dispatched_at.is_none());
            assert_eq!(writes().await, prior + count);
        }
    }
    scheduler.stop().await;
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn saturated_runner_does_not_dispatch_an_external_job() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts).unwrap();
    let source = NOTES.replace(
        "migrations:",
        r#"publicOrigins: ["https://example.com"], migrations:"#,
    );
    let version = deploy(&runtime, &owner, "notes", &source).await;
    let runner = runtime.isolated_runner();
    let mut active = Vec::new();
    let mut waiting = Vec::new();
    for _ in 0..8 {
        let mut request = Box::pin(runner.admit());
        match futures::poll!(&mut request) {
            std::task::Poll::Ready(slot) => active.push(slot.unwrap()),
            std::task::Poll::Pending => waiting.push(request),
        }
    }
    assert!(matches!(runner.admit().await, Err(RunnerError::Busy)));
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let job = queue(&store, &runtime, "notes", &version, "save", "once", 0);
    let due = store.get(&job).unwrap().summary.due_at;
    let scheduler = Scheduler::spawn(store.clone(), runtime).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let current = store.get(&job).unwrap().summary;
            assert_eq!(current.effect, Effect::External);
            assert_eq!(current.dispatched_at, None);
            if current.due_at > due {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(waiting);
    drop(active);
    assert_eq!(terminal(&store, &job).await.summary.state, State::Completed);
    scheduler.stop().await;
    let saved = apps
        .with_data("notes", &version.digest, |db| {
            query::query(db, "SELECT note FROM records", &[])
        })
        .unwrap();
    assert_eq!(saved, json!([{"note":"once"}]));
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn event_tools_take_the_writer_only_for_effects_and_commit_them_together() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts).unwrap();
    let source = r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
            migrations: ["CREATE TABLE records (note TEXT)"],
            events: { saved: { payload: { type: "object" } } },
            tools: {
                count: {
                    input: {type:"object"}, readOnly: true,
                    async run({sql}) {
                        return (await sql.query("SELECT count(*) AS n FROM records"))[0].n;
                    },
                },
                run: {
                    input: {type:"object"},
                    async run({sql, emit}, {name, save, fail}) {
                        if (save) {
                            await Promise.all(["a", "b"].map(suffix =>
                                sql.execute("INSERT INTO records VALUES (?)", [name + suffix])));
                        }
                        if (name) await emit("saved", {name});
                        if (fail) throw new Error("cancel");
                        return {ok:true};
                    },
                },
            },
        });
    "#;
    let version = deploy(&runtime, &owner, "notes", source).await;
    let call = |input| runtime.invoke("notes", "run", input, InvokeAs::User(owner.clone()));
    let writer =
        InvocationTransaction::begin(&apps, "notes", &version.digest, Mode::Active(None)).unwrap();
    assert_eq!(call(json!({})).await.unwrap(), json!({"ok":true}));
    writer
        .sql(|db| db.execute("INSERT INTO records VALUES ('hidden')", []))
        .unwrap();
    let count = || runtime.invoke("notes", "count", json!({}), InvokeAs::User(owner.clone()));
    assert_eq!(count().await.unwrap(), json!(0));
    drop(writer);

    call(json!({"name":"signal"})).await.unwrap();
    let first = apps.next_event("notes", None, "owner", 0).unwrap().unwrap();
    assert_eq!(first.payload, json!({"name":"signal"}));
    assert!(
        call(json!({"name":"cancel", "save":true, "fail":true}))
            .await
            .is_err()
    );
    assert_eq!(apps.event_head("notes").unwrap(), first.seq);
    call(json!({"name":"kept","save":true})).await.unwrap();
    let next = apps
        .next_event("notes", None, "owner", first.seq)
        .unwrap()
        .unwrap();
    assert_eq!(next.payload, json!({"name":"kept"}));
    let rows = apps
        .with_data("notes", &version.digest, |db| {
            query::query(db, "SELECT note FROM records ORDER BY note", &[])
        })
        .unwrap();
    assert_eq!(rows, json!([{"note":"kepta"},{"note":"keptb"}]));

    let plain = source.replace("events: { saved: { payload: { type: \"object\" } } },", "");
    let version = deploy(&runtime, &owner, "notes", &plain).await;
    let writer =
        InvocationTransaction::begin(&apps, "notes", &version.digest, Mode::Active(None)).unwrap();
    writer
        .sql(|db| db.execute("INSERT INTO records VALUES ('later')", []))
        .unwrap();
    assert_eq!(count().await.unwrap(), json!(2));
    writer.finish(Some(&json!({}).into()), None).unwrap();
    assert_eq!(count().await.unwrap(), json!(3));
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn retired_tool_can_recover_its_child_but_cannot_start_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let jobs = JobStore::open(profile.join("jobs.sqlite")).unwrap();
    let apps = AppStore::open(profile).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    let owner = crate::access::users::fixture_principal(profile, "owner");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps, accounts)
        .unwrap()
        .with_jobs(Some(jobs.clone()));
    let source = include_str!("../../../tests/fixtures/authored-workflow.ts");
    let first = deploy(&runtime, &owner, "notes", source).await;
    let mut context = ApplicationContext::new(
        &runtime,
        "notes".into(),
        first.digest.clone(),
        "start".into(),
        false,
        Arc::new(serde_json::from_value(runtime.manifest("notes").unwrap()).unwrap()),
        InvokeAs::User(owner.clone()),
    );
    let start = |key: &str| crate::runner::WorkflowAction::Start {
        workflow: "later".into(),
        input: json!({"text":"first"}),
        key: key.into(),
    };
    let closed =
        InvocationTransaction::begin(&runtime.apps, "notes", &first.digest, Mode::Active(None))
            .unwrap();
    closed.finish(None, None).unwrap();
    context.transaction = Some(OnceCell::new_with(Some(Arc::new(closed))));
    assert!(context.workflow_control(start("closed")).await.is_err());
    let missing_key = json!({"kind":"start","workflow":"later","input":{"text":"first"}});
    assert!(serde_json::from_value::<crate::runner::WorkflowAction>(missing_key).is_err());
    context.transaction_mode = Mode::Active(Some("parent".into()));
    context.transaction = Some(OnceCell::new());
    let child = context.workflow_control(start("same")).await.unwrap();
    drop(context.transaction.take());
    assert!(
        InvocationTransaction::receipt(&runtime.apps, "notes", &first.digest, "parent")
            .unwrap()
            .is_none()
    );
    context.transaction = Some(OnceCell::new());
    assert_eq!(
        context.workflow_control(start("same")).await.unwrap(),
        child
    );
    context
        .transaction
        .take()
        .unwrap()
        .into_inner()
        .unwrap()
        .finish(Some(&child.clone().into()), None)
        .unwrap();
    context.transaction_mode = Mode::Active(None);
    context.confirm().unwrap();
    deploy(
        &runtime,
        &owner,
        "notes",
        &source.replace("Workflow ledger", "Updated ledger"),
    )
    .await;
    assert_eq!(
        context.workflow_control(start("same")).await.unwrap(),
        child
    );
    assert!(context.workflow_control(start("fresh")).await.is_err());
    assert_eq!(jobs.list(Some("notes"), 10).unwrap().len(), 1);
}

#[test]
fn broker_owns_authorization_and_exposes_only_protocol_metadata() {
    use crate::access::auth_placement::{apply_auth, contains_secret};
    use reqwest::header::AUTHORIZATION;
    assert!(contains_secret(b"/bot123%3Afixture/get", b"123:fixture"));
    for scheme in [None, Some("Bot")] {
        let mut url = Url::parse("https://example.org/get").unwrap();
        let mut headers = HeaderMap::new();
        apply_auth(&mut url, &mut headers, scheme, None, None, b"fixture").unwrap();
        let header = &headers[AUTHORIZATION];
        assert_eq!(
            header.to_str().unwrap(),
            format!("{} fixture", scheme.unwrap_or("Bearer"))
        );
        assert!(header.is_sensitive());
    }
    let mut url = Url::parse("https://example.org/get?q=1").unwrap();
    let mut headers = HeaderMap::new();
    assert!(
        apply_auth(
            &mut url,
            &mut headers,
            Some("path:bot"),
            None,
            None,
            b"bad/../path"
        )
        .is_err()
    );
    apply_auth(
        &mut url,
        &mut headers,
        Some("path:bot"),
        None,
        None,
        b"123:fixture",
    )
    .unwrap();
    assert!(headers.is_empty());
    assert_eq!(url.as_str(), "https://example.org/bot123:fixture/get?q=1");
    for name in [
        "authorization",
        "cookie",
        "host",
        "x-forwarded-host",
        "proxy-authorization",
    ] {
        assert!(!provider_header(name));
    }
    assert!(provider_header("service-version"));
}

#[test]
fn explicit_provider_error_only_inherits_matching_retry_guidance() {
    for (prior, expected) in [(503, None), (429, Some(12))] {
        let earlier = InvocationError::ProviderStatus {
            status: prior,
            retry_after_seconds: Some(12),
        };
        let failure = invocation_failure(RunnerError::Provider(429), Some(earlier));
        assert!(matches!(failure, InvocationError::ProviderStatus {
            status: 429, retry_after_seconds
        } if retry_after_seconds == expected));
    }
}

#[test]
fn javascript_cannot_round_a_reviewed_recipient() {
    assert!(!exact_numbers(
        &json!({"targets":[{"id":9007199254740993_u64}]})
    ));
    assert!(!exact_numbers(&json!(-9007199254740992_i64)));
    assert!(exact_numbers(&json!([
        "9007199254740993",
        9007199254740991_i64,
        1.25
    ])));
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn event_tools_take_account_scope_through_enumeration_and_workflow_history() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let jobs = JobStore::open(profile.join("jobs.sqlite")).unwrap();
    let apps = AppStore::open(profile).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    accounts
        .unlock(crate::access::VaultKey::new(zeroize::Zeroizing::new(
            [2; 32],
        )))
        .unwrap();
    let owner = crate::access::users::fixture_principal(profile, "owner");
    apps.create("inbox").unwrap();
    accounts.register_app("inbox", &owner).unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone())
        .unwrap()
        .with_jobs(Some(jobs.clone()));
    let source = r#"
        import { defineApp, workflow } from "@runtap/sdk";
        const input = {type:"object"};
        const read = async ctx => ({ids:(await ctx.accounts("mail")).map(item=>item.id).sort()});
        const emit = async (ctx, data) => {await ctx.emit("listed", data); return data};
        export default defineApp({
            accounts: { mail: { origin:"https://mail.example.test", scope:"personal", many:true } },
            events: {listed:{payload:input}},
            workflows: {
              later: workflow({input}, async ({step}) =>
                step.runMutation("publish", "publish", await step.do("read", read))),
            },
            tools: {
              direct:{input, run:async ctx => emit(ctx,await read(ctx))},
              publish:{input, network:{}, run:emit},
            },
        });
    "#;
    deploy(&runtime, &owner, "inbox", source).await;
    let mail = Slot {
        name: "mail",
        oauth_origin: None,
        provider: "https://mail.example.test",
        many: true,
        scope: SlotScope::Personal,
    };
    let mut ids = ["Personal", "Work"].map(|label| {
        let saved = accounts
            .create_account(&owner, mail.provider, label, b"fixture")
            .unwrap();
        accounts
            .link("inbox", &owner, &mail, Some(&saved.id))
            .unwrap();
        saved.id
    });
    ids.sort();
    runtime
        .invoke("inbox", "direct", json!({}), InvokeAs::User(owner.clone()))
        .await
        .unwrap();
    let scheduler = Scheduler::spawn(jobs.clone(), runtime.clone()).unwrap();
    let run = runtime
        .begin_authored_run(
            &jobs,
            &owner,
            "inbox",
            false,
            crate::jobs::AuthoredStartInput {
                workflow: "later".into(),
                input: json!({}),
                key: None,
            },
        )
        .unwrap();
    let job = terminal(&jobs, &run.id).await;
    scheduler.stop().await;
    assert_eq!(job.summary.state, State::Completed);
    let next = |seq| {
        apps.next_event("inbox", None, "owner", seq)
            .unwrap()
            .unwrap()
    };
    let first = next(0);
    let later = next(first.seq);
    for event in [&first, &later] {
        assert_eq!(event.payload, json!({"ids":ids}));
    }
    assert_eq!([first.accounts.len(), later.accounts.len()], [1, 1]);
    assert_eq!(
        [first.accounts["inbox"].len(), later.accounts["inbox"].len()],
        [2, 2]
    );
    let subscriber = |label: &str, allowed: &[String]| {
        event_subscriber(
            &accounts,
            &owner,
            label,
            allowed,
            &[("inbox", "direct"), ("inbox", "publish")],
        )
    };
    let both = subscriber("Both", &ids);
    let limited = subscriber("Only one", &ids[..1]);
    for event in [first, later] {
        for (recipient, allowed) in [(&both, true), (&limited, false)] {
            let epoch = accounts
                .require_agent_app_event(recipient, "inbox", "listed")
                .unwrap();
            assert_eq!(
                accounts
                    .authorize_app_event_delivery(
                        recipient,
                        "inbox",
                        "listed",
                        epoch,
                        &event.accounts
                    )
                    .unwrap(),
                allowed
            );
        }
        assert!(
            event.accounts["inbox"]
                .iter()
                .all(|link| link.slot == "mail" && link.personal && ids.contains(&link.account))
        );
    }
}

fn event_subscriber(
    accounts: &Arc<Accounts>,
    owner: &Principal,
    label: &str,
    allowed: &[String],
    tools: &[(&str, &str)],
) -> AuthorizedAgent {
    use crate::access::{
        AgentPermissions, ConnectionAccount, ToolAccess, Transport,
        oauth::{ClientRegistration, OAuth},
    };
    let oauth = OAuth::new(accounts.clone());
    let client = oauth
        .register_client(
            owner,
            ClientRegistration {
                name: label.into(),
                redirect_uri: "http://127.0.0.1:49197/callback".into(),
                app_tools: vec![],
                tools: tools
                    .iter()
                    .map(|&(app, tool)| ToolAccess {
                        app: app.into(),
                        tool: tool.into(),
                    })
                    .collect(),
                permissions: AgentPermissions {
                    subscribe: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let receiver = "https://runtap.test/mcp";
    let grant = accounts
        .issue_oauth_fixture_grant(owner, &client, receiver)
        .unwrap();
    let account_list = allowed
        .iter()
        .map(|id| ConnectionAccount {
            account: id.clone(),
            app: "inbox".into(),
        })
        .collect::<Vec<_>>();
    accounts
        .replace_oauth_account_policy(owner, &client, &account_list)
        .unwrap();
    accounts
        .authenticate_agent(grant.access.token(), receiver, Transport::Http)
        .unwrap()
}

#[tokio::test]
#[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
async fn event_tools_take_upstream_accounts_through_handoffs_and_children() {
    use crate::jobs::{WorkflowOwner, WorkflowRequest, WorkflowStep};
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let jobs = JobStore::open(profile.join("jobs.sqlite")).unwrap();
    let apps = AppStore::open(profile).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    accounts
        .unlock(crate::access::VaultKey::new(zeroize::Zeroizing::new(
            [2; 32],
        )))
        .unwrap();
    let owner = crate::access::users::fixture_principal(profile, "owner");
    let editor = crate::access::users::fixture_principal(profile, "editor");
    apps.create("inbox").unwrap();
    apps.create("reports").unwrap();
    accounts.register_app("inbox", &owner).unwrap();
    accounts.register_app("reports", &editor).unwrap();
    accounts
        .set_role("inbox", &owner, &editor, Some(AppRole::User))
        .unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let open = || {
        AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone())
            .unwrap()
            .with_jobs(Some(jobs.clone()))
    };
    let runtime = open();
    let source = deploy(
        &runtime,
        &owner,
        "inbox",
        r#"
        import { defineApp } from "@runtap/sdk";
        export default defineApp({
            accounts: { mail: { origin:"https://mail.example.test", scope:"personal", many:true } },
            tools: { pass:{input:{type:"object"},readOnly:true,run:(_,input)=>input},read:{input:{type:"object"},readOnly:true,run:async ctx=>
              ({ids:(await ctx.accounts("mail")).map(item=>item.id).sort()})} }
        });
    "#,
    )
    .await;
    let target = deploy(&runtime, &editor, "reports", r#"
        import { defineApp, workflow } from "@runtap/sdk";
        const input = {type:"object"};
        export default defineApp({
            events: {listed:{payload:input,visibility:"app"}},
            workflows: { later:workflow({input},async({step},args)=>step.runMutation("send","publish",args)) },
            tools: {
              lookup:{input,readOnly:true,run:async({workflows},args)=>(await workflows.get(args)).output},
              later:{input,run:({workflows},args)=>workflows.start({workflow:"later",input:args,key:"send"})},
              publish:{input,network:{},run:async(ctx,data)=>{await ctx.emit("listed",data);return data}},
            }
        });
    "#).await;
    let mail = Slot {
        name: "mail",
        oauth_origin: None,
        provider: "https://mail.example.test",
        many: true,
        scope: SlotScope::Personal,
    };
    let ids = ["Personal", "Work"].map(|label| {
        let saved = accounts
            .create_account(&editor, mail.provider, label, b"fixture")
            .unwrap();
        accounts
            .link("inbox", &editor, &mail, Some(&saved.id))
            .unwrap();
        saved.id
    });
    let tools = [("inbox", "read"), ("reports", "publish")];
    let both = event_subscriber(&accounts, &editor, "Both", &ids, &tools);
    let work = event_subscriber(&accounts, &editor, "Work", &ids[1..], &tools);
    let home = event_subscriber(&accounts, &editor, "Personal", &ids[..1], &tools);
    let selected = ApprovalBindings::from([(
        mail.binding_key(&ids[1]),
        accounts
            .workflow_approval_key("inbox", AccountCaller::User(&editor), &mail, &ids[1])
            .unwrap(),
    )]);
    let mut child_id = Value::Null;
    let mut seq = 0;
    let mut delivery = Vec::new();
    for (selected, tool) in [
        (None, "publish"),
        (Some(selected.clone()), "later"),
        (Some(selected), "lookup"),
    ] {
        let now = now_millis();
        let step =
            |app: &str, version: &Version, tool: &str, effect, selected_accounts| WorkflowStep {
                target: Schedule {
                    app_id: app.into(),
                    version: version.digest.clone(),
                    tool: tool.into(),
                    effect,
                    input: json!({}),
                    due_at: now,
                },
                selected_accounts,
                approval_required: false,
                from_previous: Default::default(),
            };
        let report = |tool, effect| {
            step(
                "reports",
                &target,
                tool,
                effect,
                selected.as_ref().map(|_| ApprovalBindings::new()),
            )
        };
        let mut publish = report("publish", Effect::Local);
        publish.from_previous.insert("ids".into(), "/ids".into());
        let steps = match tool {
            "lookup" => {
                let mut pass = step("inbox", &source, "pass", Effect::External, selected.clone());
                pass.target.input = json!({"run":child_id});
                let mut lookup = report("lookup", Effect::Local);
                lookup.from_previous.insert("run".into(), "/run".into());
                vec![pass, lookup, publish]
            }
            _ => {
                let dest = if tool == "later" {
                    let mut start = report("later", Effect::External);
                    start.from_previous = publish.from_previous;
                    start
                } else {
                    publish
                };
                vec![
                    step("inbox", &source, "read", Effect::External, selected),
                    dest,
                ]
            }
        };
        let plan = jobs
            .create_workflow(
                WorkflowRequest::new(
                    "inbox".into(),
                    steps,
                    Some(WorkflowOwner {
                        subject: editor.subject().into(),
                        personal: true,
                    }),
                ),
                now,
            )
            .unwrap();
        if tool == "lookup" {
            for index in 0..2 {
                let claim = jobs.claim_due(now_millis()).unwrap().unwrap();
                assert_eq!(claim.job().summary.id, plan.steps[index].id);
                jobs.mark_dispatched(&claim, now_millis()).unwrap();
                assert!(claim.job().summary.dispatched_at.is_none());
                let prepared = runtime.prepare_job(claim.job()).unwrap();
                let reviewed = runtime
                    .review_invocation(prepared)
                    .await
                    .unwrap()
                    .without_approval()
                    .unwrap();
                let output = runtime.invoke_with_sources(reviewed).await.unwrap();
                if index == 0 {
                    assert!(output.sources.is_empty());
                    jobs.complete(&claim, &output.value, now_millis()).unwrap();
                } else {
                    assert_eq!(output.value, json!({"ids":[ids[1]]}));
                    assert_eq!(output.sources.len(), 1);
                    assert_eq!(output.sources["inbox"].len(), 1);
                    assert_eq!(output.sources["inbox"].first().unwrap().account, ids[1]);
                }
            }
        }
        let scheduler =
            Scheduler::spawn(JobStore::open(profile.join("jobs.sqlite")).unwrap(), open()).unwrap();
        let last = terminal(&jobs, &plan.steps.last().unwrap().id).await;
        assert_eq!(last.summary.state, State::Completed, "{:?}", last.failure);
        if tool == "later" {
            let child = last.result.unwrap();
            child_id = child["id"].clone();
            let id = child["id"].as_str().unwrap();
            let child = terminal(&jobs, id).await.summary;
            assert_eq!(
                child.state,
                State::Completed,
                "child step, error and elapsed ms: {:?}",
                {
                    let run = jobs.authored_run("reports", id, |_| true).unwrap();
                    (
                        run.step,
                        run.error,
                        child.finished_at.map(|at| at - child.created_at),
                    )
                }
            );
        }
        scheduler.stop().await;
        let event = apps
            .next_event("reports", None, "editor", seq)
            .unwrap()
            .unwrap();
        let mut used = if tool != "publish" {
            ids[1..].to_vec()
        } else {
            ids.to_vec()
        };
        used.sort();
        assert_eq!(event.payload, json!({"ids":used}));
        let visible = |agent: &AuthorizedAgent| {
            let epoch = accounts
                .require_agent_app_event(agent, "reports", "listed")
                .unwrap();
            let allowed = accounts
                .authorize_app_event_delivery(agent, "reports", "listed", epoch, &event.accounts)
                .unwrap();
            let publish = crate::access::ToolAccess {
                app: "reports".into(),
                tool: "publish".into(),
            };
            assert_eq!(
                accounts
                    .authorize_event_delivery(
                        agent,
                        &publish,
                        "listed",
                        epoch,
                        false,
                        &event.accounts
                    )
                    .unwrap(),
                allowed
            );
            allowed
        };
        let observed = || {
            [
                visible(&both),
                visible(&work),
                visible(&home),
                apps.next_event("reports", None, "owner", seq)
                    .unwrap()
                    .is_some(),
            ]
        };
        delivery.push(observed());
        if tool == "lookup" {
            accounts.set_role("inbox", &owner, &editor, None).unwrap();
            delivery.push(observed());
        }
        seq = event.seq;
    }
    assert_eq!(
        delivery,
        [
            [true, false, false, false],
            [true, true, false, false],
            [true, true, false, false],
            [false; 4]
        ]
    );
}

#[tokio::test]
#[ignore = "Requires approved runner assets and the local HTTPS provider fixture"]
async fn caught_provider_disconnect_does_not_confirm_a_workflow_write() {
    let dir = tempfile::tempdir().unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let (provider, http) = provider_fixture();
    let client = http.client();
    let apps = AppStore::open(dir.path()).unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    apps.create("notes").unwrap();
    accounts.register_app("notes", &owner).unwrap();
    let runtime = AppRuntime::with_client(Path::new(&assets), apps, accounts, http).unwrap();
    let source = r#"
        import { defineApp, NonRetryableError, workflow } from "@runtap/sdk";
        export default defineApp({
            publicOrigins: ["PROVIDER"],
            workflows: {
                publish: workflow({input:{type:"object"}}, async ({step}, {mode}) => {
                    const retries = { limit: mode === "interrupted" ? 0 : 2, delay: 1 };
                    await step.do("send", { retries }, async ({http, idempotencyKey}) => {
                        const post = path => http.fetch("PROVIDER/workflow-" + path, { method: "POST" });
                        if (mode === "lost") {
                            try {
                                await post("lost");
                            } catch {
                                await post("ack");
                            }
                        } else if (mode === "slow") {
                            void post("slow");
                            await http.fetch("PROVIDER/workflow-received");
                        } else if (mode === "ack") {
                            await Promise.all([post("ack"), post("ack")]);
                        } else if (mode === "decline" || mode === "plainDecline") {
                            await http.fetch("PROVIDER/workflow-ack", {
                                method: "POST",
                                headers: mode === "decline" ? { "Idempotency-Key": idempotencyKey } : {},
                            });
                            throw new NonRetryableError("declined");
                        } else if (mode.endsWith("BadInput")) {
                            const reply = await http.fetch("PROVIDER/changed-token", {
                                method: "POST",
                                headers: mode.startsWith("plain") ? {} : { "Idempotency-Key": idempotencyKey },
                            });
                            if (reply.status === 400) {
                                if (mode.includes("Retry")) throw new Error("declined");
                                throw new NonRetryableError("declined");
                            }
                        } else if (["skip", "body", "destination", "unkeyed", "wrongKey", "header", "GET", "HEAD"].includes(mode)) {
                            const sent = (await (await http.fetch("PROVIDER/requests")).json())["/workflow-refuse"];
                            const retry = sent.some(([key]) => key === idempotencyKey);
                            if (retry && mode === "skip") return "fallback";
                            if (retry && (mode === "GET" || mode === "HEAD")) {
                                await http.fetch("PROVIDER/leak", {
                                    method: mode, headers: { "Idempotency-Key": idempotencyKey },
                                });
                                if (mode === "HEAD") await http.fetch("PROVIDER/leak");
                                return "fallback";
                            }
                            const path = retry && mode === "destination" ? "ack" : "refuse";
                            const key = retry && mode === "wrongKey" ? "other" : idempotencyKey;
                            await http.fetch("PROVIDER/workflow-" + path, {
                                method: "POST",
                                headers: retry && mode === "unkeyed" ? {} : {
                                    "Idempotency-Key": key,
                                    "If-Match": retry && mode === "header" ? "changed" : "same",
                                },
                                body: retry && mode === "body" ? "different" : mode,
                            });
                        } else {
                            const keyed = path => http.fetch("PROVIDER/workflow-" + path, {
                                method: "POST",
                                headers: { "Idempotency-Key": idempotencyKey },
                                body: "payload-" + path,
                            });
                            if (mode === "interrupted") return keyed("lost");
                            try {
                                await keyed(mode === "split" ? "first" : mode);
                            } catch {
                                if (mode === "refuse") {
                                    await http.fetch("PROVIDER/leak", {
                                        headers: { "Idempotency-Key": idempotencyKey },
                                    }).catch(() => null);
                                    await http.fetch("PROVIDER/leak", {
                                        method: "OPTIONS", headers: { "Idempotency-Key": idempotencyKey },
                                    }).then(() => http.fetch("PROVIDER/leak")).catch(() => null);
                                    throw new NonRetryableError("stop");
                                }
                                if (mode === "split") await keyed("second").catch(() => "fallback");
                                return "fallback";
                            }
                        }
                        return mode;
                    });
                    return step.do("after", async () => ({mode}));
                }),
            },
            tools: {noop: {input: {type:"object"}, run: () => ({})}},
        });
    "#.replace("PROVIDER", &provider);
    deploy(&runtime, &owner, "notes", &source).await;
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let scheduler = Scheduler::spawn(store.clone(), runtime.clone()).unwrap();
    let start = |mode: &str| {
        runtime
            .begin_authored_run(
                &store,
                &owner,
                "notes",
                false,
                crate::jobs::AuthoredStartInput {
                    workflow: "publish".into(),
                    input: json!({"mode":mode}),
                    key: None,
                },
            )
            .unwrap()
    };
    let mut outcomes = Vec::new();
    let db = rusqlite::Connection::open(dir.path().join("jobs.sqlite")).unwrap();
    let changed = [
        "skip",
        "body",
        "destination",
        "unkeyed",
        "wrongKey",
        "header",
        "GET",
        "HEAD",
    ];
    for mode in ["ack", "lost", "slow", "retry", "exhaust", "refuse", "split"]
        .into_iter()
        .chain(changed)
    {
        let run = start(mode);
        let job = terminal(&store, &run.id).await;
        let view = store.authored_run("notes", &run.id, |_| true).unwrap();
        if changed.contains(&mode) {
            assert_eq!(job.summary.state, State::Uncertain, "{mode}");
            assert_eq!(view.step.as_deref(), Some("send"));
            assert!(view.output.is_none());
            let (attempts, checkpoints): (i64, i64) = db.query_row(
                "SELECT attempts,(SELECT count(*) FROM authored_workflow_checkpoints WHERE job=?1)
                 FROM authored_workflow_runs WHERE job=?1",
                [&run.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert!(attempts > 0, "{mode}");
            assert_eq!(checkpoints, 0, "{mode}");
        } else {
            outcomes.push((job.summary.state, view.step, view.output));
        }
    }
    let requests = async || {
        let reply = client
            .get(format!("{provider}/requests"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&reply).unwrap()
    };
    for mode in ["decline", "plainDecline", "laterRefusal"] {
        let run = start(mode);
        assert_eq!(
            terminal(&store, &run.id).await.summary.state,
            State::Uncertain,
            "{mode}"
        );
    }
    let receipts = requests().await;
    let refused = receipts["/workflow-laterRefusal"].as_array().unwrap();
    assert!(refused.len() >= 2 && refused.iter().all(|write| *write == refused[0]));
    for mode in [
        "keyedBadInput",
        "plainBadInput",
        "keyedRetryBadInput",
        "plainRetryBadInput",
    ] {
        let before = requests().await["unreviewed_endpoint"]
            .as_u64()
            .unwrap_or_default();
        let run = start(mode);
        assert_eq!(
            terminal(&store, &run.id).await.summary.state,
            State::Failed,
            "{mode}"
        );
        assert_eq!(
            requests().await["unreviewed_endpoint"],
            before + 1,
            "{mode}"
        );
    }
    db.execute_batch(
        "CREATE TRIGGER withhold_result BEFORE UPDATE OF state ON scheduled_jobs
         WHEN OLD.state='dispatched' BEGIN SELECT RAISE(ABORT,'storage unavailable'); END;",
    )
    .unwrap();
    let interrupted = start("interrupted");
    let counts = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let counts = requests().await;
            if counts["/workflow-lost"] == 2 {
                break counts;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("provider received the interrupted send");
    scheduler.stop().await;
    db.execute_batch("DROP TRIGGER withhold_result").unwrap();
    let recovered = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    assert_eq!(recovered.recover(now_millis()).unwrap().uncertain, 1);
    assert_eq!(
        recovered.get(&interrupted.id).unwrap().summary.state,
        State::Uncertain
    );
    assert!(recovered.claim_due(now_millis()).unwrap().is_none());
    client
        .get(format!("{provider}/release"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(counts["redirect_followed"], 0);
    assert_eq!(counts["/workflow-ack"], 5);
    assert_eq!(counts["unreviewed_endpoint"], 4);
    assert_eq!(counts["/workflow-lost"], 2);
    assert_eq!(counts["/workflow-slow"], 1);
    let refused = counts["/workflow-refuse"].as_array().unwrap();
    assert_eq!(refused.len(), 1 + changed.len());
    for (write, mode) in refused
        .iter()
        .zip(std::iter::once("payload-refuse").chain(changed))
    {
        assert!(write[0].as_str().unwrap().starts_with("workflow-"));
        assert_eq!(write[1], mode);
    }
    for (mode, expected) in [("retry", 2), ("exhaust", 3), ("first", 1), ("second", 1)] {
        let writes = counts[format!("/workflow-{mode}")].as_array().unwrap();
        assert_eq!(writes.len(), expected, "{mode} {outcomes:?}");
        assert!(writes[0][0].as_str().unwrap().starts_with("workflow-"));
        assert_eq!(writes[0][1], format!("payload-{mode}"));
        assert!(writes.iter().all(|write| *write == writes[0]));
    }
    assert_eq!(
        outcomes,
        [
            (
                State::Completed,
                Some("after".into()),
                Some(json!({"mode":"ack"}))
            ),
            (State::Uncertain, Some("send".into()), None),
            (State::Uncertain, Some("send".into()), None),
            (
                State::Completed,
                Some("after".into()),
                Some(json!({"mode":"retry"}))
            ),
            (State::Uncertain, Some("send".into()), None),
            (State::Uncertain, Some("send".into()), None),
            (State::Uncertain, Some("send".into()), None)
        ]
    );
}
