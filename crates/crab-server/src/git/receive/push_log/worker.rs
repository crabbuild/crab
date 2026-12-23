//! Moves accepted pushes from the Cell log to the origin.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use crab_coordination::{PublicationPin, write_coordinator::CoordinatedCapsulePublication};
use crab_metadata::capsule_protocol::{AcceptedRefHead, RepositoryRoot};
use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use crab_remote::publication::LogPin;
use crab_write::capsule_protocol::{InstalledHead, install_logged_head, open_root};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Accepted, PushLog, Session, lock};
use crate::{
    cells::{
        CellClient,
        repository::git_log::{self, Entry, Leaf, LeafInput, Load, Mark, Settle},
    },
    git::receive::{
        ReceiveError, Result,
        fence::{authority, unavailable},
    },
};

/// Collects pushes, so that one conditional head write covers several of them.
const LINGER: Duration = Duration::from_millis(250);
/// Reopening costs about as many requests as this long an idle pin.
pub(super) const IDLE: Duration = Duration::from_secs(10);
/// Longest time that an open session can delay garbage collection unnoticed.
const GATE_POLL: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// Shutdown leaves the rest of the log to the next owner.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(20);
const TRANSFERS: usize = 8;
const KNOWN_HEADS: usize = 1024;

/// Writes log entries to the origin for one owner epoch.
pub(super) struct Installer {
    log: Arc<PushLog>,
    client: Arc<CellClient>,
    repository: Uuid,
    placement: u64,
    epoch: u64,
    /// Heads that this owner left at the origin, to extend without another read.
    heads: HashMap<String, InstalledHead>,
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
            heads: HashMap::new(),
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
        let pin = LogPin::acquire(&self.log.layout, attempt).await?;
        let result = self.replay(0).await;
        pin.release().await;
        result
    }

    /// Install every entry after `after` from the Cell, then end its session.
    async fn replay(&mut self, mut after: u64) -> Result<()> {
        let root = open_root(&self.log.origin).await?;
        loop {
            let query = self.client.query::<Load>(self.repository, None, after);
            let page = query.await.map_err(authority)?.output;
            let foreign = |(_, entry): &(u64, Entry)| entry.placement != self.placement;
            if page.epoch != self.epoch || page.entries.iter().any(foreign) {
                return Err(unavailable());
            }
            let Some(&(last, _)) = page.entries.last() else {
                let mark = Mark {
                    epoch: self.epoch,
                    applied: after,
                };
                let identity = crate::app::mutation_identity()?;
                let command = self
                    .client
                    .command::<Settle>(self.repository, identity, mark);
                let state = command.await.map_err(authority)?.output;
                if state.ok_or_else(unavailable)?.is_settled() {
                    return Ok(());
                }
                // An append committed after this page was read.
                continue;
            };
            let installer = &*self;
            let uploads = page
                .entries
                .iter()
                .filter(|(_, entry)| entry.chunks > 0)
                .map(|(sequence, entry)| async move {
                    let leaf = installer.leaf(*sequence, entry).await?;
                    installer.upload(&entry.publication, leaf).await
                })
                .collect::<Vec<_>>();
            stream::iter(uploads)
                .buffer_unordered(TRANSFERS)
                .try_collect::<()>()
                .await?;
            let chains = chains(page.entries.iter().map(|(_, entry)| entry));
            self.install_heads(root.record().root(), chains).await?;
            after = last;
        }
    }

    async fn leaf(&self, sequence: u64, entry: &Entry) -> Result<Bytes> {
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
        Ok(git_log::decode_leaf(&entry.publication, &chunks).map_err(authority)?)
    }

    async fn install(
        &mut self,
        root: &RepositoryRoot,
        batch: &BTreeMap<u64, Arc<Accepted>>,
    ) -> Result<()> {
        let uploads = batch
            .values()
            .filter(|accepted| accepted.entry.chunks > 0)
            .map(|accepted| self.upload(&accepted.entry.publication, accepted.leaf.clone()))
            .collect::<Vec<_>>();
        stream::iter(uploads)
            .buffer_unordered(TRANSFERS)
            .try_collect::<()>()
            .await?;
        let chains = chains(batch.values().map(|accepted| &accepted.entry));
        self.install_heads(root, chains).await
    }

    async fn upload(&self, publication: &CoordinatedCapsulePublication, leaf: Bytes) -> Result<()> {
        let origin = &self.log.origin;
        let path = origin.capsule_path(&publication.run_hash);
        origin.store().put_direct_capsule(&path, leaf).await?;
        Ok(())
    }

    /// Install the newest state of each ref. The origin must have every leaf.
    async fn install_heads(
        &mut self,
        root: &RepositoryRoot,
        chains: BTreeMap<String, Vec<AcceptedRefHead>>,
    ) -> Result<()> {
        if self.heads.len() > KNOWN_HEADS {
            self.heads.clear();
        }
        let origin = &self.log.origin;
        let work = chains
            .into_iter()
            .map(|(name, chain)| {
                let known = self.heads.remove(&name);
                async move {
                    let installed = install_logged_head(origin, root, &chain, known).await?;
                    Ok::<_, ReceiveError>((name, installed))
                }
            })
            .collect::<Vec<_>>();
        let installed = stream::iter(work)
            .buffer_unordered(TRANSFERS)
            .try_collect::<Vec<_>>()
            .await?;
        self.heads.extend(installed);
        Ok(())
    }
}

/// Successive heads of each ref, in log order.
fn chains<'a>(entries: impl Iterator<Item = &'a Entry>) -> BTreeMap<String, Vec<AcceptedRefHead>> {
    let mut chains = BTreeMap::<String, Vec<AcceptedRefHead>>::new();
    for head in entries.flat_map(|entry| &entry.heads) {
        let name = head.head.ref_name().to_owned();
        chains.entry(name).or_default().push(head.clone());
    }
    chains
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
    shutdown: CancellationToken,
    gate_poll: Instant,
}

impl Worker {
    pub(super) fn new(
        installer: Installer,
        session: Arc<Session>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            installer,
            session,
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
            ..
        } = self;
        log.live.send_modify(|live| {
            live.session = None;
            if !settled {
                // Nothing may read or extend refs here before a new recovery.
                live.epoch = None;
            }
        });
        session.closed.cancel();
        // An admitted push may still rely on this pin after its session closed.
        session.turns.close();
        session.turns.wait().await;
        let mut release = true;
        log.live.send_modify(|live| {
            if !settled && live.epoch.is_none() {
                live.unsettled.push(Arc::clone(&session));
                release = false;
            }
        });
        if release {
            session.pin.release().await;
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
                if !progress.entries.is_empty() {
                    return Some(Step::Install);
                }
                if progress.rebased < progress.roots {
                    return Some(Step::Rebase(progress.roots));
                }
            }
            tokio::select! {
                _ = changes.changed() => idle = Instant::now() + IDLE,
                () = tokio::time::sleep_until(idle) => {
                    let read = self.installer.log.last_read();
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
        let closing = changes.wait_for(|progress| progress.closing);
        let _ = tokio::time::timeout(LINGER, closing).await;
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
        while let Err(error) = self.installer.install(root, &batch).await {
            retry.pause(&self.installer, error).await?;
        }
        let log = &self.installer.log;
        for accepted in batch.values().filter(|accepted| accepted.entry.chunks > 0) {
            let path = log
                .origin
                .capsule_path(&accepted.entry.publication.run_hash);
            log.pending.remove(&path).await?;
        }
        self.session.progress.send_modify(|progress| {
            for sequence in batch.keys() {
                progress.entries.remove(sequence);
                progress.installed.insert(*sequence);
            }
            while progress.installed.remove(&(progress.applied + 1)) {
                progress.applied += 1;
            }
        });
        tracing::info!(
            repository = %self.installer.repository,
            entries = batch.len(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "accepted Git pushes reached the origin"
        );
        Ok(())
    }

    /// Move the view to the root that maintenance published.
    async fn rebase(&self) -> Result<()> {
        let session = &self.session;
        let layout = &self.installer.log.layout;
        let root = open_root(layout).await?;
        if root.record().digest() == session.view().root_snapshot().record().digest() {
            return Ok(());
        }
        let origin = CapsuleRepositoryCapture::capture(layout.clone(), root, None).await?;
        let _swap = session.swap.lock().await;
        // This worker has removed none of these since the capture began, so every
        // accepted push is either in the capture or here.
        let accepted = session.progress.borrow().entries.clone();
        let heads = accepted
            .values()
            .flat_map(|accepted| &accepted.entry.heads)
            .collect::<Vec<_>>();
        *lock(&session.view) = Arc::new(origin.with_accepted(heads).await?);
        Ok(())
    }
}
