//! Bounded retry bindings and concurrent, independently fenced SQL attempts.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CLASS, Mutation, MutationResult, Read, Transaction};
use crate::{
    auth::Identity,
    cells::{Error, Result},
};

const RETRY_MS: i64 = 15 * 60_000;
const LEASE_MS: i64 = 90_000;
const CAPACITY: usize = 128;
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
    pub actor: Identity,
    pub ownership: u32,
    pub placement: u64,
    pub request: String,
    pub commit: String,
    pub partitions: usize,
    pub exchange: bool,
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Part {
    pub data: String,
    pub bytes: usize,
    pub metrics: String,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    chunks: Vec<usize>,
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
    Claim {
        digest: String,
        commit: Option<String>,
    },
    Start(Job),
    Complete {
        slot: usize,
        buckets: Vec<String>,
        metrics: String,
    },
    Resume,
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
    Claimed(Option<String>),
    Resumed(Job),
    Accepted,
    Conflict,
    Expired,
    Busy,
}

#[derive(Serialize, Deserialize)]
struct Binding {
    request: Uuid,
    digest: String,
    commit: Option<String>,
    expires: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    bindings: Vec<Binding>,
    active: Option<(Attempt, i64)>,
    work: Option<Work>,
    sealed: Option<Uuid>,
}

fn key(request: Uuid, slot: usize, bucket: usize, chunk: usize) -> String {
    format!("iceberg-query/{request}/{slot}/{bucket}/{chunk}")
}

impl Ledger {
    fn retained(&self, request: Uuid, now: i64) -> bool {
        self.bindings
            .iter()
            .any(|b| b.request == request && b.expires > now)
    }

    fn due(&self, now: i64) -> Option<Uuid> {
        self.work.as_ref()?;
        if let Some((attempt, until)) = self.active {
            return (until <= now).then_some(attempt.request);
        }
        self.sealed.filter(|id| !self.retained(*id, now))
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
            if !self.retained(request, now) {
                self.active = None;
                self.sealed = None;
                self.work = None;
                return Outcome::Accepted;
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
            if live.is_some()
                || self
                    .due(now)
                    .is_some_and(|id| id != request && self.retained(id, now))
            {
                return Outcome::Busy;
            }
            self.bindings.retain(|b| b.expires > now);
            let commit =
                if let Some(binding) = self.bindings.iter_mut().find(|b| b.request == request) {
                    if binding.digest != digest {
                        return Outcome::Conflict;
                    }
                    // A retry may observe a moved or missing branch. The first
                    // successful resolution always wins, even after lease loss.
                    if binding.commit.is_none() {
                        binding.commit = commit;
                    }
                    binding.commit.clone()
                } else {
                    if self.bindings.len() >= CAPACITY {
                        return Outcome::Busy;
                    }
                    self.bindings.push(Binding {
                        request,
                        digest,
                        commit: commit.clone(),
                        expires: issued + RETRY_MS,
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
            Action::Start(job)
                if self.work.is_none()
                    && (2..=4).contains(&job.partitions)
                    && job.request.len() <= 24 * 1024
                    && job.fingerprint.len() == 64
                    && self.bindings.iter().any(|b| {
                        b.request == request && b.commit.as_ref() == Some(&job.commit)
                    }) =>
            {
                let count = job.partitions * if job.exchange { 2 } else { 1 };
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
            Action::Release => {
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
        metrics: String,
    ) -> Result<Outcome> {
        if !matches!(self.active,Some((owner,until)) if owner==attempt && until>cx.now_ms()) {
            return Ok(Outcome::Expired);
        }
        let Some(work) = self.work.as_mut() else {
            return Ok(Outcome::Conflict);
        };
        let n = work.job.partitions;
        let width = if work.job.exchange && slot < n { n } else { 1 };
        if slot >= work.slots.len()
            || metrics.len() > 4096
            || buckets.len() != width
            || buckets.iter().any(|b| {
                b.len() < 4
                    || !b.len().is_multiple_of(4)
                    || !b.is_ascii()
                    || b.len() > MAX_PART.div_ceil(3) * 4
            })
            || slot >= n && work.slots[..n].iter().any(Option::is_none)
        {
            return Ok(Outcome::Conflict);
        }
        // First accepted result wins even on an ambiguous peer acknowledgement.
        if work.slots[slot].is_some() {
            return Ok(Outcome::Accepted);
        }
        let mut chunks = Vec::with_capacity(width);
        let mut bytes = 0;
        for (bucket, data) in buckets.into_iter().enumerate() {
            chunks.push(data.len().div_ceil(CHUNK));
            bytes += data.len() / 4 * 3 - (data.len() - data.trim_end_matches('=').len()).min(2);
            for i in 0..data.len().div_ceil(CHUNK) {
                let range = i * CHUNK..((i + 1) * CHUNK).min(data.len());
                cx.put_document(
                    &key(attempt.request, slot, bucket, i),
                    &data[range].to_owned(),
                )?;
            }
        }
        work.slots[slot] = Some(Receipt {
            chunks,
            metrics,
            bytes,
        });
        Ok(Outcome::Accepted)
    }

    fn owner(&self) -> Option<Uuid> {
        self.active.map(|(a, _)| a.request).or(self.sealed)
    }

    fn available(&self, now: i64) -> bool {
        self.active.is_none_or(|(a, until)| {
            until <= now && (self.work.is_none() || !self.retained(a.request, now))
        })
    }
}

// Keep jobs in separate documents so four full plans and their receipts
// cannot overflow a Cell document. Selection and reassignment are atomic.
fn lane(i: usize) -> String {
    format!("iceberg-query/lane/{i}")
}

fn lanes(cx: &Transaction<'_>) -> Result<Vec<Ledger>> {
    (0..MAX_ACTIVE)
        .map(|i| Ok(cx.document(&lane(i))?.unwrap_or_default()))
        .collect()
}

pub(crate) fn due(cx: &Transaction<'_>) -> Result<Option<Uuid>> {
    let now = cx.now_ms();
    Ok(lanes(cx)?.iter().find_map(|l| l.due(now)))
}

pub(crate) struct Inspect;

#[derive(Serialize, Deserialize)]
pub(crate) enum Select {
    Job,
    Stage(usize),
    Bucket(usize),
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
        let Some(work) = lanes(cx)?
            .into_iter()
            .find(|l| matches!(l.active,Some((a,until)) if a==attempt && until>cx.now_ms()))
            .and_then(|l| l.work)
        else {
            return Ok(None);
        };
        let n = work.job.partitions;
        let (stage, bucket) = match select {
            Select::Job => {
                return Ok(Some(Stage {
                    job: work.job,
                    parts: Vec::new(),
                }));
            }
            Select::Stage(0) if work.job.exchange => (0, None),
            Select::Stage(s) if s < work.slots.len() / n => (s, Some(0)),
            Select::Bucket(i) if work.job.exchange && i < n => (0, Some(i)),
            _ => return Ok(None),
        };
        // Coordinators need only map receipts. Reducers read their bucket
        // from each mapper, never the other reducers' rows.
        let mut parts = Vec::with_capacity(n);
        for (i, receipt) in work.slots.into_iter().enumerate().skip(stage * n).take(n) {
            let Some(receipt) = receipt else {
                parts.push(None);
                continue;
            };
            let mut data = String::new();
            if let Some(b) = bucket {
                for c in 0..receipt.chunks[b] {
                    data.push_str(
                        &cx.document::<String>(&key(attempt.request, i, b, c))?
                            .ok_or(Error::Unavailable)?,
                    );
                }
            }
            parts.push(Some(Part {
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

fn assign(ledgers: &[Ledger], now: i64, request: Uuid) -> Option<usize> {
    ledgers
        .iter()
        .position(|l| l.owner() == Some(request))
        .or_else(|| {
            ledgers
                .iter()
                .position(|l| l.available(now) && l.work.is_none())
        })
        .or_else(|| ledgers.iter().position(|l| l.available(now)))
}

impl Mutation for Change {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 523;
    type Input = Input;
    type Output = Outcome;

    fn execute(cx: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        let mut ledgers = lanes(cx)?;
        let now = cx.now_ms();
        let request = input.attempt.request;
        let Some(index) = assign(&ledgers, now, request) else {
            return Ok(MutationResult::Rejected(
                if matches!(input.action, Action::Claim { .. }) {
                    Outcome::Busy
                } else {
                    Outcome::Expired
                },
            ));
        };
        let mut moved = None;
        if matches!(input.action, Action::Claim { .. }) {
            // A released retry may run in a different lane. Transfer its
            // original pin rather than resolving the branch a second time.
            let previous = ledgers.iter().position(|l| l.retained(request, now));
            if let Some(old) = previous {
                if old != index {
                    let ledger = &mut ledgers[old];
                    let i = ledger
                        .bindings
                        .iter()
                        .position(|b| b.request == request)
                        .ok_or(Error::Unavailable)?;
                    let binding = ledger.bindings.swap_remove(i);
                    ledgers[index].bindings.push(binding);
                    moved = Some(old);
                }
            } else if ledgers
                .iter()
                .flat_map(|l| &l.bindings)
                .filter(|b| b.expires > now)
                .count()
                >= CAPACITY
            {
                return Ok(MutationResult::Rejected(Outcome::Busy));
            }
        }
        let ledger = &mut ledgers[index];
        let outcome = match input.action {
            Action::Complete {
                slot,
                buckets,
                metrics,
            } => ledger.complete(cx, input.attempt, slot, buckets, metrics)?,
            action => {
                let old = ledger.owner().zip(ledger.work.as_ref().map(|w| {
                    w.slots
                        .iter()
                        .map(|r| r.as_ref().map(|r| r.chunks.clone()).unwrap_or_default())
                        .collect::<Vec<_>>()
                }));
                let outcome = ledger.apply(now, input.attempt, action);
                if ledger.work.is_none()
                    && let Some((id, slots)) = old
                {
                    for (i, buckets) in slots.into_iter().enumerate() {
                        for (b, chunks) in buckets.into_iter().enumerate() {
                            for c in 0..chunks {
                                cx.delete_document(&key(id, i, b, c))?;
                            }
                        }
                    }
                }
                outcome
            }
        };
        if matches!(
            outcome,
            Outcome::Claimed(_) | Outcome::Resumed(_) | Outcome::Accepted
        ) {
            cx.put_document(&lane(index), ledger)?;
            if let Some(old) = moved {
                cx.put_document(&lane(old), &ledgers[old])?;
            }
            Ok(MutationResult::Success(outcome))
        } else {
            Ok(MutationResult::Rejected(outcome))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let job = Job {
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
            exchange: false,
            fingerprint: "0".repeat(64),
        };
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
                chunks: vec![1],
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
