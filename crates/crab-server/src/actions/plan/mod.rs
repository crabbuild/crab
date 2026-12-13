//! Bound and freeze the manual workflow graph before submitting any Cell mutation.
mod condition;
mod event;
mod matrix;
pub(crate) use event::Event;

use super::Discovery;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

type Fields = Map<String, Value>;
type Check<T> = Result<T, &'static str>;
const CATALOG: &str = include_str!("../../../tests/actions/inputs.sha256");

#[derive(Deserialize, Serialize)]
pub(crate) struct Plan {
    sources: BTreeMap<String, String>,
    pins: BTreeMap<String, String>,
    catalog: String,
    pub jobs: Vec<Job>,
    pub concurrency: Option<Concurrency>,
    pub job_groups: BTreeMap<usize, Concurrency>,
    contexts: BTreeMap<String, Fields>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Concurrency {
    pub group: String,
    cancel_in_progress: bool,
}

impl Plan {
    pub(crate) fn digest(&self) -> crate::cells::Result<String> {
        Ok(blake3::hash(&serde_json::to_vec(self)?).to_string())
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Job {
    id: String,
    workflow: String,
    runner: String,
    needs: Vec<String>,
    matrix: Fields,
    timeout_minutes: u64,
    max_parallel: u64,
    fail_fast: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<uuid::Uuid>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Diagnostic {
    path: String,
    line: Option<usize>,
    reason: &'static str,
}

fn identifier(s: &str) -> bool {
    s.len() <= 100
        && s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn scalar(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.contains("${{") && !s.contains('\0'),
        Value::Bool(_) | Value::Number(_) => true,
        _ => false,
    }
}

fn fields<'a>(v: &'a Value, allowed: &[&str]) -> Check<&'a Fields> {
    let m = v.as_object().ok_or("expected a mapping")?;
    if !m.keys().all(|k| allowed.contains(&k.as_str())) {
        return Err("unknown or unsupported workflow key");
    }
    Ok(m)
}

fn values(v: Option<&Value>) -> Check<Fields> {
    match v {
        Some(v) => v.as_object().cloned().ok_or("expected named values"),
        None => Ok(Fields::new()),
    }
}

fn names(v: Option<&Value>) -> Check<Vec<&str>> {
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

fn inputs(on: &Value, event: &str, mut supplied: Fields) -> Check<Fields> {
    let mut result = Fields::new();
    let options = match on {
        Value::Object(map) => map
            .get(event)
            .ok_or("workflow does not declare this trigger")?,
        other if names(Some(other))?.contains(&event) => &Value::Null,
        _ => return Err("workflow does not declare this trigger"),
    };
    if !options.is_null() {
        fields(
            options,
            if event == "workflow_call" {
                &["inputs", "outputs"]
            } else {
                &["inputs"]
            },
        )?;
    }
    for (key, spec) in values(options.get("inputs"))? {
        let spec = fields(
            &spec,
            &["type", "description", "required", "default", "options"],
        )?;
        let kind = spec
            .get("type")
            .and_then(Value::as_str)
            .ok_or("input type required")?;
        if !identifier(&key) || spec.get("required").is_some_and(|v| !v.is_boolean()) {
            return Err("invalid input declaration");
        }
        let value = match supplied
            .remove(&key)
            .or_else(|| spec.get("default").cloned())
        {
            Some(v) => v,
            None if spec.get("required") == Some(&Value::Bool(true)) => {
                return Err("missing required input");
            }
            None => match kind {
                "boolean" => Value::Bool(false),
                "number" => Value::from(0),
                _ => Value::String(String::new()),
            },
        };
        if !scalar(&value)
            || !match kind {
                "string" => value.is_string(),
                "number" => value.is_number(),
                "boolean" => value.is_boolean(),
                "choice" if event == "workflow_dispatch" => {
                    value.is_string()
                        && spec
                            .get("options")
                            .and_then(Value::as_array)
                            .is_some_and(|opts| {
                                opts.iter().all(Value::is_string) && opts.contains(&value)
                            })
                }
                _ => false,
            }
        {
            return Err("invalid workflow input");
        }
        result.insert(key, value);
    }
    if !supplied.is_empty() {
        return Err("undeclared workflow input");
    }
    Ok(result)
}

fn resolve(v: &Value, matrix: &Fields, inputs: &Fields) -> Check<Value> {
    if scalar(v) {
        return Ok(v.clone());
    }
    let expr = v
        .as_str()
        .and_then(|s| s.strip_prefix("${{"))
        .and_then(|s| s.strip_suffix("}}"))
        .ok_or("expected scalar or expression")?;
    let (context, name) = expr
        .trim()
        .split_once('.')
        .ok_or("invalid planning expression")?;
    let map = match context {
        "matrix" => matrix,
        "inputs" => inputs,
        _ => return Err("unsupported planning context"),
    };
    map.get(name).cloned().ok_or("unknown planning variable")
}

fn permissions(v: Option<&Value>) -> Check<()> {
    if let Some(v) = v
        && !fields(v, &["contents"])?
            .values()
            .all(|v| v == "read" || v == "none")
    {
        return Err("unsupported workflow permissions");
    }
    Ok(())
}

fn environment(fields: &Fields) -> Check<usize> {
    let Some(value) = fields.get("env") else {
        return Ok(0);
    };
    let vars = value.as_object().ok_or("invalid environment mapping")?;
    let mut total = 0;
    for (k, v) in vars {
        if k.is_empty()
            || k.contains(['=', '\0'])
            || !(v.is_boolean() || v.is_number() || v.is_string())
        {
            return Err("invalid environment entry");
        }
        total += k.len() + v.to_string().len() + 2;
    }
    if total > 32768 {
        return Err("environment exceeds 32 KiB");
    }
    Ok(total)
}

// The planning catalog only describes the inputs exercised offline. A pin is
// evidence of a required artifact, never authority to run an unsigned bundle.
fn steps(
    job: &Fields,
    pins: &mut BTreeMap<String, String>,
    inherited: usize,
    context: &condition::Context<'_>,
    matrix: &Fields,
) -> Check<()> {
    let steps = job
        .get("steps")
        .and_then(Value::as_array)
        .ok_or("missing job steps")?;
    if !(1..=64).contains(&steps.len()) {
        return Err("invalid step count");
    }
    let mut ids = BTreeSet::new();
    for step in steps {
        let step = fields(
            step,
            &[
                "id",
                "name",
                "if",
                "env",
                "uses",
                "with",
                "run",
                "shell",
                "working-directory",
                "continue-on-error",
                "timeout-minutes",
            ],
        )?;
        if inherited + environment(step)? > 32768 {
            return Err("environment exceeds 32 KiB");
        }
        // Only earlier step IDs exist at this boundary. Validate the expression
        // now and leave its final outcome to the step runner.
        let scope = condition::Context {
            step: Some((matrix, &ids)),
            ..*context
        };
        scope.enabled(step.get("if"))?;
        if let Some(v) = step.get("timeout-minutes")
            && !matches!(resolve(v, matrix, context.inputs)?.as_u64(), Some(1..=60))
        {
            return Err("invalid step timeout");
        }
        if let Some(v) = step.get("continue-on-error")
            && !resolve(v, matrix, context.inputs)?.is_boolean()
        {
            return Err("invalid step continue-on-error");
        }
        if let Some(id) = step.get("id")
            && !id.as_str().is_some_and(|s| identifier(s) && ids.insert(s))
        {
            return Err("invalid or duplicate step ID");
        }
        match (step.get("uses"), step.get("run")) {
            (None, Some(Value::String(cmd)))
                if !cmd.trim().is_empty()
                    && cmd.len() <= 16 * 1024
                    && !step.contains_key("with") => {}
            (Some(Value::String(action)), None)
                if !step.contains_key("shell") && !step.contains_key("working-directory") =>
            {
                let (name, reference) = action.split_once('@').ok_or("expected a pinned action")?;
                let name = name
                    .strip_prefix("actions/")
                    .ok_or("action absent from catalog")?;
                let archive = CATALOG
                    .lines()
                    .find_map(|line| {
                        let (checksum, file) = line.split_once("  ")?;
                        let sha = file
                            .strip_prefix(name)?
                            .strip_prefix('-')?
                            .strip_suffix(".tar.gz")?;
                        (sha.len() == 40 && (reference == "v4" || reference == sha))
                            .then(|| format!("{sha}:{checksum}"))
                    })
                    .ok_or("action revision absent from catalog")?;
                let mut args = values(step.get("with"))?;
                for value in args.values_mut() {
                    *value = resolve(value, matrix, context.inputs)?;
                }
                if !match name {
                    "checkout" => args.is_empty(),
                    "setup-node" => {
                        args.len() == 1
                            && args
                                .get("node-version")
                                .is_some_and(|v| v == "22" || v.as_u64() == Some(22))
                    }
                    _ => false,
                } {
                    return Err("unsupported action inputs");
                }
                pins.insert(action.clone(), archive);
            }
            _ => return Err("invalid run or uses step"),
        }
    }
    Ok(())
}

struct Builder<'a> {
    discovery: &'a Discovery,
    preview: Option<&'a Event>,
    github: Fields,
    plan: Plan,
    stack: Vec<String>,
    edges: usize,
    calls: usize,
    line: Option<usize>,
}

pub(crate) fn manual(
    discovery: &Discovery,
    path: &str,
    arguments: Fields,
    reference: &str,
) -> Result<Plan, Diagnostic> {
    build(
        discovery,
        path,
        arguments,
        None,
        branch_context("workflow_dispatch", reference),
    )
}

pub(crate) fn preview(
    discovery: &Discovery,
    path: &str,
    event: &Event,
) -> Result<Vec<Job>, Diagnostic> {
    let github = match event {
        Event::Push { branch, .. } => branch_context("push", &format!("refs/heads/{branch}")),
        // A preview supplies the base but no verified pull number or merge ref.
        Event::PullRequest { base, .. } => Fields::from_iter([
            ("event_name".into(), Value::from("pull_request")),
            ("base_ref".into(), Value::from(base.clone())),
        ]),
    };
    build(discovery, path, Fields::new(), Some(event), github).map(|plan| plan.jobs)
}

fn branch_context(event: &str, reference: &str) -> Fields {
    Fields::from_iter([
        ("event_name".into(), Value::from(event)),
        ("ref".into(), Value::from(reference)),
        (
            "ref_name".into(),
            Value::from(reference.strip_prefix("refs/heads/").unwrap_or(reference)),
        ),
    ])
}

fn build(
    discovery: &Discovery,
    path: &str,
    arguments: Fields,
    preview: Option<&Event>,
    github: Fields,
) -> Result<Plan, Diagnostic> {
    let plan = Plan {
        sources: BTreeMap::new(),
        pins: BTreeMap::new(),
        catalog: blake3::hash(CATALOG.as_bytes()).to_string(),
        jobs: vec![],
        concurrency: None,
        job_groups: BTreeMap::new(),
        contexts: BTreeMap::new(),
    };
    let mut builder = Builder {
        discovery,
        preview,
        github,
        plan,
        stack: Vec::new(),
        edges: 0,
        calls: 0,
        line: None,
    };
    if let Err(reason) = builder.visit(path, "", arguments, &[]) {
        return Err(Diagnostic {
            path: builder.stack.pop().unwrap_or_else(|| path.into()),
            line: builder.line,
            reason,
        });
    }
    if !builder.plan.jobs.is_empty() && !builder.plan.jobs.iter().any(|job| job.state == "queued") {
        return Err(Diagnostic {
            path: path.into(),
            line: None,
            reason: "workflow has no runnable jobs",
        });
    }
    if !matches!(serde_json::to_vec(&builder.plan),Ok(bytes) if bytes.len() <= 96*1024) {
        return Err(Diagnostic {
            path: path.into(),
            line: None,
            reason: "captured plan exceeds 96 KiB",
        });
    }
    Ok(builder.plan)
}

impl Builder<'_> {
    fn visit(
        &mut self,
        path: &str,
        prefix: &str,
        args: Fields,
        parents: &[String],
    ) -> Check<Vec<String>> {
        self.calls += 1;
        if self.calls > 33 || self.stack.len() > 4 || self.stack.iter().any(|p| p == path) {
            return Err("recursive or excessive workflow calls");
        }
        self.stack.push(path.into());
        self.line = None;
        let source = self
            .discovery
            .workflows
            .iter()
            .find(|w| w.path == path)
            .and_then(|w| w.source.as_deref())
            .ok_or("unavailable workflow file")?;
        for (i, line) in source.lines().enumerate() {
            if line.split([' ', '\t', '[', ',', '{']).any(|token| {
                token.starts_with(['&', '*'])
                    && token
                        .as_bytes()
                        .get(1)
                        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }) {
                self.line = Some(i + 1);
                return Err("YAML anchors and aliases are unsupported");
            }
        }
        let yaml = serde_yaml::from_str::<serde_yaml::Value>(source).map_err(|e| {
            self.line = e.location().map(|mark| mark.line());
            "invalid, duplicate or multi-document YAML"
        })?;
        let doc = serde_json::to_value(yaml).map_err(|_| "invalid YAML fields")?;
        let doc = fields(
            &doc,
            &[
                "on",
                "name",
                "run-name",
                "jobs",
                "defaults",
                "env",
                "permissions",
                "concurrency",
            ],
        )?;
        let on = doc.get("on").ok_or("missing on")?;
        let args = if !prefix.is_empty() {
            inputs(on, "workflow_call", args)?
        } else if let Some(event) = self.preview {
            if !event.matches(on)? {
                self.stack.pop();
                return Ok(Vec::new());
            }
            Fields::new()
        } else {
            inputs(on, "workflow_dispatch", args)?
        };
        if prefix.is_empty() {
            let name = doc
                .get("name")
                .map_or(Ok(path), |v| v.as_str().ok_or("invalid workflow name"))?;
            self.github.insert("workflow".into(), Value::from(name));
        }
        let github = self.github.clone();
        if let Some(value) = doc.get("concurrency") {
            if !prefix.is_empty() {
                return Err("called workflow concurrency is unsupported");
            }
            self.plan.concurrency = Some(
                condition::Context {
                    inputs: &args,
                    github: &github,
                    needs: &[],
                    step: None,
                }
                .concurrency(value)?,
            );
        }
        permissions(doc.get("permissions"))?;
        let globals = environment(doc)?;
        self.plan.sources.insert(path.into(), source.into());
        self.plan.contexts.insert(prefix.into(), args.clone());
        let jobs = doc
            .get("jobs")
            .and_then(Value::as_object)
            .ok_or("missing jobs")?;
        if !(1..=32).contains(&jobs.len()) || !jobs.keys().all(|s| identifier(s)) {
            return Err("invalid workflow jobs");
        }
        let mut completed = BTreeMap::<String, Vec<String>>::new();
        while completed.len() < jobs.len() {
            let before = completed.len();
            for (name, raw) in jobs {
                if completed.contains_key(name) {
                    continue;
                }
                self.line = source
                    .lines()
                    .position(|line| line.trim_start().starts_with(&format!("{name}:")))
                    .map(|i| i + 1);
                let job = fields(
                    raw,
                    &[
                        "name",
                        "runs-on",
                        "concurrency",
                        "steps",
                        "uses",
                        "with",
                        "strategy",
                        "needs",
                        "if",
                        "timeout-minutes",
                        "continue-on-error",
                        "env",
                        "defaults",
                        "outputs",
                        "permissions",
                    ],
                )?;
                let needs = names(job.get("needs"))?;
                if needs.len() > 32 || needs.iter().collect::<BTreeSet<_>>().len() != needs.len() {
                    return Err("invalid dependency list");
                }
                if needs.iter().any(|n| !jobs.contains_key(*n)) {
                    return Err("unknown job dependency");
                }
                if needs.iter().any(|n| !completed.contains_key(*n)) {
                    continue;
                }
                let mut dependencies = BTreeSet::new();
                for &need in &needs {
                    if let Some(legs) = completed.get(need) {
                        dependencies.extend(legs.iter().cloned());
                    }
                }
                if dependencies.is_empty() {
                    dependencies.extend(parents.iter().cloned())
                }
                let dependencies: Vec<_> = dependencies.into_iter().collect();
                permissions(job.get("permissions"))?;
                let context = condition::Context {
                    inputs: &args,
                    github: &github,
                    needs: &needs,
                    step: None,
                };
                let enabled = context.enabled(job.get("if"))? != Some(false);
                let strategy = job.get("strategy");
                let legs = matrix::expand(strategy)?;
                let max_parallel = strategy
                    .and_then(|s| s.get("max-parallel"))
                    .and_then(Value::as_u64)
                    .unwrap_or(legs.len() as u64);
                let fail_fast = strategy
                    .and_then(|s| s.get("fail-fast"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let mut group = Vec::new();
                for (index, matrix) in legs.into_iter().enumerate() {
                    let id = format!("{prefix}{name}[{index}]");
                    if let Some(call) = job.get("uses") {
                        fields(
                            raw,
                            &[
                                "name",
                                "uses",
                                "with",
                                "strategy",
                                "needs",
                                "if",
                                "permissions",
                            ],
                        )?;
                        let target = call
                            .as_str()
                            .and_then(|s| s.strip_prefix("./"))
                            .ok_or("only local reusable workflows are supported")?;
                        let mut parameters = values(job.get("with"))?;
                        for value in parameters.values_mut() {
                            *value = resolve(value, &matrix, &args)?
                        }
                        let start = self.plan.jobs.len();
                        group.extend(self.visit(
                            target,
                            &format!("{id}/"),
                            parameters,
                            &dependencies,
                        )?);
                        if !enabled {
                            for job in &mut self.plan.jobs[start..] {
                                job.state = "skipped".into()
                            }
                        }
                        continue;
                    }
                    if job.contains_key("with") {
                        return Err("unexpected job inputs");
                    }
                    let label =
                        resolve(job.get("runs-on").ok_or("missing runs-on")?, &matrix, &args)?;
                    let runner = label
                        .as_str()
                        .filter(|s| matches!(*s, "ubuntu-latest" | "ubuntu-24.04"))
                        .ok_or("unsupported runner label")?;
                    let timeout_minutes = match job.get("timeout-minutes") {
                        Some(v) => resolve(v, &matrix, &args)?
                            .as_u64()
                            .filter(|n| (1..=60).contains(n))
                            .ok_or("invalid job timeout")?,
                        None => 30,
                    };
                    self.edges += dependencies.len();
                    if self.plan.jobs.len() >= 32 || self.edges > 256 {
                        return Err("expanded plan exceeds job or dependency limit");
                    }
                    if let Some(v) = job.get("continue-on-error")
                        && !resolve(v, &matrix, &args)?.is_boolean()
                    {
                        return Err("invalid job continue-on-error");
                    }
                    steps(
                        job,
                        &mut self.plan.pins,
                        globals + environment(job)?,
                        &context,
                        &matrix,
                    )?;
                    let state = if !enabled {
                        "skipped"
                    } else if dependencies.is_empty() && (index as u64) < max_parallel {
                        "queued"
                    } else {
                        "blocked"
                    };
                    if let Some(raw) = job.get("concurrency") {
                        let ids = BTreeSet::new();
                        let policy = condition::Context {
                            step: Some((&matrix, &ids)),
                            ..context
                        }
                        .concurrency(raw)?;
                        if self
                            .plan
                            .concurrency
                            .as_ref()
                            .is_some_and(|w| w.group == policy.group)
                        {
                            return Err("a job cannot share its own workflow group");
                        }
                        self.plan.job_groups.insert(self.plan.jobs.len(), policy);
                    }
                    group.push(id.clone());
                    self.plan.jobs.push(Job {
                        id,
                        workflow: path.into(),
                        runner: runner.into(),
                        needs: dependencies.clone(),
                        matrix,
                        timeout_minutes,
                        max_parallel,
                        fail_fast,
                        state: state.into(),
                        superseded_by: None,
                    });
                }
                completed.insert(name.clone(), group);
            }
            if completed.len() == before {
                return Err("cyclic job dependencies");
            }
        }
        self.stack.pop();
        Ok(completed.into_values().flatten().collect())
    }
}

#[cfg(test)]
pub(crate) fn fixture(source: &str) -> Result<Plan, Diagnostic> {
    let path = ".github/workflows/ci.yml";
    let d = Discovery {
        diagnostic: None,
        workflows: vec![super::Workflow {
            path: path.into(),
            oid: "a".repeat(40),
            diagnostic: None,
            source: Some(source.into()),
        }],
    };
    manual(&d, path, Fields::new(), "refs/heads/main")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_resolves_all_legs_before_admission() {
        let yaml = r#"on: [push, workflow_dispatch]
jobs:
  test:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, windows-latest]
        target: [a, b]
        exclude: [{os: windows-latest}]
        include:
          - {target: a, extra: true}
          - {os: ubuntu-24.04, target: c}
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@49933ea5288caeca8642d1e84afbd3f7d6820020
        with:
          node-version: 22
      - run: npm ci
"#;
        let plan = fixture(yaml).unwrap();
        assert_eq!(plan.jobs.len(), 3);
        assert_eq!(plan.jobs[0].matrix["extra"], true);
        assert_eq!(plan.pins.len(), 2);
        assert!(fixture(&yaml.replace("exclude: [{os: windows-latest}]", "exclude: []")).is_err());
        assert!(fixture(&yaml.replace("checkout@v4", "checkout@v9")).is_err());
    }

    #[test]
    fn boolean_conditions_and_parallelism_bound_the_initial_queue() {
        let plan = fixture(
            r#"on:
  workflow_dispatch:
    inputs:
      extra: {type: boolean, default: false}
jobs:
  test:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      fail-fast: false
      matrix: {target: [a, b]}
    steps: [{run: echo hello}]
  optional:
    if: inputs.extra
    runs-on: ubuntu-latest
    steps: [{run: echo optional}]
"#,
        )
        .unwrap();
        let state = |name: &str| {
            plan.jobs
                .iter()
                .find(|job| job.id == name)
                .unwrap()
                .state
                .as_str()
        };
        assert_eq!(state("optional[0]"), "skipped");
        assert_eq!(state("test[0]"), "queued");
        assert_eq!(state("test[1]"), "blocked");
    }

    #[test]
    fn manual_conditions_validate_each_scope_and_every_action_input() {
        let source = r#"on:
  workflow_dispatch:
    inputs:
      run: {type: boolean, default: true}
      timeout: {type: number, default: 5}
jobs:
  build:
    if: ${{ (github.ref == 'refs/heads/MAIN' && inputs.run) || false }}
    runs-on: ubuntu-latest
    strategy:
      matrix: {node: [22, '22']}
    steps:
      - id: setup
        uses: actions/setup-node@v4
        with:
          node-version: ${{ matrix.node }}
      - if: steps.setup.outcome == 'success' && !cancelled()
        timeout-minutes: ${{ inputs.timeout }}
        continue-on-error: ${{ inputs.run }}
        run: npm test
  dependent:
    if: needs.build.result == 'success' && github.event_name == 'workflow_dispatch'
    needs: build
    runs-on: ubuntu-latest
    steps: [{run: echo done}]
  other:
    if: github.ref_name != 'main' || !inputs.run && true
    runs-on: ubuntu-latest
    steps: [{run: echo other}]
"#;
        let plan = fixture(source).unwrap();
        let state = |name| {
            plan.jobs
                .iter()
                .find(|j| j.id == name)
                .unwrap()
                .state
                .as_str()
        };
        assert_eq!(state("build[0]"), "queued");
        assert_eq!(state("build[1]"), "queued");
        assert_eq!(state("dependent[0]"), "blocked");
        assert_eq!(state("other[0]"), "skipped");
        for (from, to) in [
            ("[22, '22']", "[22, 24]"),
            ("matrix.node", "matrix.absent"),
            ("needs.build.result", "needs.other.result"),
            ("needs.build.result", "needs.build.unrecognized"),
            ("steps.setup.outcome", "steps.future.outcome"),
            ("inputs.run) || false", "inputs.run) || matrix.node"),
            (
                "timeout-minutes: ${{ inputs.timeout }}",
                "timeout-minutes: 61",
            ),
            (
                "continue-on-error: ${{ inputs.run }}",
                "continue-on-error: 'yes'",
            ),
        ] {
            assert!(fixture(&source.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn condition_syntax_and_complexity_are_bounded_even_on_inactive_paths() {
        let source = |expression: &str| {
            format!(
                "on: workflow_dispatch\njobs:\n  job:\n    if: {expression}\n    runs-on: ubuntu-latest\n    steps: [{{run: echo ok}}]"
            )
        };
        assert!(fixture(&source("github.event_name != 'can''t' && (true || false)")).is_ok());
        for bad in [
            "true || needs.ghost.result",
            "true || (false",
            "true || inputs.unknown",
            "true &&",
            "github.ref == 'oops",
            "always() garbage",
            "true || ${{ true }}",
            &format!("{}true{}", "(".repeat(25), ")".repeat(25)),
            &"true || ".repeat(257),
        ] {
            assert!(fixture(&source(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn rejected_definitions_cannot_create_partial_plans() {
        for source in [
            "on: workflow_dispatch\non: workflow_dispatch\njobs: {}",
            "on: workflow_dispatch\njobs: {a: {needs: b}, b: {needs: a}}",
            "on: workflow_dispatch\njobs: {a: {uses: ./.github/workflows/ci.yml}}",
            "on: workflow_dispatch\njobs: {a: {runs-on: ubuntu-latest, steps: [{run: x}], strategy: {matrix: {x: [1,2,3,4,5,6], y: [1,2,3,4,5,6]}}}}",
            "on: workflow_dispatch\njobs: {a: &template {runs-on: ubuntu-latest, steps: [{run: x}]}, b: *template}",
            "on: push\njobs: {a: {runs-on: ubuntu-latest, steps: [{run: x}]}}",
        ] {
            assert!(fixture(source).is_err(), "{source}")
        }
    }
}
