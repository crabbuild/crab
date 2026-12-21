//! Recheck dynamic cache inputs at the trusted transfer boundary.
use super::{Check, Value, artifact};

pub(crate) fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 512 && !key.contains(',') && !key.chars().any(char::is_control)
}

pub(crate) fn prefixes(value: &str) -> impl Iterator<Item = &str> {
    value.lines().map(str::trim).filter(|v| !v.is_empty())
}

pub(crate) fn validate(name: &str, value: &Value) -> Check<()> {
    let text = value.as_str().unwrap_or_default();
    match name {
        "key" if valid_key(text.trim()) => Ok(()),
        "key" => Err("invalid cache key"),
        "restore-keys"
            if value.is_string()
                && prefixes(text).count() <= 9
                && prefixes(text).all(valid_key) =>
        {
            Ok(())
        }
        "restore-keys" => Err("invalid cache restore keys"),
        "path" => artifact::Upload::parse(text)
            .map(|_| ())
            .map_err(|_| "invalid cache path"),
        "fail-on-cache-miss" | "lookup-only"
            if value.is_boolean() || matches!(text, "true" | "false") =>
        {
            Ok(())
        }
        _ => Err("unsupported cache input"),
    }
}
