use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, SqlValue, Transaction};
use crate::cells::organization::dataset_admission::{Ticket, WORK_MS};
use crate::cells::{Error, Result};

const PREFIX: &str = "dataset-preparation/v1";
const MAX_ACTIVE: u16 = 128;
const MAX_ATTEMPTS: u32 = 5;
const LEASE_MS: i64 = 60_000;
pub(crate) const MAX_SHARDS: u32 = 16_384;
pub(crate) const CHECKPOINT_SHARDS: u32 = 32;
pub(crate) const MAX_CHECKPOINTS: u32 = 1024;
const CHECKPOINT_READ_LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(crate) struct Scope {
    pub repository: Uuid,
    pub ownership_epoch: u32,
    pub placement_generation: u64,
}

impl Scope {
    fn job_key(self, id: &str) -> Result<String> {
        if blake3::Hash::from_hex(id).is_err() || id.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(Error::Invalid("Invalid dataset job ID"));
        }
        Ok(format!("{}/jobs/{id}", self.namespace()))
    }

    pub(super) fn validate(self, context: &Transaction<'_>) -> Result<()> {
        let identity = context.query(
            "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
            &[],
        )?;
        if self.placement_generation == 0
            || identity.rows.as_slice()
                != [vec![SqlValue::Blob(self.repository.as_bytes().to_vec())]]
        {
            return Err(Error::Invalid("Dataset job belongs to another repository"));
        }
        Ok(())
    }

    fn namespace(self) -> String {
        format!(
            "{PREFIX}/{}/{}",
            self.ownership_epoch, self.placement_generation
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchSpec {
    pub field: String,
    pub dimension: u32,
    pub metric: String,
    pub model: String,
    pub revision: String,
    pub columns: Vec<String>,
}

impl SearchSpec {
    pub(crate) fn valid(&self) -> bool {
        let valid = |s: &str| {
            !s.is_empty() && s.trim() == s && s.len() <= 128 && !s.chars().any(char::is_control)
        };
        valid(&self.field)
            && valid(&self.model)
            && valid(&self.revision)
            && (1..=4096).contains(&self.dimension)
            && matches!(self.metric.as_str(), "l2" | "cosine" | "dot")
            && self.columns.len() <= 8
            && self
                .columns
                .iter()
                .enumerate()
                .all(|(i, c)| valid(c) && *c != self.field && !self.columns[..i].contains(c))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SearchWriter {
    pub actor: crate::auth::Identity,
    pub local: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Split {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchSpec>,
    pub commit: String,
    pub config: String,
    pub split: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Target {
    pub scope: Scope,
    pub split: Split,
}

impl Target {
    pub(crate) fn key(&self) -> Result<String> {
        let split = &self.split;
        if !gix_hash::ObjectId::from_hex(split.commit.as_bytes())
            .is_ok_and(|id| !id.is_null() && id.to_string() == split.commit)
            || [&split.config, &split.split].into_iter().any(|name| {
                name.is_empty()
                    || name.encode_utf16().count() > 100
                    || name != name.trim()
                    || name.chars().any(|c| c.is_ascii_control())
            })
        {
            return Err(Error::Invalid("Invalid dataset split identity"));
        }
        let domain = match &split.search {
            None => "Crab dataset preparation v1",
            Some(spec) if spec.valid() => "Crab IVF search v3 routed Lance 11 file 2.0",
            Some(_) => return Err(Error::Invalid("Invalid dataset search specification")),
        };
        let hash = blake3::derive_key(domain, &serde_json::to_vec(self)?);
        Ok(format!(
            "{}/jobs/{}",
            self.scope.namespace(),
            blake3::Hash::from_bytes(hash)
        ))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub(crate) enum DatasetJobState {
    Queued,
    Running,
    Retrying,
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct DatasetJobProgress {
    pub completed_shards: u32,
    pub total_shards: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct DatasetJob {
    pub id: String,
    pub commit: String,
    pub config: String,
    pub split: String,
    pub state: DatasetJobState,
    pub attempt: u32,
    pub progress: Option<DatasetJobProgress>,
    pub retry_after_ms: Option<u32>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Artifact {
    pub digest: [u8; 32],
    pub bytes: u64,
}

/// A Parquet file produced by conversion. `artifact` addresses the stored
/// object by BLAKE3. `sha256` backs content-addressed Hub ETags.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Converted {
    pub artifact: Artifact,
    pub sha256: [u8; 32],
}

/// Identity of one native Parquet file, in manifest order.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct NativeFile {
    /// Ordered Viewer features, including logical labels. None for unsupported types.
    pub viewer_schema: Option<[u8; 32]>,
    pub bytes: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Receipt {
    Search {
        rows: u64,
        root: Artifact,
    },
    Ready {
        rows: u64,
        index: Artifact,
        profile: Artifact,
        parquet: Option<Converted>,
        native: Vec<NativeFile>,
    },
    Columnar {
        native: Vec<NativeFile>,
        rows: u64,
        root: Artifact,
    },
    Sharded {
        rows: u64,
        root: Artifact,
        equality: Option<u32>,
    },
    Failed {
        message: String,
    },
}

impl Receipt {
    /// Decodes a stored receipt. Returns `None` for a retired receipt.
    pub(crate) fn decode(value: serde_json::Value) -> serde_json::Result<Option<Self>> {
        if Self::retired(&value) {
            return Ok(None);
        }
        serde_json::from_value(value).map(Some)
    }

    // v2.0.0-alpha.3 receipts lack source identities and use a different
    // binary row encoding. Rebuild derived indexes before serving them.
    fn retired(value: &serde_json::Value) -> bool {
        matches!(value["state"].as_str(), Some("ready" | "columnar"))
            && (value.get("native").is_none() || value["parquet"].get("digest").is_some())
    }
}

/// Reads a job, treating one that holds a retired receipt as absent.
fn load(context: &Transaction<'_>, key: &str) -> Result<Option<Job>> {
    let Some(value) = context.document::<serde_json::Value>(key)? else {
        return Ok(None);
    };
    if Receipt::retired(&value["state"]["Complete"]) {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(value)?))
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Status {
    Job(DatasetJob),
    Complete(Receipt),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CheckpointPage {
    pub artifact: Artifact,
    pub shards: u32,
    pub end: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Progress {
    pub total_shards: u32,
    pub shards: u32,
    pub pages: u32,
    pub rows: u64,
    digest: [u8; 32],
}

impl Progress {
    pub(crate) fn new(total_shards: u32) -> Result<Self> {
        if !(1..=MAX_SHARDS).contains(&total_shards) {
            return Err(Error::Invalid("Dataset shard count is outside its bounds"));
        }
        Ok(Self {
            total_shards,
            shards: 0,
            pages: 0,
            rows: 0,
            digest: [0; 32],
        })
    }

    pub(crate) fn append(&mut self, page: &CheckpointPage) -> Result<()> {
        if self.pages >= MAX_CHECKPOINTS
            || !(1..=CHECKPOINT_SHARDS).contains(&page.shards)
            || page.shards > self.total_shards.saturating_sub(self.shards)
            || page.end <= self.rows
            || page.artifact.bytes == 0
        {
            return Err(Error::Invalid("Invalid dataset page checkpoint"));
        }
        let mut digest = blake3::Hasher::new_derive_key("Crab dataset checkpoint page v1");
        digest.update(&self.digest);
        digest.update(&page.artifact.digest);
        digest.update(&page.artifact.bytes.to_le_bytes());
        digest.update(&page.shards.to_le_bytes());
        digest.update(&page.end.to_le_bytes());
        self.digest = *digest.finalize().as_bytes();
        self.rows = page.end;
        self.shards += page.shards;
        self.pages += 1;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Claimed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<SearchWriter>,
    pub attempt: u32,
    pub progress: Option<Progress>,
    pub work_ms: u64,
}

#[derive(Deserialize, Serialize)]
enum State {
    Queued(i64),
    Leased(i64),
    Complete(Receipt),
    Cancelled,
}

pub(crate) const ASSIST_MS: u64 = 20_000;
pub(crate) const MAX_HELPERS: usize = 2;
pub(crate) const OFFER_BYTES: usize = 32 << 10;

#[derive(Deserialize, Serialize)]
enum Assignment {
    Offered(Vec<String>),
    Running {
        worker: Uuid,
        count: usize,
        expires: i64,
    },
    Finished {
        worker: Uuid,
        artifacts: Vec<Artifact>,
    },
    Local,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Offer {
    pub attempt: u32,
    pub ordinal: u32,
    pub batches: Vec<(usize, Vec<String>)>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Work {
    pub target: Target,
    pub offer: Option<Offer>,
    pub query: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
struct Job {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writer: Option<SearchWriter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assignments: Vec<Assignment>,
    target: Target,
    attempt: u32,
    #[serde(default)]
    retry_floor: u32,
    #[serde(default)]
    claimed_pages: u32,
    state: State,
    #[serde(default)]
    progress: Option<Progress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<Ticket>,
}

impl Job {
    fn run_attempt(&self) -> u32 {
        self.attempt.saturating_sub(self.retry_floor)
    }

    fn view(&self, context: &Transaction<'_>, key: &str) -> Result<DatasetJob> {
        let (state, retry_after_ms, message) = match &self.state {
            State::Queued(_) if self.attempt == self.retry_floor => {
                (DatasetJobState::Queued, None, None)
            }
            State::Queued(time) => (
                DatasetJobState::Retrying,
                Some(
                    u32::try_from(time.saturating_sub(context.now_ms()).max(0)).unwrap_or(u32::MAX),
                ),
                None,
            ),
            State::Leased(expires) if context.now_ms() >= *expires => {
                (DatasetJobState::Retrying, Some(0), None)
            }
            State::Leased(_) => (DatasetJobState::Running, None, None),
            State::Complete(Receipt::Failed { message }) => {
                (DatasetJobState::Failed, None, Some(message.clone()))
            }
            State::Complete(_) => (DatasetJobState::Ready, None, None),
            State::Cancelled => (DatasetJobState::Cancelled, None, None),
        };
        Ok(DatasetJob {
            id: job_id(key)?.to_owned(),
            commit: self.target.split.commit.clone(),
            config: self.target.split.config.clone(),
            split: self.target.split.split.clone(),
            state,
            attempt: self.run_attempt(),
            progress: self.progress.map(|p| DatasetJobProgress {
                completed_shards: p.shards,
                total_shards: p.total_shards,
            }),
            retry_after_ms,
            message,
        })
    }

    fn holds_lease(&self, context: &Transaction<'_>, attempt: u32) -> bool {
        self.attempt == attempt
            && matches!(self.state, State::Leased(expires) if context.now_ms() < expires)
    }

    fn due(&self) -> Option<i64> {
        match self.state {
            State::Queued(time) | State::Leased(time) => Some(time),
            State::Complete(_) | State::Cancelled => None,
        }
    }

    fn due_key(&self, time: i64) -> Result<String> {
        // Surface an unclaimed batch through the same bounded dispatcher
        // lookup. Claim still checks the real coordinator lease deadline.
        let time = if self
            .assignments
            .iter()
            .any(|a| matches!(a, Assignment::Offered(_)))
        {
            0
        } else {
            time
        };
        let key = self.target.key()?;
        let id = job_id(&key)?;
        Ok(format!(
            "{}/due/{time:019}/{id}",
            self.target.scope.namespace()
        ))
    }

    fn assign(
        &mut self,
        context: &Transaction<'_>,
        key: &str,
        change: impl FnOnce(&mut Vec<Assignment>),
    ) -> Result<()> {
        let due = self.due().ok_or(Error::Invalid("Missing lease"))?;
        context.delete_document(&self.due_key(due)?)?;
        change(&mut self.assignments);
        context.put_document(&self.due_key(due)?, &key)?;
        context.put_document(key, self)
    }

    fn save(&mut self, context: &Transaction<'_>, key: &str, state: State) -> Result<()> {
        if let Some(time) = self.due() {
            context.delete_document(&self.due_key(time)?)?;
        }
        if !matches!(state, State::Leased(_)) {
            self.ticket = None;
            self.assignments.clear();
        }
        self.state = state;
        if let Some(time) = self.due() {
            context.put_document(&self.due_key(time)?, &key)?;
        }
        context.put_document(key, self)
    }

    fn complete(&mut self, context: &Transaction<'_>, key: &str, receipt: Receipt) -> Result<()> {
        self.retire(context, key, State::Complete(receipt))
    }

    fn retire(&mut self, context: &Transaction<'_>, key: &str, state: State) -> Result<()> {
        let count_key = format!("{}/active", self.target.scope.namespace());
        let remaining = context
            .document::<u16>(&count_key)?
            .and_then(|count| count.checked_sub(1))
            .ok_or(Error::Invalid("Invalid active dataset job count"))?;
        self.save(context, key, state)?;
        context.put_document(&count_key, &remaining)
    }

    fn schedule(&mut self, context: &Transaction<'_>, key: &str) -> Result<bool> {
        let count_key = format!("{}/active", self.target.scope.namespace());
        let count = context.document::<u16>(&count_key)?.unwrap_or_default();
        if count >= MAX_ACTIVE {
            return Ok(false);
        }
        self.retry_floor = self.attempt;
        self.save(context, key, State::Queued(context.now_ms()))?;
        context.put_document(&count_key, &(count + 1))?;
        Ok(true)
    }
}

fn job_id(key: &str) -> Result<&str> {
    key.rsplit_once('/')
        .map(|(_, id)| id)
        .ok_or(Error::Invalid("Invalid dataset job key"))
}

fn new_job(target: Target) -> Job {
    Job {
        writer: None,
        target,
        attempt: 0,
        retry_floor: 0,
        claimed_pages: 0,
        assignments: Vec::new(),
        state: State::Cancelled,
        progress: None,
        ticket: None,
    }
}

pub(crate) const SUMMARY_LIMIT: usize = 16;

#[derive(Deserialize, Serialize)]
pub(crate) struct Summary {
    config: String,
    split: String,
    state: Option<DatasetJobState>,
    rows: Option<u64>,
    converted_bytes: Option<u64>,
}

pub(crate) struct Summaries;

impl Read for Summaries {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 528;
    type Input = (Scope, Vec<Split>);
    type Output = Vec<Summary>;

    fn execute(
        context: &mut Transaction<'_>,
        (scope, splits): Self::Input,
    ) -> Result<Self::Output> {
        scope.validate(context)?;
        if splits.len() > SUMMARY_LIMIT {
            return Err(Error::Invalid("Too many dataset split summaries"));
        }
        // A missing job can still have a legacy receipt. Leave it unknown here
        // so a comparison never probes object storage for individual splits.
        splits
            .into_iter()
            .map(|split| {
                let target = Target { scope, split };
                let key = target.key()?;
                let job = load(context, &key)?;
                let state = job
                    .as_ref()
                    .map(|job| job.view(context, &key))
                    .transpose()?
                    .map(|job| job.state);
                let (rows, converted_bytes) = match job.map(|job| job.state) {
                    Some(State::Complete(Receipt::Ready { rows, parquet, .. })) => {
                        (Some(rows), parquet.map(|file| file.artifact.bytes))
                    }
                    Some(State::Complete(
                        Receipt::Columnar { rows, .. } | Receipt::Sharded { rows, .. },
                    )) => (Some(rows), None),
                    _ => (None, None),
                };
                Ok(Summary {
                    config: target.split.config,
                    split: target.split.split,
                    state,
                    rows,
                    converted_bytes,
                })
            })
            .collect()
    }
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 500;
    type Input = Target;
    type Output = Option<Status>;

    fn execute(context: &mut Transaction<'_>, target: Target) -> Result<Self::Output> {
        target.scope.validate(context)?;
        let key = target.key()?;
        load(context, &key)?
            .map(|job| match job.state {
                State::Complete(Receipt::Failed { .. }) => job.view(context, &key).map(Status::Job),
                State::Complete(receipt) => Ok(Status::Complete(receipt)),
                _ => job.view(context, &key).map(Status::Job),
            })
            .transpose()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SearchIndex {
    pub id: String,
    pub spec: SearchSpec,
    pub rows: u64,
    pub root: Artifact,
}

pub(crate) struct GetSearch;

impl Read for GetSearch {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 536;
    type Input = (Target, Option<String>);
    type Output = Option<SearchIndex>;

    fn execute(context: &mut Transaction<'_>, (target, id): Self::Input) -> Result<Self::Output> {
        target.scope.validate(context)?;
        let latest = format!("{}/search", target.key()?);
        let Some(id) = (match id {
            Some(id) => Some(id),
            None => context.document::<String>(&latest)?,
        }) else {
            return Ok(None);
        };
        let key = target.scope.job_key(&id)?;
        let Some(mut job) = context.document::<Job>(&key)? else {
            return Ok(None);
        };
        // The latest pointer can outlive an index layout change. Refuse an
        // older partition layout before a query or release reads its root.
        if job.target.key()? != key {
            return Ok(None);
        }
        let Some(spec) = job.target.split.search.take() else {
            return Ok(None);
        };
        if job.target != target {
            return Ok(None);
        }
        match job.state {
            State::Complete(Receipt::Search { rows, root }) => Ok(Some(SearchIndex {
                id,
                spec,
                rows,
                root,
            })),
            _ => Ok(None),
        }
    }
}

pub(crate) struct Admit;

impl Mutation for Admit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 500;
    type Input = Target;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, target: Target) -> Result<MutationResult<bool>> {
        target.scope.validate(context)?;
        if target.split.search.is_some() {
            return Err(Error::Invalid("Only a writer can request a search index"));
        }
        let key = target.key()?;
        if load(context, &key)?.is_some() {
            return Ok(MutationResult::Rejected(true));
        }
        if !new_job(target).schedule(context, &key)? {
            return Ok(MutationResult::Rejected(false));
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct JobAddress {
    pub scope: Scope,
    pub id: String,
}

pub(crate) struct GetJob;

impl Read for GetJob {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 503;
    type Input = JobAddress;
    type Output = Option<DatasetJob>;

    fn execute(context: &mut Transaction<'_>, address: JobAddress) -> Result<Self::Output> {
        address.scope.validate(context)?;
        let key = address.scope.job_key(&address.id)?;
        load(context, &key)?
            .map(|job| job.view(context, &key))
            .transpose()
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum JobAction {
    Prepare(Split),
    PrepareSearch(Split, SearchWriter),
    Cancel(String),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct JobCommand {
    pub scope: Scope,
    pub actor: [u8; 32],
    pub request: Uuid,
    pub action: JobAction,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum JobOutcome {
    Applied(DatasetJob),
    Busy,
    Missing,
    Finished,
}

#[derive(Deserialize, Serialize)]
struct JobSubmission {
    digest: [u8; 32],
    job_id: String,
}

pub(crate) struct Control;

impl Mutation for Control {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 503;
    type Input = JobCommand;
    type Output = JobOutcome;

    fn execute(
        context: &mut Transaction<'_>,
        input: JobCommand,
    ) -> Result<MutationResult<JobOutcome>> {
        input.scope.validate(context)?;
        let submission_key = format!(
            "{}/submissions/{}/{}",
            input.scope.namespace(),
            blake3::Hash::from_bytes(input.actor),
            input.request
        );
        let digest = blake3::derive_key(
            "Crab dataset job command v1",
            &serde_json::to_vec(&input.action)?,
        );
        if let Some(stored) = context.document::<JobSubmission>(&submission_key)? {
            if stored.digest != digest {
                return Err(Error::RequestConflict);
            }
            // A replay reads the existing job. It cannot restart or cancel a later attempt.
            let key = input.scope.job_key(&stored.job_id)?;
            let job =
                load(context, &key)?.ok_or(Error::Invalid("Dataset submission lost its job"))?;
            return Ok(MutationResult::Rejected(JobOutcome::Applied(
                job.view(context, &key)?,
            )));
        }
        let writer = match &input.action {
            JobAction::PrepareSearch(_, writer) => Some(writer.clone()),
            _ => None,
        };
        let (key, job) = match input.action {
            JobAction::Prepare(split) | JobAction::PrepareSearch(split, _) => {
                if split.search.is_some() != writer.is_some() {
                    return Err(Error::Invalid("Search preparation requires a writer"));
                }
                let target = Target {
                    scope: input.scope,
                    split,
                };
                let key = target.key()?;
                let mut job = load(context, &key)?.unwrap_or_else(|| new_job(target));
                if matches!(
                    job.state,
                    State::Cancelled | State::Complete(Receipt::Failed { .. })
                ) {
                    job.writer = writer;
                    if !job.schedule(context, &key)? {
                        return Ok(MutationResult::Rejected(JobOutcome::Busy));
                    }
                }
                (key, job)
            }
            JobAction::Cancel(id) => {
                let key = input.scope.job_key(&id)?;
                let Some(mut job) = load(context, &key)? else {
                    return Ok(MutationResult::Rejected(JobOutcome::Missing));
                };
                if matches!(job.state, State::Complete(_)) {
                    return Ok(MutationResult::Rejected(JobOutcome::Finished));
                }
                if job.due().is_some() {
                    job.retire(context, &key, State::Cancelled)?;
                }
                (key, job)
            }
        };
        let view = job.view(context, &key)?;
        context.put_document(
            &submission_key,
            &JobSubmission {
                digest,
                job_id: view.id.clone(),
            },
        )?;
        Ok(MutationResult::Success(JobOutcome::Applied(view)))
    }
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 501;
    type Input = Scope;
    type Output = Option<Work>;

    fn execute(context: &mut Transaction<'_>, scope: Scope) -> Result<Self::Output> {
        scope.validate(context)?;
        if let Some(work) = super::dataset_exports::pending(context, scope)? {
            return Ok(Some(work));
        }
        let prefix = format!("{}/due/", scope.namespace());
        let Some((due_key, key)) = context.documents_after::<String>(&prefix, None, 1)?.pop()
        else {
            return super::dataset_sql::pending(context, scope);
        };
        let job = load(context, &key)?.ok_or(Error::Invalid("Dataset job is missing"))?;
        let due = job
            .due()
            .ok_or(Error::Invalid("Dataset job is already complete"))?;
        if due_key != job.due_key(due)? || key != job.target.key()? {
            return Err(Error::Invalid("Invalid dataset due-work index"));
        }
        let offer = if due <= context.now_ms() {
            None
        } else {
            let batches: Vec<_> = job
                .assignments
                .into_iter()
                .enumerate()
                .filter_map(|(slot, assignment)| match assignment {
                    Assignment::Offered(paths) => Some((slot, paths)),
                    _ => None,
                })
                .collect();
            if batches.is_empty() {
                return super::dataset_sql::pending(context, scope);
            }
            Some(Offer {
                attempt: job.attempt,
                ordinal: job.progress.map_or(0, |p| p.pages),
                batches,
            })
        };
        Ok(Some(Work {
            target: job.target,
            offer,
            query: None,
            export: None,
        }))
    }
}

pub(crate) struct Claim;

#[derive(Deserialize, Serialize)]
pub(crate) struct ClaimRequest {
    pub target: Target,
    pub ticket: Option<Ticket>,
}

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 501;
    type Input = ClaimRequest;
    type Output = Option<Claimed>;

    fn execute(
        context: &mut Transaction<'_>,
        request: ClaimRequest,
    ) -> Result<MutationResult<Self::Output>> {
        let ClaimRequest { target, ticket } = request;
        target.scope.validate(context)?;
        let key = target.key()?;
        let mut work_ms = WORK_MS;
        let mut expiry = deadline(context, LEASE_MS)?;
        if let Some(ticket) = &ticket {
            if ticket.target != target {
                return Err(Error::Invalid("Dataset reservation belongs to another job"));
            }
            let fence = context.document::<u64>(&ticket_fence(&key, ticket.organization))?;
            let remaining = ticket.work_until().saturating_sub(context.now_ms());
            if remaining <= 0 || fence.is_some_and(|fence| fence >= ticket.generation) {
                return Ok(MutationResult::Rejected(None));
            }
            work_ms = work_ms.min(remaining as u64);
            expiry = expiry.min(ticket.work_until());
        }
        let Some(mut job) = load(context, &key)? else {
            return Ok(MutationResult::Rejected(None));
        };
        if !job.due().is_some_and(|time| time <= context.now_ms()) {
            return Ok(MutationResult::Rejected(None));
        }
        if job.run_attempt() >= MAX_ATTEMPTS {
            job.complete(context, &key, exhausted())?;
            return Ok(MutationResult::Success(None));
        }
        job.attempt = job
            .attempt
            .checked_add(1)
            .ok_or(Error::Invalid("Dataset attempt overflowed"))?;
        if let Some(ticket) = &ticket {
            context.put_document(&ticket_fence(&key, ticket.organization), &ticket.generation)?;
        }
        job.claimed_pages = job.progress.map_or(0, |p| p.pages);
        if !job.assignments.is_empty() {
            context.delete_document(
                &job.due_key(job.due().ok_or(Error::Invalid("Missing lease"))?)?,
            )?;
            job.assignments.clear();
        }
        job.ticket = ticket;
        job.save(context, &key, State::Leased(expiry))?;
        Ok(MutationResult::Success(Some(Claimed {
            writer: job.writer,
            attempt: job.attempt,
            progress: job.progress,
            work_ms,
        })))
    }
}

fn ticket_fence(key: &str, organization: Uuid) -> String {
    format!("{key}/tenant-fence/{organization}")
}

pub(crate) struct FenceTicket;

impl Mutation for FenceTicket {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 504;
    type Input = Ticket;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, ticket: Ticket) -> Result<MutationResult<()>> {
        ticket.target.scope.validate(context)?;
        let key = ticket.target.key()?;
        let fence = ticket_fence(&key, ticket.organization);
        let mut fenced = false;
        if context
            .document::<u64>(&fence)?
            .is_none_or(|previous| previous < ticket.generation)
        {
            // Persist the fence even if the original claim never reached the Cell.
            // The reservation can then be returned without admitting a late claim.
            context.put_document(&fence, &ticket.generation)?;
            fenced = true;
        }
        if let Some(mut job) = load(context, &key)?
            && job.ticket.as_ref() == Some(&ticket)
        {
            job.save(context, &key, State::Queued(context.now_ms()))?;
            fenced = true;
        }
        if !fenced {
            return Ok(MutationResult::Rejected(()));
        }
        Ok(MutationResult::Success(()))
    }
}

fn checkpoint_key(key: &str, ordinal: u32) -> String {
    format!("{key}/pages/{ordinal:04}")
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CheckpointQuery {
    pub target: Target,
    pub attempt: u32,
    pub start: u32,
}

pub(crate) struct Checkpoints;

impl Read for Checkpoints {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 502;
    type Input = CheckpointQuery;
    type Output = Option<Vec<CheckpointPage>>;

    fn execute(context: &mut Transaction<'_>, query: CheckpointQuery) -> Result<Self::Output> {
        query.target.scope.validate(context)?;
        let key = query.target.key()?;
        let Some(job) = load(context, &key)? else {
            return Ok(None);
        };
        if !job.holds_lease(context, query.attempt) {
            return Ok(None);
        }
        let pages = job.progress.map_or(0, |progress| progress.pages);
        if query.start > pages {
            return Err(Error::Invalid(
                "Dataset checkpoint cursor is outside its bounds",
            ));
        }
        let after = query
            .start
            .checked_sub(1)
            .map(|ordinal| checkpoint_key(&key, ordinal));
        let batch = context.documents_after::<CheckpointPage>(
            &format!("{key}/pages/"),
            after.as_deref(),
            CHECKPOINT_READ_LIMIT,
        )?;
        if batch.len() != ((pages - query.start) as usize).min(CHECKPOINT_READ_LIMIT) {
            return Err(Error::Invalid(
                "Dataset checkpoint page sequence is incomplete",
            ));
        }
        batch
            .into_iter()
            .enumerate()
            .map(|(index, (stored, page))| {
                if stored != checkpoint_key(&key, query.start + index as u32) {
                    return Err(Error::Invalid(
                        "Dataset checkpoint page sequence is invalid",
                    ));
                }
                Ok(page)
            })
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Update {
    Offer {
        ordinal: u32,
        batches: Vec<Vec<String>>,
    },
    Take {
        slot: usize,
        ordinal: u32,
        worker: Uuid,
    },
    Withdraw {
        ordinal: u32,
    },
    Finish {
        ordinal: u32,
        worker: Uuid,
        artifacts: Vec<Artifact>,
    },
    Renew,
    Yield(Progress),
    Retry,
    Publish(Receipt),
    Checkpoint {
        total_shards: u32,
        ordinal: u32,
        page: CheckpointPage,
    },
    PublishSearch {
        progress: Progress,
        root: Artifact,
    },
    PublishColumnar {
        native: Vec<NativeFile>,
        progress: Progress,
        root: Artifact,
    },
    PublishSharded {
        progress: Progress,
        root: Artifact,
        equality: Option<u32>,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct LeaseUpdate {
    pub target: Target,
    pub attempt: u32,
    pub update: Update,
}

pub(crate) struct Assistance;

#[derive(Deserialize, Serialize)]
pub(crate) enum Batch {
    Running,
    Ready(Vec<Vec<Artifact>>),
}

impl Read for Assistance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 504;
    type Input = CheckpointQuery;
    type Output = Option<Batch>;

    fn execute(context: &mut Transaction<'_>, query: CheckpointQuery) -> Result<Self::Output> {
        query.target.scope.validate(context)?;
        let Some(job) = load(context, &query.target.key()?)? else {
            return Ok(None);
        };
        if !job.holds_lease(context, query.attempt)
            || query.start != job.progress.map_or(0, |p| p.pages)
        {
            return Ok(None);
        }
        let mut results = Vec::new();
        for assignment in job.assignments {
            match assignment {
                Assignment::Running { expires, .. } if expires > context.now_ms() => {
                    return Ok(Some(Batch::Running));
                }
                Assignment::Running { .. } | Assignment::Local => results.push(Vec::new()),
                Assignment::Finished { artifacts, .. } => results.push(artifacts),
                Assignment::Offered(_) => return Ok(None),
            }
        }
        Ok((!results.is_empty()).then_some(Batch::Ready(results)))
    }
}

pub(crate) struct Advance;

impl Mutation for Advance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 502;
    type Input = LeaseUpdate;
    type Output = bool;

    fn execute(context: &mut Transaction<'_>, input: LeaseUpdate) -> Result<MutationResult<bool>> {
        input.target.scope.validate(context)?;
        let key = input.target.key()?;
        let Some(mut job) = load(context, &key)? else {
            return Ok(MutationResult::Rejected(false));
        };
        if !job.holds_lease(context, input.attempt) {
            return Ok(MutationResult::Rejected(false));
        }
        let current = job.progress.map_or(0, |p| p.pages);
        match input.update {
            Update::Offer { ordinal, batches } => {
                if current != ordinal
                    || !job.assignments.is_empty()
                    || !(1..=MAX_HELPERS).contains(&batches.len())
                    || batches.iter().any(|paths| {
                        paths.is_empty() || paths.len() > CHECKPOINT_SHARDS as usize / 2
                    })
                    || serde_json::to_vec(&batches)?.len() > OFFER_BYTES
                {
                    return Err(Error::Invalid("Invalid dataset worker assignment"));
                }
                job.assign(context, &key, |slots| {
                    slots.extend(batches.into_iter().map(Assignment::Offered))
                })?;
            }
            Update::Take {
                ordinal,
                slot,
                worker,
            } => {
                let Some(Assignment::Offered(paths)) = job.assignments.get(slot) else {
                    return Ok(MutationResult::Rejected(false));
                };
                let due = job.due().ok_or(Error::Invalid("Missing lease"))?;
                let expires = deadline(context, ASSIST_MS as i64)?;
                let occupied = job.assignments.iter().any(|assignment| match assignment {
                    Assignment::Running { worker: id, .. }
                    | Assignment::Finished { worker: id, .. } => *id == worker,
                    Assignment::Offered(_) | Assignment::Local => false,
                });
                if ordinal != current || expires >= due || occupied {
                    return Ok(MutationResult::Rejected(false));
                }
                let count = paths.len();
                job.assign(context, &key, |slots| {
                    slots[slot] = Assignment::Running {
                        worker,
                        count,
                        expires,
                    }
                })?;
            }
            Update::Withdraw { ordinal } => {
                if ordinal != current
                    || !job
                        .assignments
                        .iter()
                        .any(|a| matches!(a, Assignment::Offered(_)))
                {
                    return Ok(MutationResult::Rejected(false));
                }
                // Close all unclaimed slots in one transition. Keep their
                // positions so later completions cannot shift shard order.
                job.assign(context, &key, |slots| {
                    for slot in slots {
                        if matches!(slot, Assignment::Offered(_)) {
                            *slot = Assignment::Local
                        }
                    }
                })?;
                return Ok(MutationResult::Success(
                    job.assignments
                        .iter()
                        .all(|s| matches!(s, Assignment::Local)),
                ));
            }
            Update::Finish {
                ordinal,
                worker,
                artifacts,
            } => {
                let Some(slot) = job
                    .assignments
                    .iter_mut()
                    .find(|a| matches!(a, Assignment::Running { worker: id, .. } if *id == worker))
                else {
                    return Ok(MutationResult::Rejected(false));
                };
                if ordinal != current
                    || !matches!(slot, Assignment::Running { expires, count, .. }
                        if *expires > context.now_ms() && (artifacts.is_empty() || artifacts.len() == *count))
                {
                    return Ok(MutationResult::Rejected(false));
                }
                *slot = Assignment::Finished { worker, artifacts };
                context.put_document(&key, &job)?;
            }
            Update::Renew => {
                let expiry = deadline(context, LEASE_MS)?;
                let expiry = job
                    .ticket
                    .as_ref()
                    .map_or(expiry, |ticket| expiry.min(ticket.work_until()));
                job.save(context, &key, State::Leased(expiry))?
            }
            Update::Yield(progress) => {
                // Only newly sealed pages justify a clean handoff. Reclaiming
                // unchanged work must still consume the consecutive retry budget.
                if job.progress != Some(progress)
                    || progress.pages <= job.claimed_pages
                    || progress.shards >= progress.total_shards
                {
                    return Err(Error::Invalid(
                        "Dataset handoff requires new unfinished progress",
                    ));
                }
                job.retry_floor = job.attempt;
                job.save(context, &key, State::Queued(context.now_ms()))?;
            }
            Update::Publish(receipt) => {
                if matches!(
                    receipt,
                    Receipt::Sharded { .. } | Receipt::Columnar { .. } | Receipt::Search { .. }
                ) {
                    return Err(Error::Invalid(
                        "Dataset shard publication requires checkpoints",
                    ));
                }
                job.complete(context, &key, receipt)?;
            }
            Update::Checkpoint {
                total_shards,
                ordinal,
                page,
            } => {
                let mut progress = job.progress.unwrap_or(Progress::new(total_shards)?);
                if progress.total_shards != total_shards || ordinal > progress.pages {
                    return Err(Error::Invalid(
                        "Dataset checkpoint does not match the preparation plan",
                    ));
                }
                let document = checkpoint_key(&key, ordinal);
                if ordinal < progress.pages {
                    if context.document::<CheckpointPage>(&document)?.as_ref() != Some(&page) {
                        return Err(Error::Invalid(
                            "Dataset checkpoint conflicts with the recorded page",
                        ));
                    }
                    return Ok(MutationResult::Rejected(true));
                }
                if job.assignments.iter().any(|a| {
                    matches!(a, Assignment::Offered(_))
                        || matches!(a,Assignment::Running{expires,..} if *expires>context.now_ms())
                }) {
                    return Err(Error::Invalid("Dataset worker still active"));
                }
                job.assignments.clear();
                progress.append(&page)?;
                // A worker can consume several work tickets on a large revision.
                // Only advancing the durable cursor resets the consecutive failure count.
                job.retry_floor = job.attempt.saturating_sub(1);
                job.progress = Some(progress);
                context.put_document(&document, &page)?;
                context.put_document(&key, &job)?;
            }
            Update::PublishSearch { progress, root } => {
                let mut source = job.target.clone();
                if source.split.search.take().is_none()
                    || job.writer.is_none()
                    || job.progress != Some(progress)
                    || progress.shards != progress.total_shards
                    || progress.rows == 0
                    || root.bytes == 0
                {
                    return Err(Error::Invalid("Dataset search has incomplete coverage"));
                }
                // Move the reader pointer only in the transaction that fences this lease.
                context.put_document(&format!("{}/search", source.key()?), &job_id(&key)?)?;
                job.complete(
                    context,
                    &key,
                    Receipt::Search {
                        rows: progress.rows,
                        root,
                    },
                )?;
            }
            Update::PublishColumnar {
                progress,
                root,
                native,
            } => {
                if job.progress != Some(progress)
                    || native.len() != progress.total_shards as usize
                    || progress.shards != progress.total_shards
                    || root.bytes == 0
                {
                    return Err(Error::Invalid("Dataset index has incomplete checkpoints"));
                }
                job.complete(
                    context,
                    &key,
                    Receipt::Columnar {
                        native,
                        rows: progress.rows,
                        root,
                    },
                )?;
            }
            Update::PublishSharded {
                progress,
                root,
                equality,
            } => {
                if job.progress != Some(progress)
                    || progress.shards != progress.total_shards
                    || root.bytes == 0
                {
                    return Err(Error::Invalid(
                        "Dataset shard publication has incomplete checkpoints",
                    ));
                }
                job.complete(
                    context,
                    &key,
                    Receipt::Sharded {
                        rows: progress.rows,
                        root,
                        equality,
                    },
                )?;
            }
            Update::Retry if job.run_attempt() >= MAX_ATTEMPTS => {
                job.complete(context, &key, exhausted())?
            }
            Update::Retry => {
                let delay = (1_i64 << job.run_attempt()) * 5_000;
                job.save(context, &key, State::Queued(deadline(context, delay)?))?;
            }
        }
        Ok(MutationResult::Success(true))
    }
}

fn deadline(context: &Transaction<'_>, delay: i64) -> Result<i64> {
    context
        .now_ms()
        .checked_add(delay)
        .ok_or(Error::Invalid("Dataset job deadline overflowed"))
}

fn exhausted() -> Receipt {
    Receipt::Failed {
        message: "Dataset preparation exhausted its retry limit".into(),
    }
}

#[cfg(test)]
#[path = "dataset_jobs_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) use tests::{ExpireLease, RetireReceipt};
