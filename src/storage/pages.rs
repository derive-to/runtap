//! A shared lock pins a repeatable-read snapshot. A writer also locks the
//! database row. Dirty blocks and the file length commit together at xSync.
//! An interrupted transaction never replaces the last committed pages.
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    path::Path,
    sync::Arc,
    time::Duration,
};

use sqlite_vfs::{DatabaseHandle, LockKind, OpenAccess, OpenKind, OpenOptions, Vfs, WalDisabled};
use tokio_postgres::{GenericClient, error::SqlState};

use super::{BLOCK, Client, Store, failure, wait};

type Blocks = BTreeMap<i64, Vec<u8>>;

pub(super) async fn put(
    db: &impl GenericClient,
    id: i64,
    indexes: &[i64],
    data: &[Vec<u8>],
) -> io::Result<()> {
    db.execute(
        "INSERT INTO runtap.pages(database_id,block,data)
        SELECT $1,n,v FROM unnest($2::bigint[], $3::bytea[]) AS p(n,v)
        ON CONFLICT(database_id,block) DO UPDATE SET data=excluded.data",
        &[&id, &indexes, &data],
    )
    .await
    .map_err(failure)?;
    Ok(())
}

pub(crate) struct File {
    store: Store,
    id: i64,
    bytes: u64,
    readable: u64,
    lock: LockKind,
    client: Option<Client>,
    cache: Blocks,
    dirty: Blocks,
    readonly: bool,
    stale: bool,
    image: Option<Arc<super::host::Image>>,
}

impl Vfs for Store {
    type Handle = File;

    fn open(&self, db: &str, opts: OpenOptions) -> io::Result<File> {
        let name = self.name(Path::new(db)).ok_or_else(|| failure("path"))?;
        if opts.kind != OpenKind::MainDb {
            return Err(failure("sidecar"));
        }
        let row = wait(async {
            let db = self.client().await?;
            if matches!(opts.access, OpenAccess::Create | OpenAccess::CreateNew) {
                let n = db
                    .execute(
                        "INSERT INTO runtap.databases(profile,name) VALUES($1,$2)
                    ON CONFLICT(profile,name) DO NOTHING",
                        &[&self.profile, &name],
                    )
                    .await
                    .map_err(failure)?;
                if n == 0 && opts.access == OpenAccess::CreateNew {
                    return Err(ErrorKind::AlreadyExists.into());
                }
            }
            db.query_opt(
                "SELECT id, bytes FROM runtap.databases WHERE profile=$1 AND name=$2",
                &[&self.profile, &name],
            )
            .await
            .map_err(failure)?
            .ok_or_else(|| ErrorKind::NotFound.into())
        })?;
        let bytes = row.get::<_, i64>(1) as u64;
        let mut file = File {
            store: self.clone(),
            id: row.get(0),
            bytes,
            readable: bytes,
            lock: LockKind::None,
            client: None,
            cache: Blocks::new(),
            dirty: Blocks::new(),
            readonly: opts.access == OpenAccess::Read,
            stale: false,
            image: None,
        };
        if name == "host.sqlite" {
            file.begin()?;
            file.rollback()?;
        }
        Ok(file)
    }

    fn exists(&self, db: &str) -> io::Result<bool> {
        self.exists(Path::new(db))
    }
    fn delete(&self, _: &str) -> io::Result<()> {
        Err(ErrorKind::PermissionDenied.into())
    }
    fn temporary_name(&self) -> String {
        String::new()
    }
    fn random(&self, buf: &mut [i8]) {
        let mut data = vec![0; buf.len()];
        if getrandom::fill(&mut data).is_err() {
            std::process::abort()
        }
        for (b, r) in buf.iter_mut().zip(data) {
            *b = r as i8
        }
    }
    fn sleep(&self, duration: Duration) -> Duration {
        std::thread::sleep(duration);
        duration
    }
}

impl File {
    fn begin(&mut self) -> io::Result<()> {
        let (client, bytes, image) = wait(async {
            let client = self.store.client().await?;
            let start = async {
                client
                    .batch_execute(
                        "BEGIN ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout='10s'",
                    )
                    .await?;
                client
                    .query_one(
                        "SELECT bytes,host_revision,name FROM runtap.databases WHERE id=$1",
                        &[&self.id],
                    )
                    .await
            }
            .await;
            match start {
                Ok(row) => {
                    let mut bytes = row.get::<_, i64>(0) as u64;
                    let mut image = None;
                    if row.get::<_, &str>(2) == "host.sqlite" {
                        let result = match row.get::<_, Option<i64>>(1) {
                            Some(revision) => {
                                self.store
                                    .host
                                    .image(&client, &self.store.profile, revision)
                                    .await
                            }
                            None => Err(failure("Missing host configuration")),
                        };
                        match result {
                            Ok(state) => {
                                bytes = state.data.len() as u64;
                                image = Some(state);
                            }
                            Err(err) => {
                                drop(Client::take(client));
                                return Err(err);
                            }
                        }
                    }
                    Ok((client, bytes, image))
                }
                Err(err) => {
                    drop(Client::take(client));
                    Err(failure(err))
                }
            }
        })?;
        self.image = image;
        self.client = Some(client);
        self.bytes = bytes;
        self.readable = bytes;
        self.cache.clear();
        self.stale = false;
        self.lock = LockKind::Shared;
        Ok(())
    }

    fn writable(&self) -> io::Result<()> {
        if self.readonly || self.lock != LockKind::Exclusive || self.client.is_none() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn block(&mut self, n: i64) -> io::Result<&[u8]> {
        if let Some(data) = self.dirty.get(&n) {
            return Ok(data);
        }
        if let Some(image) = &self.image {
            let start = n as usize * BLOCK;
            return image
                .data
                .get(start..start + BLOCK)
                .ok_or_else(|| ErrorKind::InvalidData.into());
        }
        if !self.cache.contains_key(&n) {
            if self.cache.len() >= 128 {
                self.cache.clear()
            }
            // SQLite probes the header before taking its first shared lock.
            let rows = wait(async {
                let temporary;
                let db = match self.client.as_ref() {
                    Some(c) => c,
                    None => {
                        temporary = self.store.client().await?;
                        &temporary
                    }
                };
                db.query(
                    "SELECT block,data FROM runtap.pages
                    WHERE database_id=$1 AND block >= $2 AND block < $2+16",
                    &[&self.id, &n],
                )
                .await
                .map_err(failure)
            })?;
            for row in rows {
                let index: i64 = row.get(0);
                let mut data: Vec<u8> = row.get(1);
                if data.len() != BLOCK {
                    return Err(ErrorKind::InvalidData.into());
                }
                let used = self
                    .readable
                    .saturating_sub(index as u64 * BLOCK as u64)
                    .min(BLOCK as u64);
                data[used as usize..].fill(0);
                self.cache.insert(index, data);
            }
        }
        self.cache
            .get(&n)
            .map(Vec::as_slice)
            .ok_or_else(|| ErrorKind::InvalidData.into())
    }

    fn rollback(&mut self) -> io::Result<()> {
        self.cache.clear();
        self.dirty.clear();
        self.lock = LockKind::None;
        if let Some(db) = self.client.take()
            && let Err(e) = wait(async { db.batch_execute("ROLLBACK").await.map_err(failure) })
        {
            drop(Client::take(db));
            return Err(e);
        }
        Ok(())
    }
}

impl DatabaseHandle for File {
    type WalIndex = WalDisabled;
    fn size(&self) -> io::Result<u64> {
        Ok(self.bytes)
    }
    fn read_exact_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        buf.fill(0);
        let count = self.bytes.saturating_sub(offset).min(buf.len() as u64) as usize;
        let mut pos = 0;
        while pos < count {
            let at = offset + pos as u64;
            let n = (at / BLOCK as u64) as i64;
            let start = at as usize % BLOCK;
            let len = (BLOCK - start).min(count - pos);
            if at < self.readable || self.dirty.contains_key(&n) {
                buf[pos..pos + len].copy_from_slice(&self.block(n)?[start..start + len]);
            }
            pos += len;
        }
        if count != buf.len() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
    fn write_all_at(&mut self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.writable()?;
        let mut pos = 0;
        while pos < buf.len() {
            let at = offset + pos as u64;
            let n = (at / BLOCK as u64) as i64;
            let start = at as usize % BLOCK;
            let len = (BLOCK - start).min(buf.len() - pos);
            if !self.dirty.contains_key(&n) {
                let page = if len != BLOCK && (n as u64) * (BLOCK as u64) < self.readable {
                    self.block(n)?.to_vec()
                } else {
                    vec![0; BLOCK]
                };
                self.dirty.insert(n, page);
            }
            self.dirty.get_mut(&n).unwrap()[start..start + len]
                .copy_from_slice(&buf[pos..pos + len]);
            pos += len;
        }
        self.bytes = self.bytes.max(offset + buf.len() as u64);
        Ok(())
    }
    fn set_len(&mut self, size: u64) -> io::Result<()> {
        self.writable()?;
        self.dirty.split_off(&(size.div_ceil(BLOCK as u64) as i64));
        self.cache.clear();
        self.readable = self.readable.min(size);
        self.bytes = size;
        let start = size as usize % BLOCK;
        if start != 0
            && let Some(last) = self.dirty.get_mut(&((size / BLOCK as u64) as i64))
        {
            last[start..].fill(0);
        }
        Ok(())
    }
    fn sync(&mut self, _: bool) -> io::Result<()> {
        if self.dirty.is_empty() && self.readable == self.bytes {
            return Ok(());
        }
        self.writable()?;
        let db = self.client.take().ok_or_else(|| failure("transaction"))?;
        let result = wait(async {
            if let Some(image) = &self.image {
                let mut data = image.data.clone();
                data.truncate(self.readable as usize);
                data.resize(self.bytes as usize, 0);
                for (n, block) in std::mem::take(&mut self.dirty) {
                    let offset = n as usize * BLOCK;
                    data.get_mut(offset..offset + BLOCK)
                        .ok_or_else(|| failure("host page"))?
                        .copy_from_slice(&block);
                }
                let next = self
                    .store
                    .host
                    .commit(&db, &self.store.profile, self.id, image, data)
                    .await?;
                db.batch_execute("COMMIT").await.map_err(failure)?;
                self.store.host.remember(next.clone());
                self.image = Some(next);
                return Ok(());
            }
            let size = self.bytes as i64;
            db.execute(
                "DELETE FROM runtap.pages WHERE database_id=$1 AND block >= $2",
                &[&self.id, &(self.readable.div_ceil(BLOCK as u64) as i64)],
            )
            .await
            .map_err(failure)?;
            let mut iter = std::mem::take(&mut self.dirty).into_iter();
            loop {
                let (indexes, data): (Vec<_>, Vec<_>) = iter.by_ref().take(128).unzip();
                if indexes.is_empty() {
                    break;
                }
                put(&**db, self.id, &indexes, &data).await?;
            }
            let row = db
                .query_one(
                    "UPDATE runtap.databases SET bytes=$2 WHERE id=$1 RETURNING reporting",
                    &[&self.id, &size],
                )
                .await
                .map_err(failure)?;
            if let Some(config) = row.get::<_, Option<&str>>(0) {
                super::tables::refresh(&**db, self.id, size, config).await?;
            }
            db.batch_execute("COMMIT").await.map_err(failure)
        });
        if result.is_err() {
            drop(Client::take(db));
        }
        self.cache.clear();
        self.readable = self.bytes;
        result
    }
    fn lock(&mut self, level: LockKind) -> io::Result<bool> {
        if self.lock == LockKind::None {
            self.begin()?
        }
        if level > LockKind::Shared && self.lock == LockKind::Shared {
            if self.stale {
                return Ok(false);
            }
            if self.readonly {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let db = self.client.as_ref().ok_or_else(|| failure("transaction"))?;
            let acquired = wait(async {
                match db
                    .query_opt(
                        "SELECT id FROM runtap.databases WHERE id=$1 FOR UPDATE SKIP LOCKED",
                        &[&self.id],
                    )
                    .await
                {
                    Ok(row) => Ok(row.is_some()),
                    Err(e) if e.code() == Some(&SqlState::T_R_SERIALIZATION_FAILURE) => {
                        self.stale = true;
                        Ok(false)
                    }
                    Err(e) => Err(failure(e)),
                }
            })?;
            if !acquired {
                return Ok(false);
            }
        }
        self.lock = level;
        Ok(true)
    }
    fn unlock(&mut self, level: LockKind) -> io::Result<bool> {
        if level == LockKind::None {
            self.rollback()?
        } else if self.lock != level {
            self.rollback()?;
            self.begin()?;
        }
        Ok(true)
    }
    fn reserved(&mut self) -> io::Result<bool> {
        Ok(self.lock >= LockKind::Reserved)
    }
    fn current_lock(&self) -> io::Result<LockKind> {
        Ok(self.lock)
    }
    fn wal_index(&self, _: bool) -> io::Result<WalDisabled> {
        Err(ErrorKind::Unsupported.into())
    }
}
impl Drop for File {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            drop(Client::take(client))
        }
    }
}
