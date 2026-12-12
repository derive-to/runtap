use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{AppData, AppStore, Result, StoreError, events::Occurrences, require_active, sql};

struct Transaction {
    db: Connection,
    gate: sql::Gate,
    job: Option<String>,
    version: String,
}

pub(super) struct InvocationTransaction(Mutex<Option<Transaction>>);

impl InvocationTransaction {
    pub(super) fn begin(
        store: &AppStore,
        app: &str,
        version: &str,
        job: Option<&str>,
    ) -> Result<Self> {
        Self::open(store, app, version, job, false)
    }

    pub(super) fn begin_pinned(
        store: &AppStore,
        app: &str,
        version: &str,
        job: Option<&str>,
    ) -> Result<Self> {
        Self::open(store, app, version, job, true)
    }

    fn open(
        store: &AppStore,
        app: &str,
        version: &str,
        job: Option<&str>,
        pinned: bool,
    ) -> Result<Self> {
        let mut db = store.app(app)?;
        let gate = sql::Gate::install(&mut db)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        if !pinned {
            require_active(&db, version)?;
        }
        Ok(Self(Mutex::new(Some(Transaction {
            db,
            gate,
            job: job.map(str::to_owned),
            version: version.to_owned(),
        }))))
    }

    pub(super) fn receipt(
        store: &AppStore,
        app: &str,
        version: &str,
        job: &str,
    ) -> Result<Option<Value>> {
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

    pub(super) fn sql<T>(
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
                operation(AppData(db))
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

    pub(super) fn finish(
        &self,
        result: Option<&Value>,
        events: Option<Occurrences<'_>>,
    ) -> Result<()> {
        let transaction = self.lock()?.take();
        let Some(result) = result else {
            return Ok(());
        };
        let transaction = transaction.ok_or(StoreError::Invalid("job transaction"))?;
        if let Some(job) = transaction.job {
            transaction.db.execute(
                "INSERT INTO __runtap_job_receipts VALUES (?1,?2,?3)",
                params![job, transaction.version, serde_json::to_string(result)?],
            )?;
        }
        if let Some(events) = events {
            events.insert(&transaction.db)?;
        }
        transaction.db.execute_batch("COMMIT")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{Build, SourceFile};
    use serde_json::json;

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
    fn app_effect_and_receipt_recover_together_after_redeploy() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        store.create("notes").unwrap();
        store.create("other").unwrap();
        let first = stage(&store, 1);
        store.activate("notes", &first).unwrap();
        let aborted =
            InvocationTransaction::begin(&store, "notes", &first, Some("aborted")).unwrap();
        aborted
            .sql(|db| db.execute("INSERT INTO notes VALUES (1)", []))
            .unwrap();
        aborted.finish(None, None).unwrap();
        assert_eq!(
            InvocationTransaction::receipt(&store, "notes", &first, "aborted").unwrap(),
            None
        );

        let completed =
            InvocationTransaction::begin(&store, "notes", &first, Some("completed")).unwrap();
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
        completed.finish(Some(&json!({"id": 1})), None).unwrap();
        let second = stage(&store, 2);
        store.activate("notes", &second).unwrap();
        drop(store);

        let reopened = AppStore::open(dir.path()).unwrap();
        assert_eq!(
            InvocationTransaction::receipt(&reopened, "notes", &first, "completed").unwrap(),
            Some(json!({"id": 1}))
        );
        assert_eq!(
            InvocationTransaction::receipt(&reopened, "other", &first, "completed").unwrap(),
            None
        );
        assert!(matches!(
            InvocationTransaction::begin(&reopened, "notes", &first, Some("stale")),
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

        let transaction =
            InvocationTransaction::begin(&store, "notes", &version, Some("job")).unwrap();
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
                .finish(Some(&json!("must not commit")), None)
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
}
