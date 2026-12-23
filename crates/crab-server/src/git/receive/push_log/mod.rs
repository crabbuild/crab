//! Native pushes that the Repository Cell commits before the origin has them.
//!
//! The repository's owner keeps one session while pushes arrive. A push appends its
//! leaf and ref heads to the Cell log, and the session's view shows it at once. A
//! worker writes both to the origin afterwards. A publication that writes the origin
//! directly settles the log first, so the two never build on different refs.
//!
//! Frequent fetches keep a session open as well. They then find refs in its view
//! instead of reading them from the origin each time.

mod worker;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use bytes::Bytes;
use crab_coordination::PublicationPin;
use crab_lfs::LockRecord;
use crab_metadata::capsule_protocol::{CapsuleRefHead, CapsuleTransaction};
use crab_read::capsule_protocol::{CapsuleRepositoryCapture, CapsuleRepositoryView};
use crab_remote::publication::{GcWriters, LogPin};
use crab_storage::{PendingObjects, Store, StoreLayout};
use crab_write::capsule_protocol::LoggedPublication;
use tokio::sync::{OwnedMutexGuard, RwLock, RwLockReadGuard, watch};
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
    cells::repository::{
        collaboration::links::commits,
        git_log::{self, Append, Authority, Entry, FindRequest, Load, Outcome, Submission},
        git_publication::{Admit, Hints},
    },
    repository::{
        GIT_VIEW_LIMITS, Repository,
        settings::{RefPolicy, assemble_ref_policy},
    },
    server::Server,
};
use worker::{IDLE, Installer, Worker};

/// Accepted work that may wait for the origin before a push has to wait for room.
/// The Cell's own limit is higher, because it learns of installed entries later.
const ROOM: usize = git_log::MAX_PENDING as usize / 2;
const ROOM_BYTES: usize = 32 * 1024 * 1024;
/// Direct publications in a row let the log resume in the first part of each cycle.
const DIRECT_CYCLE: Duration = Duration::from_secs(10);
const RESUME_WINDOW: Duration = Duration::from_secs(2);
/// Bounds the effect of a lock change that another process made without this owner.
const LFS_LOCKS_AGE: Duration = Duration::from_secs(10);
const APPEND_ATTEMPTS: usize = 5;
/// Git reads within `IDLE` that open a session. One clone makes two of them.
const FREQUENT_READS: usize = 3;

/// A panic between two field updates cannot leave these maps inconsistent.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct PushLog {
    /// The origin alone. The worker proves uploads here, not against `pending`.
    origin: StoreLayout<Store>,
    /// The origin plus accepted leaves it may lack. Every repository read uses this.
    layout: StoreLayout<Store>,
    pending: PendingObjects,
    live: watch::Sender<Live>,
    /// Serializes recovery, session openings and the start of direct publications.
    gate: Arc<tokio::sync::Mutex<()>>,
    refs: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    /// Serializes pushes that create refs. Two new names can conflict with each
    /// other, and the lock of either ref does not show that.
    names: Arc<tokio::sync::Mutex<()>>,
    lfs_locks: RwLock<Option<(Instant, Vec<LockRecord>)>>,
    /// Times of the latest Git reads, oldest first.
    reads: Mutex<[Option<Instant>; FREQUENT_READS]>,
}

#[derive(Default)]
struct Live {
    /// Owner epoch that has a session here or a log that the origin fully holds.
    epoch: Option<u64>,
    session: Option<Arc<Session>>,
    /// Publications that currently write the origin directly.
    direct: usize,
    direct_since: Option<Instant>,
    /// Sessions that ended before the origin had every entry. They keep their pins.
    unsettled: Vec<Arc<Session>>,
}

/// One accepted push that the origin may lack.
struct Accepted {
    entry: Entry,
    leaf: Bytes,
}

#[derive(Default)]
struct Progress {
    /// Accepted entries that the worker has not installed, by log position.
    entries: BTreeMap<u64, Arc<Accepted>>,
    /// Installed positions above `applied`.
    installed: BTreeSet<u64>,
    /// The origin has every entry up to and including this position.
    applied: u64,
    /// Latest `applied` that the Cell has recorded.
    recorded: u64,
    /// Appends that have not reported their outcome.
    appending: usize,
    closing: bool,
    /// An append may have committed without this process knowing its position.
    unresolved: bool,
    /// Times that maintenance may have replaced the root of the view.
    roots: u64,
    /// Latest of these that the view takes into account.
    rebased: u64,
}

impl Progress {
    fn has_room(&self) -> bool {
        let bytes: usize = self.entries.values().map(|entry| entry.leaf.len()).sum();
        self.entries.len() + self.appending < ROOM && bytes < ROOM_BYTES
    }
}

struct Session {
    id: Uuid,
    /// Next log position when this session loaded the log.
    opened: u64,
    epoch: u64,
    placement: u64,
    /// The repository's own rules. Pushes read its organization's rules themselves.
    rules: Arc<RefPolicy>,
    pin: LogPin,
    /// Pushes that rely on `pin` for objects they upload or build on.
    turns: TaskTracker,
    view: Mutex<Arc<CapsuleRepositoryCapture>>,
    /// Serializes replacements of `view`.
    swap: tokio::sync::Mutex<()>,
    /// The latest Git view of `view`, which the next one continues.
    git_view: tokio::sync::Mutex<Option<Opened>>,
    progress: watch::Sender<Progress>,
    /// The worker has stopped. `Live::epoch` tells whether the log is settled.
    closed: CancellationToken,
}

/// One Git view and the refs that it was opened for.
#[derive(Clone)]
struct Opened {
    refs: Arc<CapsuleRepositoryCapture>,
    view: Arc<CapsuleRepositoryView>,
}

impl Session {
    fn view(&self) -> Arc<CapsuleRepositoryCapture> {
        Arc::clone(&lock(&self.view))
    }

    /// Open the current refs with their history.
    ///
    /// This costs what was pushed since the previous call. A view opened from
    /// nothing costs what the repository gathered since its last checkpoint.
    async fn git_view(&self) -> crab_read::Result<Opened> {
        let mut git_view = self.git_view.lock().await;
        let refs = self.view();
        // An opening that fails or is abandoned leaves nothing to continue.
        let view = match git_view.take() {
            Some(last) if Arc::ptr_eq(&last.refs, &refs) => last.view,
            Some(last) => Arc::new(refs.git_view_after(&last.view, GIT_VIEW_LIMITS).await?),
            None => Arc::new(refs.git_view(GIT_VIEW_LIMITS).await?),
        };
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
            progress.unresolved |= unresolved;
        });
    }

    /// Reserve one append, or return nothing once the session is closing.
    async fn begin(self: &Arc<Self>) -> Option<Slot> {
        let mut changes = self.progress.subscribe();
        loop {
            let mut reserved = None;
            self.progress.send_if_modified(|progress| {
                if !progress.closing && progress.has_room() {
                    progress.appending += 1;
                    reserved = Some(progress.applied);
                }
                reserved.is_some()
            });
            if let Some(applied) = reserved {
                return Some(Slot {
                    session: Arc::clone(self),
                    applied,
                });
            }
            if self.progress.borrow().closing {
                return None;
            }
            // The sender lives in `self`, so this cannot fail.
            let _ = changes.changed().await;
        }
    }
}

/// One append that the worker waits for before it closes the session.
struct Slot {
    session: Arc<Session>,
    /// Installed position that this append records in the Cell.
    applied: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.session
            .progress
            .send_modify(|progress| progress.appending -= 1);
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
}

/// How a push leaves the log.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Commit {
    Accepted,
    /// Nothing was committed. Only the direct path can decide this push.
    Direct,
}

impl PushLog {
    pub(crate) fn new(origin: StoreLayout<Store>) -> Arc<Self> {
        let pending = PendingObjects::default();
        let layout = overlay(&origin, &pending);
        Arc::new(Self {
            origin,
            layout,
            pending,
            live: watch::Sender::default(),
            gate: Arc::default(),
            refs: Mutex::default(),
            names: Arc::default(),
            lfs_locks: RwLock::default(),
            reads: Mutex::default(),
        })
    }

    /// Layout that serves accepted leaves before the origin has them.
    pub(crate) fn layout(&self) -> &StoreLayout<Store> {
        &self.layout
    }

    /// Serve accepted leaves through another layout of this repository as well.
    pub(crate) fn overlay(&self, layout: &StoreLayout<Store>) -> StoreLayout<Store> {
        overlay(layout, &self.pending)
    }

    /// Current refs and history of an open session. Without one, read the origin.
    pub(crate) fn capture(&self) -> Option<Arc<CapsuleRepositoryCapture>> {
        self.live.borrow().session.as_ref().map(|s| s.view())
    }

    /// The same refs with their history, for readers of `layout`.
    pub(crate) async fn git_view(&self) -> crab_read::Result<Option<Arc<CapsuleRepositoryView>>> {
        let session = self.live.borrow().session.clone();
        Ok(match session {
            Some(session) => Some(session.git_view().await?.view),
            None => None,
        })
    }

    /// Note a Git read, and open a session once reads become frequent.
    ///
    /// Opening costs about as many requests as one fetch, so a single clone does not
    /// pay for it. Reads use the origin until the session is open.
    ///
    /// Forks never open one. Their upstream's owner reads them to merge, and a session
    /// left over from owning the fork could show it an outdated head.
    pub(crate) fn read(self: &Arc<Self>, server: &Arc<Server>, repo: &Arc<Repository>, epoch: u64) {
        if repo.forked_from.is_some() {
            return;
        }
        {
            let mut reads = lock(&self.reads);
            reads.rotate_left(1);
            reads[FREQUENT_READS - 1] = Some(Instant::now());
            let frequent = reads[0].is_some_and(|read| read.elapsed() < IDLE);
            let live = self.live.borrow();
            if !frequent || live.session.is_some() || live.direct > 0 {
                return;
            }
            // Do not repeat an attempt that fails with every read.
            *reads = Default::default();
        }
        let (log, repo) = (Arc::clone(self), Arc::clone(repo));
        let opener = Arc::clone(server);
        server.receives.spawn(async move {
            if let Err(error) = log.open(&opener, &repo, epoch).await {
                tracing::debug!(repository = %repo.id, %error, "Git push log stayed closed");
            }
        });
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
        if self.live.borrow().epoch == Some(epoch) {
            return Ok(());
        }
        self.recover(server, repo, epoch).await.map(drop)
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
        let gate = if page.state.is_settled() {
            gate
        } else {
            tracing::info!(repository = %repo.id, epoch, "installing accepted Git pushes");
            let mut installer = Installer::new(
                Arc::clone(self),
                client,
                repo.id,
                repo.identity.placement_generation(),
                epoch,
            );
            // Recovery continues if this request disconnects. It keeps the gate,
            // so a later request waits for it instead of repeating it.
            let work = async move { (installer.recover().await, gate) };
            let (result, gate) = server.receives.spawn(work).await?;
            result?;
            gate
        };
        let mut unsettled = Vec::new();
        self.live.send_modify(|live| {
            live.epoch = Some(epoch);
            unsettled = std::mem::take(&mut live.unsettled);
        });
        for session in unsettled {
            // The recovery above gave the origin what this session left behind.
            let entries = session.progress.borrow().entries.clone();
            self.forget_leaves(entries.values()).await?;
            session.pin.release().await;
        }
        Ok(gate)
    }

    /// Stop serving leaves from memory that the origin now has.
    async fn forget_leaves(
        &self,
        accepted: impl Iterator<Item = &Arc<Accepted>>,
    ) -> crab_storage::Result<()> {
        for accepted in accepted.filter(|accepted| accepted.entry.chunks > 0) {
            let run = &accepted.entry.publication.run_hash;
            self.pending.remove(&self.origin.capsule_path(run)).await?;
        }
        Ok(())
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
        Ok(direct)
    }

    /// Admit one push, or return nothing if the origin must decide it. The turn
    /// keeps other pushes off its refs. `request` identifies the client's request.
    pub(super) async fn enter(
        self: &Arc<Self>,
        server: &Server,
        repo: &Repository,
        epoch: u64,
        refs: BTreeSet<String>,
        request: String,
        cancel: &CancellationToken,
    ) -> Result<Option<Turn>> {
        let mut held = Vec::with_capacity(refs.len());
        // Every push locks its refs by name order, so none waits for another in turn.
        for name in &refs {
            held.push(wait(self.reference(name).lock_owned(), Some(cancel)).await?);
        }
        let Some((session, protection)) = self.join(server, repo, epoch, cancel).await? else {
            return Ok(None);
        };
        Ok(Some(Turn {
            log: Arc::clone(self),
            view: session.view(),
            session,
            refs,
            request,
            protection,
            _held: held,
        }))
    }

    fn reference(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut refs = lock(&self.refs);
        if let Some(reference) = refs.get(name).and_then(Weak::upgrade) {
            return reference;
        }
        refs.retain(|_, reference| reference.strong_count() > 0);
        let reference = Arc::default();
        refs.insert(name.to_owned(), Arc::downgrade(&reference));
        reference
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
        let pin = match LogPin::acquire(&self.layout, attempt).await {
            Ok(pin) => pin,
            // The direct path reports a sweep or handoff to its client.
            Err(error) => {
                tracing::debug!(repository = %repo.id, %error, "Git push log stayed closed");
                return Ok(false);
            }
        };
        let session = async {
            // Load the log before the decisions and refs. A direct publication
            // after this point then makes the session's first append fail.
            let page = client
                .query::<Load>(repo.id, None, 0)
                .await
                .map_err(authority)?
                .output;
            let admission = client
                .query::<Admit>(repo.id, None, ())
                .await
                .map_err(authority)?
                .output;
            if page.epoch != epoch || admission.epoch != epoch || !page.state.is_settled() {
                return Err(unavailable());
            }
            if admission.pending {
                return Ok(None);
            }
            if let Some(cleanup) = admission.cleanup {
                retire_completed(repo, cleanup).await?;
            }
            repo.git_activations.select(&self.layout, admission.recent);
            let root = crab_write::capsule_protocol::open_root(&self.layout).await?;
            let view = CapsuleRepositoryCapture::capture(
                self.layout.clone(),
                root,
                Some(&repo.git_activations),
            )
            .await?;
            let rules = assemble_ref_policy(
                repo,
                admission.protections,
                admission.rulesets,
                Default::default(),
            )?;
            Ok(Some((page.state, view, Arc::new(rules))))
        }
        .await;
        let (state, view, rules) = match session {
            Ok(Some(session)) => session,
            other => {
                pin.release().await;
                return other.map(|_| false);
            }
        };
        let session = Arc::new(Session {
            id: Uuid::now_v7(),
            opened: state.next,
            epoch,
            placement: repo.identity.placement_generation(),
            rules,
            pin,
            turns: TaskTracker::new(),
            view: Mutex::new(Arc::new(view)),
            swap: tokio::sync::Mutex::default(),
            git_view: tokio::sync::Mutex::default(),
            progress: watch::Sender::new(Progress {
                applied: state.applied,
                recorded: state.applied,
                ..Progress::default()
            }),
            closed: CancellationToken::new(),
        });
        let installer = Installer::new(Arc::clone(self), client, repo.id, session.placement, epoch);
        // Shutdown drains this tracker before it stops the Cell runtime.
        server
            .receives
            .spawn(Worker::new(installer, Arc::clone(&session), server.cancellation.clone()).run());
        self.live
            .send_modify(|live| live.session = Some(Arc::clone(&session)));
        tracing::info!(
            repository = %repo.id,
            epoch,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git push log opened"
        );
        Ok(true)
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
        cancel: &CancellationToken,
    ) -> Result<RwLockReadGuard<'_, Option<(Instant, Vec<LockRecord>)>>> {
        let fresh = |locks: &Option<(Instant, Vec<LockRecord>)>| {
            locks
                .as_ref()
                .is_some_and(|(read, _)| read.elapsed() < LFS_LOCKS_AGE)
        };
        let locks = self.lfs_locks.read().await;
        if fresh(&locks) {
            return Ok(locks);
        }
        drop(locks);
        let mut locks = self.lfs_locks.write().await;
        if !fresh(&locks) {
            let read = Instant::now();
            *locks = Some((read, active_locks(entry, cancel).await?));
        }
        Ok(locks.downgrade())
    }

    /// Keep pushes that create refs from committing while a test holds this.
    #[cfg(test)]
    pub(crate) async fn hold_names(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.names).lock_owned().await
    }

    /// Change LFS locks after every push that relied on the previous ones.
    pub(crate) async fn change_lfs_locks<T>(&self, change: impl Future<Output = T>) -> T {
        let mut locks = self.lfs_locks.write().await;
        // The change may take effect even if its caller sees an error.
        *locks = None;
        change.await
    }
}

fn overlay(layout: &StoreLayout<Store>, pending: &PendingObjects) -> StoreLayout<Store> {
    StoreLayout::with_global_prefix(
        layout.store().clone().with_pending_objects(pending.clone()),
        layout.repo_prefix().to_owned(),
        layout.global_prefix().to_owned(),
    )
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
    log: Arc<PushLog>,
    session: Arc<Session>,
    /// Refs that the push builds on.
    view: Arc<CapsuleRepositoryCapture>,
    /// Refs that the push changes.
    refs: BTreeSet<String>,
    request: String,
    protection: TaskTrackerToken,
    _held: Vec<OwnedMutexGuard<()>>,
}

impl Turn {
    /// GC admission for objects that the push uploads.
    pub(super) fn writers(&self) -> GcWriters {
        self.session.pin.writers()
    }

    /// The repository's own rules, without those of its organization.
    pub(super) fn rules(&self) -> Arc<RefPolicy> {
        Arc::clone(&self.session.rules)
    }

    /// Build on the newest refs. The turn keeps those that it changes from moving.
    pub(super) async fn git_view(&mut self) -> Result<Arc<CapsuleRepositoryView>> {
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
        let Push {
            transaction,
            logged:
                LoggedPublication {
                    publication,
                    heads,
                    leaf,
                },
            hints,
            closure,
            webhooks,
        } = push;
        let chunks = if leaf.len() > git_log::MAX_LEAF {
            // This push's pin keeps the object until the entry names it.
            let path = self.log.origin.capsule_path(&publication.run_hash);
            let store = self.log.origin.store();
            store.put_direct_capsule(&path, leaf.clone()).await?;
            Vec::new()
        } else {
            git_log::encode_leaf(&leaf)
        };
        let entry = Entry {
            placement: self.session.placement,
            publication,
            heads,
            chunks: chunks.len(),
        };
        let creates = transaction
            .edits()
            .iter()
            .any(|edit| edit.expected_old().is_none());
        let deletes = transaction
            .edits()
            .iter()
            .any(|edit| edit.new_oid().is_none());
        let mut refused = None;
        let mut granted = Some(granted);
        for _ in 0..APPEND_ATTEMPTS {
            let started = Instant::now();
            // Hold this until later pushes can see the new names.
            let _names = if creates {
                let names = Arc::clone(&self.log.names).lock_owned();
                Some(wait(names, Some(cancel)).await?)
            } else {
                None
            };
            let Some(slot) = wait(self.session.begin(), Some(cancel)).await? else {
                // Pull requests can change between two sessions, and a deletion
                // was checked against them. Otherwise, an unchanged policy that
                // the Cell refused means that the repository takes no pushes.
                // The direct path checks and reports both.
                if deletes
                    || !self.rejoin(server, repo, cancel).await?
                    || refused == Some(self.session.rules.version())
                {
                    return Ok(Commit::Direct);
                }
                granted = None;
                continue;
            };
            if creates {
                self.check_names(&transaction)?;
            }
            // Waiting for a place in the log can outlast the first check.
            let current = match granted.filter(|granted| granted.is_current()) {
                Some(granted) => granted,
                None => authorization.check(self.rules()).await?,
            };
            granted = Some(current);
            let submission = Submission {
                session: self.session.id,
                opened: self.session.opened,
                epoch: self.session.epoch,
                authority: current,
                policy: self.session.rules.version(),
                request: self.request.clone(),
                transaction: transaction.clone(),
                entry: entry.clone(),
                leaf: chunks.clone(),
                hints: hints.clone(),
                closure: closure.clone(),
                webhooks: webhooks.clone(),
                applied: slot.applied,
            };
            let identity = crate::app::mutation_identity()?;
            let outcome = match client
                .command::<Append>(repo.id, identity, submission)
                .await
            {
                Ok(committed) => committed.output,
                Err(crate::cells::Error::Pending { source }) => {
                    tracing::warn!(repository = %repo.id, %source, "Git push append is unresolved");
                    self.session.retire(true);
                    drop(slot);
                    if self.resolve(server, repo, &transaction).await? {
                        return Ok(Commit::Accepted);
                    }
                    continue;
                }
                Err(error) => return Err(authority(error).into()),
            };
            match outcome {
                Outcome::Accepted { sequence } => {
                    let accepted = Accepted { entry, leaf };
                    self.log.accept(slot, sequence, accepted).await;
                    tracing::info!(
                        phase = "append",
                        sequence,
                        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                        "Git receive phase completed"
                    );
                    return Ok(Commit::Accepted);
                }
                Outcome::Busy => return Ok(Commit::Direct),
                Outcome::Expired => {
                    tracing::info!(repository = %repo.id, "Git push authority expired before its commit");
                    granted = None;
                }
                Outcome::Stale => self.session.retire(false),
                Outcome::Policy => {
                    refused = Some(self.session.rules.version());
                    self.session.retire(false);
                }
            }
        }
        Ok(Commit::Direct)
    }

    /// Reject new refs whose names conflict with refs that the session shows by now.
    fn check_names(&self, transaction: &CapsuleTransaction) -> Result<()> {
        let view = self.session.view().ref_view()?;
        let mut names: BTreeSet<_> = view.refs().keys().map(String::as_str).collect();
        for edit in transaction.edits() {
            if edit.new_oid().is_some() {
                names.insert(edit.ref_name());
            } else {
                names.remove(edit.ref_name());
            }
        }
        crab_git::refname::validate_ref_namespace(names).map_err(|error| {
            tracing::debug!(%error, "Git push lost a race for a ref name");
            ReceiveError::BranchChanged
        })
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
            Ok(found) => Ok(found.as_ref() == Some(transaction)),
            Err(error) => {
                tracing::warn!(repository = %repo.id, ?error, "Git push outcome is unknown");
                Err(unavailable())
            }
        }
    }
}

impl PushLog {
    /// Show one committed push to later reads and hand it to the worker.
    async fn accept(&self, slot: Slot, sequence: u64, accepted: Accepted) {
        let session = Arc::clone(&slot.session);
        let accepted = Arc::new(accepted);
        let shown = async {
            if accepted.entry.chunks > 0 {
                let path = self
                    .origin
                    .capsule_path(&accepted.entry.publication.run_hash);
                self.pending.insert(&path, accepted.leaf.clone()).await?;
            }
            let _swap = session.swap.lock().await;
            session.progress.send_modify(|progress| {
                progress.entries.insert(sequence, Arc::clone(&accepted));
                progress.recorded = progress.recorded.max(slot.applied);
            });
            let view = session.view();
            let view = view.with_accepted(&accepted.entry.heads).await?;
            *lock(&session.view) = Arc::new(view);
            Ok::<_, ReceiveError>(())
        }
        .await;
        drop(slot);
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
pub(super) async fn find_request(
    server: &Server,
    repo: &Repository,
    request: &str,
) -> Result<Option<CapsuleTransaction>> {
    // Fixtures and administrative commands have no Cell to ask.
    let Some(client) = server.cells() else {
        return Ok(None);
    };
    let found = client.query::<FindRequest>(repo.id, None, request.to_owned());
    Ok(found.await.map_err(authority)?.output)
}
