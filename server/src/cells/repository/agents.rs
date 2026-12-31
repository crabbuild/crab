//! The Repository owns submission identity and the bounded start outbox.
use super::{
    CLASS, Mutation, MutationResult, Read, SqlValue, Transaction, advance_revision,
    collaboration::lifecycle::{LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome},
    schedule, settings,
};
use crate::cells::{
    Error, Result,
    agents::{Ask, FirstTurn, Key},
    directory::IdentityKey,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(test)]
#[path = "agents_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) use tests::exercise;

const LEDGER: &str = "agents/v1/queue";
const MAX_QUEUED: usize = 4;
const RETRY_MS: i64 = 30_000;

#[derive(Serialize, Deserialize)]
struct Ledger {
    format: u8,
    epoch: u32,
    owned: bool,
    entries: Vec<Entry>,
    #[serde(default)]
    archives: Vec<Uuid>,
    #[serde(default)]
    draining: bool,
    #[serde(default)]
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    profiles: Option<ProfilePolicy>,
    // Cleanup survives cancellation, expiry and ownership changes. A pending
    // capture can already have committed even if the worker never saw a reply.
    pins: Vec<Pin>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    session: Uuid,
    // A session admitted before profile selection cannot prove it belongs
    // to a newly restricted set. Retire it on the first explicit selection.
    #[serde(default)]
    profile: String,
    deadline: i64,
    delivery: Option<Delivery>,
    author: [u8; 32],
    publication: Option<Uuid>,
    calls: u8,
    decision: usize,
    held: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::cells) struct Delivery {
    at: i64,
    generation: u32,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission {
    pub digest: [u8; 32],
    pub session: Uuid,
    epoch: u32,
}

fn outbox(id: Uuid) -> String {
    format!("agents/v1/start/{id}")
}

pub(super) fn initialize(ctx: &Transaction<'_>) -> Result<()> {
    ctx.put_document(
        LEDGER,
        &Ledger {
            format: 1,
            epoch: 0,
            owned: true,
            entries: Vec::new(),
            archives: Vec::new(),
            draining: false,
            version: 0,
            profiles: None,
            pins: Vec::new(),
        },
    )
}

fn ledger(ctx: &Transaction<'_>) -> Result<Option<Ledger>> {
    let saved = ctx.document::<Ledger>(LEDGER)?;
    if saved.as_ref().is_some_and(|s| {
        !matches!((s.format, &s.profiles), (1, None) | (2, Some(_)))
            || s.slots() > MAX_QUEUED
            || s.pins.len() > MAX_QUEUED
    }) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(saved)
}

impl Ledger {
    fn revoke(&mut self, ctx: &Transaction<'_>, index: usize) -> Result<Uuid> {
        // Drop the permit and pending start together. Physical cleanup of
        // the source and private archive still owns its original slot.
        let session = self.entries.remove(index).session;
        if let Some(pin) = self.pins.iter_mut().find(|p| p.key.session == session) {
            pin.retry = ctx.now_ms();
        }
        ctx.delete_document(&outbox(session))?;
        Ok(session)
    }

    // Revocation removes the grant immediately. An outstanding archive still
    // consumes the session's slot until its Cell proves physical retirement.
    fn slots(&self) -> usize {
        self.archives.len()
            + self
                .entries
                .iter()
                .filter(|e| !self.archives.contains(&e.session))
                .count()
    }

    fn observe(&mut self, ctx: &Transaction<'_>, epoch: u32, owned: bool) -> Result<bool> {
        // Restoration keeps the deletion epoch. An old deletion report
        // must not revoke starts that were admitted after the restore.
        if (epoch, owned) <= (self.epoch, self.owned) {
            return Ok(false);
        }
        for entry in self.entries.drain(..) {
            if entry.delivery.is_some() {
                ctx.delete_document(&outbox(entry.session))?;
            }
        }
        for pin in &mut self.pins {
            pin.retry = ctx.now_ms();
        }
        self.epoch = epoch;
        self.owned = owned;
        Ok(true)
    }
}

pub(super) fn ownership(ctx: &Transaction<'_>, epoch: u32, owned: bool) -> Result<()> {
    if let Some(mut queue) = ledger(ctx)?
        && queue.observe(ctx, epoch, owned)?
    {
        ctx.put_document(LEDGER, &queue)?;
        schedule(ctx)?;
    }
    Ok(())
}

pub(crate) struct GetState;

impl Read for GetState {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6200;
    type Input = ();
    type Output = LifecycleStatus;

    fn execute(ctx: &mut Transaction<'_>, _: ()) -> Result<LifecycleStatus> {
        Ok(if ledger(ctx)?.is_some() {
            LifecycleStatus::Ready
        } else {
            LifecycleStatus::Outdated
        })
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6200;
    type Input = PrepareLifecycleInput;
    type Output = PrepareLifecycleOutcome;

    fn execute(
        ctx: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if ledger(ctx)?.is_none() {
            if input.version != 0 {
                return Ok(MutationResult::Rejected(PrepareLifecycleOutcome::Conflict(
                    LifecycleStatus::Outdated,
                )));
            }
            initialize(ctx)?;
        }
        Ok(MutationResult::Success(PrepareLifecycleOutcome::Applied(
            LifecycleStatus::Ready,
        )))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AdmissionStatus {
    pub draining: bool,
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles: Option<ProfilePolicy>,
    sessions: usize,
    starting: usize,
    publishing: usize,
    source_pins: usize,
    private_histories: usize,
    occupied_slots: usize,
    last_expiry_ms: Option<i64>,
    spend_epoch: u32,
    debited_microusd: u64,
    open_reservations_microusd: u64,
}

impl AdmissionStatus {
    pub fn allows(&self, digest: &str) -> bool {
        self.profiles
            .as_ref()
            .is_none_or(|p| p.allowed.iter().any(|d| d == digest))
    }
}

fn spend_key(epoch: u32) -> String {
    format!("agents/v1/spend/{epoch}")
}

pub(crate) struct InspectAdmission;

impl Read for InspectAdmission {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6205;
    type Input = ();
    type Output = Option<AdmissionStatus>;

    fn execute(ctx: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        let Some(q) = ledger(ctx)? else {
            return Ok(None);
        };
        // Session retirement removes the open reservation from the queue.
        // Its debit survives, so read the same epoch total that gates admission.
        let debited_microusd = ctx
            .document::<u64>(&spend_key(q.epoch))?
            .unwrap_or_default();
        let open_reservations_microusd = q
            .entries
            .iter()
            .try_fold(0u64, |total, e| total.checked_add(e.held))
            .filter(|held| *held <= debited_microusd)
            .ok_or(Error::SchemaUnavailable)?;
        Ok(Some(AdmissionStatus {
            draining: q.draining,
            version: q.version,
            sessions: q.entries.len(),
            starting: q.entries.iter().filter(|e| e.delivery.is_some()).count(),
            publishing: q.entries.iter().filter(|e| e.publication.is_some()).count(),
            source_pins: q.pins.len(),
            private_histories: q.archives.len(),
            occupied_slots: q.slots(),
            last_expiry_ms: q.entries.iter().map(|e| e.deadline).max(),
            spend_epoch: q.epoch,
            debited_microusd,
            open_reservations_microusd,
            profiles: q.profiles,
        }))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetDrain {
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub version: u32,
    pub draining: bool,
}

impl Mutation for SetDrain {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6205;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<bool>> {
        let mut q = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if input.version != q.version
            || input.owner_epoch < q.epoch
            || (input.owner_epoch == q.epoch && !q.owned)
            || ctx
                .query(
                    "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
                    &[],
                )?
                .rows
                != [vec![SqlValue::Blob(input.repository.as_bytes().to_vec())]]
        {
            return Ok(MutationResult::Rejected(false));
        }
        if q.draining != input.draining {
            q.draining = input.draining;
            q.version = q.version.checked_add(1).ok_or(Error::RequestConflict)?;
            ctx.put_document(LEDGER, &q)?;
            advance_revision(ctx)?;
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ProfilePolicy {
    pub revision: Uuid,
    pub allowed: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SelectProfiles {
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub actor: IdentityKey,
    pub previous: Option<Uuid>,
    pub policy: ProfilePolicy,
}

impl Mutation for SelectProfiles {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6207;
    type Input = Self;
    type Output = Option<Vec<Uuid>>;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<Self::Output>> {
        let mut q = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        let allowed = &input.policy.allowed;
        input.actor.validate()?;
        if input.policy.revision.is_nil()
            || allowed.len() > 64
            || allowed.iter().any(|s| blake3::Hash::from_hex(s).is_err())
            || allowed.windows(2).any(|pair| pair[0] >= pair[1])
            || input.owner_epoch < q.epoch
            || (input.owner_epoch == q.epoch && !q.owned)
            || settings::archived(ctx)?
            || ctx
                .query(
                    "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
                    &[],
                )?
                .rows
                != [vec![SqlValue::Blob(input.repository.as_bytes().to_vec())]]
        {
            return Err(Error::AccessDenied);
        }
        // The request ID doubles as the new revision. Retain the actor and
        // accepted digests independently of Cellar's transport retry window.
        let key = format!("agents/v1/profiles/{}", input.policy.revision);
        if let Some((_, saved)) = ctx.document::<(i64, Self)>(&key)? {
            return Ok(
                if saved == input && q.profiles.as_ref() == Some(&input.policy) {
                    MutationResult::Success(Some(Vec::new()))
                } else {
                    MutationResult::Rejected(None)
                },
            );
        }
        if q.profiles.as_ref().map(|p| p.revision) != input.previous {
            return Ok(MutationResult::Rejected(None));
        }
        q.observe(ctx, input.owner_epoch, true)?;
        // Publication holds the session until the author reconciles the
        // exact approval. Never revoke just part of a profile selection.
        let mut revoked = Vec::new();
        for (index, entry) in q.entries.iter().enumerate() {
            if !allowed.contains(&entry.profile) {
                if entry.publication.is_some() {
                    return Ok(MutationResult::Rejected(None));
                }
                revoked.push(index);
            }
        }
        let sessions = revoked
            .into_iter()
            .rev()
            .map(|i| q.revoke(ctx, i))
            .collect::<Result<Vec<_>>>()?;
        ctx.put_document(&key, &(ctx.now_ms(), &input))?;
        // A peer unaware of repository restrictions must fail closed.
        // Otherwise its next queue update would silently erase the policy.
        q.format = 2;
        q.profiles = Some(input.policy);
        ctx.put_document(LEDGER, &q)?;
        advance_revision(ctx)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(Some(sessions)))
    }
}

pub(crate) struct ArchiveDeleted;

impl Mutation for ArchiveDeleted {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6204;
    type Input = Uuid;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, session: Uuid) -> Result<MutationResult<()>> {
        let mut q = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if q.entries
            .iter()
            .any(|e| e.session == session && e.deadline > ctx.now_ms())
        {
            return Err(Error::RequestConflict);
        }
        if q.archives.contains(&session) {
            q.archives.retain(|id| *id != session);
            ctx.put_document(LEDGER, &q)?;
            advance_revision(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Admission {
    Accepted(Key),
    ProfileDisabled,
    Draining,
    Full,
    IssueChanged,
}

fn author(actor: &IdentityKey) -> Result<blake3::Hash> {
    Ok(blake3::hash(&serde_json::to_vec(actor)?))
}

// A retry from a new login recovers the first delegation without replacing it.
// Every browser-selected source version is part of the submission identity.
pub(crate) fn digest(ask: &Ask) -> Result<[u8; 32]> {
    let bytes = serde_json::to_vec(&(
        "ask/v1",
        ask.repository,
        ask.owner_epoch,
        &ask.actor,
        ask.request_id,
        &ask.branch,
        &ask.expected_head,
        &ask.profile_digest,
        ask.execute,
        ask.develop,
        ask.issue,
        &ask.selection,
        &ask.prompt,
    ))?;
    Ok(*blake3::hash(&bytes).as_bytes())
}

fn submission(actor: blake3::Hash, id: Uuid) -> String {
    format!("agents/v1/submission/{actor}/{id}")
}

pub(crate) struct Find;

impl Read for Find {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6201;
    type Input = (IdentityKey, Uuid, u32);
    type Output = Option<Submission>;

    fn execute(ctx: &mut Transaction<'_>, (actor, id, epoch): Self::Input) -> Result<Self::Output> {
        let index = submission(author(&actor)?, id);
        Ok(ctx
            .document::<Submission>(&index)?
            .filter(|s| s.epoch == epoch))
    }
}

pub(crate) struct Admit;

impl Mutation for Admit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6201;
    type Input = Ask;
    type Output = Admission;

    fn execute(ctx: &mut Transaction<'_>, ask: Ask) -> Result<MutationResult<Admission>> {
        ask.validate()?;
        let repository = ask.repository;
        if ctx
            .query(
                "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
                &[],
            )?
            .rows
            != [vec![SqlValue::Blob(repository.as_bytes().to_vec())]]
        {
            return Err(Error::Invalid(
                "agent submission targets another repository",
            ));
        }
        if settings::archived(ctx)? {
            return Err(Error::AccessDenied);
        }
        let mut queue = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if ask.owner_epoch < queue.epoch || (ask.owner_epoch == queue.epoch && !queue.owned) {
            return Err(Error::AccessDenied);
        }
        let author = author(&ask.actor)?;
        let index = submission(author, ask.request_id);
        let digest = digest(&ask)?;
        if let Some(saved) = ctx.document::<Submission>(&index)? {
            if saved.digest != digest {
                return Err(Error::RequestConflict);
            }
            return Ok(MutationResult::Success(Admission::Accepted(Key {
                repository,
                session: saved.session,
            })));
        }
        if queue.draining {
            return Ok(MutationResult::Rejected(Admission::Draining));
        }
        if queue
            .profiles
            .as_ref()
            .is_some_and(|p| !p.allowed.contains(&ask.profile_digest))
        {
            return Ok(MutationResult::Rejected(Admission::ProfileDisabled));
        }
        // Pin issue content in the same transaction as the start outbox.
        // A saved admission above still resolves after an edit or transfer.
        if let Some((number, version)) = ask.issue
            && super::GetIssue::execute(ctx, number)?.is_none_or(|issue| issue.version != version)
        {
            return Ok(MutationResult::Rejected(Admission::IssueChanged));
        }
        // A new catalog-authorized admission can arrive before the transfer notice.
        queue.observe(ctx, ask.owner_epoch, true)?;
        if queue.slots() >= MAX_QUEUED {
            return Ok(MutationResult::Rejected(Admission::Full));
        }
        let session = Uuid::now_v7();
        let key = Key {
            repository,
            session,
        };
        let turn = FirstTurn {
            key,
            ask,
            created_ms: ctx.now_ms(),
        };
        if turn.ask.develop {
            if queue.pins.len() >= MAX_QUEUED {
                return Ok(MutationResult::Rejected(Admission::Full));
            }
            queue.pins.push(Pin {
                key,
                commit: turn.ask.expected_head.clone(),
                retry: turn.deadline(),
            });
        }
        queue.entries.push(Entry {
            session,
            profile: turn.ask.profile_digest.clone(),
            author: *author.as_bytes(),
            calls: 0,
            publication: None,
            decision: 0,
            held: 0,
            // A long review window must not keep an undelivered prompt retrying.
            deadline: turn.queue_deadline(),
            delivery: Some(Delivery {
                at: ctx.now_ms(),
                generation: 0,
            }),
        });
        ctx.put_document(
            &index,
            &Submission {
                session,
                digest,
                epoch: queue.epoch,
            },
        )?;
        ctx.put_document(&outbox(session), &turn)?;
        ctx.put_document(LEDGER, &queue)?;
        advance_revision(ctx)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(Admission::Accepted(key)))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Access {
    pub session: Uuid,
    pub actor: IdentityKey,
    pub epoch: u32,
}

impl Access {
    fn locate(&self, queue: &Ledger, admin_revoke: bool) -> Result<Option<usize>> {
        let actor = *author(&self.actor)?.as_bytes();
        Ok(queue.entries.iter().position(|entry| {
            queue.owned
                && queue.epoch == self.epoch
                && entry.session == self.session
                && (admin_revoke || entry.author == actor)
        }))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Progress {
    Starting,
    Queued,
}

pub(crate) struct Check;

impl Read for Check {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6202;
    type Input = Access;
    type Output = Option<(Progress, u8)>;

    fn execute(ctx: &mut Transaction<'_>, access: Access) -> Result<Self::Output> {
        let queue = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        let Some(index) = access.locate(&queue, false)? else {
            return Ok(None);
        };
        let entry = &queue.entries[index];
        if entry.deadline <= ctx.now_ms() || settings::archived(ctx)? {
            return Ok(None);
        }
        let progress = if entry.delivery.is_some() {
            Progress::Starting
        } else {
            Progress::Queued
        };
        // A failed or abandoned attempt may have no journal observation.
        // Return the charged count from the same authorized queue snapshot.
        Ok(Some((progress, entry.calls)))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Control {
    Revoke,
    AdminRevoke,
    ReserveArchive,
    Publish(Uuid),
    Published(Uuid),
    Charge {
        limit: u8,
    },
    Reserve {
        decision: usize,
        maximum: u64,
        actor_limit: u64,
        repository_limit: u64,
    },
    Settle {
        decision: usize,
        actual: u64,
    },
}

impl Mutation for Control {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6202;
    type Input = (Access, Self);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (access, change): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let mut queue = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        // An administrator can stop a known session without receiving
        // its actor or any delegated read, spending or publication authority.
        let revoke = matches!(change, Self::Revoke | Self::AdminRevoke);
        let Some(index) = access.locate(&queue, matches!(change, Self::AdminRevoke))? else {
            return Ok(MutationResult::Rejected(false));
        };
        let entry = &mut queue.entries[index];
        if !revoke
            && (entry.delivery.is_some()
                || entry.deadline <= ctx.now_ms()
                || settings::archived(ctx)?)
        {
            return Err(Error::AccessDenied);
        }
        match change {
            Self::Publish(id) => {
                if entry.publication.is_some_and(|previous| previous != id)
                    || !queue
                        .pins
                        .iter()
                        .any(|pin| pin.key.session == entry.session)
                {
                    return Ok(MutationResult::Rejected(false));
                }
                entry.publication = Some(id);
            }
            Self::Published(id) => {
                if entry.publication == Some(id) {
                    entry.publication = None;
                }
            }
            Self::Revoke | Self::AdminRevoke => {
                if entry.publication.is_some() {
                    return Err(Error::RequestConflict);
                }

                queue.revoke(ctx, index)?;
            }
            Self::ReserveArchive => {
                if !queue.archives.contains(&entry.session) {
                    queue.archives.push(entry.session);
                }
            }
            Self::Charge { limit } => {
                if entry.calls >= limit.min(64) {
                    return Ok(MutationResult::Rejected(false));
                }
                entry.calls += 1;
            }
            Self::Reserve {
                decision,
                maximum,
                actor_limit,
                repository_limit,
            } => {
                if decision <= entry.decision || entry.held != 0 || maximum == 0 {
                    return Ok(MutationResult::Rejected(false));
                }
                let repo = spend_key(access.epoch);
                let actor = format!("{repo}/{}", author(&access.actor)?);
                let total = ctx.document::<u64>(&repo)?.unwrap_or_default();
                let spent = ctx.document::<u64>(&actor)?.unwrap_or_default();
                if maximum > repository_limit.saturating_sub(total)
                    || maximum > actor_limit.saturating_sub(spent)
                {
                    return Ok(MutationResult::Rejected(false));
                }
                ctx.put_document(&repo, &(total + maximum))?;
                ctx.put_document(&actor, &(spent + maximum))?;
                entry.decision = decision;
                entry.held = maximum;
            }
            Self::Settle { decision, actual } => {
                if entry.decision == decision && entry.held == 0 {
                    return Ok(MutationResult::Success(true));
                }
                if entry.decision != decision || actual > entry.held {
                    return Ok(MutationResult::Rejected(false));
                }
                // Only a saved decision releases unused capacity. Losing this
                // acknowledgement or cancelling the session cannot refund twice.
                let repo = spend_key(access.epoch);
                let actor = format!("{repo}/{}", author(&access.actor)?);
                for key in [repo, actor] {
                    let total = ctx
                        .document::<u64>(&key)?
                        .and_then(|v| v.checked_sub(entry.held - actual))
                        .ok_or(Error::SchemaUnavailable)?;
                    ctx.put_document(&key, &total)?;
                }
                entry.held = 0;
            }
        }
        ctx.put_document(LEDGER, &queue)?;
        advance_revision(ctx)?;
        if revoke {
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(true))
    }
}

impl Entry {
    fn wake(&self) -> i64 {
        self.delivery
            .map_or(self.deadline, |d| d.at.min(self.deadline))
    }
}

pub(super) fn deadline(ctx: &Transaction<'_>) -> Result<Option<i64>> {
    Ok(ledger(ctx)?.and_then(|queue| {
        queue
            .entries
            .iter()
            .map(Entry::wake)
            .chain(queue.pins.iter().map(|p| p.retry))
            .min()
    }))
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Pin {
    pub key: Key,
    pub commit: String,
    retry: i64,
}

pub(in crate::cells) fn retire(ctx: &Transaction<'_>) -> Result<Option<Pin>> {
    let Some(mut queue) = ledger(ctx)? else {
        return Ok(None);
    };
    let Some(pin) = queue
        .pins
        .iter_mut()
        .filter(|p| p.retry <= ctx.now_ms())
        .min_by_key(|p| p.retry)
    else {
        return Ok(None);
    };
    pin.retry = ctx.now_ms().saturating_add(RETRY_MS);
    let work = pin.clone();
    ctx.put_document(LEDGER, &queue)?;
    schedule(ctx)?;
    Ok(Some(work))
}

pub(crate) struct Retired;

impl Mutation for Retired {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6203;
    type Input = Pin;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, pin: Pin) -> Result<MutationResult<()>> {
        let mut queue = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if queue
            .entries
            .iter()
            .any(|e| e.session == pin.key.session && e.deadline > ctx.now_ms())
        {
            return Err(Error::RequestConflict);
        }
        queue
            .pins
            .retain(|p| p.key != pin.key || p.commit != pin.commit);
        ctx.put_document(LEDGER, &queue)?;
        schedule(ctx)?;
        Ok(MutationResult::Success(()))
    }
}

pub(in crate::cells) fn due(ctx: &Transaction<'_>) -> Result<Option<(FirstTurn, Delivery)>> {
    let Some(mut queue) = ledger(ctx)? else {
        return Ok(None);
    };
    let Some((i, entry)) = queue
        .entries
        .iter_mut()
        .enumerate()
        .min_by_key(|(_, e)| e.wake())
    else {
        return Ok(None);
    };
    if entry.wake() > ctx.now_ms() {
        return Ok(None);
    }
    let id = entry.session;
    let work = if entry.deadline <= ctx.now_ms() {
        // Never drop the submission digest. A delayed duplicate must not
        // reserve another slot after the temporary input has expired.
        if entry.delivery.is_some() {
            queue.revoke(ctx, i)?;
        } else {
            queue.entries.remove(i);
        }
        None
    } else {
        let turn = ctx
            .document::<FirstTurn>(&outbox(id))?
            .ok_or(Error::Invalid("missing AgentSession start"))?;
        if turn.key.session != id
            || turn.ask.owner_epoch != queue.epoch
            || turn.queue_deadline() != entry.deadline
        {
            return Err(Error::Invalid("AgentSession outbox mismatch"));
        }
        let retry = entry
            .delivery
            .as_mut()
            .ok_or(Error::Invalid("missing AgentSession delivery"))?;
        retry.at = ctx.now_ms().saturating_add(RETRY_MS);
        retry.generation = retry
            .generation
            .checked_add(1)
            .ok_or(Error::Invalid("AgentSession delivery exhausted"))?;
        Some((turn, *retry))
    };
    ctx.put_document(LEDGER, &queue)?;
    schedule(ctx)?;
    Ok(work)
}

pub(in crate::cells) fn acknowledge(
    ctx: &Transaction<'_>,
    key: Key,
    retry: Delivery,
) -> Result<()> {
    let mut queue = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
    let Some(entry) = queue
        .entries
        .iter_mut()
        .find(|row| row.session == key.session && row.delivery == Some(retry))
    else {
        return Ok(());
    };
    // Only a timely acknowledgement promotes the slot to the session deadline.
    // A delayed reply cannot grant access again after the delivery window.
    if entry.deadline <= ctx.now_ms() {
        return Ok(());
    }
    let turn = ctx
        .document::<FirstTurn>(&outbox(key.session))?
        .ok_or(Error::Invalid("missing AgentSession start"))?;
    if turn.key != key || turn.queue_deadline() != entry.deadline {
        return Err(Error::Invalid("AgentSession outbox mismatch"));
    }
    entry.deadline = turn.deadline();
    entry.delivery = None;
    ctx.delete_document(&outbox(key.session))?;
    ctx.put_document(LEDGER, &queue)?;
    schedule(ctx)
}

pub(crate) struct Pins;

impl Read for Pins {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6204;
    type Input = ();
    type Output = Vec<Pin>;

    fn execute(ctx: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        Ok(ledger(ctx)?.ok_or(Error::SchemaUnavailable)?.pins)
    }
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6203;
    type Input = (IdentityKey, u32);
    type Output = Vec<Uuid>;

    fn execute(ctx: &mut Transaction<'_>, (actor, epoch): Self::Input) -> Result<Vec<Uuid>> {
        let ledger = ledger(ctx)?.ok_or(Error::SchemaUnavailable)?;
        if !ledger.owned || epoch != ledger.epoch || settings::archived(ctx)? {
            return Ok(Vec::new());
        }
        let actor = *author(&actor)?.as_bytes();
        Ok(ledger
            .entries
            .into_iter()
            .filter(|entry| {
                entry.author == actor && entry.delivery.is_none() && entry.deadline > ctx.now_ms()
            })
            .map(|entry| entry.session)
            .collect())
    }
}
