use rusqlite::{
    Error, Result, params_from_iter,
    types::{Value as SqlValue, ValueRef},
};
use serde_json::{Map, Value, json};

use super::AppData;

const MAX_BINDINGS: usize = 128;
const MAX_ROWS: usize = 512;
const MAX_RESULT_LENGTH: usize = 256 * 1024;
pub(super) const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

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
        _ => Err(Error::InvalidQuery),
    }
}
