//! Evaluate dependency groups in topological order, children before callers.
use super::{
    Check, Fields, Plan, Value,
    condition::{Context, Need},
    inputs,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

/// What a finished job leaves for the jobs that need it.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub failed: bool,
    pub outputs: Fields,
}

impl Outcome {
    // A run keeps up to 32 outcomes in one document.
    pub(crate) const BYTES: usize = 2048;
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Change {
    Replaced(uuid::Uuid),
    /// The lease of the job ended then, at its time limit or because its
    /// runner was lost before that.
    Expired {
        at: i64,
        lost: bool,
    },
    Completed(Outcome),
    Reused {
        attempt: u32,
        outputs: Fields,
        #[serde(default)]
        failed: bool,
    },
    Skipped,
    /// An earlier attempt cancelled the job.
    Cancelled,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Group {
    pub name: String,
    pub legs: Vec<Range<usize>>,
    pub limit: usize,
    pub fail_fast: bool,
    pub call: bool,
    pub scope: String,
    pub needs: Vec<(String, Range<usize>)>,
    pub condition: Option<Value>,
    pub concurrency: Option<Value>,
    pub outputs: Fields,
    pub exports: BTreeMap<String, String>,
}

/// One leg of a call to a reusable workflow whose inputs, as written, need the
/// results of earlier jobs or the values of the run.
#[derive(Deserialize, Serialize)]
pub(super) struct Call {
    pub group: usize,
    pub leg: usize,
    pub matrix: Fields,
    pub inputs: Fields,
}

pub(super) fn strategy(index: usize, total: usize, limit: usize, fail_fast: bool) -> Fields {
    Fields::from_iter([
        ("job-index".into(), Value::from(index)),
        ("job-total".into(), Value::from(total)),
        ("max-parallel".into(), Value::from(limit)),
        ("fail-fast".into(), Value::from(fail_fast)),
    ])
}

/// What a walk knows about the jobs so far.
struct Progress {
    states: Vec<&'static str>,
    outputs: Vec<Fields>,
    /// The results of all jobs before a group, by the first job of the group.
    before: Vec<BTreeSet<&'static str>>,
}

/// The jobs that a group needs.
#[derive(Default)]
struct Needs<'a> {
    names: Vec<&'a str>,
    /// Those that ended, as did every job before them.
    settled: Vec<Need<'a>>,
    /// The results of these jobs and of every job before them.
    chain: BTreeSet<&'static str>,
}

impl Progress {
    fn needs<'a>(&self, group: &'a Group) -> Check<Needs<'a>> {
        let mut needs = Needs::default();
        for (name, range) in &group.needs {
            needs.names.push(name);
            let jobs = self
                .states
                .get(range.clone())
                .ok_or("invalid prerequisite range")?;
            let result = [
                "queued",
                "blocked",
                "failure",
                "cancelled",
                "success",
                "skipped",
            ]
            .into_iter()
            .find(|s| jobs.contains(s))
            .ok_or("missing prerequisite result")?;
            let mut chain = self.before[range.start].clone();
            chain.insert(result);
            needs.chain.extend(&chain);
            // A constant condition skips a job while others before it run.
            if chain.iter().any(|s| matches!(*s, "queued" | "blocked")) {
                continue;
            }
            let mut outputs = Fields::new();
            for i in range.clone() {
                outputs.extend(self.outputs[i].clone());
            }
            needs.settled.push(Need {
                name,
                result,
                chain,
                outputs,
            });
        }
        Ok(needs)
    }
}

impl Plan {
    // Every group that a call needs comes before the groups of the called
    // workflow, so its inputs are final when the first of those is evaluated.
    fn call_inputs<'a>(
        &'a self,
        scope: &'a str,
        known: &mut BTreeMap<&'a str, Fields>,
        progress: &Progress,
    ) -> Check<()> {
        if known.contains_key(scope) {
            return Ok(());
        }
        let mut values = self
            .contexts
            .get(scope)
            .ok_or("missing call inputs")?
            .clone();
        if let Some(call) = self.calls.get(scope) {
            let group = self.groups.get(call.group).ok_or("missing call")?;
            self.call_inputs(&group.scope, known, progress)?;
            let needs = progress.needs(group)?;
            let strategy = strategy(call.leg, group.legs.len(), group.limit, group.fail_fast);
            let context = Context {
                inputs: known
                    .get(group.scope.as_str())
                    .ok_or("missing call inputs")?,
                github: &self.github,
                needs: &needs.names,
                settled: &needs.settled,
                runtime: None,
                step: None,
                matrix: Some(&call.matrix),
                strategy: Some(&strategy),
            };
            // A skipped call has no inputs. Its dependencies can lack the
            // outputs that they would come from.
            if needs.names.len() == needs.settled.len()
                && context.condition(group.condition.as_ref())? == Some(true)
            {
                for (name, template) in &call.inputs {
                    let Some(value) = context.template(template)? else {
                        continue;
                    };
                    let declared = values.get_mut(name).ok_or("missing call input")?;
                    if !inputs::accepts(declared, &value) {
                        return Err("invalid workflow input");
                    }
                    *declared = value;
                }
            }
        }
        known.insert(scope, values);
        Ok(())
    }

    // Recompute from immutable observations on retry. A call exposes only
    // explicitly declared exports. A matrix merges in frozen leg order.
    pub(crate) fn schedule(&self, changes: &BTreeMap<usize, Change>) -> Check<Vec<&'static str>> {
        self.walk(changes, |_, _, _| Ok(()), |_, _| {})
    }

    // Preserve the original evaluated outputs, including run_attempt and
    // matrix expressions. Re-evaluating them in the next attempt changes needs.
    pub(crate) fn reuse_other_jobs(
        &self,
        changes: &BTreeMap<usize, Change>,
        attempt: u32,
        target: Option<&str>,
    ) -> Check<BTreeMap<usize, Change>> {
        let mut values = BTreeMap::new();
        let states = self.walk(
            changes,
            |_, _, _| Ok(()),
            |i, outputs| {
                values.insert(i, outputs.clone());
            },
        )?;
        if target.is_none() && !states.contains(&"failure") {
            return Err("no failed jobs");
        }
        let mut retry = BTreeSet::new();
        let mut reused = BTreeMap::new();
        // Expanded jobs are topological. Include successful always() jobs
        // downstream of a failure, even through skipped dependencies.
        for (i, (job, state)) in self.jobs.iter().zip(states).enumerate() {
            let selected = target.map_or(state == "failure", |id| job.id == id);
            if selected && !matches!(state, "success" | "failure") {
                return Err("job did not finish");
            }
            if selected || job.needs.iter().any(|id| retry.contains(id)) {
                retry.insert(job.id.clone());
                continue;
            }
            let change = match state {
                "success" | "failure" => Change::Reused {
                    failed: state == "failure",
                    attempt: match changes.get(&i) {
                        Some(Change::Reused { attempt, .. }) => *attempt,
                        _ => attempt,
                    },
                    outputs: values.remove(&i).ok_or("missing job outputs")?,
                },
                "skipped" => Change::Skipped,
                "cancelled" => Change::Cancelled,
                _ => return Err("unfinished job"),
            };
            reused.insert(i, change);
        }
        // A retained failure in another matrix leg can still trigger fail-fast.
        // Never publish an attempt with no runnable target.
        if let Some(id) = target {
            let i = self
                .jobs
                .iter()
                .position(|j| j.id == id)
                .ok_or("unknown job")?;
            if self.schedule(&reused)?[i] != "queued" {
                return Err("job cannot run independently");
            }
        }
        Ok(reused)
    }

    // Use the same dependency outputs, call scope and matrix order at
    // step time that the scheduler uses when evaluating job outputs.
    pub(super) fn walk(
        &self,
        changes: &BTreeMap<usize, Change>,
        mut visit: impl FnMut(usize, &Group, &Context<'_>) -> Check<()>,
        mut record: impl FnMut(usize, &Fields),
    ) -> Check<Vec<&'static str>> {
        let mut progress = Progress {
            states: vec!["queued"; self.jobs.len()],
            outputs: vec![Fields::new(); self.jobs.len()],
            before: vec![BTreeSet::new(); self.jobs.len()],
        };
        let mut exports = progress.outputs.clone();
        for (&i, change) in changes {
            let state = progress
                .states
                .get_mut(i)
                .ok_or("invalid job observation")?;
            *state = match change {
                Change::Completed(outcome) => {
                    progress.outputs[i] = outcome.outputs.clone();
                    if outcome.failed && !self.jobs[i].continue_on_error {
                        "failure"
                    } else {
                        "success"
                    }
                }
                Change::Reused {
                    outputs: prior,
                    failed,
                    ..
                } => {
                    progress.outputs[i] = prior.clone();
                    if *failed { "failure" } else { "success" }
                }
                Change::Skipped => "skipped",
                _ => "cancelled",
            };
        }
        let mut known = BTreeMap::new();
        for group in &self.groups {
            self.call_inputs(&group.scope, &mut known, &progress)?;
            let needs = progress.needs(group)?;
            let first = group.legs.first().map(|leg| leg.start);
            if let Some(results) = first.and_then(|i| progress.before.get_mut(i)) {
                *results = needs.chain;
            }
            let scope = Context {
                inputs: known
                    .get(group.scope.as_str())
                    .ok_or("missing call inputs")?,
                github: &self.github,
                needs: &needs.names,
                settled: &needs.settled,
                runtime: None,
                step: None,
                matrix: None,
                strategy: None,
            };
            let enabled = scope.condition(group.condition.as_ref())?;
            let mut room = if enabled == Some(true) && needs.names.len() == needs.settled.len() {
                group.limit
            } else {
                0
            };
            let failed = group.fail_fast
                && group.legs.len() > 1
                && group
                    .legs
                    .iter()
                    .any(|r| progress.states[r.clone()].contains(&"failure"));
            for (index, range) in group.legs.iter().enumerate() {
                let leg = progress
                    .states
                    .get_mut(range.clone())
                    .ok_or("invalid matrix leg")?;
                if !group.call {
                    let job = &self.jobs[range.start];
                    let strategy = strategy(index, group.legs.len(), group.limit, group.fail_fast);
                    let context = Context {
                        matrix: Some(&job.matrix),
                        strategy: Some(&strategy),
                        ..scope
                    };
                    visit(range.start, group, &context)?;
                    record(range.start, &progress.outputs[range.start]);
                }
                // Keep raw job outputs visible to siblings until all jobs in
                // the called scope have been evaluated. Only exports escape.
                if group.call {
                    for i in range.clone() {
                        progress.outputs[i] = std::mem::take(&mut exports[i]);
                    }
                }
                for (name, key) in &group.exports {
                    if let Some(value) = progress.outputs[range.start].get(key) {
                        exports[range.start].insert(name.clone(), value.clone());
                    }
                }
                if !leg.iter().any(|s| matches!(*s, "queued" | "blocked")) {
                    continue;
                }
                if !failed && room > 0 {
                    room -= 1;
                    continue;
                }
                for state in leg {
                    if matches!(*state, "queued" | "blocked") {
                        *state = if failed {
                            "cancelled"
                        } else if enabled == Some(false) {
                            "skipped"
                        } else {
                            "blocked"
                        };
                    }
                }
            }
        }
        Ok(progress.states)
    }
}
