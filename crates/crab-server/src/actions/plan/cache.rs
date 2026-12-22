//! Recheck dynamic cache inputs at the trusted transfer boundary.
use super::{Check, Value, artifact};

pub(crate) fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 512 && !key.contains(',') && !key.chars().any(char::is_control)
}

pub(crate) fn prefixes(value: &str) -> impl Iterator<Item = &str> {
    value.lines().map(str::trim).filter(|v| !v.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Combined,
    Restore,
    Save,
}

impl Action {
    pub(super) fn named(name: &str) -> Option<Self> {
        match name {
            "actions/cache" => Some(Self::Combined),
            "actions/cache/restore" => Some(Self::Restore),
            "actions/cache/save" => Some(Self::Save),
            _ => None,
        }
    }

    pub(crate) fn step(action: &str) -> Option<Self> {
        Self::named(action.strip_suffix("@v4")?)
    }

    pub(crate) fn validate(self, name: &str, value: Option<&Value>) -> Check<()> {
        // Reject unknown inputs even if their values depend on earlier steps.
        match name {
            "key" | "path" => {}
            "restore-keys" | "fail-on-cache-miss" | "lookup-only" if self != Self::Save => {}
            _ => return Err("unsupported cache input"),
        }
        let Some(value) = value else {
            return Ok(());
        };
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
            "path" => artifact::Upload::cache(text)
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
}
