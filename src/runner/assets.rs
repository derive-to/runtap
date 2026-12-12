use super::{Result, RunnerError};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) fn pin(
    source: &Path,
    name: &'static str,
    max_bytes: u64,
    hash: &str,
    target: impl Write,
) -> Result<()> {
    verify_copy(
        open_asset(source, name, max_bytes)?,
        name,
        max_bytes,
        hash,
        target,
    )
}

pub(super) fn open_asset(path: &Path, name: &'static str, max_bytes: u64) -> Result<File> {
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| RunnerError::UnapprovedAsset(name))?;
    let metadata = source.metadata()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return Err(RunnerError::UnapprovedAsset(name));
    }
    Ok(source)
}

pub(super) fn verify_copy(
    source: File,
    name: &'static str,
    max_bytes: u64,
    hash: &str,
    mut target: impl Write,
) -> Result<()> {
    let mut source = source.take(max_bytes + 1);
    let mut sha = Sha256::new();
    let mut read = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let length = source.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        read += length as u64;
        if read > max_bytes {
            return Err(RunnerError::UnapprovedAsset(name));
        }
        let chunk = &buffer[..length];
        sha.update(chunk);
        target.write_all(chunk)?;
    }
    if hex::encode(sha.finalize()) != hash {
        return Err(RunnerError::UnapprovedAsset(name));
    }
    Ok(())
}
