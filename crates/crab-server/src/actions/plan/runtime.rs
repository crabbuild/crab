//! Evaluate frozen steps and job outputs against one authenticated, bounded observation.
//! Only workspace digests cross the sandbox boundary. Never open a host path.
use super::{
    Change, Check, Fields, Plan, Value, composite,
    condition::{self, Context},
    event, schedule, source,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// shell.cjs creates both roots in each fresh Linux sandbox. Neither
// may depend on observations or workflow environment overrides.
pub(super) const WORKSPACE: &str = "/tmp/job/workspace";
pub(super) const RUNNER_TEMP: &str = "/tmp/job/temp";
/// Holds the repositories of shared actions, each commit in its own folder.
pub(crate) const ACTIONS: &str = "/tmp/job/actions";
/// The most steps of a job. The runner checks the same number.
pub(crate) const MAX_STEPS: usize = 48;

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
    pub file_scope: Option<BTreeSet<condition::Scope>>,
    pub files: Option<BTreeMap<String, [u8; 32]>>,
    // The composite actions around the current step, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<composite::Call>,
}

// Every pattern starts at the workspace root, with or without a slash.
// The flag is false for an exclusion, which only ever removes files.
pub(super) fn hash_pattern(raw: &str) -> Check<(&str, event::Pattern<'_>, bool)> {
    let (pattern, include) = raw.strip_prefix('!').map_or((raw, true), |p| (p, false));
    let pattern = match relative_to(pattern, WORKSPACE)
        .or_else(|| pattern.strip_prefix("./"))
        .or_else(|| pattern.strip_prefix('/'))
        .unwrap_or(pattern)
    {
        "." => "**",
        pattern => pattern,
    };
    if !super::checkout_path(pattern) {
        return Err("unsupported hashFiles pattern");
    }
    let glob = event::compile(pattern).map_err(|_| "unsupported hashFiles pattern")?;
    Ok((pattern, glob, include))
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
                .calls
                .last()
                .map_or(&self.steps, |call| &call.steps)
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
        let files = self
            .files
            .as_ref()
            .ok_or("hashFiles could not read every file it needs")?;
        if patterns.len() > 32 {
            return Err("too many hashFiles patterns");
        }
        let mut selected = vec![false; files.len()];
        for arg in patterns {
            let raw = arg
                .as_ref()
                .and_then(Value::as_str)
                .ok_or("expected hashFiles pattern")?;
            let (pattern, glob, include) = hash_pattern(raw)?;
            if include
                && let Some(scope) = &self.file_scope
                && !scope.contains(&condition::hash_scope(pattern))
            {
                return Err("incomplete workspace inventory");
            }
            for (flag, path) in selected.iter_mut().zip(files.keys()) {
                if !super::checkout_path(path) {
                    return Err("invalid workspace path");
                }
                // A directory that matches includes everything below it.
                if std::iter::successors(Some(path.as_str()), |path| {
                    path.rsplit_once('/').map(|(parent, _)| parent)
                })
                .any(|path| glob.is_match(path))
                {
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

#[derive(Default, Serialize)]
pub(crate) struct Instruction {
    pub step: Option<Fields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    github_env: Option<Fields>,
    id: Option<String>,
    pub count: usize,
    file_scope: Option<BTreeSet<condition::Scope>>,
    // Bytes that the outcomes of later named steps add to the job state.
    reserve: usize,
    // Replaces the state of the runner where a composite action starts or ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<composite::State>,
    // Why the step cannot run. It fails like any other step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    // Static labels stay on the host and never enter the command manifest.
    #[serde(skip)]
    pub labels: Vec<String>,
    /// The commits that the shared actions of the job come from, and their
    /// repositories. The host hands them over before the first step.
    #[serde(skip)]
    pub actions: BTreeMap<String, Uuid>,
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
            // Calls of a workflow can give the same job other permissions. The
            // legs of its matrix share their steps and permissions.
            for group in self.groups.iter().filter(|g| !g.call) {
                let Some(leg) = group.legs.first() else {
                    continue;
                };
                let Some(job) = self.jobs.get(leg.start) else {
                    return false;
                };
                if job.workflow == *path
                    && !self
                        .layout(&doc["jobs"][&group.name])
                        .is_ok_and(|layout| supported_job(&layout, job.contents_read))
                {
                    return false;
                }
            }
        }
        true
    }

    // The workflow that defines a job. A call can take it from another file.
    fn document(&self, job: usize) -> Check<Value> {
        let source = self.sources.get(&self.jobs[job].workflow);
        Ok(source::parse(source.ok_or("missing workflow")?, &mut None)?.0)
    }

    // Project only documented fields. A complete event can contain private
    // metadata and must never become part of the shell environment.
    fn job_environment(&self, name: &str) -> Fields {
        let mut env = Fields::from_iter([("GITHUB_JOB".into(), Value::from(name))]);
        for key in [
            "base_ref",
            "event_name",
            "head_ref",
            "ref",
            "ref_name",
            "ref_type",
            "repository",
            "repository_owner",
            "run_id",
            "run_attempt",
            "sha",
            "workflow",
        ] {
            // Only a pull request has a head and a base. Other events set both
            // to an empty string, as on GitHub, so that `set -u` accepts them.
            let value = self.github.get(key).cloned();
            env.insert(
                format!("GITHUB_{}", key.to_ascii_uppercase()),
                value.unwrap_or_else(|| "".into()),
            );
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
            |i, group, scope| {
                if i == job {
                    let doc = self.document(i)?;
                    let definition = Definition::new(&doc, &group.name, scope);
                    let layout = self.layout(definition.job)?;
                    let mut instruction = definition.instruction(&layout, index, runtime)?;
                    if instruction
                        .step
                        .as_ref()
                        .and_then(|s| s.get("uses"))
                        .and_then(Value::as_str)
                        .is_some_and(|v| v.starts_with("actions/checkout@"))
                        && !self.jobs[i].contents_read
                    {
                        return Err("checkout requires contents read permission");
                    }
                    if index == 0 {
                        // Bind defaults even when the first step is skipped.
                        instruction.github_env = Some(self.job_environment(&group.name));
                        instruction.actions = layout.shared();
                    }
                    prepared = Some(instruction);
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

    /// Passes on the results of the composite actions that ended with a step. The
    /// reason tells why one of their outputs could not be evaluated.
    pub(crate) fn settle(
        &self,
        changes: &BTreeMap<usize, Change>,
        job: usize,
        index: usize,
        runtime: &Observation,
    ) -> Check<(Observation, Option<&'static str>)> {
        let mut observed = runtime.clone();
        let mut reason = None;
        self.walk(
            changes,
            |i, group, scope| {
                if i == job {
                    let doc = self.document(i)?;
                    let definition = Definition::new(&doc, &group.name, scope);
                    let layout = self.layout(definition.job)?;
                    reason = layout.settle(index, &definition, &mut observed)?;
                }
                Ok(())
            },
            |_, _| {},
        )?;
        Ok((observed, reason))
    }

    // Evaluate outputs while the whole inventory of the last step is at
    // hand. Only their values enter the durable result of the job.
    pub(crate) fn job_outputs(
        &self,
        changes: &BTreeMap<usize, Change>,
        job: usize,
        runtime: &Observation,
    ) -> Check<Fields> {
        let mut outcome = schedule::Outcome::default();
        self.walk(
            changes,
            |i, group, scope| {
                if i != job || group.outputs.is_empty() {
                    return Ok(());
                }
                let doc = self.document(i)?;
                let definition = Definition::new(&doc, &group.name, scope);
                let mut observed = runtime.clone();
                observed.env = definition.environment(runtime)?;
                let context = definition.context(&observed);
                for (name, template) in &group.outputs {
                    let value = context.template(template)?.ok_or("unresolved job output")?;
                    let text = condition::text(&value)?;
                    outcome
                        .outputs
                        .insert(name.to_ascii_lowercase(), Value::from(text));
                }
                Ok(())
            },
            |_, _| {},
        )?;
        let size = serde_json::to_vec(&outcome).map_err(|_| "invalid job output")?;
        if size.len() > schedule::Outcome::BYTES {
            return Err("job outputs exceed 2 KiB");
        }
        Ok(outcome.outputs)
    }
}

fn supported_job(layout: &composite::Layout, read: bool) -> bool {
    let steps = &layout.steps;
    (1..=MAX_STEPS).contains(&steps.len())
        && steps.iter().enumerate().all(|(index, entry)| {
            let uses = entry.step.get("uses").and_then(Value::as_str);
            match uses {
                _ if entry.program.is_some() => true,
                None => entry.step.get("run").is_some_and(Value::is_string),
                // The catalog holds only actions that the runner implements.
                Some(name) => !name.starts_with("actions/checkout@") || (read && index == 0),
            }
        })
}

pub(super) fn label(step: &Fields) -> String {
    ["name", "uses", "id"]
        .iter()
        .find_map(|&key| {
            step.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && !value.contains("${{"))
        })
        .unwrap_or("Run shell command")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect()
}

/// A job and what all its steps can read.
pub(super) struct Definition<'a> {
    workflow: &'a Value,
    job: &'a Value,
    scope: &'a Context<'a>,
}

impl<'a> Definition<'a> {
    fn new(workflow: &'a Value, name: &str, scope: &'a Context<'a>) -> Self {
        Self {
            workflow,
            job: &workflow["jobs"][name],
            scope,
        }
    }

    /// What the expressions of a step see, inside its composite action if any.
    pub(super) fn context<'b>(&'b self, runtime: &'b Observation) -> Context<'b> {
        // Planning has checked every step ID.
        static CHECKED: BTreeSet<String> = BTreeSet::new();
        Context {
            step: Some(&CHECKED),
            runtime: Some(runtime),
            ..*self.scope
        }
    }

    fn instruction(
        &self,
        layout: &composite::Layout,
        index: usize,
        runtime: &Observation,
    ) -> Check<Instruction> {
        let entry = layout.steps.get(index).ok_or("invalid step index")?;
        let step = &entry.step;
        layout.check(index, runtime)?;
        let mut observed = runtime.clone();
        let refused = layout.open(index, self, &mut observed);
        let mut prepared = Instruction {
            id: step.get("id").and_then(Value::as_str).map(str::to_owned),
            count: layout.steps.len(),
            file_scope: layout.file_scope(index, &self.job["outputs"]),
            reserve: layout.reserve(index + 1),
            state: layout.turns(index).then(|| observed.state()),
            labels: layout.labels(),
            ..Default::default()
        };
        if let Some(reason) = refused {
            prepared.step = Some(Fields::new());
            prepared.error = Some(format!("This action could not start: {reason}."));
            return Ok(prepared);
        }
        if observed.closed() {
            return Ok(prepared);
        }
        // The definition was valid, but values of earlier steps can still break
        // an expression. That fails this step, and always() steps still run.
        let failure = match self.enter(step, &observed) {
            Ok(None) => return Ok(prepared),
            Ok(Some(observed)) => {
                let mut step = step.clone();
                let result = self.expand(entry, &mut step, &observed);
                if result.is_err() {
                    // GitHub lets a job continue only after the condition passed.
                    step.retain(|key, value| key == "continue-on-error" && value.is_boolean());
                }
                prepared.step = Some(step);
                result.err()
            }
            Err(reason) => {
                prepared.step = Some(Fields::new());
                Some(reason)
            }
        };
        let what = if entry.program.is_some() {
            "action"
        } else {
            "step"
        };
        prepared.error = failure.map(|reason| format!("This {what} could not start: {reason}."));
        Ok(prepared)
    }

    // Resolve the environment, then the condition. None skips the step.
    pub(super) fn enter(&self, step: &Fields, runtime: &Observation) -> Check<Option<Observation>> {
        let mut observed = runtime.clone();
        observed.env = self.environment(runtime)?;
        // Siblings in the env map of the step must all evaluate against the same
        // prior values.
        if let Some(env) = step.get("env") {
            let local = resolve_env(env, &self.context(&observed))?;
            observed.env.extend(local);
        }
        let enabled = self
            .context(&observed)
            .condition(step.get("if"))?
            .ok_or("unresolved step condition")?;
        Ok(enabled.then_some(observed))
    }

    fn expand(
        &self,
        entry: &composite::Entry,
        step: &mut Fields,
        observed: &Observation,
    ) -> Check<()> {
        let context = self.context(observed);
        let env = &observed.env;
        step.remove("if");
        step.insert(
            "env".into(),
            serde_json::to_value(env).map_err(|_| "invalid environment")?,
        );
        if let Some(call) = observed.calls.last() {
            // The defaults of a workflow do not reach into an action.
            step.insert("action_path".into(), call.path.as_str().into());
        } else if step.contains_key("run") {
            for key in ["shell", "working-directory"] {
                if let Some(v) = self.job["defaults"]["run"]
                    .get(key)
                    .or_else(|| self.workflow["defaults"]["run"].get(key))
                {
                    step.entry(key).or_insert_with(|| v.clone());
                }
            }
        }
        // A failure in a later value must still find this one resolved.
        for key in [
            "continue-on-error",
            "name",
            "run",
            "shell",
            "working-directory",
            "timeout-minutes",
        ] {
            if let Some(v) = step.get_mut(key) {
                *v = context.template(v)?.ok_or("unresolved step value")?;
            }
        }
        if let Some(v) = step.get_mut("timeout-minutes") {
            let minutes = v.as_u64().ok_or("invalid step timeout")?;
            *v = minutes.min(super::MAX_MINUTES).into();
        }
        if let Some(program) = &entry.program {
            program.load(entry, step, &context, observed)?;
        } else if let Some(args) = step.get_mut("with").and_then(Value::as_object_mut) {
            for value in args.values_mut() {
                *value = context.resolve(value)?;
            }
        }
        if step
            .get("shell")
            .is_some_and(|v| !super::supported_shell(v))
        {
            return Err("unsupported shell");
        }
        // A previous step can supply the directory only after admission.
        if let Some(path) = step.get_mut("working-directory") {
            let relative = path
                .as_str()
                .and_then(super::run_directory)
                .ok_or("invalid working directory")?;
            *path = Value::from(relative);
        }
        if let Some(cmd) = step.get_mut("run") {
            let script = condition::text(cmd)?;
            if script.trim().is_empty() || script.contains('\0') || script.len() > 16 * 1024 {
                return Err("invalid expanded step command");
            }
            *cmd = Value::String(script);
        }
        if env
            .iter()
            .map(|(k, v)| k.len() + v.len() + 2)
            .sum::<usize>()
            > 32768
        {
            return Err("environment exceeds 32 KiB");
        }
        // The same delivery also carries the files of an artifact step and the
        // state of the job.
        let size = serde_json::to_vec(step).map_err(|_| "invalid step value")?;
        if size.len() > 48 * 1024 {
            return Err("encoded step exceeds 48 KiB");
        }
        Ok(())
    }

    // What earlier steps wrote to GITHUB_ENV overrides the job, and that the
    // workflow. The step that uses a composite action overrides them all.
    pub(super) fn environment(&self, runtime: &Observation) -> Check<BTreeMap<String, String>> {
        let mut env = resolve_env(&self.workflow["env"], self.scope)?;
        env.extend(resolve_env(&self.job["env"], self.scope)?);
        env.extend(runtime.env.clone());
        env.extend(runtime.calls.iter().flat_map(|call| call.env.clone()));
        Ok(env)
    }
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
