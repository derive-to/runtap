use std::collections::BTreeMap;

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::{
    access::Principal,
    apps::{
        Build, ReviewedUpdate, SourceFile,
        runtime::{InvocationError, OfflineApp},
        web::{NewApp, publish_app},
    },
    runner::RunnerError,
    service::{
        HostState,
        api::{ApiError, Reply, blocking},
    },
};

pub(super) struct Prepared {
    pub(super) review: Value,
    build: Build,
    files: Vec<SourceFile>,
    update: Option<ReviewedUpdate>,
}

pub(super) fn guide() -> Value {
    json!({
        "files":{
            "app.ts":include_str!("../../../catalog/ledger/app.ts").replace("name: \"Ledger\"", "name: \"Updates\""),
            "page.html":include_str!("../../bin/runtap/starter/page.html"),
        },
        "instructions":"Send complete UTF-8 files including app.ts. Use the page bridge, never credentials. Keep schedules in a personal workflow unless explicitly shared. Don’t hard-code timing in the page. Use migrations for schema, tools to save readings. Append migrations without changing applied ones. For updates read source and use its revision as base. Check compiles without publishing. Pass tests:[{tool,input}] for up to 8 calls on fresh disposable SQL (8 migrations, 15 seconds, 64 KiB of results). No real data, network, accounts, events or approvals.",
    })
}

fn source(files: &BTreeMap<String, String>) -> Reply<Vec<SourceFile>> {
    if !files.contains_key("app.ts") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Include app.ts in the complete source snapshot.",
        ));
    }
    if files.len() > 64
        || files
            .iter()
            .map(|(name, text)| name.len() + text.len())
            .sum::<usize>()
            > 256 * 1024
    {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Use at most 64 text files and 256 KiB for an agent proposal. Deploy larger projects with the CLI.",
        ));
    }
    Ok(files
        .iter()
        .map(|(path, text)| SourceFile {
            path: path.clone(),
            bytes: text.as_bytes().to_vec(),
        })
        .collect())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TestCall {
    tool: String,
    input: Value,
}

fn validate_build(build: &Build) -> Reply<()> {
    if build.artifact.len() > 512 * 1024 {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The compiled app is too large for an agent proposal. Deploy it with the CLI.",
        ));
    }
    build.validated_manifest()?;
    Ok(())
}

fn test_error(err: InvocationError) -> String {
    match err {
        InvocationError::Runner(RunnerError::Invalid(_))
        | InvocationError::Input
        | InvocationError::ApprovalRequired
        | InvocationError::ApprovalDenied => err.to_string(),
        InvocationError::Runner(RunnerError::InvocationFailed | RunnerError::CapabilityRefused) => {
            "Tool failed. Offline tests allow only local SQL and no external side effects."
                .to_owned()
        }
        _ => ApiError::from(err).1.to_owned(),
    }
}

pub(super) async fn check(
    state: &HostState,
    files: BTreeMap<String, String>,
    tests: Vec<TestCall>,
) -> Reply<Value> {
    if tests.iter().any(|call| call.tool.len() > 256) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use a declared tool name of at most 256 bytes.",
        ));
    }
    if tests.len() > 8 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Run up to 8 offline tests per check.",
        ));
    }
    let files = source(&files)?;
    let runtime = state.runtime()?;
    let build = match runtime.build_new_source(&files).await {
        Ok(build) => build,
        Err(InvocationError::Runner(
            err @ (RunnerError::BuildFailed(_) | RunnerError::Invalid(_)),
        )) => return Ok(json!({"valid":false,"error":err.to_string()})),
        Err(e) => return Err(e.into()),
    };
    validate_build(&build)?;
    if tests.is_empty() {
        return Ok(json!({"valid":true,"manifest":build.manifest}));
    }
    if build.manifest["migrations"]
        .as_array()
        .is_some_and(|m| m.len() > 8)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Offline tests support up to 8 migrations. Omit tests to compile only.",
        ));
    }
    let manifest = build.manifest.clone();
    let runner = runtime.isolated_runner();
    let run = async {
        let Ok(app) = blocking(move || Ok(OfflineApp::new(runner, build, &files)?)).await else {
            return json!({"valid":false,"error":"Could not initialize the test database. Check your migrations."});
        };
        let mut results = Vec::new();
        for TestCall { tool, input } in tests {
            let output = match app.call(&tool, input).await {
                Ok(value) => value,
                Err(err) => {
                    let message = test_error(err);
                    let failure =
                        json!({"valid":false,"tool":tool,"error":message,"results":results});
                    if failure.to_string().len() > 64 * 1024 {
                        return json!({"valid":false,"tool":tool,"error":"Test failed. Reduce output below 64 KiB for details."});
                    }
                    return failure;
                }
            };
            let result = json!({"tool":tool,"output":output});
            results.push(result);
            if serde_json::to_vec(&results).map_or(true, |bytes| bytes.len() > 64 * 1024) {
                return json!({"valid":false,"error":"Reduce test output to 64 KiB."});
            }
        }
        json!({"valid":true,"manifest":manifest,"results":results})
    };
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(15), run)
            .await
            .unwrap_or_else(
                |_| json!({"valid":false,"error":"Offline tests exceeded 15 seconds."}),
            ),
    )
}

pub(super) async fn preview(
    state: &HostState,
    actor: &Principal,
    app: &str,
    files: BTreeMap<String, String>,
    base: Option<String>,
) -> Reply<Prepared> {
    if !crate::apps::valid_app_id(app) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Choose a valid app ID."));
    }
    if base.is_some() && !state.accounts.can_edit(app, actor)? {
        return Err(ApiError::not_found());
    }
    if base.is_none() && state.accounts.app_exists(app)? {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Choose a new app ID or request source access and supply its current revision as base.",
        ));
    }
    let source = source(&files)?;
    let build = state.runtime()?.build_new_source(&source).await?;
    validate_build(&build)?;
    let (state, actor, app) = (state.clone(), actor.clone(), app.to_owned());
    blocking(move || {
        let update = if let Some(revision) = base.as_deref() {
            let update =
                state
                    .apps
                    .preview_update(&app, revision, &build, &files, state.jobs()?)?;
            if !state.accounts.can_edit(&app, &actor)? {
                return Err(ApiError::not_found());
            }
            Some(update)
        } else {
            None
        };
        let mut review = match &update {
            Some(data) => json!(data),
            None => json!({"activation":build.initial_review()?}),
        };
        review["base"] = json!(base);
        review["files"] = json!(files);
        review["manifest"] = build.manifest.clone();
        Ok(Prepared {
            review,
            build,
            files: source,
            update,
        })
    })
    .await
}

impl Prepared {
    pub(super) async fn apply(
        self,
        state: &HostState,
        actor: &Principal,
        app: &str,
    ) -> Reply<String> {
        let Self {
            files,
            build,
            update,
            ..
        } = self;
        let Some(update) = update else {
            let published =
                publish_app(state, actor, app, NewApp::Source(files, build, None)).await?;
            return published
                .active
                .map(|v| v.digest)
                .ok_or_else(ApiError::internal);
        };
        let change = state.lock_app_lifecycle(app).await;
        let (state, actor, app) = (state.clone(), actor.clone(), app.to_owned());
        blocking(move || {
            let _change = change;
            if !state.accounts.can_edit(&app, &actor)? {
                return Err(ApiError::not_found());
            }
            let (version, changed) = update.apply(
                &state.apps,
                &app,
                build,
                &files,
                state.jobs()?,
                (&state.accounts, &actor),
            )?;
            if changed {
                tokio::spawn(crate::jobs::managed_hooks::web::after_activation(
                    state, actor, app,
                ));
            }
            Ok(version.digest)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{
            Accounts, AppRole,
            users::{Users, fixture_principal},
        },
        apps::runtime::InvokeAs,
        jobs::{Effect, JobStore, Schedule},
        net::PublicHttp,
        service::{Profile, hosted_test_state},
    };
    use std::{path::Path, sync::Arc};

    #[tokio::test]
    #[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
    async fn review_pins_source_authority_and_jobs_until_atomic_activation() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let owner = fixture_principal(profile.dir(), "owner");
        let editor = fixture_principal(profile.dir(), "editor");
        let jobs = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
        let assets = std::env::var("RUNTAP_TEST_ASSETS").unwrap();
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            Some(Path::new(&assets)),
            "https://runtap.test",
        );
        Arc::get_mut(&mut host).unwrap().jobs = Some(jobs.clone());
        let app = "tracker";
        let mut files: BTreeMap<String, String> =
            serde_json::from_value(guide()["files"].take()).unwrap();
        let record = || TestCall {
            tool: "record".into(),
            input: json!({"message":"offline"}),
        };
        let list = || TestCall {
            tool: "list".into(),
            input: json!({}),
        };
        assert!(
            check(&host, files.clone(), (0..9).map(|_| list()).collect())
                .await
                .is_err()
        );
        let result = check(&host, files.clone(), vec![record(), list()])
            .await
            .ok()
            .unwrap();
        assert_eq!(
            result["results"][1]["output"]["notes"],
            json!([{"id":1,"message":"offline"}]),
            "{result}"
        );
        let mut update = files.clone();
        let code = update.get_mut("app.ts").unwrap();
        *code = code.replace(
            "return { saved, id: result.lastInsertRowId };",
            r#"return await ctx.sql.execute("UPDATE notes SET message=message");"#,
        );
        let changed = check(&host, update, vec![record()]).await.ok().unwrap();
        assert_eq!(changed["results"][0]["output"], json!({"changes":1}));
        let mut guarded = files.clone();
        let code = guarded.get_mut("app.ts").unwrap();
        *code = code.replace("record: {", "record: { approval:true,");
        let denied = check(&host, guarded, vec![list(), record()])
            .await
            .ok()
            .unwrap();
        assert_eq!(denied["results"][0]["output"]["notes"], json!([]));
        assert_eq!(denied["valid"], false);
        assert_eq!(
            denied["error"],
            InvocationError::ApprovalRequired.to_string()
        );
        assert_eq!(result["valid"], true);
        assert_eq!(result["manifest"]["tools"].as_array().unwrap().len(), 2);
        let create = preview(&host, &owner, app, files.clone(), None)
            .await
            .ok()
            .unwrap();
        assert!(!accounts.app_exists(app).unwrap());
        let digest = create.review["activation"]["version"]["digest"].clone();
        assert_eq!(
            create.review["activation"]["migrations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            create.review["activation"]["migrations"],
            result["manifest"]["migrations"]
        );
        assert!(
            create.review["activation"]["changes"]
                .as_array()
                .is_some_and(|c| !c.is_empty())
        );
        let version = create.apply(&host, &owner, app).await.ok().unwrap();
        assert_eq!(digest, version);
        let initial = host.apps.get(app).unwrap();
        let mut staged = files.clone();
        staged.insert("old.md".into(), "not deployed".into());
        staged.remove("page.html");
        let revision = host
            .apps
            .save_source(app, &source(&staged).ok().unwrap())
            .unwrap();
        let mut code_only = files.clone();
        code_only.remove("page.html");
        let removed = preview(&host, &owner, app, code_only, Some(revision.clone()))
            .await
            .ok()
            .unwrap();
        assert_eq!(removed.review["removed"], json!(["old.md", "page.html"]));
        let restore = preview(&host, &owner, app, files.clone(), Some(revision))
            .await
            .ok()
            .unwrap();
        assert_eq!(restore.review["removed"], json!(["old.md"]));
        assert_eq!(
            restore.apply(&host, &owner, app).await.ok().unwrap(),
            version
        );
        assert_eq!(host.apps.get(app).unwrap(), initial);
        let runtime = host.runtime().ok().unwrap();
        runtime
            .invoke(
                app,
                "record",
                json!({"message":"first"}),
                InvokeAs::User(owner.clone()),
            )
            .await
            .unwrap();
        files.get_mut("app.ts").unwrap().push('\n');
        files
            .get_mut("page.html")
            .unwrap()
            .push_str("<!-- revised -->");
        let review = || {
            preview(
                &host,
                &editor,
                app,
                files.clone(),
                initial.source_revision.clone(),
            )
        };
        assert!(review().await.is_err());
        let role = |r| accounts.set_role(app, &owner, &editor, r).unwrap();
        role(Some(AppRole::Editor));
        let proposal = review().await.ok().unwrap();
        role(Some(AppRole::User));
        assert!(proposal.apply(&host, &editor, app).await.is_err());
        role(Some(AppRole::Editor));
        let proposal = review().await.ok().unwrap();
        jobs.schedule(
            Schedule {
                app_id: app.into(),
                tool: "list".into(),
                version,
                input: json!({}),
                effect: Effect::Local,
                due_at: 1000,
            },
            1,
        )
        .unwrap();
        assert!(matches!(
            proposal.apply(&host, &editor, app).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(host.apps.get(app).unwrap(), initial);
        assert_eq!(host.apps.versions(app).unwrap().len(), 1);
        let approved = review().await.ok().unwrap();
        assert_eq!(
            approved.review["activation"]["affected"]["jobs"]["count"],
            1
        );
        let competing = review().await.ok().unwrap();
        assert_eq!(host.apps.get(app).unwrap(), initial);
        let activated = approved.apply(&host, &editor, app).await.ok().unwrap();
        assert!(matches!(
            competing.apply(&host, &editor, app).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(
            host.apps.get(app).unwrap().active.unwrap().digest,
            activated
        );
        let notes = runtime
            .invoke(app, "list", json!({}), InvokeAs::User(owner))
            .await
            .unwrap();
        assert_eq!(notes["notes"][0]["message"], "first");
        assert_eq!(notes["notes"].as_array().unwrap().len(), 1);
    }
}
