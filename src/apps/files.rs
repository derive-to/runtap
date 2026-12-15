use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Result, StoreError, source};
use crate::jobs::now_millis;

pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_APP_FILES_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_APP_FILES: usize = 10_000;
pub const MAX_PATH_LEN: usize = 256;
const MAX_CONTENT_TYPE_LEN: usize = 256;
const MAX_LIST_RESULTS: usize = 1_000;

pub(super) const SCHEMA_SQL: &str = "
    CREATE TABLE IF NOT EXISTS __runtap_app_files (
        path TEXT PRIMARY KEY NOT NULL,
        sha256 TEXT NOT NULL,
        content_type TEXT NOT NULL,
        size INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
";

#[derive(Clone, Copy, Debug)]
pub struct FileLimits {
    pub max_file_bytes: usize,
    pub max_app_bytes: u64,
    pub max_app_files: usize,
}

impl Default for FileLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_FILE_BYTES,
            max_app_bytes: MAX_APP_FILES_BYTES,
            max_app_files: MAX_APP_FILES,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    pub path: String,
    pub sha256: String,
    pub content_type: String,
    pub size: u64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileRecord {
    pub meta: FileMeta,
    pub bytes: Vec<u8>,
}

pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_LEN
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains('\0')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

pub fn valid_prefix(prefix: &str) -> bool {
    prefix.len() <= MAX_PATH_LEN
        && !prefix.starts_with('/')
        && !prefix.contains("//")
        && !prefix.contains('\0')
        && !prefix.contains('\\')
        && !prefix.chars().any(char::is_control)
        && prefix.split('/').all(|seg| seg != "." && seg != "..")
}

pub fn valid_content_type(content_type: &str) -> bool {
    !content_type.is_empty()
        && content_type.len() <= MAX_CONTENT_TYPE_LEN
        && !content_type.chars().any(char::is_control)
}

fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn blob_path(dir: &Path, sha256: &str) -> PathBuf {
    dir.join(&sha256[..2]).join(sha256)
}

#[derive(Default)]
struct DirBlobPins {
    pins: HashMap<String, usize>,
}

fn dir_blob_pins(dir: &Path) -> Arc<Mutex<DirBlobPins>> {
    static PINS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<DirBlobPins>>>>> = OnceLock::new();
    let table = PINS.get_or_init(Default::default);
    let mut guard = table
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(guard.entry(dir.to_path_buf()).or_default())
}

pub(super) struct BlobPin {
    registry: Arc<Mutex<DirBlobPins>>,
    sha256: String,
}

impl BlobPin {
    pub(super) fn sha256(&self) -> &str {
        &self.sha256
    }
}

impl Drop for BlobPin {
    fn drop(&mut self) {
        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = guard.pins.get_mut(&self.sha256) {
            if *count <= 1 {
                guard.pins.remove(&self.sha256);
            } else {
                *count -= 1;
            }
        }
    }
}

fn pin_blob(dir: &Path, sha256: &str) -> BlobPin {
    let registry = dir_blob_pins(dir);
    {
        let mut guard = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.pins.entry(sha256.to_owned()).or_insert(0) += 1;
    }
    BlobPin {
        registry,
        sha256: sha256.to_owned(),
    }
}

pub(super) struct StagedFileWrite {
    pub meta: FileMeta,
    pub pin: BlobPin,
    pub wrote_new: bool,
    pub orphan_candidate: Option<String>,
}

pub(super) fn reclaim_orphans(db: &Connection, dir: &Path, candidates: &[String]) {
    if candidates.is_empty() {
        return;
    }
    let registry = dir_blob_pins(dir);
    let mut seen = std::collections::BTreeSet::new();
    for sha in candidates {
        if !seen.insert(sha.as_str()) || !valid_sha256(sha) {
            continue;
        }
        let guard = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.pins.get(sha).copied().unwrap_or(0) > 0 {
            continue;
        }
        let referenced = match db.table_exists(None, "__runtap_app_files") {
            Ok(true) => db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM __runtap_app_files WHERE sha256=?1)",
                    [sha],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(true),
            Ok(false) => false,
            Err(_) => true,
        };
        if !referenced {
            let _ = fs::remove_file(blob_path(dir, sha));
        }
    }
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    match source::private_directory(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    if !fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(StoreError::Invalid("app files directory"));
    }
    Ok(())
}

fn write_blob(dir: &Path, sha256: &str, bytes: &[u8]) -> Result<bool> {
    ensure_private_dir(dir)?;
    let shard = dir.join(&sha256[..2]);
    ensure_private_dir(&shard)?;
    let target = shard.join(sha256);
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_file() => return Ok(false),
        Ok(_) => return Err(StoreError::Invalid("app file blob")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| StoreError::Invalid("file entropy"))?;
    let tmp = shard.join(format!(".{sha256}-{}.tmp", hex::encode(nonce)));
    let write_result = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(true)
}

pub fn put(
    db: &mut Connection,
    dir: &Path,
    path: &str,
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<FileMeta> {
    put_with_limits(db, dir, path, bytes, content_type, FileLimits::default())
}

pub(super) fn put_in_tx(
    tx: &Connection,
    dir: &Path,
    path: &str,
    bytes: &[u8],
    content_type: Option<&str>,
    limits: FileLimits,
) -> Result<StagedFileWrite> {
    if !valid_path(path) {
        return Err(StoreError::Invalid("file path"));
    }
    let content_type = content_type.unwrap_or("application/octet-stream");
    if !valid_content_type(content_type) {
        return Err(StoreError::Invalid("file content type"));
    }
    if bytes.len() > limits.max_file_bytes {
        return Err(StoreError::Invalid("file size"));
    }
    let sha256 = hex::encode(Sha256::digest(bytes));
    let size = bytes.len() as u64;
    let updated_at = now_millis();

    tx.execute_batch(SCHEMA_SQL)?;

    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT sha256, size FROM __runtap_app_files WHERE path=?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (count, total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM __runtap_app_files",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    let new_count = (count.max(0) as usize) + usize::from(existing.is_none());
    let old_size = existing.as_ref().map_or(0u64, |(_, s)| (*s).max(0) as u64);
    let new_total = (total_bytes.max(0) as u64)
        .saturating_sub(old_size)
        .saturating_add(size);
    if new_count > limits.max_app_files || new_total > limits.max_app_bytes {
        return Err(StoreError::Invalid("app file quota"));
    }

    let pin = pin_blob(dir, &sha256);
    let wrote_new = write_blob(dir, &sha256, bytes)?;
    tx.execute(
        "INSERT INTO __runtap_app_files(path, sha256, content_type, size, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path) DO UPDATE SET
           sha256=excluded.sha256,
           content_type=excluded.content_type,
           size=excluded.size,
           updated_at=excluded.updated_at",
        params![path, sha256, content_type, size as i64, updated_at],
    )?;
    let orphan_candidate = match existing {
        Some((old_sha, _)) if old_sha != sha256 => Some(old_sha),
        _ => None,
    };
    Ok(StagedFileWrite {
        meta: FileMeta {
            path: path.to_owned(),
            sha256,
            content_type: content_type.to_owned(),
            size,
            updated_at,
        },
        pin,
        wrote_new,
        orphan_candidate,
    })
}

pub fn put_with_limits(
    db: &mut Connection,
    dir: &Path,
    path: &str,
    bytes: &[u8],
    content_type: Option<&str>,
    limits: FileLimits,
) -> Result<FileMeta> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let staged = put_in_tx(&tx, dir, path, bytes, content_type, limits)?;
    let StagedFileWrite {
        meta,
        pin,
        wrote_new,
        orphan_candidate,
    } = staged;
    if let Err(error) = tx.commit() {
        let written = wrote_new.then(|| pin.sha256().to_owned());
        drop(pin);
        if let Some(sha) = written {
            reclaim_orphans(db, dir, std::slice::from_ref(&sha));
        }
        return Err(error.into());
    }
    drop(pin);
    if let Some(old_sha) = orphan_candidate {
        reclaim_orphans(db, dir, std::slice::from_ref(&old_sha));
    }
    Ok(meta)
}

pub fn get(db: &Connection, dir: &Path, path: &str) -> Result<Option<FileRecord>> {
    if !valid_path(path) {
        return Err(StoreError::Invalid("file path"));
    }
    if !db.table_exists(None, "__runtap_app_files")? {
        return Ok(None);
    }
    let meta: Option<FileMeta> = db
        .query_row(
            "SELECT path, sha256, content_type, size, updated_at FROM __runtap_app_files WHERE path=?1",
            [path],
            |row| {
                Ok(FileMeta {
                    path: row.get(0)?,
                    sha256: row.get(1)?,
                    content_type: row.get(2)?,
                    size: row.get::<_, i64>(3)?.max(0) as u64,
                    updated_at: row.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    if !valid_sha256(&meta.sha256) {
        return Err(StoreError::Invalid("file digest"));
    }
    let target = blob_path(dir, &meta.sha256);
    let stat = fs::symlink_metadata(&target)?;
    if !stat.file_type().is_file() || stat.len() > MAX_FILE_BYTES as u64 {
        return Err(StoreError::Invalid("app file blob"));
    }
    let bytes = fs::read(&target)?;
    Ok(Some(FileRecord { meta, bytes }))
}

pub(super) fn delete_in_tx(tx: &Connection, path: &str) -> Result<(bool, Option<String>)> {
    if !valid_path(path) {
        return Err(StoreError::Invalid("file path"));
    }
    if !tx.table_exists(None, "__runtap_app_files")? {
        return Ok((false, None));
    }
    let old_sha: Option<String> = tx
        .query_row(
            "SELECT sha256 FROM __runtap_app_files WHERE path=?1",
            [path],
            |row| row.get(0),
        )
        .optional()?;
    let Some(old_sha) = old_sha else {
        return Ok((false, None));
    };
    tx.execute("DELETE FROM __runtap_app_files WHERE path=?1", [path])?;
    Ok((true, Some(old_sha)))
}

pub fn delete(db: &mut Connection, dir: &Path, path: &str) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (deleted, old_sha) = delete_in_tx(&tx, path)?;
    tx.commit()?;
    if let Some(sha) = old_sha {
        reclaim_orphans(db, dir, std::slice::from_ref(&sha));
    }
    Ok(deleted)
}

pub fn list(db: &Connection, prefix: Option<&str>) -> Result<Vec<FileMeta>> {
    let prefix = prefix.unwrap_or_default();
    if !valid_prefix(prefix) {
        return Err(StoreError::Invalid("file prefix"));
    }
    if !db.table_exists(None, "__runtap_app_files")? {
        return Ok(Vec::new());
    }
    let mut rows_out = Vec::new();
    if prefix.is_empty() {
        let mut stmt = db.prepare(
            "SELECT path, sha256, content_type, size, updated_at
             FROM __runtap_app_files ORDER BY path ASC LIMIT ?1",
        )?;
        let iter = stmt.query_map([MAX_LIST_RESULTS as i64], read_meta)?;
        for item in iter {
            rows_out.push(item?);
        }
    } else {
        let mut pattern = String::with_capacity(prefix.len() + 1);
        for ch in prefix.chars() {
            if matches!(ch, '%' | '_' | '\\') {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push('%');
        let mut stmt = db.prepare(
            "SELECT path, sha256, content_type, size, updated_at
             FROM __runtap_app_files WHERE path LIKE ?1 ESCAPE '\\' ORDER BY path ASC LIMIT ?2",
        )?;
        let iter = stmt.query_map(params![pattern, MAX_LIST_RESULTS as i64], read_meta)?;
        for item in iter {
            rows_out.push(item?);
        }
    }
    Ok(rows_out)
}

fn read_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileMeta> {
    Ok(FileMeta {
        path: row.get(0)?,
        sha256: row.get(1)?,
        content_type: row.get(2)?,
        size: row.get::<_, i64>(3)?.max(0) as u64,
        updated_at: row.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db_and_dir() -> (Connection, tempfile::TempDir) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA_SQL).unwrap();
        let dir = tempfile::tempdir().unwrap();
        (db, dir)
    }

    #[test]
    fn put_get_list_delete_and_dedup_work() {
        let (mut db, dir) = db_and_dir();
        let files_dir = dir.path().join("demo.files");
        let payload = b"\x89PNG\r\n\x1a\nhello-binary";

        let meta1 = put(
            &mut db,
            &files_dir,
            "images/logo.png",
            payload,
            Some("image/png"),
        )
        .unwrap();
        assert_eq!(meta1.path, "images/logo.png");
        assert_eq!(meta1.content_type, "image/png");
        assert_eq!(meta1.size, payload.len() as u64);

        // Identical content stored at a second path deduplicates to the same blob
        let meta2 = put(
            &mut db,
            &files_dir,
            "images/copy.png",
            payload,
            Some("image/png"),
        )
        .unwrap();
        assert_eq!(meta1.sha256, meta2.sha256);

        let doc = put(&mut db, &files_dir, "docs/readme.txt", b"readme", None).unwrap();
        assert_eq!(doc.content_type, "application/octet-stream");

        let loaded = get(&db, &files_dir, "images/logo.png").unwrap().unwrap();
        assert_eq!(loaded.bytes, payload);
        assert_eq!(loaded.meta, meta1);
        assert!(get(&db, &files_dir, "missing.txt").unwrap().is_none());

        let all = list(&db, None).unwrap();
        assert_eq!(all.len(), 3);
        let imgs = list(&db, Some("images/")).unwrap();
        assert_eq!(
            imgs.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
            vec!["images/copy.png", "images/logo.png"]
        );

        // Deleting one deduplicated path keeps the shared blob intact for the other path
        assert!(delete(&mut db, &files_dir, "images/logo.png").unwrap());
        assert!(!delete(&mut db, &files_dir, "images/logo.png").unwrap());
        assert!(blob_path(&files_dir, &meta1.sha256).exists());
        assert_eq!(
            get(&db, &files_dir, "images/copy.png")
                .unwrap()
                .unwrap()
                .bytes,
            payload
        );

        // Deleting the last reference removes the blob from disk
        assert!(delete(&mut db, &files_dir, "images/copy.png").unwrap());
        assert!(!blob_path(&files_dir, &meta1.sha256).exists());
    }

    #[test]
    fn rejects_path_traversal_and_invalid_paths() {
        let (mut db, dir) = db_and_dir();
        let files_dir = dir.path().join("demo.files");
        let long_path = "a".repeat(MAX_PATH_LEN + 1);
        for bad in [
            "",
            "/leading",
            "trailing/",
            "../escape",
            "a/../b",
            "./dot",
            "a//b",
            "a\\b",
            "a\0b",
            "a\nb",
            long_path.as_str(),
        ] {
            assert!(
                matches!(
                    put(&mut db, &files_dir, bad, b"x", None),
                    Err(StoreError::Invalid("file path"))
                ),
                "expected rejection for path {bad:?}"
            );
            assert!(get(&db, &files_dir, bad).is_err());
            assert!(delete(&mut db, &files_dir, bad).is_err());
        }
        assert!(list(&db, Some("../secret")).is_err());
        assert!(list(&db, Some("/abs")).is_err());
    }

    #[test]
    fn enforces_file_size_total_bytes_and_file_count_quotas() {
        let (mut db, dir) = db_and_dir();
        let files_dir = dir.path().join("quota.files");
        let limits = FileLimits {
            max_file_bytes: 16,
            max_app_bytes: 24,
            max_app_files: 2,
        };

        // Single file too large
        assert!(matches!(
            put_with_limits(&mut db, &files_dir, "big.bin", &[0u8; 17], None, limits),
            Err(StoreError::Invalid("file size"))
        ));

        // Fill up to 2 files / 20 bytes
        put_with_limits(&mut db, &files_dir, "a.bin", &[1u8; 10], None, limits).unwrap();
        put_with_limits(&mut db, &files_dir, "b.bin", &[2u8; 10], None, limits).unwrap();

        // Third file hits max_app_files
        assert!(matches!(
            put_with_limits(&mut db, &files_dir, "c.bin", &[3u8; 1], None, limits),
            Err(StoreError::Invalid("app file quota"))
        ));

        // Overwriting b.bin with 15 bytes would exceed 24 total bytes (10 + 15 = 25)
        assert!(matches!(
            put_with_limits(&mut db, &files_dir, "b.bin", &[4u8; 15], None, limits),
            Err(StoreError::Invalid("app file quota"))
        ));

        // Overwriting b.bin with 14 bytes fits (10 + 14 = 24) and replaces cleanly
        let replaced =
            put_with_limits(&mut db, &files_dir, "b.bin", &[4u8; 14], None, limits).unwrap();
        assert_eq!(replaced.size, 14);
        assert_eq!(
            get(&db, &files_dir, "b.bin").unwrap().unwrap().bytes,
            [4u8; 14]
        );
    }

    #[test]
    fn remove_retired_files_cleans_up_app_files_directory() {
        let profile = tempfile::tempdir().unwrap();
        let store = crate::apps::AppStore::open(profile.path()).unwrap();
        store.create("media").unwrap();
        let mut db = store.app("media").unwrap();
        let dir = store.files_dir("media").unwrap();
        put(
            &mut db,
            &dir,
            "photo.jpg",
            b"\xff\xd8\xff",
            Some("image/jpeg"),
        )
        .unwrap();
        assert!(dir.is_dir());
        drop(db);

        store.remove_retired_files("media").unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn concurrent_put_and_delete_preserves_shared_digest_blob() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("app.sqlite");
        let files_dir = dir.path().join("app.files");
        {
            let db = Connection::open(&db_path).unwrap();
            db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
            db.execute_batch(SCHEMA_SQL).unwrap();
        }
        // No permanent anchor row: both threads drive refcount to 0 and trigger
        // real orphan reclamation while concurrently reusing the same digest.
        let db_a = db_path.clone();
        let dir_a = files_dir.clone();
        let t1 = std::thread::spawn(move || {
            let mut db = Connection::open(&db_a).unwrap();
            db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            for i in 0..80 {
                let path = format!("a/{i}.bin");
                put(&mut db, &dir_a, &path, b"shared-payload", None).unwrap();
                let loaded = get(&db, &dir_a, &path).unwrap().unwrap();
                assert_eq!(loaded.bytes, b"shared-payload");
                delete(&mut db, &dir_a, &path).unwrap();
            }
        });
        let db_b = db_path.clone();
        let dir_b = files_dir.clone();
        let t2 = std::thread::spawn(move || {
            let mut db = Connection::open(&db_b).unwrap();
            db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
            for i in 0..80 {
                let path = format!("b/{i}.bin");
                put(&mut db, &dir_b, &path, b"shared-payload", None).unwrap();
                let loaded = get(&db, &dir_b, &path).unwrap().unwrap();
                assert_eq!(loaded.bytes, b"shared-payload");
                delete(&mut db, &dir_b, &path).unwrap();
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        // After both threads finish deleting everything, the blob is reclaimed cleanly.
        let sha = hex::encode(Sha256::digest(b"shared-payload"));
        assert!(!blob_path(&files_dir, &sha).exists());
    }
}
