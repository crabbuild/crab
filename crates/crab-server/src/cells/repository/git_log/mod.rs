//! Durable log of Git publications that the repository owner installs at the origin later.
//!
//! An accepted entry is a committed push. The owner answers reads from it and
//! writes its leaf and ref head to object storage afterwards. Some later append then
//! files it together with others: it moves the hints of these pushes to where readers
//! look for them and leaves only receipts in the log. One owner session extends the
//! log at a time. A publication that writes the origin directly must find every entry
//! filed and ends that session.

mod record;
mod shipped;

use std::{
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crab_git::receive_wire::MAX_COMMANDS;
use crab_metadata::capsule_protocol::{
    AcceptedPublication, AcceptedRef, CapsuleRefEdit, CapsuleTransaction,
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
    application::{MAX_RESULT_BYTES, Mutation, MutationResult, Read, Transaction},
};
pub(crate) use record::Leaf;
pub(super) use record::unfiled;
use record::{Header, Names, Record};

const STATE: &str = "git/log/state";

/// Largest leaf kept in the Cell. The owner stores a larger one before appending.
pub(crate) const MAX_LEAF: usize = 1024 * 1024;
/// Accepted entries that the origin may lack. This bounds recovery work.
///
/// Half of them can gather while the owner installs the others. A single disk takes
/// about five seconds to install pushes to 256 branches, and a busy repository gets
/// more than 600 pushes a second.
pub(crate) const MAX_PENDING: u64 = 8192;
/// Refs of new pushes after which an append files older ones. Pushes that are filed
/// together share the pages that they change, but hold up every push behind them.
const APPEND_WORK: u64 = 32;
/// Refs of installed pushes that one [`Settle`] files, unless a single push has more.
const SETTLE_WORK: u64 = 256;
/// Pushes that one [`Append`] can commit. This bounds how long it holds up the Cell.
pub(crate) const MAX_GROUP: usize = 32;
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

    /// Whether the Cell has enough time left to start committing this push.
    pub(crate) fn can_append(self) -> bool {
        self.lasts(GROUP_TIME)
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
    /// These entries are filed as well.
    trimmed: u64,
    /// Work of new entries since an append last filed older ones, see [`Record::work`].
    ///
    /// Released versions do not know this field. They refuse the log because of it,
    /// instead of missing the pushes that only its records hold.
    #[serde(default)]
    owed: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            session: Uuid::nil(),
            next: 1,
            applied: 0,
            trimmed: 0,
            owed: 0,
        }
    }
}

impl State {
    pub(crate) fn is_settled(&self) -> bool {
        self.applied + 1 == self.next
    }

    /// Whether no session extends this log and none of its entries has to be filed.
    pub(crate) fn has_ended(&self) -> bool {
        self.session.is_nil() && self.is_filed()
    }

    fn is_filed(&self) -> bool {
        self.is_settled() && self.trimmed == self.applied
    }

    /// Take one position of a filed log, so that no earlier session can append.
    fn end_session(&mut self) {
        *self = Self {
            session: Uuid::nil(),
            next: self.next + 1,
            applied: self.next,
            trimmed: self.next,
            owed: 0,
        };
    }

    /// Note entries that the origin has. An older mark changes nothing.
    fn advance(&mut self, applied: u64) -> Result<()> {
        if applied >= self.next {
            return Err(Error::Invalid("Git log mark exceeds its entries"));
        }
        self.applied = self.applied.max(applied);
        Ok(())
    }

    /// File installed entries, the oldest first, for at most `work` unless one takes more.
    fn file(&mut self, context: &mut Transaction<'_>, work: u64) -> Result<()> {
        if self.trimmed == self.applied {
            return Ok(());
        }
        shipped::expire(context)?;
        self.trimmed = match shipped::delete(context, self.applied)? {
            Some(last) => last,
            None => record::file(context, self.applied, work)?,
        };
        Ok(())
    }
}

/// One accepted publication, without its leaf bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) placement: u64,
    pub(crate) accepted: AcceptedPublication,
}

impl Entry {
    /// Whether the log can hold this entry together with its leaf.
    pub(crate) fn fits(&self, leaf: Option<&Leaf>) -> bool {
        let leaf = leaf.map_or(0, Leaf::text_len);
        serde_json::to_vec(self).is_ok_and(|json| json.len() + leaf <= ENTRY_TEXT)
    }
}

/// Require a filed log and end its session, so that a late append fails.
/// The caller's decision commits in this transaction.
pub(super) fn settle(context: &Transaction<'_>) -> Result<bool> {
    let Some(mut state) = context.document::<State>(STATE)? else {
        return Ok(true);
    };
    if !state.is_filed() {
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
    /// Latest position that the owner knew when it first sent this push. If an earlier
    /// attempt committed, it stands behind that.
    pub(crate) seen: u64,
    pub(crate) transaction: CapsuleTransaction,
    pub(crate) entry: Entry,
    /// Nothing if the origin has the leaf.
    pub(crate) leaf: Option<Leaf>,
    /// Records that commit with the push, so that no reader has to prove its plan.
    pub(crate) hints: Hints,
    pub(crate) closure: Option<commits::Reservation>,
    /// Configured webhook destinations, if the server sends webhooks.
    pub(crate) webhooks: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    ReleaseLocked,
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

/// Check a push, and return its names.
fn validate(input: &Submission) -> Result<Names> {
    let invalid = || Error::Invalid("incompatible Git log entry");
    let digest = |hex: &str| blake3::Hash::from_hex(hex).map_err(|_| invalid());
    let Entry {
        placement,
        accepted,
    } = &input.entry;
    let edits = input.transaction.edits();
    let plan = input.transaction.plan_id().ok_or_else(invalid)?;
    let transaction = input.transaction.id().map_err(|_| invalid())?;
    let names = Names {
        request: digest(&input.request)?,
        transaction: digest(&transaction)?,
    };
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
        // The leaf commits to this exact plan and these exact refs.
        || accepted.transaction_id().ok() != Some(transaction.as_str())
        || accepted.leaf.newest_base_root_digest() != input.transaction.base_root_digest()
        || !(1..=MAX_COMMANDS).contains(&edits.len())
        || edits.len() != accepted.refs.len()
        || !edits.iter().zip(&accepted.refs).all(moves)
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
    if let Some(leaf) = &input.leaf {
        leaf.unpack(&accepted.leaf)?;
    }
    Ok(names)
}

impl Submission {
    /// Reserve what this push starts. Returns false if only a direct publication can.
    fn publish_events(&self, context: &mut Transaction<'_>) -> Result<bool> {
        use super::actions::{lines, publication, push, refresh};
        let changes = self.transaction.edits().len();
        if self.webhooks.is_some() && !webhooks::can_deliver(context, changes)? {
            return Ok(false);
        }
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
    /// Store one validated push, and return its position.
    fn record(
        &mut self,
        context: &mut Transaction<'_>,
        mut push: Submission,
        names: Names,
    ) -> Result<u64> {
        let sequence = self.next;
        self.next += 1;
        if let Some(recent) = &mut push.hints.recent {
            recent.intent.transaction = Some(names.transaction.to_string());
        }
        let record = Record {
            names,
            header: Header {
                at_ms: context.now_ms(),
                entry: push.entry,
                hints: push.hints,
            },
            leaf: push.leaf,
        };
        record.put(context, sequence)?;
        self.owed += record.work();
        if let (Some(plan), Some(destinations)) = (push.transaction.plan_id(), push.webhooks) {
            let changes = webhooks::changes(&push.transaction);
            webhooks::push_committed(context, plan, changes, destinations)?;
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
/// committed. The transactions of its pushes tell, which no other attempt shares.
fn repeated(
    context: &Transaction<'_>,
    state: &State,
    group: &Group,
    names: &[Names],
) -> Result<Option<MutationResult<Vec<Outcome>>>> {
    let seen = group.pushes.iter().map(|push| push.seen).min();
    let seen = seen.unwrap_or_default();
    if state.next - 1 <= seen {
        return Ok(None);
    }
    let mut sequences = vec![None; names.len()];
    let is_outdated = record::find(context, |sequence, found| {
        if sequence <= seen {
            return Some(false);
        }
        let mut pushes = group.pushes.iter().zip(names);
        let push = pushes
            .position(|(push, names)| push.seen < sequence && names.request == found.request)?;
        // The refs of a push stay locked until its append has returned. So if the same
        // request has committed since, nobody waits for this one.
        if names[push].transaction != found.transaction {
            return Some(true);
        }
        sequences[push] = Some(sequence);
        None
    })?;
    if is_outdated == Some(true) {
        let outcomes = vec![Outcome::Stale; names.len()];
        return Ok(Some(MutationResult::Rejected(outcomes)));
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
        let names = group.pushes.iter().map(validate);
        let names = names.collect::<Result<Vec<_>>>()?;
        let mut state: State = context.document(STATE)?.unwrap_or_default();
        if let Some(outcomes) = repeated(context, &state, &group, &names)? {
            return Ok(outcomes);
        }
        let refuse = |outcome| Ok(MutationResult::Rejected(vec![outcome; count]));
        if context.owner_epoch()? != group.epoch {
            return refuse(Outcome::Stale);
        }
        if git_publication::undecided(context)? {
            return refuse(Outcome::Busy);
        }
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
        // An earlier push of many refs can take longer to file than an authority lasts.
        // So do this before looking at any, and keep it if all of them have ended.
        let files = state.owed >= APPEND_WORK;
        if files {
            // More than new pushes added, so that a log that fell behind catches up.
            state.file(context, state.owed + state.owed / 2)?;
            state.owed = 0;
        }
        let mut outcomes = Vec::with_capacity(count);
        // Earliest end of an authority that an accepted push relies on.
        let mut granted: Option<Authority> = None;
        for (push, names) in group.pushes.into_iter().zip(names) {
            let mut locked = false;
            for edit in push.transaction.edits() {
                if let Some(tag) = edit.ref_name().strip_prefix("refs/tags/")
                    && !super::releases::protection::permits(context, tag, None, false)?
                {
                    locked = true;
                    break;
                }
            }
            let authority = push.authority;
            // One authority that ends before the commit would refuse the whole group.
            outcomes.push(if locked {
                Outcome::ReleaseLocked
            } else if !authority.can_append() {
                Outcome::Expired
            } else if state.next - state.applied > MAX_PENDING {
                Outcome::Busy
            } else {
                granted = Some(granted.map_or(authority, |earlier| earlier.min(authority)));
                // A direct retry settles the log first. Roll back the whole
                // group, including reservations made by earlier members.
                if !push.publish_events(context)? {
                    return refuse(Outcome::Busy);
                }
                Outcome::Accepted {
                    sequence: state.record(context, push, names)?,
                    delivers: false,
                }
            });
        }
        if granted.is_none() && !files {
            return Ok(MutationResult::Rejected(outcomes));
        }
        context.put_document(STATE, &state)?;
        // Asking the Cell after each push would delay the next append.
        let is_due = webhooks::is_due(context)?;
        for outcome in &mut outcomes {
            if let Outcome::Accepted { delivers, .. } = outcome {
                *delivers = is_due;
            }
        }
        // Storing them took time too, and only the commit makes them count.
        if granted.is_some_and(|granted| !granted.is_current()) {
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
/// Repeat this until the state has ended: each call files a bounded number of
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
        state.file(context, SETTLE_WORK)?;
        if state.is_filed() {
            state.end_session();
        }
        context.put_document(STATE, &state)?;
        Ok(MutationResult::Success(Some(state)))
    }
}

/// Position, entry and leaf of a push. Without the leaf, the origin has it.
pub(crate) type Logged = (u64, Entry, Option<Leaf>);

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub(crate) epoch: u64,
    pub(crate) state: State,
    /// Uninstalled entries after the requested sequence, in order.
    pub(crate) entries: Vec<Logged>,
}

/// Load uninstalled entries after a sequence. The last page is empty.
pub(crate) struct Load;

/// Text of the entries that complete a page.
const PAGE: usize = 512 * 1024;
/// Text of the largest entry with its leaf. A result has to hold it behind the others,
/// or nobody can recover the log.
const ENTRY_TEXT: usize = MAX_RESULT_BYTES - PAGE - 32 * 1024;

/// Take the first entries that make up a page.
fn page(entries: impl Iterator<Item = Result<Logged>>) -> Result<Vec<Logged>> {
    let mut page = Vec::new();
    let mut text = 0;
    for entry in entries {
        let entry = entry?;
        text += serde_json::to_vec(&entry)?.len();
        page.push(entry);
        if text >= PAGE {
            break;
        }
    }
    Ok(page)
}

impl Read for Load {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 519;
    type Input = u64;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, after: u64) -> Result<Page> {
        let state: State = context.document(STATE)?.unwrap_or_default();
        // Installed entries can wait to be filed.
        let after = after.max(state.applied);
        let mut entries = page(shipped::after(context, after)?)?;
        if entries.is_empty() {
            let records = record::after(context, after)?;
            entries = page(records.map(|record| {
                let (sequence, Record { header, leaf, .. }) = record?;
                Ok((sequence, header.entry, leaf))
            }))?;
        }
        Ok(Page {
            epoch: context.owner_epoch()?,
            state,
            entries,
        })
    }
}

/// Find the latest transaction that committed one client request. It outlives its entry.
pub(crate) struct FindRequest;

impl Read for FindRequest {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 527;
    type Input = String;
    type Output = Option<String>;

    fn execute(context: &mut Transaction<'_>, request: String) -> Result<Self::Output> {
        let digest = blake3::Hash::from_hex(&request)
            .map_err(|_| Error::Invalid("invalid Git request digest"))?;
        let found = record::find(context, |_, push| {
            (push.request == digest).then_some(push.transaction)
        })?;
        match found {
            Some(transaction) => Ok(Some(transaction.to_string())),
            None => shipped::find(context, &request),
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
