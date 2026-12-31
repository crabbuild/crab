//! Time-limited retry bindings and concurrent, independently fenced SQL attempts.
use crab_coordination::read_retention::ReadRetentionRevision;
use crab_server_sql_protocol::{MAP_BYTES, MAX_SLOTS};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, Mutation, MutationResult, Read, Transaction, iceberg_history as history,
    iceberg_queue as queue, iceberg_wakes,
};
use crate::{
    auth::Identity,
    cells::{Error, Result},
};

const RETRY_MS: i64 = 15 * 60_000;
const LEASE_MS: i64 = 90_000;
pub(crate) const MAX_ACTIVE: usize = 4;
// Keep each encoded chunk below the 128 KiB Cell document ceiling.
// Four 256 KiB base64 results and metadata fit one 2 MiB read reply.
const CHUNK: usize = 96 * 1024;
pub(crate) const MAX_PART: usize = 256 * 1024;

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub request: Uuid,
    pub lease: Uuid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Job {
    #[serde(default)]
    pub background: bool,
    // Paged slots hold sorted runs for one stage or disjoint reducers for two.
    #[serde(default)]
    pub paged: bool,
    pub actor: Identity,
    pub ownership: u32,
    pub placement: u64,
    pub request: String,
    pub commit: String,
    pub partitions: usize,
    pub exchange: Option<String>,
    pub fingerprint: String,
    // Only digests enter the Cell. The authorized coordinator can regenerate
    // each assignment from the pinned snapshot after a takeover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<String>,
}

impl Job {
    pub(crate) fn ordered(&self) -> bool {
        self.paged && self.exchange.is_none()
    }

    pub(crate) fn chunk_limit(&self) -> usize {
        // Reuse the 16-slot receipt and storage envelope. Narrow sorts
        // can use spare chunks without enlarging exchange reducer output.
        if self.ordered() {
            REDUCE_CHUNKS * MAX_SLOTS / self.partitions
        } else {
            REDUCE_CHUNKS
        }
    }

    pub(crate) fn part_limit(&self) -> usize {
        // Preserve the 1 MiB raw stage read budget at every width.
        MAX_PART.min((1 << 20) / self.partitions)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Block {
    pub len: usize,
    pub digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Spill {
    Map { id: Uuid, blocks: Vec<Block> },
    Reduced(Vec<(Uuid, Block)>),
}

const REDUCE_CHUNKS: usize = 8;
pub(crate) const REDUCE_BYTES: usize = 8 << 20;

#[derive(Serialize, Deserialize)]
pub(crate) struct Part {
    pub reduced: Vec<(Uuid, Block)>,
    pub external: Option<(Uuid, u64, Block)>,
    pub data: String,
    pub bytes: usize,
    pub metrics: String,
}

#[derive(Serialize, Deserialize)]
enum Payload {
    External(Spill),
    Inline(Vec<String>),
    Chunks(Vec<usize>),
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    payload: Payload,
    bytes: usize,
    metrics: String,
}

#[derive(Serialize, Deserialize)]
struct Work {
    job: Job,
    slots: Vec<Option<Receipt>>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Action {
    Enqueue {
        share: crate::cells::directory::sql_quota::Share,
        digest: String,
        commit: String,
        submission: history::Submission,
        account: [u8; 32],
    },
    Admit,
    ReserveOutput {
        part: usize,
        bytes: usize,
    },
    RemovedOutput {
        part: usize,
        run: Uuid,
    },
    EditHistory {
        owner: String,
        favorite: Option<bool>,
    },
    StageResult {
        start: usize,
        blocks: Vec<String>,
    },
    Begin {
        digest: String,
        commit: Option<String>,
        submission: history::Submission,
    },
    Finish {
        done: history::Completion,
        defer: bool,
    },
    Claim {
        digest: String,
        commit: Option<String>,
    },
    Start(Job),
    Renew,
    RenewReader {
        previous: ReadRetentionRevision,
        next: ReadRetentionRevision,
    },
    Complete {
        spill: Option<Spill>,
        slot: usize,
        buckets: Vec<String>,
        metrics: String,
    },
    Resume,
    Defer,
    Seal,
    Release,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Input {
    pub attempt: Attempt,
    pub action: Action,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Outcome {
    Reserved(Uuid),
    QueueFull,
    OutputFull,
    Restart {
        scope: Restart,
        commit: String,
        statement: String,
        remaining_ms: u64,
    },
    Existing(Uuid),
    Unresolved,
    Claimed(Option<String>),
    Resumed(Job),
    RecoverBackground(Job),
    Accepted,
    Reclaim(Vec<Uuid>),
    ReleaseReader(ReaderClaim, Vec<Uuid>),
    Conflict,
    Expired,
    Busy,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Binding {
    request: Uuid,
    digest: String,
    commit: Option<String>,
    expires: i64,
    background: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReaderClaim {
    pub owner: String,
    pub revision: ReadRetentionRevision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Restart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<ReaderClaim>,
    pub actor: Identity,
    pub ownership: u32,
    pub placement: u64,
}

#[derive(Serialize, Deserialize)]
struct Local {
    scope: Restart,
    deadline: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reader: Option<ReaderClaim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<Local>,
    binding: Option<Binding>,
    active: Option<(Attempt, i64)>,
    work: Option<Work>,
    sealed: Option<Uuid>,
}

fn key(request: Uuid, slot: usize, bucket: usize, chunk: usize) -> String {
    format!("iceberg-query/{request}/{slot}/{bucket}/{chunk}")
}

impl Ledger {
    fn retained(&self, request: Uuid, now: i64) -> bool {
        self.binding
            .iter()
            .any(|b| b.request == request && b.expires > now)
    }

    fn wake(&self) -> Option<(Uuid, i64)> {
        if self.work.is_none() && self.local.is_none() {
            return None;
        }
        if let Some((attempt, until)) = self.active {
            return Some((attempt.request, until));
        }
        self.sealed
            .map(|id| (id, self.binding.as_ref().map_or(0, |b| b.expires)))
    }

    // A higher Cell owner epoch permits takeover only for resumable work.
    // The observation is tentative until Resume atomically installs a new
    // attempt. A stale worker can never publish under its successor's lease.
    fn observe_owner(&mut self, epoch: u64, now: i64) {
        if self.coordinator_epoch.is_some_and(|old| old < epoch)
            && (self.work.is_some() || self.local.is_some())
            && let Some((_, until)) = &mut self.active
        {
            *until = (*until).min(now);
        }
    }

    fn due(&self, now: i64) -> Option<Uuid> {
        self.wake().filter(|(_, at)| *at <= now).map(|(id, _)| id)
    }

    fn apply(&mut self, now: i64, attempt: Attempt, action: Action) -> Outcome {
        let live = self.active.filter(|(_, until)| *until > now);
        let request = attempt.request;
        if matches!(&action, Action::Resume) {
            if self.due(now) != Some(request) {
                return Outcome::Expired;
            }
            // Reclaim abandoned chunks even if no client requests this
            // repository again. An expired ID must never start new reads.
            if !self.recoverable(request, now) {
                self.local = None;
                self.active = None;
                self.sealed = None;
                self.work = None;
                return Outcome::Accepted;
            }
            if self.local.is_some() {
                self.active = Some((attempt, now + LEASE_MS));
                return Outcome::Claimed(self.binding.as_ref().and_then(|b| b.commit.clone()));
            }
            let Some(work) = &self.work else {
                return Outcome::Expired;
            };
            self.active = Some((attempt, now + LEASE_MS));
            return Outcome::Resumed(work.job.clone());
        }
        if let Action::Claim { digest, commit } = action {
            // Time-bound IDs let us drop old bindings without letting a late
            // replay resolve the same branch again as a fresh request.
            let Some(timestamp) = request
                .get_timestamp()
                .filter(|_| request.get_version_num() == 7)
            else {
                return Outcome::Expired;
            };
            let (seconds, nanos) = timestamp.to_unix();
            let issued = seconds as i64 * 1000 + i64::from(nanos / 1_000_000);
            if issued > now + 30_000 || issued + RETRY_MS <= now {
                return Outcome::Expired;
            }
            if live.is_some() {
                return Outcome::Busy;
            }
            let commit = if let Some(binding) = self.binding.as_mut() {
                if binding.request != request || binding.digest != digest {
                    return Outcome::Conflict;
                }
                // A retry may observe a moved or missing branch. The first
                // successful resolution always wins, even after lease loss.
                if binding.commit.is_none() {
                    binding.commit = commit;
                }
                binding.commit.clone()
            } else {
                self.binding = Some(Binding {
                    request,
                    digest,
                    commit: commit.clone(),
                    expires: issued + RETRY_MS,
                    background: None,
                });
                commit
            };
            let resume = self.due(now) == Some(request) || self.sealed == Some(request);
            self.active = Some((attempt, now + LEASE_MS));
            self.sealed = None;
            if resume && let Some(work) = &self.work {
                return Outcome::Resumed(work.job.clone());
            }
            self.work = None;
            return Outcome::Claimed(commit);
        }
        if live.map(|(owner, _)| owner) != Some(attempt) {
            return Outcome::Expired;
        }
        match action {
            Action::Renew => {
                let Some(binding) = self
                    .binding
                    .as_ref()
                    .filter(|b| b.background.is_some() && b.expires > now)
                else {
                    return Outcome::Expired;
                };
                self.active = Some((attempt, (now + LEASE_MS).min(binding.expires + LEASE_MS)));
            }
            Action::Start(job)
                if self.work.is_none()
                    && (!job.paged || job.background)
                    && (2..=MAX_SLOTS).contains(&job.partitions)
                    && (job.pages.is_empty()
                        || (job.pages.len() == job.partitions
                            && job.pages.iter().all(|p| p.len() == 64)))
                    && job.request.len() <= 24 * 1024
                    && job.fingerprint.len() == 64
                    && job.exchange.as_ref().is_none_or(|hash| hash.len() == 64)
                    && self.binding.iter().any(|b| {
                        b.background.is_some() == job.background
                            && b.request == request
                            && b.commit.as_ref() == Some(&job.commit)
                    }) =>
            {
                let count = job.partitions * if job.exchange.is_some() { 2 } else { 1 };
                // After registration only the fingerprinted plan can resume.
                self.local = None;
                self.work = Some(Work {
                    job,
                    slots: (0..count).map(|_| None).collect(),
                });
            }
            Action::Seal
                if self
                    .work
                    .as_ref()
                    .is_some_and(|w| w.slots.iter().all(Option::is_some)) =>
            {
                // A recovered result stays available for the next authenticated
                // retry. A new job may reclaim these bounded scratch slots.
                self.sealed = Some(request);
                self.active = None;
            }
            // A healthy owner can relinquish after a transient failure instead
            // of waiting for crash detection. Expiry fences its late workers.
            Action::Defer if self.work.is_some() || self.local.is_some() => {
                self.active = Some((attempt, now));
            }
            Action::Release | Action::Defer => {
                self.active = None;
                self.work = None;
            }
            _ => return Outcome::Conflict,
        }
        Outcome::Accepted
    }

    fn complete(
        &mut self,
        cx: &Transaction<'_>,
        attempt: Attempt,
        slot: usize,
        buckets: Vec<String>,
        spill: Option<Spill>,
        metrics: String,
    ) -> Result<MutationResult<Outcome>> {
        if !matches!(self.active,Some((owner,until)) if owner==attempt && until>cx.now_ms()) {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        }
        let Some(work) = self.work.as_mut() else {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        };
        let n = work.job.partitions;
        let width = if work.job.exchange.is_some() && slot < n {
            n
        } else {
            1
        };
        let max_part = work.job.part_limit();
        let wide = max_part < MAX_PART;
        if slot >= work.slots.len()
            || metrics.len() > if wide { 2048 } else { 4096 }
            || match &spill {
                Some(Spill::Reduced(chunks)) => {
                    !work.job.paged
                        || (slot < n && !work.job.ordered())
                        || !buckets.is_empty()
                        || !(1..=work.job.chunk_limit()).contains(&chunks.len())
                        || chunks
                            .iter()
                            .any(|(_, b)| !(9..=REDUCE_BYTES).contains(&b.len))
                }
                Some(Spill::Map { blocks, .. }) => {
                    width == 1
                        || !buckets.is_empty()
                        || blocks.len() != width
                        || blocks.iter().any(|b| !(5..=MAP_BYTES + 4).contains(&b.len))
                        || blocks.iter().map(|b| b.len - 4).sum::<usize>() > MAP_BYTES
                }
                None => buckets.len() != width,
            }
            || buckets.iter().any(|b| {
                b.len() < 4
                    || !b.len().is_multiple_of(4)
                    || !b.is_ascii()
                    || b.len() > max_part.div_ceil(3) * 4
            })
            || slot >= n && work.slots[..n].iter().any(Option::is_none)
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        // First accepted result wins even on an ambiguous peer acknowledgement.
        if work.slots[slot].is_some() {
            return Ok(MutationResult::Success(Outcome::Accepted));
        }
        let mut bytes = 0;
        for data in &buckets {
            let size = data.len() / 4 * 3 - (data.len() - data.trim_end_matches('=').len()).min(2);
            if size > max_part {
                return Ok(MutationResult::Rejected(Outcome::Conflict));
            }
            bytes += size;
        }
        // Bound inline payloads to 24 KiB across all slots. Small Arrow
        // results need no extra chunk documents on completion, read or release.
        let inline = (24 * 1024 / work.slots.len()).min(3 * 1024);
        let payload = if let Some(spill) = spill {
            bytes = match &spill {
                Spill::Map { blocks, .. } => blocks.iter().map(|b| b.len).sum(),
                Spill::Reduced(chunks) => chunks.iter().map(|(_, b)| b.len).sum(),
            };
            Payload::External(spill)
        } else if buckets.iter().map(String::len).sum::<usize>() <= inline {
            Payload::Inline(buckets)
        } else {
            let mut chunks = Vec::with_capacity(width);
            for (bucket, data) in buckets.into_iter().enumerate() {
                chunks.push(data.len().div_ceil(CHUNK));
                for i in 0..data.len().div_ceil(CHUNK) {
                    let range = i * CHUNK..((i + 1) * CHUNK).min(data.len());
                    cx.put_document(
                        &key(attempt.request, slot, bucket, i),
                        &data[range].to_owned(),
                    )?;
                }
            }
            Payload::Chunks(chunks)
        };
        work.slots[slot] = Some(Receipt {
            payload,
            metrics,
            bytes,
        });
        cx.put_document(&live(attempt.request), self)?;
        Ok(MutationResult::Success(Outcome::Accepted))
    }

    fn spills(&self) -> Vec<Uuid> {
        self.work
            .iter()
            .flat_map(|work| work.slots.iter().flatten())
            .flat_map(|slot| match &slot.payload {
                Payload::External(Spill::Map { id, .. }) => vec![*id],
                Payload::External(Spill::Reduced(chunks)) => {
                    chunks.iter().map(|(id, _)| *id).collect()
                }
                _ => Vec::new(),
            })
            .collect()
    }

    fn clear_chunks(&self, cx: &Transaction<'_>) -> Result<()> {
        let Some(work) = &self.work else {
            return Ok(());
        };
        let request = self.binding.as_ref().ok_or(Error::Unavailable)?.request;
        for (i, slot) in work.slots.iter().enumerate() {
            if let Some(Receipt {
                payload: Payload::Chunks(counts),
                ..
            }) = slot
            {
                for (b, count) in counts.iter().enumerate() {
                    for c in 0..*count {
                        cx.delete_document(&key(request, i, b, c))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn recoverable(&self, request: Uuid, now: i64) -> bool {
        self.retained(request, now)
            && (self.work.is_some() || self.local.as_ref().is_some_and(|job| job.deadline > now))
    }

    fn available(&self, now: i64) -> bool {
        self.active
            .is_none_or(|(a, until)| until <= now && !self.recoverable(a.request, now))
    }
}

// UUIDv7 sorts by issuance, so a bounded prefix read finds the oldest
// retry pins without loading all unexpired requests on every admission.
const BINDINGS: &str = "iceberg-query/pin/";
const LIVE: &str = "iceberg-query/live/";

// The SDK uses an exclusive key bound. All UUIDv7 suffixes at the
// expiry millisecond sort before the first ID of the next millisecond.
fn pin_sweep_end(now: i64) -> String {
    let first_live = (now - RETRY_MS + 1).max(0) as u64;
    let id = uuid::Builder::from_unix_timestamp_millis(first_live, &[0; 10]).into_uuid();
    format!("{BINDINGS}{id}")
}

fn live(request: Uuid) -> String {
    format!("{LIVE}{request}")
}

// The caller has authorized the stable run ID in the same transaction.
// Fence even a deferred lease, which cannot issue a normal owner release.
pub(super) fn cancel(cx: &Transaction<'_>, run: &history::IcebergRun) -> Result<(Uuid, Outcome)> {
    if run.state == history::State::Queued {
        let attempt = Attempt {
            request: run.request_id,
            lease: run.id,
        };
        let ledger = cx
            .document::<Ledger>(&queue::key(run.request_id))?
            .ok_or(Error::Unavailable)?;
        if !queue::remove(cx, attempt, true)? {
            return Err(Error::Unavailable);
        }
        return Ok((run.id, reclaimed(ledger.reader, Vec::new())));
    }
    let id = live(run.request_id);
    let ledger = cx.document::<Ledger>(&id)?.ok_or(Error::Unavailable)?;
    if ledger.binding.as_ref().and_then(|b| b.background) != Some(run.id) {
        return Err(Error::Unavailable);
    }
    let (attempt, _) = ledger.active.ok_or(Error::Unavailable)?;
    ledger.clear_chunks(cx)?;
    cx.delete_document(&id)?;
    iceberg_wakes::update(cx, run.request_id, None)?;
    let spills = ledger.spills();
    Ok((attempt.lease, reclaimed(ledger.reader, spills)))
}

fn reclaimed(reader: Option<ReaderClaim>, spills: Vec<Uuid>) -> Outcome {
    match reader {
        Some(reader) => Outcome::ReleaseReader(reader, spills),
        None if !spills.is_empty() => Outcome::Reclaim(spills),
        None => Outcome::Accepted,
    }
}

#[derive(Default)]
pub(super) struct Activity {
    pub running: usize,
    pub recovering: usize,
    pub due: Option<Uuid>,
}

pub(super) fn activity(cx: &Transaction<'_>) -> Result<Activity> {
    let now = cx.now_ms();
    let mut result = Activity::default();
    let mut oldest = None;
    for (_, mut ledger) in cx.documents_after::<Ledger>(LIVE, None, MAX_ACTIVE)? {
        ledger.observe_owner(cx.owner_epoch()?, now);
        if let Some(id) = ledger.due(now) {
            let due = (ledger.active.map_or(0, |(_, until)| until), id);
            oldest = Some(oldest.map_or(due, |prior| due.min(prior)));
            if ledger.active.is_some() && ledger.recoverable(id, now) {
                result.recovering += 1;
            }
        } else if ledger.active.is_some_and(|(_, until)| until > now) {
            result.running += 1;
        }
    }
    result.due = oldest.map(|(_, id)| id);
    Ok(result)
}

pub(crate) struct Admission;

impl Read for Admission {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 535;
    type Input = (Uuid, String, [u8; 32]);
    type Output = Outcome;

    fn execute(
        cx: &mut Transaction<'_>,
        (request, digest, account): Self::Input,
    ) -> Result<Outcome> {
        if let Some(old) = cx.document::<Binding>(&format!("{BINDINGS}{request}"))? {
            return Ok(if old.expires <= cx.now_ms() {
                Outcome::Expired
            } else if old.digest == digest
                && let Some(id) = old.background
            {
                Outcome::Existing(id)
            } else {
                Outcome::Conflict
            });
        }
        Ok(if queue::full(cx, account)? {
            Outcome::QueueFull
        } else {
            Outcome::Accepted
        })
    }
}

pub(crate) struct Reader;

impl Read for Reader {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 530;
    type Input = Attempt;
    type Output = Option<ReaderClaim>;

    fn execute(cx: &mut Transaction<'_>, attempt: Attempt) -> Result<Self::Output> {
        let ledger = cx
            .document::<Ledger>(&live(attempt.request))?
            .ok_or(Error::Unavailable)?;
        if !ledger
            .active
            .is_some_and(|(active, until)| active == attempt && until > cx.now_ms())
        {
            return Err(Error::Unavailable);
        }
        Ok(ledger.reader)
    }
}

pub(crate) struct Inspect;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Select {
    Task(usize),
    Stage(usize),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Stage {
    pub job: Job,
    pub parts: Vec<Option<Part>>,
}

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 523;
    type Input = (Attempt, Select);
    type Output = Option<Stage>;

    fn execute(cx: &mut Transaction<'_>, (attempt, select): Self::Input) -> Result<Self::Output> {
        let Some(work) = cx
            .document::<Ledger>(&live(attempt.request))?
            .filter(|l| matches!(l.active,Some((a,until)) if a==attempt && until>cx.now_ms()))
            .and_then(|l| l.work)
        else {
            return Ok(None);
        };
        let n = work.job.partitions;
        let (stage, bucket) = match select {
            Select::Task(slot) if slot < n => {
                return Ok(Some(Stage {
                    job: work.job,
                    parts: Vec::new(),
                }));
            }
            Select::Task(slot) if slot < work.slots.len() => (0, slot - n),
            Select::Stage(s) if s < work.slots.len() / n => (s, 0),
            _ => return Ok(None),
        };
        // The coordinator owns bucket zero. Return it with the map barrier,
        // just as peers get their own bucket with the task description.
        let mut parts = Vec::with_capacity(n);
        for (i, receipt) in work.slots.into_iter().enumerate().skip(stage * n).take(n) {
            let Some(receipt) = receipt else {
                parts.push(None);
                continue;
            };
            let mut data = String::new();
            let mut external = None;
            let mut reduced = Vec::new();
            match receipt.payload {
                Payload::External(Spill::Reduced(chunks)) => reduced = chunks,
                Payload::External(Spill::Map { id, blocks }) => {
                    let mut blocks = blocks.into_iter();
                    let offset = blocks.by_ref().take(bucket).map(|b| b.len as u64).sum();
                    external = Some((id, offset, blocks.next().ok_or(Error::Unavailable)?));
                }
                Payload::Inline(values) => {
                    data = values.into_iter().nth(bucket).ok_or(Error::Unavailable)?
                }
                Payload::Chunks(counts) => {
                    for c in 0..*counts.get(bucket).ok_or(Error::Unavailable)? {
                        data.push_str(
                            &cx.document::<String>(&key(attempt.request, i, bucket, c))?
                                .ok_or(Error::Unavailable)?,
                        );
                    }
                }
            }
            parts.push(Some(Part {
                reduced,
                external,
                data,
                bytes: receipt.bytes,
                metrics: receipt.metrics,
            }));
        }
        Ok(Some(Stage {
            job: work.job,
            parts,
        }))
    }
}

pub(crate) struct Change;

struct Batch {
    history: history::Page,
    active: Option<Vec<(String, Ledger)>>,
    prune: usize,
}

// Admission and takeover must apply the same eviction policy. Never evict
// a recoverable attempt to accelerate a waiter.
fn make_room(cx: &Transaction<'_>, active: &mut Vec<(String, Ledger)>) -> Result<bool> {
    if active.len() < MAX_ACTIVE {
        return Ok(true);
    }
    let Some((index, _)) = active
        .iter()
        .enumerate()
        .filter(|(_, (_, l))| l.available(cx.now_ms()))
        .min_by_key(|(_, (_, l))| l.work.is_some())
    else {
        return Ok(false);
    };
    let (old, stale) = active.remove(index);
    stale.clear_chunks(cx)?;
    if let Some((id, _)) = stale.wake() {
        iceberg_wakes::update(cx, id, None)?;
    }
    cx.delete_document(&old)?;
    Ok(true)
}

fn claim(
    batch: &mut Batch,
    cx: &Transaction<'_>,
    attempt: Attempt,
    action: Action,
) -> Result<MutationResult<Outcome>> {
    let now = cx.now_ms();
    let request = attempt.request;
    let pin = format!("{BINDINGS}{request}");
    let previous = cx.document::<Binding>(&pin)?;
    let (action, waiting) = match action {
        Action::Enqueue {
            share,
            digest,
            commit,
            submission,
            account,
        } => {
            if !submission.background
                || submission.restart.is_none()
                || submission.statement.is_none()
                || submission.comparison.is_some()
            {
                return Err(Error::Invalid("Missing recoverable SQL input"));
            }
            (
                Action::Begin {
                    digest,
                    commit: Some(commit),
                    submission,
                },
                Some((account, share)),
            )
        }
        other => (other, None),
    };
    let (action, submission) = if let Action::Begin {
        digest,
        commit,
        submission,
    } = action
    {
        if let Some(old) = &previous
            && let Some(id) = old.background
        {
            // A lost acknowledgement must never create a second background run,
            // including after the bounded result history has rolled over.
            return Ok(MutationResult::Rejected(if old.expires <= now {
                Outcome::Expired
            } else if old.digest == digest && submission.background {
                Outcome::Existing(id)
            } else {
                Outcome::Conflict
            }));
        }
        if submission.background && commit.is_none() {
            return Ok(MutationResult::Rejected(Outcome::Unresolved));
        }
        (Action::Claim { digest, commit }, Some(submission))
    } else {
        (action, None)
    };
    // Reuse only the preceding accepted claim's exact transaction view.
    // A rejection drops the scratch copy, including any tentative edits.
    let mut active = match batch.active.take() {
        Some(active) => active,
        None => cx.documents_after::<Ledger>(LIVE, None, MAX_ACTIVE)?,
    };
    let id = live(request);
    let mut ledger = if let Some(i) = active.iter().position(|(key, _)| *key == id) {
        active.remove(i).1
    } else {
        Ledger {
            binding: previous.clone(),
            ..Ledger::default()
        }
    };
    let outcome = ledger.apply(now, attempt, action);
    if !matches!(outcome, Outcome::Claimed(_) | Outcome::Resumed(_)) {
        return Ok(MutationResult::Rejected(outcome));
    }
    if let Some((account, share)) = waiting {
        let expires = ledger.binding.as_ref().ok_or(Error::Unavailable)?.expires;
        if !queue::enqueue(
            cx,
            attempt,
            account,
            expires.min(now + queue::WAIT_MS),
            share,
        )? {
            return Ok(MutationResult::Rejected(Outcome::QueueFull));
        }
    } else if !make_room(cx, &mut active)? {
        return Ok(MutationResult::Rejected(Outcome::Busy));
    }
    let binding = ledger.binding.as_mut().ok_or(Error::Unavailable)?;
    if let Some(mut submission) = submission {
        if submission.background {
            binding.background = Some(attempt.lease);
            // Only opt-in SQL is retained for a local restart. Share the
            // statement document with history instead of storing a second copy.
            if submission.statement.is_some()
                && let Some(mut scope) = submission.restart.take()
            {
                let budget = crab_server_sql_protocol::BACKGROUND_SECONDS as i64 * 1000;
                ledger.reader = scope.reader.take();
                ledger.local = Some(Local {
                    scope,
                    deadline: binding.expires.min(now + budget),
                });
            }
        }
        batch.history.begin(
            cx,
            attempt,
            submission,
            waiting.is_some(),
            binding.commit.clone(),
            ledger.local.as_ref().map_or(now, |job| job.deadline) + LEASE_MS,
        )?;
    }
    if previous.as_ref() != Some(&*binding) {
        // One bounded sweep per command. Cell time is fixed throughout
        // the transaction and a newly admitted UUID cannot be expired.
        if batch.prune > 0 {
            for (key, old) in
                cx.oldest_before::<Binding>(BINDINGS, pin_sweep_end(now), batch.prune)?
            {
                if old.expires > now {
                    break;
                }
                cx.delete_document(&key)?;
            }
            batch.prune = 0;
        }
        cx.put_document(&pin, binding)?;
    }
    if waiting.is_some() {
        ledger.active = Some((attempt, now));
        cx.put_document(&queue::key(request), &ledger)?;
        return Ok(MutationResult::Success(outcome));
    }
    ledger.coordinator_epoch = Some(cx.owner_epoch()?);
    if let Some((request, at)) = ledger.wake() {
        iceberg_wakes::update(cx, request, Some(at))?;
    }
    cx.put_document(&id, &ledger)?;
    let index = active.partition_point(|(key, _)| key < &id);
    active.insert(index, (id, ledger));
    batch.active = Some(active);
    Ok(MutationResult::Success(outcome))
}

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 523;
    type Input = Vec<Input>;
    type Output = Vec<Outcome>;

    fn execute(
        cx: &mut Transaction<'_>,
        inputs: Vec<Input>,
    ) -> Result<MutationResult<Vec<Outcome>>> {
        if inputs.is_empty() || inputs.len() > MAX_ACTIVE {
            return Err(Error::Invalid("Invalid query batch size"));
        }
        let shared = inputs.len() > 1;
        let mut batch = Batch {
            history: history::Page::default(),
            active: None,
            prune: MAX_ACTIVE * inputs.len(),
        };
        let mut outcomes = Vec::with_capacity(inputs.len());
        let mut accepted = false;
        for input in inputs {
            let result = if matches!(
                input.action,
                Action::Claim { .. } | Action::Begin { .. } | Action::Enqueue { .. }
            ) {
                claim(&mut batch, cx, input.attempt, input.action)?
            } else {
                batch.active = None;
                change(cx, input, shared, &mut batch.history)?
            };
            match result {
                MutationResult::Success(outcome) => {
                    accepted = true;
                    outcomes.push(outcome);
                }
                MutationResult::Rejected(outcome) => outcomes.push(outcome),
            }
        }
        Ok(if accepted {
            batch.history.flush(cx)?;
            MutationResult::Success(outcomes)
        } else {
            MutationResult::Rejected(outcomes)
        })
    }
}

fn change(
    cx: &mut Transaction<'_>,
    input: Input,
    shared: bool,
    history: &mut history::Page,
) -> Result<MutationResult<Outcome>> {
    let Input { attempt, action } = input;
    if let Action::RemovedOutput { run, part } = action {
        super::iceberg_outputs::acknowledge(cx, run, attempt.lease, part)?;
        return Ok(MutationResult::Success(Outcome::Accepted));
    }
    if let Action::EditHistory { owner, favorite } = action {
        return Ok(if history.edit(cx, owner, attempt.lease, favorite)? {
            MutationResult::Success(Outcome::Accepted)
        } else {
            MutationResult::Rejected(Outcome::Conflict)
        });
    }
    let id = live(attempt.request);
    let now = cx.now_ms();
    let (mut ledger, action) = if matches!(action, Action::Admit) {
        let Some(mut waiting) = cx.document::<Ledger>(&queue::key(attempt.request))? else {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        };
        let mut active = cx.documents_after::<Ledger>(LIVE, None, MAX_ACTIVE)?;
        // Admit is sent individually. A failed promotion must roll back even
        // when a batched sibling succeeds, so isolate the tentative eviction.
        let admitted = cx.apply(|cx| {
            Ok(
                if make_room(cx, &mut active)? && queue::remove(cx, attempt, false)? {
                    MutationResult::Success(())
                } else {
                    MutationResult::Rejected(())
                },
            )
        })?;
        if matches!(admitted, MutationResult::Rejected(())) {
            return Ok(MutationResult::Rejected(Outcome::Busy));
        }
        let end = waiting.binding.as_ref().ok_or(Error::Unavailable)?.expires;
        let job = waiting.local.as_mut().ok_or(Error::Unavailable)?;
        job.deadline = end.min(now + crab_server_sql_protocol::BACKGROUND_SECONDS as i64 * 1000);
        history.leave_queue(cx, attempt.lease, Some(job.deadline + LEASE_MS))?;
        (waiting, Action::Resume)
    } else {
        let Some(ledger) = cx.document::<Ledger>(&id)? else {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        };
        (ledger, action)
    };
    if matches!(
        action,
        Action::ReserveOutput { .. } | Action::StageResult { .. }
    ) {
        if !matches!(ledger.active,Some((a,until)) if a==attempt && until>now) {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        }
        let run = ledger
            .binding
            .as_ref()
            .and_then(|b| b.background)
            .ok_or(Error::Unavailable)?;
        if let Action::StageResult { start, blocks } = action {
            history.stage(cx, run, start, blocks)?;
            return Ok(MutationResult::Success(Outcome::Accepted));
        }
        if let Action::ReserveOutput { bytes, part } = action {
            return Ok(
                if super::iceberg_outputs::reserve(cx, run, attempt.lease, part, bytes)? {
                    MutationResult::Success(Outcome::Reserved(run))
                } else {
                    MutationResult::Rejected(Outcome::OutputFull)
                },
            );
        }
    }
    let (action, completion) = if let Action::Finish { done, defer } = action {
        (
            if defer {
                Action::Defer
            } else {
                Action::Release
            },
            Some(done),
        )
    } else {
        (action, None)
    };
    // The provider CAS and Cell commit can each lose their reply. Never
    // adopt an observed sequence or extend a lease from a stale revision.
    let action = match action {
        Action::RenewReader { previous, next } => {
            let Some(reader) = ledger.reader.as_mut() else {
                return Ok(MutationResult::Rejected(Outcome::Expired));
            };
            if reader.revision != previous || previous == next {
                return Ok(MutationResult::Rejected(Outcome::Expired));
            }
            reader.revision = next;
            Action::Renew
        }
        Action::Renew if ledger.reader.is_some() => {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        }
        other => other,
    };
    if matches!(action, Action::Resume) {
        let epoch = cx.owner_epoch()?;
        ledger.observe_owner(epoch, now);
        ledger.coordinator_epoch = Some(epoch);
    }
    let cleanup = matches!(action, Action::Release)
        || matches!(action, Action::Defer) && ledger.work.is_none() && ledger.local.is_none()
        || matches!(action, Action::Resume) && !ledger.recoverable(attempt.request, now);
    if let Action::Complete {
        spill,
        slot,
        buckets,
        metrics,
    } = action
    {
        return ledger.complete(cx, attempt, slot, buckets, spill, metrics);
    }
    // Only distributed cleanup can stage writes before a domain rejection.
    // Keep its savepoint so a stale lease cannot delete a sibling's chunks.
    // Storage errors still abort the entire command.
    let isolate = shared && cleanup && ledger.work.is_some();
    let update = |cx: &Transaction<'_>| {
        if cleanup {
            ledger.clear_chunks(cx)?;
        }
        // Return private keys only after a fenced release. A deferred or
        // sealed attempt still needs its immutable blocks for recovery.
        let reclaim = if cleanup { ledger.spills() } else { Vec::new() };
        let registering = matches!(action, Action::Start(_))
            || matches!(action, Action::Renew) && ledger.work.is_none() && ledger.local.is_none();
        let previous = ledger.wake();
        let outcome = ledger.apply(now, attempt, action);
        if !matches!(
            outcome,
            Outcome::Resumed(_) | Outcome::Claimed(Some(_)) | Outcome::Accepted
        ) {
            return Ok(MutationResult::Rejected(outcome));
        }
        let background = ledger.binding.as_ref().and_then(|b| b.background);
        if registering
            && let Some(binding) = &ledger.binding
            && let Some(run) = background
        {
            // Keep the receipt through the last lease that can start inside the
            // retry window. An abandoned local attempt still expires in 90 s.
            let until = if ledger.work.is_some() {
                binding.expires
            } else {
                now
            };
            history.retain_for_recovery(cx, run, until + LEASE_MS)?;
        }
        let outcome = match outcome {
            Outcome::Claimed(Some(commit)) => {
                let job = ledger.local.as_ref().ok_or(Error::Unavailable)?;
                let run = background.ok_or(Error::Unavailable)?;
                let statement = cx
                    .document::<crate::iceberg::query::Request>(&history::statement_key(run))?
                    .ok_or(Error::Unavailable)?;
                Outcome::Restart {
                    scope: job.scope.clone(),
                    commit,
                    statement: serde_json::to_string(&statement)?,
                    remaining_ms: job.deadline.saturating_sub(now).max(0) as u64,
                }
            }
            Outcome::Resumed(job) if background.is_some() => Outcome::RecoverBackground(job),
            other => other,
        };
        if let Some(done) = completion {
            // The ledger has fenced the writer. A replacement coordinator delivers
            // to the original run ID even though it owns a different lease.
            let original = Attempt {
                lease: background.unwrap_or(attempt.lease),
                ..attempt
            };
            if done
                .object
                .as_ref()
                .is_some_and(|m| m.lease != attempt.lease || m.run != original.lease)
            {
                return Err(Error::Invalid("Wrong SQL output attempt"));
            }
            history.finish(cx, original, done)?;
        }
        let next = if cleanup { None } else { ledger.wake() };
        if previous != next {
            iceberg_wakes::update(cx, attempt.request, next.map(|(_, at)| at))?;
        }
        if cleanup {
            cx.delete_document(&id)?;
            return Ok(MutationResult::Success(reclaimed(ledger.reader, reclaim)));
        } else {
            cx.put_document(&id, &ledger)?;
        }
        Ok(MutationResult::Success(outcome))
    };
    if isolate {
        cx.apply(|cx| update(cx))
    } else {
        update(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_sweep_excludes_the_first_live_millisecond() {
        let issued = 1_800_000_000_000;
        let end = pin_sweep_end(issued + RETRY_MS);
        let key = |ms, suffix| {
            let id = uuid::Builder::from_unix_timestamp_millis(ms, &[suffix; 10]).into_uuid();
            format!("{BINDINGS}{id}")
        };
        assert!(key(issued as u64, 255) < end);
        assert_eq!(key(issued as u64 + 1, 0), end);
    }

    fn job() -> Job {
        Job {
            paged: false,
            background: false,
            actor: Identity {
                issuer: "test".into(),
                subject: "actor".into(),
                name: "Actor".into(),
            },
            ownership: 1,
            placement: 1,
            request: "{}".into(),
            commit: "a".into(),
            partitions: 2,
            exchange: None,
            pages: Vec::new(),
            fingerprint: "0".repeat(64),
        }
    }

    #[test]
    fn local_recovery_fences_late_owners_and_preserves_the_first_deadline() {
        let first = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let now = (first.request.as_u128() >> 80) as i64;
        let next = Attempt {
            lease: Uuid::now_v7(),
            ..first
        };
        let mut ledger = Ledger::default();
        ledger.apply(
            now,
            first,
            Action::Claim {
                digest: "d".into(),
                commit: Some("original".into()),
            },
        );
        ledger.binding.as_mut().unwrap().background = Some(first.lease);
        ledger.local = Some(Local {
            scope: Restart {
                reader: None,
                actor: job().actor,
                ownership: 1,
                placement: 1,
            },
            deadline: now + 2 * LEASE_MS,
        });
        let mut saved: Ledger =
            serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        let later = now + LEASE_MS;
        assert_eq!(saved.due(later - 1), None);
        assert_eq!(saved.due(later), Some(first.request));
        assert!(!saved.available(later));
        assert_eq!(
            saved.apply(later, next, Action::Resume),
            Outcome::Claimed(Some("original".into()))
        );
        assert_eq!(saved.apply(later, first, Action::Release), Outcome::Expired);
        let end = later + LEASE_MS;
        assert!(saved.available(end));
        assert_eq!(saved.apply(end, first, Action::Resume), Outcome::Accepted);
        assert_eq!(saved.due(end), None);
    }

    #[test]
    fn sort_width_shares_one_checkpoint_budget_without_expanding_reducers() {
        let mut plan = job();
        plan.paged = true;
        plan.exchange = None;
        for width in 2..=MAX_SLOTS {
            plan.partitions = width;
            assert!(plan.chunk_limit() * REDUCE_BYTES * width <= 1 << 30);
            assert!(plan.chunk_limit() >= 8);
        }
        plan.partitions = 2;
        assert_eq!(plan.chunk_limit(), 64);
        plan.exchange = Some("a".repeat(64));
        assert_eq!(plan.chunk_limit(), 8);
    }

    #[test]
    fn wide_plans_preserve_stage_limits_and_require_complete_page_sets() {
        let attempt = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let now = (attempt.request.as_u128() >> 80) as i64;
        let mut ledger = Ledger::default();
        let mut plan = job();
        ledger.apply(
            now,
            attempt,
            Action::Claim {
                digest: "d".into(),
                commit: Some(plan.commit.clone()),
            },
        );
        plan.partitions = MAX_SLOTS + 1;
        plan.exchange = Some("a".repeat(64));
        assert_eq!(
            ledger.apply(now, attempt, Action::Start(plan.clone())),
            Outcome::Conflict
        );
        plan.partitions = MAX_SLOTS;
        assert_eq!(plan.part_limit() * plan.partitions, 1 << 20);
        plan.pages = vec!["a".repeat(64)];
        assert_eq!(
            ledger.apply(now, attempt, Action::Start(plan.clone())),
            Outcome::Conflict
        );
        plan.pages = vec!["a".repeat(64); plan.partitions];
        assert_eq!(
            ledger.apply(now, attempt, Action::Start(plan)),
            Outcome::Accepted
        );
    }

    #[test]
    fn only_a_live_background_owner_can_extend_a_lease() {
        let owner = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let now = (owner.request.as_u128() >> 80) as i64;
        let mut ledger = Ledger::default();
        ledger.apply(
            now,
            owner,
            Action::Claim {
                digest: "d".into(),
                commit: Some("a".into()),
            },
        );
        assert_eq!(ledger.apply(now, owner, Action::Renew), Outcome::Expired);
        ledger.binding.as_mut().unwrap().background = Some(owner.lease);
        let later = now + LEASE_MS / 2;
        assert_eq!(ledger.apply(later, owner, Action::Renew), Outcome::Accepted);
        let stale = Attempt {
            lease: Uuid::now_v7(),
            ..owner
        };
        assert_eq!(
            ledger.apply(now + LEASE_MS, stale, Action::Renew),
            Outcome::Expired
        );
        assert_eq!(
            ledger.apply(later + LEASE_MS, owner, Action::Renew),
            Outcome::Expired
        );
    }

    #[test]
    fn only_a_newer_owner_can_resume_checkpoints_before_expiry() {
        let old = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let next = Attempt {
            lease: Uuid::now_v7(),
            ..old
        };
        let now = (old.request.as_u128() >> 80) as i64;
        let mut ledger = Ledger {
            coordinator_epoch: Some(8),
            ..Ledger::default()
        };
        let plan = job();
        ledger.apply(
            now,
            old,
            Action::Claim {
                digest: "d".into(),
                commit: Some(plan.commit.clone()),
            },
        );
        ledger.observe_owner(9, now + 1);
        assert_eq!(
            ledger.apply(now + 1, old, Action::Start(plan.clone())),
            Outcome::Accepted
        );
        let mut saved: Ledger =
            serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        for epoch in [7, 8] {
            saved.observe_owner(epoch, now + 2);
            assert_eq!(saved.apply(now + 2, next, Action::Resume), Outcome::Expired);
        }
        saved.observe_owner(9, now + 3);
        assert_eq!(saved.due(now + 3), Some(old.request));
        assert_eq!(
            saved.apply(now + 3, next, Action::Resume),
            Outcome::Resumed(plan)
        );
        assert_eq!(saved.apply(now + 4, old, Action::Release), Outcome::Expired);
    }

    #[test]
    fn recovery_fences_the_previous_owner_and_expires_sealed_outputs() {
        let original = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let now = (original.request.as_u128() >> 80) as i64;
        let successor = Attempt {
            lease: Uuid::now_v7(),
            ..original
        };
        let job = job();
        let mut ledger = Ledger::default();
        let claim = Action::Claim {
            digest: "digest".into(),
            commit: Some(job.commit.clone()),
        };
        assert_eq!(
            ledger.apply(now, original, claim),
            Outcome::Claimed(Some(job.commit.clone()))
        );
        assert_eq!(
            ledger.apply(now, original, Action::Start(job.clone())),
            Outcome::Accepted
        );
        assert_eq!(
            ledger.apply(now, successor, Action::Resume),
            Outcome::Expired
        );
        let later = now + LEASE_MS;
        assert_eq!(
            ledger.apply(later, successor, Action::Resume),
            Outcome::Resumed(job)
        );
        assert_eq!(
            ledger.apply(later, original, Action::Release),
            Outcome::Expired
        );
        assert_eq!(
            ledger.apply(later, successor, Action::Seal),
            Outcome::Conflict
        );
        for slot in &mut ledger.work.as_mut().unwrap().slots {
            *slot = Some(Receipt {
                payload: Payload::Chunks(vec![1]),
                bytes: 1,
                metrics: String::new(),
            });
        }
        assert_eq!(
            ledger.apply(later, successor, Action::Seal),
            Outcome::Accepted
        );
        assert_eq!(ledger.due(later), None);
        let end = now + RETRY_MS;
        assert_eq!(ledger.due(end), Some(original.request));
        assert_eq!(
            ledger.apply(end, original, Action::Resume),
            Outcome::Accepted
        );
        assert!(ledger.work.is_none());
    }

    #[test]
    fn transient_failures_yield_work_and_fence_late_releases() {
        let owner = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let next = Attempt {
            lease: Uuid::now_v7(),
            ..owner
        };
        let now = (owner.request.as_u128() >> 80) as i64;
        let mut ledger = Ledger::default();
        let job = job();
        let claim = Action::Claim {
            digest: "d".into(),
            commit: Some(job.commit.clone()),
        };
        assert!(matches!(
            ledger.apply(now, owner, claim),
            Outcome::Claimed(_)
        ));
        assert_eq!(
            ledger.apply(now, owner, Action::Start(job.clone())),
            Outcome::Accepted
        );
        assert_eq!(ledger.apply(now, owner, Action::Defer), Outcome::Accepted);
        assert_eq!(ledger.apply(now, owner, Action::Release), Outcome::Expired);
        assert_eq!(
            ledger.apply(now, next, Action::Resume),
            Outcome::Resumed(job)
        );
        assert_eq!(ledger.apply(now, owner, Action::Defer), Outcome::Expired);
        assert_eq!(ledger.due(now), None);
    }

    #[test]
    fn takeover_preserves_commit_and_fences_displaced_attempts() {
        let first = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let next = Attempt {
            lease: Uuid::now_v7(),
            ..first
        };
        let now = (first.request.as_u128() >> 80) as i64;
        let mut state = Ledger::default();
        let claim = |commit: &str| Action::Claim {
            digest: "same".into(),
            commit: Some(commit.into()),
        };
        assert_eq!(
            state.apply(now, first, claim("a")),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(state.apply(now, next, claim("b")), Outcome::Busy);
        let later = now + LEASE_MS;
        assert_eq!(
            state.apply(later, next, claim("b")),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(state.apply(later, first, Action::Release), Outcome::Expired);
        assert_eq!(state.apply(later, next, Action::Release), Outcome::Accepted);
        assert_eq!(
            state.apply(
                later,
                first,
                Action::Claim {
                    digest: "changed".into(),
                    commit: None
                }
            ),
            Outcome::Conflict
        );
        assert_eq!(
            state.apply(
                later,
                first,
                Action::Claim {
                    digest: "same".into(),
                    commit: None
                }
            ),
            Outcome::Claimed(Some("a".into()))
        );
        assert_eq!(
            state.apply(now + RETRY_MS, first, claim("a")),
            Outcome::Expired
        );
    }
}
