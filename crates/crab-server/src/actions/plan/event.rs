//! Filter previews use event facts only, without admitting work or trusting
//! client-supplied comparisons for a check.
use super::{Check, Value, fields, names};
use regex::Regex;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Event {
    WorkflowDispatch {
        #[serde(default)]
        inputs: super::Fields,
    },
    Push {
        branch: String,
        changed_paths: Option<Vec<String>>,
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
            Self::Push {
                branch,
                changed_paths,
            } => ("push", branch, changed_paths, None),
            Self::PullRequest {
                base,
                activity,
                changed_paths,
            } => ("pull_request", base, changed_paths, Some(activity.as_str())),
        };
        if crab_git::validate_push_refname(&format!("refs/heads/{branch}")).is_err() {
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
        if !options.is_null() {
            fields(
                options,
                &[
                    "branches",
                    "branches-ignore",
                    "paths",
                    "paths-ignore",
                    "types",
                ],
            )?;
        }
        if let Some(activity) = activity {
            let types = match options.get("types") {
                None => vec!["opened", "reopened", "synchronize"],
                Some(v) => names(Some(v))?,
            };
            if !types.contains(&activity) {
                return Ok(false);
            }
        } else if options.get("types").is_some() {
            return Err("push cannot specify pull request activities");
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
    let values = values.ok_or("path filter needs a complete changed-path comparison")?;
    if patterns.len() > 64 || values.len() > 300 || patterns.iter().all(|p| p.starts_with('!')) {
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
        let glob = compile(pattern)?;
        for (selected, value) in matches.iter_mut().zip(values) {
            if glob.is_match(value) {
                *selected = positive
            }
        }
    }
    Ok(matches.contains(&true))
}

pub(super) fn compile(pattern: &str) -> Check<Regex> {
    if pattern.is_empty() || pattern.len() > 256 || pattern.contains(['[', ']', '?', '+', '\\']) {
        return Err("unsupported event glob");
    }
    let mut re = String::from(r"(?s)\A");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    re.push_str("(?:.*/)?")
                } else {
                    re.push_str(".*")
                }
            }
            '*' => re.push_str("[^/]*"),
            literal => re.push_str(&regex::escape(&literal.to_string())),
        }
    }
    re.push_str(r"\z");
    Regex::new(&re).map_err(|_| "invalid event glob")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
