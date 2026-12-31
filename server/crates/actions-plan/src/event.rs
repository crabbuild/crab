//! Ordered path, branch and tag filters for workflow events and file selection.
use super::{Check, Value, names};
use regex::Regex;
use serde::Deserialize;

pub const PATHS_REQUIRED: &str = "path filter needs a complete changed-path comparison";
pub const MAX_CHANGED_PATHS: usize = 300;

pub fn filter(
    options: &Value,
    include: &str,
    ignore: &str,
    values: Option<&[String]>,
) -> Check<bool> {
    let (patterns, invert) = match (options.get(include), options.get(ignore)) {
        (None, None) => return Ok(true),
        (Some(_), Some(_)) => return Err("cannot combine include and ignore filters"),
        (Some(v), None) => (names(Some(v))?, false),
        (None, Some(v)) => (names(Some(v))?, true),
    };
    let values = values.ok_or(PATHS_REQUIRED)?;
    // Long lists of literal paths need no regex compilation. Bound wildcard
    // work separately while preserving the order of exclusions.
    if patterns.len() > 256
        || patterns.iter().filter(|p| p.contains(SPECIAL)).count() > 64
        || values.len() > MAX_CHANGED_PATHS
        || patterns.iter().all(|p| p.starts_with('!'))
    {
        return Err("invalid or excessive event filters");
    }
    let mut matches = vec![invert; values.len()];
    for raw in patterns {
        let (pattern, positive) = if let Some(p) = raw.strip_prefix('!') {
            if invert {
                return Err("ignore filters cannot contain negative patterns");
            }
            (p, false)
        } else {
            (raw, !invert)
        };
        let glob = compile_filter(pattern)?;
        for (selected, value) in matches.iter_mut().zip(values) {
            if glob.is_match(value) {
                *selected = positive
            }
        }
    }
    Ok(matches.contains(&true))
}

pub enum Pattern<'a> {
    Literal(&'a str),
    Glob(Regex),
}

impl Pattern<'_> {
    pub fn is_match(&self, value: &str) -> bool {
        match self {
            Self::Literal(name) => *name == value,
            Self::Glob(regex) => regex.is_match(value),
        }
    }
}

const SPECIAL: [char; 5] = ['*', '?', '+', '[', ']'];

/// A pattern for paths of files. The other special characters mean something
/// else there than in the filters of events.
pub fn compile(pattern: &str) -> Check<Pattern<'_>> {
    if pattern.contains(['?', '+', '[', ']']) {
        return Err("unsupported event glob");
    }
    compile_filter(pattern)
}

/// A signed, positive tag pattern. Compile once when loading the approval.
#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct TagPattern(String, Option<Regex>);

impl TryFrom<String> for TagPattern {
    type Error = &'static str;

    fn try_from(raw: String) -> Check<Self> {
        if raw.starts_with('!') {
            return Err("tag approvals use positive patterns");
        }
        let glob = match compile_filter(&raw)? {
            Pattern::Literal(_) => None,
            Pattern::Glob(regex) => Some(regex),
        };
        Ok(Self(raw, glob))
    }
}

impl From<TagPattern> for String {
    fn from(pattern: TagPattern) -> Self {
        pattern.0
    }
}

impl TagPattern {
    pub fn matches(&self, tag: &str) -> bool {
        self.1
            .as_ref()
            .map_or_else(|| self.0 == tag, |glob| glob.is_match(tag))
    }
}

fn compile_filter(pattern: &str) -> Check<Pattern<'_>> {
    if pattern.is_empty() || pattern.len() > 256 || pattern.contains('\\') {
        return Err("unsupported event glob");
    }
    if !pattern.contains(SPECIAL) {
        return Ok(Pattern::Literal(pattern));
    }
    let mut re = String::from(r"(?s)\A");
    let mut chars = pattern.chars().peekable();
    // As on GitHub, ? and + repeat the item before them.
    let mut item = false;
    while let Some(c) = chars.next() {
        let repeat = matches!(c, '?' | '+');
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    re.push_str("(?:.*/)?")
                } else {
                    re.push_str("(?:.*)")
                }
            }
            '*' => re.push_str("(?:[^/]*)"),
            '?' | '+' if item => re.push(c),
            '[' => {
                let mut set = String::new();
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '-') {
                    set.push(c);
                }
                if set.is_empty() || chars.next() != Some(']') {
                    return Err("unsupported event glob");
                }
                re.extend(["[", &set, "]"]);
            }
            '?' | '+' | ']' => return Err("unsupported event glob"),
            literal => re.push_str(&regex::escape(&literal.to_string())),
        }
        item = !repeat;
    }
    re.push_str(r"\z");
    Regex::new(&re)
        .map(Pattern::Glob)
        .map_err(|_| "invalid event glob")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_later_include_restores_an_excluded_path() {
        let options = json!({"paths":["src/**","!src/lib.rs","src/lib.rs"]});
        let matches = |paths| filter(&options, "paths", "paths-ignore", paths);
        assert_eq!(matches(None), Err(PATHS_REQUIRED));
        assert!(matches(Some(&["src/lib.rs".into()])).unwrap());
    }
}
