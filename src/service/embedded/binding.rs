//! One immutable fixture per private profile. A lost or revoked row never reseeds on restart.
use super::{CATALOG, Profile, Result, TOOL};
use crate::{
    access::{Vault, digest, random_secret},
    sqlite,
};
use axum::http::StatusCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Binding {
    pub installation: String,
    pub owner: String,
    pub binding: String,
    pub generation: u32,
    pub expires: u64,
    token_hash: String,
}

type Decision<T> = std::result::Result<T, StatusCode>;

pub(super) struct Store {
    pub binding: Binding,
    path: PathBuf,
    inode: (u64, u64),
    db: Mutex<rusqlite::Connection>,
    vault: Vault,
    identity: String,
}

impl Store {
    pub fn open(profile: &Profile) -> Result<Self> {
        let key = super::super::configured_key(None, true)?.ok_or("Missing vault key")?;
        let seed = std::env::var_os("RUNTAP_FIXTURE_FILE").ok_or("Missing fixture file")?;
        let binding: Binding =
            serde_json::from_slice(&fs::read(seed)?).map_err(|_| "Invalid fixture")?;
        for value in [
            &binding.installation,
            &binding.owner,
            &binding.binding,
            &binding.token_hash,
        ] {
            if value.len() != 64
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err("Invalid fixture identity".into());
            }
        }
        if binding.generation == 0 {
            return Err("Invalid fixture generation".into());
        }
        let identity = serde_json::to_string(&(
            "embedded-mcp-v1",
            CATALOG,
            TOOL,
            "linear",
            "fixture-account",
            &binding,
        ))?;
        let path = profile.dir().join("embedded.sqlite");
        let marker = format!("embedded-fixture/1\n{}", binding.installation);
        let file = profile.dir().join("instance-mode");
        let fresh = !file.try_exists()?;
        let vault = Vault::embedded(key);
        if !fresh && fs::read_to_string(&file)? != marker {
            return Err("Wrong fixture profile".into());
        }
        if fresh && !path.try_exists()? {
            if profile.read_mode()?.is_some() {
                return Err("Use a new fixture profile".into());
            }
            // Publish the committed DB before its mode marker. On interruption,
            // reopen only that exact DB. Never seed over a missing or revoked row.
            let stage = tempfile::NamedTempFile::new_in(profile.dir())?;
            let mut db = sqlite::connect(stage.path(), false)?;
            let tx = db.transaction()?;
            tx.execute_batch("CREATE TABLE binding(id INTEGER PRIMARY KEY CHECK(id=1),identity TEXT NOT NULL,revoked INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE credential(id INTEGER PRIMARY KEY REFERENCES binding(id),sealed BLOB NOT NULL);")?;

            let secret = Zeroizing::new(random_secret()?);
            let sealed = vault.seal_blob(identity.as_bytes(), secret.as_bytes())?;
            tx.execute("INSERT INTO binding(id,identity) VALUES(1,?)", [&identity])?;
            tx.execute("INSERT INTO credential VALUES(1,?)", [sealed])?;
            tx.commit()?;
            drop(db);
            stage.persist_noclobber(&path)?;
        }
        let db = sqlite::connect(&path, false)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        let meta = path.symlink_metadata()?;
        let store = Self {
            db: Mutex::new(db),
            inode: (meta.dev(), meta.ino()),
            binding,
            path,
            vault,
            identity,
        };
        store.resolve().map_err(
            |_| "Fixture expired, changed, or unavailable. Check the original binding and vault.",
        )?;
        if fresh {
            profile.write_durable("instance-mode", marker.as_bytes())?;
        }
        Ok(store)
    }

    pub fn authorize(&self, token: &str, owner: &str) -> Decision<()> {
        let matches = self.binding.owner.as_bytes().ct_eq(owner.as_bytes())
            & self
                .binding
                .token_hash
                .as_bytes()
                .ct_eq(hex::encode(digest(token.as_bytes())).as_bytes());
        if !bool::from(matches) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        self.confirm()
    }

    pub fn confirm(&self) -> Decision<()> {
        self.check(false).map(drop)
    }
    pub fn resolve(&self) -> Decision<Zeroizing<Vec<u8>>> {
        let sealed = self.check(true)?;
        self.vault
            .open_blob(self.identity.as_bytes(), &sealed)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
    fn check(&self, credential: bool) -> Decision<Vec<u8>> {
        // Pin the open file. A missing or replaced store must not authorize from an old inode.
        let unavailable = StatusCode::SERVICE_UNAVAILABLE;
        let meta = self.path.symlink_metadata().map_err(|_| unavailable)?;
        if (meta.dev(), meta.ino()) != self.inode {
            return Err(unavailable);
        }
        // One indexed lookup. Never hold the lock across an await.
        let db = self.db.lock().map_err(|_| unavailable)?;
        let row = db
            .prepare_cached(
                "SELECT CASE WHEN ? THEN sealed ELSE x'' END
            FROM binding JOIN credential USING(id) WHERE id=1 AND revoked=0 AND identity=?",
            )
            .map_err(|_| unavailable)?
            .query_row(params![credential, self.identity], |r| r.get(0))
            .optional()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .as_secs()
            >= self.binding.expires
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(row)
    }
}
