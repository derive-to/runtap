//! Postgres owns host state. The existing access engine runs its policies,
//! triggers and transactions over a process-local SQLite image. Each snapshot
//! is rebuilt from typed rows on cold start or a change by another process.
use super::{BLOCK, Store, failure};
use futures::TryStreamExt;
use rusqlite::{
    Connection, MAIN_DB, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};
use tokio_postgres::{Client, GenericClient, Transaction};

fn invalid() -> io::Error {
    io::Error::other("Unsupported Runtap host schema or data")
}

fn template() -> io::Result<Connection> {
    let mut db = Connection::open_in_memory().map_err(failure)?;
    crate::access::initialize(&mut db).map_err(failure)?;
    db.execute_batch(crate::remote::HOST_SCHEMA)
        .map_err(failure)?;
    db.execute_batch(crate::mcp::HOST_SCHEMA).map_err(failure)?;
    Ok(db)
}

struct Column {
    name: String,
    kind: &'static str,
    key: bool,
}
struct Table {
    name: String,
    columns: Vec<Column>,
}

pub(super) struct Host {
    tables: Vec<Table>,
    cache: Mutex<Option<Arc<Image>>>,
}

pub(super) struct Image {
    revision: i64,
    pub data: Vec<u8>,
}

// SQLite TEXT permits NUL. Preserve it without making ordinary SQL values
// opaque. Escape the prefix itself to keep the mapping one-to-one.
const ESCAPE: &str = "~runtap:hex:";
fn encode_text(s: &str) -> String {
    if s.contains('\0') || s.starts_with(ESCAPE) {
        format!("{ESCAPE}{}", hex::encode(s))
    } else {
        s.to_owned()
    }
}
fn decode_text(s: String) -> io::Result<Sql> {
    if let Some(encoded) = s.strip_prefix(ESCAPE) {
        return Ok(Sql::Text(
            String::from_utf8(hex::decode(encoded).map_err(failure)?).map_err(failure)?,
        ));
    }
    Ok(Sql::Text(s))
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn list(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(",")
}

fn names(db: &Connection) -> io::Result<Vec<String>> {
    db.prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .map_err(failure)?
        .query_map([], |r| r.get(0))
        .map_err(failure)?
        .collect::<rusqlite::Result<_>>()
        .map_err(failure)
}

impl Host {
    pub fn new() -> io::Result<Self> {
        // Only the schema compiled into this binary can supply identifiers.
        let db = template()?;
        let mut tables = vec![];
        for name in names(&db)? {
            let mut statement = db
                .prepare(r#"SELECT name,type,pk FROM pragma_table_info(?) ORDER BY cid"#)
                .map_err(failure)?;
            let mut rows = statement.query([&name]).map_err(failure)?;
            let mut columns = vec![];
            while let Some(row) = rows.next().map_err(failure)? {
                let kind = match row.get::<_, String>(1).map_err(failure)?.as_str() {
                    "TEXT" => "text",
                    "INTEGER" => "bigint",
                    "BLOB" => "bytea",
                    _ => return Err(invalid()),
                };
                columns.push(Column {
                    name: row.get(0).map_err(failure)?,
                    kind,
                    key: row.get::<_, i64>(2).map_err(failure)? > 0,
                });
            }
            if !columns.iter().any(|c| c.key) {
                return Err(invalid());
            }
            tables.push(Table { name, columns });
        }
        Ok(Self {
            tables,
            cache: Mutex::new(None),
        })
    }

    pub fn remember(&self, image: Arc<Image>) {
        if let Ok(mut slot) = self.cache.lock() {
            *slot = Some(image)
        }
    }

    async fn load(
        &self,
        db: &impl GenericClient,
        profile: &str,
        revision: i64,
    ) -> io::Result<Arc<Image>> {
        let mut conn = template()?;
        // Restore a consistent set before enabling cross-table checks.
        conn.execute_batch(
            "PRAGMA foreign_keys=OFF;
             DROP TRIGGER verified_remote_grant;
             DELETE FROM instance_identity;
             BEGIN;",
        )
        .map_err(failure)?;
        for table in &self.tables {
            let query = format!(
                "SELECT {} FROM runtap.{} WHERE profile=$1",
                table.columns(),
                quoted(&table.name)
            );
            let rows = db.query_raw(&query, [&profile]).await.map_err(failure)?;
            futures::pin_mut!(rows);
            let mut insert = conn
                .prepare(&format!(
                    "INSERT INTO {} VALUES({})",
                    quoted(&table.name),
                    list(table.columns.iter().map(|_| "?".into()))
                ))
                .map_err(failure)?;
            while let Some(row) = rows.try_next().await.map_err(failure)? {
                let mut values = Vec::with_capacity(table.columns.len());
                for (n, c) in table.columns.iter().enumerate() {
                    let v = match c.kind {
                        "bigint" => row
                            .try_get::<_, Option<i64>>(n)
                            .map_err(failure)?
                            .map(Sql::Integer),
                        "bytea" => row
                            .try_get::<_, Option<Vec<u8>>>(n)
                            .map_err(failure)?
                            .map(Sql::Blob),
                        _ => row
                            .try_get::<_, Option<String>>(n)
                            .map_err(failure)?
                            .map(decode_text)
                            .transpose()?,
                    };
                    values.push(v.unwrap_or(Sql::Null));
                }
                insert.execute(params_from_iter(values)).map_err(failure)?;
            }
        }
        conn.execute_batch("COMMIT;").map_err(failure)?;
        conn.execute_batch(crate::remote::HOST_SCHEMA)
            .map_err(failure)?;
        if conn
            .prepare("PRAGMA foreign_key_check")
            .map_err(failure)?
            .exists([])
            .map_err(failure)?
        {
            return Err(invalid());
        }
        self.track_writes(&conn)?;
        let mut data = conn.serialize(MAIN_DB).map_err(failure)?.to_vec();
        // Tell SQLite to invalidate its pager cache after a peer commits.
        let counter = (revision as u32).to_be_bytes();
        data[24..28].copy_from_slice(&counter);
        data[92..96].copy_from_slice(&counter);
        Ok(Arc::new(Image { revision, data }))
    }

    // Counters live only in the query image. SQLite rolls them back with the
    // statement, including cascades and savepoints. A grant refresh should
    // never scan unrelated account, session or approval records.
    fn track_writes(&self, db: &Connection) -> io::Result<()> {
        let mut sql = String::from(
            "BEGIN; CREATE TABLE __changes (id INTEGER PRIMARY KEY, n INTEGER NOT NULL, last_key);",
        );
        for (id, table) in self.tables.iter().enumerate() {
            sql.push_str(&format!("INSERT INTO __changes VALUES({id},0,NULL);"));
            for op in ["INSERT", "UPDATE", "DELETE"] {
                // A single changed row can be looked up directly. A bulk
                // change, compound key or key rename uses the full table diff.
                let key = table.keys();
                let last = if table.columns.iter().filter(|c| c.key).count() != 1 {
                    "NULL".into()
                } else {
                    match op {
                        "INSERT" => format!("NEW.{key}"),
                        "DELETE" => format!("OLD.{key}"),
                        _ => format!("CASE WHEN OLD.{key} IS NEW.{key} THEN NEW.{key} END"),
                    }
                };
                sql.push_str(&format!(
                    "CREATE TRIGGER change_{id}_{op} AFTER {op} ON {} BEGIN
                        UPDATE __changes SET n=n+1, last_key={last} WHERE id={id}; END;",
                    quoted(&table.name)
                ));
            }
        }
        sql.push_str("COMMIT;");
        db.execute_batch(&sql).map_err(failure)
    }

    pub async fn image(&self, db: &Client, profile: &str, revision: i64) -> io::Result<Arc<Image>> {
        if let Some(image) = self
            .cache
            .lock()
            .map_err(|_| invalid())?
            .as_ref()
            .filter(|i| i.revision == revision)
        {
            return Ok(image.clone());
        }
        let image = self.load(db, profile, revision).await?;
        self.remember(image.clone());
        Ok(image)
    }

    async fn save(
        &self,
        db: &impl GenericClient,
        profile: &str,
        old: Option<&Connection>,
        new: &Connection,
    ) -> io::Result<()> {
        let changes = if let Some(original) = old {
            let counters = |db: &Connection| -> io::Result<Vec<(i64, Option<Sql>)>> {
                let result = db
                    .prepare("SELECT n,last_key FROM __changes ORDER BY id")
                    .map_err(failure)?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(failure)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(failure)?;
                if result.len() != self.tables.len() {
                    return Err(invalid());
                }
                Ok(result)
            };
            counters(original)?
                .into_iter()
                .zip(counters(new)?)
                .map(|((before, _), (after, key))| {
                    (
                        before != after,
                        if after == before + 1 { key } else { None },
                    )
                })
                .collect::<Vec<_>>()
        } else {
            vec![(true, None); self.tables.len()]
        };
        for (t, (dirty, key)) in self.tables.iter().zip(changes) {
            if !dirty {
                continue;
            }
            let before = if let Some(c) = old {
                t.records(c, key.as_ref())?
            } else {
                BTreeMap::new()
            };
            let after = t.records(new, key.as_ref())?;
            let removed = before
                .iter()
                .filter(|(k, _)| !after.contains_key(*k))
                .map(|(_, v)| v)
                .collect::<Vec<_>>();
            let changed = after
                .iter()
                .filter(|(k, v)| before.get(*k) != Some(*v))
                .map(|(_, v)| v)
                .collect::<Vec<_>>();
            if !removed.is_empty() {
                let predicate = t
                    .columns
                    .iter()
                    .filter(|c| c.key)
                    .map(|c| format!("d.{0}=s.{0}", quoted(&c.name)))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                let sql = format!(
                    "DELETE FROM runtap.{0} d USING json_populate_recordset(NULL::runtap.{0},$2::text::json) s WHERE d.profile=$1 AND {predicate}",
                    quoted(&t.name)
                );
                for batch in removed.chunks(256) {
                    db.execute(&sql, &[&profile, &serde_json::to_string(batch)?])
                        .await
                        .map_err(failure)?;
                }
            }
            if !changed.is_empty() {
                let updates = list(
                    t.columns
                        .iter()
                        .filter(|c| !c.key)
                        .map(|c| format!("{0}=excluded.{0}", quoted(&c.name))),
                );
                let action = if updates.is_empty() {
                    "NOTHING".into()
                } else {
                    format!("UPDATE SET {updates}")
                };
                let sql = format!(
                    "INSERT INTO runtap.{0}(profile,{1}) SELECT $1,{1} FROM json_populate_recordset(NULL::runtap.{0},$2::text::json) ON CONFLICT(profile,{2}) DO {action}",
                    quoted(&t.name),
                    t.columns(),
                    t.keys()
                );
                for batch in changed.chunks(256) {
                    db.execute(&sql, &[&profile, &serde_json::to_string(batch)?])
                        .await
                        .map_err(failure)?;
                }
            }
        }
        Ok(())
    }

    pub async fn commit(
        &self,
        db: &Client,
        profile: &str,
        id: i64,
        old: &Image,
        mut data: Vec<u8>,
    ) -> io::Result<Arc<Image>> {
        let new = decode(&data)?;
        self.save(db, profile, Some(&decode(&old.data)?), &new)
            .await?;
        let revision = old.revision.checked_add(1).ok_or_else(invalid)?;
        let changed = db
            .execute(
                "UPDATE runtap.databases SET host_revision=$2 WHERE id=$1 AND host_revision=$3",
                &[&id, &revision, &old.revision],
            )
            .await
            .map_err(failure)?;
        if changed != 1 {
            return Err(invalid());
        }
        let counter = (revision as u32).to_be_bytes();
        data[24..28].copy_from_slice(&counter);
        data[92..96].copy_from_slice(&counter);
        Ok(Arc::new(Image { revision, data }))
    }
}

fn decode(data: &[u8]) -> io::Result<Connection> {
    if data.len() < BLOCK {
        return Err(invalid());
    }
    let mut db = Connection::open_in_memory().map_err(failure)?;
    db.deserialize_read_exact(MAIN_DB, data, data.len(), true)
        .map_err(failure)?;
    Ok(db)
}

impl Table {
    fn columns(&self) -> String {
        list(self.columns.iter().map(|c| quoted(&c.name)))
    }
    fn keys(&self) -> String {
        list(
            self.columns
                .iter()
                .filter(|c| c.key)
                .map(|c| quoted(&c.name)),
        )
    }
    fn records(&self, db: &Connection, key: Option<&Sql>) -> io::Result<BTreeMap<String, Value>> {
        let mut sql = format!("SELECT {} FROM {}", self.columns(), quoted(&self.name));
        if key.is_some() {
            sql.push_str(&format!(" WHERE {}=?1", self.keys()))
        }
        let mut stmt = db.prepare(&sql).map_err(failure)?;
        let mut rows = stmt.query(params_from_iter(key)).map_err(failure)?;
        let mut result = BTreeMap::new();
        while let Some(row) = rows.next().map_err(failure)? {
            let mut record = Map::new();
            let mut key = vec![];
            for (n, c) in self.columns.iter().enumerate() {
                let v = match row.get_ref(n).map_err(failure)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => Value::from(i),
                    ValueRef::Text(s) => {
                        Value::from(encode_text(std::str::from_utf8(s).map_err(failure)?))
                    }
                    ValueRef::Blob(b) => Value::from(format!("\\x{}", hex::encode(b))),
                    _ => return Err(invalid()),
                };
                if c.key {
                    key.push(v.clone())
                }
                record.insert(c.name.clone(), v);
            }
            result.insert(serde_json::to_string(&key)?, Value::Object(record));
        }
        Ok(result)
    }
}

// Append forward migrations here. The global catalog and each profile have
// independent versions so another profile never needs to replay the DDL.
const MIGRATIONS: &[&str] = &[include_str!("config_v1.sql")];

async fn ensure_schema(tx: &Transaction<'_>) -> io::Result<()> {
    let applied: i32 = tx
        .query_one(
            "SELECT COALESCE(max(version),0) FROM runtap.config_migrations",
            &[],
        )
        .await
        .map_err(failure)?
        .get(0);
    let applied = usize::try_from(applied).map_err(failure)?;
    if applied > MIGRATIONS.len() {
        return Err(invalid());
    }
    for (i, ddl) in MIGRATIONS.iter().enumerate().skip(applied) {
        tx.batch_execute(ddl).await.map_err(failure)?;
        tx.execute(
            "INSERT INTO runtap.config_migrations(version) VALUES($1)",
            &[&((i + 1) as i32)],
        )
        .await
        .map_err(failure)?;
    }
    Ok(())
}

pub(super) async fn check_schema(db: &mut super::Client) -> io::Result<()> {
    let applied: i32 = db
        .query_one("SELECT max(version) FROM runtap.config_migrations", &[])
        .await
        .map_err(failure)?
        .try_get(0)
        .map_err(failure)?;
    if applied as usize == MIGRATIONS.len() {
        return Ok(());
    }
    let tx = db.transaction().await.map_err(failure)?;
    tx.batch_execute(include_str!("schema.sql"))
        .await
        .map_err(failure)?;
    ensure_schema(&tx).await?;
    tx.commit().await.map_err(failure)
}

// The advisory schema lock is held by schema.sql. No profile marker changes
// until typed rows round-trip and the same transaction retires the old pages.
pub(super) async fn migrate(store: &Store, tx: &Transaction<'_>) -> io::Result<()> {
    ensure_schema(tx).await?;
    let profile = &store.profile;
    let version: i32 = tx
        .query_one(
            "SELECT version FROM runtap.profiles WHERE id=$1 FOR UPDATE",
            &[profile],
        )
        .await
        .map_err(failure)?
        .get(0);
    if version == 2 {
        return Ok(());
    }
    if version != 1 {
        return Err(invalid());
    }
    let row = tx
        .query_one(
            "INSERT INTO runtap.databases(profile,name) VALUES ($1,'host.sqlite')
        ON CONFLICT(profile,name) DO UPDATE SET name=excluded.name
        WHERE runtap.databases.host_revision IS NULL RETURNING id,bytes",
            &[profile],
        )
        .await
        .map_err(failure)?;
    let id: i64 = row.get(0);
    let size: i64 = row.get(1);
    let source = if size == 0 {
        template()?
    } else {
        let blocks = tx
            .query(
                "SELECT block,data FROM runtap.pages WHERE database_id=$1 ORDER BY block",
                &[&id],
            )
            .await
            .map_err(failure)?;
        let mut bytes = Vec::new();
        for (n, block) in blocks.iter().enumerate() {
            if block.get::<_, i64>(0) != n as i64 {
                return Err(invalid());
            }
            bytes.extend_from_slice(block.get::<_, &[u8]>(1));
        }
        if bytes.len() as i64 != size {
            return Err(invalid());
        }
        let mut db = Connection::open_in_memory().map_err(failure)?;
        db.deserialize_read_exact(MAIN_DB, bytes.as_slice(), bytes.len(), false)
            .map_err(failure)?;
        crate::access::initialize(&mut db).map_err(failure)?;
        db.execute_batch(crate::remote::HOST_SCHEMA)
            .map_err(failure)?;
        db.execute_batch(crate::mcp::HOST_SCHEMA).map_err(failure)?;
        db
    };
    if names(&source)?.len() != store.host.tables.len() {
        return Err(invalid());
    }
    for table in &store.host.tables {
        let stmt = source
            .prepare(&format!("SELECT * FROM {}", quoted(&table.name)))
            .map_err(failure)?;
        if !stmt
            .column_names()
            .eq(table.columns.iter().map(|c| c.name.as_str()))
        {
            return Err(invalid());
        }
    }
    store.host.save(tx, profile, None, &source).await?;
    let image = store.host.load(tx, profile, 1).await?;
    let restored = decode(&image.data)?;
    for table in &store.host.tables {
        if table.records(&source, None)? != table.records(&restored, None)? {
            return Err(invalid());
        }
    }
    tx.execute("DELETE FROM runtap.pages WHERE database_id=$1", &[&id])
        .await
        .map_err(failure)?;
    tx.execute(
        "UPDATE runtap.databases SET bytes=0,host_revision=1 WHERE id=$1",
        &[&id],
    )
    .await
    .map_err(failure)?;
    tx.execute(
        "UPDATE runtap.profiles SET version=2 WHERE id=$1",
        &[profile],
    )
    .await
    .map_err(failure)?;
    Ok(())
}
