use super::*;
use std::{
    env,
    process::{self, Command},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static NEXT_PROFILE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let counter = NEXT_PROFILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "runtap-app-storage-{}-{nonce}-{counter}",
            process::id()
        ));
        source::private_directory(&path).unwrap();
        Self(path)
    }

    fn store(&self) -> AppStore {
        AppStore::open(&self.0).unwrap()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn file(path: &str, bytes: &[u8]) -> SourceFile {
    SourceFile {
        path: path.into(),
        bytes: bytes.into(),
    }
}

fn stage(store: &AppStore, id: &str, contents: &[u8], migrations: &[&str]) -> Version {
    let source_revision = store
        .save_source(id, &[file("index.ts", contents)])
        .unwrap();
    store
        .stage_build(
            id,
            &Build {
                source_revision,
                runtime: "fixture".into(),
                artifact: contents.into(),
                manifest: serde_json::json!({"migrations":migrations}),
            },
        )
        .unwrap()
}

const NOTES: &str =
    "CREATE TABLE notes(id INTEGER PRIMARY KEY AUTOINCREMENT, text TEXT NOT NULL UNIQUE)";

fn write_note(store: &AppStore, id: &str, version: &Version, note: &str) {
    store
        .with_data(id, &version.digest, |db| {
            db.execute("INSERT INTO notes(text) VALUES (?1)", [note])
        })
        .unwrap();
}

fn number_of_notes(store: &AppStore, id: &str, version: &Version) -> i64 {
    store
        .with_data(id, &version.digest, |db| {
            db.query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        })
        .unwrap()
}

#[test]
fn source_revisions_round_trip_and_exports_refuse_overwrite() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("ledger").unwrap();
    assert!(matches!(
        store.create("ledger"),
        Err(StoreError::AlreadyExists)
    ));
    assert!(store.active("ledger").unwrap().is_none());

    let source = [
        file("assets/data.bin", &[0, 0xff, 0x7f]),
        file("index.ts", b"v1\n"),
    ];
    let reversed = [source[1].clone(), source[0].clone()];
    let first = store.save_source("ledger", &source).unwrap();
    assert_eq!(store.save_source("ledger", &reversed).unwrap(), first);
    let draft = store
        .save_source("ledger", &[file("index.ts", b"v2\n")])
        .unwrap();
    let reopened = profile.store();
    assert_eq!(
        reopened.get("ledger").unwrap().source_revision.as_deref(),
        Some(draft.as_str())
    );
    assert_eq!(reopened.source("ledger", &first).unwrap(), source);

    let export = profile.0.join("export");
    reopened.export_source("ledger", &first, &export).unwrap();
    assert_eq!(
        fs::read(export.join("assets/data.bin")).unwrap(),
        source[0].bytes
    );
    assert_eq!(fs::read(export.join("index.ts")).unwrap(), source[1].bytes);
    assert!(reopened.export_source("ledger", &draft, &export).is_err());
    assert_eq!(fs::read(export.join("index.ts")).unwrap(), b"v1\n");
    assert_eq!(reopened.list().unwrap().len(), 1);
}

#[test]
fn staging_is_bounded_and_retains_every_built_revision() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("notes").unwrap();
    let first = stage(&store, "notes", b"retained", &[]);
    for n in 0..10 {
        store
            .save_source("notes", &[file("index.ts", &[n])])
            .unwrap();
    }
    let db = store.app("notes").unwrap();
    for table in ["__runtap_sources", "__runtap_files"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            4
        );
    }
    assert_eq!(
        store.source("notes", &first.source_revision).unwrap(),
        [file("index.ts", b"retained")]
    );
}

#[test]
fn source_paths_and_database_paths_stay_inside_their_roots() {
    let profile = Profile::new();
    let store = profile.store();
    assert!(matches!(
        store.create("../other"),
        Err(StoreError::Invalid("app ID"))
    ));
    store.create("ledger").unwrap();

    for path in [
        "../secret",
        "/absolute",
        "dir//name",
        "./index.ts",
        "dir\\secret",
        "a\0b",
    ] {
        assert!(matches!(
            store.save_source("ledger", &[file(path, b"content")]),
            Err(StoreError::Invalid("source path"))
        ));
    }
    for paths in [
        ["assets", "assets/file"],
        ["README", "readme"],
        ["Data/item", "data"],
    ] {
        assert!(
            store
                .save_source("ledger", &[file(paths[0], b"a"), file(paths[1], b"b")])
                .is_err()
        );
    }
    assert!(matches!(
        store.save_source("ledger", &[file("Assets/a", b"a"), file("assets/b", b"b")]),
        Err(StoreError::Invalid("conflicting source directory spelling"))
    ));
    assert!(store.get("ledger").unwrap().source_revision.is_none());

    #[cfg(unix)]
    {
        let link = store.root.join("alias.sqlite3");
        std::os::unix::fs::symlink(store.root.join("ledger.sqlite3"), &link).unwrap();
        assert!(matches!(
            store.get("alias"),
            Err(StoreError::Invalid("app database"))
        ));
        assert!(matches!(
            store.create("alias"),
            Err(StoreError::Invalid("app database"))
        ));
    }
}

#[test]
fn incomplete_creation_can_retry_without_creating_a_second_app() {
    let profile = Profile::new();
    let store = profile.store();
    fs::File::create(store.root.join("ledger.sqlite3")).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(matches!(
        store.get("ledger"),
        Err(StoreError::NotFound("app"))
    ));
    store.create("ledger").unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn staged_artifact_is_durable_and_failed_migrations_keep_the_previous_release() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("ledger").unwrap();
    let first = stage(&store, "ledger", b"release1", &[NOTES]);
    assert!(store.active("ledger").unwrap().is_none());
    let reopened = profile.store();
    assert_eq!(
        reopened.build("ledger", &first.digest).unwrap().artifact,
        b"release1"
    );
    assert_eq!(reopened.activate("ledger", &first.digest).unwrap(), first);
    write_note(&reopened, "ledger", &first, "still here");

    let broken = stage(
        &reopened,
        "ledger",
        b"broken",
        &[
            NOTES,
            "CREATE TABLE partial(x INTEGER)",
            "INSERT INTO missing VALUES (1)",
        ],
    );
    let failure = reopened.activate("ledger", &broken.digest).unwrap_err();
    assert!(matches!(failure, StoreError::Migration { number: 3, .. }));
    let response = crate::service::api::ApiError::from(failure);
    assert_eq!(response.0, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(response.1.contains("migration"));
    assert!(!response.1.contains("missing"));
    let after_failure = profile.store();
    assert_eq!(after_failure.active("ledger").unwrap(), Some(first.clone()));
    assert_eq!(number_of_notes(&after_failure, "ledger", &first), 1);
    assert!(
        after_failure
            .with_data("ledger", &first.digest, |db| {
                db.query_row("SELECT count(*) FROM partial", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .is_err()
    );

    let good = stage(
        &after_failure,
        "ledger",
        b"release2",
        &[NOTES, "CREATE TABLE partial(x INTEGER)"],
    );
    after_failure.activate("ledger", &good.digest).unwrap();
    assert_eq!(number_of_notes(&after_failure, "ledger", &good), 1);
}

#[test]
fn staged_manifest_and_artifact_have_one_digest() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("notes").unwrap();
    let first = stage(&store, "notes", b"fixture", &[NOTES]);
    store.activate("notes", &first.digest).unwrap();
    let mut build = store.build("notes", &first.digest).unwrap();
    build.manifest["name"] = serde_json::json!("Next release");
    let second = store.stage_build("notes", &build).unwrap();
    assert_ne!(first.digest, second.digest);
    assert_eq!(
        store.manifest("notes", &second.digest).unwrap(),
        build.manifest
    );
    store
        .app("notes")
        .unwrap()
        .execute(
            "UPDATE __runtap_builds SET manifest='{}' WHERE digest=?1",
            [&second.digest],
        )
        .unwrap();
    assert!(matches!(
        store.build("notes", &second.digest),
        Err(StoreError::Invalid("build digest"))
    ));
    assert!(matches!(
        store.activate("notes", &second.digest),
        Err(StoreError::Invalid("build digest"))
    ));
    assert_eq!(store.active("notes").unwrap(), Some(first));
}

#[test]
fn retained_versions_preserve_records_when_schema_history_matches() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("ledger").unwrap();
    let first = stage(&store, "ledger", b"release1", &[NOTES]);
    let second = stage(&store, "ledger", b"release2", &[NOTES]);
    assert_ne!(first.digest, second.digest);
    store.activate("ledger", &second.digest).unwrap();
    write_note(&store, "ledger", &second, "preserve");
    assert_eq!(store.activate("ledger", &first.digest).unwrap(), first);
    assert_eq!(number_of_notes(&store, "ledger", &first), 1);
    assert!(matches!(
        store.with_data("ledger", &second.digest, |_| Ok(())),
        Err(StoreError::StaleVersion)
    ));

    let forward = stage(
        &store,
        "ledger",
        b"release3",
        &[
            NOTES,
            "ALTER TABLE notes ADD COLUMN tag TEXT; CREATE INDEX notes_tags ON notes(tag)",
        ],
    );
    store.activate("ledger", &forward.digest).unwrap();
    assert!(matches!(
        store.activate("ledger", &first.digest),
        Err(StoreError::IncompatibleMigrations)
    ));
    assert_eq!(store.active("ledger").unwrap(), Some(forward.clone()));
    assert_eq!(number_of_notes(&store, "ledger", &forward), 1);
}

#[test]
fn app_data_is_scoped_and_sql_cannot_change_host_metadata_or_transaction() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("alpha").unwrap();
    store.create("beta").unwrap();
    let alpha = stage(&store, "alpha", b"alpha version", &[NOTES]);
    let beta = stage(&store, "beta", b"beta version", &[NOTES]);
    store.activate("alpha", &alpha.digest).unwrap();
    store.activate("beta", &beta.digest).unwrap();
    write_note(&store, "alpha", &alpha, "only alpha");
    assert_eq!(number_of_notes(&store, "alpha", &alpha), 1);
    assert_eq!(number_of_notes(&store, "beta", &beta), 0);
    for sql in [
        "SELECT * FROM __RUNTAP_APP",
        "SELECT * FROM sqlite_schema",
        "SELECT * FROM dbstat",
        "PRAGMA journal_mode",
        "ATTACH DATABASE ':memory:' AS other",
        "COMMIT",
        "CREATE TABLE runtime_ddl(x)",
        "SELECT load_extension('unavailable')",
    ] {
        assert!(
            store
                .with_data("alpha", &alpha.digest, |db| db.prepare(sql).map(|_| ()))
                .is_err(),
            "{sql}"
        );
    }
    assert!(
        store
            .with_data("alpha", &alpha.digest, |db| {
                db.query_row("SELECT length(zeroblob(17000000))", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .is_err()
    );
    assert_eq!(store.active("alpha").unwrap(), Some(alpha));
    assert_eq!(store.active("beta").unwrap(), Some(beta));
}

#[test]
fn migration_cannot_commit_early_and_disclose_app_metadata() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("ledger").unwrap();
    let first = stage(&store, "ledger", b"public", &[NOTES]);
    store.activate("ledger", &first.digest).unwrap();
    for sql in [
        "CREATE TABLE early(x); COMMIT",
        "CREATE TABLE exposed AS SELECT * FROM __runtap_app",
        "CREATE TABLE __runtap_shadow(x)",
        "ATTACH DATABASE ':memory:' AS other",
    ] {
        let migration = stage(&store, "ledger", sql.as_bytes(), &[NOTES, sql]);
        assert!(
            store.activate("ledger", &migration.digest).is_err(),
            "{sql}"
        );
    }
    let protected = stage(
        &store,
        "ledger",
        b"protected target",
        &[
            NOTES,
            "CREATE TABLE pending (x INTEGER); ALTER TABLE pending RENAME TO __runtap_reserved",
        ],
    );
    assert!(matches!(
        store.activate("ledger", &protected.digest),
        Err(StoreError::Invalid("migration storage namespace"))
    ));
    let forbidden_fk = stage(
        &store,
        "ledger",
        b"host reference",
        &[
            NOTES,
            "CREATE TABLE private_reference(id TEXT REFERENCES __runtap_app(source_revision))",
        ],
    );
    assert!(matches!(
        store.activate("ledger", &forbidden_fk.digest),
        Err(StoreError::Invalid("migration foreign key target"))
    ));
    let allowed_fk = stage(
        &store,
        "ledger",
        b"app reference",
        &[
            NOTES,
            "CREATE TABLE app_reference(note_id INTEGER REFERENCES notes(id))",
        ],
    );
    store.activate("ledger", &allowed_fk.digest).unwrap();
    assert_eq!(store.active("ledger").unwrap(), Some(allowed_fk.clone()));
    assert!(
        store
            .with_data("ledger", &allowed_fk.digest, |db| db
                .prepare("SELECT * FROM early")
                .map(|_| ()))
            .is_err()
    );
}

#[test]
fn data_write_holds_the_version_stable_until_it_commits() {
    let profile = Profile::new();
    let store = profile.store();
    store.create("ledger").unwrap();
    let first = stage(&store, "ledger", b"base", &[NOTES]);
    let second = stage(&store, "ledger", b"next", &[NOTES]);
    store.activate("ledger", &first.digest).unwrap();
    let (writer_started, started) = mpsc::channel();
    let (release_writer, wait) = mpsc::channel();
    let (activated, finished) = mpsc::channel();
    thread::scope(|s| {
        let store = &store;
        let first = &first;
        s.spawn(move || {
            store
                .with_data("ledger", &first.digest, |db| {
                    db.execute(
                        "INSERT INTO notes(text) VALUES ('write before activation')",
                        [],
                    )?;
                    writer_started.send(()).unwrap();
                    wait.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        s.spawn(|| {
            let result = store.activate("ledger", &second.digest);
            activated.send(result).unwrap();
        });
        let result = finished.recv_timeout(Duration::from_millis(100));
        release_writer.send(()).unwrap();
        assert!(matches!(result, Err(mpsc::RecvTimeoutError::Timeout)));
        assert_eq!(
            finished
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap(),
            second
        );
    });
    assert_eq!(number_of_notes(&store, "ledger", &second), 1);
}

#[test]
fn activation_child() {
    let Some(path) = env::var_os("RUNTAP_ACTIVATION_CHILD_PROFILE") else {
        return;
    };
    let path = PathBuf::from(path);
    let store = AppStore::open(&path).unwrap();
    let digest = env::var("RUNTAP_ACTIVATION_CHILD_DIGEST").unwrap();
    let mut db = store.app("ledger").unwrap();
    let gate = sql::Gate::install(&mut db).unwrap();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let publish_marker = |name| {
        let pending = path.join(".activation-marker");
        fs::write(&pending, &digest).unwrap();
        fs::rename(pending, path.join(name)).unwrap();
    };
    stage_activation(&tx, &gate, &digest).unwrap();
    publish_marker("before-commit");
    if env::var_os("RUNTAP_ACTIVATION_CHILD_COMMIT").is_some() {
        tx.commit().unwrap();
        publish_marker("after-commit");
    }
    loop {
        thread::park();
    }
}

#[test]
fn kill_during_and_after_activation_leaves_a_coherent_version() {
    for commit in [false, true] {
        let profile = Profile::new();
        let store = profile.store();
        store.create("ledger").unwrap();
        let first = stage(&store, "ledger", b"base", &[NOTES]);
        store.activate("ledger", &first.digest).unwrap();
        let next = stage(
            &store,
            "ledger",
            b"next",
            &[NOTES, "CREATE TABLE migrated(flag INTEGER)"],
        );
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "apps::tests::activation_child"])
            .env("RUNTAP_ACTIVATION_CHILD_PROFILE", &profile.0)
            .env("RUNTAP_ACTIVATION_CHILD_DIGEST", &next.digest);
        if commit {
            command.env("RUNTAP_ACTIVATION_CHILD_COMMIT", "1");
        } else {
            command.env_remove("RUNTAP_ACTIVATION_CHILD_COMMIT");
        }
        let mut child = command.spawn().unwrap();
        let expected = profile.0.join(if commit {
            "after-commit"
        } else {
            "before-commit"
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !expected.exists() && Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                panic!("activation subprocess exited before publishing its marker");
            }
            thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        assert_eq!(fs::read_to_string(expected).unwrap(), next.digest);

        let reopened = profile.store();
        let expected = if commit { next } else { first };
        assert_eq!(reopened.active("ledger").unwrap(), Some(expected.clone()));
        let table_present = reopened
            .with_data("ledger", &expected.digest, |db| {
                db.query_row("SELECT count(*) FROM migrated", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .is_ok();
        assert_eq!(table_present, commit);
    }
}
