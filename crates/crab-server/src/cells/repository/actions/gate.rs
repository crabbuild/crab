//! Select native evidence inside the same Repository snapshot as other checks.
//! A check label or a public status never identifies an eligible workflow.
use super::*;
use crate::cells::repository::{PullState, checks::required, pulls::storage::load_pull};
use crab_read::capsule_protocol::CapsuleRefView;

#[derive(Serialize, Deserialize)]
pub(crate) struct Available {
    pub id: Uuid,
    pub path: String,
    pub reference: String,
    pub merge_group: bool,
}

impl Read for Available {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6115;
    type Input = (u32, String, String);
    type Output = Vec<Self>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (epoch, reference, commit): Self::Input,
    ) -> Result<Self::Output> {
        let Some(policy) =
            pull::policy(ctx)?.filter(|p| p.epoch == epoch && p.reference == reference)
        else {
            return Ok(Vec::new());
        };
        let Some(registry) = state(ctx)?.and_then(|s| s.registry).filter(|r| {
            r.epoch == epoch
                && r.head
                    .as_ref()
                    .is_some_and(|(name, oid)| *name == reference && *oid == commit)
        }) else {
            return Ok(Vec::new());
        };
        let approved = policy.select(ctx.now_ms(), |w| w.include_updates);
        let workflows = policy.workflows.into_iter();
        Ok(workflows
            .filter(|workflow| approved.contains_key(&workflow.path))
            .filter_map(|workflow| {
                Some(Self {
                    id: *registry.workflows.get(&workflow.path)?,
                    path: workflow.path,
                    reference: policy.reference.clone(),
                    merge_group: workflow.merge_group,
                })
            })
            .collect())
    }
}

pub(super) const REVISION: &str = "actions/v1/required-revision";

pub(super) fn revision(ctx: &Transaction<'_>) -> Result<Option<Uuid>> {
    ctx.document(REVISION)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Parents {
    base: String,
    head: String,
}

impl Parents {
    pub(crate) fn capture(live: &CapsuleRefView, base: &str, head: &str) -> Option<Self> {
        // An old result cannot regain authority after moving a ref away
        // and back, even if the executor was offline for both publications.
        let transactions = live.visible_ref_transactions();
        Some(Self {
            base: transactions.get(base)?.clone(),
            head: transactions.get(head)?.clone(),
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Comparison {
    pub epoch: u32,
    pub version: u64,
    pub base: String,
    pub parents: Parents,
    pub queue: Option<queue::Publication>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Evidence {
    Blocked(String),
    Needed(Box<queue::Request>),
    Current {
        run: Uuid,
        merge: String,
        check: required::Run,
    },
}

/// Finds the evidence for one required workflow.
pub(in crate::cells::repository) fn select(
    ctx: &mut Transaction<'_>,
    input: &required::Input,
    workflow: Uuid,
    candidate: bool,
) -> Result<Evidence> {
    let blocked = |reason: &str| Ok(Evidence::Blocked(reason.to_owned()));
    let Some(comparison) = &input.comparison else {
        return blocked(
            "A current same-repository comparison against the default branch is required.",
        );
    };
    let Some(policy) = pull::policy(ctx)?.filter(|p| p.epoch == comparison.epoch) else {
        return blocked("No active signed pull request approval with updates.");
    };
    let Some(registry) = state(ctx)?.and_then(|s| s.registry).filter(|r| {
        r.epoch == comparison.epoch
            && r.head
                .as_ref()
                .is_some_and(|(name, oid)| name == &policy.reference && oid == &comparison.base)
    }) else {
        return blocked("Waiting for the current target workflow definitions.");
    };
    let mut workflows = registry.workflows.into_iter();
    let Some((path, _)) = workflows.find(|(_, id)| *id == workflow) else {
        return blocked("The required workflow identity is unavailable on the approved branch.");
    };
    let updates = policy.select(ctx.now_ms(), |w| w.include_updates);
    let Some(enrollment) = updates.get(&path) else {
        return blocked("No active signed approval covers updates of this workflow.");
    };
    let (event, target) = if candidate {
        let Some(publication) = comparison
            .queue
            .as_ref()
            .filter(|p| Some(&p.commit) == input.candidate.as_ref())
        else {
            return blocked("A published queue candidate is required.");
        };
        let queued = policy.select(ctx.now_ms(), |w| w.merge_group);
        if !queued.contains_key(&path) {
            return blocked("The signed approval does not include a merge group plan.");
        }
        match queue::select(
            ctx,
            input.pull,
            comparison.version,
            workflow,
            &input.head,
            publication,
        )? {
            queue::Selection::Current(event, target) => (event, Some(target)),
            queue::Selection::Needed(request) => return Ok(Evidence::Needed(Box::new(request))),
            queue::Selection::Unavailable => {
                return blocked("Waiting for the current queue attempt.");
            }
        }
    } else {
        let Some((event, _)) = ctx.document::<(Uuid, Option<Uuid>)>(&pull::latest(input.pull))?
        else {
            return blocked("No workflow has been scheduled for this comparison.");
        };
        (event, None)
    };
    let Some(saved) = ctx.document::<Saved>(&automatic_receipt(event, workflow))? else {
        if let Some(reason) = skips::explain(ctx, input.pull, event, &path)? {
            return Ok(Evidence::Blocked(reason));
        }
        if ctx.document::<pull::Pending>(&pull::key(event))?.is_some() {
            return blocked("Preparing the pull request test merge.");
        }
        return blocked(
            "No eligible test merge. Review conflicts, workflow definitions and event filters.",
        );
    };
    let run = saved.run;
    let Some(origin) = &run.pull else {
        return blocked("Missing pull request provenance.");
    };
    let current = load_pull(ctx, input.pull)?.is_some_and(|p| {
        p.version == comparison.version
            && p.state == PullState::Open
            && p.head_repository.is_none()
            && p.head_ref == origin.head_ref
            && p.base_ref == origin.base_ref
    });
    if !current
        || origin.group() != target.as_ref()
        || target
            .as_ref()
            .is_some_and(|g| g.publication.commit != run.commit)
        || origin.number != input.pull
        || origin.base_oid != comparison.base
        || origin.head_oid != input.head
        || origin.parents.as_ref() != Some(&comparison.parents)
        || origin.policy_revision != revision(ctx)?
        || run.event != event
        || run.owner_epoch != comparison.epoch
        || saved.binding.submission != event
        || saved.binding.fingerprint != *enrollment
    {
        return blocked("Waiting for a run on the current comparison and workflow policy.");
    }
    let Some(entry) = Lookup::execute(ctx, run.key.run)?.filter(|e| e.run == run) else {
        return blocked("The captured workflow receipt is unavailable.");
    };
    let Some(number) = entry.check else {
        return blocked("The commit check limit prevented execution.");
    };
    // The signed plan covers the exact workflow and local call bytes,
    // resolved catalog and executor. Recheck its expiry at publication.
    if !ctx
        .executor
        .is_some_and(|host| host.authorizes(&run, ctx.now_ms()))
    {
        return blocked("The workflow approval expired or changed.");
    }
    let Some(check) = native::owned(ctx, &run, number)? else {
        return blocked("A newer workflow attempt owns the check.");
    };
    if check.conclusion == Some(native::SUCCESS)
        && (entry.status != "success"
            || entry.stop.is_some()
            || entry.pending
            || !entry.executing.is_empty())
    {
        return blocked("Waiting for confirmed workflow success and executor retirement.");
    }
    Ok(Evidence::Current {
        run: run.key.run,
        merge: run.commit,
        check: required::Run::from_record(check, true),
    })
}
