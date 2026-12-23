//! Durable log of Git publications that the repository owner installs at the origin later.
//!
//! An accepted entry is a committed push. The owner answers reads from it and
//! writes its leaf and ref head to object storage afterwards. One owner session
//! extends the log at a time. A publication that writes the origin directly must
//! find the log settled and ends that session.

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use crab_coordination::write_coordinator::CoordinatedCapsulePublication;
use crab_metadata::capsule_protocol::{AcceptedRefHead, CapsuleRefEdit, CapsuleTransaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    collaboration::links::commits,
    git_publication::{self, Hints, PolicyVersion},
    webhooks,
};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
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
pub(crate) const MAX_PENDING: u64 = 256;
/// Refs that one entry can change. This bounds its document and a page of entries.
pub(crate) const MAX_REFS: usize = 8;
/// How long a client can repeat a push and learn that it already committed.
const RECEIPT_TTL_MS: i64 = 60 * 60 * 1000;
/// How long a push may rely on the access and organization policy that it read.
///
/// Every host must use the same limit, because a change to either waits for it.
const AUTHORITY_TTL: Duration = Duration::from_millis(500);

/// Moment until which a push may commit, on the clock of its owner's process.
///
/// Access and organization policy live in other Cells, so an append cannot prove
/// them itself. It proves instead that they were read a moment ago.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Authority(u64);

impl Authority {
    fn clock() -> Duration {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        START.elapsed()
    }

    /// Take this before the first read that authorizes the push.
    pub(crate) fn begin() -> Self {
        Self((Self::clock() + AUTHORITY_TTL).as_millis() as u64)
    }

    pub(crate) fn is_current(self) -> bool {
        Self::clock().as_millis() < u128::from(self.0)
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
}

impl Default for State {
    fn default() -> Self {
        Self {
            session: Uuid::nil(),
            next: 1,
            applied: 0,
        }
    }
}

impl State {
    pub(crate) fn is_settled(&self) -> bool {
        self.applied + 1 == self.next
    }

    /// Take one position for a settled log, so that no earlier session can append.
    fn end_session(&mut self) {
        self.session = Uuid::nil();
        self.applied = self.next;
        self.next += 1;
    }
}

/// One accepted publication, without its leaf bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) placement: u64,
    pub(crate) publication: CoordinatedCapsulePublication,
    pub(crate) heads: Vec<AcceptedRefHead>,
    /// Leaf documents beside this entry. Zero means that the origin has the leaf.
    pub(crate) chunks: usize,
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

/// Join leaf documents and prove that they are the bytes the publication names.
pub(crate) fn decode_leaf(
    publication: &CoordinatedCapsulePublication,
    chunks: &[String],
) -> Result<Bytes> {
    let mut leaf = Vec::with_capacity(chunks.len() * CHUNK);
    for chunk in chunks {
        STANDARD
            .decode_vec(chunk, &mut leaf)
            .map_err(|_| Error::Invalid("Git log leaf is not base64"))?;
    }
    if leaf.len() as u64 != publication.run_size
        || blake3::hash(&leaf).to_hex().as_str() != publication.run_hash
    {
        return Err(Error::Invalid("Git log leaf differs from its publication"));
    }
    Ok(leaf.into())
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

/// Drop entries that the origin has. An older mark changes nothing.
fn advance(context: &Transaction<'_>, state: &mut State, applied: u64) -> Result<()> {
    if applied >= state.next {
        return Err(Error::Invalid("Git log mark exceeds its entries"));
    }
    while state.applied < applied {
        state.applied += 1;
        let key = entry_key(state.applied);
        // A settled publication takes a position without leaving an entry.
        let Some(entry) = context.document::<Entry>(&key)? else {
            continue;
        };
        for chunk in 0..entry.chunks {
            context.delete_document(&leaf_key(state.applied, chunk))?;
        }
        context.delete_document(&key)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    pub(crate) session: Uuid,
    /// Next sequence when this session loaded the log.
    pub(crate) opened: u64,
    /// Owner epoch of the submitting process, whose clock `authority` uses.
    pub(crate) epoch: u64,
    pub(crate) authority: Authority,
    /// Exact policy that the owner evaluated for this push.
    pub(crate) policy: PolicyVersion,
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
    /// Latest contiguous entry that the owner has installed.
    pub(crate) applied: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Accepted {
        sequence: u64,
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

fn validate(input: &Submission) -> Result<&str> {
    let invalid = || Error::Invalid("incompatible Git log entry");
    let Entry {
        placement,
        publication,
        heads,
        chunks,
    } = &input.entry;
    let edits = input.transaction.edits();
    let plan = input.transaction.plan_id().ok_or_else(invalid)?;
    let transaction = input.transaction.id().map_err(|_| invalid())?;
    // The descriptor commits to this exact plan and these exact refs.
    let installs = |(edit, accepted): (&CapsuleRefEdit, &AcceptedRefHead)| {
        let name = edit.ref_name();
        let shown = accepted.head.visible(&std::collections::BTreeSet::new());
        (name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
            && crab_git::refname::validate_push_refname(name).is_ok()
            && edit.expected_old() != edit.new_oid()
            && accepted.head.ref_name() == name
            && accepted.head.prepared_activation_id().is_none()
            && shown.oid() == edit.new_oid()
            && shown.transaction_id() == Some(transaction.as_str())
    };
    if input.session.is_nil()
        || *placement == 0
        || blake3::Hash::from_hex(&input.request).is_err()
        || input.transaction.base_root_digest() != publication.base_root_digest
        || transaction != publication.transaction_id
        || !(1..=MAX_REFS).contains(&edits.len())
        || edits.len() != heads.len()
        || !edits.iter().zip(heads).all(installs)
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
        decode_leaf(publication, &input.leaf)?;
    }
    Ok(plan)
}

/// Commit one push. The owner may show it as soon as this succeeds.
pub(crate) struct Append;

impl Mutation for Append {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 517;
    type Input = Submission;
    type Output = Outcome;

    fn execute(
        context: &mut Transaction<'_>,
        mut input: Submission,
    ) -> Result<MutationResult<Outcome>> {
        let plan = validate(&input)?.to_owned();
        if context.owner_epoch()? != input.epoch {
            return Ok(MutationResult::Rejected(Outcome::Stale));
        }
        if !input.authority.is_current() {
            return Ok(MutationResult::Rejected(Outcome::Expired));
        }
        if git_publication::undecided(context)? {
            return Ok(MutationResult::Rejected(Outcome::Busy));
        }
        let mut state: State = context.document(STATE)?.unwrap_or_default();
        if state.session != input.session {
            // Only a session that saw every earlier entry may take over. An
            // append from the session it replaces then fails here.
            if state.next != input.opened {
                return Ok(MutationResult::Rejected(Outcome::Stale));
            }
            state.session = input.session;
        }
        if git_publication::current_policy(context)? != Some(input.policy) {
            return Ok(MutationResult::Rejected(Outcome::Policy));
        }
        advance(context, &mut state, input.applied)?;
        let sequence = state.next;
        if sequence - state.applied > MAX_PENDING {
            return Ok(MutationResult::Rejected(Outcome::Busy));
        }
        state.next += 1;
        for (chunk, part) in input.leaf.iter().enumerate() {
            context.put_document(&leaf_key(sequence, chunk), part)?;
        }
        context.put_document(&entry_key(sequence), &input.entry)?;
        let changes = webhooks::changes(&input.transaction);
        // The same request can be valid again after its refs moved back.
        let receipt = Receipt {
            sequence,
            transaction: input.transaction,
        };
        context.put_document(&request_key(&input.request), &receipt)?;
        let expiry = Expiry {
            at_ms: context.now_ms().saturating_add(RECEIPT_TTL_MS),
            request: input.request,
        };
        context.put_document(&expiry_key(sequence), &expiry)?;
        // Two removals for each new receipt always catch up with a busier past.
        for (key, expired) in context.documents_after::<Expiry>(EXPIRIES, None, 2)? {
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
        context.put_document(STATE, &state)?;
        if let Some(recent) = &mut input.hints.recent {
            recent.intent.transaction = Some(input.entry.publication.transaction_id);
        }
        input.hints.record(context);
        if let Some(destinations) = input.webhooks {
            webhooks::push_committed(context, &plan, changes, destinations)?;
        }
        if let Some(closure) = input.closure {
            commits::close_committed(context, closure)?;
        }
        Ok(MutationResult::Success(Outcome::Accepted { sequence }))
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
/// Returns nothing if the repository moved to another owner epoch.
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
        advance(context, &mut state, input.applied)?;
        if state.is_settled() {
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

pub(crate) const PAGE: usize = 51;

impl Read for Load {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 519;
    type Input = u64;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, after: u64) -> Result<Page> {
        let entries = context
            .documents_after::<Entry>(ENTRIES, Some(&entry_key(after)), PAGE)?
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
            state: context.document(STATE)?.unwrap_or_default(),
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
mod tests;
