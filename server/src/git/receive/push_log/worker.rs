//! Moves accepted pushes from the Cell log to the origin.

use std::{sync::Arc, time::Duration};

use crab_coordination::PublicationPin;
use crab_metadata::capsule_protocol::{CapsuleRun, RepositoryRoot};
use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use crab_remote::publication::LogPin;
use crab_remote_git::RepositoryIdentity;
use crab_write::capsule_protocol::{
    InstalledHeads, LogEntry, OriginWrites, install_logged, open_root,
};
use futures_util::future::OptionFuture;
use tokio::{task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Accepted, KeptRun, PushLog, Session, VIEW_BYTES, lock};
use crate::{
    cells::{
        CellClient,
        repository::git_log::{Entry, Leaf, Load, Logged, Mark, Settle, State},
    },
    git::receive::{
        ReceiveError, Result,
        fence::{authority, unavailable},
    },
    repository::views::{LastViews, Opened},
};

/// Time without a push after which the log ends, and without a Git read after which
/// reads no longer keep the session open.
pub(super) const IDLE: Duration = Duration::from_secs(10);
/// Time that a session stays open for the next push.
///
/// It costs two small reads per [`GATE_POLL`]. Opening another session costs as much as
/// about six minutes of them, and makes the next push wait for several requests to
/// storage one after another.
const AFTER_PUSH: Duration = Duration::from_secs(300);
/// Longest time that an open session can delay garbage collection unnoticed.
const GATE_POLL: Duration = Duration::from_secs(10);
/// Bound live installations per repository. OriginWrites limits the actual
/// uploads and conditional writes across repositories, including multi-ref pushes.
const INSTALLS: usize = 32;
const RETRY: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// Shutdown leaves the rest of the log to the next owner.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(20);

/// Writes log entries to the origin for one owner epoch.
pub(super) struct Installer {
    log: Arc<PushLog>,
    client: Arc<CellClient>,
    repository: Uuid,
    placement: u64,
    epoch: u64,
    heads: InstalledHeads,
    writes: Arc<OriginWrites>,
}

impl Installer {
    pub(super) fn new(
        log: Arc<PushLog>,
        client: Arc<CellClient>,
        repository: Uuid,
        placement: u64,
        epoch: u64,
        writes: Arc<OriginWrites>,
    ) -> Self {
        Self {
            log,
            client,
            repository,
            placement,
            epoch,
            heads: InstalledHeads::default(),
            writes,
        }
    }

    /// Install a log that no session of this process extends.
    ///
    /// The pins of the owner that wrote it still protect objects that its entries
    /// name. Reap them only after this succeeds.
    pub(super) async fn recover(&mut self) -> Result<()> {
        let attempt = PublicationPin {
            repository: self.repository,
            epoch: self.epoch,
            attempt: Uuid::now_v7(),
        };
        let pin = LogPin::acquire(&self.log.origin, attempt).await?;
        let result = self.replay(0).await;
        pin.release().await;
        result
    }

    /// Install every entry after `after` from the Cell, then end its session.
    async fn replay(&mut self, mut after: u64) -> Result<()> {
        let root = open_root(&self.log.origin).await?;
        // The origin can already show a head from any page, and an install accepts
        // only what it knows. Load every page before the first head write.
        let mut entries = Vec::<Accepted>::new();
        loop {
            let query = self.client.query::<Load>(self.repository, None, after);
            let page = query.await.map_err(authority)?.output;
            let foreign = |(_, entry, _): &Logged| entry.placement != self.placement;
            if page.epoch != self.epoch || page.entries.iter().any(foreign) {
                return Err(unavailable());
            }
            let Some(&(last, ..)) = page.entries.last() else {
                self.install(root.record().root(), &entries).await?;
                entries.clear();
                if self.end_log(after).await?.has_ended() {
                    return Ok(());
                }
                // An append committed after this page was read.
                continue;
            };
            let logged = page.entries.into_iter();
            let logged = logged.map(|(_, entry, leaf)| accepted(entry, leaf));
            let decoded = tokio::task::spawn_blocking(|| logged.collect::<Result<Vec<_>>>());
            entries.extend(decoded.await??);
            after = last;
        }
    }

    /// End the log unless an entry follows those that the origin has.
    async fn end_log(&self, applied: u64) -> Result<State> {
        loop {
            let mark = Mark {
                epoch: self.epoch,
                applied,
            };
            let identity = crate::app::mutation_identity()?;
            let command = self
                .client
                .command::<Settle>(self.repository, identity, mark);
            let state = command.await.map_err(authority)?.output;
            let state = state.ok_or_else(unavailable)?;
            if state.has_ended() || !state.is_settled() {
                return Ok(state);
            }
        }
    }

    fn for_push(&mut self, push: &Accepted) -> Self {
        Self {
            log: Arc::clone(&self.log),
            client: Arc::clone(&self.client),
            repository: self.repository,
            placement: self.placement,
            epoch: self.epoch,
            heads: self.heads.take_for(&push.entry.accepted),
            writes: Arc::clone(&self.writes),
        }
    }

    /// A transient fault backs off only this push. Keep an atomic ref set together.
    async fn publish(mut self, root: &RepositoryRoot, push: &Accepted) -> Result<InstalledHeads> {
        let mut retry = Retry(RETRY);
        while let Err(error) = self.install(root, [push]).await {
            retry.pause(&self, error).await?;
        }
        Ok(self.heads)
    }

    /// Show successive entries at the origin.
    async fn install(
        &mut self,
        root: &RepositoryRoot,
        entries: impl IntoIterator<Item = &Accepted>,
    ) -> Result<()> {
        let entries = entries.into_iter().map(|accepted| LogEntry {
            accepted: &accepted.entry.accepted,
            leaf: accepted.leaf.as_ref().map(|leaf| &leaf.run),
        });
        let entries = entries.collect::<Vec<_>>();
        let origin = &self.log.origin;
        install_logged(origin, root, &entries, &mut self.heads, &self.writes).await?;
        Ok(())
    }
}

/// Restore what the log stored of one push.
fn accepted(entry: Entry, leaf: Option<Leaf>) -> Result<Accepted> {
    let leaf = leaf.map(|leaf| {
        let bytes = leaf.unpack(&entry.accepted.leaf).map_err(authority)?;
        let run = CapsuleRun::decode(bytes.clone())?;
        Ok::<_, ReceiveError>(KeptRun { run, bytes })
    });
    let leaf = leaf.transpose()?;
    Ok(Accepted {
        entry,
        leaf,
        replaces: false,
    })
}

/// Backoff between failed attempts to write the origin.
struct Retry(Duration);

impl Retry {
    /// Wait before another attempt, or fail once another owner holds the log.
    async fn pause(&mut self, installer: &Installer, error: ReceiveError) -> Result<()> {
        tracing::warn!(
            repository = %installer.repository,
            ?error,
            "accepted Git pushes wait for the origin"
        );
        // A fenced node has lost the log as well, but can no longer ask who owns it.
        if installer.client.is_closed() {
            return Err(error);
        }
        let owner = installer.client.repository_owner(installer.repository);
        if let Ok(owner) = owner.await
            && owner.epoch != installer.epoch
        {
            return Err(error);
        }
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(RETRY_MAX);
        Ok(())
    }
}

enum Step {
    Install,
    Rebase(u64),
    EndLog,
}

/// Installs one session's entries until it closes.
pub(super) struct Worker {
    installer: Installer,
    session: Arc<Session>,
    views: (Arc<LastViews>, RepositoryIdentity),
    /// Cancelled once the repository's Cell is unloaded.
    unloaded: Option<CancellationToken>,
    shutdown: CancellationToken,
    /// When the origin got the latest push.
    pushed: Option<Instant>,
}

impl Worker {
    pub(super) fn new(
        installer: Installer,
        session: Arc<Session>,
        views: (Arc<LastViews>, RepositoryIdentity),
        unloaded: Option<CancellationToken>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            installer,
            session,
            views,
            unloaded,
            shutdown,
            pushed: None,
        }
    }

    pub(super) async fn run(mut self) {
        let shutdown = self.shutdown.clone();
        let session = Arc::clone(&self.session);
        // A slow gate read must not stop origin writes. The pin still protects
        // every admitted push until the session has drained its turns.
        let watch_gates = async {
            loop {
                tokio::time::sleep(GATE_POLL).await;
                if session.progress.borrow().closing {
                    return;
                }
                match session.pin.blocks_gate().await {
                    Ok(true) => {
                        session.retire(false);
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, "Git push log could not read its GC gates")
                    }
                }
            }
        };
        let expired = async {
            tokio::select! {
                () = shutdown.cancelled() => {}
                () = watch_gates => shutdown.cancelled().await,
            }
            tokio::time::sleep(SHUTDOWN_BUDGET).await;
        };
        let settled = tokio::select! {
            result = self.serve() => {
                let left = self.session.progress.borrow().entries.len();
                match &result {
                    Err(error) if left > 0 => tracing::error!(
                        repository = %self.installer.repository,
                        left,
                        ?error,
                        "accepted Git pushes were left to the next owner"
                    ),
                    Err(_) => tracing::info!(
                        repository = %self.installer.repository,
                        "Git push log ended with its owner epoch"
                    ),
                    Ok(()) => {}
                }
                result.is_ok()
            }
            () = expired => false,
        };
        let Self {
            installer: Installer { log, .. },
            session,
            views: (views, identity),
            shutdown,
            ..
        } = self;
        log.live.send_modify(|live| {
            live.session = None;
            if !settled {
                // Nothing may read or extend refs here before a new recovery.
                live.epoch = None;
                live.behind = Some(session.epoch);
            }
        });
        session.closed.cancel();
        // An admitted push may still rely on this pin after its session closed.
        session.turns.close();
        session.turns.wait().await;
        let mut release = true;
        log.live.send_modify(|live| {
            if !settled && live.behind == Some(session.epoch) {
                live.unsettled.push(session.pin.clone());
                release = false;
            }
        });
        if release {
            session.pin.release().await;
        }
        // The end of a log already renews the view.
        let has_moved_refs = !session.progress.borrow().is_unused();
        if settled && has_moved_refs {
            // The next push or fetch would otherwise start with several requests to
            // storage, one after another, to learn what this session did.
            let renewed = shutdown.run_until_cancelled(views.renew(&identity, &log.origin));
            if let Some(Err(error)) = renewed.await {
                tracing::debug!(%error, "Git view was not renewed after its push log closed");
            }
        }
    }

    async fn serve(&mut self) -> Result<()> {
        while let Some(step) = self.next().await {
            match step {
                Step::Install => self.install_accepted().await?,
                Step::Rebase(root) => {
                    if let Err(error) = self.rebase(VIEW_BYTES).await {
                        // The current view stays valid. It only counts more leaves.
                        tracing::warn!(?error, "Git push log kept its previous root");
                        if self.session.progress.borrow().kept >= VIEW_BYTES {
                            // The next session starts without them.
                            self.session.retire(false);
                        }
                    }
                    let progress = &self.session.progress;
                    progress.send_modify(|progress| progress.rebased = root);
                }
                Step::EndLog => self.end_log().await,
            }
        }
        // Appends that began before the session closed still report their entries.
        let mut progress = self.session.progress.subscribe();
        let _ = progress.wait_for(|progress| progress.appending == 0).await;
        self.install_accepted().await?;
        let (applied, unrecorded) = {
            let progress = self.session.progress.borrow();
            let unrecorded = progress.unresolved || progress.applied > progress.recorded;
            (progress.applied, unrecorded)
        };
        let mut retry = Retry(RETRY);
        while unrecorded && let Err(error) = self.installer.replay(applied).await {
            retry.pause(&self.installer, error).await?;
        }
        Ok(())
    }

    /// Wait for work, or return nothing once the session has to close.
    async fn next(&mut self) -> Option<Step> {
        let session = Arc::clone(&self.session);
        let mut changes = session.progress.subscribe();
        let mut idle = Instant::now() + IDLE;
        loop {
            // Steady pushes never reach the timers below, so check these first.
            if self.shutdown.is_cancelled() || self.is_abandoned() {
                session.retire(false);
            }
            let is_unused = {
                let progress = changes.borrow_and_update();
                if progress.closing {
                    return None;
                }
                // Steady pushes always leave entries here, and maintenance waits
                // for its rebase.
                if progress.rebased < progress.roots || progress.kept >= VIEW_BYTES {
                    return Some(Step::Rebase(progress.roots));
                }
                if !progress.entries.is_empty() {
                    return Some(Step::Install);
                }
                progress.is_unused()
            };
            let unloaded = self.unloaded.as_ref().map(CancellationToken::cancelled);
            tokio::select! {
                _ = changes.changed() => idle = Instant::now() + IDLE,
                () = tokio::time::sleep_until(idle) => {
                    let left = self.time_left();
                    idle = Instant::now() + left.unwrap_or(IDLE).min(IDLE);
                    if left.is_some() {
                        let progress = session.progress.borrow();
                        if progress.is_quiet() && !progress.is_unused() {
                            return Some(Step::EndLog);
                        }
                        continue;
                    }
                    session.progress.send_if_modified(|progress| {
                        // A push joins under the read half of this lock.
                        let has_no_push = session.turns.is_empty() && progress.is_quiet();
                        progress.closing |= has_no_push;
                        has_no_push
                    });
                }
                Some(()) = OptionFuture::from(unloaded), if is_unused => {}
                () = self.shutdown.cancelled() => {}
            }
        }
    }

    /// How much longer the session stays open if nobody uses it.
    fn time_left(&self) -> Option<Duration> {
        let read = self.installer.log.last_read();
        let read = read.and_then(|read| IDLE.checked_sub(read.elapsed()));
        let (views, identity) = &self.views;
        // The pin of a session must not outlast the Cell, see `is_abandoned`. The memory
        // of the views also bounds those that sessions keep.
        let can_stay = self.unloaded.is_some() && views.of(identity).is_some();
        let pushed = self.pushed.filter(|_| can_stay);
        let pushed = pushed.and_then(|pushed| AFTER_PUSH.checked_sub(pushed.elapsed()));
        read.max(pushed)
    }

    /// Whether the Cell was unloaded after the log had ended.
    ///
    /// The other nodes ask the owner of every pin whether it still runs, which would load
    /// the Cell again. A log that did not end needs just that.
    fn is_abandoned(&self) -> bool {
        let unloaded = self.unloaded.as_ref();
        unloaded.is_some_and(CancellationToken::is_cancelled)
            && self.session.progress.borrow().is_unused()
    }

    /// End the log while no push needs it.
    ///
    /// Someone would have to recover it if this process stopped, or if the Cell got a new
    /// epoch. Its leaves also leave memory, because the origin has them by now.
    async fn end_log(&self) {
        let session = &self.session;
        let kept = session.progress.borrow().kept;
        if kept > 0
            && let Err(error) = self.rebase(1).await
        {
            tracing::warn!(
                ?error,
                "Git push log closes, because its view kept old leaves"
            );
            session.retire(false);
            return;
        }
        let mut applied = None;
        session.progress.send_if_modified(|progress| {
            if !progress.closing && progress.is_quiet() {
                progress.ending = true;
                applied = Some(progress.applied);
            }
            false
        });
        let Some(applied) = applied else { return };
        let ended = self.installer.end_log(applied).await;
        session.progress.send_modify(|progress| {
            progress.ending = false;
            match &ended {
                Ok(log) if log.has_ended() => progress.start(log),
                _ => {
                    // The end of the session tries again, and finds what this one missed.
                    progress.closing = true;
                    progress.unresolved = true;
                }
            }
        });
        if let Err(error) = ended {
            tracing::warn!(repository = %self.installer.repository, ?error, "Git push log did not end");
        }
    }

    /// Live pushes hold their ref, namespace and lender guards through confirmation.
    /// They can only build on an already published view. Replay lacks these guards
    /// and must still compute dependencies across the entire log.
    async fn install_accepted(&mut self) -> Result<()> {
        // Confirmations extend one shared view in order of completion. Drive
        // unrelated PUTs even while the worker awaits a view update.
        let mut active = JoinSet::new();
        let mut changes = self.session.progress.subscribe();
        let mut failure = None;
        let mut rebase_after = None;
        loop {
            let (closing, rebase, waiting) = {
                let p = changes.borrow_and_update();
                // Maintenance can finish while an older PUT retries. Keep serving
                // independent refs across that gap, but freeze the cutoff so a
                // steady stream cannot postpone the root refresh indefinitely.
                let refresh = p.rebased < p.roots
                    && p.applied >= *rebase_after.get_or_insert_with(|| p.newest());
                (
                    p.closing,
                    refresh || p.kept >= VIEW_BYTES,
                    !p.waiting.is_empty(),
                )
            };
            // Drain before replacing the root. A closing session must also finish
            // any accepted entries that arrived while it waited for its slots.
            let admit = failure.is_none() && (closing || !rebase) && active.len() < INSTALLS;
            if admit && waiting {
                let mut batch = Vec::new();
                self.session.progress.send_if_modified(|p| {
                    let full = !p.has_room();
                    batch = p.start_install(INSTALLS - active.len());
                    // A dequeue can only unblock producers waiting on room.
                    full && p.has_room()
                });
                let view = self.session.view();
                for (sequence, push) in batch {
                    let installer = self.installer.for_push(&push);
                    let view = Arc::clone(&view);
                    active.spawn(async move {
                        let started = Instant::now();
                        let root = view.root_snapshot().record().root();
                        let heads = installer.publish(root, &push).await?;
                        Ok::<_, ReceiveError>((sequence, push, heads, started))
                    });
                }
            }
            if active.is_empty() {
                return failure.map_or(Ok(()), Err);
            }
            let completed = tokio::select! {
                Some(done) = active.join_next() => done.map_err(ReceiveError::from).and_then(|r| r),
                _ = changes.changed(), if admit && active.len() < INSTALLS => continue,
                () = self.shutdown.cancelled(), if !closing => {
                    self.session.retire(false);
                    continue;
                }
            };
            // Do not abandon conditional writes on a peer's failure. Recovery
            // reconciles the remaining positions once all issued calls return.
            let result = match completed {
                Ok((sequence, push, heads, started)) => {
                    self.installer.heads.remember(heads);
                    self.confirm(sequence, &push, started).await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                self.session.retire(true);
                failure.get_or_insert(error);
            }
        }
    }

    /// Extend the latest view, including any disjoint push that finished first.
    async fn confirm(&mut self, sequence: u64, push: &Accepted, started: Instant) -> Result<()> {
        let view = self.session.view();
        if push.replaces
            && let Ok(before) = self.session.git_view().await
        {
            self.installer.log.replace(before.view);
        }
        push.show_leaf(&view).await?;
        let published = view.with_accepted([&push.entry.accepted]).await?;
        *lock(&self.session.view) = Arc::new(published);
        self.session
            .progress
            .send_modify(|p| p.install(sequence, push.bytes()));
        self.pushed = Some(Instant::now());
        tracing::info!(
            repository = %self.installer.repository,
            entries = 1,
            sequence,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "accepted Git pushes reached the origin"
        );
        Ok(())
    }

    /// Move the view to the origin's current root and runs, unless the root is the same
    /// and the view keeps less than `most` bytes.
    ///
    /// Views that readers still use keep the previous leaves for themselves.
    async fn rebase(&self, most: usize) -> Result<()> {
        let session = &self.session;
        let log = &self.installer.log;
        let root = open_root(&log.origin).await?;
        let kept = session.progress.borrow().kept;
        if kept < most && root.record().digest() == session.view().root_snapshot().record().digest()
        {
            return Ok(());
        }
        let started = Instant::now();
        let origin = CapsuleRepositoryCapture::from_root(log.origin.clone(), root).await?;
        let refs = Arc::new(log.without_leaves(&origin));
        // Open the history before pushes have to wait. The next view continues it.
        let (views, identity) = &self.views;
        let view = views.open(identity, origin).await?;
        // Entries still queued here have no origin proof. Only the installer
        // can expose them, even when maintenance replaces the root.
        let mut git_view = session.git_view.lock().await;
        *lock(&session.view) = Arc::clone(&refs);
        *git_view = Some(Opened { refs, view });
        session.progress.send_modify(|progress| progress.kept = 0);
        tracing::info!(
            repository = %self.installer.repository,
            kept_bytes = kept,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git push log moved to the origin's current runs"
        );
        Ok(())
    }
}
