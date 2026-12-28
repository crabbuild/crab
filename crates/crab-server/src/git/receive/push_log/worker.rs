//! Moves accepted pushes from the Cell log to the origin.

use std::{sync::Arc, time::Duration};

use crab_coordination::PublicationPin;
use crab_metadata::capsule_protocol::{CapsuleRun, RepositoryRoot};
use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use crab_remote::publication::LogPin;
use crab_remote_git::RepositoryIdentity;
use crab_write::capsule_protocol::{InstalledHeads, LogEntry, install_logged, open_root};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Accepted, KeptRun, PushLog, ROOM, ROOM_BYTES, Session, VIEW_BYTES, lock};
use crate::{
    cells::{
        CellClient,
        repository::git_log::{self, Entry, Leaf, LeafInput, Load, Mark, Settle},
    },
    git::receive::{
        ReceiveError, Result,
        fence::{authority, unavailable},
    },
    repository::views::{LastViews, Opened},
};

/// Collects pushes, so that several share a run and a conditional head write.
///
/// Until then only the nodes of the log hold them. That is the case anyway until the
/// Cell flushes to object storage, which takes longer.
const LINGER: Duration = Duration::from_secs(1);
/// Enough pushes to install without waiting for more. The rest of the room takes those
/// that arrive meanwhile.
const BATCH: usize = ROOM / 4;
const BATCH_BYTES: usize = ROOM_BYTES / 4;
/// Reopening costs about as many requests as this long an idle pin.
pub(super) const IDLE: Duration = Duration::from_secs(10);
/// Longest time that an open session can delay garbage collection unnoticed.
const GATE_POLL: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// Shutdown leaves the rest of the log to the next owner.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(20);
/// Leaves that recovery reads from the Cell at a time.
const LEAF_READS: usize = 8;

/// Writes log entries to the origin for one owner epoch.
pub(super) struct Installer {
    log: Arc<PushLog>,
    client: Arc<CellClient>,
    repository: Uuid,
    placement: u64,
    epoch: u64,
    heads: InstalledHeads,
}

impl Installer {
    pub(super) fn new(
        log: Arc<PushLog>,
        client: Arc<CellClient>,
        repository: Uuid,
        placement: u64,
        epoch: u64,
    ) -> Self {
        Self {
            log,
            client,
            repository,
            placement,
            epoch,
            heads: InstalledHeads::default(),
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
            let foreign = |(_, entry): &(u64, Entry)| entry.placement != self.placement;
            if page.epoch != self.epoch || page.entries.iter().any(foreign) {
                return Err(unavailable());
            }
            let Some(&(last, _)) = page.entries.last() else {
                self.install(root.record().root(), &entries).await?;
                entries.clear();
                if self.end_session(after).await? {
                    return Ok(());
                }
                // An append committed after this page was read.
                continue;
            };
            let installer = &*self;
            let leaves = page
                .entries
                .into_iter()
                .map(|(sequence, entry)| async move {
                    let leaf = installer.leaf(sequence, &entry).await?;
                    Ok::<_, ReceiveError>(Accepted { entry, leaf })
                });
            let leaves = stream::iter(leaves.collect::<Vec<_>>()).buffered(LEAF_READS);
            entries.extend(leaves.try_collect::<Vec<_>>().await?);
            after = last;
        }
    }

    /// End the log's session unless an entry follows those that the origin has.
    async fn end_session(&self, applied: u64) -> Result<bool> {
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
                return Ok(state.has_ended());
            }
        }
    }

    async fn leaf(&self, sequence: u64, entry: &Entry) -> Result<Option<KeptRun>> {
        if entry.chunks == 0 {
            return Ok(None);
        }
        let mut chunks = Vec::with_capacity(entry.chunks);
        while chunks.len() < entry.chunks {
            let skip = chunks.len();
            let input = LeafInput { sequence, skip };
            let query = self.client.query::<Leaf>(self.repository, None, input);
            chunks.extend(query.await.map_err(authority)?.output);
            if chunks.len() == skip {
                return Err(unavailable());
            }
        }
        let bytes = git_log::decode_leaf(&entry.accepted.leaf, &chunks).map_err(authority)?;
        let leaf = bytes.clone();
        let run = tokio::task::spawn_blocking(move || CapsuleRun::decode(leaf)).await??;
        Ok(Some(KeptRun { run, bytes }))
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
        install_logged(&self.log.origin, root, &entries, &mut self.heads).await?;
        Ok(())
    }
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
}

/// Installs one session's entries until it closes.
pub(super) struct Worker {
    installer: Installer,
    session: Arc<Session>,
    views: (Arc<LastViews>, RepositoryIdentity),
    shutdown: CancellationToken,
    gate_poll: Instant,
}

impl Worker {
    pub(super) fn new(
        installer: Installer,
        session: Arc<Session>,
        views: (Arc<LastViews>, RepositoryIdentity),
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            installer,
            session,
            views,
            shutdown,
            gate_poll: Instant::now() + GATE_POLL,
        }
    }

    pub(super) async fn run(mut self) {
        let shutdown = self.shutdown.clone();
        let expired = async {
            shutdown.cancelled().await;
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
        let has_moved_refs = session.progress.borrow().applied >= session.opened;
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
                Step::Install => {
                    self.linger().await;
                    self.install_accepted().await?;
                }
                Step::Rebase(root) => {
                    if let Err(error) = self.rebase().await {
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
            if self.shutdown.is_cancelled() || self.blocks_gate().await {
                session.retire(false);
            }
            {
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
            }
            tokio::select! {
                _ = changes.changed() => idle = Instant::now() + IDLE,
                () = tokio::time::sleep_until(idle) => {
                    // Reads alone don't keep leaves in memory that the origin has. The
                    // session that they open next starts without them.
                    let holds_leaves = session.progress.borrow().kept > 0;
                    let read = self.installer.log.last_read().filter(|_| !holds_leaves);
                    if let Some(left) = read.and_then(|read| IDLE.checked_sub(read.elapsed())) {
                        idle = Instant::now() + left;
                        continue;
                    }
                    session.progress.send_if_modified(|progress| {
                        // A push joins under the read half of this lock.
                        let unused = session.turns.is_empty()
                            && progress.entries.is_empty()
                            && progress.appending == 0;
                        progress.closing |= unused;
                        unused
                    });
                    idle = Instant::now() + IDLE;
                }
                () = tokio::time::sleep_until(self.gate_poll) => {}
                () = self.shutdown.cancelled() => {}
            }
        }
    }

    /// Whether a sweep or handoff waits for this session's pin.
    async fn blocks_gate(&mut self) -> bool {
        if Instant::now() < self.gate_poll {
            return false;
        }
        let blocks = self.session.pin.blocks_gate().await;
        self.gate_poll = Instant::now() + GATE_POLL;
        blocks.unwrap_or_else(|error| {
            tracing::warn!(%error, "Git push log could not read its GC gates");
            false
        })
    }

    async fn linger(&self) {
        let mut changes = self.session.progress.subscribe();
        let enough = changes.wait_for(|progress| {
            progress.closing
                || progress.wanted > progress.applied
                || progress.rebased < progress.roots
                || progress.entries.len() >= BATCH
                || progress.bytes >= BATCH_BYTES
        });
        let _ = tokio::time::timeout(LINGER, enough).await;
    }

    /// Install the entries accepted so far. Only this worker removes them.
    async fn install_accepted(&mut self) -> Result<()> {
        let batch = self.session.progress.borrow().entries.clone();
        if batch.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        let view = self.session.view();
        let root = view.root_snapshot().record().root();
        let mut retry = Retry(RETRY);
        loop {
            let entries = batch.values().map(Arc::as_ref);
            let Err(error) = self.installer.install(root, entries).await else {
                break;
            };
            retry.pause(&self.installer, error).await?;
        }
        let progress = &self.session.progress;
        progress.send_modify(|progress| progress.install(batch.keys()));
        tracing::info!(
            repository = %self.installer.repository,
            entries = batch.len(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "accepted Git pushes reached the origin"
        );
        Ok(())
    }

    /// Move the view to the origin's current root and runs.
    ///
    /// Views that readers still use keep the previous leaves for themselves.
    async fn rebase(&self) -> Result<()> {
        let session = &self.session;
        let log = &self.installer.log;
        let root = open_root(&log.origin).await?;
        let kept = session.progress.borrow().kept;
        if kept < VIEW_BYTES
            && root.record().digest() == session.view().root_snapshot().record().digest()
        {
            return Ok(());
        }
        let started = Instant::now();
        let origin = CapsuleRepositoryCapture::from_root(log.origin.clone(), root).await?;
        let refs = Arc::new(log.without_leaves(&origin));
        // Open the history before pushes have to wait. The next view continues it.
        let (views, identity) = &self.views;
        let view = views.open(identity, origin).await?;
        let _swap = session.swap.lock().await;
        // This worker has removed none of these since the capture began, so every
        // accepted push is either in the capture or here.
        let accepted = session.progress.borrow().entries.clone();
        for accepted in accepted.values() {
            accepted.show_leaf(&refs).await?;
        }
        let entries = accepted.values().map(|accepted| &accepted.entry.accepted);
        let next = Arc::new(refs.with_accepted(entries).await?);
        let mut git_view = session.git_view.lock().await;
        *git_view = Some(Opened { refs, view });
        *lock(&session.view) = next;
        session.progress.send_modify(|progress| progress.kept = 0);
        tracing::info!(
            repository = %self.installer.repository,
            entries = accepted.len(),
            kept_bytes = kept,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git push log moved to the origin's current runs"
        );
        Ok(())
    }
}
