//! Bound and freeze the manual workflow graph before submitting any Cell mutation.
pub(crate) mod artifact;
pub(crate) mod cache;
mod catalog;
pub(crate) use catalog::digest as inventory_digest;
mod composite;
pub(crate) use composite::{Import, Imported, Shared, files as action_files, uses};
mod condition;
mod cron;
pub(crate) use cron::Cron;
mod event;
mod inputs;
pub(crate) use inputs::{DispatchForm, dispatch_forms};
#[cfg(test)]
mod language_tests;
mod matrix;
mod runtime;
mod schedule;
mod script;
pub(crate) use runtime::{Instruction, MAX_STEPS, Observation};
pub(crate) use schedule::{Change, Outcome};
mod source;
pub(crate) use event::{Event, MAX_CHANGED_PATHS, TagPattern};

use super::Discovery;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    rc::Rc,
};

type Fields = Map<String, Value>;
type Check<T> = Result<T, &'static str>;

const SHARED_GROUP: &str = "a job cannot share its own workflow group";
/// The longest time that a workflow can give a job or step. As on GitHub, it
/// can ask for more, but it gets no more.
pub(crate) const MAX_MINUTES: u64 = 60;
/// The labels that a release promises for its runner image.
const LABELS: [&str; 2] = ["ubuntu-latest", "ubuntu-24.04"];

#[derive(Deserialize, Serialize)]
pub(crate) struct Plan {
    sources: BTreeMap<String, String>,
    pins: BTreeMap<String, catalog::Pin>,
    catalog: String,
    pub jobs: Vec<Job>,
    // As written, because a group can name the pull request of the run.
    concurrency: Option<Value>,
    contexts: BTreeMap<String, Fields>,
    // Reusable workflows with inputs that only a run knows, by scope.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    calls: BTreeMap<String, schedule::Call>,
    // Shared actions, by the text that names them in a step.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<String, Import>,
    github: Fields,
    groups: Vec<schedule::Group>,
    /// The cron lines of a workflow that is planned for its schedule.
    #[serde(skip)]
    pub times: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Concurrency {
    pub group: String,
    pub cancel_in_progress: bool,
}

/// What an admitted run starts with.
pub(crate) struct Admission {
    pub states: Vec<&'static str>,
    pub concurrency: Option<Concurrency>,
    /// The groups of the jobs that can still start.
    pub job_groups: BTreeMap<usize, Concurrency>,
}

/// The result of a run, or None while a job can still start.
pub(crate) fn conclusion(states: &[&str]) -> Option<&'static str> {
    if states.iter().any(|s| matches!(*s, "queued" | "blocked")) {
        return None;
    }
    // Skipped jobs decide only when no other job has a result.
    ["failure", "cancelled", "success", "skipped"]
        .into_iter()
        .find(|s| states.contains(s))
}

impl Plan {
    /// The labels that an approval must name, because no release promises them.
    pub(crate) fn labels(&self) -> BTreeSet<&str> {
        let labels = self.jobs.iter().flat_map(|job| job.runner.split(", "));
        labels.filter(|label| !LABELS.contains(label)).collect()
    }

    /// Adds the values that only an admitted run has. Never write them back,
    /// because the operator approved the digest of the plan without them.
    pub(crate) fn bind(&mut self, run: &crate::cells::actions::Run) {
        let full_name = Value::from(run.full_name.as_str());
        let (owner, name) = run.full_name.split_once('/').unwrap_or_default();
        self.github.extend([
            ("repository".into(), full_name.clone()),
            ("repository_owner".into(), owner.into()),
            ("event.repository.full_name".into(), full_name.clone()),
            ("event.repository.name".into(), name.into()),
            ("event.repository.owner.login".into(), owner.into()),
        ]);
        self.bind_identity(run.key, &run.commit);
        if let Some(line) = &run.schedule {
            let line = line.as_str();
            self.github.insert("event.schedule".into(), line.into());
        } else if run.pull.is_none() {
            let reference = run.reference.as_str();
            self.github.insert("event.ref".into(), reference.into());
        }
        if let Some(push) = &run.push {
            // As on GitHub, zeros stand for the missing commit of a new branch.
            let before = push.previous.clone();
            self.github.extend([
                (
                    "event.before".into(),
                    before.unwrap_or_else(|| "0".repeat(40)).into(),
                ),
                ("event.after".into(), run.commit.as_str().into()),
            ]);
        }
        if let Some(pull) = &run.pull {
            self.bind_pull(pull, &run.commit);
            if pull.group().is_none() {
                // Crab runs only pull requests within one repository.
                self.github.extend([
                    (
                        "event.pull_request.base.repo.full_name".into(),
                        full_name.clone(),
                    ),
                    ("event.pull_request.head.repo.full_name".into(), full_name),
                    ("event.pull_request.head.repo.fork".into(), false.into()),
                ]);
            }
        }
    }

    /// Evaluates the conditions and concurrency groups of a bound plan. Both
    /// Cells of a run call this, so they agree on what can start.
    pub(crate) fn admit(&self, changes: &BTreeMap<usize, Change>) -> Check<Admission> {
        let scope = condition::Context {
            inputs: self.contexts.get("").ok_or("missing workflow inputs")?,
            github: &self.github,
            needs: &[],
            settled: &[],
            runtime: None,
            matrix: None,
            strategy: None,
            step: None,
        };
        let group = |raw: &Value| scope.concurrency(raw);
        let concurrency = self.concurrency.as_ref().map(group).transpose()?;
        let mut job_groups = BTreeMap::new();
        let states = self.walk(
            changes,
            |job, group, scope| {
                let Some(raw) = &group.concurrency else {
                    return Ok(());
                };
                let policy = scope.concurrency(raw)?;
                if concurrency
                    .as_ref()
                    .is_some_and(|w| w.group == policy.group)
                {
                    return Err(SHARED_GROUP);
                }
                job_groups.insert(job, policy);
                Ok(())
            },
            |_, _| {},
        )?;
        job_groups.retain(|&job, _| matches!(states.get(job), Some(&("queued" | "blocked"))));
        Ok(Admission {
            states,
            concurrency,
            job_groups,
        })
    }

    fn bind_identity(&mut self, key: crate::cells::actions::Key, commit: &str) {
        self.github.extend([
            ("sha".into(), Value::from(commit)),
            ("workspace".into(), Value::from(runtime::WORKSPACE)),
            ("run_id".into(), Value::from(key.run_id())),
            ("run_attempt".into(), Value::from(key.attempt.to_string())),
        ]);
    }

    fn bind_pull(&mut self, pull: &crate::cells::repository::actions::pull::Origin, commit: &str) {
        if let Some(group) = pull.group() {
            let reference = pull.reference();
            self.github.extend([
                ("ref".into(), Value::from(reference.clone())),
                (
                    "ref_name".into(),
                    Value::from(reference.trim_start_matches("refs/")),
                ),
                ("event.action".into(), Value::from("checks_requested")),
                ("event.merge_group.head_sha".into(), Value::from(commit)),
                ("event.merge_group.head_ref".into(), Value::from(reference)),
                (
                    "event.merge_group.base_sha".into(),
                    Value::from(group.publication.prefix.clone()),
                ),
            ]);
            return;
        }
        let (head, base) = (branch(&pull.head_ref), branch(&pull.base_ref));
        self.github.extend([
            ("ref".into(), Value::from(pull.reference())),
            (
                "ref_name".into(),
                Value::from(format!("{}/merge", pull.number)),
            ),
            ("head_ref".into(), Value::from(head)),
            ("event.action".into(), Value::from(pull.activity.name())),
            ("event.number".into(), Value::from(pull.number)),
            ("event.pull_request.number".into(), Value::from(pull.number)),
            ("event.pull_request.head.ref".into(), Value::from(head)),
            (
                "event.pull_request.head.sha".into(),
                Value::from(pull.head_oid.clone()),
            ),
            ("event.pull_request.base.ref".into(), Value::from(base)),
            (
                "event.pull_request.base.sha".into(),
                Value::from(pull.base_oid.clone()),
            ),
        ]);
    }

    /// The secrets, variables and token that the files of this plan read. Crab
    /// has none of them, so they are empty.
    pub(crate) fn unset(&self) -> BTreeSet<String> {
        let shared = self.imports.values().map(|import| &import.source);
        let mut names = BTreeSet::new();
        for source in self.sources.values().chain(shared) {
            if let Ok((document, _)) = source::parse(source, &mut None) {
                condition::unset(&document, &mut names);
            }
        }
        names
    }

    pub(crate) fn matches_definitions(&self, trusted: &Discovery) -> bool {
        let mut sources = self.sources.iter();
        trusted.diagnostic.is_none()
            && sources.all(|(path, source)| trusted.source(path) == Some(source))
    }

    pub(crate) fn digest(&self) -> crate::cells::Result<String> {
        Ok(blake3::hash(&serde_json::to_vec(self)?).to_string())
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Job {
    // Copy the definition location into display metadata before signing.
    #[serde(skip)]
    pub definition_line: usize,
    pub id: String,
    workflow: String,
    runner: String,
    contents_read: bool,
    continue_on_error: bool,
    needs: Vec<String>,
    matrix: Fields,
    pub(crate) timeout_minutes: u64,
    max_parallel: u64,
    fail_fast: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<uuid::Uuid>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Diagnostic {
    pub path: String,
    pub line: Option<usize>,
    pub reason: Cow<'static, str>,
    pub remediation: Cow<'static, str>,
}

impl Diagnostic {
    pub(crate) fn needs_comparison(&self) -> bool {
        self.reason == event::PATHS_REQUIRED
    }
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

// A called workflow exposes only the declared output of an inner job.
// Keep the original expression in the frozen source until the job finishes.
fn call_outputs(on: &Value, jobs: &Fields) -> Check<BTreeMap<String, (String, String)>> {
    let mut links = BTreeMap::new();
    use github_actions_expressions::Expr;
    for (name, raw) in values(on.get("workflow_call").and_then(|call| call.get("outputs")))? {
        let spec = fields(&raw, &["description", "value"])?;
        if !identifier(&name) || spec.get("description").is_some_and(|d| !d.is_string()) {
            return Err("invalid workflow output declaration");
        }
        let expr = spec
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(|s| s.strip_prefix("${{"))
            .and_then(|s| s.strip_suffix("}}"))
            .filter(|s| s.len() <= 512)
            .ok_or("expected a job output expression")?;
        let Ok(context) = Expr::parse(expr) else {
            return Err("invalid workflow output expression");
        };
        let Expr::Context(path) = context.inner else {
            return Err("expected a job output reference");
        };
        let [owner, job, outputs, key] = path.parts.as_slice() else {
            return Err("invalid job output reference");
        };
        if owner.origin.raw != "jobs"
            || outputs.origin.raw != "outputs"
            || !jobs
                .get(job.origin.raw)
                .and_then(|j| j.get("outputs"))
                .is_some_and(|o| o.get(key.origin.raw).is_some())
        {
            return Err("unknown job output");
        }
        links.insert(
            name.to_ascii_lowercase(),
            (
                job.origin.raw.to_owned(),
                key.origin.raw.to_ascii_lowercase(),
            ),
        );
    }
    Ok(links)
}

const SCOPES: [&str; 16] = [
    "actions",
    "artifact-metadata",
    "attestations",
    "checks",
    "contents",
    "deployments",
    "discussions",
    "id-token",
    "issues",
    "models",
    "packages",
    "pages",
    "pull-requests",
    "repository-projects",
    "security-events",
    "statuses",
];

// Whether a job may read its repository. Jobs have no token, so it makes no
// difference what else they may read. The permissions of a job replace those
// of its workflow, but a called workflow gets no more than its caller has.
fn permissions(v: Option<&Value>, inherited: bool, limit: bool) -> Check<bool> {
    let read = match v {
        None => return Ok(inherited),
        Some(v) if v == "read-all" => true,
        Some(Value::String(_)) => return Err("unsupported or elevated workflow permissions"),
        Some(v) => {
            let scopes = fields(v, &SCOPES)?;
            if !scopes.values().all(|v| v == "read" || v == "none") {
                return Err("unsupported or elevated workflow permissions");
            }
            scopes.get("contents").is_some_and(|v| v == "read")
        }
    };
    if read && !limit {
        return Err("unsupported or elevated workflow permissions");
    }
    Ok(read)
}

fn run_options(options: &Fields, scope: &condition::Context<'_>) -> Check<()> {
    // Its condition can skip a step that belongs to another system.
    let sure = |v| Ok::<_, &'static str>(scope.condition(v)? == Some(true));
    if let Some(v) = options.get("shell")
        && !supported_shell(&scope.resolve(v)?)
        && sure(options.get("if"))?
    {
        return Err("unsupported shell");
    }
    if let Some(v) = options.get("working-directory")
        && let Some(path) = scope.template(v)?
        && path.as_str().and_then(run_directory).is_none()
    {
        return Err("invalid working directory");
    }
    Ok(())
}

fn supported_shell(shell: &Value) -> bool {
    matches!(shell.as_str(), Some("bash" | "sh"))
}

fn defaults(options: &Fields, scope: &condition::Context<'_>) -> Check<()> {
    if let Some(raw) = options.get("defaults") {
        let run = fields(raw, &["run"])?
            .get("run")
            .ok_or("expected defaults.run")?;
        let settings = fields(run, &["shell", "working-directory"])?;
        if scope.matrix.is_none() && settings.values().any(|v| !scalar(v)) {
            return Err("workflow defaults must be literal");
        }
        run_options(settings, scope)?;
    }
    Ok(())
}

fn environment(fields: &Fields, scope: &condition::Context<'_>) -> Check<usize> {
    let Some(value) = fields.get("env") else {
        return Ok(0);
    };
    let vars = value.as_object().ok_or("invalid environment mapping")?;
    let mut total = 0;
    for (k, v) in vars {
        if k.is_empty()
            || k.contains(['=', '\0'])
            || !(v.is_boolean() || v.is_number() || v.is_string() || v.is_null())
        {
            return Err("invalid environment entry");
        }
        let evaluated = scope.template(v)?;
        total += k.len() + evaluated.as_ref().unwrap_or(v).to_string().len() + 2;
    }
    if total > 32768 {
        return Err("environment exceeds 32 KiB");
    }
    Ok(total)
}

/// How many commits `actions/checkout` brings. Zero means all history.
pub(crate) fn fetch_depth(value: &Value) -> Option<u32> {
    match value {
        Value::Number(depth) => depth.as_u64()?.try_into().ok(),
        Value::String(depth) => depth.parse().ok(),
        _ => None,
    }
}

// Checkout resolves paths against GITHUB_WORKSPACE on Linux. Validate the
// expanded input here. Filesystem containment still belongs to the runner.
fn checkout_path(path: &str) -> bool {
    !path.is_empty()
        && path == path.trim()
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path.contains("${{")
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != ".." && !part.eq_ignore_ascii_case(".git"))
}

fn workspace_directory(path: &str) -> bool {
    checkout_path(path)
        && path.len() <= 512
        && path.split('/').count() <= 16
        && path.split('/').all(|part| part.len() <= 255)
}

// Only the sandbox workspace and the folder of shared actions may prefix an
// absolute working directory. A path in the workspace stays relative in the
// command protocol, so the collector checks every component.
fn run_directory(path: &str) -> Option<&str> {
    let path = runtime::relative_to(path, runtime::WORKSPACE).unwrap_or(path);
    let shared = runtime::relative_to(path, runtime::ACTIONS);
    workspace_directory(shared.unwrap_or(path)).then_some(path)
}

pub(crate) fn artifact_path(path: &str) -> bool {
    checkout_path(path)
        && path.len() <= 512
        && !path.contains(['*', '?', '[', ']', '<', '>', '"', '|'])
        && !path.starts_with(['!', '~'])
        && path.split('/').count() <= 16
}

// GitHub knows no timeout for the steps of a composite action.
const STEP_KEYS: [&str; 11] = [
    "timeout-minutes",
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
];

// The planning catalog only describes the inputs exercised offline. A pin is
// evidence of a required artifact, never authority to run an unsigned bundle.
fn native(
    action: &str,
    step: &Fields,
    scope: &condition::Context<'_>,
    loc: &source::Location,
    line: &mut Option<usize>,
) -> Check<catalog::Pin> {
    let (name, archive) = catalog::resolve(action)?;
    let inputs = loc.at("with");
    if step.contains_key("with") {
        *line = Some(inputs.line);
    }
    let args = values(step.get("with"))?;
    let cache = cache::Action::step(action);
    if cache.is_some() && !(args.contains_key("path") && args.contains_key("key")) {
        return Err("missing cache path or key");
    }
    if name == "upload-artifact" && !args.contains_key("path") {
        return Err("missing artifact path");
    }
    if name == "download-artifact" && !args.contains_key("name") {
        return Err("missing artifact name");
    }
    if name == "setup-node" {
        let versions = ["node-version", "node-version-file"];
        let version = versions.iter().any(|input| args.contains_key(*input));
        return version.then_some(archive).ok_or("missing node-version");
    }
    for (key, raw) in args {
        *line = Some(inputs.at(&key).line);
        // These inputs can depend on the admitted attempt or
        // previous steps. The transfer revalidates expanded values.
        if let Some(cache) = cache {
            cache.validate(&key, scope.template(&raw)?.as_ref())?;
            continue;
        }
        match (name, key.as_str()) {
            ("upload-artifact", "retention-days") => {
                if let Some(value) = scope.template(&raw)? {
                    artifact::retention_days(&value)?;
                }
                continue;
            }
            ("checkout", "ref") => {
                if !scope.is_run(&raw)? {
                    return Err("unsupported checkout input");
                }
                continue;
            }
            ("upload-artifact" | "download-artifact", "name") => {
                if let Some(value) = scope.template(&raw)?
                    && !value.as_str().is_some_and(artifact::valid_name)
                {
                    return Err("invalid artifact name");
                }
                continue;
            }
            ("upload-artifact" | "download-artifact", "path") => {
                if let Some(value) = scope.template(&raw)? {
                    let path = value.as_str().ok_or("invalid artifact path")?;
                    if name == "upload-artifact" {
                        artifact::Upload::parse(path)?;
                    } else {
                        artifact::destination(path)?;
                    }
                }
                continue;
            }
            _ => {}
        }
        let value = scope.resolve(&raw)?;
        match (name, key.as_str()) {
            ("upload-artifact", "if-no-files-found")
                if matches!(value.as_str(), Some("ignore" | "warn" | "error")) => {}
            ("upload-artifact", "include-hidden-files")
                if value.is_boolean() || value == "true" || value == "false" => {}
            ("upload-artifact" | "download-artifact", _) => {
                return Err("unsupported artifact input");
            }
            ("checkout", "persist-credentials") => {
                if !(value.is_boolean() || value == "true" || value == "false") {
                    return Err("invalid persist-credentials");
                }
            }
            ("checkout", "path") => {
                if !value.as_str().is_some_and(workspace_directory) {
                    return Err("invalid checkout path");
                }
            }
            ("checkout", "fetch-depth") => {
                fetch_depth(&value).ok_or("invalid fetch-depth")?;
            }
            _ => return Err("unsupported checkout input"),
        }
    }
    Ok(archive)
}

// The labels of `runs-on`. One runner has to have them all.
fn runner(labels: &Value) -> Option<String> {
    let labels = match labels {
        Value::Array(labels) => labels.as_slice(),
        label => std::slice::from_ref(label),
    };
    let labels = labels
        .iter()
        .map(|label| label.as_str().filter(|l| runner_label(l)));
    let labels: Vec<_> = labels.collect::<Option<_>>()?;
    (1..=16).contains(&labels.len()).then(|| labels.join(", "))
}

/// Whether a Linux runner could have this label.
pub(crate) fn runner_label(label: &str) -> bool {
    let name = label.to_ascii_lowercase();
    (1..=100).contains(&name.len())
        && !name.contains(|c: char| c == ',' || c.is_whitespace() || c.is_control())
        && !["windows", "macos"].iter().any(|os| name.starts_with(os))
}

struct Builder<'a> {
    discovery: &'a Discovery,
    preview: Option<&'a Event>,
    plan: Plan,
    // The workflow group for the example values of a run.
    group: Option<String>,
    stack: Vec<String>,
    edges: usize,
    calls: usize,
    line: Option<usize>,
    // Parsed composite actions, by their text. Many steps can use the same one.
    actions: BTreeMap<&'a str, Rc<(Value, source::Location)>>,
    // The steps of the current job, with those of its composite actions.
    steps: usize,
    // Local actions come from the commit that the first step checks out.
    checked_out: bool,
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
    event: Event,
    default_ref: &str,
) -> Result<Plan, Diagnostic> {
    let github = match event {
        Event::WorkflowDispatch { inputs } => return manual(discovery, path, inputs, default_ref),
        Event::Push { ref branch, .. } => branch_context("push", &format!("refs/heads/{branch}")),
        Event::Tag { ref tag } => branch_context("push", &format!("refs/tags/{tag}")),
        Event::Schedule { .. } => branch_context("schedule", default_ref),
        Event::MergeGroup { ref base } => Fields::from_iter([
            ("event_name".into(), Value::from("merge_group")),
            (
                "event.merge_group.base_ref".into(),
                Value::from(format!("refs/heads/{base}")),
            ),
        ]),
        // A preview supplies the base but no verified pull number or merge ref.
        Event::PullRequest { ref base, .. } => Fields::from_iter([
            ("event_name".into(), Value::from("pull_request")),
            ("base_ref".into(), Value::from(base.clone())),
        ]),
    };
    build(discovery, path, Fields::new(), Some(&event), github)
}

fn branch(reference: &str) -> &str {
    reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/tags/"))
        .unwrap_or(reference)
}

fn branch_context(event: &str, reference: &str) -> Fields {
    Fields::from_iter([
        ("event_name".into(), Value::from(event)),
        ("ref".into(), Value::from(reference)),
        ("ref_name".into(), Value::from(branch(reference))),
    ])
}

fn build(
    discovery: &Discovery,
    path: &str,
    arguments: Fields,
    preview: Option<&Event>,
    mut github: Fields,
) -> Result<Plan, Diagnostic> {
    let kind = if matches!(preview, Some(Event::Tag { .. })) {
        "tag"
    } else {
        "branch"
    };
    github.insert("ref_type".into(), kind.into());
    let plan = Plan {
        sources: BTreeMap::new(),
        pins: BTreeMap::new(),
        catalog: catalog::digest(),
        jobs: vec![],
        concurrency: None,
        contexts: BTreeMap::new(),
        calls: BTreeMap::new(),
        imports: BTreeMap::new(),
        github,
        groups: Vec::new(),
        times: Vec::new(),
    };
    let mut builder = Builder {
        discovery,
        preview,
        plan,
        group: None,
        stack: Vec::new(),
        edges: 0,
        calls: 0,
        line: None,
        actions: BTreeMap::new(),
        steps: 0,
        checked_out: false,
    };
    if let Err(reason) = builder
        .visit(path, "", arguments, &[], true)
        .and_then(|()| {
            let states = builder.plan.schedule(&BTreeMap::new())?;
            for (job, state) in builder.plan.jobs.iter_mut().zip(states) {
                job.state = state.into();
            }
            Ok(())
        })
    {
        return Err(Diagnostic {
            path: builder.stack.pop().unwrap_or_else(|| path.into()),
            line: builder.line,
            reason: reason.into(),
            remediation: match reason {
                event::PATHS_REQUIRED => {
                    "Supply the complete changed_paths list for the captured comparison."
                }
                "invalid or excessive event filters" => {
                    "Use at least one positive pattern, up to 256 patterns per filter, at most 64 with wildcards and up to 300 changed paths."
                }
                "invalid workflow schedule" => {
                    "List each time as cron: with five fields, such as '30 5 * * 1-5'. Days of the week go from 0 for Sunday to 6 or from SUN to SAT."
                }
                "unsupported schedule time zone" => {
                    "Write the times in UTC and remove timezone."
                }
                "unsupported event glob" => {
                    "Use nonempty names of up to 256 bytes with *, **, ?, + or sets such as [0-9]."
                }
                "unsupported or elevated workflow permissions" => {
                    "Ask for read or none. Jobs have no GITHUB_TOKEN that could write, and a called workflow gets no more than its caller."
                }
                "unsupported hashFiles pattern" => {
                    "Use workspace paths of up to 256 bytes with *, ** and ! exclusions. Avoid ?, + and [] and empty, .. or .git components."
                }
                "unsupported runner label" => {
                    "Crab has Linux runners only. Use ubuntu-latest, ubuntu-24.04 or up to 16 other labels that the signed approval names, but no runner group."
                }
                "invalid output reference" => {
                    "Check the step ID in steps.<id>.outputs.<name> or declare the job in needs before using needs.<job>.outputs.<name>."
                }
                "expected a pinned action" => {
                    "Use owner/repository/folder@revision, or ./folder for a local action. Docker URLs are unsupported."
                }
                "unavailable action repository" => {
                    "Crab takes other actions from the repository with this name on this server, never from GitHub. Import or mirror it here. The signed approval must name a private one."
                }
                "unavailable action revision" => {
                    "Push the tag or branch that follows @ to the repository of the action, or name one of its commits in full."
                }
                "unavailable action file" => {
                    "Commit an action.yml or action.yaml of up to 64 KiB to this folder. Planning reads up to 64 local and 64 shared actions."
                }
                "a local action needs the commit in the workspace" => {
                    "Start the job with actions/checkout, without a path."
                }
                "a shared action cannot use a local one" => {
                    "Name the repository of the action instead of ./, which means the workspace of the job."
                }
                "unsupported kind of action" => {
                    "Use a composite action, or a JavaScript action for node20 or node24. Crab runs no Docker actions."
                }
                "unsupported pre phase of an action" => {
                    "Crab runs the main and post programs of an action. Move the work of pre to a step of the job."
                }
                "invalid program of an action" => {
                    "Set runs.main to a file in the repository of the action."
                }
                "unsupported shell" => {
                    "Set shell to bash or sh. Give a step for another system a condition, such as if: runner.os == 'Windows'."
                }
                "missing shell" => {
                    "Set shell to bash or sh for each run step of a composite action."
                }
                "unsupported timeout for a composite action" => {
                    "Set timeout-minutes on the job or on other steps."
                }
                "unsupported checkout in a composite action" => {
                    "Use actions/checkout as the first step of the job."
                }
                "recursive or excessive action calls" => {
                    "Remove the cycle. Workflows and composite actions can use each other up to ten levels deep."
                }
                "action revision absent from catalog" => {
                    "Use a major tag: v4 to v6 for cache, v4 to v8 for download-artifact, v4 to v7 for the others. A commit works only if the server catalog contains its verified source."
                }
                "invalid persist-credentials" => "Set persist-credentials to true or false.",
                "invalid checkout path" | "invalid working directory" => {
                    "Use a relative workspace directory up to 512 bytes and 16 components. Avoid empty, .. or .git components and names over 255 bytes."
                }
                "missing cache path or key" | "invalid cache path" => {
                    "Set key and path. Use one workspace, runner.temp or ~/ root without .. or .git."
                }
                "invalid cache key" | "invalid cache restore keys" => {
                    "Use a nonempty key and up to nine restore prefixes, one per line. Each allows 512 bytes without commas or control characters."
                }
                "unsupported cache input" => {
                    "Set path and key. Only restores accept restore-keys and boolean lookup-only or fail-on-cache-miss."
                }
                "missing artifact name" | "invalid artifact name" => {
                    "Use one artifact name of up to 128 bytes. Downloads require a name from this run."
                }
                "invalid artifact path" | "missing artifact path" => {
                    "Use a workspace or runner.temp path without .. or .git. Uploads allow up to 64 lines with *, ** and ! exclusions under one root. Downloads require a single directory."
                }
                "invalid artifact retention" => {
                    "Use a whole number of days. The server keeps artifacts for at most 30, which is also the default."
                }
                "unsupported artifact input" => {
                    "Use name and path. Uploads also accept if-no-files-found, include-hidden-files and retention-days."
                }
                "invalid fetch-depth" => {
                    "Set fetch-depth to a number of commits, or to 0 for the history of all branches and tags."
                }
                "unsupported checkout input" => {
                    "Use only path, persist-credentials and fetch-depth. A job gets the commit under test, so ref can only name github.sha or github.ref."
                }
                "missing node-version" => {
                    "Set node-version or node-version-file. The runner image has no default version."
                }
                "empty concurrency group" => {
                    "Add a fallback for events without this property, such as ${{ github.head_ref || github.run_id }}."
                }
                "unsupported value for a secret" => {
                    "Pass values to a called workflow as inputs. Crab has no secrets, so a secret is always empty."
                }
                "unknown condition variable" => {
                    "Check the spelling. Planning supports a documented subset of the github context."
                }
                "duplicate YAML key" => "Remove the repeated key in this mapping.",
                _ => {
                    "Check the indicated workflow section against the supported Actions syntax and limits."
                }
            }
            .into(),
        });
    }
    if !matches!(serde_json::to_vec(&builder.plan),Ok(bytes) if bytes.len() <= 96*1024) {
        return Err(Diagnostic {
            path: path.into(),
            line: Some(1),
            reason: "captured plan exceeds 96 KiB".into(),
            remediation: "Reduce the matrix or split the workflow.".into(),
        });
    }
    Ok(builder.plan)
}

impl<'a> Builder<'a> {
    // Points a refusal to the key that is not allowed.
    fn known<'v>(
        &mut self,
        value: &'v Value,
        location: &source::Location,
        allowed: &[&str],
    ) -> Check<&'v Fields> {
        fields(value, allowed).inspect_err(|_| {
            let mut keys = value.as_object().into_iter().flat_map(Fields::keys);
            if let Some(key) = keys.find(|key| !allowed.contains(&key.as_str())) {
                self.line = Some(location.at(key).line);
            }
        })
    }

    // The steps and outputs of one leg of a job.
    fn job(
        &mut self,
        job: &Fields,
        inherited: usize,
        context: &condition::Context<'_>,
        location: &source::Location,
    ) -> Check<()> {
        let steps = job
            .get("steps")
            .and_then(Value::as_array)
            .ok_or("missing job steps")?;
        self.steps = 0;
        self.checked_out = steps.first().is_some_and(|step| {
            let uses = step["uses"].as_str().unwrap_or_default();
            uses.starts_with("actions/checkout@") && step["with"]["path"].is_null()
        });
        let ids = self.steps(steps, inherited, context, location.at("steps"), false)?;
        self.line = Some(location.at("outputs").line);
        let output_scope = condition::Context {
            step: Some(&ids),
            ..*context
        };
        for (name, value) in values(job.get("outputs"))? {
            if !identifier(&name) || !value.is_string() {
                return Err("invalid job output");
            }
            output_scope.template(&value)?;
        }
        Ok(())
    }

    // The steps of a job or of a composite action. Returns their IDs.
    fn steps(
        &mut self,
        steps: &[Value],
        inherited: usize,
        context: &condition::Context<'_>,
        location: &source::Location,
        composite: bool,
    ) -> Check<BTreeSet<String>> {
        if steps.is_empty() {
            return Err("invalid step count");
        }
        let mut ids = BTreeSet::new();
        for (i, step) in steps.iter().enumerate() {
            let loc = location.at(&i.to_string());
            self.line = Some(loc.line);
            let step = self.known(step, loc, &STEP_KEYS[usize::from(composite)..])?;
            // Only earlier step IDs exist at this boundary. Validate the expression
            // now and leave its final outcome to the step runner.
            let scope = condition::Context {
                step: Some(&ids),
                ..*context
            };
            let inherited = inherited + environment(step, &scope)?;
            if inherited > 32768 {
                return Err("environment exceeds 32 KiB");
            }
            if let Some(name) = step.get("name") {
                scope.template(name)?;
            }
            self.line = Some(loc.at("if").line);
            scope.condition(step.get("if"))?;
            self.line = Some(loc.line);
            if let Some(v) = step.get("timeout-minutes")
                && scope
                    .resolve(v)?
                    .as_u64()
                    .is_none_or(|minutes| minutes == 0)
            {
                return Err("invalid step timeout");
            }
            if let Some(v) = step.get("continue-on-error")
                && !scope.resolve(v)?.is_boolean()
            {
                return Err("invalid step continue-on-error");
            }
            self.work(step, inherited, &scope, loc, composite)?;
            self.line = Some(loc.at("id").line);
            if let Some(id) = step.get("id")
                && !id
                    .as_str()
                    .is_some_and(|s| identifier(s) && ids.insert(s.to_ascii_lowercase()))
            {
                return Err("invalid or duplicate step ID");
            }
        }
        Ok(ids)
    }

    // The command or action of a step.
    fn work(
        &mut self,
        step: &Fields,
        inherited: usize,
        scope: &condition::Context<'_>,
        loc: &source::Location,
        composite: bool,
    ) -> Check<()> {
        match (step.get("uses"), step.get("run")) {
            (None, Some(Value::String(cmd)))
                if !cmd.trim().is_empty()
                    && cmd.len() <= 16 * 1024
                    && !step.contains_key("with") =>
            {
                if composite && !step.contains_key("shell") {
                    return Err("missing shell");
                }
                run_options(step, scope)?;
                self.line = Some(loc.at("run").line);
                scope.template(&step["run"])?;
            }
            (Some(Value::String(action)), None)
                if !step.contains_key("shell") && !step.contains_key("working-directory") =>
            {
                self.line = Some(loc.at("uses").line);
                if composite && action.starts_with("actions/checkout@") {
                    return Err("unsupported checkout in a composite action");
                }
                let defined = composite::has_definition(action);
                if !defined || catalog::implements(action.split('@').next().unwrap_or_default()) {
                    let pin = native(action, step, scope, loc, &mut self.line)?;
                    self.plan.pins.insert(action.clone(), pin);
                }
                if defined {
                    return self.action(step, action, inherited, scope, loc);
                }
            }
            _ => return Err("invalid run or uses step"),
        }
        self.count(1)
    }

    fn count(&mut self, steps: usize) -> Check<()> {
        self.steps += steps;
        if self.steps > 64 {
            return Err("invalid step count");
        }
        Ok(())
    }

    fn visit(
        &mut self,
        path: &str,
        prefix: &str,
        args: Fields,
        parents: &[String],
        caller_read: bool,
    ) -> Check<()> {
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
        let (doc, loc) = source::parse(source, &mut self.line)?;
        let doc = self.known(
            &doc,
            &loc,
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
        self.line = Some(loc.at("on").line);
        let on = doc.get("on").ok_or("missing on")?;
        let mut args = if !prefix.is_empty() {
            inputs::resolve(on, "workflow_call", args)?
        } else if let Some(event) = self.preview {
            if !event.matches(on)? {
                self.stack.pop();
                return Ok(());
            }
            if matches!(event, Event::Schedule { .. }) {
                self.plan.times = cron::lines(on)?.into_iter().map(Into::into).collect();
            }
            Fields::new()
        } else {
            let inputs = inputs::resolve(on, "workflow_dispatch", args)?;
            // The event has every input as text.
            for (name, value) in &inputs {
                let name = format!("{}{}", condition::EVENT_INPUTS, name.to_ascii_lowercase());
                let value = condition::text(value)?;
                self.plan.github.insert(name, value.into());
            }
            inputs
        };
        inputs::complete(on, &mut args);
        if prefix.is_empty() {
            let name = doc.get("name").map_or(Ok(path), |v| {
                v.as_str()
                    .filter(|s| !s.contains('\0') && s.len() <= 16 * 1024)
                    .ok_or("invalid workflow name")
            })?;
            self.plan
                .github
                .insert("workflow".into(), Value::from(name));
        }
        let github = self.plan.github.clone();
        let event = github.get("event_name").and_then(Value::as_str);
        let mut sample = condition::samples(event.unwrap_or_default());
        sample.extend(github.clone());
        let workflow_scope = condition::Context {
            inputs: &args,
            github: &github,
            needs: &[],
            settled: &[],
            runtime: None,
            matrix: None,
            strategy: None,
            step: None,
        };
        if let Some(value) = doc.get("concurrency") {
            self.line = Some(loc.at("concurrency").line);
            if !prefix.is_empty() {
                return Err("called workflow concurrency is unsupported");
            }
            let scope = condition::Context {
                github: &sample,
                ..workflow_scope
            };
            self.group = Some(scope.concurrency(value)?.group);
            self.plan.concurrency = Some(value.clone());
        }
        if let Some(value) = doc.get("run-name") {
            self.line = Some(loc.at("run-name").line);
            if workflow_scope
                .template(value)?
                .is_some_and(|name| !name.is_string())
            {
                return Err("invalid run name");
            }
        }
        self.line = Some(loc.at("defaults").line);
        defaults(doc, &workflow_scope)?;
        self.line = Some(loc.at("permissions").line);
        let workflow_read = permissions(doc.get("permissions"), caller_read, caller_read)?;
        self.line = Some(loc.at("env").line);
        let globals = environment(doc, &workflow_scope)?;
        self.line = Some(loc.at("jobs").line);
        self.plan.sources.insert(path.into(), source.into());
        self.plan.contexts.insert(prefix.into(), args.clone());
        let jobs = doc
            .get("jobs")
            .and_then(Value::as_object)
            .ok_or("missing jobs")?;
        let mut ids = BTreeSet::new();
        if !(1..=32).contains(&jobs.len())
            || !jobs
                .keys()
                .all(|s| identifier(s) && ids.insert(s.to_ascii_lowercase()))
        {
            return Err("invalid workflow jobs");
        }
        let links = if !prefix.is_empty() {
            self.line = Some(loc.at("on").at("workflow_call").at("outputs").line);
            call_outputs(on, jobs)?
        } else {
            BTreeMap::new()
        };
        let mut completed = BTreeMap::<String, Range<usize>>::new();
        while completed.len() < jobs.len() {
            let before = completed.len();
            for (name, raw) in jobs {
                if completed.contains_key(name) {
                    continue;
                }
                let location = loc.at("jobs").at(name);
                self.line = Some(location.line);
                let job = self.known(
                    raw,
                    location,
                    &[
                        "name",
                        "runs-on",
                        "concurrency",
                        "steps",
                        "uses",
                        "with",
                        "secrets",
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
                let prerequisites: Vec<_> = needs
                    .iter()
                    .filter_map(|name| completed.get(*name).cloned())
                    .flatten()
                    .collect();
                let mut dependencies = if needs.is_empty() {
                    parents.to_vec()
                } else {
                    prerequisites
                        .iter()
                        .map(|&i| self.plan.jobs[i].id.clone())
                        .collect()
                };
                dependencies.sort();
                self.line = Some(location.at("permissions").line);
                let contents_read =
                    permissions(job.get("permissions"), workflow_read, caller_read)?;
                let context = condition::Context {
                    inputs: &args,
                    github: &github,
                    needs: &needs,
                    settled: &[],
                    runtime: None,
                    step: None,
                    matrix: None,
                    strategy: None,
                };
                self.line = Some(location.at("if").line);
                condition::Context {
                    github: &sample,
                    ..context
                }
                .condition(job.get("if"))?;
                self.line = Some(location.at("strategy").line);
                let strategy = job.get("strategy");
                let strategy = strategy.map(|v| matrix::known(v, &context)).transpose()?;
                let legs = matrix::expand(strategy.as_ref())?;
                let max_parallel = strategy
                    .as_ref()
                    .and_then(|s| s.get("max-parallel"))
                    .and_then(Value::as_u64)
                    .unwrap_or(legs.len() as u64);
                let fail_fast = strategy
                    .as_ref()
                    .and_then(|s| s.get("fail-fast"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let group_start = self.plan.jobs.len();
                let mut ranges = Vec::new();
                let mut calls = Vec::new();
                let total = legs.len();
                for (index, matrix) in legs.into_iter().enumerate() {
                    let start = self.plan.jobs.len();
                    self.line = Some(location.line);
                    let strategy_values =
                        schedule::strategy(index, total, max_parallel as usize, fail_fast);
                    let scope = condition::Context {
                        strategy: Some(&strategy_values),
                        matrix: Some(&matrix),
                        ..context
                    };
                    if let Some(name) = job.get("name") {
                        scope.template(name)?;
                    }
                    let id = format!("{prefix}{name}[{index}]");
                    if let Some(call) = job.get("uses") {
                        self.known(
                            raw,
                            location,
                            &[
                                "name",
                                "uses",
                                "with",
                                "secrets",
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
                        // Every secret is empty here, so a call has none to pass on.
                        for (_, value) in values(job.get("secrets").filter(|v| *v != "inherit"))? {
                            if scope.template(&value)? != Some("".into()) {
                                return Err("unsupported value for a secret");
                            }
                        }
                        let mut parameters = values(job.get("with"))?;
                        let mut deferred = Fields::new();
                        for (name, value) in &mut parameters {
                            match scope.template(value)? {
                                None => {
                                    deferred.insert(name.clone(), value.take());
                                }
                                known => {
                                    *value = known
                                        .filter(scalar)
                                        .ok_or("expected a known planning value")?;
                                }
                            }
                        }
                        let inner = format!("{id}/");
                        self.visit(target, &inner, parameters, &dependencies, contents_read)?;
                        ranges.push(start..self.plan.jobs.len());
                        if !deferred.is_empty() {
                            calls.push((inner, index, matrix, deferred));
                        }
                        continue;
                    }
                    if job.contains_key("with") {
                        return Err("unexpected job inputs");
                    }
                    self.line = Some(location.at("runs-on").line);
                    let labels = job.get("runs-on").ok_or("missing runs-on")?;
                    let labels = matrix::known(labels, &scope)?;
                    let runner = runner(&labels).ok_or("unsupported runner label")?;
                    self.line = Some(location.at("timeout-minutes").line);
                    let timeout_minutes = match job.get("timeout-minutes") {
                        Some(v) => scope
                            .resolve(v)?
                            .as_u64()
                            .filter(|minutes| *minutes > 0)
                            .ok_or("invalid job timeout")?
                            .min(MAX_MINUTES),
                        None => 30,
                    };
                    self.edges += dependencies.len();
                    if self.plan.jobs.len() >= 32 || self.edges > 256 {
                        return Err("expanded plan exceeds job or dependency limit");
                    }
                    self.line = Some(location.at("continue-on-error").line);
                    let continue_on_error = match job.get("continue-on-error") {
                        Some(v) => scope
                            .resolve(v)?
                            .as_bool()
                            .ok_or("invalid job continue-on-error")?,
                        None => false,
                    };
                    self.line = Some(location.at("defaults").line);
                    defaults(job, &scope)?;
                    self.line = Some(location.at("env").line);
                    self.job(job, globals + environment(job, &scope)?, &scope, location)?;
                    ranges.push(start..start + 1);
                    if let Some(raw) = job.get("concurrency") {
                        self.line = Some(location.at("concurrency").line);
                        let scope = condition::Context {
                            github: &sample,
                            ..scope
                        };
                        if self.group == Some(scope.concurrency(raw)?.group) {
                            return Err(SHARED_GROUP);
                        }
                    }
                    self.plan.jobs.push(Job {
                        definition_line: location.line,
                        id,
                        workflow: path.into(),
                        runner,
                        contents_read,
                        continue_on_error,
                        needs: dependencies.clone(),
                        matrix,
                        timeout_minutes,
                        max_parallel,
                        fail_fast,
                        state: "blocked".into(),
                        superseded_by: None,
                    });
                }
                let group = self.plan.groups.len();
                for (scope, leg, matrix, inputs) in calls {
                    let call = schedule::Call {
                        group,
                        leg,
                        matrix,
                        inputs,
                    };
                    self.plan.calls.insert(scope, call);
                }
                self.plan.groups.push(schedule::Group {
                    name: name.to_owned(),
                    call: job.contains_key("uses"),
                    exports: links
                        .iter()
                        .filter(|(_, (job, _))| job == name)
                        .map(|(key, (_, output))| (key.clone(), output.clone()))
                        .collect(),
                    outputs: values(job.get("outputs"))?,
                    fail_fast,
                    legs: ranges,
                    limit: max_parallel as usize,
                    scope: prefix.into(),
                    condition: job.get("if").cloned(),
                    concurrency: job.get("concurrency").cloned(),
                    needs: needs
                        .into_iter()
                        .filter_map(|name| {
                            completed
                                .get(name)
                                .cloned()
                                .map(|range| (name.to_owned(), range))
                        })
                        .collect(),
                });
                completed.insert(name.clone(), group_start..self.plan.jobs.len());
            }
            if completed.len() == before {
                return Err("cyclic job dependencies");
            }
        }
        self.stack.pop();
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn fixture(source: &str) -> Result<Plan, Diagnostic> {
    fixture_event(
        source,
        Event::WorkflowDispatch {
            inputs: Fields::new(),
        },
    )
}

#[cfg(test)]
pub(crate) fn fixture_event(source: &str, event: Event) -> Result<Plan, Diagnostic> {
    fixture_at(".github/workflows/ci.yml", source, event)
}

#[cfg(test)]
pub(crate) fn fixture_at(path: &str, source: &str, event: Event) -> Result<Plan, Diagnostic> {
    let d = Discovery {
        workflows: vec![super::Workflow {
            path: path.into(),
            oid: "a".repeat(40),
            diagnostic: None,
            source: Some(source.into()),
        }],
        ..Default::default()
    };
    preview(&d, path, event, "refs/heads/main")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_artifacts_require_scoped_inputs_and_reject_source_pins() {
        let source = include_str!("../../../tests/actions/artifacts.yml");
        let plan = fixture(source).unwrap();
        assert!(plan.supports_executor());
        let encoded = serde_json::to_vec(&plan).unwrap();
        let restored = serde_json::from_slice::<Plan>(&encoded).unwrap();
        assert!(restored.matches_catalog());
        assert_eq!(restored.digest().unwrap(), plan.digest().unwrap());
        for (from, to) in [
            ("path: dist,", "path: ../private,"),
            ("path: dist,", "path: .git/config,"),
            ("path: dist,", "path: 'dist/?',"),
            ("name: bundle, path: out", "path: out"),
            ("name: bundle, path: out", "name: bundle, run-id: 1"),
            ("retention-days: 1", "retention-days: -1"),
            (
                "upload-artifact@v4",
                "upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02",
            ),
        ] {
            assert!(fixture(&source.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn cache_requires_bounded_inputs_and_an_exact_native_tag() {
        let source = include_str!("../../../tests/actions/cache.yml");
        let plan = fixture(source).unwrap();
        assert!(plan.supports_executor());
        assert!(plan.matches_catalog());
        for (from, to) in [
            ("cache/restore@v4", "cache/restore@v3"),
            ("cache/save@v4", "cache/save@v7"),
            ("cache/restore@v4", "cache/save@v4"),
            ("key: never-save", "lookup-only: true"),
            ("path: ~/.npm", "path: ../outside"),
            ("path: ~/.npm", "path: .git/refs"),
            ("path: ~/.npm", "path: ~/../lease"),
            ("key: build-Linux-v1", "key: 'bad,key'"),
            ("key: build-Linux-v1", "unknown: no"),
            ("lookup-only: true", "lookup-only: maybe"),
            ("lookup-only: true", "save-always: true"),
            ("cache@v4", "cache@ea165f8d65b6e75b540449e92b4886f43607fa02"),
        ] {
            assert!(source.contains(from), "missing fixture input {from}");
            assert!(fixture(&source.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn a_matrix_and_the_runner_can_come_from_known_expressions() {
        let source = r#"on:
  workflow_dispatch:
    inputs: {all: {type: boolean, default: false}}
jobs:
  test:
    runs-on:
      - >-
        ${{ fromJSON('{"arm": "ubuntu-24.04", "mac": "macos-15"}')[matrix.target] }}
    strategy:
      fail-fast: ${{ !inputs.all }}
      max-parallel: ${{ fromJSON('2') }}
      matrix:
        target: ${{ fromJSON(inputs.all && '["arm", "mac"]' || '["arm"]') }}
        node: [20, "${{ fromJSON('22') }}"]
        include:
          - {target: arm, os: "${{ github.ref_name }}"}
    steps:
      - run: echo ok
"#;
        let plan = fixture(source).unwrap();
        let matrix = |job: &Job| job.matrix.values().cloned().collect::<Vec<_>>();
        let legs: Vec<_> = plan.jobs.iter().map(matrix).collect();
        let leg = |node: u8| vec![node.into(), "main".into(), Value::from("arm")];
        assert_eq!(legs, [leg(20), leg(22)]);
        assert_eq!(plan.jobs[0].runner, "ubuntu-24.04");
        assert!(plan.labels().is_empty());
        let own = source.replace("runs-on:", "runs-on:\n      - self-hosted\n      - big");
        let plan = fixture(&own).unwrap();
        assert_eq!(plan.jobs[0].runner, "self-hosted, big, ubuntu-24.04");
        assert!(plan.labels().into_iter().eq(["big", "self-hosted"]));
        for (from, to, reason) in [
            // A second leg selects a runner that Crab lacks.
            (
                "default: false",
                "default: true",
                "unsupported runner label",
            ),
            (
                "runs-on:",
                "runs-on:\n      - Windows",
                "unsupported runner label",
            ),
            (
                "runs-on:",
                "runs-on:\n      - a, b",
                "unsupported runner label",
            ),
            (
                "runs-on:",
                "runs-on:\n      - {group: a}",
                "unsupported runner label",
            ),
            (
                "matrix:\n        target: ${{ fromJSON(inputs.all",
                "matrix:\n        target: ${{ fromJSON(github.sha",
                "expected a known planning value",
            ),
            ("node: [20,", "node: [[20],", "invalid or oversized matrix"),
        ] {
            assert!(source.contains(from), "{from}");
            let issue = fixture(&source.replace(from, to)).err().unwrap();
            assert_eq!(issue.reason, reason, "{to}");
        }
    }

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
        assert_eq!(plan.jobs[1].matrix["extra"], Value::Null);
        assert_eq!(plan.pins.len(), 2);
        assert!(fixture(&yaml.replace("exclude: [{os: windows-latest}]", "exclude: []")).is_err());
        assert!(fixture(&yaml.replace("checkout@v4", "checkout@v9")).is_err());
    }

    #[test]
    fn checkout_rejects_unknown_inputs_and_invalid_values() {
        for value in [
            "false",
            "'false'",
            "true",
            "'true'",
            "false, fetch-depth: 1",
            "false, fetch-depth: 0",
            "false, fetch-depth: '50'",
            // Later attempts and commits do not change what a job checks out.
            "false, ref: '${{ inputs.none || github.sha }}'",
            "false, ref: '${{ github.ref }}'",
            "maybe",
            "false, ref: main",
            "false, ref: '${{ github.sha }}^'",
            "false, fetch-depth: -1",
            "false, fetch-depth: all",
            "false, fetch-depth: 1.5",
        ] {
            let yaml = format!(
                "on: {{workflow_dispatch: {{inputs: {{none: {{}}}}}}}}\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with: {{persist-credentials: {value}}}"
            );
            let refused = value == "maybe"
                || ["main", "^'", "-1", "all", "1.5"]
                    .iter()
                    .any(|end| value.ends_with(end));
            assert_eq!(fixture(&yaml).is_err(), refused, "{value}");
        }
    }

    #[test]
    fn setup_node_needs_a_version_or_a_file_that_names_one() {
        let job = "on: workflow_dispatch\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@v4";
        for args in [
            "node-version: 22",
            "node-version: '>=20', cache: npm, registry-url: 'https://npm.example.com'",
            "node-version-file: .nvmrc, cache-dependency-path: a/package-lock.json",
            // Later majors have more inputs. The program ignores them.
            "node-version: 22.x, package-manager-cache: false",
        ] {
            let plan = fixture(&format!("{job}\n        with: {{{args}}}")).unwrap();
            assert!(plan.supports_executor(), "{args}");
        }
        for (args, line) in [("", 6), ("\n        with: {cache: npm}", 7)] {
            let issue = fixture(&format!("{job}{args}")).err().unwrap();
            assert_eq!(issue.line, Some(line));
            assert_eq!(issue.reason, "missing node-version");
        }
    }

    #[test]
    fn checkout_validates_the_path_in_every_leg() {
        let source = r#"on: workflow_dispatch
jobs:
  test:
    runs-on: ubuntu-latest
    strategy: {matrix: {dir: [src, 'packages/web']}}
    steps:
      - uses: actions/checkout@v4
        with:
          path: ${{ matrix.dir }}
          persist-credentials: false
"#;
        assert_eq!(fixture(source).unwrap().jobs.len(), 2);
        for path in [
            "",
            "/tmp",
            "../dir",
            "dir/../src",
            " .git",
            "src/.GIT/objects",
            r"C:\src",
            "src//dir",
        ] {
            assert!(
                fixture(&source.replace("packages/web", path)).is_err(),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_partial_matrix_replacement_does_not_skip_cleanup() {
        let plan = fixture(
            r#"on: workflow_dispatch
jobs:
  build:
    runs-on: ubuntu-latest
    strategy: {matrix: {variant: [a, b]}}
    steps: [{run: echo build}]
  publish:
    needs: build
    if: contains('always()', 'always')
    runs-on: ubuntu-latest
    steps: [{run: echo publish}]
  cleanup:
    needs: build
    if: always()
    runs-on: ubuntu-latest
    steps: [{run: echo cleanup}]
"#,
        )
        .unwrap();
        let unavailable = |cancelled: BTreeSet<usize>| {
            plan.schedule(
                &cancelled
                    .into_iter()
                    .map(|i| (i, Change::Cancelled))
                    .collect(),
            )
            .unwrap()
            .into_iter()
            .enumerate()
            .filter_map(|(i, state)| {
                matches!(state, "cancelled" | "skipped").then_some(plan.jobs[i].id.as_str())
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(unavailable([0].into()), ["build[0]"]);
        let names = unavailable([0, 1].into());
        assert_eq!(names, ["build[0]", "build[1]", "publish[0]"]);
    }

    #[test]
    fn skipped_matrix_releases_only_explicit_status_checks_with_settled_needs() {
        let source = r#"on: workflow_dispatch
jobs:
  build:
    if: false
    strategy: {matrix: {target: [a, b]}}
    runs-on: ubuntu-latest
    steps: [{run: echo build}]
  report:
    needs: build
    if: always() && needs.build.result == 'skipped' && join(needs.*.result, ',') == 'skipped'
    runs-on: ubuntu-latest
    steps: [{run: echo report}]
  mixed:
    needs: [build, report]
    if: always()
    runs-on: ubuntu-latest
    steps: [{run: echo mixed}]
  implicit:
    needs: build
    if: contains('always()', 'always')
    runs-on: ubuntu-latest
    steps: [{run: echo implicit}]
  after:
    needs: implicit
    if: success()
    runs-on: ubuntu-latest
    steps: [{run: echo after}]
"#;
        let plan = fixture(source).unwrap();
        let states: BTreeMap<_, _> = plan
            .jobs
            .iter()
            .map(|job| (job.id.as_str(), job.state.as_str()))
            .collect();
        assert_eq!(states["report[0]"], "queued");
        assert_eq!(states["mixed[0]"], "blocked");
        assert_eq!(states["implicit[0]"], "skipped");
        assert_eq!(states["after[0]"], "skipped");
        assert!(
            fixture(&source.replace("contains('always()', 'always')", "needs.unknown.result"))
                .is_err()
        );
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
            ("needs.build.result", "needs.other.result"),
            ("needs.build.result", "needs.build.unrecognized"),
            ("steps.setup.outcome", "steps.future.outcome"),
            ("inputs.run) || false", "inputs.run) || matrix.node"),
            (
                "timeout-minutes: ${{ inputs.timeout }}",
                "timeout-minutes: 0",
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
            "on: workflow_dispatch\njobs: {a: {runs-on: ubuntu-latest, steps: [{run: x}]}, b: *template}",
            "on: push\njobs: {a: {runs-on: ubuntu-latest, steps: [{run: x}]}}",
        ] {
            assert!(fixture(source).is_err(), "{source}")
        }
    }
}
