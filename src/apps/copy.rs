use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use rusqlite::{Connection, params};
use serde::Serialize;

use super::{
    AppStore, AppSummary, Build, MigrationPlan, Result, SourceFile, StoreError,
    deployment::DeploymentBase, git_commit, migration_progress, read_build, read_source,
    reserved_schema, sql, valid_app_id, validate_migrated_schema,
};

const STAGING_PREFIX: &str = ".runtap-stage-";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CopyOrigin {
    pub app: String,
    pub source_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
}

struct Snapshot {
    revision: String,
    files: Vec<SourceFile>,
    commit: Option<String>,
    active: Option<ActiveSnapshot>,
}

struct ActiveSnapshot {
    digest: String,
    build: Build,
    schema: Vec<String>,
    migration_hashes: Vec<String>,
}

impl ActiveSnapshot {
    fn read(db: &Connection, digest: String) -> Result<Self> {
        let build = read_build(db, &digest)?;
        let MigrationPlan { migrations } = serde_json::from_value(build.manifest.clone())?;
        let (applied, migration_hashes) = migration_progress(db, &migrations)?;
        if applied != migration_hashes.len() {
            return Err(StoreError::IncompatibleMigrations);
        }
        let schema = db
            .prepare(
                "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL
                 AND lower(name) NOT GLOB '__runtap_*' AND lower(name) NOT GLOB 'sqlite_*'
                 ORDER BY type='table' DESC, rowid",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            digest,
            build,
            schema,
            migration_hashes,
        })
    }

    fn install(&self, staged: &AppStore, app: &str) -> Result<()> {
        if staged.stage_build(app, &self.build)?.digest != self.digest {
            return Err(StoreError::Invalid("build digest"));
        }
        let mut db = staged.app(app)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction()?;
        let protected = reserved_schema(&tx)?;
        for ddl in &self.schema {
            gate.restricted(&tx, sql::Access::Migration, |db| db.execute_batch(ddl))?;
        }
        validate_migrated_schema(&tx, &protected)?;
        for (index, digest) in self.migration_hashes.iter().enumerate() {
            tx.execute(
                "INSERT INTO __runtap_migrations(position,digest) VALUES (?1,?2)",
                params![index as i64, digest],
            )?;
        }
        tx.execute(
            "UPDATE __runtap_app SET active_digest=?1 WHERE id=1",
            [&self.digest],
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) struct PreparedApp {
    scratch: tempfile::TempDir,
    destination: PathBuf,
    summary: AppSummary,
}

impl PreparedApp {
    pub(super) fn stage(&self) -> &str {
        self.scratch.path().file_name().unwrap().to_str().unwrap()
    }

    fn database(&self) -> PathBuf {
        self.scratch
            .path()
            .join(format!("{}.sqlite3", self.summary.id))
    }

    pub(super) fn publish(&self) -> Result<AppSummary> {
        self.link()?;
        sync_directory(self.destination.parent().unwrap())?;
        Ok(self.summary.clone())
    }

    fn link(&self) -> Result<()> {
        if let Some(store) = crate::storage::for_path(&self.destination) {
            let staged = self.database();
            Connection::open(&staged)?.pragma_update(None, "journal_mode", "DELETE")?;
            return if store.publish(&self.destination, &staged, self.stage())? {
                Ok(())
            } else {
                Err(StoreError::AlreadyExists)
            };
        }
        if path_is_occupied(&self.destination)? {
            return Err(StoreError::AlreadyExists);
        }
        fs::hard_link(self.database(), &self.destination).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                StoreError::AlreadyExists
            } else {
                error.into()
            }
        })
    }

    pub(super) fn discard(&self) -> io::Result<()> {
        if let Some(store) = crate::storage::for_path(&self.destination) {
            return store.remove(&self.destination, Some(self.stage()));
        }
        discard_link(&self.database(), &self.destination)
    }

    pub(super) fn keep_for_recovery(self) {
        let _ = self.scratch.keep();
    }
}

impl AppStore {
    pub(crate) fn database_path_occupied(&self, app: &str) -> io::Result<bool> {
        if !valid_app_id(app) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid app ID",
            ));
        }
        let path = self.root.join(format!("{app}.sqlite3"));
        if let Some(store) = crate::storage::for_path(&path) {
            return store.exists(&path);
        }
        path_is_occupied(&path)
    }

    pub(crate) fn discard_interrupted_app(&self, app: &str, stage: &str) -> io::Result<()> {
        let valid_stage = stage.strip_prefix(STAGING_PREFIX).is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
        if !valid_app_id(app) || !valid_stage {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid app publication claim",
            ));
        }
        let file = format!("{app}.sqlite3");
        let path = self.root.join(&file);
        if let Some(store) = crate::storage::for_path(&path) {
            return store.remove(&path, Some(stage));
        }
        discard_link(&self.root.join(stage).join(&file), &self.root.join(file))
    }

    pub(crate) fn clear_interrupted_apps(&self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(STAGING_PREFIX.as_bytes())
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    pub(super) fn prepare_copy(&self, source: &str, destination: &str) -> Result<PreparedApp> {
        let snapshot = self.copy_snapshot(source)?;
        self.prepare_app(destination, |staged| {
            if let Some(snapshot) = &snapshot {
                let revision = match &snapshot.commit {
                    Some(commit) => {
                        staged.replace_git_source(destination, None, &snapshot.files, commit)?
                    }
                    None => staged.save_source(destination, &snapshot.files)?,
                };
                if revision != snapshot.revision {
                    return Err(StoreError::Invalid("source digest"));
                }
                if let Some(active) = &snapshot.active {
                    active.install(staged, destination)?;
                }
            }
            let revision = snapshot.as_ref().map(|snapshot| &snapshot.revision);
            let db = staged.app(destination)?;
            db.execute(
                "INSERT INTO __runtap_copy_origin (id,app,revision) VALUES (1,?1,?2)",
                params![source, revision],
            )?;
            Ok(())
        })
    }

    pub(super) fn prepare_app(
        &self,
        destination: &str,
        initialize: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<PreparedApp> {
        if !valid_app_id(destination) {
            return Err(StoreError::Invalid("app ID"));
        }
        let scratch = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(&self.root)?;
        let staged = Self {
            root: scratch.path().to_owned(),
        };
        staged.create(destination)?;
        initialize(&staged)?;
        let db = staged.app(destination)?;
        let (busy, pages, checkpointed): (i64, i64, i64) =
            db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        if busy != 0 || pages != checkpointed {
            return Err(StoreError::Invalid("app checkpoint"));
        }
        let summary = staged.get(destination)?;
        drop(db);
        fs::File::open(scratch.path().join(format!("{destination}.sqlite3")))?.sync_all()?;
        sync_directory(scratch.path())?;
        sync_directory(&self.root)?;
        Ok(PreparedApp {
            scratch,
            destination: self.root.join(format!("{destination}.sqlite3")),
            summary,
        })
    }

    fn copy_snapshot(&self, source: &str) -> Result<Option<Snapshot>> {
        let mut db = self.app(source)?;
        let tx = db.transaction()?;
        let base = DeploymentBase::read(&tx)?;
        let active = base
            .active
            .map(|digest| ActiveSnapshot::read(&tx, digest))
            .transpose()?;
        let revision = active
            .as_ref()
            .map(|snapshot| snapshot.build.source_revision.clone())
            .or(base.source);
        match revision {
            Some(revision) => Ok(Some(Snapshot {
                files: read_source(&tx, &revision)?,
                commit: git_commit(&tx, &revision)?,
                revision,
                active,
            })),
            None => Ok(None),
        }
    }
}

fn discard_link(staged: &Path, destination: &Path) -> io::Result<()> {
    let original = match fs::symlink_metadata(staged) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.dev() == original.dev() && metadata.ino() == original.ino() => {
            fs::remove_file(destination)?;
            sync_directory(destination.parent().unwrap())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            sync_directory(destination.parent().unwrap())
        }
        Err(error) => Err(error),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

fn path_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn path_is_occupied(path: &Path) -> io::Result<bool> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut candidate = path.as_os_str().to_owned();
        candidate.push(suffix);
        if path_present(Path::new(&candidate))? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Accounts;

    #[test]
    fn publish_failure_after_link_rolls_back_before_exposing_ownership() {
        let profile = tempfile::tempdir().unwrap();
        let store = AppStore::open(profile.path()).unwrap();
        let accounts = Accounts::open(profile.path()).unwrap();
        let owner = crate::access::users::fixture_principal(profile.path(), "editor");
        store.create("source").unwrap();
        accounts.register_app("source", &owner).unwrap();
        let copy = store.prepare_copy("source", "copy").unwrap();

        let outcome = accounts
            .publish_app(
                Some("source"),
                "copy",
                copy.stage(),
                &owner,
                || -> Result<AppSummary> {
                    copy.link()?;
                    assert!(path_present(&copy.destination).unwrap());
                    Err(io::Error::other("simulated directory sync failure").into())
                },
                || copy.discard(),
            )
            .unwrap();
        assert!(matches!(outcome, Err(StoreError::Io(_))));
        assert!(!path_present(&copy.destination).unwrap());
        assert!(!accounts.owns_app("copy", &owner).unwrap());
        assert!(!accounts.publication_pending("copy", copy.stage()).unwrap());

        let summary = accounts
            .publish_app(
                Some("source"),
                "copy",
                copy.stage(),
                &owner,
                || copy.publish(),
                || copy.discard(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(summary.id, "copy");
        assert!(accounts.owns_app("copy", &owner).unwrap());
    }

    #[test]
    fn cleanup_requires_the_staged_file_to_match_the_link() {
        let profile = tempfile::tempdir().unwrap();
        let store = AppStore::open(profile.path()).unwrap();
        store.create("source").unwrap();
        let copy = store.prepare_copy("source", "copy").unwrap();
        fs::write(&copy.destination, b"unrelated file").unwrap();
        store.discard_interrupted_app("copy", copy.stage()).unwrap();
        assert_eq!(fs::read(&copy.destination).unwrap(), b"unrelated file");

        fs::remove_file(&copy.destination).unwrap();
        copy.link().unwrap();
        store.discard_interrupted_app("copy", copy.stage()).unwrap();
        assert!(!path_present(&copy.destination).unwrap());
        assert!(path_present(&copy.database()).unwrap());
    }
}
