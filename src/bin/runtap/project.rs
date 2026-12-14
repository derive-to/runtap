use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

use runtap::{
    apps::{
        GIT_UPLOAD_LIMIT, MAX_SOURCE_FILES, SourceFile, count_git_upload,
        runtime::{InvocationError, OfflineApp},
        sorted_snapshot, valid_app_id,
    },
    runner::{AccountScope, Runner, RunnerError, SDK_SOURCES},
    service::Result,
};
use rustix::{
    fs::{AtFlags, Mode, OFlags, linkat, mkdirat, openat, unlinkat},
    io::Errno,
};

use super::{
    client::AppCommand,
    git::{git, git_text},
};

const STARTER: &str = r#"import { defineApp, type Input } from "@runtap/sdk";

const input = {
  type: "object",
  properties: { name: { type: "string", minLength: 1 } },
  required: ["name"],
  additionalProperties: false,
} as const;

export default defineApp({
  tools: {
    greet: {
      description: "Greet someone by name.",
      readOnly: true,
      input,
      run(_ctx, { name }: Input<typeof input>) {
        return { greeting: `Hello, ${name}!` };
      },
    },
  },
});
"#;

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "Bundler",
    "strict": true,
    "noEmit": true,
    "allowImportingTsExtensions": true,
    "types": []
  }
}
"#;

pub(super) fn init(id: &str, page: bool) -> Result<()> {
    validate_id(id)?;
    let parent = env::current_dir()?;
    let destination = parent.join(id);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(format!("{id} already exists. Choose a new directory name.").into());
    }
    let stage = tempfile::Builder::new()
        .prefix(".runtap-init-")
        .tempdir_in(&parent)?;
    let dir = stage.path();
    git(dir, &["init", "--quiet", "--template="], 4096)?;
    git(dir, &["config", "--local", "runtap.app", id], 4096)?;
    install_sdk(&File::open(dir)?)?;
    fs::write(dir.join(".gitignore"), "/node_modules/\n.env\n.env.*\n")?;
    let (source, example) = if page {
        fs::write(dir.join("page.html"), include_str!("starter/page.html"))?;
        (
            include_str!("../../../catalog/ledger/app.ts")
                .replace("name: \"Ledger\"", "name: \"Updates\""),
            r#"record --input '{"message":"First update"}'"#,
        )
    } else {
        (STARTER.to_owned(), r#"greet --input '{"name":"Ada"}'"#)
    };
    fs::write(dir.join("app.ts"), source)?;
    fs::write(dir.join("tsconfig.json"), TSCONFIG)?;
    fs::write(
        dir.join("README.md"),
        format!(
            "# {id}\n\nEdit `app.ts` and test the working files with a fresh temporary database.\n\n```sh\nruntap check {example}\n```\n\n\
         Start Runtap with `runtap start` or sign in to a hosted workspace. Confirm the destination with `runtap whoami`.\n\n```sh\n\
         git add .\ngit commit -m 'Initial app'\nruntap deploy --new {id}\n\
         runtap app call {id} {example}\n```\n\n\
         For updates, check your changes, commit them and run `runtap deploy {id}`.\n\n\
         After cloning, run `runtap sdk` to restore editor types. Read `runtap guide sdk` for workflows and schedules, or `runtap guide develop` for pages and deployment.\n"
        ),
    )?;
    fs::create_dir(&destination)?;
    if let Err(error) = fs::rename(dir, &destination) {
        let _ = fs::remove_dir(&destination);
        return Err(error.into());
    }
    println!(
        "Created {id}\n\n  cd {id}\n  runtap check {example}\n\nSee README.md for your first deployment."
    );
    Ok(())
}

pub(super) fn deployment(id: Option<String>, create: bool) -> Result<AppCommand> {
    let directory = env::current_dir()?;
    let id = match id {
        Some(id) => id,
        None => {
            let id = git_text(
                &directory,
                &[
                    "config",
                    "--local",
                    "--no-includes",
                    "--get",
                    "--default",
                    "",
                    "runtap.app",
                ],
            )?;
            if id.is_empty() || !git_text(&directory, &["rev-parse", "--show-prefix"])?.is_empty() {
                return Err("Choose the target with runtap deploy APP_ID. Use git config --local runtap.app APP_ID to set a default for this Git root.".into());
            }
            id
        }
    };
    validate_id(&id)?;
    Ok(AppCommand::Checkout {
        id,
        directory,
        create,
    })
}

pub(super) async fn check(tool: Option<&str>, input: Option<&str>) -> Result<()> {
    let input = serde_json::from_str(input.unwrap_or("{}"))
        .map_err(|error| format!("Pass valid JSON with --input. {error}"))?;
    let files = working_files(&env::current_dir()?)?;
    let assets = env::var_os("RUNTAP_RUNNER_ASSETS")
        .ok_or("Runner assets unavailable. Use the installed runtap launcher.")?;
    let profile = tempfile::tempdir()?;
    let runner = Runner::open(Path::new(&assets), profile.path())?;
    let app = OfflineApp::check(runner, &files)
        .await
        .map_err(check_error)?;
    if let Some(name) = tool {
        eprintln!("Testing {name} offline. Storage is temporary and external access is disabled.");
        let result = app.call(name, input).await.map_err(check_error)?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    let manifest = app.manifest();
    println!("Checked app.ts, tool schemas and a fresh database.");
    for tool in &manifest.tools {
        let policy = if tool.approval_policy.is_some() {
            " (input-based approval)"
        } else if tool.approval == Some(true) {
            " (approval required)"
        } else {
            ""
        };
        println!("  {}{policy}", tool.name);
    }
    for (name, account) in &manifest.accounts {
        let owner = match account.scope {
            AccountScope::Personal => "Personal",
            AccountScope::App => "Shared",
        };
        println!("  {owner} account {name} on {}", account.origin);
    }
    for origin in &manifest.public_origins {
        println!("  Public access to {origin}");
    }
    eprintln!("For TypeScript diagnostics, run tsc --noEmit.");
    Ok(())
}

fn check_error(error: InvocationError) -> String {
    match error {
        InvocationError::Runner(RunnerError::BuildFailed(detail))
            if detail.contains("sandbox-exec: sandbox_apply: Operation not permitted") =>
        {
            "The current sandbox prevents Runtap from starting its isolated compiler. Run runtap check in a local terminal.".into()
        }
        InvocationError::Store(error) => format!("Could not initialize a fresh database. Check your migrations. {error}"),
        InvocationError::Runner(RunnerError::CapabilityRefused | RunnerError::InvocationFailed) => "Tool failed. Offline tests allow only local SQL and no external side effects.".into(),
        other => other.to_string(),
    }
}

fn validate_id(id: &str) -> Result<()> {
    if valid_app_id(id) {
        return Ok(());
    }
    Err("Use an app ID of up to 64 lowercase letters, digits, hyphens or underscores, starting with a letter or digit.".into())
}

fn working_files(dir: &Path) -> Result<Vec<SourceFile>> {
    let listing = git(
        dir,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ],
        GIT_UPLOAD_LIMIT,
    )?;
    let root = File::open(".")?;
    let mut paths: Vec<_> = listing
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .collect();
    paths.sort_unstable();
    paths.dedup();

    let mut files = Vec::new();
    let mut budget = 128;
    for path in paths {
        let path = std::str::from_utf8(path)?;
        if path.split('/').any(|part| {
            part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case("node_modules")
        }) {
            continue;
        }
        let Some(file) = open_file(&root, path)? else {
            continue;
        };
        let mut bytes = Vec::new();
        file.take((GIT_UPLOAD_LIMIT - budget) as u64 + 1)
            .read_to_end(&mut bytes)?;
        if files.len() == MAX_SOURCE_FILES || count_git_upload(&mut budget, path, bytes.len())? {
            return Err("Working source exceeds the source upload limit.".into());
        }
        files.push(SourceFile {
            path: path.to_owned(),
            bytes,
        });
    }
    if !files.iter().any(|file| file.path == "app.ts") {
        return Err("Run runtap check from the app directory containing app.ts.".into());
    }
    sorted_snapshot(&files)?;
    Ok(files)
}

const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

fn open_file(root: &File, path: &str) -> Result<Option<File>> {
    let mut parent = None;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") {
            return Err(format!("Invalid source path {path}").into());
        }
        let directory = parts.peek().is_some();
        let flags = if directory {
            READ_FLAGS | OFlags::DIRECTORY
        } else {
            READ_FLAGS
        };
        let file = match openat(parent.as_ref().unwrap_or(root), part, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(format!("Cannot read source {path}. {error}").into()),
        };
        if !directory {
            if !file.metadata()?.is_file() {
                return Err(format!("Source must be a regular file. {path}").into());
            }
            return Ok(Some(file));
        }
        parent = Some(file);
    }
    Ok(None)
}

pub(super) fn restore_sdk() -> Result<()> {
    let root = File::open(".")?;
    if open_file(&root, "app.ts")?.is_none() {
        return Err("Run runtap sdk from the app directory containing app.ts.".into());
    }
    install_sdk(&root)?;
    println!("Editor SDK is ready in node_modules/@runtap/sdk.");
    Ok(())
}

fn install_sdk(root: &File) -> Result<()> {
    let sdk = ["node_modules", "@runtap", "sdk"]
        .into_iter()
        .try_fold(root.try_clone()?, |parent, name| {
            match mkdirat(&parent, name, Mode::from_bits_truncate(0o755)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error),
            }
            openat(&parent, name, READ_FLAGS | OFlags::DIRECTORY, Mode::empty()).map(File::from)
        })
        .map_err(|error| {
            format!("Cannot open the local SDK directory without following symlinks. {error}")
        })?;
    let mut missing = Vec::new();
    for &(name, contents) in SDK_SOURCES {
        match open_file(&sdk, name)? {
            None => missing.push((name, contents)),
            Some(file) => {
                let mut existing = Vec::new();
                file.take(contents.len() as u64 + 1)
                    .read_to_end(&mut existing)?;
                if existing != contents {
                    return Err(format!(
                        "Kept the existing SDK file node_modules/@runtap/sdk/{name}."
                    )
                    .into());
                }
            }
        }
    }
    for (name, contents) in missing {
        publish_sdk_file(&sdk, name, contents)?;
    }
    Ok(())
}

fn publish_sdk_file(sdk: &File, name: &str, contents: &[u8]) -> Result<()> {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(|_| "Could not create an SDK scratch file.")?;
    let temp = format!(".runtap-sdk-{}", hex::encode(nonce));
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut file = File::from(openat(
        sdk,
        temp.as_str(),
        flags,
        Mode::from_bits_truncate(0o644),
    )?);
    let result = (|| -> Result<()> {
        file.write_all(contents)?;
        linkat(sdk, temp.as_str(), sdk, name, AtFlags::empty())?;
        Ok(())
    })();
    let remove = unlinkat(sdk, temp.as_str(), AtFlags::empty());
    result?;
    remove?;
    Ok(())
}
