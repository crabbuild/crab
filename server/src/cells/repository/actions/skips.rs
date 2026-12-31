//! Say why an approved event started no run. A refused event leaves no other
//! record that could explain a missing check.
use super::*;
use crate::actions::{
    Planned, RevisionInfo,
    plan::{Diagnostic, Plan},
};
use std::borrow::Cow;

const PUSHES: &str = "actions/v1/skips/push/";
const PULLS: &str = "actions/v1/skips/pull/";
const SCHEDULES: &str = "actions/v1/skips/schedule/";
const MAX_SKIPS: usize = 50;

fn schedule_key(path: &str) -> String {
    format!("{SCHEDULES}{}", blake3::hash(path.as_bytes()))
}

pub(super) fn retract_schedule(ctx: &Transaction<'_>, path: &str) -> Result<()> {
    ctx.delete_document(&schedule_key(path))?;
    Ok(())
}

fn pull_key(number: u64) -> String {
    format!("{PULLS}{number:016x}")
}

fn push_key(event: Uuid) -> String {
    format!("{PUSHES}{event}")
}

/// Drops the reasons of a push that is planned again.
pub(super) fn retract(ctx: &Transaction<'_>, event: Uuid) -> Result<()> {
    ctx.delete_document(&push_key(event))?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) enum Reason {
    Archived,
    QueueFull,
    Missing,
    Filtered,
    Comparison,
    MergeLimit,
    Conflict,
    Definition,
    Executor,
    Unapproved,
    Unsupported(Diagnostic),
}

impl Reason {
    /// Whether another approval can let the workflow run.
    pub(super) fn unapproved(&self) -> bool {
        match self {
            Self::Unapproved => true,
            // An approval can also open a private repository to a job.
            Self::Unsupported(issue) => issue.reason == "unavailable action repository",
            _ => false,
        }
    }
}

impl From<Diagnostic> for Reason {
    fn from(mut issue: Diagnostic) -> Self {
        // The path can repeat an arbitrary `uses` value. A document has a
        // byte limit, and a failed write would retry this event forever.
        issue.path = issue.path.chars().take(255).collect();
        Self::Unsupported(issue)
    }
}

/// A plan, or the reason to run nothing. An event that a newer one replaced
/// has no reason, because the newer event reports its own result.
pub(crate) type Planning = std::result::Result<Box<Planned>, Option<Reason>>;

/// What became of each workflow of an event, by path.
pub(crate) type Plans = BTreeMap<String, Planning>;

/// Accepts a preview that the executor can run. Admission checks only its
/// signature, so it cannot tell a missing approval from an unrunnable job.
pub(crate) fn planned(
    preview: std::result::Result<Plan, Diagnostic>,
    revision: RevisionInfo,
    full_name: String,
) -> Planning {
    let plan = preview.map_err(|issue| Some(issue.into()))?;
    if plan.jobs.is_empty() {
        return Err(Some(Reason::Filtered));
    }
    if !plan.supports_executor() {
        return Err(Some(Reason::Executor));
    }
    Ok(Box::new(Planned {
        revision: Some(revision.with_jobs(&plan)),
        plan,
        full_name,
    }))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Skip {
    pub event: Uuid,
    pub epoch: u32,
    pub trigger: Cow<'static, str>,
    pub reference: String,
    pub commit: String,
    pub pull: Option<u64>,
    pub at: i64,
    /// Why each of these workflows has no run, by path.
    pub reasons: BTreeMap<String, Reason>,
}

impl Skip {
    pub(super) fn record(&self, ctx: &Transaction<'_>) -> Result<()> {
        if self.reasons.is_empty() {
            return Ok(());
        }
        // One base update can refuse every open pull request. Keep only the
        // latest reason for each, and never let them displace a push.
        let (prefix, key) = match self.pull {
            Some(number) => (PULLS, pull_key(number)),
            None if self.trigger == "schedule" => {
                let path = self.reasons.keys().next().ok_or(Error::RequestConflict)?;
                (SCHEDULES, schedule_key(path))
            }
            None => (PUSHES, push_key(self.event)),
        };
        let kept = ctx.documents::<Self>(prefix, None, MAX_SKIPS)?;
        if kept.len() == MAX_SKIPS
            && kept.iter().all(|(name, _)| *name != key)
            && let Some((oldest, _)) = kept.iter().min_by_key(|(_, skip)| skip.at)
        {
            ctx.delete_document(oldest)?;
        }
        ctx.put_document(&key, self)
    }

    pub(crate) fn view(&self) -> impl Iterator<Item = serde_json::Value> {
        self.reasons.iter().map(|(path, reason)| {
            let (code, text, remediation) = reason.describe();
            // A called workflow can hold the unsupported line instead of the caller.
            let source = match reason {
                Reason::Unsupported(issue) => {
                    Some(serde_json::json!({"path":issue.path,"line":issue.line}))
                }
                _ => None,
            };
            serde_json::json!({
                "id":self.event, "trigger":self.trigger, "path":path,
                "reference":self.reference, "commit":self.commit, "pull":self.pull,
                "skipped_ms":self.at, "code":code, "reason":text,
                "remediation":remediation, "source":source
            })
        })
    }
}

impl Reason {
    // The code is an API contract. The text can change between releases.
    fn describe(&self) -> (&'static str, &str, &str) {
        match self {
            Reason::Archived => (
                "archived",
                "the repository is archived",
                "Unarchive the repository, then update the branch or pull request again.",
            ),
            Reason::QueueFull => (
                "queue_full",
                "the repository queue is full",
                "Wait for queued runs or cancel some, then update the branch or pull request again.",
            ),
            Reason::Missing => (
                "missing",
                "the selected revision has no workflow at the approved path",
                "Restore the file or ask the administrator to approve another workflow.",
            ),
            Reason::Filtered => (
                "filtered",
                "the workflow does not select this event",
                "Check the event names, activity types, branches and paths under on.",
            ),
            Reason::Comparison => (
                "comparison",
                "the changed paths could not be compared within the limits",
                "Change fewer files at once or remove the path filters.",
            ),
            Reason::MergeLimit => (
                "merge_limit",
                "the test merge exceeds the read limits",
                "Update the head branch from its base, or split the pull request.",
            ),
            Reason::Conflict => (
                "conflict",
                "the pull request conflicts with its base branch",
                "Resolve the conflict and push the head branch.",
            ),
            Reason::Definition => (
                "definition",
                "the pull request changes the workflow, or a workflow or local action it uses",
                "Merge the workflow change first. Pull requests run the base branch definition.",
            ),
            Reason::Executor => (
                "executor",
                "a job has steps that the executor cannot run",
                "Use at most 48 steps per job, with those of composite actions. Put actions/checkout first and allow contents: read.",
            ),
            Reason::Unapproved => (
                "unapproved",
                "no current signed approval covers this plan",
                "Ask the administrator to review and sign the plan again.",
            ),
            Reason::Unsupported(issue) => (
                "unsupported",
                issue.reason.as_ref(),
                issue.remediation.as_ref(),
            ),
        }
    }
}

/// Explains why the latest event of a pull request has no run of a workflow.
pub(super) fn explain(
    ctx: &Transaction<'_>,
    number: u64,
    event: Uuid,
    path: &str,
) -> Result<Option<String>> {
    let skip = ctx.document::<Skip>(&pull_key(number))?;
    Ok(skip.filter(|skip| skip.event == event).and_then(|skip| {
        let (_, reason, remediation) = skip.reasons.get(path)?.describe();
        Some(format!("No workflow run: {reason}. {remediation}"))
    }))
}

/// Lists the retained entries of one ownership epoch, newest first.
pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6123;
    type Input = u32;
    type Output = Vec<Skip>;

    fn execute(ctx: &mut Transaction<'_>, epoch: u32) -> Result<Self::Output> {
        let mut skips = ctx.documents::<Skip>(PUSHES, None, MAX_SKIPS)?;
        skips.extend(ctx.documents(PULLS, None, MAX_SKIPS)?);
        skips.extend(ctx.documents(SCHEDULES, None, MAX_SKIPS)?);
        let mut skips: Vec<_> = skips.into_iter().map(|(_, skip)| skip).collect();
        skips.retain(|skip| skip.epoch == epoch);
        skips.sort_by_key(|skip| std::cmp::Reverse(skip.at));
        Ok(skips)
    }
}

#[cfg(test)]
#[path = "skips_tests.rs"]
mod tests;

#[cfg(test)]
pub(in crate::cells::repository) use tests::Exercise;
