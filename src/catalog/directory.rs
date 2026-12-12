use super::{
    Catalog, CatalogError, Entry, FeedOrigin, Location, MAX_INDEX_BYTES, Result, SourceFile,
};
use rustix::fs::{Mode, OFlags, openat};
use std::{env, fs::File, io::Read, path::PathBuf};

pub(super) const FEED: &str = "local";

pub(crate) fn suggested() -> Option<String> {
    env::var("RUNTAP_CATALOG_URL")
        .ok()
        .filter(|url| super::public_feed(url).is_ok())
        .or_else(|| root().ok().map(|_| FEED.to_owned()))
}

fn root() -> Result<PathBuf> {
    env::var_os("RUNTAP_CATALOG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(CatalogError::NotFound)
}

fn read(root: &std::path::Path, relative: &str, limit: usize) -> Result<Vec<u8>> {
    let invalid = |_| CatalogError::Invalid("catalog file");
    let mut file = File::open(root).map_err(invalid)?;
    for part in relative.split('/') {
        if matches!(part, "" | "." | "..") {
            return Err(CatalogError::Invalid("catalog path"));
        }
        file = openat(
            &file,
            part,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|_| CatalogError::NotFound)?;
    }
    let metadata = file.metadata().map_err(invalid)?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(CatalogError::SourceMismatch);
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(invalid)?;
    Ok(bytes)
}

pub(super) fn load() -> Result<Catalog> {
    Catalog::parse(
        &read(&root()?, "index.json", MAX_INDEX_BYTES)?,
        FeedOrigin::Directory,
    )
}

pub(super) fn source(entry: &Entry) -> Result<Vec<SourceFile>> {
    let root = root()?;
    entry
        .files()
        .iter()
        .map(|file| {
            let Location::Directory(path) = &file.location else {
                return Err(CatalogError::SourceMismatch);
            };
            let expected = format!(
                "{}/{}/{}/{}",
                entry.id,
                entry.release,
                hex::encode(file.digest),
                file.path()
            );
            if path != &expected {
                return Err(CatalogError::SourceMismatch);
            }
            file.verified(read(&root, path, file.size())?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_regular_files_inside_the_release_are_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("asset"), b"abc").unwrap();
        std::os::unix::fs::symlink(root, root.join("link")).unwrap();
        assert_eq!(read(root, "asset", 3).unwrap(), b"abc");
        for bad in ["../asset", "link/asset", "/asset", "asset/", "./asset"] {
            assert!(read(root, bad, 3).is_err());
        }
        assert!(read(root, "asset", 2).is_err());
    }
}
