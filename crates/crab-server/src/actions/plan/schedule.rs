//! Evaluate dependency groups in topological order, children before callers.
use super::{
    Check, Fields, Observation, Plan, Value,
    condition::{self, Context},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Change {
    Replaced(uuid::Uuid),
    Expired,
    Completed(Observation),
    Reused {
        attempt: u32,
        outputs: Fields,
        #[serde(default)]
        failed: bool,
    },
    Skipped,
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
    pub outputs: Fields,
    pub exports: BTreeMap<String, String>,
}

impl Plan {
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
                "cancelled" => Change::Expired,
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
        mut visit: impl FnMut(usize, &str, &Context<'_>) -> Check<()>,
        mut record: impl FnMut(usize, &Fields),
    ) -> Check<Vec<&'static str>> {
        let mut states = vec!["queued"; self.jobs.len()];
        let mut outputs = vec![Fields::new(); self.jobs.len()];
        let mut exports = outputs.clone();
        for (&i, change) in changes {
            let state = states.get_mut(i).ok_or("invalid job observation")?;
            *state = match change {
                Change::Completed(result) if !result.failed || self.jobs[i].continue_on_error => {
                    "success"
                }
                Change::Completed(_) => "failure",
                Change::Reused {
                    outputs: prior,
                    failed,
                    ..
                } => {
                    outputs[i] = prior.clone();
                    if *failed { "failure" } else { "success" }
                }
                Change::Skipped => "skipped",
                _ => "cancelled",
            };
        }
        for group in &self.groups {
            let mut needs = Vec::new();
            let mut settled = Vec::new();
            for (name, range) in &group.needs {
                needs.push(name.as_str());
                let jobs = states
                    .get(range.clone())
                    .ok_or("invalid prerequisite range")?;
                if !jobs.iter().any(|s| matches!(*s, "blocked" | "queued")) {
                    let status = ["failure", "cancelled", "success", "skipped"]
                        .into_iter()
                        .find(|s| jobs.contains(s))
                        .ok_or("missing prerequisite result")?;
                    let mut values = Fields::new();
                    for i in range.clone() {
                        values.extend(outputs[i].clone());
                    }
                    settled.push((name.as_str(), status, values));
                }
            }
            let scope = Context {
                inputs: self
                    .contexts
                    .get(&group.scope)
                    .ok_or("missing call inputs")?,
                github: &self.github,
                needs: &needs,
                settled: &settled,
                runtime: None,
                step: None,
                matrix: None,
                strategy: None,
            };
            let enabled = scope.condition(group.condition.as_ref())?;
            let mut room = if enabled == Some(true) && needs.len() == settled.len() {
                group.limit
            } else {
                0
            };
            let failed = group.fail_fast
                && group.legs.len() > 1
                && group
                    .legs
                    .iter()
                    .any(|r| states[r.clone()].contains(&"failure"));
            for (index, range) in group.legs.iter().enumerate() {
                let leg = states.get_mut(range.clone()).ok_or("invalid matrix leg")?;
                if !group.call {
                    let job = &self.jobs[range.start];
                    let strategy = Fields::from_iter([
                        ("job-index".into(), Value::from(index)),
                        ("job-total".into(), Value::from(group.legs.len())),
                        ("max-parallel".into(), Value::from(group.limit)),
                        ("fail-fast".into(), Value::from(group.fail_fast)),
                    ]);
                    let context = Context {
                        matrix: Some(&job.matrix),
                        strategy: Some(&strategy),
                        ..scope
                    };
                    visit(range.start, &group.name, &context)?;
                    if !group.outputs.is_empty()
                        && let Some(Change::Completed(runtime)) = changes.get(&range.start)
                    {
                        let ids = BTreeSet::new();
                        let context = Context {
                            runtime: Some(runtime),
                            step: Some(&ids),
                            ..context
                        };
                        let mut size = 0;
                        for (name, template) in &group.outputs {
                            let value =
                                context.template(template)?.ok_or("unresolved job output")?;
                            let text = condition::text(&value)?;
                            size += name.len() + text.len();
                            if size > 4096 {
                                return Err("job outputs exceed 4 KiB");
                            }
                            outputs[range.start]
                                .insert(name.to_ascii_lowercase(), Value::from(text));
                        }
                    }
                    record(range.start, &outputs[range.start]);
                }
                // Keep raw job outputs visible to siblings until all jobs in
                // the called scope have been evaluated. Only exports escape.
                if group.call {
                    for i in range.clone() {
                        outputs[i] = std::mem::take(&mut exports[i]);
                    }
                }
                for (name, key) in &group.exports {
                    if let Some(value) = outputs[range.start].get(key) {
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
        Ok(states)
    }
}
