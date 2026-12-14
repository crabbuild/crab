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
        Ok(cx.document(&self.key())?.unwrap_or_default())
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
    pub started_ms: i64,
    pub until_ms: i64,
    pub reference: String,
    pub actor: Identity,
    pub retention: Option<IcebergRetention>,
    #[serde(default)]
    pub compact: bool,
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
    history: Vec<IcebergMaintenanceResult>,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    settings: Option<Settings>,
    run: Option<Run>,
    next_ms: i64,
    history: Vec<IcebergMaintenanceResult>,
}

impl State {
    fn view(self) -> IcebergMaintenanceView {
        let due_ms = self
            .run
            .as_ref()
            .map(|run| run.until_ms)
            .or_else(|| self.settings.as_ref().map(|_| self.next_ms));
        IcebergMaintenanceView {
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
            running_since_ms: self.run.map(|run| run.started_ms),
            history: self.history,
        }
    }
}

pub(crate) struct Status;

impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 520;
    type Input = Scope;
    type Output = (IcebergMaintenanceView, Option<Uuid>);

    fn execute(cx: &mut Transaction<'_>, scope: Scope) -> Result<Self::Output> {
        Ok((scope.state(cx)?.view(), super::iceberg_query::due(cx)?))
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
            return Ok(MutationResult::Rejected(state.view()));
        }
        state.settings = settings;
        // A run already admitted keeps its policy and actor through recovery.
        if state.run.is_none() {
            state.next_ms = cx.now_ms();
        }
        cx.put_document(&input.scope.key(), &state)?;
        Ok(MutationResult::Success(state.view()))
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
        let run = if let Some(mut run) = state.run.take() {
            if now < run.until_ms {
                return Ok(MutationResult::Rejected(None));
            }
            run.lease = input.lease;
            run.until_ms = now.saturating_add(LEASE_MS);
            run
        } else {
            let Some(settings) = state.settings.as_ref().filter(|_| now >= state.next_ms) else {
                return Ok(MutationResult::Rejected(None));
            };
            Run {
                id: input.lease,
                lease: input.lease,
                started_ms: now,
                until_ms: now.saturating_add(LEASE_MS),
                reference: settings.reference.clone().unwrap_or(input.reference),
                actor: settings.actor.clone(),
                retention: settings.retention,
                compact: settings.compact,
            }
        };
        state.run = Some(run.clone());
        cx.put_document(&input.scope.key(), &state)?;
        Ok(MutationResult::Success(Some(run)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Counts {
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
        let Some(run) = state.run.take().filter(|run| run.lease == input.lease) else {
            return Ok(MutationResult::Rejected(()));
        };
        let now = cx.now_ms();
        let (expired_snapshots, compacted_files, error) = match input.result {
            Ok(counts) => (counts.expired_snapshots, counts.compacted_files, None),
            Err(error) => (None, None, Some(error.chars().take(512).collect())),
        };
        state.history.insert(
            0,
            IcebergMaintenanceResult {
                id: run.id,
                started_ms: run.started_ms,
                finished_ms: now,
                reference: run.reference,
                expired_snapshots,
                compacted_files,
                error,
            },
        );
        state.history.truncate(HISTORY_LIMIT);
        state.next_ms = now.saturating_add(DAY_MS);
        cx.put_document(&input.scope.key(), &state)?;
        Ok(MutationResult::Success(()))
    }
}
