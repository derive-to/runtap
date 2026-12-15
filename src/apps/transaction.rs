use std::{path::PathBuf, sync::Mutex};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{
    AppData, AppStore, Result, StoreError, cache,
    events::{Occurrences, ToolOutput},
    files, require_active, sql,
};
use crate::jobs::now_millis;

struct Transaction {
    db: Connection,
    gate: sql::Gate,
    job: Option<String>,
    version: String,
    writable: bool,
    files_dir: Option<PathBuf>,
    written_blobs: Vec<(files::BlobPin, bool)>,
    orphan_candidates: Vec<String>,
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if self.written_blobs.is_empty() {
            return;
        }
        let Some(dir) = self.files_dir.clone() else {
            self.written_blobs.clear();
            return;
        };
        if !self.db.is_autocommit() {
            let _ = self.db.execute_batch("ROLLBACK");
        }
        let candidates: Vec<String> = self
            .written_blobs
            .drain(..)
            .filter_map(|(pin, wrote_new)| wrote_new.then(|| pin.sha256().to_owned()))
            .collect();
        files::reclaim_orphans(&self.db, &dir, &candidates);
    }
}

pub(crate) struct InvocationTransaction(Mutex<Option<Transaction>>);

#[derive(Clone)]
pub(crate) enum Mode {
    Active(Option<String>),
    Workflow {
        receipt: Option<String>,
        migrations: usize,
    },
    Snapshot,
}

impl Mode {
    pub(super) fn has_receipt(&self) -> bool {
        matches!(
            self,
            Self::Active(Some(_))
                | Self::Workflow {
                    receipt: Some(_),
                    ..
                }
        )
    }
}

impl InvocationTransaction {
    pub(crate) fn begin(store: &AppStore, app: &str, version: &str, mode: Mode) -> Result<Self> {
        let mut db = store.app(app)?;
        let gate = sql::Gate::install(&mut db)?;
        let writable = !matches!(mode, Mode::Snapshot | Mode::Workflow { receipt: None, .. });
        db.execute_batch(if writable {
            "BEGIN IMMEDIATE"
        } else {
            "PRAGMA query_only=ON; BEGIN"
        })?;
        let job = match mode {
            Mode::Workflow {
                receipt,
                migrations,
            } => {
                let applied: i64 =
                    db.query_row("SELECT count(*) FROM __runtap_migrations", [], |row| {
                        row.get(0)
                    })?;
                if applied != migrations as i64 {
                    return Err(StoreError::IncompatibleMigrations);
                }
                receipt
            }
            Mode::Active(job) => {
                require_active(&db, version)?;
                job
            }
            Mode::Snapshot => {
                require_active(&db, version)?;
                None
            }
        };
        let files_dir = store.files_dir(app).ok();
        Ok(Self(Mutex::new(Some(Transaction {
            db,
            gate,
            job,
            version: version.to_owned(),
            writable,
            files_dir,
            written_blobs: Vec::new(),
            orphan_candidates: Vec::new(),
        }))))
    }

    pub(super) fn receipt(
        store: &AppStore,
        app: &str,
        version: &str,
        job: &str,
    ) -> Result<Option<ToolOutput>> {
        let db = store.app(app)?;
        let result: Option<String> = db
            .query_row(
                "SELECT result FROM __runtap_job_receipts WHERE job=?1 AND version=?2",
                params![job, version],
                |row| row.get(0),
            )
            .optional()?;
        Ok(result.map(|json| serde_json::from_str(&json)).transpose()?)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Option<Transaction>>> {
        self.0
            .lock()
            .map_err(|_| StoreError::Invalid("job transaction"))
    }

    pub(super) fn with_active_version<T>(&self, run: impl FnOnce(Option<&str>) -> T) -> Result<T> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        Ok(run(super::active_digest(&transaction.db)?.as_deref()))
    }

    pub(crate) fn sql<T>(
        &self,
        operation: impl FnOnce(AppData<'_>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let mut state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        transaction.db.execute_batch("SAVEPOINT app_operation")?;
        let result = transaction
            .gate
            .restricted(&transaction.db, sql::Access::Data, |db| {
                operation(AppData::new(db, Some(&transaction.gate)))
            });
        if transaction.db.is_autocommit() {
            state.take();
            return Err(StoreError::Invalid("job transaction"));
        }
        let restore = if result.is_err() {
            "ROLLBACK TO app_operation; RELEASE app_operation"
        } else {
            "RELEASE app_operation"
        };
        if let Err(error) = transaction.db.execute_batch(restore) {
            state.take();
            return Err(error.into());
        }
        Ok(result?)
    }

    pub(crate) fn is_writable(&self) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|state| state.as_ref().map(|tx| tx.writable))
            .unwrap_or(false)
    }

    pub(crate) fn file_put(
        &self,
        dir: &std::path::Path,
        path: &str,
        bytes: &[u8],
        content_type: Option<&str>,
    ) -> Result<files::FileMeta> {
        let mut state = self.lock()?;
        let transaction = state
            .as_mut()
            .ok_or(StoreError::Invalid("job transaction"))?;
        transaction.files_dir = Some(dir.to_path_buf());
        transaction.db.execute_batch("SAVEPOINT app_file_op")?;
        let result = files::put_in_tx(
            &transaction.db,
            dir,
            path,
            bytes,
            content_type,
            files::FileLimits::default(),
        );
        match result {
            Ok(staged) => {
                transaction.db.execute_batch("RELEASE app_file_op")?;
                transaction
                    .written_blobs
                    .push((staged.pin, staged.wrote_new));
                if let Some(old_sha) = staged.orphan_candidate {
                    transaction.orphan_candidates.push(old_sha);
                }
                Ok(staged.meta)
            }
            Err(error) => {
                let _ = transaction
                    .db
                    .execute_batch("ROLLBACK TO app_file_op; RELEASE app_file_op");
                Err(error)
            }
        }
    }

    pub(crate) fn file_get(
        &self,
        dir: &std::path::Path,
        path: &str,
    ) -> Result<Option<files::FileRecord>> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        files::get(&transaction.db, dir, path)
    }

    pub(crate) fn file_delete(&self, dir: &std::path::Path, path: &str) -> Result<bool> {
        let mut state = self.lock()?;
        let transaction = state
            .as_mut()
            .ok_or(StoreError::Invalid("job transaction"))?;
        transaction.files_dir = Some(dir.to_path_buf());
        transaction.db.execute_batch("SAVEPOINT app_file_op")?;
        match files::delete_in_tx(&transaction.db, path) {
            Ok((deleted, old_sha)) => {
                transaction.db.execute_batch("RELEASE app_file_op")?;
                if let Some(sha) = old_sha {
                    transaction.orphan_candidates.push(sha);
                }
                Ok(deleted)
            }
            Err(error) => {
                let _ = transaction
                    .db
                    .execute_batch("ROLLBACK TO app_file_op; RELEASE app_file_op");
                Err(error)
            }
        }
    }

    pub(crate) fn file_list(&self, prefix: Option<&str>) -> Result<Vec<files::FileMeta>> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        files::list(&transaction.db, prefix)
    }

    pub(crate) fn cache_get(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<cache::CacheEntry>> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        cache::get(&transaction.db, namespace, key)
    }

    pub(crate) fn cache_set(
        &self,
        namespace: &str,
        key: &str,
        value: &Value,
        fresh_ms: u64,
        stale_ms: u64,
    ) -> Result<()> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        transaction.db.execute_batch("SAVEPOINT app_cache_op")?;
        match cache::set_in_tx(
            &transaction.db,
            namespace,
            key,
            value,
            fresh_ms,
            stale_ms,
            now_millis(),
            cache::CacheLimits::default(),
        ) {
            Ok(()) => {
                transaction.db.execute_batch("RELEASE app_cache_op")?;
                Ok(())
            }
            Err(error) => {
                let _ = transaction
                    .db
                    .execute_batch("ROLLBACK TO app_cache_op; RELEASE app_cache_op");
                Err(error)
            }
        }
    }

    pub(crate) fn cache_delete(&self, namespace: &str, key: &str) -> Result<bool> {
        let state = self.lock()?;
        let transaction = state
            .as_ref()
            .ok_or(StoreError::Invalid("job transaction"))?;
        transaction.db.execute_batch("SAVEPOINT app_cache_op")?;
        match cache::delete_in_tx(&transaction.db, namespace, key) {
            Ok(deleted) => {
                transaction.db.execute_batch("RELEASE app_cache_op")?;
                Ok(deleted)
            }
            Err(error) => {
                let _ = transaction
                    .db
                    .execute_batch("ROLLBACK TO app_cache_op; RELEASE app_cache_op");
                Err(error)
            }
        }
    }

    pub(super) fn finish(
        &self,
        result: Option<&ToolOutput>,
        events: Option<Occurrences<'_>>,
    ) -> Result<()> {
        let transaction = self.lock()?.take();
        let Some(result) = result else {
            return Ok(());
        };
        let mut transaction = transaction.ok_or(StoreError::Invalid("job transaction"))?;
        if let Some(job) = transaction.job.take() {
            transaction.db.execute(
                "INSERT INTO __runtap_job_receipts VALUES (?1,?2,?3)",
                params![job, transaction.version, serde_json::to_string(result)?],
            )?;
        }
        if let Some(events) = events {
            events.insert(&transaction.db)?;
        }
        let dir = transaction.files_dir.clone();
        transaction.db.execute_batch("COMMIT")?;
        transaction.written_blobs.clear();
        let orphans = std::mem::take(&mut transaction.orphan_candidates);
        if let Some(dir) = dir.as_deref() {
            files::reclaim_orphans(&transaction.db, dir, &orphans);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{Build, SourceFile};
    use serde_json::{Value, json};

    fn stage(store: &AppStore, artifact: u8) -> String {
        let revision = store
            .save_source(
                "notes",
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: vec![artifact],
                }],
            )
            .unwrap();
        store
            .stage_build(
                "notes",
                &Build {
                    source_revision: revision,
                    runtime: "workerd".into(),
                    artifact: vec![artifact],
                    manifest: json!({"migrations":["CREATE TABLE notes (id INTEGER PRIMARY KEY)"]}),
                },
            )
            .unwrap()
            .digest
    }

    #[test]
    fn read_snapshot_is_consistent_across_concurrent_writes_and_cannot_mutate() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        store.create("notes").unwrap();
        let version = stage(&store, 1);
        store.activate("notes", &version).unwrap();
        let snapshot =
            InvocationTransaction::begin(&store, "notes", &version, Mode::Snapshot).unwrap();
        let count = || {
            snapshot
                .sql(|db| {
                    db.prepare("SELECT count(*) FROM notes")?
                        .query_row([], |row| row.get::<_, i64>(0))
                })
                .unwrap()
        };
        assert_eq!(count(), 0);
        store
            .with_data("notes", &version, |db| {
                db.execute("INSERT INTO notes VALUES(1)", [])
            })
            .unwrap();
        assert!(
            snapshot
                .sql(|db| db.execute("INSERT INTO notes VALUES(2)", []))
                .is_err()
        );
        assert_eq!(count(), 0);
        snapshot.finish(Some(&Value::Null.into()), None).unwrap();
        assert_eq!(
            store
                .with_data("notes", &version, |db| db
                    .prepare("SELECT id FROM notes")?
                    .query_row([], |row| row.get::<_, i64>(0)))
                .unwrap(),
            1
        );
    }

    #[test]
    fn app_effect_and_receipt_recover_together_after_redeploy() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        store.create("notes").unwrap();
        store.create("other").unwrap();
        let first = stage(&store, 1);
        store.activate("notes", &first).unwrap();
        let aborted = InvocationTransaction::begin(
            &store,
            "notes",
            &first,
            Mode::Active(Some("aborted".into())),
        )
        .unwrap();
        aborted
            .sql(|db| db.execute("INSERT INTO notes VALUES (1)", []))
            .unwrap();
        aborted.finish(None, None).unwrap();
        assert_eq!(
            InvocationTransaction::receipt(&store, "notes", &first, "aborted").unwrap(),
            None
        );

        let completed = InvocationTransaction::begin(
            &store,
            "notes",
            &first,
            Mode::Active(Some("completed".into())),
        )
        .unwrap();
        completed
            .sql(|db| db.execute("INSERT INTO notes VALUES (1)", []))
            .unwrap();
        assert!(
            completed
                .sql(|db| db.execute("INSERT OR FAIL INTO notes VALUES (2),(1)", []))
                .is_err()
        );
        assert!(
            completed
                .sql(|db| db.execute("DELETE FROM __runtap_job_receipts", []))
                .is_err()
        );
        completed
            .finish(Some(&json!({"id": 1}).into()), None)
            .unwrap();
        let second = stage(&store, 2);
        store.activate("notes", &second).unwrap();
        drop(store);

        let reopened = AppStore::open(dir.path()).unwrap();
        assert_eq!(
            InvocationTransaction::receipt(&reopened, "notes", &first, "completed").unwrap(),
            Some(json!({"id": 1}).into())
        );
        assert_eq!(
            InvocationTransaction::receipt(&reopened, "other", &first, "completed").unwrap(),
            None
        );
        assert!(matches!(
            InvocationTransaction::begin(
                &reopened,
                "notes",
                &first,
                Mode::Active(Some("stale".into()))
            ),
            Err(StoreError::StaleVersion)
        ));
        let records = reopened
            .with_data("notes", &second, |db| {
                db.prepare("SELECT count(*) FROM notes")?
                    .query_row([], |row| row.get::<_, i64>(0))
            })
            .unwrap();
        assert_eq!(records, 1);
    }

    #[test]
    fn implicit_rollback_closes_job_capabilities_and_blocks_a_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        store.create("notes").unwrap();
        let version = stage(&store, 1);
        store.activate("notes", &version).unwrap();

        let transaction = InvocationTransaction::begin(
            &store,
            "notes",
            &version,
            Mode::Active(Some("job".into())),
        )
        .unwrap();
        transaction
            .sql(|db| db.execute("INSERT INTO notes VALUES (1)", []))
            .unwrap();
        assert!(
            transaction
                .sql(|db| db.execute("INSERT OR ROLLBACK INTO notes VALUES (1)", []))
                .is_err()
        );
        assert!(
            transaction
                .sql(|db| db.execute("INSERT INTO notes VALUES (2)", []))
                .is_err()
        );
        assert!(
            transaction
                .finish(Some(&json!("must not commit").into()), None)
                .is_err()
        );
        assert_eq!(
            InvocationTransaction::receipt(&store, "notes", &version, "job").unwrap(),
            None
        );
        let records = store
            .with_data("notes", &version, |db| {
                db.prepare("SELECT count(*) FROM notes")?
                    .query_row([], |row| row.get::<_, i64>(0))
            })
            .unwrap();
        assert_eq!(records, 0);
    }

    #[test]
    fn sql_files_and_cache_coexist_atomically_on_commit_and_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        store.create("notes").unwrap();
        let version = stage(&store, 1);
        store.activate("notes", &version).unwrap();
        let files_dir = store.files_dir("notes").unwrap();

        // Rolled-back transaction discards SQL, file row, blob, and cache entry
        {
            let tx = InvocationTransaction::begin(&store, "notes", &version, Mode::Active(None))
                .unwrap();
            tx.sql(|db| db.execute("INSERT INTO notes VALUES (10)", []))
                .unwrap();
            tx.file_put(&files_dir, "draft.txt", b"rolled-back", Some("text/plain"))
                .unwrap();
            tx.cache_set("app", "k", &json!({"v": 1}), 60_000, 0)
                .unwrap();
            assert_eq!(
                tx.file_get(&files_dir, "draft.txt").unwrap().unwrap().bytes,
                b"rolled-back"
            );
            assert!(tx.cache_get("app", "k").unwrap().is_some());
            // Drop without finish -> rollback
        }
        let db = store.app("notes").unwrap();
        assert!(files::get(&db, &files_dir, "draft.txt").unwrap().is_none());
        assert!(cache::get(&db, "app", "k").unwrap().is_none());
        drop(db);

        // Committed transaction persists SQL, file, and cache atomically
        let tx =
            InvocationTransaction::begin(&store, "notes", &version, Mode::Active(None)).unwrap();
        tx.sql(|db| db.execute("INSERT INTO notes VALUES (20)", []))
            .unwrap();
        tx.file_put(&files_dir, "final.txt", b"committed", Some("text/plain"))
            .unwrap();
        tx.cache_set("app", "k", &json!({"v": 2}), 60_000, 60_000)
            .unwrap();
        tx.finish(Some(&json!({"ok": true}).into()), None).unwrap();

        let db = store.app("notes").unwrap();
        assert_eq!(
            files::get(&db, &files_dir, "final.txt")
                .unwrap()
                .unwrap()
                .bytes,
            b"committed"
        );
        let entry = cache::get(&db, "app", "k").unwrap().unwrap();
        assert_eq!(entry.value, json!({"v": 2}));
        assert_eq!(entry.status, cache::CacheStatus::Fresh);
        let count: i64 = db
            .query_row("SELECT count(*) FROM notes WHERE id = 20", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}
