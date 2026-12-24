//! Plan and enforce the same artifact boundaries after template expansion.
use super::{
    Check, Value, artifact_path,
    event::{self, Pattern},
};

const INVALID: &str = "invalid artifact path";

/// As on GitHub, the server's maximum shortens a longer time.
pub(crate) fn retention_days(value: &Value) -> Check<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|days| *days >= 0)
        .map(|days| days.min(30))
        .ok_or("invalid artifact retention")
}

pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 128 && name != "." && !name.contains('/') && artifact_path(name)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Root {
    Workspace,
    Temp,
    Home,
}

// Convert only the two known sandbox paths to relative paths. Neither
// arbitrary absolute paths nor siblings such as /tmp/job/home are inputs.
fn relative(value: &str) -> (Root, &str) {
    for (root, kind) in [
        (super::runtime::RUNNER_TEMP, Root::Temp),
        (super::runtime::WORKSPACE, Root::Workspace),
    ] {
        if let Some(path) = super::runtime::relative_to(value, root) {
            return (kind, path);
        }
    }
    (Root::Workspace, value)
}

pub(crate) fn destination(value: &str) -> Check<(Root, &str)> {
    let (root, path) = relative(value);
    artifact_path(path).then_some((root, path)).ok_or(INVALID)
}

pub(crate) struct Upload<'a> {
    pub base: &'a str,
    pub root: Root,
    rules: Vec<(bool, Pattern<'a>)>,
}

impl<'a> Upload<'a> {
    pub(crate) fn parse(value: &'a str) -> Check<Self> {
        Self::rules(value, false)
    }

    pub(crate) fn cache(value: &'a str) -> Check<Self> {
        Self::rules(value, true)
    }

    fn rules(value: &'a str, cache: bool) -> Check<Self> {
        let mut rules = Vec::new();
        let mut root = None;
        let mut base = None;
        if value.len() > 4096 {
            return Err(INVALID);
        }
        for line in value.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let (include, line) = line.strip_prefix('!').map_or((true, line), |s| (false, s));
            // Only cache steps can name the job home. Ignore environment
            // overrides and never resolve a host path or another user's home.
            let (kind, path) = if cache && let Some(path) = line.strip_prefix("~/") {
                (Root::Home, path)
            } else {
                relative(line)
            };
            let path = path
                .strip_suffix('/')
                .unwrap_or(path)
                .trim_start_matches("./");
            if rules.len() >= 64
                || root.replace(kind).is_some_and(|r| r != kind)
                || (kind == Root::Home && path == ".")
                || !artifact_path(&path.replace('*', "x"))
                || path != "."
                    && path
                        .split('/')
                        .any(|s| s == "." || s.contains("**") && s != "**")
            {
                return Err(INVALID);
            }
            let (prefix, pattern) = if let Some((before, _)) = path.split_once('*') {
                let prefix = before.rsplit_once('/').map_or(".", |(dir, _)| dir);
                (prefix, event::compile(path).map_err(|_| INVALID)?)
            } else {
                (path, Pattern::Literal(path))
            };
            // Strip the common ancestor of positive search roots only.
            // An exclusion must never change the archive's directory layout.
            if include {
                let mut common: &str = base.unwrap_or(prefix);
                while common != "."
                    && common != prefix
                    && !prefix
                        .strip_prefix(common)
                        .is_some_and(|tail| tail.starts_with('/'))
                {
                    common = common.rsplit_once('/').map_or(".", |(parent, _)| parent);
                }
                base = Some(common);
            }
            rules.push((include, pattern));
        }
        Ok(Self {
            base: base.ok_or(INVALID)?,
            root: root.ok_or(INVALID)?,
            rules,
        })
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        // A match on a directory selects its descendants. Later rules win.
        for (include, pattern) in self.rules.iter().rev() {
            // The root is not a directory entry. Matching ".*" against
            // a synthetic "." would accidentally select every visible file.
            if matches!(pattern, Pattern::Literal(".")) {
                return *include;
            }
            let mut candidate = path;
            loop {
                if pattern.is_match(candidate) {
                    return *include;
                }
                let Some((parent, _)) = candidate.rsplit_once('/') else {
                    break;
                };
                candidate = parent;
            }
        }
        false
    }
}

#[cfg(test)]
#[path = "artifact_tests.rs"]
mod tests;
