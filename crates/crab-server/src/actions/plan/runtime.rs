//! Evaluate frozen job outputs against one authenticated, bounded observation.
//! Only workspace digests cross the sandbox boundary. Never open a host path.
use super::{Check, Value, event};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub failed: bool,
    pub steps: BTreeMap<String, Step>,
    pub env: BTreeMap<String, String>,
    pub runner: BTreeMap<String, String>,
    // None means the executor supplied no inventory. An empty complete
    // inventory is the only evidence that no workspace files exist.
    pub files: Option<BTreeMap<String, [u8; 32]>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    pub outcome: String,
    pub conclusion: String,
    pub outputs: BTreeMap<String, String>,
}

impl Observation {
    pub(super) fn property(
        &self,
        scope: &str,
        key: &str,
        field: Option<&str>,
        output: Option<&str>,
    ) -> Value {
        let lookup = |values: &BTreeMap<String, String>, name: &str| {
            values
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| Value::from(v.as_str()))
                .unwrap_or_else(|| Value::from(""))
        };
        match scope {
            "env" => lookup(&self.env, key),
            "runner" => lookup(&self.runner, key),
            "job" => Value::from(if self.failed { "failure" } else { "success" }),
            _ => match self
                .steps
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, step)| step)
            {
                None => Value::from(""),
                Some(step) => match field {
                    Some("outcome") => Value::from(step.outcome.as_str()),
                    Some("conclusion") => Value::from(step.conclusion.as_str()),
                    _ => lookup(&step.outputs, output.unwrap_or_default()),
                },
            },
        }
    }

    pub(super) fn hash_files(&self, patterns: &[Option<Value>]) -> Check<Value> {
        let files = self.files.as_ref().ok_or("missing workspace inventory")?;
        if patterns.len() > 32 {
            return Err("too many hashFiles patterns");
        }
        let mut selected = vec![false; files.len()];
        for arg in patterns {
            let raw = arg
                .as_ref()
                .and_then(Value::as_str)
                .ok_or("expected hashFiles pattern")?;
            let (pattern, include) = raw.strip_prefix('!').map_or((raw, true), |p| (p, false));
            let pattern = pattern
                .strip_prefix("./")
                .or_else(|| pattern.strip_prefix('/'))
                .unwrap_or(pattern);
            if !super::checkout_path(pattern) {
                return Err("invalid hashFiles pattern");
            }
            let glob = event::compile(pattern)?;
            for (flag, path) in selected.iter_mut().zip(files.keys()) {
                if !super::checkout_path(path) {
                    return Err("invalid workspace path");
                }
                if glob.is_match(path) {
                    *flag = include;
                }
            }
        }
        if !selected.contains(&true) {
            return Ok(Value::from(""));
        }
        let mut sha = Sha256::new();
        for (include, digest) in selected.into_iter().zip(files.values()) {
            if include {
                sha.update(digest);
            }
        }
        Ok(Value::from(format!("{:x}", sha.finalize())))
    }
}
