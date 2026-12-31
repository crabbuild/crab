//! Workflow declarations evaluated before admission or access to a Cell.
use serde_json::{Map, Value};

pub mod cron;
pub mod event;
pub mod matrix;
pub mod source;

type Fields = Map<String, Value>;
type Check<T> = Result<T, &'static str>;

pub fn identifier(s: &str) -> bool {
    s.len() <= 100
        && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn scalar(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.contains("${{") && !s.contains('\0'),
        Value::Bool(_) | Value::Number(_) => true,
        _ => false,
    }
}

pub fn fields<'a>(v: &'a Value, allowed: &[&str]) -> Check<&'a Fields> {
    let m = v.as_object().ok_or("expected a mapping")?;
    if !m.keys().all(|k| allowed.contains(&k.as_str())) {
        return Err("unknown or unsupported workflow key");
    }
    Ok(m)
}

pub fn names(v: Option<&Value>) -> Check<Vec<&str>> {
    match v {
        None => Ok(vec![]),
        Some(Value::String(s)) => Ok(vec![s]),
        Some(Value::Array(a)) if !a.is_empty() => a
            .iter()
            .map(|v| v.as_str().ok_or("expected a name"))
            .collect(),
        _ => Err("expected a name or list"),
    }
}
