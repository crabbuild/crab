//! Native pushes that the Repository Cell commits before the origin has them.
//!
//! The repository's owner keeps one session while pushes arrive. A push appends its
//! leaf and the refs it moves to the Cell log, and the session's view shows it at once.
//! Pushes that arrive together share one append.
//! A worker brings both to the origin before Git gets success. Successive pushes
//! can share one run while earlier installations are in flight.
//! A publication that writes the origin directly settles the log first, so the two
//! never build on different refs.
//!
//! The view names each push by its own leaf, which the origin may only hold inside a
//! run. The capture and every view of it therefore keep those leaves in memory. The
//! worker replaces the capture by one that names the origin's runs from time to time.
//!
//! After a quiet moment the worker ends the log, so that nobody has to recover it. The
//! session stays open for a while and starts the log again with the next push, which
//! saves that push the requests of another opening.
//!
//! Frequent fetches keep a session open as well. They then find refs in its view
//! instead of reading them from the origin each time.

mod appends;
mod worker;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use bytes::Bytes;
use crab_coordination::PublicationPin;
use crab_lfs::LockRecord;
use crab_metadata::capsule_protocol::{
    CapsulePointer, CapsuleRefHead, CapsuleRun, CapsuleTransaction,
};
use crab_read::capsule_protocol::{CapsuleRepositoryCapture, CapsuleRepositoryView};
use crab_remote::publication::{GcWriters, LogPin};
use crab_storage::{PendingObjects, Store, StoreLayout};
use crab_write::capsule_protocol::LoggedPublication;
use tokio::sync::{
    OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock,
    RwLockReadGuard, Semaphore, watch,
};
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TaskTrackerToken},
};
use uuid::Uuid;

use super::{
    REF_UPDATE_BUDGET, ReceiveError, Result,
    fence::{authority, retire_completed, unavailable},
    publish::{Authorization, active_locks},
};
use crate::{
    cells::{
        self, CellClient,
        repository::{
            collaboration::links::commits,
            git_log::{
                self, Append, Authority, Entry, FindRequest, Group, Leaf, Load, Outcome, Submission,
            },
            git_publication::{Admit, Hints, PolicyVersion},
        },
    },
    repository::{
        GIT_VIEW_LIMITS, Repository,
        settings::{RefPolicy, assemble_ref_policy},
        views::Opened,
    },
    server::{Server, http::owner, webhooks},
    transfer_admission::TransferPermit,
};
use appends::{Appends, REF_BYTES};
use worker::{IDLE, Installer, Worker};

/// Accepted pushes that may wait for the worker before the next one has to wait for room.
/// As many more can be on their way to the origin.
const ROOM: usize = git_log::MAX_PENDING as usize / 2;
/// Leaf bytes of the pushes that wait.
const ROOM_BYTES: usize = 32 * 1024 * 1024;
/// Installed leaves that a view may keep in memory before it names the origin's runs.
const VIEW_BYTES: usize = 32 * 1024 * 1024;
/// Leaves too large for the log that may follow each other on a ref. The origin holds
/// each alone and its head lists them all, so the direct path takes the next one.
const LARGE_LEAVES: usize = 24;
/// Direct publications in a row let the log resume in the first part of each cycle.
const DIRECT_CYCLE: Duration = Duration::from_secs(10);
const RESUME_WINDOW: Duration = Duration::from_secs(2);
/// Bounds the effect of a lock change that another process made without this owner.
const LFS_LOCKS_AGE: Duration = Duration::from_secs(10);
const APPEND_ATTEMPTS: usize = 5;
/// Leaves up to this size take a fraction of a millisecond to compress.
const PACKED_HERE: usize = 64 * 1024;
/// Longest preparation that may keep pushes off the refs that it builds on.
const QUICK_PREPARATION: Duration = Duration::from_millis(500);
/// Git reads within `IDLE` that open a session. One clone makes two of them.
const FREQUENT_READS: usize = 3;
/// How long listings and reads open no session after one of them failed to. A push still
/// tries to.
const EARLY_PAUSE: Duration = Duration::from_secs(10);
/// Longest time between listing refs and asking for their commits.
const LISTED: Duration = Duration::from_secs(30);
/// Views that stay for clients in between. Each one names every ref.
const LISTED_VIEWS: usize = 16;

/// A panic between two field updates cannot leave these maps inconsistent.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Locks by ref name that last as long as someone uses them.
struct Locks<T>(Mutex<HashMap<String, Weak<T>>>);

impl<T> Default for Locks<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T: Default> Locks<T> {
    fn of(&self, name: &str) -> Arc<T> {
        let mut locks = lock(&self.0);
        if let Some(found) = locks.get(name).and_then(Weak::upgrade) {
            return found;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let created = Arc::default();
        locks.insert(name.to_owned(), Arc::downgrade(&created));
        created
    }
}

pub(crate) struct PushLog {
    origin: StoreLayout<Store>,
    live: watch::Sender<Live>,
    /// Serializes recovery, session openings and the start of direct publications.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// A push holds the locks of the refs that it changes from start to end.
    refs: Locks<tokio::sync::Mutex<()>>,
    /// Written while a push that moves the ref enters the log, and read while one
    /// does that builds on the ref's tip.
    tips: Locks<RwLock<()>>,
    /// Names that pushes are creating. Two of them can conflict with each other, and
    /// the locks of their refs do not show that.
    names: Mutex<BTreeSet<String>>,
    lfs_locks: RwLock<Option<LfsLocks>>,
    /// Times of the latest Git reads, oldest first.
    reads: Mutex<[Option<Instant>; FREQUENT_READS]>,
    /// Held while a listing or a read opens a session. Tells when that failed last.
    early: Arc<tokio::sync::Mutex<Option<Instant>>>,
    /// Views before the pushes that took commits away within [`LISTED`], oldest first.
    replaced: Mutex<VecDeque<(Instant, Arc<CapsuleRepositoryView>)>>,
}

#[derive(Default)]
struct Live {
    /// Owner epoch that has a session here or a log that the origin fully holds.
    epoch: Option<u64>,
    session: Option<Arc<Session>>,
    /// Publications that currently write the origin directly.
    direct: usize,
    direct_since: Option<Instant>,
    /// Epoch of a session that ended here before the origin had each of its pushes.
    /// Until someone installs them, a read of the origin could miss a push that its
    /// client already saw accepted.
    behind: Option<u64>,
    /// Pins of such sessions.
    unsettled: Vec<LogPin>,
    /// Until then, an earlier owner can still show the refs that it left.
    leased_until: Option<Instant>,
}

/// One accepted push that the origin may lack.
struct Accepted {
    entry: Entry,
    /// Nothing if the push stored its leaf at the origin before it entered the log.
    leaf: Option<KeptRun>,
}

/// A leaf that waits for the origin.
struct KeptRun {
    /// The worker joins this with others. Reading it from its bytes again would cost
    /// the worker as much as joining it does.
    run: CapsuleRun,
    /// The bytes of `run` for readers, counted by [`LeafMemory::keep`].
    bytes: Bytes,
}

impl Accepted {
    fn bytes(&self) -> usize {
        self.leaf.as_ref().map_or(0, |leaf| leaf.bytes.len())
    }

    /// Serve the leaf to every reader of `capture`.
    async fn show_leaf(&self, capture: &CapsuleRepositoryCapture) -> Result<()> {
        let Some(leaf) = &self.leaf else {
            return Ok(());
        };
        let layout = capture.layout();
        // Every capture of a session starts with a set of its own.
        let pending = layout.store().pending_objects().ok_or_else(unavailable)?;
        let path = layout.capsule_path(self.entry.accepted.leaf.hash());
        Ok(pending.insert(&path, leaf.bytes.clone()).await?)
    }
}

/// Room for the leaves that all sessions of this process keep, in KiB.
pub(crate) struct LeafMemory(Arc<Semaphore>);

impl LeafMemory {
    pub(crate) fn new(bytes: u64) -> Self {
        let size = usize::try_from(bytes / 1024).unwrap_or(usize::MAX);
        Self(Arc::new(Semaphore::new(size.min(Semaphore::MAX_PERMITS))))
    }

    /// Count a leaf until its last reader is done with it, unless there is no room.
    fn keep(&self, leaf: Bytes) -> Option<Bytes> {
        let size = u32::try_from(leaf.len().div_ceil(1024)).ok()?;
        let room = Arc::clone(&self.0).try_acquire_many_owned(size).ok()?;
        Some(Bytes::from_owner(KeptLeaf { leaf, _room: room }))
    }

    /// Leave no room as long as the result lives.
    #[cfg(test)]
    pub(crate) fn fill(&self) -> OwnedSemaphorePermit {
        let size = u32::try_from(self.0.available_permits()).unwrap();
        Arc::clone(&self.0).try_acquire_many_owned(size).unwrap()
    }
}

struct KeptLeaf {
    leaf: Bytes,
    _room: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for KeptLeaf {
    fn as_ref(&self) -> &[u8] {
        &self.leaf
    }
}

#[derive(Default)]
struct Progress {
    /// Name of the session in the Cell's log. It gets another one each time that the
    /// log ends, because no append from before may enter afterwards.
    id: Uuid,
    /// First log position under this name.
    opened: u64,
    /// Accepted entries that the worker has not installed, by log position.
    entries: BTreeMap<u64, Arc<Accepted>>,
    /// How many of these no install has taken yet.
    waiting: usize,
    /// Their leaf bytes.
    bytes: usize,
    /// Leaf bytes that the view keeps in memory although the origin has them. A leaf
    /// without any counts as one, so this is zero only if the view names no leaf.
    kept: usize,
    /// Installed positions above `applied`.
    installed: BTreeSet<u64>,
    /// The origin has every entry up to and including this position.
    applied: u64,
    /// Latest `applied` that the Cell has recorded.
    recorded: u64,
    /// Appends that have not reported their outcome.
    appending: usize,
    /// The worker ends the log. Appends wait until the next one starts.
    ending: bool,
    closing: bool,
    /// An append may have committed without this process knowing its position.
    unresolved: bool,
    /// Times that maintenance may have replaced the root of the view.
    roots: u64,
    /// Latest of these that the view takes into account.
    rebased: u64,
}

impl Progress {
    /// Start behind a log that has ended.
    fn start(&mut self, log: &git_log::State) {
        self.id = Uuid::now_v7();
        self.opened = log.next;
        self.applied = log.applied;
        self.recorded = log.applied;
    }

    /// Whether no push entered the log since it started, and none is on its way.
    fn is_unused(&self) -> bool {
        self.appending == 0 && self.newest() < self.opened
    }

    /// Whether the origin has every push of the log, and none is on its way.
    fn is_quiet(&self) -> bool {
        self.appending == 0 && self.entries.is_empty()
    }

    fn has_room(&self) -> bool {
        // The Cell also counts what the origin got before an earlier push.
        let logged = self.newest() - self.applied;
        self.waiting + self.appending < ROOM
            && logged + (self.appending as u64) < git_log::MAX_PENDING
            && self.bytes < ROOM_BYTES
    }

    /// Latest position of the log that this session knows to be taken.
    fn newest(&self) -> u64 {
        let pending = self.entries.last_key_value().map(|(sequence, _)| *sequence);
        let installed = self.installed.last().copied();
        pending.max(installed).unwrap_or(0).max(self.applied)
    }

    fn accept(&mut self, sequence: u64, accepted: Arc<Accepted>) {
        self.waiting += 1;
        self.bytes += accepted.bytes();
        self.entries.insert(sequence, accepted);
    }

    /// Hand every accepted entry to the worker.
    ///
    /// That makes room at once. An install hardly takes longer if each of its branches
    /// got more pushes, so these gather for the next one while the worker writes.
    fn start_install(&mut self) -> BTreeMap<u64, Arc<Accepted>> {
        self.waiting = 0;
        self.bytes = 0;
        self.entries.clone()
    }

    /// Note entries that the origin has by now.
    fn install<'a>(&mut self, sequences: impl IntoIterator<Item = &'a u64>) {
        for sequence in sequences {
            if let Some(accepted) = self.entries.remove(sequence) {
                self.kept += accepted.bytes().max(1);
            }
            self.installed.insert(*sequence);
        }
        while self.installed.remove(&(self.applied + 1)) {
            self.applied += 1;
        }
    }
}

struct Session {
    epoch: u64,
    placement: u64,
    /// The repository's own rules. Pushes read its organization's rules themselves.
    rules: Arc<RefPolicy>,
    /// Whether pull requests of the repository can merge automatically.
    auto_merge: bool,
    tracks_workflows: bool,
    pin: LogPin,
    /// Pushes that rely on `pin` for objects they upload or build on.
    turns: TaskTracker,
    view: Mutex<Arc<CapsuleRepositoryCapture>>,
    /// Serializes replacements of `view`.
    swap: tokio::sync::Mutex<()>,
    /// The latest Git view of `view`, which the next one continues.
    git_view: tokio::sync::Mutex<Option<Opened>>,
    appends: Appends<Submission>,
    progress: watch::Sender<Progress>,
    /// The worker has stopped. `Live::epoch` tells whether the log is settled.
    closed: CancellationToken,
}

/// Check the whole reply before renewing ownership or waking any group member.
/// A malformed result can still follow a durable commit. Resolve every transaction
/// through the pending-append path instead of pairing a partial reply by position.
fn accepted_count(seen: &[u64], outcomes: &[Outcome]) -> cells::Result<usize> {
    let uncertain = || cells::Error::Pending {
        source: "Git log reply does not match the submitted pushes".into(),
    };
    if seen.len() != outcomes.len() {
        return Err(uncertain());
    }
    let mut count = 0;
    for (index, (before, outcome)) in seen.iter().zip(outcomes).enumerate() {
        let Outcome::Accepted { sequence, .. } = outcome else {
            continue;
        };
        // Replays can have gaps. Two transactions cannot occupy the same position.
        let duplicate = |prior: &Outcome| matches!(prior, Outcome::Accepted {sequence: other, ..} if other == sequence);
        if sequence <= before || outcomes[..index].iter().any(duplicate) {
            return Err(uncertain());
        }
        count += 1;
    }
    Ok(count)
}

impl Session {
    fn view(&self) -> Arc<CapsuleRepositoryCapture> {
        Arc::clone(&lock(&self.view))
    }

    /// Settings that the Cell compares with its own before it takes a push.
    fn policy(&self) -> (PolicyVersion, bool) {
        (self.rules.version(), self.auto_merge)
    }

    /// Open the current refs with their history.
    ///
    /// This costs what was pushed since the previous call. A view opened from
    /// nothing costs what the repository gathered since its last checkpoint.
    async fn git_view(&self) -> crab_read::Result<Opened> {
        let mut git_view = self.git_view.lock().await;
        let refs = self.view();
        // A caller that goes away here leaves the last view for the next one.
        let view = match &*git_view {
            Some(last) if Arc::ptr_eq(&last.refs, &refs) => return Ok(last.clone()),
            Some(last) => refs.git_view_after(&last.view, GIT_VIEW_LIMITS).await,
            None => refs.git_view(GIT_VIEW_LIMITS).await,
        };
        // After a failure, start over from nothing.
        *git_view = None;
        let view = Arc::new(view?);
        Ok(git_view.insert(Opened { refs, view }).clone())
    }

    /// Admit one push, which then keeps the GC pin until it ends.
    fn join(&self) -> Option<TaskTrackerToken> {
        let progress = self.progress.borrow();
        (!progress.closing).then(|| self.turns.token())
    }

    /// Stop admitting appends. The worker installs what was accepted, then closes.
    fn retire(&self, unresolved: bool) {
        self.progress.send_modify(|progress| {
            progress.closing = true;
            // An unused log has no entries that someone would have to find.
            progress.unresolved |= unresolved && !progress.is_unused();
        });
    }

    /// Reserve one append, or return nothing once the session is closing.
    async fn begin(self: &Arc<Self>) -> Option<Slot> {
        let mut changes = self.progress.subscribe();
        loop {
            let reserved = self.progress.send_if_modified(|progress| {
                let reserves = !progress.closing && !progress.ending && progress.has_room();
                progress.appending += usize::from(reserves);
                reserves
            });
            if reserved {
                return Some(Slot(Arc::clone(self)));
            }
            if self.progress.borrow().closing {
                return None;
            }
            // The sender lives in `self`, so this cannot fail.
            let _ = changes.changed().await;
        }
    }

    /// Commit one push, `alone` or with others that wait at the same time.
    ///
    /// Returns nothing if the push has to be sent alone.
    async fn commit(
        &self,
        server: &Server,
        client: &CellClient,
        repository: Uuid,
        push: Submission,
        alone: bool,
    ) -> cells::Result<Option<Outcome>> {
        let queued = Instant::now();
        let send = async |pushes: Vec<Submission>| {
            let queue_ms = queued.elapsed().as_secs_f64() * 1000.0;
            // Queueing can outlast every grant. A mixed group still goes to
            // the Cell, which checks each grant again before accepting it.
            if !pushes.iter().any(|push| push.authority.can_append()) {
                tracing::debug!(
                    count = pushes.len(),
                    queue_ms,
                    "Git push grants expired in queue"
                );
                return Ok(vec![Outcome::Expired; pushes.len()]);
            }
            let (policy, auto_merge) = self.policy();
            // The log cannot end meanwhile, because each of these pushes holds a slot.
            let (session, opened, applied) = {
                let progress = self.progress.borrow();
                (progress.id, progress.opened, progress.applied)
            };
            let seen = pushes.iter().map(|push| push.seen).collect::<Vec<_>>();
            let group = Group {
                session,
                opened,
                epoch: self.epoch,
                policy,
                auto_merge,
                applied,
                pushes,
            };
            let identity = crate::app::mutation_identity().map_err(cells::Error::sdk)?;
            let asked = owner::Moment::now();
            let command = client.command::<Append>(repository, identity, group);
            let sent = Instant::now();
            let outcomes = command.await?.output;
            let command_ms = sent.elapsed().as_secs_f64() * 1000.0;
            let count = accepted_count(&seen, &outcomes)?;
            if count > 0 {
                tracing::debug!(
                    count,
                    submitted = seen.len(),
                    queue_ms,
                    command_ms,
                    "Git push log append committed"
                );
                if let Some(routing) = &server.owner_routing {
                    routing.renew(repository, self.epoch, asked);
                }
                self.progress.send_if_modified(|progress| {
                    progress.recorded = progress.recorded.max(applied);
                    false
                });
            }
            Ok(outcomes)
        };
        if alone {
            return Ok(send(vec![push]).await?.pop());
        }
        let text = push.leaf.as_ref().map_or(0, Leaf::text_len);
        let refs = push.transaction.edits().len();
        let bytes = text + refs * REF_BYTES;
        self.appends.commit(push, bytes, send).await
    }
}

/// One append that the worker waits for before it closes the session.
struct Slot(Arc<Session>);

impl Drop for Slot {
    fn drop(&mut self) {
        let progress = &self.0.progress;
        progress.send_modify(|progress| progress.appending -= 1);
    }
}

/// Keeps pushes off the log while a publication writes the origin directly.
pub(crate) struct Direct(Arc<PushLog>);

impl Drop for Direct {
    fn drop(&mut self) {
        self.0.live.send_modify(|live| {
            live.direct -= 1;
            if live.direct == 0 {
                live.direct_since = None;
            }
        });
    }
}

/// One prepared push of the turn's refs, with the records that commit with it.
pub(super) struct Push {
    pub(super) transaction: CapsuleTransaction,
    pub(super) logged: LoggedPublication,
    pub(super) hints: Hints,
    pub(super) closure: Option<commits::Reservation>,
    pub(super) webhooks: Option<Vec<String>>,
    /// Whether the push takes commits away from a ref.
    pub(super) replaces: bool,
}

/// Wait on the exact owner's installation stream, even if another session opens.
/// Keeping the receiver instead of the turn frees the refs for dependent pushes.
pub(super) struct Installation {
    progress: watch::Receiver<Progress>,
    closed: CancellationToken,
    sequence: u64,
}

impl Installation {
    pub(super) async fn confirm(mut self, cancel: &CancellationToken) -> Result<()> {
        // Later independent writes can finish first. Only the contiguous prefix
        // proves the accepted entry and every dependency have reached the origin.
        let started = Instant::now();
        let result = tokio::select! {
            biased;
            result = self.progress.wait_for(|p| p.applied >= self.sequence) => {
                result.map(|_| ()).map_err(|_| unavailable())
            }
            () = self.closed.cancelled() => Err(unavailable()),
            () = cancel.cancelled() => Err(unavailable()),
        };
        tracing::debug!(
            phase = "durability_wait",
            confirmed = result.is_ok(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git receive phase completed"
        );
        result
    }
}

/// How a push leaves the log.
pub(super) enum Commit {
    Accepted(Installation),
    /// Recovery settled the log and matched the exact transaction.
    Recovered,
    /// Nothing was committed. Only the direct path can decide this push.
    Direct,
    /// Nothing was committed, because refs moved whose tips the push builds on. It has
    /// to be prepared again, either while these refs stay or without other refs.
    Moved(Option<BTreeSet<String>>),
}

/// Keeps a push and the refs that it builds on in order.
///
/// Evidence that starts from another ref's tip can only be read while a ref still
/// shows that tip. The push therefore has to enter the log before that ref moves on.
struct Tips {
    refs: BTreeSet<String>,
    _moved: Vec<OwnedRwLockWriteGuard<()>>,
    _lent: Vec<OwnedRwLockReadGuard<()>>,
}

/// New ref names that no other push can take or conflict with.
struct Names {
    log: Arc<PushLog>,
    created: Vec<String>,
}

impl Drop for Names {
    fn drop(&mut self) {
        let mut names = lock(&self.log.names);
        for name in &self.created {
            names.remove(name);
        }
    }
}

impl PushLog {
    pub(crate) fn new(origin: StoreLayout<Store>) -> Arc<Self> {
        Arc::new(Self {
            origin,
            live: watch::Sender::default(),
            gate: Arc::default(),
            refs: Locks::default(),
            tips: Locks::default(),
            names: Mutex::default(),
            lfs_locks: RwLock::default(),
            reads: Mutex::default(),
            early: Arc::default(),
            replaced: Mutex::default(),
        })
    }

    /// Current refs and history of an open session. Without one, read the origin.
    ///
    /// A request can outlive the session that it started with. It fails if the origin
    /// may lack pushes of that session, and its client tries again.
    pub(crate) fn capture(&self) -> crate::Result<Option<Arc<CapsuleRepositoryCapture>>> {
        let live = self.live.borrow();
        if live.behind.is_some() {
            return Err(crate::Error::RepositoryOwner(unavailable().into()));
        }
        Ok(live.session.as_ref().map(|session| session.view()))
    }

    pub(crate) fn is_open(&self) -> bool {
        self.live.borrow().session.is_some()
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_settlement(&self) {
        let mut live = self.live.subscribe();
        let settling = live.wait_for(|state| state.direct > 0);
        tokio::time::timeout(Duration::from_secs(30), settling)
            .await
            .unwrap()
            .unwrap();
    }

    /// Whether the origin lacks pushes that the open session accepted.
    pub(crate) fn is_ahead(&self) -> bool {
        let live = self.live.borrow();
        let is_ahead = |session: &Arc<Session>| !session.progress.borrow().entries.is_empty();
        live.session.as_ref().is_some_and(is_ahead)
    }

    /// Whether this process already serves the repository as its owner in `epoch`.
    pub(crate) fn serves(&self, epoch: u64) -> bool {
        self.live.borrow().epoch == Some(epoch)
    }

    /// The same refs as [`Self::capture`] with their history.
    pub(crate) async fn git_view(&self) -> crab_read::Result<Option<Arc<CapsuleRepositoryView>>> {
        let session = self.live.borrow().session.clone();
        Ok(match session {
            Some(session) => Some(session.git_view().await?.view),
            None => None,
        })
    }

    /// Keep the `view` from which a push takes commits away.
    ///
    /// Git clients list refs and ask for their values in two requests. A push between
    /// them must not fail the second one.
    pub(super) fn replace(self: &Arc<Self>, view: Arc<CapsuleRepositoryView>) {
        let at = Instant::now();
        {
            let mut replaced = lock(&self.replaced);
            replaced.push_back((at, view));
            if replaced.len() > LISTED_VIEWS {
                replaced.pop_front();
            }
        }
        let log = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(LISTED).await;
            if let Some(log) = log.upgrade() {
                lock(&log.replaced).retain(|(replaced, _)| *replaced > at);
            }
        });
    }

    /// The views that [`Self::replace`] keeps, latest first.
    pub(crate) fn replaced(&self) -> Vec<Arc<CapsuleRepositoryView>> {
        let replaced = lock(&self.replaced);
        let latest = replaced.iter().rev();
        latest.map(|(_, view)| Arc::clone(view)).collect()
    }

    /// Do as if no client had come for a while.
    #[cfg(test)]
    pub(crate) fn forget_clients(&self) {
        lock(&self.replaced).clear();
        *lock(&self.reads) = Default::default();
    }

    /// Note a Git read, and open a session once reads become frequent.
    ///
    /// Opening costs about as many requests as one fetch, so a single clone does not
    /// pay for it. Reads use the origin until the session is open.
    pub(crate) fn read(self: &Arc<Self>, server: &Arc<Server>, repo: &Arc<Repository>, epoch: u64) {
        {
            let mut reads = lock(&self.reads);
            reads.rotate_left(1);
            reads[FREQUENT_READS - 1] = Some(Instant::now());
            let frequent = reads[0].is_some_and(|read| read.elapsed() < IDLE);
            if !frequent || !self.can_open(repo) {
                return;
            }
            // Do not repeat an attempt that fails with every read.
            *reads = Default::default();
        }
        self.open_early(server, repo, epoch, false);
    }

    /// Open a session once a client asks for the refs to push to.
    ///
    /// The client needs a moment to build its request, and opening takes several
    /// requests to storage one after another. An open session can lack the LFS locks.
    pub(crate) fn expect_push(
        self: &Arc<Self>,
        server: &Arc<Server>,
        repo: &Arc<Repository>,
        epoch: u64,
    ) {
        let lacks_locks = || {
            // Whoever holds these reads them already, or relies on them.
            let locks = self.lfs_locks.try_read();
            locks.is_ok_and(|locks| !LfsLocks::are_current(locks.as_ref(), epoch))
        };
        if self.can_open(repo) || (self.is_open() && lacks_locks()) {
            self.open_early(server, repo, epoch, true);
        }
    }

    /// Forks never open a session. Their upstream's owner reads them to merge, and one
    /// left over from owning the fork could show it an outdated head.
    fn can_open(&self, repo: &Repository) -> bool {
        let live = self.live.borrow();
        repo.forked_from.is_none() && live.session.is_none() && live.direct == 0
    }

    fn open_early(
        self: &Arc<Self>,
        server: &Arc<Server>,
        repo: &Arc<Repository>,
        epoch: u64,
        push: bool,
    ) {
        // Every listing can ask for an opening. All but one would only wait for the
        // first, and each would repeat its requests if it fails.
        let Ok(mut failed) = Arc::clone(&self.early).try_lock_owned() else {
            return;
        };
        if failed.is_some_and(|at| at.elapsed() < EARLY_PAUSE) {
            return;
        }
        let (log, repo) = (Arc::clone(self), Arc::clone(repo));
        let opener = Arc::clone(server);
        server.receives.spawn(async move {
            // The push checks the paths that it changes against these.
            let locks = async {
                if push {
                    let locks = log.lfs_locks(&repo, epoch, &opener.cancellation);
                    drop(locks.await?);
                }
                Ok::<_, ReceiveError>(())
            };
            let (opened, locks) = tokio::join!(log.open(&opener, &repo, epoch), locks);
            let opened = locks.and(opened);
            if let Err(error) = &opened {
                tracing::debug!(repository = %repo.id, %error, "Git push log stayed closed");
            }
            *failed = (!matches!(opened, Ok(true))).then(Instant::now);
        });
    }

    /// An alarm can deliver an event after Append commits but before Slot::accept
    /// updates the owner's view. Wait for that writer before checking ownership
    /// and recovering any uninstalled entries left by a handoff.
    pub(crate) async fn published(
        &self,
        server: &Server,
        repo: &Repository,
        reference: &str,
    ) -> crate::Result<()> {
        drop(self.tips.of(reference).read_owned().await);
        server.catch_up(repo).await
    }

    /// Time of the latest Git read since the session was requested.
    fn last_read(&self) -> Option<Instant> {
        lock(&self.reads)[FREQUENT_READS - 1]
    }

    /// Install what an earlier owner or session accepted before a request reads refs.
    ///
    /// Call this for every request that this process serves as the repository's owner.
    pub(crate) async fn observe(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
    ) -> Result<()> {
        if self.serves(epoch) {
            return Ok(());
        }
        self.recover(server, repo, epoch).await.map(drop)
    }

    #[cfg(test)]
    pub(crate) fn leased_until(&self) -> Option<Instant> {
        self.live.borrow().leased_until
    }

    /// Wait until no earlier owner can show refs. Do this before showing newer ones.
    ///
    /// An owner reads refs for a moment without asking whether it still is one, see
    /// [`owner::Limits`]. Without this wait, it could miss a push that another client
    /// already saw accepted here.
    async fn outlast_leases(&self) {
        let until = self.live.borrow().leased_until;
        if let Some(until) = until {
            tokio::time::sleep_until(until.into()).await;
        }
    }

    /// Read the origin again, now that another node owns the repository in `epoch`.
    ///
    /// An open session never learns about the pushes that the new owner accepts.
    pub(crate) async fn leave(&self, epoch: u64) -> Result<()> {
        let session = self.live.borrow().session.clone();
        if let Some(session) = session.filter(|session| session.epoch < epoch) {
            // The Cell rejects its appends. The new owner installs what it accepted.
            session.retire(true);
            wait(session.closed.cancelled(), None).await?;
        }
        Ok(())
    }

    /// Note that the owner in `epoch` has installed what earlier sessions accepted.
    pub(crate) fn caught_up(&self, epoch: u64) {
        self.live.send_if_modified(|live| {
            if live.behind.is_some_and(|behind| behind < epoch) {
                live.behind = None;
                // That owner also reaps the pins of earlier epochs.
                live.unsettled.clear();
            }
            false
        });
    }

    /// Prove under the gate that `epoch` has a session here or a settled log.
    async fn recover(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
    ) -> Result<OwnedMutexGuard<()>> {
        let gate = Arc::clone(&self.gate).lock_owned().await;
        let (known, session) = {
            let live = self.live.borrow();
            (live.epoch, live.session.clone())
        };
        match known {
            Some(known) if known == epoch => return Ok(gate),
            // The caller's owner proof is older than one already served here.
            Some(known) if known > epoch => return Err(unavailable()),
            _ => {}
        }
        // Every owner takes the next epoch, so no other node had one between two in a
        // row. The caller's proof is newer than any that an earlier owner got.
        if known.is_none_or(|known| known + 1 != epoch)
            && let Some(routing) = &server.owner_routing
        {
            let until = Instant::now() + routing.limits.earlier_lease;
            self.live.send_if_modified(|live| {
                live.leased_until = Some(until);
                false
            });
        }
        if let Some(session) = session {
            // This epoch's Cell rejects its appends. Entries it accepted remain.
            session.retire(true);
            wait(session.closed.cancelled(), None).await?;
        }
        let client = server.cells().ok_or_else(unavailable)?;
        let page = client
            .query::<Load>(repo.id, None, 0)
            .await
            .map_err(authority)?
            .output;
        if page.epoch != epoch {
            return Err(unavailable());
        }
        let gate = if page.state.has_ended() {
            gate
        } else {
            tracing::info!(repository = %repo.id, epoch, "installing accepted Git pushes");
            let mut installer = Installer::new(
                Arc::clone(self),
                client,
                repo.id,
                repo.identity.placement_generation(),
                epoch,
                Arc::clone(&server.origin_writes),
            );
            // Recovery continues if this request disconnects. It keeps the gate,
            // so a later request waits for it instead of repeating it.
            let work = async move { (installer.recover().await, gate) };
            let (result, gate) = server.receives.spawn(work).await?;
            result?;
            // The earlier owner may not know that these pushes committed.
            self.outlast_leases().await;
            gate
        };
        let mut unsettled = Vec::new();
        self.live.send_modify(|live| {
            live.epoch = Some(epoch);
            live.behind = None;
            unsettled = std::mem::take(&mut live.unsettled);
        });
        for pin in unsettled {
            // The recovery above gave the origin what its session left behind.
            pin.release().await;
        }
        Ok(gate)
    }

    /// Give the origin every accepted push before a publication writes it directly.
    ///
    /// Pushes wait or publish directly until the returned guard drops.
    pub(crate) async fn settle(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
    ) -> Result<Direct> {
        // An opening session holds the gate, so it either sees this publication
        // or is seen here.
        let gate = self.gate.lock().await;
        self.live.send_modify(|live| {
            live.direct += 1;
            live.direct_since.get_or_insert_with(Instant::now);
        });
        let direct = Direct(Arc::clone(self));
        let session = self.live.borrow().session.clone();
        drop(gate);
        if let Some(session) = session {
            session.retire(false);
            wait(session.closed.cancelled(), None).await?;
        }
        self.observe(server, repo, epoch).await?;
        self.outlast_leases().await;
        Ok(direct)
    }

    /// Admit one push, or return nothing if the origin must decide it. The turn
    /// keeps other pushes off its refs, and all others in `hold` from moving.
    /// `request` identifies the client's request.
    pub(super) async fn enter(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
        refs: BTreeSet<String>,
        hold: &BTreeSet<String>,
        request: String,
        cancel: &CancellationToken,
    ) -> Result<Option<Turn>> {
        let mut held = Vec::with_capacity(refs.len());
        // Every push locks its refs by name order, so none waits for another in turn.
        for name in &refs {
            held.push(wait(self.refs.of(name).lock_owned(), Some(cancel)).await?);
        }
        let tips = if hold.is_empty() {
            None
        } else {
            Some(self.hold_tips(&refs, hold, cancel).await?)
        };
        let publishing = server.cells().and_then(|client| client.publishing(repo.id));
        let Some((session, protection)) = self.join(server, repo, epoch, cancel).await? else {
            return Ok(None);
        };
        Ok(Some(Turn {
            events: Default::default(),
            _publishing: publishing,
            log: Arc::clone(self),
            view: session.view(),
            opened: Instant::now(),
            session,
            refs,
            is_repeated: tips.is_some(),
            tips,
            request,
            slot: None,
            protection,
            _held: held,
        }))
    }

    /// Exclude others from `moved`, and pushes that move them from `lenders`.
    ///
    /// Whoever holds these waits for no other push, except for its place in the log.
    async fn hold_tips(
        &self,
        moved: &BTreeSet<String>,
        lenders: &BTreeSet<String>,
        cancel: &CancellationToken,
    ) -> Result<Tips> {
        let refs = moved.union(lenders).cloned().collect::<BTreeSet<_>>();
        let (mut writes, mut reads) = (Vec::with_capacity(moved.len()), Vec::new());
        // One order for both kinds. Two pushes can build on each other's refs.
        for name in &refs {
            let tip = self.tips.of(name);
            if moved.contains(name) {
                writes.push(wait(tip.write_owned(), Some(cancel)).await?);
            } else {
                reads.push(wait(tip.read_owned(), Some(cancel)).await?);
            }
        }
        Ok(Tips {
            refs,
            _moved: writes,
            _lent: reads,
        })
    }

    /// Join the open session, or open one. Nothing means that the direct path has to
    /// publish. Drain this: an abandoned opening can leave its GC pin behind.
    async fn join(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<(Arc<Session>, TaskTrackerToken)>> {
        let deadline = Instant::now() + REF_UPDATE_BUDGET;
        while Instant::now() < deadline {
            let session = self.live.borrow().session.clone();
            if let Some(session) = session {
                if session.epoch != epoch {
                    return Err(unavailable());
                }
                if let Some(protection) = session.join() {
                    return Ok(Some((session, protection)));
                }
                wait(session.closed.cancelled(), Some(cancel)).await?;
                continue;
            }
            if !wait(self.may_resume(), Some(cancel)).await?
                || !self.open(server, repo, epoch).await?
            {
                return Ok(None);
            }
        }
        Err(ReceiveError::Busy)
    }

    /// Wait out short direct publications. Overlapping ones could otherwise keep
    /// every later push off the log, and each push would extend that phase.
    async fn may_resume(&self) -> bool {
        let mut live = self.live.subscribe();
        loop {
            let Some(since) = live.borrow_and_update().direct_since else {
                return true;
            };
            let position = since.elapsed().as_millis() % DIRECT_CYCLE.as_millis();
            let Some(left) = RESUME_WINDOW.as_millis().checked_sub(position) else {
                return false;
            };
            let left = Duration::from_millis(left as u64 + 1);
            let _ = tokio::time::timeout(left, live.changed()).await;
        }
    }

    /// Start a session unless a direct publication holds the repository.
    async fn open(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
    ) -> Result<bool> {
        let _gate = self.recover(server, repo, epoch).await?;
        {
            let live = self.live.borrow();
            if live.session.is_some() || live.direct > 0 {
                // Another push opened one, or the next round waits again.
                return Ok(true);
            }
        }
        let client = server.cells().ok_or_else(unavailable)?;
        let started = Instant::now();
        let attempt = PublicationPin {
            repository: repo.id,
            epoch,
            attempt: Uuid::now_v7(),
        };
        let decisions = async {
            // Load the log before the decisions and refs. A direct publication
            // after this point then makes the session's first append fail.
            let page = client.query::<Load>(repo.id, None, 0).await?.output;
            let admission = client.query::<Admit>(repo.id, None, ()).await?.output;
            Ok::<_, cells::Error>((page, admission))
        };
        // Always wait for the pin as well. A half-made one would outlive this opening.
        let (pin, decisions) = tokio::join!(LogPin::acquire(&self.origin, attempt), decisions);
        let pin = match pin {
            Ok(pin) => pin,
            // The direct path reports a sweep or handoff to its client.
            Err(error) => {
                tracing::debug!(repository = %repo.id, %error, "Git push log stayed closed");
                return Ok(false);
            }
        };
        let session = async {
            let (page, admission) = decisions.map_err(authority)?;
            if page.epoch != epoch || admission.epoch != epoch || !page.state.is_settled() {
                return Err(unavailable());
            }
            if admission.pending {
                return Ok(None);
            }
            if let Some(cleanup) = admission.cleanup {
                retire_completed(repo, cleanup).await?;
            }
            repo.git_activations.select(&self.origin, admission.recent);
            // Entries build on what this reads, so the pin has to protect it by now. The
            // listing that announced a push usually left the same refs.
            let last = server.last_views.latest(&repo.identity).await;
            let last = last.as_ref().map(|last| &*last.refs);
            let recent = Some(&repo.git_activations);
            let refs = CapsuleRepositoryCapture::current(self.origin.clone(), last, recent).await?;
            let opened = Opened {
                refs: Arc::new(self.without_leaves(&refs)),
                view: server.last_views.open(&repo.identity, refs).await?,
            };
            let rules = assemble_ref_policy(
                repo,
                admission.protections,
                admission.rulesets,
                Default::default(),
            )?;
            Ok(Some((
                page.state,
                opened,
                Arc::new(rules),
                admission.auto_merge,
                admission.actions.workflows,
            )))
        }
        .await;
        let (state, opened, rules, auto_merge, tracks_workflows) = match session {
            Ok(Some(session)) => session,
            other => {
                pin.release().await;
                return other.map(|_| false);
            }
        };
        let mut progress = Progress::default();
        progress.start(&state);
        let session = Arc::new(Session {
            epoch,
            placement: repo.identity.placement_generation(),
            rules,
            auto_merge,
            tracks_workflows,
            pin,
            turns: TaskTracker::new(),
            view: Mutex::new(Arc::clone(&opened.refs)),
            swap: tokio::sync::Mutex::default(),
            git_view: tokio::sync::Mutex::new(Some(opened)),
            appends: Appends::new(client.durability),
            progress: watch::Sender::new(progress),
            closed: CancellationToken::new(),
        });
        self.outlast_leases().await;
        // The worker removes the session when it ends, which can be at once.
        self.live
            .send_modify(|live| live.session = Some(Arc::clone(&session)));
        let unloaded = client.unloaded(repo.id, epoch);
        let installer = Installer::new(
            Arc::clone(self),
            client,
            repo.id,
            session.placement,
            epoch,
            Arc::clone(&server.origin_writes),
        );
        let views = (Arc::clone(&server.last_views), repo.identity.clone());
        let shutdown = server.cancellation.clone();
        let worker = Worker::new(installer, session, views, unloaded, shutdown);
        // Shutdown drains this tracker before it stops the Cell runtime.
        server.receives.spawn(worker.run());
        tracing::info!(
            repository = %repo.id,
            epoch,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git push log opened"
        );
        Ok(true)
    }

    /// Let a view of this log start from refs of the origin, without any accepted leaf.
    fn without_leaves(&self, refs: &CapsuleRepositoryCapture) -> CapsuleRepositoryCapture {
        let layout = self.origin.with_pending_objects(&PendingObjects::default());
        refs.with_layout(layout)
    }

    /// Wait until the origin has every push accepted before this call.
    pub(crate) async fn flushed(&self) {
        let Some(session) = self.live.borrow().session.clone() else {
            return;
        };
        let mut progress = session.progress.subscribe();
        let last = progress.borrow().entries.last_key_value().map(|(k, _)| *k);
        let Some(last) = last else { return };
        tokio::select! {
            _ = progress.wait_for(|progress| progress.applied >= last) => {}
            () = session.closed.cancelled() => {}
        }
    }

    /// Move the open view to the root that maintenance left.
    pub(crate) async fn rebase(&self) {
        let Some(session) = self.live.borrow().session.clone() else {
            return;
        };
        let mut progress = session.progress.subscribe();
        let mut root = 0;
        session.progress.send_modify(|progress| {
            progress.roots += 1;
            root = progress.roots;
        });
        tokio::select! {
            _ = progress.wait_for(|progress| progress.rebased >= root) => {}
            () = session.closed.cancelled() => {}
        }
    }

    /// Hold the repository's active LFS locks unchanged while a push commits.
    pub(super) async fn lfs_locks(
        &self,
        entry: &Repository,
        epoch: u64,
        cancel: &CancellationToken,
    ) -> Result<RwLockReadGuard<'_, Option<LfsLocks>>> {
        let locks = self.lfs_locks.read().await;
        if LfsLocks::are_current(locks.as_ref(), epoch) {
            return Ok(locks);
        }
        drop(locks);
        let mut locks = self.lfs_locks.write().await;
        if !LfsLocks::are_current(locks.as_ref(), epoch) {
            let read = Instant::now();
            *locks = Some(LfsLocks {
                epoch,
                read,
                records: active_locks(entry, cancel).await?,
            });
        }
        Ok(locks.downgrade())
    }

    /// Keep pushes of a ref from committing while a test holds this.
    #[cfg(test)]
    pub(crate) async fn hold(&self, name: &str) -> OwnedRwLockWriteGuard<()> {
        self.tips.of(name).write_owned().await
    }

    /// Close the open session now, as if nobody had used it for a while.
    #[cfg(test)]
    pub(crate) async fn end_session(&self) {
        let session = self.live.borrow().session.clone().unwrap();
        session.retire(false);
        session.closed.cancelled().await;
    }

    /// Let `count` pushes of the open session arrive and then `change` end before it
    /// sends any of them.
    #[cfg(test)]
    pub(crate) async fn gather(&self, count: usize, change: impl Future<Output = ()>) {
        let session = self.live.borrow().session.clone();
        session.unwrap().appends.gather(count, change).await;
    }

    /// Change LFS locks after every push that relied on the previous ones.
    pub(crate) async fn change_lfs_locks<T>(&self, change: impl Future<Output = T>) -> T {
        let mut locks = self.lfs_locks.write().await;
        // The change may take effect even if its caller sees an error.
        *locks = None;
        change.await
    }
}

/// Active LFS locks of a repository as its owner read them.
pub(super) struct LfsLocks {
    /// An owner in between changes locks without telling this process.
    epoch: u64,
    read: Instant,
    pub(super) records: Vec<LockRecord>,
}

impl LfsLocks {
    /// Whether a push to the owner in `epoch` can rely on these.
    fn are_current(locks: Option<&Self>, epoch: u64) -> bool {
        let is_young = |locks: &Self| locks.read.elapsed() < LFS_LOCKS_AGE;
        locks.is_some_and(|locks| locks.epoch == epoch && is_young(locks))
    }
}

/// Wait for another publication of this repository within the ref update budget.
async fn wait<T>(work: impl Future<Output = T>, cancel: Option<&CancellationToken>) -> Result<T> {
    let cancelled = async {
        match cancel {
            Some(cancel) => cancel.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        result = tokio::time::timeout(REF_UPDATE_BUDGET, work) => {
            result.map_err(|_| ReceiveError::Busy)
        }
        () = cancelled => Err(ReceiveError::Cancelled),
    }
}

/// One admitted push. Dropping it without an append leaves no trace.
pub(super) struct Turn {
    pub(super) events: crate::cells::repository::git_publication::Events,
    _publishing: Option<crate::cells::loaded::Publishing>,
    log: Arc<PushLog>,
    session: Arc<Session>,
    /// Refs that the push builds on.
    view: Arc<CapsuleRepositoryCapture>,
    /// When the push began to build on them.
    opened: Instant,
    /// Refs that the push changes, or that have to stay absent.
    refs: BTreeSet<String>,
    /// Refs that stay as they are until this push ends.
    tips: Option<Tips>,
    /// Whether an earlier run of the push lost the refs that it built on.
    is_repeated: bool,
    request: String,
    /// The slot in which the push prepares its pack.
    pub(super) slot: Option<TransferPermit>,
    protection: TaskTrackerToken,
    _held: Vec<OwnedMutexGuard<()>>,
}

impl Turn {
    pub(super) fn tracks_workflows(&self) -> bool {
        self.session.tracks_workflows
    }

    /// GC admission for objects that the push uploads.
    pub(super) fn writers(&self) -> GcWriters {
        self.session.pin.writers()
    }

    /// Owner epoch in which the push commits.
    pub(super) fn epoch(&self) -> u64 {
        self.session.epoch
    }

    /// The repository's own rules, without those of its organization.
    pub(super) fn rules(&self) -> Arc<RefPolicy> {
        Arc::clone(&self.session.rules)
    }

    /// Whether pull requests can merge automatically. The append checks it again.
    pub(super) fn auto_merge(&self) -> bool {
        self.session.auto_merge
    }

    /// Build on the newest refs. The turn keeps those that it changes from moving.
    pub(super) async fn git_view(&mut self) -> Result<Arc<CapsuleRepositoryView>> {
        self.opened = Instant::now();
        let opened = self.session.git_view().await?;
        self.view = opened.refs;
        Ok(opened.view)
    }

    /// Heads that the push extends. A ref without one builds on the root.
    pub(super) fn current(&self) -> Result<BTreeMap<String, CapsuleRefHead>> {
        self.heads(&self.view)
    }

    fn heads(&self, view: &CapsuleRepositoryCapture) -> Result<BTreeMap<String, CapsuleRefHead>> {
        let mut heads = BTreeMap::new();
        for name in &self.refs {
            if let Some(head) = view.committed_ref_head(name)? {
                heads.insert(name.clone(), head);
            }
        }
        Ok(heads)
    }

    /// Keep this push's refs, and those that its evidence builds on, until it ends.
    ///
    /// Take these before anything else that another push can hold while it waits here.
    pub(super) async fn hold(
        &mut self,
        lenders: BTreeSet<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let held = self.tips.take();
        // Other names can sort before the held ones, so start over without them.
        self.tips = match held.filter(|tips| lenders.is_subset(&tips.refs)) {
            Some(tips) => Some(tips),
            None => Some(self.log.hold_tips(&self.refs, &lenders, cancel).await?),
        };
        Ok(())
    }

    /// Whether the origin cannot take another large leaf behind the heads of this push.
    fn is_full_of_large_leaves(&self) -> Result<bool> {
        Ok(self.current()?.values().any(|head| {
            let runs = head.visible(&BTreeSet::new()).frontier();
            let latest = runs.iter().rev().take(LARGE_LEAVES);
            latest.filter(|run| is_large(run)).count() == LARGE_LEAVES
        }))
    }

    /// Continue in the next session if no ref of the push moved in between.
    async fn rejoin(
        &mut self,
        server: &Server,
        repo: &Repository,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let epoch = self.session.epoch;
        let Some((session, protection)) = self.log.join(server, repo, epoch, cancel).await? else {
            return Ok(false);
        };
        let shown = |view: &CapsuleRepositoryCapture| -> Result<_> {
            let transactions = self.heads(view)?.into_iter().map(|(name, head)| {
                let state = head.visible(&BTreeSet::new());
                (name, state.transaction_id().map(str::to_owned))
            });
            Ok((
                view.root_snapshot().record().root().ref_epoch().to_owned(),
                transactions.collect::<BTreeMap<_, _>>(),
            ))
        };
        let view = session.view();
        if shown(&view)? != shown(&self.view)? {
            return Err(ReceiveError::BranchChanged);
        }
        let default = |view: &CapsuleRepositoryCapture| {
            let root = view.root_snapshot().record().root();
            root.head().to_owned()
        };
        if default(&view) != default(&self.view) {
            // The caller matched its rules against the previous default branch.
            return Ok(false);
        }
        // The new session's pin already holds, so the old one may go.
        (self.session, self.view, self.protection) = (session, view, protection);
        Ok(true)
    }

    /// Commit the prepared push and show it to later reads.
    ///
    /// `granted` covers the rules of this turn. The push is authorized again once it
    /// expires or the turn's rules change. Do not drop this future: an append can
    /// commit without its reply.
    pub(super) async fn append(
        &mut self,
        server: &Server,
        repo: &Repository,
        push: Push,
        cancel: &CancellationToken,
        authorization: &Authorization<'_>,
        granted: Authority,
    ) -> Result<Commit> {
        let client = server.cells().ok_or_else(unavailable)?;
        let direct = |reason: &'static str| {
            tracing::debug!(reason, "Git log requires direct publication");
            Commit::Direct
        };
        let Push {
            transaction,
            logged: LoggedPublication { accepted, leaf },
            mut hints,
            closure,
            webhooks,
            replaces,
        } = push;
        let (leaf, packed) = if is_large(&accepted.leaf) {
            if self.is_full_of_large_leaves()? {
                return Ok(direct("large_leaf_limit"));
            }
            // This push's pin keeps the object until the entry names it.
            let path = self.log.origin.capsule_path(accepted.leaf.hash());
            let store = self.log.origin.store();
            let body = leaf.bytes().clone();
            store.put_direct_capsule(&path, body).await?;
            (None, None)
        } else {
            // The direct path also ends the session, which frees what its view keeps.
            let Some(bytes) = server.leaf_memory.keep(leaf.bytes().clone()) else {
                let bytes = accepted.leaf.size();
                tracing::warn!(repository = %repo.id, bytes, "no memory is left to log a Git push");
                return Ok(direct("leaf_memory"));
            };
            let packed = pack(bytes.clone()).await?;
            (Some(KeptRun { run: leaf, bytes }), Some(packed))
        };
        let entry = Entry {
            placement: self.session.placement,
            accepted,
        };
        if !entry.fits(packed.as_ref()) {
            return Ok(direct("entry_size"));
        }
        let lenders = entry.accepted.refs.iter();
        let lenders = lenders
            .filter_map(|moved| moved.lender.clone())
            .collect::<BTreeSet<_>>();
        let held = self.tips.as_ref();
        if !held.is_some_and(|tips| lenders.is_subset(&tips.refs)) {
            let error = "a logged push has to hold the refs that it builds on";
            return Err(crab_write::WriteError::Internal(error.to_owned()).into());
        }
        // The evidence of this push stays with this view when it joins another session.
        let built_on = Arc::clone(&self.view);
        let deletes = transaction
            .edits()
            .iter()
            .any(|edit| edit.new_oid().is_none());
        // The pack is prepared, and the push only waits from here on. A slow disk below
        // the log must not keep others from preparing theirs.
        self.slot = None;
        let mut refused = None;
        let mut alone = false;
        let mut seen = None;
        let mut granted = Some(granted);
        for _ in 0..APPEND_ATTEMPTS {
            let started = Instant::now();
            let Some(slot) = wait(self.session.begin(), Some(cancel)).await? else {
                // Pull requests can change between two sessions, and a deletion
                // was checked against them. Otherwise, an unchanged policy that
                // the Cell refused means that the repository takes no pushes.
                // The direct path checks and reports both.
                if deletes
                    || !self.rejoin(server, repo, cancel).await?
                    || refused == Some(self.session.policy())
                {
                    return Ok(direct("session"));
                }
                granted = None;
                continue;
            };
            let newest = self.session.view();
            let has_moved = |name: &String| newest.tip(name) != built_on.tip(name);
            if lenders.iter().any(has_moved) {
                let can_hold = !self.is_repeated && self.opened.elapsed() < QUICK_PREPARATION;
                return Ok(Commit::Moved(can_hold.then_some(lenders)));
            }
            // Hold this until later pushes can see the new names.
            let _names = self.reserve_names(&transaction)?;
            // Refresh before queueing if the Cell would already refuse the grant.
            let current = match granted.filter(|granted| granted.can_append()) {
                Some(granted) => granted,
                None => {
                    let rules = self.rules();
                    let check = authorization.check(rules, self.auto_merge(), &mut hints);
                    check.await?
                }
            };
            granted = Some(current);
            // Later attempts repeat this position, so that the Cell also finds a commit
            // of this one if its reply gets lost.
            let seen = *seen.get_or_insert_with(|| self.session.progress.borrow().newest());
            let submission = Submission {
                authority: current,
                events: self.events.clone(),
                replaces,
                request: self.request.clone(),
                seen,
                transaction: transaction.clone(),
                entry: entry.clone(),
                leaf: packed.clone(),
                hints: hints.clone(),
                closure: closure.clone(),
                webhooks: webhooks.clone(),
            };
            let sent = self
                .session
                .commit(server, &client, repo.id, submission, alone);
            let outcome = match sent.await {
                Ok(Some(outcome)) => outcome,
                Ok(None) => {
                    alone = true;
                    continue;
                }
                Err(cells::Error::Pending { source }) => {
                    tracing::warn!(repository = %repo.id, %source, "Git push append is unresolved");
                    self.session.retire(true);
                    drop(slot);
                    if self.resolve(server, repo, &transaction).await? {
                        webhooks::wake(server, repo);
                        return Ok(Commit::Recovered);
                    }
                    // Whatever kept the append from its answer may lie in this push.
                    alone = true;
                    continue;
                }
                Err(error) => return Err(authority(error).into()),
            };
            match outcome {
                Outcome::Accepted { sequence, delivers } => {
                    let accepted = Accepted { entry, leaf };
                    slot.accept(&self.log, sequence, accepted, replaces).await;
                    if delivers {
                        webhooks::wake(server, repo);
                    }
                    tracing::info!(
                        phase = "append",
                        sequence,
                        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                        "Git receive phase completed"
                    );
                    let progress = &self.session.progress;
                    return Ok(Commit::Accepted(Installation {
                        progress: progress.subscribe(),
                        closed: self.session.closed.clone(),
                        sequence,
                    }));
                }
                Outcome::ReleaseLocked => return Err(ReceiveError::RefRule(super::RELEASE_LOCKED)),
                Outcome::Busy => return Ok(direct("busy")),
                Outcome::Expired => {
                    tracing::info!(repository = %repo.id, "Git push authority expired before its commit");
                    granted = None;
                }
                Outcome::Stale => self.session.retire(false),
                Outcome::Policy => {
                    refused = Some(self.session.policy());
                    self.session.retire(false);
                }
            }
        }
        Ok(direct("attempt_limit"))
    }

    /// Take the names of new refs, unless one conflicts with a ref that the session
    /// shows by now or that another push is creating.
    fn reserve_names(&self, transaction: &CapsuleTransaction) -> Result<Option<Names>> {
        let edits = || transaction.edits().iter();
        let created = edits().filter(|edit| edit.expected_old().is_none());
        let created = created.map(|edit| edit.ref_name().to_owned());
        let created = created.collect::<Vec<_>>();
        if created.is_empty() {
            return Ok(None);
        }
        let mut reserved = lock(&self.log.names);
        // The view shows new refs before their push frees the names. Read it last.
        let view = self.session.view().ref_view()?;
        let names = view.refs().keys().chain(&*reserved);
        let mut names = names.map(String::as_str).collect::<BTreeSet<_>>();
        for edit in edits() {
            if edit.new_oid().is_some() {
                names.insert(edit.ref_name());
            } else {
                names.remove(edit.ref_name());
            }
        }
        crab_git::refname::validate_ref_namespace(names).map_err(|error| {
            tracing::debug!(%error, "Git push lost a race for a ref name");
            ReceiveError::BranchChanged
        })?;
        reserved.extend(created.iter().cloned());
        Ok(Some(Names {
            log: Arc::clone(&self.log),
            created,
        }))
    }

    /// Find out whether an append without a reply committed.
    async fn resolve(
        &self,
        server: &Server,
        repo: &Repository,
        transaction: &CapsuleTransaction,
    ) -> Result<bool> {
        // The closed session installed the entry if it exists. A settled log also
        // proves that the append can no longer arrive.
        let settled = async {
            wait(self.session.closed.cancelled(), None).await?;
            let epoch = self.session.epoch;
            self.log.observe(server, repo, epoch).await?;
            find_request(server, repo, &self.request).await
        };
        match settled.await {
            Ok(found) => Ok(found == Some(transaction.id()?)),
            Err(error) => {
                tracing::warn!(repository = %repo.id, ?error, "Git push outcome is unknown");
                Err(unavailable())
            }
        }
    }
}

/// Whether the owner stores this leaf itself, because the log does not take it.
fn is_large(leaf: &CapsulePointer) -> bool {
    leaf.size() > git_log::MAX_LEAF as u64
}

/// Compress a leaf for the log, elsewhere if that takes long enough to delay others.
async fn pack(leaf: Bytes) -> Result<Leaf> {
    let packed = if leaf.len() <= PACKED_HERE {
        Leaf::pack(&leaf)
    } else {
        tokio::task::spawn_blocking(move || Leaf::pack(&leaf)).await?
    };
    Ok(packed.map_err(authority)?)
}

impl Slot {
    /// Show the push that committed here to later reads and hand it to the worker.
    async fn accept(self, log: &Arc<PushLog>, sequence: u64, accepted: Accepted, replaces: bool) {
        let session = Arc::clone(&self.0);
        let accepted = Arc::new(accepted);
        let shown = async {
            // A replacement of the view takes over the leaves of all entries.
            let _swap = session.swap.lock().await;
            let progress = &session.progress;
            progress.send_modify(|progress| progress.accept(sequence, Arc::clone(&accepted)));
            if replaces && let Ok(before) = session.git_view().await {
                log.replace(before.view);
            }
            let view = session.view();
            accepted.show_leaf(&view).await?;
            let view = view.with_accepted([&accepted.entry.accepted]).await?;
            *lock(&session.view) = Arc::new(view);
            Ok::<_, ReceiveError>(())
        }
        .await;
        drop(self);
        if let Err(error) = shown {
            // The push is durable but this view lacks it. Acknowledge it once the
            // closed session has left it at the origin.
            tracing::error!(?error, sequence, "accepted Git push needs a new session");
            session.retire(true);
            let _ = wait(session.closed.cancelled(), None).await;
        }
    }
}

/// Find the latest transaction that the log committed for one client request.
///
/// The digest of a request covers its ref updates, so the transaction made the same.
pub(super) async fn find_request(
    server: &Server,
    repo: &Repository,
    request: &str,
) -> Result<Option<String>> {
    // Fixtures and administrative commands have no Cell to ask.
    let Some(client) = server.cells() else {
        return Ok(None);
    };
    let found = client.query::<FindRequest>(repo.id, None, request.to_owned());
    Ok(found.await.map_err(authority)?.output)
}

#[cfg(test)]
mod tests {
    use crab_metadata::capsule_protocol::AcceptedPublication;

    use super::*;

    #[test]
    fn a_malformed_group_reply_requires_recovery_before_any_success() {
        let accepted = |sequence| Outcome::Accepted {
            sequence,
            delivers: false,
        };
        for malformed in [
            vec![accepted(7)],
            vec![accepted(7), accepted(9), Outcome::Busy],
            vec![accepted(7), accepted(7)],
            vec![accepted(7), accepted(6)],
        ] {
            assert!(matches!(
                accepted_count(&[5, 6], &malformed),
                Err(cells::Error::Pending { .. })
            ));
        }
        let replay = [accepted(9), Outcome::Expired, accepted(7)];
        assert_eq!(accepted_count(&[5, 6, 6], &replay).unwrap(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_installation_cannot_acknowledge_a_gap() {
        let (installed, progress) = watch::channel(Progress::default());
        let proof = Installation {
            progress,
            closed: CancellationToken::new(),
            sequence: 2,
        };
        installed.send_modify(|p| p.install(&[2, 3]));
        let cancel = CancellationToken::new();
        let reply = proof.confirm(&cancel);
        tokio::pin!(reply);
        assert!(futures_util::poll!(&mut reply).is_pending());
        installed.send_modify(|p| p.install(&[1]));
        assert!(reply.await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn losing_the_installer_or_client_cannot_prove_a_push() {
        let (installed, progress) = watch::channel(Progress::default());
        let closed = CancellationToken::new();
        let proof = || Installation {
            progress: progress.clone(),
            closed: closed.clone(),
            sequence: 1,
        };
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(proof().confirm(&cancel).await.is_err());
        let active = CancellationToken::new();
        closed.cancel();
        assert!(proof().confirm(&active).await.is_err());
        drop(installed);
        let orphan = Installation {
            closed: CancellationToken::new(),
            ..proof()
        };
        assert!(orphan.confirm(&active).await.is_err());
    }

    #[test]
    fn a_leaf_takes_room_until_its_last_reader_is_done() {
        let memory = LeafMemory::new(4 * 1024);
        let leaf = |kib: usize| Bytes::from(vec![1; kib * 1024]);
        let kept = memory.keep(leaf(3)).unwrap();
        let reader = kept.slice(10..20);
        drop(kept);
        assert!(memory.keep(leaf(2)).is_none());
        drop(reader);
        assert!(memory.keep(leaf(2)).is_some());
    }

    /// Accept pushes after `newest` as long as there is room, and count them.
    fn fill(progress: &mut Progress, newest: &mut u64) -> usize {
        let hash = "a".repeat(64);
        let leaf = CapsulePointer::new(&hash, 2, 1, 1, &hash, 0, vec![hash.clone()], &hash);
        let push = Arc::new(Accepted {
            entry: Entry {
                placement: 1,
                accepted: AcceptedPublication {
                    ref_epoch: hash,
                    leaf: leaf.unwrap(),
                    refs: Vec::new(),
                },
            },
            leaf: None,
        });
        let before = *newest;
        while progress.has_room() {
            *newest += 1;
            progress.accept(*newest, Arc::clone(&push));
        }
        (*newest - before) as usize
    }

    #[test]
    fn pushes_gather_for_the_next_install_while_the_worker_writes_others() {
        let (mut progress, mut newest) = (Progress::default(), 0);
        let waiting = fill(&mut progress, &mut newest);
        let batch = progress.start_install();
        let gathered = fill(&mut progress, &mut newest);
        progress.install(batch.keys());
        let more = fill(&mut progress, &mut newest);
        assert_eq!([waiting, gathered, more], [ROOM, ROOM, 0]);
    }

    #[test]
    fn the_cell_can_take_every_push_that_has_room_behind_a_missing_one() {
        // The first push has committed, but the session has not heard of it yet.
        let (mut progress, mut newest) = (Progress::default(), 1);
        progress.appending = 1;
        for _ in 0..4 {
            let batch = progress.start_install();
            fill(&mut progress, &mut newest);
            progress.install(batch.keys());
        }
        assert!(newest <= git_log::MAX_PENDING, "{newest}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pushes_that_build_on_each_other_take_turns() {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let log = PushLog::new(StoreLayout::new(store, String::new()));
        let cancel = CancellationToken::new();
        let push = async |moved: &str, lender: &str| {
            let (moved, lender) = ([moved.to_owned()].into(), [lender.to_owned()].into());
            for _ in 0..500 {
                let tips = log.hold_tips(&moved, &lender, &cancel).await.unwrap();
                tokio::task::yield_now().await;
                drop(tips);
            }
        };
        let both = async { tokio::join!(push("left", "right"), push("right", "left")) };
        let done = tokio::time::timeout(Duration::from_secs(30), both).await;
        assert!(done.is_ok(), "the two pushes wait for each other");
    }
}
