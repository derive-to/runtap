use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};

use super::{
    AppData, AppStore, Result, StoreError,
    events::{Occurrences, ToolOutput},
    require_active, sql,
};

struct Transaction {
    db: Connection,
    gate: sql::Gate,
    job: Option<String>,
    version: String,
}

pub(super) struct InvocationTransaction(Mutex<Option<Transaction>>);

#[derive(Clone)]
pub(super) enum Mode {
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
    pub(super) fn begin(store: &AppStore, app: &str, version: &str, mode: Mode) -> Result<Self> {
        let mut db = store.app(app)?;
        let gate = sql::Gate::install(&mut db)?;
        db.execute_batch(match mode {
            Mode::Snapshot | Mode::Workflow { receipt: None, .. } => "PRAGMA query_only=ON; BEGIN",
            _ => "BEGIN IMMEDIATE",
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
        Ok(Self(Mutex::new(Some(Transaction {
            db,
            gate,
            job,
            version: version.to_owned(),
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
        result: Option<&ToolOutput>,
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
}
