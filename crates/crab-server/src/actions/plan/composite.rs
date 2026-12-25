//! Actions of the workspace and of other repositories on this server.
//! The steps of a composite action run in place of the step that uses it. They
//! see its inputs, its earlier steps and its status, not the job's.
use super::{
    Builder, Check, Fields, Plan, Value, catalog,
    condition::{self, Context},
    fields, identifier,
    runtime::{ACTIONS, Definition, Observation, Step, WORKSPACE, label},
    script::Script,
    source::{self, Location},
    values,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    rc::Rc,
};
use uuid::Uuid;

const MAX_DEPTH: usize = 10;
// What the steps of a job pass on. The runner checks the same number.
const STATE_BYTES: usize = 16 * 1024;

// A path without the parts that mean nothing. The root is empty.
fn relative(path: &str) -> Option<String> {
    let parts = path.split('/').filter(|part| !matches!(*part, "" | "."));
    let path = parts.collect::<Vec<_>>().join("/");
    (path.is_empty() || super::workspace_directory(&path)).then_some(path)
}

/// The folder of a local action, empty for the root, or the path of a local
/// workflow.
pub(super) fn target(uses: &str) -> Option<String> {
    relative(uses.strip_prefix("./")?)
}

/// An action from a repository of this server: `owner/name/folder@revision`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Shared<'a> {
    pub owner: &'a str,
    pub name: &'a str,
    pub folder: String,
    pub revision: &'a str,
}

impl<'a> Shared<'a> {
    /// None also for the actions that this server implements itself.
    pub(crate) fn parse(uses: &'a str) -> Option<Self> {
        let (action, revision) = uses.split_once('@')?;
        let mut parts = action.splitn(3, '/');
        let (owner, name) = (parts.next()?, parts.next()?);
        let folder = relative(parts.next().unwrap_or_default())?;
        let valid = [owner, name].map(crate::config::valid_repository_component);
        let shared = valid == [true; 2]
            && !revision.is_empty()
            && !revision.contains('@')
            && !catalog::implements(action);
        shared.then_some(Self {
            owner,
            name,
            folder,
            revision,
        })
    }
}

/// What the name of a shared action meant when the run was planned.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Import {
    pub repository: Uuid,
    pub commit: String,
    pub file: String,
    pub source: String,
}

/// A shared action, or the reason why planning cannot use it.
pub(crate) type Imported = Result<Import, &'static str>;

/// The files that can define the action in a folder. The first one wins.
pub(crate) fn files(folder: &str) -> [String; 2] {
    let slash = if folder.is_empty() { "" } else { "/" };
    ["yml", "yaml"].map(|ending| format!("{folder}{slash}action.{ending}"))
}

/// The local actions and workflows, and the shared actions, that a workflow or
/// an action names.
pub(crate) fn uses(source: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut local, mut shared) = (BTreeSet::new(), BTreeSet::new());
    let Ok((doc, _)) = source::parse(source, &mut None) else {
        return (local, shared);
    };
    let jobs = doc["jobs"].as_object().into_iter().flat_map(Fields::values);
    for owner in jobs.chain([&doc["runs"]]) {
        local.extend(owner["uses"].as_str().and_then(target));
        let steps = owner["steps"].as_array().into_iter().flatten();
        for uses in steps.filter_map(|step| step["uses"].as_str()) {
            local.extend(target(uses));
            shared.extend(Shared::parse(uses).map(|_| uses.to_owned()));
        }
    }
    (local, shared)
}

// The inputs of an action are text. As in `Context`, a mapping stands for one
// that waits for the run.
fn argument(raw: &Value, scope: &Context<'_>) -> Check<Value> {
    if raw.is_null() {
        return Ok("".into());
    }
    Ok(match scope.template(raw)? {
        Some(value) => condition::text(&value)?.into(),
        None => Value::Object(Fields::new()),
    })
}

// As on GitHub, neither a missing nor an undeclared argument is an error.
fn inputs(definition: &Value, mut arguments: Fields, caller: &Context<'_>) -> Check<Fields> {
    let (none, ids) = (Fields::new(), BTreeSet::new());
    // Jobs have no token, and no GitHub is around. Most actions that ask for
    // them work without. The others report what they miss.
    let mut github = caller.github.clone();
    github.extend(["server_url", "token"].map(|name| (name.to_owned(), "".into())));
    let scope = Context {
        inputs: &none,
        github: &github,
        needs: &[],
        settled: &[],
        step: Some(&ids),
        ..*caller
    };
    let mut inputs = Fields::new();
    for (name, spec) in values(definition.get("inputs"))? {
        if !identifier(&name) {
            return Err("invalid input of an action");
        }
        let given = arguments.keys().find(|key| key.eq_ignore_ascii_case(&name));
        let given = given.cloned().and_then(|key| arguments.remove(&key));
        let value = match given {
            Some(value) => value,
            None => argument(spec.get("default").unwrap_or(&Value::Null), &scope)?,
        };
        inputs.insert(name, value);
    }
    inputs.extend(arguments);
    Ok(inputs)
}

fn action_path(root: &str, folder: &str) -> String {
    let slash = if folder.is_empty() { "" } else { "/" };
    format!("{root}{slash}{folder}")
}

// The commit names the folder, because it names the content of all files.
fn shared_root(commit: &str) -> String {
    format!("{ACTIONS}/{commit}")
}

// Where an action comes from.
enum Origin<'a> {
    Local(String),
    Shared(Shared<'a>),
    // The runner image has its programs.
    SetupNode,
}

// Where the image has them, and their interface.
const SETUP_NODE: (&str, &str) = ("/probe/setup-node", include_str!("setup-node.yml"));

impl<'a> Origin<'a> {
    fn parse(uses: &'a str) -> Option<Self> {
        if uses.starts_with("actions/setup-node@") {
            return Some(Self::SetupNode);
        }
        let shared = || Shared::parse(uses).map(Self::Shared);
        target(uses).map(Self::Local).or_else(shared)
    }
}

/// Whether an action has a definition, unlike those that Crab implements.
pub(super) fn has_definition(uses: &str) -> bool {
    Origin::parse(uses).is_some()
}

// The folder of an action in its repository, and its definition.
struct Located<'a> {
    folder: String,
    // The folder in the sandbox.
    path: String,
    // How a diagnostic names the file.
    file: String,
    source: &'a str,
}

impl<'a> Builder<'a> {
    // Checks an action with the inputs of the step that uses it.
    pub(super) fn action(
        &mut self,
        step: &Fields,
        uses: &str,
        inherited: usize,
        scope: &Context<'_>,
        loc: &Location,
    ) -> Check<()> {
        let mut arguments = Fields::new();
        for (name, raw) in values(step.get("with"))? {
            self.line = Some(loc.at("with").at(&name).line);
            arguments.insert(name, argument(&raw, scope)?);
        }
        self.line = Some(loc.at("uses").line);
        let found = self.locate(uses, scope)?;
        if self.stack.len() >= MAX_DEPTH || self.stack.contains(&found.file) {
            return Err("recursive or excessive action calls");
        }
        // From here on, a problem is in the file of the action.
        self.stack.push(found.file);
        let parsed = self.definition(found.source)?;
        let caller = loc;
        let (definition, loc) = &*parsed;
        let runs = &definition["runs"];
        self.line = Some(loc.at("runs").line);
        let script = Script::parse(runs, &found.folder)?;
        self.line = Some(loc.at("inputs").line);
        let inputs = inputs(definition, arguments, scope)?;
        if let Some(script) = script {
            self.line = Some(loc.at("runs").at("post-if").line);
            let phases = 1 + usize::from(script.post.is_some());
            let condition = script.post.as_ref().map(|(_, condition)| condition);
            let (none, ids) = (Fields::new(), BTreeSet::new());
            let context = Context {
                inputs: &none,
                needs: &[],
                settled: &[],
                step: Some(&ids),
                ..*scope
            };
            context.condition(condition)?;
            self.count(phases)?;
            self.stack.pop();
            return Ok(());
        }
        self.line = Some(loc.at("runs").line);
        let using = runs["using"].as_str().unwrap_or_default();
        if !using.eq_ignore_ascii_case("composite") {
            return Err("unsupported kind of action");
        }
        if step.contains_key("timeout-minutes") {
            self.stack.pop();
            self.line = Some(caller.at("timeout-minutes").line);
            return Err("unsupported timeout for a composite action");
        }
        let steps = fields(runs, &["using", "steps"])?.get("steps");
        let steps = steps.and_then(Value::as_array).ok_or("missing steps")?;
        let mut github = scope.github.clone();
        github.insert("action_path".into(), found.path.into());
        let context = Context {
            inputs: &inputs,
            github: &github,
            needs: &[],
            settled: &[],
            step: None,
            ..*scope
        };
        let ids = self.steps(steps, inherited, &context, loc.at("runs").at("steps"), true)?;
        let context = Context {
            step: Some(&ids),
            ..context
        };
        for (name, spec) in values(definition.get("outputs"))? {
            self.line = Some(loc.at("outputs").at(&name).line);
            let value = spec.get("value").filter(|_| identifier(&name));
            context.template(value.ok_or("invalid output of a composite action")?)?;
        }
        self.stack.pop();
        Ok(())
    }

    // The digest of the plan covers the definition, so that a changed action
    // needs a new approval, as a changed workflow does.
    fn locate(&mut self, uses: &str, scope: &Context<'_>) -> Check<Located<'a>> {
        match Origin::parse(uses).ok_or("expected a pinned action")? {
            Origin::Local(folder) => {
                let around = scope.github.get("action_path").and_then(Value::as_str);
                if around.is_some_and(|path| path.starts_with(ACTIONS)) {
                    return Err("a shared action cannot use a local one");
                }
                if !self.checked_out {
                    return Err("a local action needs the commit in the workspace");
                }
                let (file, source) = files(&folder)
                    .iter()
                    .find_map(|file| self.discovery.actions.get_key_value(file))
                    .ok_or("unavailable action file")?;
                let known = self.plan.sources.entry(file.clone());
                known.or_insert_with(|| source.clone());
                Ok(Located {
                    path: action_path(WORKSPACE, &folder),
                    folder,
                    file: file.clone(),
                    source,
                })
            }
            Origin::Shared(shared) => {
                let found = self.discovery.imports.get(uses);
                let import = found.ok_or("unavailable action repository")?;
                let import = import.as_ref().map_err(|reason| *reason)?;
                let known = self.plan.imports.entry(uses.to_owned());
                known.or_insert_with(|| import.clone());
                let Shared {
                    owner,
                    name,
                    folder,
                    revision,
                } = shared;
                Ok(Located {
                    path: action_path(&shared_root(&import.commit), &folder),
                    folder,
                    file: format!("{owner}/{name}/{}@{revision}", import.file),
                    source: &import.source,
                })
            }
            Origin::SetupNode => Ok(Located {
                folder: String::new(),
                path: SETUP_NODE.0.into(),
                file: uses.into(),
                source: SETUP_NODE.1,
            }),
        }
    }

    fn definition(&mut self, source: &'a str) -> Check<Rc<(Value, Location)>> {
        if let Some(known) = self.actions.get(source) {
            return Ok(known.clone());
        }
        self.line = None;
        let parsed = Rc::new(source::parse(source, &mut self.line)?);
        self.actions.insert(source, parsed.clone());
        Ok(parsed)
    }
}

/// A composite action while its steps run. The runner keeps it between two steps.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Call {
    pub(super) path: String,
    pub(super) inputs: Fields,
    // The `env` of the step that uses the action.
    pub(super) env: BTreeMap<String, String>,
    pub(super) steps: BTreeMap<String, Step>,
    failed: bool,
    // It was skipped or could not start, so none of its steps runs.
    closed: bool,
    // Its failure does not fail what is around it.
    tolerated: bool,
}

/// What the server changed in the state that the runner keeps.
#[derive(Serialize)]
pub(super) struct State {
    failed: bool,
    steps: BTreeMap<String, Step>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    calls: Vec<Call>,
}

impl Observation {
    /// Whether an earlier step failed, as the next step sees it.
    pub(super) fn failing(&self) -> bool {
        self.calls.last().map_or(self.failed, |call| call.failed)
    }

    pub(super) fn closed(&self) -> bool {
        self.calls.last().is_some_and(|call| call.closed)
    }

    pub(super) fn state(&self) -> State {
        State {
            failed: self.failed,
            steps: self.steps.clone(),
            calls: self.calls.clone(),
        }
    }

    // The runner counts the same fields.
    fn size(&self) -> usize {
        let state = Self {
            files: None,
            file_scope: None,
            ..self.clone()
        };
        serde_json::to_vec(&state).map_or(usize::MAX, |state| state.len())
    }
}

/// The steps of a job in the order they run. The steps of a composite action
/// take the place of the step that uses it. The job ends with the steps that
/// clean up after JavaScript actions.
#[derive(Default)]
pub(super) struct Layout {
    pub steps: Vec<Entry>,
    // An action comes before the actions that it uses itself.
    actions: Vec<Site>,
}

pub(super) struct Entry {
    pub step: Fields,
    // The composite action that the step belongs to.
    action: Option<usize>,
    pub program: Option<Program>,
}

// A program of a JavaScript action.
pub(super) struct Program {
    node: u8,
    // Its path in the sandbox.
    file: String,
    phase: Phase,
}

enum Phase {
    Main(Source),
    // Cleans up after the main phase in this step.
    Post(usize),
}

// A step that uses a composite action.
struct Site {
    step: Fields,
    action: Option<usize>,
    source: Source,
    range: Range<usize>,
}

// An action as the plan holds it.
struct Source {
    // Its folder in the sandbox.
    path: String,
    origin: Definer,
    // Of its text.
    digest: [u8; 32],
    definition: Value,
}

// What must hold the definition of an action in the sandbox.
enum Definer {
    File(String),
    Commit(String, Uuid),
    Image,
}

impl Plan {
    pub(super) fn layout(&self, job: &Value) -> Check<Layout> {
        let mut layout = Layout::default();
        let mut posts = Vec::new();
        layout.add(self, &job["steps"], None, &mut posts)?;
        // The action that started last cleans up first.
        layout.steps.extend(posts.into_iter().rev());
        Ok(layout)
    }
}

impl Layout {
    // Planning has refused cycles.
    fn add(
        &mut self,
        plan: &Plan,
        steps: &Value,
        action: Option<usize>,
        posts: &mut Vec<Entry>,
    ) -> Check<()> {
        for step in steps.as_array().ok_or("missing steps")? {
            let step = step.as_object().ok_or("invalid step")?.clone();
            let uses = step.get("uses").and_then(Value::as_str);
            let uses = uses.and_then(|uses| Some((uses, Origin::parse(uses)?)));
            let Some((uses, origin)) = uses else {
                self.steps.push(Entry {
                    step,
                    action,
                    program: None,
                });
                continue;
            };
            let (root, folder, origin, text) = match origin {
                Origin::Local(folder) => {
                    let (file, text) = files(&folder)
                        .iter()
                        .find_map(|file| plan.sources.get_key_value(file))
                        .ok_or("missing action")?;
                    let file = Definer::File(file.clone());
                    (WORKSPACE.to_owned(), folder, file, text.as_str())
                }
                Origin::Shared(shared) => {
                    let import = plan.imports.get(uses).ok_or("missing action")?;
                    let commit = Definer::Commit(import.commit.clone(), import.repository);
                    let root = shared_root(&import.commit);
                    (root, shared.folder, commit, import.source.as_str())
                }
                Origin::SetupNode => {
                    let (root, text) = SETUP_NODE;
                    (root.to_owned(), String::new(), Definer::Image, text)
                }
            };
            let digest = Sha256::digest(text).into();
            let known = self.sources().find(|source| source.digest == digest);
            let source = Source {
                path: action_path(&root, &folder),
                origin,
                digest,
                definition: match known {
                    Some(source) => source.definition.clone(),
                    None => source::parse(text, &mut None)?.0,
                },
            };
            let index = self.steps.len();
            if let Some(script) = Script::parse(&source.definition["runs"], &folder)? {
                let program = |file, phase| {
                    Some(Program {
                        node: script.node,
                        file: action_path(&root, file),
                        phase,
                    })
                };
                if let Some((file, condition)) = &script.post {
                    posts.push(Entry {
                        step: Fields::from_iter([("if".into(), condition.clone())]),
                        action: None,
                        program: program(file, Phase::Post(index)),
                    });
                }
                self.steps.push(Entry {
                    step,
                    action,
                    program: program(&script.main, Phase::Main(source)),
                });
                continue;
            }
            let steps = source.definition["runs"]["steps"].clone();
            let site = self.actions.len();
            self.actions.push(Site {
                step,
                action,
                source,
                range: index..index,
            });
            self.add(plan, &steps, Some(site), posts)?;
            self.actions[site].range.end = self.steps.len();
        }
        Ok(())
    }

    fn sources(&self) -> impl Iterator<Item = &Source> {
        let actions = self.actions.iter().map(|site| &site.source);
        actions.chain(self.steps.iter().filter_map(Entry::source))
    }

    /// The commits that hold the shared actions, and their repositories.
    pub(super) fn shared(&self) -> BTreeMap<String, Uuid> {
        let commits = self.sources().filter_map(|source| match &source.origin {
            Definer::Commit(commit, repository) => Some((commit.clone(), *repository)),
            Definer::File(_) | Definer::Image => None,
        });
        commits.collect()
    }

    fn starting(&self, index: usize) -> impl Iterator<Item = &Site> {
        let actions = self.actions.iter();
        actions.filter(move |site| site.range.start == index)
    }

    // The outermost comes last.
    fn ending(&self, next: usize) -> impl Iterator<Item = &Site> {
        let actions = self.actions.iter().rev();
        actions.filter(move |site| site.range.end == next)
    }

    /// Whether an action starts with this step or ended before it.
    pub(super) fn turns(&self, index: usize) -> bool {
        let mut turns = self.starting(index).chain(self.ending(index));
        turns.next().is_some()
    }

    pub(super) fn labels(&self) -> Vec<String> {
        let name = |index: usize| {
            let around = self.actions.iter().filter(|s| s.range.contains(&index));
            let names = around.map(|site| &site.step);
            let names = names.chain([&self.steps[index].step]).map(label);
            names.collect::<Vec<_>>().join(" / ")
        };
        let labels = self.steps.iter().enumerate().map(|(index, entry)| {
            let program = entry.program.as_ref();
            let label = match program.map(|program| &program.phase) {
                Some(Phase::Post(main)) => format!("Post {}", name(*main)),
                _ => name(index),
            };
            label.chars().take(100).collect()
        });
        labels.collect()
    }

    // The IDs of the steps that an action, or else the job, has finished.
    fn finished(&self, action: Option<usize>, index: usize) -> BTreeSet<&str> {
        let steps = self.steps[..index].iter().map(|s| (s.action, &s.step));
        let actions = self.actions.iter().filter(|s| s.range.end <= index);
        steps
            .chain(actions.map(|site| (site.action, &site.step)))
            .filter(|(owner, _)| *owner == action)
            .filter_map(|(_, step)| step.get("id")?.as_str())
            .collect()
    }

    /// Checks that the runner reported each named step before this one, in the
    /// job and in every action that has not ended.
    pub(super) fn check(&self, index: usize, runtime: &Observation) -> Check<()> {
        let open = self.actions.iter().enumerate().filter(|(_, site)| {
            let range = &site.range;
            range.start < index && index < range.end
        });
        let expected = [None].into_iter().chain(open.map(|(i, _)| Some(i)));
        let calls = runtime.calls.iter().map(|call| &call.steps);
        let reported = [&runtime.steps].into_iter().chain(calls);
        expected
            .map(|action| self.finished(action, index))
            .eq(reported.map(|steps| steps.keys().map(String::as_str).collect()))
            .then_some(())
            .ok_or("expected observations for preceding named steps")
    }

    /// Bytes that the results of this and later steps can add to the state.
    pub(super) fn reserve(&self, next: usize) -> usize {
        let named = |step: &Fields| {
            let id = step.get("id").and_then(Value::as_str);
            id.map_or(0, |id| id.len() + 64)
        };
        let steps = self.steps[next..].iter().map(|entry| named(&entry.step));
        let actions = self.actions.iter().filter(|site| site.range.end >= next);
        let results: usize = steps.chain(actions.map(|site| named(&site.step))).sum();
        // An action that cannot start still takes some space while its steps
        // are skipped.
        let later = self.actions.iter().any(|site| site.range.start >= next);
        results + if later { MAX_DEPTH * 128 } else { 0 }
    }

    /// The files that expressions need between a step and the end of the next.
    pub(super) fn file_scope(
        &self,
        index: usize,
        outputs: &Value,
    ) -> Option<BTreeSet<condition::Scope>> {
        fn each<'a>(
            source: &'a Source,
            kind: &str,
            field: &'a str,
        ) -> impl Iterator<Item = &'a Value> {
            let specs = source.definition[kind].as_object().into_iter();
            specs.flat_map(Fields::values).map(move |spec| &spec[field])
        }
        let next = index + 1;
        let ending = self.ending(next).map(|site| &site.source);
        let ending = ending.flat_map(|source| each(source, "outputs", "value"));
        let step = self.steps.get(next);
        let last = step.is_none().then_some(outputs);
        let steps = self.starting(next).map(|site| &site.step);
        let steps = steps.chain(step.map(|entry| &entry.step));
        let starting = || {
            let sources = self.starting(next).map(|site| &site.source);
            sources.chain(step.and_then(Entry::source))
        };
        let defaults = starting().flat_map(|source| each(source, "inputs", "default"));
        let values = steps.flat_map(Fields::values).chain(defaults);
        let mut scopes = condition::hash_scopes(ending.chain(values).chain(last))?;
        // A local action must still be the planned one when it starts.
        scopes.extend(starting().filter_map(|source| match &source.origin {
            Definer::File(file) => Some((file.clone(), String::new())),
            Definer::Commit(..) | Definer::Image => None,
        }));
        Some(scopes)
    }

    /// Opens the actions that start with a step. Returns why one of them could
    /// not start.
    pub(super) fn open(
        &self,
        index: usize,
        job: &Definition<'_>,
        observed: &mut Observation,
    ) -> Option<&'static str> {
        let mut failure = None;
        for site in self.starting(index) {
            let closed = Call {
                closed: true,
                ..Default::default()
            };
            let entered = if observed.closed() {
                Ok(None)
            } else {
                job.enter(&site.step, observed)
            };
            let (call, reason) = match entered {
                Ok(None) => (closed, None),
                Err(reason) => (closed, Some(reason)),
                Ok(Some(view)) => {
                    let tolerated = site.tolerated(job, &view);
                    let started = site.start(job, &view).and_then(|call| {
                        let call = Call { tolerated, ..call };
                        let mut state = observed.clone();
                        state.calls.push(call.clone());
                        if state.size() + self.reserve(index) > STATE_BYTES {
                            return Err("its inputs and environment exceed 16 KiB");
                        }
                        Ok(call)
                    });
                    match started {
                        Ok(call) => (call, None),
                        Err(reason) => (
                            Call {
                                tolerated,
                                ..closed
                            },
                            Some(reason),
                        ),
                    }
                }
            };
            observed.calls.push(Call {
                failed: reason.is_some(),
                ..call
            });
            failure = failure.or(reason);
        }
        failure
    }

    /// Closes the actions that ended with a step and passes their results on.
    /// Returns why an output could not be evaluated.
    pub(super) fn settle(
        &self,
        index: usize,
        job: &Definition<'_>,
        observed: &mut Observation,
    ) -> Check<Option<&'static str>> {
        let mut failure = None;
        for site in self.ending(index + 1) {
            let outputs = if observed.closed() {
                Ok(BTreeMap::new())
            } else {
                site.outputs(job, observed)
            };
            let call = observed.calls.pop().ok_or("missing composite action")?;
            let outputs = outputs.and_then(|outputs| {
                let size = serde_json::to_vec(&outputs).map_or(usize::MAX, |v| v.len());
                let room = STATE_BYTES.saturating_sub(observed.size() + self.reserve(index + 1));
                if size > room {
                    return Err("the outputs of its steps exceed 16 KiB");
                }
                Ok(outputs)
            });
            let reason = outputs.as_ref().err().copied();
            let failed = call.failed || reason.is_some();
            let outcome = match (failed, call.closed) {
                (true, _) => "failure",
                (false, true) => "skipped",
                (false, false) => "success",
            };
            let tolerated = failed && call.tolerated;
            let step = Step {
                outcome: outcome.into(),
                conclusion: if tolerated { "success" } else { outcome }.into(),
                outputs: outputs.unwrap_or_default(),
            };
            let (steps, status) = match observed.calls.last_mut() {
                Some(parent) => (&mut parent.steps, &mut parent.failed),
                None => (&mut observed.steps, &mut observed.failed),
            };
            *status |= failed && !tolerated;
            if let Some(id) = site.step.get("id").and_then(Value::as_str) {
                steps.insert(id.to_owned(), step);
            }
            failure = failure.or(reason);
        }
        Ok(failure)
    }
}

impl Source {
    // The inputs of the step that starts this action.
    fn start(&self, step: &Fields, context: &Context<'_>, view: &Observation) -> Check<Fields> {
        // An earlier step can change any file of the workspace.
        if let Definer::File(file) = &self.origin {
            let files = view.files.as_ref().ok_or("its file could not be read")?;
            match files.get(file) {
                Some(digest) if *digest == self.digest => {}
                Some(_) => return Err("its file has changed since the checkout"),
                None => return Err("its file is missing in the workspace"),
            }
        }
        let mut arguments = Fields::new();
        for (name, raw) in values(step.get("with"))? {
            arguments.insert(name, argument(&raw, context)?);
        }
        let inputs = inputs(&self.definition, arguments, context)?;
        if inputs.values().any(Value::is_object) {
            return Err("unresolved input of an action");
        }
        Ok(inputs)
    }
}

impl Entry {
    fn source(&self) -> Option<&Source> {
        match &self.program.as_ref()?.phase {
            Phase::Main(source) => Some(source),
            Phase::Post(_) => None,
        }
    }
}

impl Program {
    /// Adds what the runner needs for this program to its expanded step.
    pub(super) fn load(
        &self,
        entry: &Entry,
        step: &mut Fields,
        context: &Context<'_>,
        view: &Observation,
    ) -> Check<()> {
        let mut program = Fields::from_iter([
            ("node".into(), self.node.into()),
            ("file".into(), self.file.as_str().into()),
        ]);
        match &self.phase {
            // The runner keeps the inputs and the state of the main phase.
            Phase::Post(main) => program.insert("main".into(), (*main).into()),
            Phase::Main(source) => {
                let inputs = source.start(&entry.step, context, view)?;
                step.insert("with".into(), inputs.into());
                // Later steps can change all other variables until the end.
                let own = entry.step.get("env").and_then(Value::as_object);
                let own = own.into_iter().flat_map(Fields::keys);
                let own = own.chain(view.calls.iter().flat_map(|call| call.env.keys()));
                program.insert("env".into(), own.cloned().collect())
            }
        };
        step.insert("program".into(), program.into());
        Ok(())
    }
}

impl Site {
    // Planning has checked that this value is known and a boolean.
    fn tolerated(&self, job: &Definition<'_>, view: &Observation) -> bool {
        let value = self.step.get("continue-on-error");
        value.is_some_and(|v| job.context(view).resolve(v) == Ok(Value::Bool(true)))
    }

    fn start(&self, job: &Definition<'_>, view: &Observation) -> Check<Call> {
        let inputs = self.source.start(&self.step, &job.context(view), view)?;
        let env = self.step.get("env").and_then(Value::as_object);
        let env = env.into_iter().flat_map(Fields::keys);
        let env = env.filter_map(|name| view.env.get_key_value(name));
        Ok(Call {
            path: self.source.path.clone(),
            inputs,
            env: env.map(|(k, v)| (k.clone(), v.clone())).collect(),
            ..Default::default()
        })
    }

    fn outputs(
        &self,
        job: &Definition<'_>,
        observed: &Observation,
    ) -> Check<BTreeMap<String, String>> {
        let mut view = observed.clone();
        view.env = job.environment(observed)?;
        let context = job.context(&view);
        let outputs = values(self.source.definition.get("outputs"))?.into_iter();
        let outputs = outputs.map(|(name, spec)| {
            let value = context.template(&spec["value"])?;
            let value = value.ok_or("unresolved output of a composite action")?;
            Ok((name, condition::text(&value)?))
        });
        outputs.collect()
    }
}

#[cfg(test)]
#[path = "composite_tests.rs"]
mod tests;
