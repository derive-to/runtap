//! One daemon serves one profile. Postgres stores native host configuration
//! and durable app pages. Standalone profiles keep their existing SQLite files.
mod host;
mod pages;
pub(crate) mod tables;

use std::{
    env, fs,
    future::Future,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

use deadpool_postgres::{Client, Manager, Pool};
use rusqlite::{Connection, OpenFlags};
use tokio::runtime::Runtime;
use tokio_postgres::Config;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::service::{Profile, Result};

const MARKER: &str = "postgres-profile";
const VFS: &str = "runtap-postgres";
const BLOCK: usize = 4096;
const HOST: [&str; 4] = [
    "host.sqlite",
    "activity.sqlite",
    "jobs.sqlite",
    "events.sqlite",
];

static POSTGRES: OnceLock<Store> = OnceLock::new();

#[derive(Clone)]
pub(crate) struct Store {
    root: PathBuf,
    profile: String,
    pool: Pool,
    host: Arc<host::Host>,
}

fn failure(_: impl std::fmt::Display) -> io::Error {
    io::Error::other(
        "Runtap Postgres operation failed. Check connectivity, permissions and schema.",
    )
}

// SQLite callbacks are synchronous, including callbacks entered from Tokio.
// Keep the connection driver on its own runtime so it can make progress.
fn wait<T>(future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    static DRIVER: OnceLock<Runtime> = OnceLock::new();
    let driver = DRIVER.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("Postgres I/O runtime")
    });
    let _enter = driver.enter();
    futures::executor::block_on(future)
}

pub(crate) fn for_path(path: &Path) -> Option<&'static Store> {
    POSTGRES.get().filter(|s| s.name(path).is_some())
}

pub(crate) fn for_apps(root: &Path) -> Option<&'static Store> {
    POSTGRES.get().filter(|s| root == s.root.join("apps"))
}

pub(crate) fn open_profile(path: &Path) -> rusqlite::Result<Connection> {
    open(path, OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW)
}

pub(crate) fn open(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    if for_path(path).is_none() {
        return Connection::open_with_flags(path, flags);
    }
    let db = Connection::open_with_flags_and_vfs(path, flags, VFS)?;
    // The Postgres transaction replaces the persistent journal. SQLite must
    // not write pages before commit or use WAL sidecars on this backend.
    db.execute_batch(
        "PRAGMA journal_mode=MEMORY; PRAGMA temp_store=MEMORY;
        PRAGMA synchronous=FULL; PRAGMA cache_spill=OFF;",
    )?;
    Ok(db)
}

pub(crate) fn journal(db: &Connection) -> rusqlite::Result<()> {
    if db.path().is_some_and(|p| for_path(Path::new(p)).is_some()) {
        return Ok(());
    }
    db.pragma_update(None, "journal_mode", "WAL")
}

impl Store {
    fn name<'a>(&self, path: &'a Path) -> Option<&'a str> {
        let name = path.strip_prefix(&self.root).ok()?.to_str()?;
        if HOST.contains(&name) {
            return Some(name);
        }
        let app = name.strip_prefix("apps/")?.strip_suffix(".sqlite3")?;
        crate::apps::valid_app_id(app).then_some(name)
    }

    async fn client(&self) -> io::Result<Client> {
        tokio::time::timeout(Duration::from_secs(6), self.pool.get())
            .await
            .map_err(failure)?
            .map_err(failure)
    }

    fn init(root: &Path, profile: String, url: &str) -> Result<Self> {
        let mut config = url
            .parse::<Config>()
            .map_err(|_| "Invalid RUNTAP_DATABASE_URL")?;
        config
            .connect_timeout(Duration::from_secs(5))
            .application_name("runtap");
        if config.get_ssl_mode() == tokio_postgres::config::SslMode::Prefer {
            config.ssl_mode(tokio_postgres::config::SslMode::Require);
        }
        let manager = Manager::new(config, MakeRustlsConnect::with_webpki_roots());
        let pool = Pool::builder(manager)
            .max_size(12)
            .build()
            .map_err(failure)?;
        Ok(Self {
            root: root.to_owned(),
            profile,
            pool,
            host: Arc::new(host::Host::new()?),
        })
    }

    pub(crate) fn exists(&self, path: &Path) -> io::Result<bool> {
        let Some(name) = self.name(path) else {
            return Ok(false);
        };
        wait(async {
            Ok(self
                .client()
                .await?
                .query_opt(
                    "SELECT 1 FROM runtap.databases WHERE profile=$1 AND name=$2",
                    &[&self.profile, &name],
                )
                .await
                .map_err(failure)?
                .is_some())
        })
    }

    pub(crate) fn apps(&self) -> io::Result<Vec<String>> {
        wait(async {
            let rows=self.client().await?.query(
                "SELECT name FROM runtap.databases WHERE profile=$1 AND name LIKE 'apps/%' ORDER BY name",
                &[&self.profile]).await.map_err(failure)?;
            Ok(rows
                .iter()
                .filter_map(|r| {
                    let id = r
                        .get::<_, &str>(0)
                        .strip_prefix("apps/")?
                        .strip_suffix(".sqlite3")?;
                    crate::apps::valid_app_id(id).then(|| id.to_owned())
                })
                .collect())
        })
    }

    pub(crate) fn remove(&self, path: &Path, stage: Option<&str>) -> io::Result<()> {
        let name = self.name(path).ok_or_else(|| failure("path"))?;
        wait(async {
            let mut db = self.client().await?;
            let tx = db.transaction().await.map_err(failure)?;
            if let Some(row) = tx
                .query_opt(
                    "DELETE FROM runtap.databases
                WHERE profile=$1 AND name=$2 AND ($3::text IS NULL OR stage=$3)
                RETURNING id, reporting",
                    &[&self.profile, &name, &stage],
                )
                .await
                .map_err(failure)?
            {
                tables::clear(&*tx, row.get(0), row.get(1)).await?;
            }
            tx.commit().await.map_err(failure)
        })
    }

    pub(crate) fn publish(&self, path: &Path, source: &Path, stage: &str) -> io::Result<bool> {
        let name = self.name(path).ok_or_else(|| failure("path"))?;
        wait(async {
            let mut db = self.client().await?;
            let tx = db.transaction().await.map_err(failure)?;
            if !self.import(&tx, name, source, Some(stage)).await? {
                return Ok(false);
            }
            tx.commit().await.map_err(failure)?;
            Ok(true)
        })
    }

    async fn import(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        name: &str,
        path: &Path,
        stage: Option<&str>,
    ) -> io::Result<bool> {
        let mut file = fs::File::open(path)?;
        let size = file.metadata()?.len() as i64;
        let Some(row) = tx
            .query_opt(
                "INSERT INTO runtap.databases(profile,name,bytes,stage)
            VALUES($1,$2,$3,$4) ON CONFLICT(profile,name) DO NOTHING RETURNING id",
                &[&self.profile, &name, &size, &stage],
            )
            .await
            .map_err(failure)?
        else {
            return Ok(false);
        };
        let id: i64 = row.get(0);
        let mut remaining = size as usize;
        let mut block = 0_i64;
        while remaining > 0 {
            let mut indexes = Vec::new();
            let mut data = Vec::new();
            while remaining > 0 && data.len() < 128 {
                let mut buf = vec![0_u8; BLOCK];
                let n = remaining.min(BLOCK);
                file.read_exact(&mut buf[..n])?;
                remaining -= n;
                indexes.push(block);
                data.push(buf);
                block += 1;
            }
            pages::put(tx, id, &indexes, &data).await?;
        }
        Ok(true)
    }
}

fn sources(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for name in HOST {
        let path = root.join(name);
        if path.try_exists()? {
            files.push(path)
        }
    }
    let apps = root.join("apps");
    if apps.try_exists()? {
        if !apps.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("Invalid apps directory"));
        }
        for entry in fs::read_dir(apps)? {
            let p = entry?.path();
            if p.extension().is_some_and(|ext| ext == "sqlite3") {
                files.push(p)
            }
        }
    }
    Ok(files)
}

fn snapshot(source: &Path, destination: &Path) -> Result<()> {
    if !source.symlink_metadata()?.is_file() {
        return Err("Expected a regular SQLite database".into());
    }
    let db = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.backup(
        rusqlite::MAIN_DB,
        destination,
        None::<fn(rusqlite::backup::Progress)>,
    )?;
    let copy = Connection::open(destination)?;
    copy.pragma_update(None, "journal_mode", "DELETE")?;
    let result: String = copy.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if result != "ok" {
        return Err("Profile database integrity check failed".into());
    }
    Ok(())
}

// Called with the profile lease before any stores open. Never reopen the
// pre-migration files if a deployment loses or changes its database URL.
pub(crate) fn configure(profile: &Profile, initialize: bool, migrate: bool) -> Result<()> {
    let root = profile.dir();
    let marker = root.join(MARKER);
    let Some(url) = env::var_os("RUNTAP_DATABASE_URL") else {
        if marker.try_exists()? || migrate {
            return Err("This profile requires RUNTAP_DATABASE_URL".into());
        }
        return Ok(());
    };
    let url = url.to_str().ok_or("Invalid RUNTAP_DATABASE_URL")?;
    if !url.starts_with("postgresql://") && !url.starts_with("postgres://") {
        return Err("Expected a Postgres URL in RUNTAP_DATABASE_URL".into());
    }
    let store = if marker.try_exists()? {
        let store = Store::init(root, fs::read_to_string(marker)?, url)?;
        let found = wait(async {
            let mut db = store.client().await?;
            let Some(row) = db
                .query_opt(
                    "SELECT version FROM runtap.profiles WHERE id=$1",
                    &[&store.profile],
                )
                .await
                .map_err(failure)?
            else {
                return Ok(false);
            };
            match row.get::<_, i32>(0) {
                2 => host::check_schema(&mut db).await?,
                1 if initialize => {
                    let tx = db.transaction().await.map_err(failure)?;
                    tx.batch_execute(include_str!("schema.sql"))
                        .await
                        .map_err(failure)?;
                    host::migrate(&store, &tx).await?;
                    tx.commit().await.map_err(failure)?;
                }
                1 => {
                    return Err(io::Error::other(
                        "Start the Runtap host to migrate its configuration.",
                    ));
                }
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        if !found {
            return Err(
                "Postgres does not contain this profile. Restore the matching backup.".into(),
            );
        }
        store
    } else {
        if !initialize {
            return Err("Start the Runtap host before opening this Postgres profile.".into());
        }
        let files = sources(root)?;
        if !files.is_empty() && !migrate {
            return Err(
                "Existing SQLite profile. Stop the host and run runtap migrate-postgres first."
                    .into(),
            );
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(failure)?;
        let store = Store::init(root, hex::encode(bytes), url)?;
        let scratch = tempfile::tempdir_in(root)?;
        let mut copies = Vec::new();
        for file in files {
            let name = store.name(&file).ok_or("Unknown profile database")?;
            let copy = scratch
                .path()
                .join(file.file_name().ok_or("Invalid database path")?);
            snapshot(&file, &copy)?;
            copies.push((name.to_owned(), copy));
        }
        wait(async {
            let mut db = store.client().await?;
            let tx = db.transaction().await.map_err(failure)?;
            tx.batch_execute(include_str!("schema.sql"))
                .await
                .map_err(failure)?;
            tx.execute(
                "INSERT INTO runtap.profiles(id,version) VALUES ($1,1)",
                &[&store.profile],
            )
            .await
            .map_err(failure)?;
            for (name, copy) in copies {
                if !store.import(&tx, &name, &copy, None).await? {
                    return Err(failure("duplicate"));
                }
            }
            host::migrate(&store, &tx).await?;
            tx.commit().await.map_err(failure)
        })?;
        profile.write_durable(MARKER, store.profile.as_bytes())?;
        store
    };
    sqlite_vfs::register(VFS, store.clone(), false).map_err(failure)?;
    POSTGRES
        .set(store)
        .map_err(|_| "A Postgres profile is already open")?;
    Ok(())
}
