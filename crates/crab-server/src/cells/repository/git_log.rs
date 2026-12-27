//! Durable log of Git publications that the repository owner installs at the origin later.
//!
//! An accepted entry is a committed push. The owner answers reads from it and
//! writes its leaf and ref head to object storage afterwards. One owner session
//! extends the log at a time. A publication that writes the origin directly must
//! find the log settled and ends that session.

use std::{
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    AcceptedPublication, AcceptedRef, CapsulePointer, CapsuleRefEdit, CapsuleTransaction,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    collaboration::links::commits,
    git_publication::{self, Hints, PolicyVersion},
    settings::merge_methods,
    webhooks,
};
use crate::cells::{
    Error, Result,
    application::{
        MAX_DOCUMENT_BYTES, MAX_RESULT_BYTES, Mutation, MutationResult, Read, Transaction,
    },
};

const STATE: &str = "git/log/state";
const ENTRIES: &str = "git/log/entry/";
const LEAVES: &str = "git/log/leaf/";
const REQUESTS: &str = "git/log/request/";
const EXPIRIES: &str = "git/log/expiry/";

/// Leaf bytes in one document. Base64 keeps this below the document limit.
const CHUNK: usize = 90 * 1024;
const CHUNKS_PER_PAGE: usize = 8;
/// Largest leaf kept in the Cell. The owner stores a larger one before appending.
pub(crate) const MAX_LEAF: usize = 1024 * 1024;
/// Accepted entries that the origin may lack. This bounds recovery work.
pub(crate) const MAX_PENDING: u64 = 2048;
/// Installed entries that an append deletes for each of its pushes. The owner installs
/// many at a time, and deleting them together would hold up every push behind it.
const APPEND_TRIM: u64 = 4;
/// Installed entries that one [`Settle`] deletes.
const SETTLE_TRIM: u64 = 256;
/// Refs that one entry can change. The entry then fits into a document even with the
/// longest names that the origin can hold, unless [`Entry::fits`] finds many quotes.
pub(crate) const MAX_REFS: usize = 256;
/// Pushes that one [`Append`] can commit. This bounds how long it holds up the Cell.
pub(crate) const MAX_GROUP: usize = 32;
/// How long a client can repeat a push and learn that it already committed.
const RECEIPT_TTL_MS: i64 = 60 * 60 * 1000;
/// Expired receipts that one group may delete. This also catches up behind a full one.
const MAX_EXPIRED: usize = 48;
const _: () = assert!(MAX_EXPIRED > MAX_GROUP);
/// How long a push may rely on the access and organization policy that it read.
///
/// Every host must use the same limit, because a change to either waits for it.
const AUTHORITY_TTL: Duration = Duration::from_millis(500);
/// Time that a group of pushes needs from the check of its first one to its commit.
const GROUP_TIME: Duration = Duration::from_millis(100);

/// Moment until which a push may commit, on the clocks of its owner's process.
///
/// Access and organization policy live in other Cells, so an append cannot prove
/// them itself. It proves instead that they were read a moment ago.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Authority {
    /// Milliseconds since the process started. This clock can stand still while the
    /// host is suspended.
    steady: u64,
    /// Milliseconds since 1970. This clock can be set back.
    wall: u64,
}

impl Authority {
    fn after(time: Duration) -> Self {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH);
        let end = |clock: Duration| (clock + time).as_millis() as u64;
        Self {
            steady: end(START.elapsed()),
            wall: end(wall.unwrap_or_default()),
        }
    }

    /// Take this before the first read that authorizes the push.
    pub(crate) fn begin() -> Self {
        Self::after(AUTHORITY_TTL)
    }

    pub(crate) fn is_current(self) -> bool {
        self.lasts(Duration::ZERO)
    }

    /// Whether another push that relies on the same reads can still commit in time.
    pub(crate) fn is_shareable(self) -> bool {
        self.lasts(AUTHORITY_TTL / 2)
    }

    /// Whether to read again now, so that later pushes need not wait for it.
    pub(crate) fn is_aging(self) -> bool {
        !self.lasts(AUTHORITY_TTL * 3 / 4)
    }

    fn lasts(self, time: Duration) -> bool {
        let end = Self::after(time);
        end.steady < self.steady && end.wall < self.wall
    }

    /// Wait until no push can commit with access or policy that it read earlier.
    ///
    /// Call this once a change that can refuse a push is durable, and before
    /// reporting it. Release any lease first, so that other work does not wait.
    pub(crate) async fn settled() {
        // The margin covers clocks that run at slightly different rates.
        tokio::time::sleep(AUTHORITY_TTL + AUTHORITY_TTL / 10).await;
    }
}

/// Position of the log and of the owner session that extends it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub(crate) session: Uuid,
    /// Sequence of the next entry.
    pub(crate) next: u64,
    /// The origin has every entry up to and including this one.
    pub(crate) applied: u64,
    /// The documents of these entries are gone as well.
    trimmed: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            session: Uuid::nil(),
            next: 1,
            applied: 0,
            trimmed: 0,
        }
    }
}

impl State {
    pub(crate) fn is_settled(&self) -> bool {
        self.applied + 1 == self.next
    }

    /// Whether no session extends this log and no installed entry is left in it.
    pub(crate) fn has_ended(&self) -> bool {
        self.session.is_nil() && self.is_settled() && self.trimmed == self.applied
    }

    /// Take one position for a settled log, so that no earlier session can append.
    fn end_session(&mut self) {
        self.session = Uuid::nil();
        // This position has no documents.
        if self.trimmed == self.applied {
            self.trimmed = self.next;
        }
        self.applied = self.next;
        self.next += 1;
    }

    /// Note entries that the origin has. An older mark changes nothing.
    fn advance(&mut self, applied: u64) -> Result<()> {
        if applied >= self.next {
            return Err(Error::Invalid("Git log mark exceeds its entries"));
        }
        self.applied = self.applied.max(applied);
        Ok(())
    }

    /// Delete up to `limit` installed entries.
    fn trim(&mut self, context: &Transaction<'_>, limit: u64) -> Result<()> {
        let last = self.applied.min(self.trimmed.saturating_add(limit));
        while self.trimmed < last {
            self.trimmed += 1;
            let key = entry_key(self.trimmed);
            // A settled publication takes a position without leaving an entry.
            let Some(entry) = context.document::<Entry>(&key)? else {
                continue;
            };
            for chunk in 0..entry.chunks {
                context.delete_document(&leaf_key(self.trimmed, chunk))?;
            }
            context.delete_document(&key)?;
        }
        Ok(())
    }
}

/// One accepted publication, without its leaf bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) placement: u64,
    pub(crate) accepted: AcceptedPublication,
    /// Leaf documents beside this entry. Zero means that the origin has the leaf.
    pub(crate) chunks: usize,
}

impl Entry {
    /// Whether a document can hold this entry. The other documents of a push always fit.
    pub(crate) fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|json| json.len() <= MAX_DOCUMENT_BYTES)
    }
}

/// Latest publication of one client request.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    sequence: u64,
    transaction: CapsuleTransaction,
}

/// Position of one receipt in its removal order.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Expiry {
    at_ms: i64,
    request: String,
}

fn entry_key(sequence: u64) -> String {
    format!("{ENTRIES}{sequence:020}")
}

fn leaf_prefix(sequence: u64) -> String {
    format!("{LEAVES}{sequence:020}/")
}

fn leaf_key(sequence: u64, chunk: usize) -> String {
    format!("{}{chunk:04}", leaf_prefix(sequence))
}

fn request_key(request: &str) -> String {
    format!("{REQUESTS}{request}")
}

fn expiry_key(sequence: u64) -> String {
    format!("{EXPIRIES}{sequence:020}")
}

/// Split a leaf into the documents that [`Append`] stores.
pub(crate) fn encode_leaf(leaf: &Bytes) -> Vec<String> {
    leaf.chunks(CHUNK)
        .map(|part| STANDARD.encode(part))
        .collect()
}

/// Join leaf documents and prove that they are the bytes that `leaf` names.
pub(crate) fn decode_leaf(leaf: &CapsulePointer, chunks: &[String]) -> Result<Bytes> {
    let mut bytes = Vec::with_capacity(chunks.len() * CHUNK);
    for chunk in chunks {
        STANDARD
            .decode_vec(chunk, &mut bytes)
            .map_err(|_| Error::Invalid("Git log leaf is not base64"))?;
    }
    if bytes.len() as u64 != leaf.size() || blake3::hash(&bytes).to_hex().as_str() != leaf.hash() {
        return Err(Error::Invalid("Git log leaf differs from its publication"));
    }
    Ok(bytes.into())
}

/// Require an installed log and end its session, so that a late append fails.
/// The caller's decision commits in this transaction.
pub(super) fn settle(context: &Transaction<'_>) -> Result<bool> {
    let Some(mut state) = context.document::<State>(STATE)? else {
        return Ok(true);
    };
    if !state.is_settled() {
        return Ok(false);
    }
    state.end_session();
    context.put_document(STATE, &state)?;
    Ok(true)
}

/// Pushes that one owner session commits together.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    pub(crate) session: Uuid,
    /// Next sequence when this session loaded the log.
    pub(crate) opened: u64,
    /// Owner epoch of the submitting process, whose clocks [`Authority`] uses.
    pub(crate) epoch: u64,
    /// Exact policy that the owner evaluated for each push.
    pub(crate) policy: PolicyVersion,
    /// Whether the owner took pull requests for ones that can merge automatically.
    pub(crate) auto_merge: bool,
    /// Latest contiguous entry that the owner has installed.
    pub(crate) applied: u64,
    /// Latest position that the session knew when it sent this group.
    pub(crate) seen: u64,
    /// No two of them change the same ref.
    pub(crate) pushes: Vec<Submission>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    pub(crate) authority: Authority,
    pub(crate) events: git_publication::Events,
    pub(crate) replaces: bool,
    /// Digest of the client's request. A client that lost its reply repeats it.
    pub(crate) request: String,
    pub(crate) transaction: CapsuleTransaction,
    pub(crate) entry: Entry,
    pub(crate) leaf: Vec<String>,
    /// Records that commit with the push, so that no reader has to prove its plan.
    pub(crate) hints: Hints,
    pub(crate) closure: Option<commits::Reservation>,
    /// Configured webhook destinations, if the server sends webhooks.
    pub(crate) webhooks: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Accepted {
        sequence: u64,
        /// Whether webhook deliveries of the repository wait for their sender.
        #[serde(default)]
        delivers: bool,
    },
    /// The log moved outside this session. Load it again before retrying.
    Stale,
    /// The repository's policy changed after the owner evaluated it.
    Policy,
    /// The owner has to read access and organization policy again.
    Expired,
    /// A direct publication or the entry limit holds the log.
    Busy,
}

fn validate(input: &Submission) -> Result<()> {
    let invalid = || Error::Invalid("incompatible Git log entry");
    let Entry {
        placement,
        accepted,
        chunks,
    } = &input.entry;
    let edits = input.transaction.edits();
    let plan = input.transaction.plan_id().ok_or_else(invalid)?;
    let transaction = input.transaction.id().map_err(|_| invalid())?;
    let moves = |(edit, moved): (&CapsuleRefEdit, &AcceptedRef)| {
        let name = edit.ref_name();
        (name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
            && crab_git::refname::validate_push_refname(name).is_ok()
            && edit.expected_old() != edit.new_oid()
            && moved.name == name
            && moved.oid.as_deref() == edit.new_oid()
            && moved.peeled_oid.as_deref() == edit.peeled_oid()
    };
    if *placement == 0
        || blake3::Hash::from_hex(&input.request).is_err()
        // The leaf commits to this exact plan and these exact refs.
        || accepted.transaction_id().ok() != Some(transaction.as_str())
        || accepted.leaf.newest_base_root_digest() != input.transaction.base_root_digest()
        || !(1..=MAX_REFS).contains(&edits.len())
        || edits.len() != accepted.refs.len()
        || !edits.iter().zip(&accepted.refs).all(moves)
        || *chunks != input.leaf.len()
        || !input.hints.describe(&input.transaction)
        || input.closure.as_ref().is_some_and(|closure| {
            let publication = &closure.publication;
            // Closures in other repositories depend on organization policy.
            closure.cross.is_some()
                || publication.plan != plan
                || !edits.iter().any(|edit| {
                    publication.reference == edit.ref_name()
                        && publication.before.as_deref() == edit.expected_old()
                        && Some(publication.after.as_str()) == edit.new_oid()
                })
        })
    {
        return Err(invalid());
    }
    if !input.leaf.is_empty() {
        decode_leaf(&accepted.leaf, &input.leaf)?;
    }
    Ok(())
}

impl Submission {
    fn publish_actions(&self, context: &mut Transaction<'_>) -> Result<bool> {
        use super::actions::{lines, publication, push, refresh};
        let observed = &self.events.observed;
        let branch = self.events.push.as_deref();
        let events = branch.into_iter().chain(&observed.tags);
        let edits = self.transaction.edits();
        let has_events = branch.is_some() || !observed.tags.is_empty();
        // Recheck holders at commit. A rewrite or tag replacement can retire
        // a tip needed by an event accepted after this session opened.
        if self.replaces && (has_events || lines::has_open(context)?) {
            return Ok(false);
        }
        if !publication::append(context, edits, observed.continuity.as_ref(), has_events)? {
            return Ok(false);
        }
        if !has_events && observed.pulls.is_none() {
            return Ok(true);
        }
        let invalid = || Error::Invalid("incompatible Git log event");
        let transaction = self.transaction.id().map_err(|_| invalid())?;
        if let Some(changes) = &observed.pulls {
            let attempt = Uuid::now_v7();
            refresh::capture(context, attempt, changes.clone())?;
            refresh::published(context, attempt, &transaction)?;
        }
        for event in events {
            let moved = edits.iter().any(|edit| {
                edit.ref_name() == event.reference
                    && edit.expected_old() == event.origin.previous.as_deref()
                    && edit.new_oid() == Some(event.tag_oid.as_deref().unwrap_or(&event.commit))
                    && edit.peeled_oid().or(edit.new_oid()) == Some(event.commit.as_str())
            });
            if !moved || self.transaction.plan_id() != Some(&event.origin.plan) {
                return Err(invalid());
            }
            if !push::reserve(context, event)? {
                return Ok(false);
            }
            push::published(
                context,
                event.clone(),
                transaction.clone(),
                true,
                &Default::default(),
            )?;
        }
        Ok(true)
    }
}

impl State {
    /// Store one validated push with its records, and return its position.
    fn record(&mut self, context: &mut Transaction<'_>, mut push: Submission) -> Result<u64> {
        let sequence = self.next;
        self.next += 1;
        for (chunk, part) in push.leaf.iter().enumerate() {
            context.put_document(&leaf_key(sequence, chunk), part)?;
        }
        context.put_document(&entry_key(sequence), &push.entry)?;
        let plan = push.transaction.plan_id().map(str::to_owned);
        let changes = webhooks::changes(&push.transaction);
        // The same request can be valid again after its refs moved back.
        let receipt = Receipt {
            sequence,
            transaction: push.transaction,
        };
        context.put_document(&request_key(&push.request), &receipt)?;
        let expiry = Expiry {
            at_ms: context.now_ms().saturating_add(RECEIPT_TTL_MS),
            request: push.request,
        };
        context.put_document(&expiry_key(sequence), &expiry)?;
        if let Some(recent) = &mut push.hints.recent {
            let transaction = push.entry.accepted.transaction_id();
            recent.intent.transaction = transaction.ok().map(str::to_owned);
        }
        push.hints.record(context);
        if let (Some(plan), Some(destinations)) = (plan, push.webhooks) {
            webhooks::push_committed(context, &plan, changes, destinations)?;
        }
        if let Some(closure) = push.closure {
            commits::close_committed(context, closure)?;
        }
        Ok(sequence)
    }
}

/// Outcomes of a group that ran before, if this is its repetition.
///
/// The owner repeats an append whose reply was lost, and the first one may have
/// committed. Its pushes then left receipts with their transactions, which no other
/// attempt shares.
fn repeated(
    context: &Transaction<'_>,
    group: &Group,
) -> Result<Option<MutationResult<Vec<Outcome>>>> {
    let mut sequences = Vec::with_capacity(group.pushes.len());
    for push in &group.pushes {
        sequences.push(
            match context.document::<Receipt>(&request_key(&push.request))? {
                Some(receipt) if receipt.transaction == push.transaction => Some(receipt.sequence),
                // The refs of a push stay locked until its append has returned. So if
                // the same request has committed since, nobody waits for this one.
                Some(receipt) if receipt.sequence > group.seen => {
                    let outcomes = vec![Outcome::Stale; group.pushes.len()];
                    return Ok(Some(MutationResult::Rejected(outcomes)));
                }
                _ => None,
            },
        );
    }
    if sequences.iter().all(Option::is_none) {
        return Ok(None);
    }
    let delivers = webhooks::is_due(context)?;
    let outcomes = sequences.into_iter().map(|sequence| match sequence {
        Some(sequence) => Outcome::Accepted { sequence, delivers },
        // The first append refused it.
        None => Outcome::Expired,
    });
    Ok(Some(MutationResult::Success(outcomes.collect())))
}

/// Delete the oldest expired receipts after a group has added `new` ones.
fn expire_receipts(context: &Transaction<'_>, new: usize) -> Result<()> {
    // More removals than new receipts always catch up with a busier past.
    let limit = (2 * new).min(MAX_EXPIRED);
    for (key, expired) in context.documents_after::<Expiry>(EXPIRIES, None, limit)? {
        if expired.at_ms > context.now_ms() {
            break;
        }
        let receipt = request_key(&expired.request);
        // A later publication of this request has its own expiry.
        if let Some(latest) = context.document::<Receipt>(&receipt)?
            && expiry_key(latest.sequence) == key
        {
            context.delete_document(&receipt)?;
        }
        context.delete_document(&key)?;
    }
    Ok(())
}

/// Commit pushes, and tell the outcome of each in order.
///
/// The owner may show an accepted push as soon as this succeeds. An error commits none.
pub(crate) struct Append;

impl Mutation for Append {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 517;
    type Input = Group;
    type Output = Vec<Outcome>;

    fn execute(
        context: &mut Transaction<'_>,
        group: Group,
    ) -> Result<MutationResult<Vec<Outcome>>> {
        let count = group.pushes.len();
        if group.session.is_nil() || !(1..=MAX_GROUP).contains(&count) {
            return Err(Error::Invalid("incompatible Git log group"));
        }
        group.pushes.iter().try_for_each(validate)?;
        if let Some(outcomes) = repeated(context, &group)? {
            return Ok(outcomes);
        }
        let refuse = |outcome| Ok(MutationResult::Rejected(vec![outcome; count]));
        if context.owner_epoch()? != group.epoch {
            return refuse(Outcome::Stale);
        }
        if git_publication::undecided(context)? {
            return refuse(Outcome::Busy);
        }
        let mut state: State = context.document(STATE)?.unwrap_or_default();
        if state.session != group.session {
            // Only a session that saw every earlier entry may take over. An
            // append from the session it replaces then fails here.
            if state.next != group.opened {
                return refuse(Outcome::Stale);
            }
            state.session = group.session;
        }
        if git_publication::current_policy(context)? != Some(group.policy)
            || merge_methods::load(context)?.auto_merge != group.auto_merge
        {
            return refuse(Outcome::Policy);
        }
        state.advance(group.applied)?;
        state.trim(context, APPEND_TRIM * count as u64)?;
        let first = state.next;
        let mut outcomes = Vec::with_capacity(count);
        // Earliest end of an authority that an accepted push relies on.
        let mut granted: Option<Authority> = None;
        for push in group.pushes {
            let authority = push.authority;
            // One authority that ends before the commit would refuse the whole group.
            outcomes.push(if !authority.lasts(GROUP_TIME) {
                Outcome::Expired
            } else if state.next - state.applied > MAX_PENDING {
                Outcome::Busy
            } else {
                granted = Some(granted.map_or(authority, |earlier| earlier.min(authority)));
                // A direct retry settles the log first. Roll back the whole
                // group, including reservations made by earlier members.
                if !push.publish_actions(context)? {
                    return refuse(Outcome::Busy);
                }
                Outcome::Accepted {
                    sequence: state.record(context, push)?,
                    delivers: false,
                }
            });
        }
        let Some(granted) = granted else {
            return Ok(MutationResult::Rejected(outcomes));
        };
        context.put_document(STATE, &state)?;
        expire_receipts(context, (state.next - first) as usize)?;
        // Asking the Cell after each push would delay the next append.
        let is_due = webhooks::is_due(context)?;
        for outcome in &mut outcomes {
            if let Outcome::Accepted { delivers, .. } = outcome {
                *delivers = is_due;
            }
        }
        // Storing them took time too, and only the commit makes them count.
        if !granted.is_current() {
            return refuse(Outcome::Expired);
        }
        Ok(MutationResult::Success(outcomes))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mark {
    pub(crate) epoch: u64,
    pub(crate) applied: u64,
}

/// Record installed entries and end the session once the origin has every entry.
///
/// Repeat this until the state has ended: each call deletes a bounded number of
/// entries. Returns nothing if the repository moved to another owner epoch.
pub(crate) struct Settle;

impl Mutation for Settle {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 518;
    type Input = Mark;
    type Output = Option<State>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Mark,
    ) -> Result<MutationResult<Option<State>>> {
        if context.owner_epoch()? != input.epoch {
            return Ok(MutationResult::Rejected(None));
        }
        let mut state: State = context.document(STATE)?.unwrap_or_default();
        state.advance(input.applied)?;
        state.trim(context, SETTLE_TRIM)?;
        if state.is_settled() && state.trimmed == state.applied {
            state.end_session();
        }
        context.put_document(STATE, &state)?;
        Ok(MutationResult::Success(Some(state)))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub(crate) epoch: u64,
    pub(crate) state: State,
    /// Uninstalled entries after the requested sequence, in order.
    pub(crate) entries: Vec<(u64, Entry)>,
}

/// Load uninstalled entries after a sequence. A short page is the last one.
pub(crate) struct Load;

/// A result has to hold this many entries of any size, or nobody can recover the log.
pub(crate) const PAGE: usize = 15;
const _: () = assert!(PAGE * MAX_DOCUMENT_BYTES < MAX_RESULT_BYTES);

impl Read for Load {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 519;
    type Input = u64;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, after: u64) -> Result<Page> {
        let state: State = context.document(STATE)?.unwrap_or_default();
        // Installed entries can wait for their deletion.
        let after = entry_key(after.max(state.applied));
        let entries = context
            .documents_after::<Entry>(ENTRIES, Some(&after), PAGE)?
            .into_iter()
            .map(|(key, entry)| {
                let sequence = key
                    .strip_prefix(ENTRIES)
                    .and_then(|value| value.parse().ok())
                    .ok_or(Error::Invalid("invalid Git log key"))?;
                Ok((sequence, entry))
            })
            .collect::<Result<_>>()?;
        Ok(Page {
            epoch: context.owner_epoch()?,
            state,
            entries,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeafInput {
    pub(crate) sequence: u64,
    /// Chunks already read.
    pub(crate) skip: usize,
}

/// Read a bounded run of leaf documents for recovery.
pub(crate) struct Leaf;

impl Read for Leaf {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 526;
    type Input = LeafInput;
    type Output = Vec<String>;

    fn execute(context: &mut Transaction<'_>, input: LeafInput) -> Result<Vec<String>> {
        let after = input
            .skip
            .checked_sub(1)
            .map(|chunk| leaf_key(input.sequence, chunk));
        Ok(context
            .documents_after::<String>(
                &leaf_prefix(input.sequence),
                after.as_deref(),
                CHUNKS_PER_PAGE,
            )?
            .into_iter()
            .map(|(_, chunk)| chunk)
            .collect())
    }
}

/// Find the latest transaction that committed one client request. It outlives its entry.
pub(crate) struct FindRequest;

impl Read for FindRequest {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 527;
    type Input = String;
    type Output = Option<CapsuleTransaction>;

    fn execute(context: &mut Transaction<'_>, request: String) -> Result<Self::Output> {
        let receipt = context.document::<Receipt>(&request_key(&request))?;
        Ok(receipt.map(|receipt| receipt.transaction))
    }
}

#[cfg(test)]
#[path = "git_log_tests.rs"]
pub(super) mod tests;
