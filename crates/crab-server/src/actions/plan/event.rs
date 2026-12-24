//! Preview and admitted events use the same filters. Only the publication
//! worker supplies authoritative paths for push execution.
use super::{Check, Value, cron, fields, names};
use regex::Regex;
use serde::Deserialize;

pub(super) const PATHS_REQUIRED: &str = "path filter needs a complete changed-path comparison";
pub(crate) const MAX_CHANGED_PATHS: usize = 300;

#[derive(Clone, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Event {
    WorkflowDispatch {
        #[serde(default)]
        inputs: super::Fields,
    },
    /// Without a line, any time of the workflow.
    Schedule {
        cron: Option<String>,
    },
    Tag {
        tag: String,
    },
    Push {
        branch: String,
        changed_paths: Option<Vec<String>>,
    },
    MergeGroup {
        base: String,
    },
    PullRequest {
        base: String,
        activity: String,
        changed_paths: Option<Vec<String>>,
    },
}

impl Event {
    pub(super) fn matches(&self, on: &Value) -> Check<bool> {
        let (name, branch, changed, activity) = match self {
            Self::WorkflowDispatch { .. } => {
                return Err("manual dispatch requires input validation");
            }
            Self::Schedule { cron } => {
                let lines = cron::lines(on)?;
                return Ok(match cron {
                    Some(line) => lines.contains(&line.as_str()),
                    None => !lines.is_empty(),
                });
            }
            Self::Tag { tag } => ("push", tag, &None, None),
            Self::Push {
                branch,
                changed_paths,
            } => ("push", branch, changed_paths, None),
            Self::MergeGroup { base } => ("merge_group", base, &None, Some("checks_requested")),
            Self::PullRequest {
                base,
                activity,
                changed_paths,
            } => ("pull_request", base, changed_paths, Some(activity.as_str())),
        };
        let tag = matches!(self, Self::Tag { .. });
        let namespace = if tag { "tags" } else { "heads" };
        if crab_git::validate_push_refname(&format!("refs/{namespace}/{branch}")).is_err() {
            return Err("invalid event branch");
        }
        let options = match on {
            Value::Object(m) => match m.get(name) {
                Some(v) => v,
                None => return Ok(false),
            },
            other if names(Some(other))?.contains(&name) => &Value::Null,
            _ => return Ok(false),
        };
        if matches!(self, Self::MergeGroup { .. }) {
            if !options.is_null() {
                fields(options, &["types"])?;
            }
            return match options.get("types") {
                None => Ok(true),
                Some(v) => Ok(names(Some(v))?.contains(&"checks_requested")),
            };
        }
        let own = match activity {
            Some(_) => ["types"].as_slice(),
            None => &["tags", "tags-ignore"],
        };
        if !options.is_null() {
            let common = ["branches", "branches-ignore", "paths", "paths-ignore"];
            fields(options, &[&common, own].concat())?;
        }
        if let Some(activity) = activity {
            let types = match options.get("types") {
                None => vec!["opened", "reopened", "synchronize"],
                Some(v) => names(Some(v))?,
            };
            if !types.contains(&activity) {
                return Ok(false);
            }
        } else {
            // Filters on just one namespace exclude the other. Tag pushes
            // never evaluate changed paths.
            let filtered = |[kind, ignored]: [&str; 2]| {
                options.get(kind).or_else(|| options.get(ignored)).is_some()
            };
            let tags = filtered(["tags", "tags-ignore"]);
            let branches = filtered(["branches", "branches-ignore"]);
            if tag {
                return if branches && !tags {
                    Ok(false)
                } else {
                    filter(
                        options,
                        "tags",
                        "tags-ignore",
                        Some(std::slice::from_ref(branch)),
                    )
                };
            }
            if tags && !branches {
                return Ok(false);
            }
        }
        if !filter(
            options,
            "branches",
            "branches-ignore",
            Some(std::slice::from_ref(branch)),
        )? {
            return Ok(false);
        }
        filter(options, "paths", "paths-ignore", changed.as_deref())
    }
}

fn filter(options: &Value, include: &str, ignore: &str, values: Option<&[String]>) -> Check<bool> {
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

pub(super) enum Pattern<'a> {
    Literal(&'a str),
    Glob(Regex),
}

impl Pattern<'_> {
    pub(super) fn is_match(&self, value: &str) -> bool {
        match self {
            Self::Literal(name) => *name == value,
            Self::Glob(regex) => regex.is_match(value),
        }
    }
}

const SPECIAL: [char; 5] = ['*', '?', '+', '[', ']'];

/// A pattern for paths of files. The other special characters mean something
/// else there than in the filters of events.
pub(super) fn compile(pattern: &str) -> Check<Pattern<'_>> {
    if pattern.contains(['?', '+', '[', ']']) {
        return Err("unsupported event glob");
    }
    compile_filter(pattern)
}

/// A signed, positive tag pattern. Compile once when loading the approval.
#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct TagPattern(String, Option<Regex>);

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
    pub(crate) fn matches(&self, tag: &str) -> bool {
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
    fn merge_groups_require_a_distinct_trigger() {
        let group = Event::MergeGroup {
            base: "main".into(),
        };
        assert!(!group.matches(&json!("pull_request")).unwrap());
        assert!(
            group
                .matches(&json!(["pull_request", "merge_group"]))
                .unwrap()
        );
        assert!(
            group
                .matches(&json!({"merge_group":{"types":["checks_requested"]}}))
                .unwrap()
        );
        assert!(
            !group
                .matches(&json!({"merge_group":{"types":["destroyed"]}}))
                .unwrap()
        );
        assert!(
            group
                .matches(&json!({"merge_group":{"paths":["**"]}}))
                .is_err()
        );
    }

    #[test]
    fn large_literal_lists_keep_order_without_expanding_the_wildcard_budget() {
        let push = Event::Push {
            branch: "main".into(),
            changed_paths: Some(vec!["src/lib.rs".into()]),
        };
        let matches = |paths: &[&str]| push.matches(&json!({"push":{"paths":paths}}));
        let mut paths = vec!["docs/readme"; 253];
        paths.extend(["src/**", "!src/lib.rs"]);
        assert!(!matches(&paths).unwrap());
        paths.push("src/lib.rs");
        assert!(matches(&paths).unwrap());
        paths.push("other");
        assert!(matches(&paths).is_err());
        assert!(matches(&["src/*"; 65]).is_err());
    }

    #[test]
    fn a_filter_repeats_and_selects_characters_as_on_github() {
        let matches = |pattern: &str, branch: &str| {
            let filters = json!({"push": {"branches": [pattern]}});
            let branch = branch.to_owned();
            Event::Push {
                branch,
                changed_paths: None,
            }
            .matches(&filters)
        };
        for (pattern, selected, other) in [
            ("v[0-9]+", "v12", "v"),
            ("[0-9].x", "3.x", "33.x"),
            ("[A-Za-z]*", "Topic", "1topic"),
            ("fixe?s", "fixs", "fixees"),
            ("release/**?", "release/a/b", "releases"),
            ("a.b+", "a.bb", "a.b/b"),
        ] {
            assert!(matches(pattern, selected).unwrap(), "{pattern}");
            assert!(!matches(pattern, other).unwrap(), "{pattern}");
        }
        for pattern in [
            "?", "+a", "a??", "a?+", "[", "[]", "[^a]", "[a", "a]", "a\\*",
        ] {
            assert!(matches(pattern, "a").is_err(), "{pattern}");
        }
    }

    #[test]
    fn tag_filters_never_need_a_path_comparison() {
        let tag = Event::Tag { tag: "v2.0".into() };
        for (options, expected) in [
            (json!({"branches":["**"]}), false),
            (json!({"tags":["v*"],"paths":["docs/**"]}), true),
            (json!({"tags":["v*", "!v2.*"]}), false),
            (
                json!({"tags-ignore":["rc*"],"branches-ignore":["main"]}),
                true,
            ),
        ] {
            assert_eq!(tag.matches(&json!({"push":options})).unwrap(), expected);
        }
    }

    #[test]
    fn a_push_that_names_only_tags_selects_no_branch() {
        let push = Event::Push {
            branch: "main".into(),
            changed_paths: None,
        };
        for (filters, selected) in [
            (json!({"tags": ["v*"]}), false),
            (json!({"tags-ignore": ["v*"]}), false),
            (json!({"tags": ["v*"], "branches": ["main"]}), true),
            (json!({"tags": ["v*"], "branches-ignore": ["main"]}), false),
        ] {
            assert_eq!(push.matches(&json!({"push": filters})).unwrap(), selected);
        }
        let pull = pull_request("main", "opened");
        assert!(
            pull.matches(&json!({"pull_request": {"tags": ["v*"]}}))
                .is_err()
        );
        assert!(
            push.matches(&json!({"push": {"types": ["opened"]}}))
                .is_err()
        );
    }

    fn pull_request(base: &str, activity: &str) -> Event {
        Event::PullRequest {
            base: base.into(),
            activity: activity.into(),
            changed_paths: None,
        }
    }

    #[test]
    fn ordered_exclusions_and_reinclusions_apply_to_each_changed_path() {
        let filters = json!({"push":{"branches":["release/**","!release/old/**"],"paths":["**/*.rs","!vendor/**","vendor/keep.rs"]}});
        let push = |branch: &str, paths: Option<Vec<String>>| {
            Event::Push {
                branch: branch.into(),
                changed_paths: paths,
            }
            .matches(&filters)
        };
        assert!(push("release/old/v2", None).is_ok_and(|v| !v));
        assert!(push("release/v2", None).is_err());
        assert!(!push("release/v2", Some(vec!["vendor/x.rs".into()])).unwrap());
        assert!(push("release/v2", Some(vec!["vendor/keep.rs".into()])).unwrap());
        assert!(push("release/v2", Some(vec!["lib.rs".into()])).unwrap());
    }

    #[test]
    fn pull_filters_use_base_and_activity_and_require_a_nonignored_change() {
        let pr = Event::PullRequest {
            base: "main".into(),
            activity: "closed".into(),
            changed_paths: Some(vec!["docs/readme".into(), "src/lib.rs".into()]),
        };
        assert!(!pr.matches(&json!("pull_request")).unwrap());
        assert!(pr.matches(&json!({"pull_request":{"types":["closed"],"branches":["main"],"paths-ignore":["docs/**"]}})).unwrap());
        assert!(
            !pr.matches(&json!({"pull_request":{"types":["closed"],"paths-ignore":["**"]}}))
                .unwrap()
        );
    }
}
