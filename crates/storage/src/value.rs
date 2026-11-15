//! JSON <-> SQLite value mapping for the storage IPC contract.
//!
//! JSON `null`, booleans, numbers and strings map directly. Blobs travel as
//! `{"$blob": "<base64>"}`. Arrays and other objects are rejected rather than coerced.

use crate::StorageError;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::types::{Value, ValueRef};
use serde_json::json;

pub fn to_sql(v: &serde_json::Value) -> Result<Value, StorageError> {
    Ok(match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Integer(i64::from(*b)),
        serde_json::Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Value::Integer(i),
            (None, Some(f)) => Value::Real(f),
            _ => return Err(StorageError::Invalid("number out of range".into())),
        },
        serde_json::Value::String(s) => Value::Text(s.clone()),
        serde_json::Value::Object(o) if o.len() == 1 && o.contains_key("$blob") => {
            let b64 = o
                .get("$blob")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| StorageError::Invalid("$blob must be a base64 string".into()))?;
            Value::Blob(
                STANDARD
                    .decode(b64)
                    .map_err(|_| StorageError::Invalid("invalid base64 in $blob".into()))?,
            )
        }
        _ => {
            return Err(StorageError::Invalid(
                "parameters must be null, boolean, number, string, or {\"$blob\": base64}".into(),
            ));
        }
    })
}

pub fn from_sql(v: ValueRef<'_>) -> serde_json::Value {
    match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => json!({ "$blob": STANDARD.encode(b) }),
    }
}
