//! Evaluate frozen steps and job outputs against one authenticated, bounded observation.
//! Only workspace digests cross the sandbox boundary. Never open a host path.
use super::{
    Change, Check, Fields, Plan, Value,
    condition::{self, Context},
    event, source,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

// shell.cjs creates both roots in each fresh Linux sandbox. Neither
// may depend on observations or workflow environment overrides.
pub(super) const WORKSPACE: &str = "/tmp/job/workspace";
pub(super) const RUNNER_TEMP: &str = "/tmp/job/temp";

// Match a whole directory component before resolving a sandbox path.
pub(super) fn relative_to<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    match path.strip_prefix(root)? {
        "" | "/" => Some("."),
        rest => rest.strip_prefix('/'),
    }
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub failed: bool,
    pub steps: BTreeMap<String, Step>,
    pub env: BTreeMap<String, String>,
    pub runner: BTreeMap<String, String>,
    // No files means no evidence. A scope restricts which absent files
    // the evaluator can prove missing from this observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_suffixes: Option<BTreeSet<String>>,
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
            let pattern = relative_to(pattern, WORKSPACE)
                .or_else(|| pattern.strip_prefix("./"))
                .or_else(|| pattern.strip_prefix('/'))
                .unwrap_or(pattern);
            if !super::checkout_path(pattern) {
                return Err("invalid hashFiles pattern");
            }
            if include
                && let Some(scope) = &self.file_suffixes
                && !condition::hash_suffix(pattern).is_some_and(|s| scope.contains(s))
            {
                return Err("incomplete workspace inventory");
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

#[derive(Serialize)]
pub(crate) struct Instruction {
    pub step: Option<Fields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    github_env: Option<Fields>,
    id: Option<String>,
    pub count: usize,
    file_suffixes: Option<BTreeSet<String>>,
    #[serde(skip)]
    pub output_files: bool,
    // Static labels stay on the host and never enter the command manifest.
    #[serde(skip)]
    pub labels: Vec<String>,
}

impl Plan {
    // Checkout must precede any untrusted workspace writes. A checkout in
    // a called workflow is subject to the caller's effective permissions.
    pub(crate) fn supports_executor(&self) -> bool {
        if !self.matches_catalog() {
            return false;
        }
        for (path, source) in &self.sources {
            let Ok((doc, _)) = source::parse(source, &mut None) else {
                return false;
            };
            // Matrix legs have the same step definitions but can inherit
            // different permissions through reusable workflow calls.
            for group in self.groups.iter().filter(|g| !g.call) {
                for leg in &group.legs {
                    let Some(job) = self.jobs.get(leg.start) else {
                        return false;
                    };
                    if job.workflow == *path
                        && !supported_job(&doc["jobs"][&group.name], job.contents_read)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    // Project only documented fields. A complete event can contain private
    // metadata and must never become part of the shell environment.
    fn job_environment(&self, name: &str) -> Fields {
        let mut env = Fields::from_iter([("GITHUB_JOB".into(), Value::from(name))]);
        for key in [
            "event_name",
            "ref",
            "ref_name",
            "run_id",
            "run_attempt",
            "sha",
            "workflow",
        ] {
            if let Some(value) = self.github.get(key) {
                env.insert(
                    format!("GITHUB_{}", key.to_ascii_uppercase()),
                    value.clone(),
                );
            }
        }
        env
    }

    pub(crate) fn prepare_step(
        &self,
        changes: &BTreeMap<usize, Change>,
        job: usize,
        index: usize,
        runtime: &Observation,
    ) -> Check<Instruction> {
        let mut prepared = None;
        let states = self.walk(
            changes,
            |i, name, scope| {
                if i == job {
                    let source = self
                        .sources
                        .get(&self.jobs[i].workflow)
                        .ok_or("missing workflow")?;
                    let (doc, _) = source::parse(source, &mut None)?;
                    let job = &doc["jobs"][name];
                    let step = prepare(&doc, job, index, scope, runtime)?;
                    if step
                        .as_ref()
                        .and_then(|s| s.get("uses"))
                        .and_then(Value::as_str)
                        .is_some_and(|v| v.starts_with("actions/checkout@"))
                        && !self.jobs[i].contents_read
                    {
                        return Err("checkout requires contents read permission");
                    }
                    let steps = job["steps"].as_array().ok_or("missing steps")?;
                    let consumer = steps.get(index + 1).unwrap_or(&job["outputs"]);
                    prepared = Some(Instruction {
                        // Bind defaults even when the first step is skipped.
                        github_env: (index == 0).then(|| self.job_environment(name)),
                        file_suffixes: condition::hash_suffixes(consumer),
                        step,
                        id: job["steps"][index]["id"].as_str().map(str::to_owned),
                        output_files: job["outputs"].as_object().is_some_and(|outputs| {
                            outputs
                                .values()
                                .filter_map(Value::as_str)
                                .any(|s| s.to_ascii_lowercase().contains("hashfiles"))
                        }),
                        labels: steps
                            .iter()
                            .map(|step| {
                                ["name", "uses", "id"]
                                    .iter()
                                    .find_map(|&key| {
                                        step[key].as_str().map(str::trim).filter(|value| {
                                            !value.is_empty() && !value.contains("${{")
                                        })
                                    })
                                    .unwrap_or("Run shell command")
                                    .chars()
                                    .filter(|c| !c.is_control())
                                    .take(100)
                                    .collect()
                            })
                            .collect(),
                        count: steps.len(),
                    });
                }
                Ok(())
            },
            |_, _| {},
        )?;
        if states.get(job) != Some(&"queued") {
            return Err("job is not runnable");
        }
        prepared.ok_or("missing step scope")
    }
}

fn supported_job(job: &Value, read: bool) -> bool {
    let Some(steps) = job["steps"].as_array() else {
        return false;
    };
    if !(1..=8).contains(&steps.len()) {
        return false;
    }
    steps
        .iter()
        .enumerate()
        .all(|(index, step)| match step["uses"].as_str() {
            None => step["run"].is_string(),
            Some(name) if name.starts_with("actions/checkout@") => read && index == 0,
            Some(name) => {
                name.starts_with("actions/setup-node@")
                    || super::cache::Action::step(name).is_some()
                    || matches!(
                        name,
                        "actions/upload-artifact@v4" | "actions/download-artifact@v4"
                    )
            }
        })
}

fn prepare(
    doc: &Value,
    job: &Value,
    index: usize,
    scope: &Context<'_>,
    runtime: &Observation,
) -> Check<Option<Fields>> {
    let steps = job["steps"].as_array().ok_or("missing steps")?;
    let step = steps
        .get(index)
        .and_then(Value::as_object)
        .ok_or("invalid step index")?;
    let ids = steps[..index]
        .iter()
        .filter_map(|v| v["id"].as_str().map(str::to_ascii_lowercase))
        .collect::<std::collections::BTreeSet<_>>();
    if runtime.steps.len() != ids.len()
        || !ids
            .iter()
            .all(|id| runtime.steps.keys().any(|k| k.eq_ignore_ascii_case(id)))
    {
        return Err("expected observations for preceding named steps");
    }
    let mut observed = runtime.clone();
    observed.env.clear();
    for layer in [doc, job] {
        observed.env.extend(resolve_env(&layer["env"], scope)?);
    }
    // GITHUB_ENV from earlier steps overrides job defaults. Siblings in
    // the current env map must all evaluate against the same prior values.
    observed.env.extend(runtime.env.clone());
    let context = Context {
        step: Some(&ids),
        runtime: Some(&observed),
        ..*scope
    };
    let local = resolve_env(&steps[index]["env"], &context)?;
    observed.env.extend(local);
    let context = Context {
        step: Some(&ids),
        runtime: Some(&observed),
        ..*scope
    };
    if !context
        .condition(step.get("if"))?
        .ok_or("unresolved step condition")?
    {
        return Ok(None);
    }
    let mut result = step.clone();
    result.remove("if");
    result.insert(
        "env".into(),
        serde_json::to_value(&observed.env).map_err(|_| "invalid environment")?,
    );
    if result.contains_key("run") {
        for key in ["shell", "working-directory"] {
            if let Some(v) = job["defaults"]["run"]
                .get(key)
                .or_else(|| doc["defaults"]["run"].get(key))
            {
                result.entry(key).or_insert_with(|| v.clone());
            }
        }
    }
    for key in [
        "name",
        "run",
        "shell",
        "working-directory",
        "timeout-minutes",
        "continue-on-error",
    ] {
        if let Some(v) = result.get_mut(key) {
            *v = context.template(v)?.ok_or("unresolved step value")?;
        }
    }
    if let Some(args) = result.get_mut("with").and_then(Value::as_object_mut) {
        for value in args.values_mut() {
            *value = context.resolve(value)?;
        }
    }
    // A previous step can supply the directory only after admission.
    if let Some(path) = result.get_mut("working-directory") {
        let relative = path
            .as_str()
            .and_then(super::run_directory)
            .ok_or("invalid working directory")?;
        *path = Value::from(relative);
    }
    if let Some(cmd) = result.get_mut("run") {
        let script = condition::text(cmd)?;
        if script.trim().is_empty() || script.contains('\0') || script.len() > 16 * 1024 {
            return Err("invalid expanded step command");
        }
        *cmd = Value::String(script);
    }
    if observed
        .env
        .iter()
        .map(|(k, v)| k.len() + v.len() + 2)
        .sum::<usize>()
        > 32768
    {
        return Err("environment exceeds 32 KiB");
    }
    Ok(Some(result))
}

fn resolve_env(env: &Value, scope: &Context<'_>) -> Check<BTreeMap<String, String>> {
    env.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let value = scope.template(v)?.ok_or("unresolved environment")?;
            Ok((k.clone(), condition::text(&value)?))
        })
        .collect()
}
