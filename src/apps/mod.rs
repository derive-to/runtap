pub mod cache;
mod copy;
mod deployment;
pub mod files;
pub(crate) mod manifest;
pub(crate) mod page;
pub mod query;
pub mod runtime;
pub(crate) mod web;

pub(crate) use web::routes;
pub(crate) mod events;
mod source;
mod sql;
mod transaction;

use crate::access::{Accounts, Principal, Publication};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use copy::CopyOrigin;
pub(crate) use deployment::{ReviewedUpdate, verify_store};
pub use source::{
    GIT_UPLOAD_LIMIT, MAX_SOURCE_FILES, SourceFile, count_git_upload, git_blob_fields,
    sorted_snapshot,
};
pub(crate) use source::{MAX_SOURCE_BYTES, SourcePaths, portable_source_path, write_file};
pub use sql::AppData;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("app already exists")]
    AlreadyExists,
    #[error("build requires a different migration history")]
    IncompatibleMigrations,
    #[error("migration {number} failed: {source}")]
    Migration {
        number: usize,
        source: rusqlite::Error,
    },
    #[error("app's active version changed")]
    StaleVersion,
    #[error("the working source changed")]
    StaleSource,
    #[error("the activation review is stale")]
    StaleReview,
    #[error("{0}")]
    ScheduleConflict(&'static str),
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Sql(#[from] rusqlite::Error),
    #[error("{0}")]
    Manifest(#[from] serde_json::Error),
}

impl StoreError {
    fn migration(number: usize, source: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::*;
        match source.sqlite_error_code() {
            None
            | Some(
                Unknown
                | ConstraintViolation
                | TypeMismatch
                | TooBig
                | AuthorizationForStatementDenied
                | OperationInterrupted,
            ) => Self::Migration { number, source },
            _ => Self::Sql(source),
        }
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(self, Self::Sql(error) if crate::sqlite::busy(error))
    }
}

struct Editor<'a> {
    accounts: &'a Accounts,
    actor: &'a Principal,
    publication: Option<Publication<'a>>,
}

fn publish<T>(editor: Option<Editor>, app: &str, action: impl FnOnce() -> Result<T>) -> Result<T> {
    match editor {
        Some(editor) => editor
            .accounts
            .with_app_editor(app, editor.actor, editor.publication, action)
            .map_err(|error| match error {
                crate::access::AccountError::Forbidden => StoreError::NotFound("app"),
                _ => StoreError::Io(io::Error::other(error)),
            })?,
        None => action(),
    }
}

#[derive(Clone, Debug)]
pub struct AppStore {
    root: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Version {
    pub digest: String,
    pub source_revision: String,
    pub runtime: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
}

impl Version {
    fn read(row: &Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            digest: row.get(offset)?,
            source_revision: row.get(offset + 1)?,
            runtime: row.get(offset + 2)?,
            git_commit: row.get(offset + 3)?,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AppSummary {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub page: bool,
    pub id: String,
    pub source_revision: Option<String>,
    pub active: Option<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<CopyOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<crate::catalog::Release>,
}

#[derive(Clone)]
pub struct Build {
    pub source_revision: String,
    pub runtime: String,
    pub artifact: Vec<u8>,
    pub manifest: Value,
}

pub(crate) struct VerifiedBuild {
    source_revision: String,
    runtime: String,
    artifact: Vec<u8>,
    manifest: String,
}

impl VerifiedBuild {
    pub(crate) fn executable(self) -> (String, Vec<u8>, String) {
        (self.runtime, self.artifact, self.manifest)
    }
}

#[derive(Deserialize)]
struct MigrationPlan {
    migrations: Vec<String>,
}

struct DeploymentSource<'a> {
    files: &'a [SourceFile],
    commit: Option<&'a str>,
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS __runtap_sources (
        digest TEXT PRIMARY KEY NOT NULL,
        commit_id TEXT
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_files (
        revision TEXT NOT NULL REFERENCES __runtap_sources(digest) ON DELETE CASCADE,
        path TEXT NOT NULL,
        bytes BLOB NOT NULL,
        PRIMARY KEY (revision, path)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_builds (
        digest TEXT PRIMARY KEY NOT NULL,
        revision TEXT NOT NULL REFERENCES __runtap_sources(digest),
        runtime TEXT NOT NULL,
        artifact BLOB NOT NULL,
        catalog TEXT CHECK(catalog IS NULL OR json_valid(catalog)),
        manifest TEXT NOT NULL CHECK(json_valid(manifest))
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_app (
        id INTEGER PRIMARY KEY CHECK(id = 1),
        source_revision TEXT REFERENCES __runtap_sources(digest),
        schedule_predecessor TEXT REFERENCES __runtap_builds(digest),
        active_digest TEXT REFERENCES __runtap_builds(digest)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_migrations (
        position INTEGER PRIMARY KEY,
        digest TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_job_receipts (
        job TEXT PRIMARY KEY NOT NULL,
        version TEXT NOT NULL REFERENCES __runtap_builds(digest),
        result TEXT NOT NULL CHECK(json_valid(result))
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_copy_origin (
        id INTEGER PRIMARY KEY CHECK(id=1),
        app TEXT NOT NULL,
        revision TEXT REFERENCES __runtap_sources(digest)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_activation_review (
        id INTEGER PRIMARY KEY CHECK(id=1),
        token TEXT NOT NULL,
        actor TEXT NOT NULL,
        review TEXT NOT NULL CHECK(json_valid(review))
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_app_events (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT UNIQUE NOT NULL,
        tool TEXT NOT NULL,
        version TEXT NOT NULL,
        name TEXT NOT NULL,
        subject TEXT,
        accounts TEXT NOT NULL CHECK(json_valid(accounts)),
        time INTEGER NOT NULL,
        payload TEXT NOT NULL CHECK(json_valid(payload)),
        filters TEXT NOT NULL CHECK(json_valid(filters))
    ) STRICT;
    CREATE INDEX IF NOT EXISTS __runtap_events_delivery
        ON __runtap_app_events(name,seq);
    CREATE TABLE IF NOT EXISTS __runtap_app_files (
        path TEXT PRIMARY KEY NOT NULL,
        sha256 TEXT NOT NULL,
        content_type TEXT NOT NULL,
        size INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS __runtap_cache (
        namespace TEXT NOT NULL,
        key TEXT NOT NULL,
        value_json TEXT NOT NULL CHECK(json_valid(value_json)),
        fresh_until INTEGER NOT NULL,
        stale_until INTEGER NOT NULL,
        size INTEGER NOT NULL,
        PRIMARY KEY (namespace, key)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS __runtap_cache_expiry
        ON __runtap_cache(stale_until, fresh_until);
";

impl AppStore {
    pub(crate) fn remove_retired_files(&self, id: &str) -> Result<()> {
        if !valid_app_id(id) {
            return Err(StoreError::Invalid("app ID"));
        }
        for suffix in [
            ".sqlite3",
            ".sqlite3-wal",
            ".sqlite3-shm",
            ".sqlite3-journal",
        ] {
            match fs::remove_file(self.root.join(format!("{id}{suffix}"))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        match fs::remove_dir_all(self.root.join(format!("{id}.files"))) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    pub(crate) fn files_dir(&self, id: &str) -> Result<PathBuf> {
        if !valid_app_id(id) {
            return Err(StoreError::Invalid("app ID"));
        }
        Ok(self.root.join(format!("{id}.files")))
    }

    pub fn open(profile: impl AsRef<Path>) -> Result<Self> {
        let root = profile.as_ref().canonicalize()?.join("apps");
        match source::private_directory(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        if !fs::symlink_metadata(&root)?.file_type().is_dir() {
            return Err(StoreError::Invalid("app directory"));
        }
        Ok(Self { root })
    }

    pub fn create(&self, id: &str) -> Result<AppSummary> {
        let mut db = self.connect(id, true, crate::sqlite::BUSY_TIMEOUT)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        let created = tx.execute(
            "INSERT INTO __runtap_app(id) VALUES (1) ON CONFLICT(id) DO NOTHING",
            [],
        )?;
        tx.commit()?;
        if created == 0 {
            return Err(StoreError::AlreadyExists);
        }
        Ok(AppSummary {
            page: false,
            id: id.into(),
            source_revision: None,
            active: None,
            copied_from: None,
            catalog: None,
        })
    }

    pub fn list(&self) -> Result<Vec<AppSummary>> {
        let mut apps = Vec::new();
        for id in self.database_ids()? {
            match self.get(&id) {
                Ok(summary) => apps.push(summary),
                Err(StoreError::NotFound("app")) => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(apps)
    }

    fn database_ids(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.extension().is_some_and(|ext| ext == "sqlite3")
                && valid_app_id(id)
                && entry.file_type()?.is_file()
            {
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn get(&self, id: &str) -> Result<AppSummary> {
        Self::read_summary(&self.app(id)?, id)
    }

    fn read_summary(db: &Connection, id: &str) -> Result<AppSummary> {
        db.query_row(
            "SELECT a.source_revision,b.digest,b.revision,b.runtime,g.commit_id,c.app,c.revision,cg.commit_id,b.catalog,
                    EXISTS(SELECT 1 FROM __runtap_files WHERE revision=b.revision AND path=?1)
             FROM __runtap_app a LEFT JOIN __runtap_builds b ON b.digest=a.active_digest
             LEFT JOIN __runtap_sources g ON g.digest=b.revision
             LEFT JOIN __runtap_copy_origin c ON c.id=a.id
             LEFT JOIN __runtap_sources cg ON cg.digest=c.revision WHERE a.id=1",
            [page::ENTRY_FILE],
            |row| {
                let active = (!matches!(row.get_ref(1)?, ValueRef::Null))
                    .then(|| Version::read(row, 1))
                    .transpose()?;
                let copied_from = if let Some(app) = row.get(5)? {
                    Some(CopyOrigin {
                        app,
                        source_revision: row.get(6)?,
                        git_commit: row.get(7)?,
                    })
                } else {
                    None
                };
                Ok(AppSummary {
                    id: id.into(),
                    source_revision: row.get(0)?,
                    active,
                    copied_from,
                    catalog: crate::sqlite::optional_json(row, 8)?,
                    page: row.get(9)?,
                })
            },
        )
        .map_err(Into::into)
    }

    pub fn save_source(&self, id: &str, files: &[SourceFile]) -> Result<String> {
        self.write_source(id, files, None, None, None)
    }

    pub fn replace_source(
        &self,
        id: &str,
        expected: Option<&str>,
        files: &[SourceFile],
    ) -> Result<String> {
        self.write_source(id, files, Some(expected), None, None)
    }

    pub(crate) fn replace_git_source(
        &self,
        id: &str,
        expected: Option<&str>,
        files: &[SourceFile],
        commit: &str,
    ) -> Result<String> {
        self.write_source(id, files, Some(expected), Some(commit), None)
    }

    pub(crate) fn git_commit(&self, id: &str, revision: &str) -> Result<Option<String>> {
        git_commit(&self.app(id)?, revision)
    }

    fn write_source(
        &self,
        id: &str,
        files: &[SourceFile],
        expected: Option<Option<&str>>,
        commit: Option<&str>,
        editor: Option<Editor>,
    ) -> Result<String> {
        let revision = source_digest(files, commit)?;
        let mut db = self.app(id)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(expected) = expected
            && current_revision(&tx)?.as_deref() != expected
        {
            return Err(StoreError::StaleSource);
        }
        insert_source(&tx, &revision, files, commit)?;
        deployment::set_source(&tx, &revision)?;
        publish(editor, id, || Ok(tx.commit()?))?;
        Ok(revision)
    }

    pub fn source(&self, id: &str, revision: &str) -> Result<Vec<SourceFile>> {
        read_source(&self.app(id)?, revision)
    }

    pub fn export_source(&self, id: &str, revision: &str, dest: &Path) -> Result<()> {
        source::export(&self.source(id, revision)?, dest)
    }

    pub fn stage_build(&self, id: &str, build: &Build) -> Result<Version> {
        self.persist_build(id, build, None, None, None)
    }

    fn persist_build(
        &self,
        id: &str,
        build: &Build,
        source: Option<DeploymentSource<'_>>,
        catalog: Option<&crate::catalog::Release>,
        editor: Option<Editor>,
    ) -> Result<Version> {
        let manifest = build.validated_manifest()?;
        let mut connection = self.app(id)?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let checkout = source.as_ref().and_then(|source| source.commit);
        if checkout.is_none() && catalog.is_none() {
            require_source(&db, &build.source_revision)?;
        }
        if let Some(source) = source {
            if catalog.is_none()
                && let Some(active) = db
                    .query_row(
                        "SELECT b.digest,b.revision,b.runtime,s.commit_id
                 FROM __runtap_app a JOIN __runtap_builds b ON b.digest=a.active_digest
                 JOIN __runtap_sources s ON s.digest=b.revision
                 WHERE b.catalog IS NULL AND b.runtime=?1 AND b.artifact=?2 AND b.manifest=?3",
                        params![build.runtime, build.artifact, manifest],
                        |row| Version::read(row, 0),
                    )
                    .optional()?
            {
                if active.digest
                    != build_digest(
                        &active.source_revision,
                        &build.runtime,
                        &build.artifact,
                        &manifest,
                        None,
                    )
                {
                    return Err(StoreError::Invalid("build digest"));
                }
                let same_pages = if active.source_revision == build.source_revision {
                    true
                } else {
                    let previous = read_source(&db, &active.source_revision)?;
                    let pages = |file: &&SourceFile| {
                        file.path == page::ENTRY_FILE || file.path.starts_with("page-assets/")
                    };
                    previous
                        .iter()
                        .filter(pages)
                        .eq(sorted_snapshot(source.files)?.into_iter().filter(pages))
                };
                if same_pages {
                    return publish(editor, id, || Ok(active));
                }
            }
            if checkout.is_some() || catalog.is_some() {
                insert_source(&db, &build.source_revision, source.files, checkout)?;
            }
        }
        let release = catalog.map(serde_json::to_string).transpose()?;
        let version = build.insert(&db, &manifest, release.as_deref())?;
        publish(editor, id, || Ok(db.commit()?))?;
        Ok(version)
    }

    pub fn manifest(&self, id: &str, digest: &str) -> Result<Value> {
        self.manifest_at(id, digest)
    }

    pub(crate) fn manifest_at<T: serde::de::DeserializeOwned>(
        &self,
        id: &str,
        digest: &str,
    ) -> Result<T> {
        let json: String = self
            .app(id)?
            .query_row(
                "SELECT manifest FROM __runtap_builds WHERE digest=?1",
                [digest],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound("build"))?;
        Ok(serde_json::from_str(&json)?)
    }

    pub fn versions(&self, id: &str) -> Result<Vec<Version>> {
        let db = self.app(id)?;
        let mut query = db.prepare(
            "SELECT b.digest,b.revision,b.runtime,g.commit_id FROM __runtap_builds b
             LEFT JOIN __runtap_sources g ON g.digest=b.revision ORDER BY b.digest",
        )?;
        let rows = query.query_map([], |row| Version::read(row, 0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    #[cfg(test)]
    pub(crate) fn activate(&self, id: &str, digest: &str) -> Result<Version> {
        let mut db = self.app(id)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = stage_activation(&tx, &gate, digest)?;
        tx.commit()?;
        Ok(version)
    }

    pub fn active(&self, id: &str) -> Result<Option<Version>> {
        Ok(self.get(id)?.active)
    }

    pub(crate) fn active_manifest<T: serde::de::DeserializeOwned>(
        &self,
        id: &str,
    ) -> Result<Option<(String, T)>> {
        Ok(self
            .active_manifest_record(id, None)?
            .map(|(digest, manifest, _)| (digest, manifest)))
    }

    fn active_manifest_record<T: serde::de::DeserializeOwned>(
        &self,
        id: &str,
        page: Option<&str>,
    ) -> Result<Option<(String, T, bool)>> {
        Self::read_active_manifest(&self.app(id)?, page)
    }

    fn read_active_manifest<T: serde::de::DeserializeOwned>(
        db: &Connection,
        page: Option<&str>,
    ) -> Result<Option<(String, T, bool)>> {
        let row: (Option<String>, Option<String>, bool) = db.query_row(
            "SELECT b.digest,b.manifest,CASE WHEN ?1 IS NOT NULL THEN EXISTS(
                SELECT 1 FROM __runtap_files WHERE revision=b.revision AND path=?1
             ) ELSE 0 END
             FROM __runtap_app a LEFT JOIN __runtap_builds b ON b.digest=a.active_digest WHERE a.id=1",
            [page],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        row.0
            .zip(row.1)
            .map(|(digest, manifest)| Ok((digest, serde_json::from_str(&manifest)?, row.2)))
            .transpose()
    }

    pub(crate) fn active_digest(&self, id: &str) -> Result<Option<String>> {
        active_digest(&self.app(id)?)
    }

    pub(crate) fn require_active(&self, id: &str, digest: &str) -> Result<()> {
        require_active(&self.app(id)?, digest)
    }

    pub(super) fn active_build(
        &self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<Option<(String, VerifiedBuild)>> {
        let db = self.app(id)?;
        let tx = db.unchecked_transaction()?;
        let Some(digest) = active_digest(&tx)? else {
            return Ok(None);
        };
        if expected.is_some_and(|expected| expected != digest) {
            return Err(StoreError::StaleVersion);
        }
        let build = read_verified_build(&tx, &digest)?;
        Ok(Some((digest, build)))
    }

    pub fn build(&self, id: &str, digest: &str) -> Result<Build> {
        read_build(&self.app(id)?, digest)
    }

    pub(crate) fn verified_build(&self, id: &str, digest: &str) -> Result<VerifiedBuild> {
        read_verified_build(&self.app(id)?, digest)
    }

    pub fn with_data<T>(
        &self,
        id: &str,
        digest: &str,
        operation: impl FnOnce(AppData<'_>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        self.data_transaction(id, digest, TransactionBehavior::Immediate, operation)
    }

    fn data_transaction<T>(
        &self,
        id: &str,
        active: &str,
        behavior: TransactionBehavior,
        operation: impl FnOnce(AppData<'_>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let mut db = self.app(id)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction_with_behavior(behavior)?;
        require_active(&tx, active)?;
        let result = gate.restricted(&tx, sql::Access::Data, |db| {
            operation(AppData::new(db, Some(&gate)))
        })?;
        tx.commit()?;
        Ok(result)
    }

    fn app(&self, id: &str) -> Result<Connection> {
        let db = self.connect(id, false, crate::sqlite::BUSY_TIMEOUT)?;
        if !db.table_exists(None, "__runtap_app")? {
            return Err(StoreError::NotFound("app"));
        }
        Ok(db)
    }

    fn connect(&self, id: &str, create: bool, timeout: std::time::Duration) -> Result<Connection> {
        if !valid_app_id(id) {
            return Err(StoreError::Invalid("app ID"));
        }
        let path = self.root.join(format!("{id}.sqlite3"));
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(StoreError::Invalid("app database"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && create => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound("app"));
            }
            Err(error) => return Err(error.into()),
        }
        let db = crate::sqlite::connect_with_timeout(&path, create, timeout)?;
        app_connection(db)
    }
}

fn app_connection(db: Connection) -> Result<Connection> {
    db.pragma_update(None, "trusted_schema", false)?;
    db.pragma_update(None, "temp_store", "MEMORY")?;
    db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    Ok(db)
}

fn git_commit(db: &Connection, revision: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT commit_id FROM __runtap_sources WHERE digest=?1",
        [revision],
        |row| row.get(0),
    )?)
}

fn require_active(db: &Connection, digest: &str) -> Result<()> {
    if active_digest(db)?.as_deref() == Some(digest) {
        Ok(())
    } else {
        Err(StoreError::StaleVersion)
    }
}

fn active_digest(db: &Connection) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT b.digest FROM __runtap_app a
         LEFT JOIN __runtap_builds b ON b.digest=a.active_digest WHERE a.id=1",
        [],
        |row| row.get(0),
    )?)
}

fn read_build(db: &Connection, digest: &str) -> Result<Build> {
    let VerifiedBuild {
        source_revision,
        runtime,
        artifact,
        manifest,
    } = read_verified_build(db, digest)?;
    Ok(Build {
        source_revision,
        runtime,
        artifact,
        manifest: serde_json::from_str(&manifest)?,
    })
}

fn read_verified_build(db: &Connection, digest: &str) -> Result<VerifiedBuild> {
    let (source_revision, runtime, artifact, manifest,release): (String, String, Vec<u8>, String,Option<String>) = db
        .query_row(
            "SELECT revision,runtime,artifact,manifest,catalog FROM __runtap_builds WHERE digest=?1",
            [digest],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?
        .ok_or(StoreError::NotFound("build"))?;
    if build_digest(
        &source_revision,
        &runtime,
        &artifact,
        &manifest,
        release.as_deref(),
    ) != digest
    {
        return Err(StoreError::Invalid("build digest"));
    }
    Ok(VerifiedBuild {
        source_revision,
        runtime,
        artifact,
        manifest,
    })
}

fn stage_activation(tx: &Connection, gate: &sql::Gate, digest: &str) -> Result<Version> {
    let Build {
        source_revision,
        runtime,
        manifest,
        ..
    } = read_build(tx, digest)?;
    let MigrationPlan { migrations } = serde_json::from_value(manifest)?;
    let version = Version {
        digest: digest.into(),
        git_commit: git_commit(tx, &source_revision)?,
        source_revision,
        runtime,
    };
    let (applied, hashes) = migration_progress(tx, &migrations)?;
    let protected = reserved_schema(tx)?;
    for (index, migration) in migrations.iter().enumerate().skip(applied) {
        gate.restricted(tx, sql::Access::Migration, |db| db.execute_batch(migration))
            .map_err(|error| StoreError::migration(index + 1, error))?;
        validate_migrated_schema(tx, &protected)?;
        tx.execute(
            "INSERT INTO __runtap_migrations(position,digest) VALUES (?1,?2)",
            params![index as i64, hashes[index]],
        )?;
    }
    if tx.execute(
        "UPDATE __runtap_app SET active_digest=?1, schedule_predecessor=NULL
         WHERE id=1 AND (schedule_predecessor IS NULL OR schedule_predecessor=?1)",
        [digest],
    )? != 1
    {
        return Err(StoreError::ScheduleConflict(
            "Restart Runtap to finish the previous schedule update before deploying.",
        ));
    }
    deployment::set_source(tx, &version.source_revision)?;
    Ok(version)
}

fn migration_progress(tx: &Connection, migrations: &[String]) -> Result<(usize, Vec<String>)> {
    let hashes: Vec<_> = migrations
        .iter()
        .map(|migration| hex::encode(Sha256::digest(migration.as_bytes())))
        .collect();
    let applied = {
        let mut statement =
            tx.prepare("SELECT digest FROM __runtap_migrations ORDER BY position")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !hashes.starts_with(&applied) {
        return Err(StoreError::IncompatibleMigrations);
    }
    Ok((applied.len(), hashes))
}

type ProtectedObject = (String, String, Option<String>);

fn reserved_schema(db: &Connection) -> Result<Vec<ProtectedObject>> {
    let objects = db.prepare(
        "SELECT type,name,sql FROM sqlite_schema WHERE lower(name) GLOB '__runtap_*' ORDER BY name",
    )?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(objects)
}

fn validate_migrated_schema(db: &Connection, protected: &[ProtectedObject]) -> Result<()> {
    if reserved_schema(db)? != protected {
        return Err(StoreError::Invalid("migration storage namespace"));
    }
    let references_private: bool = db.query_row(
        r#"SELECT EXISTS(
            SELECT 1 FROM sqlite_schema AS s JOIN pragma_foreign_key_list(s.name) AS f
            WHERE s.type='table'
              AND lower(s.name) NOT GLOB '__runtap_*'
              AND lower(f."table") GLOB '__runtap_*'
        )"#,
        [],
        |row| row.get(0),
    )?;
    if references_private {
        return Err(StoreError::Invalid("migration foreign key target"));
    }
    Ok(())
}

pub(crate) fn source_digest(files: &[SourceFile], commit: Option<&str>) -> Result<String> {
    let files = source::sorted_snapshot(files)?;
    let mut digest = Sha256::new();
    if let Some(commit) = commit {
        if !matches!(commit.len(), 40 | 64)
            || !commit
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err(StoreError::Invalid("Git commit"));
        }
        feed(&mut digest, b"runtap-source-git-v1");
        feed(&mut digest, commit.as_bytes());
    } else {
        feed(&mut digest, b"runtap-source-v1");
    }
    for file in &files {
        feed(&mut digest, file.path.as_bytes());
        feed(&mut digest, &file.bytes);
    }
    Ok(hex::encode(digest.finalize()))
}

fn insert_source(
    tx: &Connection,
    revision: &str,
    files: &[SourceFile],
    commit: Option<&str>,
) -> Result<()> {
    let inserted = tx.execute(
            "INSERT INTO __runtap_sources(digest,commit_id) VALUES (?1,?2) ON CONFLICT(digest) DO NOTHING",
            params![revision,commit],
        )?;
    if inserted == 1 {
        let mut statement =
            tx.prepare("INSERT INTO __runtap_files(revision,path,bytes) VALUES (?1,?2,?3)")?;
        for file in files {
            statement.execute(params![revision, file.path, file.bytes])?;
        }
    }
    Ok(())
}

fn current_revision(db: &Connection) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT source_revision FROM __runtap_app WHERE id=1",
        [],
        |row| row.get(0),
    )?)
}

fn read_source(db: &Connection, revision: &str) -> Result<Vec<SourceFile>> {
    require_source(db, revision)?;
    let mut statement =
        db.prepare("SELECT path,bytes FROM __runtap_files WHERE revision=?1 ORDER BY path")?;
    let files = statement.query_map([revision], |row| {
        Ok(SourceFile {
            path: row.get(0)?,
            bytes: row.get(1)?,
        })
    })?;
    Ok(files.collect::<rusqlite::Result<_>>()?)
}

fn require_source(db: &Connection, revision: &str) -> Result<()> {
    db.query_row(
        "SELECT 1 FROM __runtap_sources WHERE digest=?1",
        [revision],
        |_| Ok(()),
    )
    .optional()?
    .ok_or(StoreError::NotFound("source revision"))
}

fn feed(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}

impl Build {
    pub(crate) fn validated_manifest(&self) -> Result<String> {
        if self.runtime.is_empty()
            || self.runtime.len() > 128
            || !self.runtime.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@')
            })
        {
            return Err(StoreError::Invalid("runtime name"));
        }
        let manifest = serde_json::to_string(&self.manifest)?;
        let plan = MigrationPlan::deserialize(&self.manifest)?;
        if self.artifact.is_empty()
            || self.artifact.len() > 128 * 1024 * 1024
            || manifest.len() > 512 * 1024
            || plan.migrations.len() > 1024
            || plan
                .migrations
                .iter()
                .any(|sql| sql.len() > 64 * 1024 || sql.contains('\0'))
        {
            return Err(StoreError::Invalid("build size"));
        }
        Ok(manifest)
    }

    fn insert(&self, db: &Connection, manifest: &str, release: Option<&str>) -> Result<Version> {
        let digest = build_digest(
            &self.source_revision,
            &self.runtime,
            &self.artifact,
            manifest,
            release,
        );
        db.execute(
            "INSERT INTO __runtap_builds(digest,revision,runtime,artifact,manifest,catalog)
             VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(digest) DO NOTHING",
            params![
                digest,
                self.source_revision,
                self.runtime,
                self.artifact,
                manifest,
                release
            ],
        )?;
        let git_commit = git_commit(db, &self.source_revision)?;
        Ok(Version {
            digest,
            source_revision: self.source_revision.clone(),
            runtime: self.runtime.clone(),
            git_commit,
        })
    }

    pub(crate) fn catalog_review(
        &self,
        app: &str,
        release: Option<&crate::catalog::Release>,
    ) -> Result<String> {
        let build = build_digest(
            &self.source_revision,
            &self.runtime,
            &self.artifact,
            &serde_json::to_string(&self.manifest)?,
            release.map(serde_json::to_string).transpose()?.as_deref(),
        );
        Ok(catalog_review_id(app, &build))
    }
}

pub(crate) fn catalog_review_id(app: &str, build: &str) -> String {
    let mut digest = Sha256::new();
    feed(&mut digest, app.as_bytes());
    feed(&mut digest, build.as_bytes());
    hex::encode(digest.finalize())
}

fn build_digest(
    revision: &str,
    runtime: &str,
    artifact: &[u8],
    manifest: &str,
    release: Option<&str>,
) -> String {
    let mut digest = Sha256::new();
    for field in [
        b"runtap-build-v1".as_slice(),
        revision.as_bytes(),
        runtime.as_bytes(),
        artifact,
        manifest.as_bytes(),
        release.unwrap_or_default().as_bytes(),
    ] {
        feed(&mut digest, field);
    }
    hex::encode(digest.finalize())
}

pub fn valid_app_id(name: &str) -> bool {
    valid_app_id_syntax(name)
}

pub(crate) fn valid_app_id_syntax(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

#[cfg(test)]
mod tests;
