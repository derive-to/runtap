use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusqlite::{
    Error, Result, params_from_iter,
    types::{Value as SqlValue, ValueRef},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::AppData;

pub(crate) const MAX_BINDINGS: usize = 512;
pub(crate) const MAX_ROWS: usize = 2_048;
pub(crate) const MAX_RESULT_LENGTH: usize = 4 * 1024 * 1024;
pub(crate) const MAX_TRANSACTION_OPS: usize = 128;
pub(super) const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum SqlOp {
    Execute {
        statement: String,
        #[serde(default)]
        params: Vec<Value>,
    },
    Query {
        statement: String,
        #[serde(default)]
        params: Vec<Value>,
    },
}

pub fn execute(data: AppData<'_>, statement: &str, values: &[Value]) -> Result<Value> {
    let values = bindings(values)?;
    let changes = data.execute(statement, params_from_iter(values))?;
    let id = data.last_insert_rowid();
    if (1..=MAX_SAFE_INTEGER).contains(&id) {
        Ok(json!({"changes":changes,"lastInsertRowId":id}))
    } else {
        Ok(json!({"changes":changes}))
    }
}

pub fn query(data: AppData<'_>, statement: &str, values: &[Value]) -> Result<Value> {
    let values = bindings(values)?;
    let mut statement = data.prepare(statement)?;
    if !statement.readonly() {
        return Err(Error::InvalidQuery);
    }
    let columns = statement
        .column_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut cursor = statement.query(params_from_iter(values))?;
    let mut output = Vec::new();
    let mut result_length = 2;
    while let Some(row) = cursor.next()? {
        if output.len() >= MAX_ROWS {
            return Err(Error::InvalidQuery);
        }
        let mut object = Map::new();
        for (index, column) in columns.iter().enumerate() {
            if object
                .insert(column.clone(), value(row.get_ref(index)?)?)
                .is_some()
            {
                return Err(Error::InvalidQuery);
            }
        }
        let value = Value::Object(object);
        result_length += value.to_string().len() + 1;
        if result_length > MAX_RESULT_LENGTH {
            return Err(Error::InvalidQuery);
        }
        output.push(value);
    }
    Ok(Value::Array(output))
}

pub fn transaction(data: AppData<'_>, ops: &[SqlOp]) -> Result<Vec<Value>> {
    if ops.len() > MAX_TRANSACTION_OPS {
        return Err(Error::InvalidQuery);
    }
    if ops.is_empty() {
        return Ok(Vec::new());
    }
    data.atomic(|tx| {
        let mut results = Vec::with_capacity(ops.len());
        let mut total_length = 2usize;
        for op in ops {
            let value = match op {
                SqlOp::Execute { statement, params } => execute(tx, statement, params)?,
                SqlOp::Query { statement, params } => query(tx, statement, params)?,
            };
            total_length = total_length.saturating_add(value.to_string().len() + 1);
            if total_length > MAX_RESULT_LENGTH {
                return Err(Error::InvalidQuery);
            }
            results.push(value);
        }
        Ok(results)
    })
}

fn bindings(values: &[Value]) -> Result<Vec<SqlValue>> {
    if values.len() > MAX_BINDINGS {
        return Err(Error::InvalidQuery);
    }
    values
        .iter()
        .map(|value| match value {
            Value::Null => Ok(SqlValue::Null),
            Value::Bool(value) => Ok(SqlValue::Integer(i64::from(*value))),
            Value::String(value) => Ok(SqlValue::Text(value.clone())),
            Value::Number(value) => {
                if let Some(value) = value.as_i64() {
                    return (value.unsigned_abs() <= MAX_SAFE_INTEGER as u64)
                        .then_some(SqlValue::Integer(value))
                        .ok_or(Error::InvalidQuery);
                }
                if value.is_f64()
                    && let Some(value) = value.as_f64()
                {
                    return Ok(SqlValue::Real(value));
                }
                Err(Error::InvalidQuery)
            }
            Value::Object(map) if map.len() == 1 => {
                let Some(Value::String(encoded)) = map.get("$blob") else {
                    return Err(Error::InvalidQuery);
                };
                let bytes = STANDARD
                    .decode(encoded.as_bytes())
                    .map_err(|_| Error::InvalidQuery)?;
                if bytes.len() > MAX_RESULT_LENGTH {
                    return Err(Error::InvalidQuery);
                }
                Ok(SqlValue::Blob(bytes))
            }
            _ => Err(Error::InvalidQuery),
        })
        .collect()
}

fn value(value: ValueRef<'_>) -> Result<Value> {
    match value {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(value) if value.unsigned_abs() <= MAX_SAFE_INTEGER as u64 => {
            Ok(json!(value))
        }
        ValueRef::Real(value) if value.is_finite() => Ok(json!(value)),
        ValueRef::Text(value) if value.len() <= MAX_RESULT_LENGTH => Ok(json!(
            std::str::from_utf8(value).map_err(|_| Error::InvalidQuery)?
        )),
        ValueRef::Blob(bytes) if bytes.len() <= MAX_RESULT_LENGTH => {
            Ok(json!({ "$blob": STANDARD.encode(bytes) }))
        }
        _ => Err(Error::InvalidQuery),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::sql::Gate;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, raw BLOB);",
        )
        .unwrap();
        db
    }

    #[test]
    fn blob_round_trips_through_execute_and_query() {
        let db = setup();
        let data = AppData::new(&db, None);
        let payload: Vec<u8> = vec![0x00, 0x01, 0xfe, 0xff, 0x89, b'P', b'N', b'G'];
        let encoded = STANDARD.encode(&payload);

        let inserted = execute(
            data,
            "INSERT INTO items (name, raw) VALUES (?1, ?2)",
            &[json!("image"), json!({ "$blob": encoded })],
        )
        .unwrap();
        assert_eq!(inserted["changes"], 1);
        assert_eq!(inserted["lastInsertRowId"], 1);

        let rows = query(
            data,
            "SELECT name, raw FROM items WHERE id = ?1",
            &[json!(1)],
        )
        .unwrap();
        assert_eq!(
            rows,
            json!([{ "name": "image", "raw": { "$blob": encoded } }])
        );

        // Invalid base64 and arbitrary objects must be rejected
        assert!(
            execute(
                data,
                "INSERT INTO items (name, raw) VALUES (?1, ?2)",
                &[json!("bad"), json!({ "$blob": "not valid base64!!!" })],
            )
            .is_err()
        );
        assert!(
            execute(
                data,
                "INSERT INTO items (name, raw) VALUES (?1, ?2)",
                &[json!("bad2"), json!({ "other": "x" })],
            )
            .is_err()
        );
    }

    #[test]
    fn transaction_commits_atomically_and_rolls_back_on_error() {
        let mut db = setup();
        let gate = Gate::install(&mut db).unwrap();

        // Successful multi-op transaction (both execute and query) under Gate
        let out = gate
            .restricted(&db, crate::apps::sql::Access::Data, |conn| {
                transaction(
                    AppData::new(conn, Some(&gate)),
                    &[
                        SqlOp::Execute {
                            statement: "INSERT INTO items (name, raw) VALUES (?1, ?2)".into(),
                            params: vec![
                                json!("a"),
                                json!({ "$blob": STANDARD.encode(b"\xde\xad") }),
                            ],
                        },
                        SqlOp::Execute {
                            statement: "INSERT INTO items (name) VALUES (?1)".into(),
                            params: vec![json!("b")],
                        },
                        SqlOp::Query {
                            statement: "SELECT name, raw FROM items ORDER BY id".into(),
                            params: vec![],
                        },
                    ],
                )
            })
            .unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(
            out[2],
            json!([
                { "name": "a", "raw": { "$blob": STANDARD.encode(b"\xde\xad") } },
                { "name": "b", "raw": null }
            ])
        );

        // Failing transaction: first insert succeeds, second violates UNIQUE -> full rollback
        let err = gate.restricted(&db, crate::apps::sql::Access::Data, |conn| {
            transaction(
                AppData::new(conn, Some(&gate)),
                &[
                    SqlOp::Execute {
                        statement: "INSERT INTO items (name) VALUES (?1)".into(),
                        params: vec![json!("c")],
                    },
                    SqlOp::Execute {
                        statement: "INSERT INTO items (name) VALUES (?1)".into(),
                        params: vec![json!("a")],
                    },
                ],
            )
        });
        assert!(err.is_err());

        // Verify "c" was completely rolled back
        let count: i64 = db
            .query_row("SELECT count(*) FROM items", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);

        // Verify nested savepoint rollback inside an existing outer transaction
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        db.execute("INSERT INTO items (name) VALUES ('outer')", [])
            .unwrap();
        let nested_err = gate.restricted(&db, crate::apps::sql::Access::Data, |conn| {
            transaction(
                AppData::new(conn, Some(&gate)),
                &[
                    SqlOp::Execute {
                        statement: "INSERT INTO items (name) VALUES ('inner-ok')".into(),
                        params: vec![],
                    },
                    SqlOp::Execute {
                        statement: "INSERT INTO items (name) VALUES ('outer')".into(),
                        params: vec![],
                    },
                ],
            )
        });
        assert!(nested_err.is_err());
        db.execute_batch("COMMIT").unwrap();

        let names: Vec<String> = db
            .prepare("SELECT name FROM items ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(names, vec!["a", "b", "outer"]);
    }

    #[test]
    fn higher_row_and_binding_limits_work() {
        let db = setup();
        let data = AppData::new(&db, None);
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        for i in 0..1_000 {
            db.execute(
                "INSERT INTO items (name) VALUES (?1)",
                [format!("item-{i}")],
            )
            .unwrap();
        }
        db.execute_batch("COMMIT").unwrap();
        let rows = query(data, "SELECT name FROM items", &[]).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1_000);
    }
}
