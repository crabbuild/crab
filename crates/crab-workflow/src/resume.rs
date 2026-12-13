//! Crash-recovery decision logic.
//!
//! Given a journal row plus the current on-disk state, `decide` maps
//! to a [`ResumeAction`] telling the executor how to continue. The
//! decision table mirrors design §"Crash recovery algorithm" —
//! filesystem-drift detection biases conservative: when the journal
//! says a state is reached but the filesystem disagrees, we restart
//! rather than risk silent corruption.
//!
//! Multi-stage resume ([`walk_dag`]) lifts the per-row decision into
//! a DAG-wide plan: for each stage in topological order, either skip
//! (cached success), execute from scratch (no durable row, or a
//! dependency changed), or resume from the last safe state. A
//! cascading restart rule forces downstream stages to execute when
//! an upstream stage's outputs are about to change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use uuid::Uuid;

use crate::{Graph, StageState};

use crate::journal::Journal;
use crate::materialize::SIDECAR_PREFIX;
use crate::stage::StageName;
use crate::{Result, WorkflowError as CrabError};

/// What to do with a stage row recovered from the journal after a
/// crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeAction {
    /// The row records no durable work — drop it and start fresh.
    Discard,
    /// Clean partial sidecars and restart from `Resolved`.
    RestartFromResolved,
    /// Skip execution; hash the existing outs.
    ResumeFromProduced,
    /// Skip execute + hash; verify xorbs and publish the entry.
    ResumeFromStaged,
    /// Entry is already written; publish the ref and update the lockfile.
    ResumeFromEntryWritten,
    /// Ref is already published; just update the lockfile.
    ResumeFromRefPublished,
    /// Already terminal — skip the stage unless `--force` re-runs it.
    AlreadyTerminal,
}

/// Filesystem snapshot feeding the resume decision.
///
/// Kept small: the resume path runs per stage_runs row and too many
/// stat() calls balloon cost. `outs_match_journal` is the hashed
/// truth; callers compute it once from the journal payload plus the
/// on-disk files.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsState {
    /// True iff every declared output exists on disk with the hash
    /// the journal recorded.
    pub outs_match_journal: bool,
    /// True iff the stage's recorded child pid is still alive.
    pub child_pid_alive: bool,
    /// True iff the staged xorbs the journal references are still
    /// present in the local cache. Only meaningful at `Staged` or
    /// beyond.
    pub staged_xorbs_present: bool,
}

/// CLI overrides that bias the resume decision.
#[derive(Debug, Clone, Copy, Default)]
pub struct CliFlags {
    /// `--resume-trust-outputs`: trust on-disk files at `Running`
    /// crash even without a journal-recorded hash.
    pub resume_trust_outputs: bool,
    /// `--force`: re-run even terminal-success stages.
    pub force: bool,
}

/// Decide how to recover the given stage state with the observed
/// filesystem and CLI flags.
pub fn decide(state: StageState, fs: FsState, cli: CliFlags) -> ResumeAction {
    match state {
        // Resolving is pre-durable — no work to recover.
        StageState::Resolving => ResumeAction::Discard,

        // Resolved/CacheChecked durably recorded the input hash but
        // no output work has happened yet.
        StageState::Resolved | StageState::CacheChecked => ResumeAction::RestartFromResolved,

        // Running — inspect the child. Dead pid → crash mid-exec;
        // trust on-disk outs only when the user opts in.
        StageState::Running => {
            if fs.child_pid_alive {
                // Not strictly restart; the supervisor can re-attach.
                // Conservatively report RestartFromResolved here and
                // let the orchestrator treat an alive pid specially.
                ResumeAction::RestartFromResolved
            } else if cli.resume_trust_outputs && fs.outs_match_journal {
                ResumeAction::ResumeFromProduced
            } else {
                ResumeAction::RestartFromResolved
            }
        }

        // Produced / Hashed — outs should exist and match the
        // recorded hashes. Any drift is treated as corruption and we
        // restart.
        StageState::Produced | StageState::Hashed => {
            if fs.outs_match_journal {
                if matches!(state, StageState::Produced) {
                    ResumeAction::ResumeFromProduced
                } else {
                    ResumeAction::ResumeFromStaged
                }
            } else {
                ResumeAction::RestartFromResolved
            }
        }

        // Staged — staging segments must still be present.
        StageState::Staged => {
            if fs.staged_xorbs_present {
                ResumeAction::ResumeFromEntryWritten
            } else {
                ResumeAction::RestartFromResolved
            }
        }

        // EntryWritten is the commit point; after it we never restart.
        StageState::EntryWritten => ResumeAction::ResumeFromRefPublished,
        StageState::RefPublished => ResumeAction::ResumeFromRefPublished,
        // The lockfile transition precedes the final commit. A crash here
        // can still have pending cache-hit materialization, so restart through
        // the normal cache probe instead of treating the row as terminal.
        StageState::LockfileUpdated => ResumeAction::RestartFromResolved,

        // Terminal states.
        StageState::Committed | StageState::Failed | StageState::Aborted => {
            if cli.force {
                ResumeAction::RestartFromResolved
            } else {
                ResumeAction::AlreadyTerminal
            }
        }
    }
}

/// Per-stage action emitted by [`walk_dag`] for a whole DAG.
///
/// Distinct from [`ResumeAction`]: the single-stage decision only
/// sees one journal row and can't see that an upstream stage is
/// about to re-execute, which forces this one to re-execute too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageAction {
    /// Run the stage from its beginning — either because no
    /// durable journal row exists, because a dependency is about
    /// to change, or because a previous attempt terminated in
    /// `Failed` / `Aborted`.
    Execute,
    /// Skip the stage. `cached` is true when the skip is backed
    /// by a terminal `Committed` row (the cache hit path); false
    /// is reserved for future variants such as `persist: true`
    /// pass-throughs.
    Skip { cached: bool },
    /// Resume mid-lifecycle from the last safe state recorded in
    /// the journal, using the inner [`ResumeAction`] for the
    /// per-state dispatch.
    Resume(ResumeAction),
}

/// DAG-wide resume plan, ordered in toposort so callers can drive
/// it linearly.
#[derive(Debug, Clone)]
pub struct DagResumeReport {
    /// Per-stage action. Keys match the DAG's stage set exactly.
    pub actions: BTreeMap<StageName, StageAction>,
    /// Toposorted stage order, carried alongside `actions` so
    /// callers don't re-toposort. BTreeMap iteration would give
    /// lexicographic order, which is wrong for scheduling.
    pub order: Vec<StageName>,
}

impl DagResumeReport {
    /// Borrow the action for `stage`, if any.
    pub fn action_for(&self, stage: &StageName) -> Option<StageAction> {
        self.actions.get(stage).copied()
    }
}

/// Plan recovery across an entire workflow DAG.
///
/// Walks `graph` in topological order. For each stage:
///
/// - No journal row → [`StageAction::Execute`].
/// - Row in terminal `Committed` → [`StageAction::Skip`] (cache hit).
/// - Row in terminal `Failed` / `Aborted` → [`StageAction::Execute`]
///   (retry from scratch), unless `cli.force` is set in which case
///   it still re-executes (force is an explicit "rerun even on
///   success" and does not narrow the failure path).
/// - Non-terminal row → call [`decide`] with the filesystem state
///   returned by `fs_state_getter` and wrap in
///   [`StageAction::Resume`]. If `decide` returns `AlreadyTerminal`
///   — which happens for force-on-committed — treat it as
///   `Execute`.
///
/// Then apply the cascading-restart rule: any consumer of a stage
/// whose action is `Execute` or `Resume(RestartFromResolved)` has
/// its own plan downgraded to `Execute`, because the upstream
/// stage is about to produce new outputs (or the same outputs
/// from fresh computation) that invalidate anything cached
/// downstream. Cascade propagates transitively — a descendant of
/// a cascading ancestor cascades in turn.
pub fn walk_dag(
    graph: &Graph,
    journal: &Journal,
    run_id: Uuid,
    cli: CliFlags,
    fs_state_getter: &dyn Fn(&StageName) -> FsState,
) -> Result<DagResumeReport> {
    let order = graph.toposort();

    // First pass: per-stage decision from its own journal row +
    // filesystem snapshot, ignoring upstream effects.
    let mut actions: BTreeMap<StageName, StageAction> = BTreeMap::new();
    for stage in &order {
        let row = journal.latest_stage_row(run_id, stage.as_str())?;
        let action = match row {
            None => StageAction::Execute,
            Some(r) if r.state == StageState::Committed => {
                if cli.force {
                    StageAction::Execute
                } else {
                    StageAction::Skip { cached: true }
                }
            }
            Some(r) if matches!(r.state, StageState::Failed | StageState::Aborted) => {
                // `force` and default both retry from scratch on a
                // failed attempt — the knob is for overriding
                // success, not for altering the failure path.
                StageAction::Execute
            }
            Some(r) => {
                let fs = fs_state_getter(stage);
                match decide(r.state, fs, cli) {
                    // `AlreadyTerminal` on a non-terminal state
                    // means `decide` got an inconsistent view;
                    // `Discard` means "no durable work". Either
                    // way the safest response is to re-run from
                    // the top rather than surface the raw variant
                    // to a DAG scheduler.
                    ResumeAction::AlreadyTerminal | ResumeAction::Discard => StageAction::Execute,
                    other => StageAction::Resume(other),
                }
            }
        };
        actions.insert(stage.clone(), action);
    }

    // Second pass: cascade. A stage that will `Execute` or
    // `Resume(RestartFromResolved)` will (re)produce its outs;
    // anything downstream that cached against the old outs must
    // also re-execute. Walk in topo order: when we upgrade a
    // stage to Execute, its downstream decisions (still ahead in
    // the order) see the upgrade and propagate further.
    let cascade_stages: BTreeSet<StageName> = order
        .iter()
        .filter(|s| {
            matches!(
                actions.get(*s),
                Some(StageAction::Execute | StageAction::Resume(ResumeAction::RestartFromResolved))
            )
        })
        .cloned()
        .collect();

    if !cascade_stages.is_empty() {
        // Transitively close over consumers. BFS from each
        // cascade source would revisit nodes; toposort-ordered
        // scan guarantees we see each node's ancestors first so
        // one linear sweep is sufficient.
        let mut forced: BTreeSet<StageName> = cascade_stages;
        for stage in &order {
            // If any producer of `stage` is forced, so is `stage`.
            let has_forced_producer = graph
                .producers_of(stage)
                .into_iter()
                .any(|p| forced.contains(&p));
            if has_forced_producer {
                forced.insert(stage.clone());
                actions.insert(stage.clone(), StageAction::Execute);
            }
        }
    }

    Ok(DagResumeReport { actions, order })
}

/// Remove abandoned materialization sidecars beneath `workdir`.
///
/// Recognizes only names ending in [`SIDECAR_PREFIX`] followed by a UUID.
/// Callers must exclude active runs or hold scheduler ownership before passing
/// an empty `active_run_ids`. Unrecognized names are retained.
/// Returns the number of sidecars removed, or an I/O error if traversal or removal fails.
pub fn sweep_orphan_sidecars(workdir: &Path, active_run_ids: &[Uuid]) -> Result<usize> {
    let mut removed = 0_usize;
    sweep_inner(workdir, active_run_ids, &mut removed)?;
    Ok(removed)
}

fn sweep_inner(dir: &Path, active: &[Uuid], removed: &mut usize) -> Result<()> {
    let iter = match std::fs::read_dir(dir) {
        Ok(i) => i,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(CrabError::Io(e)),
    };

    for entry in iter {
        let entry = entry.map_err(CrabError::Io)?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(CrabError::Io)?;

        if let Some(run_id) = sidecar_run_id(&path) {
            if active.contains(&run_id) {
                continue;
            }
            if file_type.is_dir() {
                std::fs::remove_dir_all(&path).map_err(CrabError::Io)?;
            } else {
                std::fs::remove_file(&path).map_err(CrabError::Io)?;
            }
            *removed += 1;
        } else if file_type.is_dir() {
            sweep_inner(&path, active, removed)?;
        }
    }
    Ok(())
}

fn sidecar_run_id(path: &Path) -> Option<Uuid> {
    let name = path.file_name()?.to_str()?;
    let (_, suffix) = name.rsplit_once(SIDECAR_PREFIX)?;
    Uuid::parse_str(suffix).ok()
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;
