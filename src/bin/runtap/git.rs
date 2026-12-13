use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use runtap::{
    apps::{GIT_UPLOAD_LIMIT, MAX_SOURCE_FILES, count_git_upload, git_blob_fields},
    service::Result,
};
use serde_json::{Value, json};

pub(super) fn package(dir: &Path) -> Result<Value> {
    let (commit, files) = snapshot(dir)?;
    Ok(json!({"git_commit": commit, "files": files}))
}

fn snapshot(dir: &Path) -> Result<(String, Vec<Value>)> {
    let head = git_text(dir, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).map_err(
        |_| "No commit to deploy. Review git status, then add and commit your app files.",
    )?;
    if !git(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
        GIT_UPLOAD_LIMIT,
    )?
    .is_empty()
    {
        return Err("Commit or remove checkout changes before deploying from Git".into());
    }
    let prefix = git_text(dir, &["rev-parse", "--show-prefix"])?;
    let tree = if prefix.is_empty() {
        head.clone()
    } else {
        format!("{head}:{}", prefix.trim_end_matches('/'))
    };
    let entries = git(
        dir,
        &["ls-tree", "-rlz", "--full-tree", &tree],
        GIT_UPLOAD_LIMIT,
    )?;
    let mut files = Vec::new();
    let mut request_bytes: usize = 128;
    for entry in entries
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let (metadata, path) = std::str::from_utf8(entry)?
            .split_once('\t')
            .ok_or("Malformed Git tree entry")?;
        let (object, size) = git_blob_fields(metadata)?;
        let size: usize = size.parse()?;
        size.checked_add(2).ok_or("Git source is too large")?;
        if count_git_upload(&mut request_bytes, path, size)? || files.len() == MAX_SOURCE_FILES {
            return Err("Git app source exceeds the source upload limit".into());
        }
        let bytes = git(dir, &["cat-file", "blob", object], size)?;
        if bytes.len() != size {
            return Err("Git blob size changed while reading source".into());
        }
        files.push(json!({"path": path, "base64": STANDARD.encode(bytes)}));
    }
    if !files.iter().any(|file| file["path"] == "app.ts") {
        return Err("Use a checkout directory containing a tracked app.ts".into());
    }
    if git_text(dir, &["rev-parse", "--verify", "HEAD^{commit}"])? != head {
        return Err("The checkout changed while reading Git source. Retry the deploy.".into());
    }
    Ok((head, files))
}

pub(super) fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    let value = String::from_utf8(git(dir, args, 4096)?)?;
    Ok(value.strip_suffix('\n').unwrap_or(&value).to_owned())
}

pub(super) fn git(dir: &Path, args: &[&str], max: usize) -> Result<Vec<u8>> {
    let mut process = Command::new("git")
        .current_dir(dir)
        .args([
            "--no-replace-objects",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = Vec::new();
    let received = process
        .stdout
        .take()
        .unwrap()
        .take(max as u64 + 1)
        .read_to_end(&mut output);
    if received.is_err() || output.len() > max {
        let _ = process.kill();
    }
    let status = process.wait()?;
    received?;
    if output.len() > max {
        return Err("Git app source exceeds the source upload limit".into());
    }
    if !status.success() {
        return Err(format!("git {} failed with {status}", args[0]).into());
    }
    Ok(output)
}
