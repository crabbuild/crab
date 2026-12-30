use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction};
use crate::{
    auth::Identity,
    cells::{Error, Result},
};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const LEASE_MS: i64 = 3 * 60 * 1000;
const HISTORY_LIMIT: usize = 20;
const COMPACT_DELAY_MS: i64 = 10 * 60 * 1000;
// Leave room in the 128 KiB Cell document for the active job and history.
const QUEUE_BYTES: usize = 48 * 1024;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct Scope {
    pub ownership: u32,
    pub placement: u64,
}

impl Scope {
    fn key(self) -> String {
        format!("iceberg-maintenance/{}/{}", self.ownership, self.placement)
    }

    fn state(self, cx: &Transaction<'_>) -> Result<State> {
        let mut state: State = cx.document(&self.key())?.unwrap_or_default();
        if let Some(run) = &mut state.run {
            run.observe_owner(cx.owner_epoch()?);
        }
        Ok(state)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergRetention {
    pub min_snapshots: u32,
    pub max_snapshot_age_hours: u32,
}

impl IcebergRetention {
    pub(crate) fn valid(self) -> bool {
        (1..=10_000).contains(&self.min_snapshots)
            && (1..=87_600).contains(&self.max_snapshot_age_hours)
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
struct Settings {
    actor: Identity,
    retention: Option<IcebergRetention>,
    #[serde(default)]
    compact: bool,
    reference: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Run {
    pub id: Uuid,
    pub lease: Uuid,
    #[serde(default)]
    epoch: Option<u64>,
    #[serde(default)]
    claimed_ms: i64,
    pub started_ms: i64,
    #[serde(default)]
    pub compact_turn: u32,
    #[serde(default)]
    pub target: Option<Target>,
    pub until_ms: i64,
    pub reference: String,
    pub actor: Identity,
    pub retention: Option<IcebergRetention>,
    #[serde(default)]
    pub compact: bool,
}

impl Run {
    fn observe_owner(&mut self, epoch: u64) {
        if self.epoch.is_some_and(|prior| prior < epoch) {
            // Give foreground writers one append turn before rebuilding a
            // compaction. Only a proven ownership change can shorten the lease.
            self.until_ms = self.until_ms.min(self.claimed_ms.saturating_add(60_000));
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergMaintenanceResult {
    id: Uuid,
    started_ms: i64,
    finished_ms: i64,
    reference: String,
    pub expired_snapshots: Option<u64>,
    #[serde(default)]
    pub compacted_files: Option<u64>,
    #[serde(default)]
    pub rewrite: Option<IcebergRewrite>,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergMaintenanceView {
    retention: Option<IcebergRetention>,
    #[serde(default)]
    compact: bool,
    reference: Option<String>,
    pub due_ms: Option<i64>,
    running_since_ms: Option<i64>,
    recovering: bool,
    cleanup_due_ms: Option<i64>,
    last_cleanup_ms: Option<i64>,
    history: Vec<IcebergMaintenanceResult>,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    settings: Option<Settings>,
    run: Option<Run>,
    next_ms: i64,
    #[serde(default)]
    compact_turn: u32,
    #[serde(default)]
    pending: Vec<Pending>,
    history: Vec<IcebergMaintenanceResult>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Target {
    pub table: Uuid,
    pub namespace: Vec<String>,
    pub name: String,
}

#[derive(Deserialize, Serialize)]
struct Pending {
    reference: String,
    due_ms: i64,
    target: Target,
}

impl State {
    fn schedule(&mut self, input: ScheduleInput, now: i64) -> Result<bool> {
        let Some(settings) = self.settings.as_ref().filter(|s| s.compact) else {
            return Ok(false);
        };
        if settings
            .reference
            .as_ref()
            .unwrap_or(&input.default_reference)
            != &input.reference
        {
            return Ok(false);
        }
        let mut changed = false;
        let mut bytes = serde_json::to_vec(&self.pending)?.len();
        for target in input.targets {
            if self.pending.iter().any(|job| {
                job.reference == input.reference
                    && job.target.table == target.table
                    && job.target.name == target.name
                    && job.target.namespace == target.namespace
            }) {
                // Preserve the first deadline even while writes are continuous.
                continue;
            }
            let job = Pending {
                reference: input.reference.clone(),
                target,
                due_ms: now.saturating_add(COMPACT_DELAY_MS),
            };
            let size = serde_json::to_vec(&job)?.len() + 1;
            if bytes + size > QUEUE_BYTES {
                // Reconciliation covers missed notifications. Bring it forward
                // without turning a busy table into an immediate rescan loop.
                if self.next_ms > job.due_ms {
                    self.next_ms = job.due_ms;
                    changed = true;
                }
                break;
            }
            bytes += size;
            self.pending.push(job);
            changed = true;
        }
        Ok(changed)
    }

    fn due(&self) -> Option<i64> {
        self.run.as_ref().map(|r| r.until_ms).or_else(|| {
            self.settings.as_ref()?;
            Some(
                self.pending
                    .first()
                    .map_or(self.next_ms, |p| p.due_ms.min(self.next_ms)),
            )
        })
    }

    fn claim(&mut self, input: ClaimInput, now: i64) -> Option<Run> {
        if self.due()? > now {
            return None;
        }
        if let Some(mut run) = self.run.clone() {
            run.lease = input.lease;
            run.claimed_ms = now;
            run.until_ms = now.saturating_add(LEASE_MS);
            return Some(run);
        }
        let settings = self.settings.as_ref()?;
        let reference = settings.reference.clone().unwrap_or(input.reference);
        self.pending.retain(|p| p.reference == reference);
        let target = if self.next_ms <= now {
            None
        } else {
            // A default branch change can discard the job that woke the
            // worker. Do not run retention early on the new branch.
            self.pending.first().filter(|p| p.due_ms <= now)?;
            Some(self.pending.remove(0))
        };
        Some(Run {
            id: input.lease,
            lease: input.lease,
            epoch: None,
            claimed_ms: now,
            started_ms: now,
            compact_turn: self.compact_turn,
            until_ms: now.saturating_add(LEASE_MS),
            reference,
            actor: settings.actor.clone(),
            retention: if target.is_none() {
                settings.retention
            } else {
                None
            },
            compact: settings.compact,
            target: target.map(|p| p.target),
        })
    }

    fn finish(&mut self, input: FinishInput, now: i64) -> Result<bool> {
        let Some(run) = self
            .run
            .as_ref()
            .filter(|run| run.lease == input.lease)
            .cloned()
        else {
            return Ok(false);
        };

        self.run = None;
        if run.target.is_none() {
            self.next_ms = now.saturating_add(DAY_MS);
        }
        let (expired_snapshots, compacted_files, rewrite, error) = match input.result {
            Ok(counts) => {
                if let Some(target) = counts.follow_up {
                    self.schedule(
                        ScheduleInput {
                            scope: input.scope,
                            reference: run.reference.clone(),
                            default_reference: run.reference.clone(),
                            targets: vec![target],
                        },
                        now,
                    )?;
                }
                (
                    counts.expired_snapshots,
                    counts.compacted_files,
                    counts.rewrite,
                    None,
                )
            }
            Err(error) => (None, None, None, Some(error.chars().take(512).collect())),
        };
        // A replacement owner resumes the same turn. Only the lease holder
        // settling a compaction run can advance the next starting table.
        if run.compact && run.target.is_none() {
            self.compact_turn = run.compact_turn.wrapping_add(1);
        }
        self.history.insert(
            0,
            IcebergMaintenanceResult {
                id: run.id,
                started_ms: run.started_ms,
                finished_ms: now,
                reference: run.reference,
                expired_snapshots,
                compacted_files,
                rewrite,
                error,
            },
        );
        self.history.truncate(HISTORY_LIMIT);
        Ok(true)
    }

    fn view(
        self,
        cx: &Transaction<'_>,
        scope: Scope,
        cleanup: Option<super::iceberg_replay::Sweep>,
    ) -> Result<IcebergMaintenanceView> {
        let due_ms = self.due();
        Ok(IcebergMaintenanceView {
            retention: self
                .settings
                .as_ref()
                .and_then(|settings| settings.retention),
            compact: self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.compact),
            reference: self.settings.and_then(|settings| settings.reference),
            due_ms,
            recovering: self.run.as_ref().is_some_and(|run| {
                run.lease != run.id
                    || run.until_ms <= cx.now_ms()
                    || run.until_ms < run.claimed_ms.saturating_add(LEASE_MS)
            }),
            cleanup_due_ms: cleanup.map(|sweep| sweep.due_ms),
            last_cleanup_ms: cx.document(&super::iceberg_replay::last_key(scope))?,
            running_since_ms: self.run.map(|run| run.started_ms),
            history: self.history,
        })
    }
}

pub(super) fn active(cx: &Transaction<'_>, scope: Scope) -> Result<Option<Uuid>> {
    Ok(scope
        .state(cx)?
        .run
        .map(|run| super::iceberg_replay::job_id(run.id).0))
}

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergRewrite {
    pub snapshot: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub outputs: usize,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergOperations {
    observed_ms: i64,
    maintenance: IcebergMaintenanceView,
    pending_compactions: usize,
    append_turns: usize,
    running_queries: usize,
    queued_queries: usize,
    awaiting_recovery: usize,
    reserved_bytes: usize,
    result_limit: usize,
    retired_requests: u64,
    monitors: usize,
    unchecked: usize,
    failing: usize,
}

pub(crate) struct Operations;

impl Read for Operations {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 545;
    type Input = Scope;
    type Output = IcebergOperations;

    fn execute(cx: &mut Transaction<'_>, scope: Scope) -> Result<IcebergOperations> {
        // Keep the dashboard on bounded Cell indexes. Never walk the catalog
        // or disclose a statement, user identity or private result.
        let state = scope.state(cx)?;
        let pending_compactions = state.pending.len();
        let sweep = super::iceberg_replay::oldest(cx, scope)?;
        let activity = super::iceberg_query::activity(cx)?;
        let (reserved_bytes, result_limit) = super::iceberg_outputs::usage(cx)?;
        let monitors = super::iceberg_controls::Monitors::execute(cx, scope)?;
        let mut unchecked = 0;
        let mut failing = 0;
        for (_, monitor) in &monitors {
            match monitor.history.first() {
                None => unchecked += 1,
                Some(check) if !check.alerts.is_empty() => failing += 1,
                _ => {}
            }
        }
        Ok(IcebergOperations {
            observed_ms: cx.now_ms(),
            maintenance: state.view(cx, scope, sweep)?,
            pending_compactions,
            append_turns: super::iceberg_append::active(cx, scope)?,
            running_queries: activity.running,
            queued_queries: super::iceberg_queue::entries(cx)?.len(),
            awaiting_recovery: activity.recovering,
            reserved_bytes,
            result_limit,
            retired_requests: super::iceberg_replay::retired(cx, scope)?,
            monitors: monitors.len(),
            unchecked,
            failing,
        })
    }
}

pub(crate) struct Status;

impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 520;
    type Input = Scope;
    type Output = (
        IcebergMaintenanceView,
        Option<Uuid>,
        Option<Uuid>,
        Option<super::iceberg_replay::Sweep>,
    );

    fn execute(cx: &mut Transaction<'_>, scope: Scope) -> Result<Self::Output> {
        let cleanup = super::iceberg_replay::oldest(cx, scope)?;
        Ok((
            scope.state(cx)?.view(cx, scope, cleanup)?,
            super::iceberg_query::activity(cx)?.due,
            super::iceberg_controls::due(cx, scope)?,
            cleanup.filter(|sweep| sweep.due_ms <= cx.now_ms()),
        ))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ConfigureInput {
    pub scope: Scope,
    pub actor: Identity,
    pub retention: Option<IcebergRetention>,
    #[serde(default)]
    pub compact: bool,
    pub reference: Option<String>,
}

pub(crate) struct Configure;

impl Mutation for Configure {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 520;
    type Input = ConfigureInput;
    type Output = IcebergMaintenanceView;

    fn execute(
        cx: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.retention.is_some_and(|retention| !retention.valid()) {
            return Err(Error::Invalid("Use 1–10,000 snapshots and 1–87,600 hours"));
        }
        let mut state = input.scope.state(cx)?;
        let settings = (input.retention.is_some() || input.compact).then_some(Settings {
            retention: input.retention,
            compact: input.compact,
            actor: input.actor,
            reference: input.reference,
        });
        if state.settings == settings {
            return Ok(MutationResult::Rejected(state.view(
                cx,
                input.scope,
                super::iceberg_replay::oldest(cx, input.scope)?,
            )?));
        }
        state.settings = settings;
        state.pending.clear();
        // A run already admitted keeps its policy and actor through recovery.
        if state.run.is_none() {
            state.next_ms = cx.now_ms();
        }
        cx.put_document(&input.scope.key(), &state)?;
        Ok(MutationResult::Success(state.view(
            cx,
            input.scope,
            super::iceberg_replay::oldest(cx, input.scope)?,
        )?))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ScheduleInput {
    pub scope: Scope,
    pub reference: String,
    pub targets: Vec<Target>,
    pub default_reference: String,
}

pub(crate) struct Schedule;

impl Mutation for Schedule {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 528;
    type Input = ScheduleInput;
    type Output = ();

    fn execute(cx: &mut Transaction<'_>, input: Self::Input) -> Result<MutationResult<()>> {
        let scope = input.scope;
        let mut state = scope.state(cx)?;
        if !state.schedule(input, cx.now_ms())? {
            return Ok(MutationResult::Rejected(()));
        }
        cx.put_document(&scope.key(), &state)?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ClaimInput {
    pub scope: Scope,
    pub lease: Uuid,
    pub reference: String,
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 521;
    type Input = ClaimInput;
    type Output = Option<Run>;

    fn execute(
        cx: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let now = cx.now_ms();
        let mut state = input.scope.state(cx)?;
        let scope = input.scope;
        let pending = state.pending.len();
        let mut run = state.claim(input, now);
        if let Some(run) = &mut run {
            run.epoch = Some(cx.owner_epoch()?);
        }
        if run.is_none() && state.pending.len() == pending {
            return Ok(MutationResult::Rejected(None));
        }
        state.run = run.clone();
        cx.put_document(&scope.key(), &state)?;
        Ok(MutationResult::Success(run))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Counts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<IcebergRewrite>,
    pub expired_snapshots: Option<u64>,
    pub compacted_files: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct FinishInput {
    pub scope: Scope,
    pub lease: Uuid,
    pub result: std::result::Result<Counts, String>,
}

pub(crate) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 522;
    type Input = FinishInput;
    type Output = ();

    fn execute(
        cx: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let mut state = input.scope.state(cx)?;
        let scope = input.scope;
        let Some(run) = state.run.as_ref() else {
            return Ok(MutationResult::Rejected(()));
        };
        let id = super::iceberg_replay::job_id(run.id).0;
        if !state.finish(input, cx.now_ms())? {
            return Ok(MutationResult::Rejected(()));
        }
        super::iceberg_replay::finish(cx, scope, id)?;
        cx.put_document(&scope.key(), &state)?;
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
#[path = "iceberg_maintenance_tests.rs"]
mod tests;
