//! Observe default-branch changes before the Git publication fence is released.
use super::*;
use crate::cells::repository::git_publication;

const NEXT: &str = "actions/v1/next-head";

/// States that a publication keeps the workflow files of the default branch.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Continuity {
    pub epoch: u32,
    pub reference: String,
    /// The commits of that branch before and after the publication.
    pub before: String,
    pub after: String,
}

// The head that the registry gets once the decision with this first attempt
// completes.
#[derive(Deserialize, Serialize)]
struct Next {
    attempt: Uuid,
    previous: (String, String),
    commit: String,
}

/// Whether a publication needs to compare the workflow files of the default branch.
pub(in crate::cells::repository) fn tracked(ctx: &Transaction<'_>) -> Result<bool> {
    let registry = state(ctx)?.and_then(|s| s.registry);
    Ok(registry.is_some_and(|r| r.head.is_some()))
}

/// Apply an unchanged workflow directory in the same transaction as its push.
/// A new directory needs a direct publication to discover its workflow identities.
pub(in crate::cells::repository) fn append(
    ctx: &Transaction<'_>,
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
    continuity: Option<&Continuity>,
    needs_workflows: bool,
) -> Result<bool> {
    let Some(mut ledger) = state(ctx)? else {
        return Ok(!needs_workflows);
    };
    let Some(registry) = ledger.registry.as_mut() else {
        return Ok(!needs_workflows);
    };
    let Some((reference, commit)) = &mut registry.head else {
        return Ok(!needs_workflows);
    };
    let Some(kept) =
        continuity.filter(|kept| kept.epoch == registry.epoch && kept.reference == *reference)
    else {
        return Ok(false);
    };
    // Another member can advance the default branch in this group. Only the
    // member that moves it must build on the exact head we have now.
    let Some(edit) = edits.iter().find(|edit| edit.ref_name() == reference) else {
        return Ok(true);
    };
    if kept.before != *commit
        || edit.expected_old() != Some(commit.as_str())
        || edit.new_oid() != Some(kept.after.as_str())
    {
        return Ok(false);
    }
    commit.clone_from(&kept.after);
    ctx.put_document(STATE, &ledger)?;
    super::super::advance_revision(ctx)?;
    Ok(true)
}

/// Saves the next head if every publication of a decision keeps the files that
/// the registry knows. Its completion then needs no look at the new commit.
pub(in crate::cells::repository) fn decided(
    ctx: &Transaction<'_>,
    attempt: Uuid,
    members: &[Option<Continuity>],
) -> Result<()> {
    let registry = state(ctx)?.and_then(|s| s.registry);
    let Some((epoch, previous)) = registry.and_then(|r| Some((r.epoch, r.head?))) else {
        return Ok(());
    };
    let mut commit = previous.1.clone();
    for member in members {
        // The registry never saw the files of any other commit.
        let known = |kept: &&Continuity| {
            kept.epoch == epoch && kept.reference == previous.0 && kept.before == previous.1
        };
        let Some(kept) = member.as_ref().filter(known) else {
            return Ok(());
        };
        if kept.after != kept.before {
            commit.clone_from(&kept.after);
        }
    }
    let next = Next {
        attempt,
        previous,
        commit,
    };
    ctx.put_document(NEXT, &next)
}

/// Gives the registry the head that the decision announced.
pub(in crate::cells::repository) fn completed(ctx: &Transaction<'_>, attempt: Uuid) -> Result<()> {
    let Some(next) = ctx
        .document::<Next>(NEXT)?
        .filter(|next| next.attempt == attempt)
    else {
        return Ok(());
    };
    ctx.delete_document(NEXT)?;
    let Some(mut ledger) = state(ctx)? else {
        return Ok(());
    };
    // A manual run or a new owner can have observed the branch since.
    let registry = ledger.registry.as_mut();
    if let Some(registry) = registry.filter(|r| r.head.as_ref() == Some(&next.previous))
        && next.commit != next.previous.1
    {
        registry.head = Some((next.previous.0, next.commit));
        ctx.put_document(STATE, &ledger)?;
        super::super::advance_revision(ctx)?;
    }
    Ok(())
}

pub(crate) struct Tracking;

impl Read for Tracking {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6109;
    type Input = (Uuid, u32);
    type Output = Option<(String, String)>;

    fn execute(ctx: &mut Transaction<'_>, (attempt, epoch): Self::Input) -> Result<Self::Output> {
        let Some(registry) = state(ctx)?.and_then(|s| s.registry) else {
            return Ok(None);
        };
        // Callers observe only after provider publication. A group's first
        // attempt names it, and its fast path never stores a materialized bit.
        if git_publication::Get::execute(ctx, ())?.is_none_or(|p| p.attempt != attempt) {
            return Ok(None);
        }
        // An unmoved branch still needs new identities after a transfer.
        let head = registry.head.filter(|_| registry.epoch == epoch);
        let next = ctx.document::<Next>(NEXT)?;
        if next.is_some_and(|n| n.attempt == attempt && Some(&n.previous) == head.as_ref()) {
            return Ok(None);
        }
        Ok(Some(head.unwrap_or_default()))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Published {
    pub attempt: Uuid,
    pub epoch: u32,
    pub snapshot: Option<Snapshot>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Snapshot {
    pub generation: u64,
    pub head: (String, String),
    pub paths: BTreeSet<String>,
}

impl Mutation for Published {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6109;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        if Tracking::execute(ctx, (input.attempt, input.epoch))?.is_none() {
            return Ok(MutationResult::Success(()));
        }
        let mut ledger = state(ctx)?.ok_or(Error::NotInitialized)?;
        let registry = ledger.registry.as_mut().ok_or(Error::NotInitialized)?;
        if input.epoch >= registry.epoch {
            registry.published(input.epoch, input.snapshot);
            ctx.put_document(STATE, &ledger)?;
            super::super::advance_revision(ctx)?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}

/// Records the epoch of the current owner after a transfer or a restore.
///
/// The work of every former owner is fenced. It can no longer start a job,
/// renew a lease or report a result. Work that a deletion paused resumes.
pub(crate) struct Owned;

impl Mutation for Owned {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6125;
    type Input = u32;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, epoch: u32) -> Result<MutationResult<()>> {
        super::super::agents::ownership(ctx, epoch, true)?;
        if let Some(mut ledger) = state(ctx)?
            && let Some(registry) = ledger.registry.as_mut().filter(|r| r.epoch < epoch)
        {
            registry.published(epoch, None);
            ctx.put_document(STATE, &ledger)?;
            super::super::advance_revision(ctx)?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}

/// Records the epoch under which the catalog lists the repository as deleted.
///
/// Its runs are fenced like those of a former owner. Pending work that needs a
/// Git publication pauses until the repository has an owner again.
pub(crate) struct Deleted;

impl Mutation for Deleted {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6126;
    type Input = u32;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, epoch: u32) -> Result<MutationResult<()>> {
        super::super::agents::ownership(ctx, epoch, false)?;
        // A restore keeps this epoch, so a late report cannot pause it again.
        if let Some(mut ledger) = state(ctx)?.filter(|ledger| ledger.epoch() < epoch) {
            ledger.deleted = epoch;
            // Its epoch pauses and resumes the work. A branch can lose a tip
            // before the first event creates one.
            ledger.registry.get_or_insert_default();
            ctx.put_document(STATE, &ledger)?;
            // No later owner continues this refresh.
            refresh::discard(ctx)?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}

impl Registry {
    pub(super) fn published(&mut self, epoch: u32, snapshot: Option<Snapshot>) {
        if epoch != self.epoch {
            self.workflows.clear();
            self.epoch = epoch;
        }
        // An incomplete observation breaks continuity. A future capture
        // must allocate fresh identities, never reuse an unproven gate.
        let Some(snapshot) = snapshot.filter(|s| s.paths.len() <= crate::actions::MAX_FILES) else {
            self.workflows.clear();
            self.head = None;
            return;
        };
        if snapshot.generation < self.generation {
            return;
        }
        self.workflows
            .retain(|path, _| snapshot.paths.contains(path));
        for path in snapshot.paths {
            self.workflows.entry(path).or_insert_with(Uuid::now_v7);
        }
        self.generation = snapshot.generation;
        self.head = Some(snapshot.head);
    }
}

#[test]
fn deletion_recreation_and_unknown_publications_break_continuity() {
    let paths = BTreeSet::from(["build.yml".to_owned(), "keep.yml".to_owned()]);
    let mut r = Registry::reconcile(None, 1, 1, paths.clone()).unwrap();
    let old = r.workflows.clone();
    let snapshot = |generation, paths| {
        Some(Snapshot {
            generation,
            head: ("refs/heads/main".into(), "a".repeat(40)),
            paths,
        })
    };
    r.published(1, snapshot(2, ["keep.yml".into()].into()));
    r.published(1, snapshot(3, paths.clone()));
    assert_ne!(r.workflows["build.yml"], old["build.yml"]);
    assert_eq!(r.workflows["keep.yml"], old["keep.yml"]);
    r.published(1, None);
    let new = Registry::reconcile(Some(r), 1, 3, paths).unwrap();
    assert_ne!(new.workflows["keep.yml"], old["keep.yml"]);
}
