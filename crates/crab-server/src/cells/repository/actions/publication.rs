//! Observe default-branch changes before the Git publication fence is released.
use super::*;
use crate::cells::repository::git_publication;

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
