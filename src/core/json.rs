//! serde_json with json-glib's reading rules, probed on json-glib 1.10.8. Registries
//! written by older versions exist, so they stay: a missing, null, object or array
//! member reads as the default; bool, int and double convert into each other; a string
//! read as a number or bool gives 0 or false. json-glib hands out NULL for a number or
//! bool read as a string, which reads as "" or None here.

use serde_json::Value;

use crate::error::{Error, Result};

pub type Object = serde_json::Map<String, Value>;

/// The data ends at the first NUL, and a blank document is no error, just no root.
pub fn parse(data: &[u8]) -> Result<Option<Value>> {
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    let data = &data[..end];
    if data
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        return Ok(None);
    }
    serde_json::from_slice(data)
        .map(Some)
        .map_err(|e| Error::failed(e.to_string()))
}

fn scalar<'a>(object: &'a Object, key: &str) -> Option<&'a Value> {
    object
        .get(key)
        .filter(|value| !matches!(value, Value::Null | Value::Object(_) | Value::Array(_)))
}

pub fn has(object: &Object, key: &str) -> bool {
    object.contains_key(key)
}

pub fn string_or(object: &Object, key: &str, default: &str) -> String {
    match scalar(object, key) {
        Some(value) => string(value).unwrap_or_default(),
        None => default.to_owned(),
    }
}

/// The text of a string member, None for anything else.
pub fn opt_string(object: &Object, key: &str) -> Option<String> {
    object.get(key).and_then(string)
}

/// Optional texts are stored as "" and read back as None.
pub fn non_empty(object: &Object, key: &str) -> Option<String> {
    opt_string(object, key).filter(|value| !value.is_empty())
}

pub fn bool_or(object: &Object, key: &str, default: bool) -> bool {
    match scalar(object, key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|value| value != 0.0),
        Some(_) => false,
        None => default,
    }
}

pub fn int_or(object: &Object, key: &str, default: i64) -> i64 {
    match scalar(object, key) {
        Some(value) => int(value),
        None => default,
    }
}

pub fn int(value: &Value) -> i64 {
    match value {
        Value::Bool(value) => i64::from(*value),
        Value::Number(value) => value
            .as_i64()
            .unwrap_or_else(|| value.as_f64().unwrap_or(0.0) as i64),
        _ => 0,
    }
}

/// A string ends at the first NUL, so none reaches GLib or GTK.
pub fn string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(|s| s.split('\0').next().unwrap_or_default().to_owned())
}

/// The strings of an array member; None when the member is no array.
pub fn strings(object: &Object, key: &str) -> Option<Vec<String>> {
    let array = object.get(key)?.as_array()?;
    Some(array.iter().filter_map(string).collect())
}

pub fn from_strings(values: &[String]) -> Value {
    Value::Array(
        values
            .iter()
            .map(|value| Value::String(value.clone()))
            .collect(),
    )
}

pub fn pretty(value: &Value) -> String {
    format!("{value:#}")
}

pub fn non_blank(object: &Object, key: &str) -> Option<String> {
    opt_string(object, key).filter(|value| !value.trim_ascii().is_empty())
}

pub fn compact(value: &Value) -> String {
    value.to_string()
}
