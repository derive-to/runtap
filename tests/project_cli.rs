use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    os::unix::fs::symlink,
    path::Path,
    process::{Child, Command, Output, Stdio},
};

use serde_json::{Value, json};

const RUNTAP: &str = env!("CARGO_BIN_EXE_runtap");

fn run(directory: &Path, profile: &Path, args: &[&str]) -> Output {
    Command::new(RUNTAP)
        .current_dir(directory)
        .arg("--profile")
        .arg(profile)
        .args(args)
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output, message: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(message), "{error}");
}

fn git(directory: &Path, args: &[&str]) -> String {
    success(
        Command::new("git")
            .current_dir(directory)
            .args(args)
            .output()
            .unwrap(),
    )
}

fn commit(directory: &Path, message: &str) {
    git(directory, &["add", "."]);
    git(
        directory,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            message,
        ],
    );
}

#[test]
fn dashboard_starter_and_guides_are_available_offline() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("no-profile");
    success(run(root.path(), &profile, &["init", "updates", "--page"]));
    let project = root.path().join("updates");
    assert!(project.join("page.html").is_file());
    assert!(project.join("app.ts").is_file());
    let guide = success(run(root.path(), &profile, &["guide"]));
    assert!(guide.contains("runtap app workflow"));
    assert!(guide.contains("runtap init my-app --page"));
    assert!(!profile.exists());
}

#[test]
fn init_is_offline_and_existing_files_are_preserved() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("no-profile");
    let help = success(run(root.path(), &profile, &["init", "my-app"]));
    assert!(help.contains("cd my-app"));
    assert!(help.contains("runtap check greet --input"));
    assert!(help.contains("Ada"));
    let project = root.path().join("my-app");
    assert!(project.join(".git").is_dir());
    assert_eq!(
        git(&project, &["config", "--local", "runtap.app"]).trim(),
        "my-app"
    );
    assert_eq!(
        git(&project, &["check-ignore", ".env", ".env.local"]),
        ".env\n.env.local\n"
    );
    let source = fs::read(project.join("app.ts")).unwrap();
    assert!(String::from_utf8_lossy(&source).contains("greet"));
    assert!(project.join("node_modules/@runtap/sdk/index.ts").is_file());
    assert!(project.join("tsconfig.json").is_file());
    assert!(
        git(
            &project,
            &["check-ignore", "node_modules/@runtap/sdk/index.ts"]
        )
        .contains("index.ts")
    );
    assert!(!profile.exists());

    failure(
        run(root.path(), &profile, &["init", "my-app"]),
        "already exists",
    );
    assert_eq!(fs::read(project.join("app.ts")).unwrap(), source);
    failure(
        run(root.path(), &profile, &["init", "../neighbour"]),
        "Use an app ID",
    );
    assert!(!profile.exists());
}

#[test]
fn sdk_restores_a_clone_without_overwriting_files_or_following_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("no-profile");
    success(run(root.path(), &profile, &["init", "my-app"]));
    let project = root.path().join("my-app");
    commit(&project, "Initial app");
    git(root.path(), &["clone", "--quiet", "my-app", "clone"]);
    let clone = root.path().join("clone");
    let modules = clone.join("node_modules");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &modules).unwrap();
    failure(
        run(&clone, &profile, &["sdk"]),
        "without following symlinks",
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(modules).unwrap();

    let sdk = clone.join("node_modules/@runtap/sdk");
    assert!(!sdk.exists());
    success(run(&clone, &profile, &["sdk"]));
    let source = fs::read(project.join("node_modules/@runtap/sdk/index.ts")).unwrap();
    assert_eq!(fs::read(sdk.join("index.ts")).unwrap(), source);
    success(run(&clone, &profile, &["sdk"]));
    assert!(git(&clone, &["status", "--porcelain"]).is_empty());

    fs::write(sdk.join("index.ts"), "keep local types").unwrap();
    failure(
        run(&clone, &profile, &["sdk"]),
        "Kept the existing SDK file",
    );
    assert_eq!(
        fs::read_to_string(sdk.join("index.ts")).unwrap(),
        "keep local types"
    );
    fs::remove_file(sdk.join("index.ts")).unwrap();
    fs::write(outside.join("types.ts"), "outside types").unwrap();
    symlink(outside.join("types.ts"), sdk.join("index.ts")).unwrap();
    failure(
        run(&clone, &profile, &["sdk"]),
        "Cannot read source index.ts",
    );
    assert_eq!(
        fs::read_to_string(outside.join("types.ts")).unwrap(),
        "outside types"
    );
    assert!(!profile.exists());
}

#[test]
fn check_rejects_symlinked_paths_and_oversized_source_before_running() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("no-profile");
    success(run(root.path(), &profile, &["init", "my-app"]));
    let project = root.path().join("my-app");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(
        outside.join("module.ts"),
        "export const message = 'outside';",
    )
    .unwrap();

    let leaf = project.join("link.ts");
    symlink(outside.join("module.ts"), &leaf).unwrap();
    failure(
        run(&project, &profile, &["check"]),
        "Cannot read source link.ts",
    );
    fs::remove_file(leaf).unwrap();

    let nested = project.join("src");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("module.ts"), "export const message = 'inside';").unwrap();
    git(&project, &["add", "src/module.ts"]);
    fs::remove_file(nested.join("module.ts")).unwrap();
    fs::remove_dir(&nested).unwrap();
    symlink(&outside, &nested).unwrap();
    fs::create_dir_all(project.join(".git/info")).unwrap();
    fs::write(project.join(".git/info/exclude"), "/src\n").unwrap();
    failure(
        run(&project, &profile, &["check"]),
        "Cannot read source src/module.ts",
    );
    fs::remove_file(nested).unwrap();

    File::create(project.join("large.ts"))
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    failure(
        run(&project, &profile, &["check"]),
        "exceeds the source upload limit",
    );
    assert!(!profile.exists());
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "Requires pinned runner assets in RUNTAP_RUNNER_ASSETS"]
fn check_then_deploy_then_call_from_a_clean_checkout() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("local");
    let offline = root.path().join("no-profile");
    success(run(root.path(), &offline, &["init", "my-app"]));
    let project = root.path().join("my-app");

    assert!(success(run(&project, &offline, &["check"])).contains("greet"));
    assert!(!offline.exists());
    failure(
        run(&project, &offline, &["app", "snapshot-git", "."]),
        "No commit to deploy",
    );
    commit(&project, "Initial app");

    let mut daemon = Daemon(
        Command::new(RUNTAP)
            .env("HOME", root.path())
            .env_remove("RUNTAP_VAULT_KEY_FILE")
            .arg("--profile")
            .arg(&profile)
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(daemon.0.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).unwrap();
    assert!(ready.starts_with("Ready http://127.0.0.1:"));
    failure(
        run(&project, &profile, &["deploy"]),
        "runtap deploy --new my-app",
    );
    success(run(&project, &profile, &["app", "create", "my-app"]));
    let first: Value =
        serde_json::from_str(&success(run(&project, &profile, &["deploy"]))).unwrap();
    assert!(first["git_commit"].is_string());
    let call = |dir: &Path| {
        let reply = success(run(
            dir,
            &profile,
            &[
                "app",
                "call",
                "my-app",
                "greet",
                "--input",
                r#"{"name":"Ada"}"#,
            ],
        ));
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    assert_eq!(call(&project), json!({"greeting":"Hello, Ada!"}));

    let new_app: Value = serde_json::from_str(&success(run(
        &project,
        &profile,
        &["deploy", "--new", "preview"],
    )))
    .unwrap();
    assert_eq!(new_app["git_commit"], first["git_commit"]);
    let exported: Value = serde_json::from_str(&success(run(
        &project,
        &profile,
        &["app", "export", "preview"],
    )))
    .unwrap();
    assert_eq!(exported["git_commit"], first["git_commit"]);
    let source = fs::read_to_string(project.join("app.ts")).unwrap();
    fs::write(project.join("app.ts"), "export default ;").unwrap();
    failure(run(&project, &offline, &["check"]), "app.ts:1:");
    fs::write(
        project.join("greeting.ts"),
        "export const prefix = 'Welcome';\n",
    )
    .unwrap();
    fs::write(
        project.join("app.ts"),
        format!(
            "import {{ prefix }} from './greeting.ts';\n{}",
            source.replace("Hello,", "${prefix},")
        ),
    )
    .unwrap();
    assert!(success(run(&project, &offline, &["check"])).contains("greet"));
    failure(
        run(&project, &profile, &["deploy"]),
        "Commit or remove checkout changes",
    );
    assert_eq!(call(&project), json!({"greeting":"Hello, Ada!"}));

    commit(&project, "Change greeting");
    failure(
        run(&project, &profile, &["deploy", "--new"]),
        "already exists",
    );
    assert_eq!(call(&project), json!({"greeting":"Hello, Ada!"}));
    let renamed = root.path().join("renamed-checkout");
    fs::rename(&project, &renamed).unwrap();
    let output = run(&renamed, &profile, &["deploy"]);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Deploying my-app to http://127.0.0.1:")
    );
    success(output);
    assert_eq!(call(&renamed), json!({"greeting":"Welcome, Ada!"}));
    success(run(&renamed, &profile, &["deploy", "my-app"]));

    git(root.path(), &["clone", "-q", "renamed-checkout", "my-app"]);
    failure(run(&project, &profile, &["deploy"]), "Choose the target");
    success(run(&project, &profile, &["deploy", "my-app"]));
    let nested = renamed.join("nested");
    fs::create_dir(&nested).unwrap();
    failure(run(&nested, &profile, &["deploy"]), "Choose the target");
    assert_eq!(call(&renamed), json!({"greeting":"Welcome, Ada!"}));

    fs::write(
        renamed.join("app.ts"),
        source.replace(
            "tools: {",
            r#"migrations: ["CREATE TABLE broken("], tools: {"#,
        ),
    )
    .unwrap();
    commit(&renamed, "Invalid migration");
    let failed = run(&renamed, &profile, &["deploy", "--new", "broken"]);
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(error.contains("A database migration failed"));
    assert!(!error.contains("CREATE TABLE"));
    failure(failed, "Run runtap check");
    let list: Value =
        serde_json::from_str(&success(run(&renamed, &profile, &["app", "list"]))).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(
        !list
            .as_array()
            .unwrap()
            .iter()
            .any(|app| app["id"] == "broken")
    );
    assert!(!offline.exists());
}

#[test]
#[ignore = "Requires pinned runner assets in RUNTAP_RUNNER_ASSETS"]
fn offline_checks_run_migrations_and_tools_without_accounts_or_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("no-profile");
    success(run(root.path(), &profile, &["init", "updates", "--page"]));
    let project = root.path().join("updates");
    let check = |args: &[&str]| run(&project, &profile, args);
    failure(
        check(&["check", "record", "--input", "bad"]),
        "Pass valid JSON",
    );
    let output = success(check(&[
        "check",
        "record",
        "--input",
        r#"{"message":"test only"}"#,
    ]));
    assert_eq!(
        serde_json::from_str::<Value>(&output).unwrap()["saved"],
        "test only"
    );
    let empty = success(check(&["check", "list"]));
    assert_eq!(
        serde_json::from_str::<Value>(&empty).unwrap(),
        json!({"notes":[]})
    );
    failure(
        check(&["check", "record", "--input", "{}"]),
        "does not match the tool schema",
    );

    let source = project.join("app.ts");
    fs::write(
        &source,
        r#"
      import { defineApp } from "@runtap/sdk"
      const input = {type:"object"}
      export default defineApp({
        accounts:{repo:{scope:"personal",origin:"https://api.github.com"}},
        publicOrigins:["https://example.com"],
        tools:{
          send:{input, approval:async () => "user-approval", run:() => true},
          fetch:{input, run:ctx => ctx.http.fetch("https://example.com/")},
          private:{input, run:ctx => ctx.account("repo").fetch("https://api.github.com/user")}
        }
      })
    "#,
    )
    .unwrap();
    let summary = success(check(&["check"]));
    assert!(summary.contains("send (input-based approval)"));
    assert!(summary.contains("Personal account repo on https://api.github.com"));
    assert!(summary.contains("Public access to https://example.com"));
    failure(check(&["check", "send"]), "requires approval");
    for tool in ["fetch", "private"] {
        failure(
            check(&["check", tool]),
            "Offline tests allow only local SQL",
        );
    }
    fs::write(
        source,
        r#"
      import { defineApp } from "@runtap/sdk"
      export default defineApp({
        migrations:["CREATE TABLE broken("],
        tools:{lookup:{input:{type:"object"},run:()=>42}}
      })
    "#,
    )
    .unwrap();
    let failed = check(&["check"]);
    assert!(String::from_utf8_lossy(&failed.stderr).contains("migration 1 failed"));
    failure(failed, "Check your migrations");
    assert!(!profile.exists());
}
