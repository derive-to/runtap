use super::{Result, StoreError};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    path::Path,
};

pub const GIT_UPLOAD_LIMIT: usize = 8 * 1024 * 1024;
pub(crate) const MAX_SOURCE_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_SOURCE_FILES: usize = 4096;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

pub fn sorted_snapshot(files: &[SourceFile]) -> Result<Vec<&SourceFile>> {
    if files.is_empty() || files.len() > MAX_SOURCE_FILES {
        return Err(StoreError::Invalid("source file count"));
    }
    let mut bytes = 0usize;
    let mut paths = SourcePaths::default();
    for file in files {
        paths
            .insert(&file.path, ".git", "conflicting source directory spelling")
            .map_err(StoreError::Invalid)?;
        bytes = bytes.saturating_add(file.bytes.len());
        if bytes > MAX_SOURCE_BYTES {
            return Err(StoreError::Invalid("source size"));
        }
    }
    paths.check_overlap().map_err(StoreError::Invalid)?;
    let mut sorted: Vec<_> = files.iter().collect();
    sorted.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(sorted)
}

#[derive(Default)]
pub(crate) struct SourcePaths<'a> {
    files: HashSet<String>,
    directories: HashMap<String, &'a str>,
}

impl<'a> SourcePaths<'a> {
    pub(crate) fn insert(
        &mut self,
        path: &'a str,
        reserved: &str,
        spelling_error: &'static str,
    ) -> std::result::Result<(), &'static str> {
        if !portable_source_path(path, |part| {
            part.len() <= 255 && !part.eq_ignore_ascii_case(reserved)
        }) {
            return Err("source path");
        }
        if !self.files.insert(path.to_lowercase()) {
            return Err("duplicate source path");
        }
        for (index, _) in path.match_indices('/') {
            let directory = &path[..index];
            if self
                .directories
                .insert(directory.to_lowercase(), directory)
                .is_some_and(|prior| prior != directory)
            {
                return Err(spelling_error);
            }
        }
        Ok(())
    }

    pub(crate) fn check_overlap(&self) -> std::result::Result<(), &'static str> {
        (!self
            .directories
            .keys()
            .any(|path| self.files.contains(path)))
        .then_some(())
        .ok_or("overlapping source paths")
    }
}

pub(crate) fn portable_source_path(path: &str, allowed: impl Fn(&str) -> bool) -> bool {
    path.len() <= 1024
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && allowed(part)
                && !part
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\\' | ':'))
        })
}

pub fn git_blob_fields(metadata: &str) -> std::result::Result<(&str, &str), &'static str> {
    let fields: Vec<_> = metadata.split_ascii_whitespace().collect();
    match fields.as_slice() {
        ["100644" | "100755", "blob", object, size] => Ok((object, size)),
        [_, "blob", _, _] => Err("Git app source cannot include symlinks or submodules"),
        _ => Err("Git app source must contain regular tracked files"),
    }
}

pub fn count_git_upload(bytes: &mut usize, path: &str, size: usize) -> serde_json::Result<bool> {
    *bytes = bytes
        .saturating_add(size.div_ceil(3).saturating_mul(4))
        .saturating_add(serde_json::to_string(path)?.len() + 30);
    Ok(*bytes > GIT_UPLOAD_LIMIT)
}

pub fn export(files: &[SourceFile], dest: &Path) -> Result<()> {
    let files = sorted_snapshot(files)?;
    private_directory(dest)?;
    let result = (|| {
        for file in files {
            write_file(dest, file)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(dest);
    }
    result
}

pub(crate) fn write_file(directory: &Path, file: &SourceFile) -> io::Result<()> {
    let path = directory.join(&file.path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(&file.bytes)
}

pub fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}
