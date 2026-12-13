//! Operator-selected app tables for SQL readers. The same transaction that
//! persists a SQLite commit publishes its rows. No background worker or second
//! writable copy. Bound the snapshot work before reading the page set.
use std::io;

use rusqlite::{Connection, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_postgres::GenericClient;

use super::{BLOCK, POSTGRES, failure, wait};

const MAX_BYTES: i64 = 16 * 1024 * 1024;
const MAX_JSON: usize = 16 * 1024 * 1024;
const MAX_ROWS: usize = 25_000;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn identifier(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 40
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || name.starts_with("sqlite_")
    {
        return Err(invalid(
            "Use lowercase app identifiers of up to 40 characters",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Table {
    name: String,
    columns: Vec<Column>,
    references: Vec<(String, String, String)>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Column {
    name: String,
    kind: String,
    required: bool,
    primary: bool,
}

impl Table {
    fn target(&self, id: i64) -> io::Result<String> {
        identifier(&self.name)?;
        Ok(format!("runtap.r_{id}_{}", self.name))
    }

    fn inspect(conn: &Connection, name: &str) -> io::Result<Self> {
        identifier(name)?;
        conn.query_one(
            "SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name=?1",
            [name],
            |_| Ok(()),
        )
        .map_err(|_| invalid("Expected an ordinary app table"))?;
        let mut stmt = conn
            .prepare(
                r#"SELECT name,upper(type),"notnull",pk,hidden
               FROM pragma_table_xinfo(?1) ORDER BY cid"#,
            )
            .map_err(failure)?;
        let mut cursor = stmt.query([name]).map_err(failure)?;
        let mut columns = Vec::new();
        while let Some(row) = cursor.next().map_err(failure)? {
            let col: String = row.get(0).map_err(failure)?;
            identifier(&col)?;
            let kind = match row.get::<_, String>(1).map_err(failure)?.as_str() {
                "INTEGER" | "INT" => "bigint",
                "TEXT" => "text",
                "REAL" => "double precision",
                _ => return Err(invalid("Use INTEGER, TEXT or REAL columns for reporting")),
            };
            if row.get::<_, i64>(4).map_err(failure)? != 0 || columns.len() >= 64 {
                return Err(invalid("Expected up to 64 ordinary columns"));
            }
            columns.push(Column {
                name: col,
                kind: kind.into(),
                required: row.get(2).map_err(failure)?,
                primary: row.get::<_, i64>(3).map_err(failure)? != 0,
            });
        }
        if columns.iter().filter(|c| c.primary).count() != 1 {
            return Err(invalid(
                "Each reporting table needs a single-column primary key",
            ));
        }
        let mut stmt = conn
            .prepare(
                r#"SELECT "from","table","to",seq FROM pragma_foreign_key_list(?1) ORDER BY id,seq"#,
            )
            .map_err(failure)?;
        let references = stmt
            .query_map([name], |r| {
                if r.get::<_, i64>(3)? != 0 {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(failure)?
            .collect::<rusqlite::Result<Vec<(String, String, String)>>>()
            .map_err(|_| invalid("Use single-column foreign keys with explicit parent keys"))?;
        for (child, parent, key) in &references {
            identifier(child)?;
            identifier(parent)?;
            identifier(key)?;
        }
        Ok(Self {
            name: name.into(),
            columns,
            references,
        })
    }

    fn create(&self, id: i64) -> io::Result<String> {
        let definitions = self
            .columns
            .iter()
            .map(|c| {
                let constraint = if c.primary {
                    " PRIMARY KEY"
                } else if c.required {
                    " NOT NULL"
                } else {
                    ""
                };
                format!(r#""{}" {}{}"#, c.name, c.kind, constraint)
            })
            .collect::<Vec<_>>()
            .join(",");
        Ok(format!(
            "CREATE TABLE {} ({definitions});",
            self.target(id)?
        ))
    }

    fn read(&self, conn: &Connection, remaining: &mut usize) -> io::Result<String> {
        let mut stmt = conn
            .prepare(&format!(r#"SELECT * FROM main."{}""#, self.name))
            .map_err(failure)?;
        let mut cursor = stmt.query([]).map_err(failure)?;
        let mut buf = String::from("[");
        while let Some(row) = cursor.next().map_err(failure)? {
            *remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| invalid("Reporting row limit exceeded"))?;
            let mut object = Map::new();
            for (i, col) in self.columns.iter().enumerate() {
                let value = match (col.kind.as_str(), row.get_ref(i).map_err(failure)?) {
                    (_, ValueRef::Null) if !col.primary && !col.required => Value::Null,
                    ("bigint", ValueRef::Integer(n)) => Value::from(n),
                    ("double precision", ValueRef::Real(n)) if n.is_finite() => Value::from(n),
                    ("text", ValueRef::Text(s)) if !s.contains(&0) => {
                        Value::from(std::str::from_utf8(s).map_err(failure)?)
                    }
                    _ => return Err(invalid("App value does not fit its reporting column")),
                };
                object.insert(col.name.clone(), value);
            }
            if buf.len() > 1 {
                buf.push(',')
            }
            buf.push_str(&Value::Object(object).to_string());
            if buf.len() > MAX_JSON {
                return Err(invalid("Reporting payload limit exceeded"));
            }
        }
        buf.push(']');
        Ok(buf)
    }

    // Compare the bounded source set with the current table. Keep unchanged
    // rows in place so a one-row edit does not rewrite every index entry.
    fn reconcile(&self, id: i64) -> io::Result<String> {
        let target = self.target(id)?;
        let pk = &self
            .columns
            .iter()
            .find(|c| c.primary)
            .ok_or_else(|| invalid("Missing key"))?
            .name;
        let updates = self
            .columns
            .iter()
            .filter(|c| !c.primary)
            .map(|c| format!(r#""{0}"=EXCLUDED."{0}""#, c.name))
            .collect::<Vec<_>>()
            .join(",");
        let action = if updates.is_empty() {
            "NOTHING".to_owned()
        } else {
            format!("UPDATE SET {updates} WHERE dest.* IS DISTINCT FROM EXCLUDED.*")
        };
        Ok(format!(
            r#"WITH incoming AS MATERIALIZED (
            SELECT * FROM json_populate_recordset(NULL::{target}, $1::text::json)
        ), removed AS (
            DELETE FROM {target} d WHERE NOT EXISTS (SELECT FROM incoming s WHERE s."{pk}"=d."{pk}")
        )
        INSERT INTO {target} AS dest SELECT * FROM incoming
        ON CONFLICT ("{pk}") DO {action}"#
        ))
    }
}

async fn snapshot(db: &impl GenericClient, id: i64, size: i64) -> io::Result<Connection> {
    if !(1..=MAX_BYTES).contains(&size) {
        return Err(invalid(
            "Reporting requires an app database of at most 16 MiB",
        ));
    }
    let blocks = db
        .query(
            "SELECT block,data FROM runtap.pages WHERE database_id=$1 ORDER BY block LIMIT $2",
            &[&id, &((size + BLOCK as i64 - 1) / BLOCK as i64)],
        )
        .await
        .map_err(failure)?;
    let mut data = Vec::with_capacity(size as usize);
    for (n, row) in blocks.iter().enumerate() {
        if row.get::<_, i64>(0) != n as i64 {
            return Err(invalid("Missing app page"));
        }
        data.extend_from_slice(row.get::<_, &[u8]>(1));
    }
    let mut conn = Connection::open_in_memory().map_err(failure)?;
    conn.deserialize_read_exact(rusqlite::MAIN_DB, data.as_slice(), size as usize, true)
        .map_err(failure)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(failure)?;
    Ok(conn)
}

async fn publish(
    db: &impl GenericClient,
    id: i64,
    conn: &Connection,
    tables: &[Table],
) -> io::Result<()> {
    let mut remaining = MAX_ROWS;
    for table in tables {
        let payload = table.read(conn, &mut remaining)?;
        db.execute(table.reconcile(id)?.as_str(), &[&payload])
            .await
            .map_err(failure)?;
    }
    Ok(())
}

pub(super) async fn refresh(
    db: &impl GenericClient,
    id: i64,
    size: i64,
    config: &str,
) -> io::Result<()> {
    let tables: Vec<Table> = serde_json::from_str(config).map_err(failure)?;
    let conn = snapshot(db, id, size).await?;
    for table in &tables {
        if Table::inspect(&conn, &table.name)? != *table {
            return Err(invalid(
                "Reporting schema changed. Clear and republish the app tables.",
            ));
        }
    }
    publish(db, id, &conn, &tables).await
}

fn targets(id: i64, config: &str) -> io::Result<Vec<String>> {
    serde_json::from_str::<Vec<Table>>(config)
        .map_err(failure)?
        .iter()
        .map(|t| t.target(id))
        .collect()
}

pub(super) async fn clear(
    db: &impl GenericClient,
    id: i64,
    config: Option<&str>,
) -> io::Result<()> {
    if let Some(config) = config {
        let names = targets(id, config)?.join(",");
        db.batch_execute(&format!("DROP TABLE {names}"))
            .await
            .map_err(failure)?;
    }
    Ok(())
}

pub(crate) fn manage(app: &str, mut names: Vec<String>, remove: bool) -> io::Result<Vec<String>> {
    let store = POSTGRES
        .get()
        .ok_or_else(|| invalid("Reporting requires a Postgres profile"))?;
    if !crate::apps::valid_app_id(app) || names.len() > 16 {
        return Err(invalid("Expected an app ID and up to 16 tables"));
    }
    names.sort();
    names.dedup();
    wait(async {
        let mut db = store.client().await?;
        let tx = db.transaction().await.map_err(failure)?;
        tx.batch_execute("SET LOCAL lock_timeout='5s'")
            .await
            .map_err(failure)?;
        let row = tx
            .query_opt(
                "SELECT id,bytes,reporting FROM runtap.databases
             WHERE profile=$1 AND name=$2 FOR UPDATE",
                &[&store.profile, &format!("apps/{app}.sqlite3")],
            )
            .await
            .map_err(failure)?
            .ok_or_else(|| invalid("App not found in this profile"))?;
        let id: i64 = row.get(0);
        let old: Option<&str> = row.get(2);
        let config = if remove {
            clear(&*tx, id, old).await?;
            None
        } else if names.is_empty() {
            return old.map_or(Ok(vec![]), |s| targets(id, s));
        } else {
            if old.is_some() {
                return Err(invalid(
                    "Already publishing. Use --clear before changing tables.",
                ));
            }
            let conn = snapshot(&*tx, id, row.get(1)).await?;
            let tables = names
                .iter()
                .map(|name| Table::inspect(&conn, name))
                .collect::<io::Result<Vec<_>>>()?;
            let mut ddl = String::new();
            for table in &tables {
                ddl.push_str(&table.create(id)?);
            }
            for table in &tables {
                for (child, parent, key) in &table.references {
                    let related = tables
                        .iter()
                        .find(|p| {
                            p.name == *parent
                                && p.columns.iter().any(|c| c.primary && c.name == *key)
                        })
                        .ok_or_else(|| {
                            invalid(
                                "Include all referenced tables and use single-column primary keys",
                            )
                        })?;
                    ddl.push_str(&format!(
                        r#"ALTER TABLE {} ADD FOREIGN KEY ("{child}") REFERENCES {} ("{key}")
                           DEFERRABLE INITIALLY DEFERRED;"#,
                        table.target(id)?,
                        related.target(id)?
                    ));
                }
            }
            tx.batch_execute(&ddl).await.map_err(failure)?;
            publish(&*tx, id, &conn, &tables).await?;
            Some(serde_json::to_string(&tables).map_err(failure)?)
        };
        tx.execute(
            "UPDATE runtap.databases SET reporting=$2 WHERE id=$1",
            &[&id, &config],
        )
        .await
        .map_err(failure)?;
        tx.commit().await.map_err(failure)?;
        config.as_deref().map_or(Ok(vec![]), |s| targets(id, s))
    })
}
