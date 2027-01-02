//! One pack for all clients that ask for the same objects.
//!
//! The jobs of a pipeline clone one commit at about the same time, or update an older
//! clone to it. The server plans and builds their pack once.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use crab_read::{UploadPackFilter, upload_pack_wire::FetchRequest};
use crab_remote_git::{
    CacheAccess, CacheOutcome, GeneratedPack, RemoteGitMetrics as _, RemoteGitRepository,
    RepositoryIdentity, RepositoryRefs,
};
use gix_hash::ObjectId;
use tokio::{
    sync::{OnceCell, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use super::{GitError, Growing};
use crate::metrics::Metrics;

/// How long a pack stays for later clients.
const KEPT: Duration = Duration::from_secs(5 * 60);
/// Packs that stay at once. Each one is an open file.
const MAX_KEPT: usize = 64;

/// All that decides which objects a pack holds.
///
/// What a commit reaches never changes, so the pack stays right when refs move. Each
/// request still has to prove that it may see its wants.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    repository: RepositoryIdentity,
    wants: Vec<ObjectId>,
    /// All that the clients of an update named as theirs, known here or not.
    haves: Vec<ObjectId>,
    /// Whether a delta may name a base that these clients have.
    is_thin: bool,
    deepen: Option<u32>,
    deepen_since: Option<i64>,
    filter: UploadPackFilter,
    /// Digest of the annotated tags that can join the pack.
    tags: Option<blake3::Hash>,
}

impl Key {
    /// Name the pack of a clone.
    ///
    /// Returns `None` if anything else decides about the pack, such as history that
    /// the client has, or if nobody else is likely to ask for it.
    pub(super) fn clone_of(
        repository: &RemoteGitRepository,
        refs: &RepositoryRefs,
        request: &FetchRequest,
    ) -> Option<Self> {
        let is_clone = request.done && request.haves.is_empty() && request.shallow.is_empty();
        let is_relative = request.deepen_relative || !request.deepen_not.is_empty();
        let names_objects = matches!(
            request.filter,
            UploadPackFilter::Sparse { .. } | UploadPackFilter::Combine(_)
        );
        if request.wants.is_empty() || !is_clone || is_relative || names_objects {
            return None;
        }
        if request.deepen.is_none() && request.deepen_since.is_none() {
            // Partial clones fetch files one by one when they need them.
            let tips = refs.entries.iter().map(|reference| reference.target);
            let tips = tips.collect::<HashSet<_>>();
            if !request.wants.iter().all(|want| tips.contains(want)) {
                return None;
            }
        }
        Some(Self::new(repository, refs, request))
    }

    /// Name the pack of an ordinary request with haves.
    pub(super) fn update(
        repository: &RemoteGitRepository,
        refs: &RepositoryRefs,
        request: &FetchRequest,
    ) -> Self {
        Self {
            haves: sorted(&request.haves),
            is_thin: request.thin_pack,
            ..Self::new(repository, refs, request)
        }
    }

    fn new(
        repository: &RemoteGitRepository,
        refs: &RepositoryRefs,
        request: &FetchRequest,
    ) -> Self {
        let tags = request.include_tags.then(|| {
            let mut digest = blake3::Hasher::new();
            for tag in refs.entries.iter().filter(|tag| tag.peeled.is_some()) {
                digest.update(tag.target.as_bytes());
            }
            digest.finalize()
        });
        Self {
            repository: repository.identity().placement(),
            wants: sorted(&request.wants),
            haves: Vec::new(),
            is_thin: false,
            deepen: request.deepen,
            deepen_since: request.deepen_since,
            filter: request.filter.clone(),
            tags,
        }
    }
}

fn sorted(oids: &[ObjectId]) -> Vec<ObjectId> {
    let mut oids = oids.to_vec();
    oids.sort_unstable();
    oids.dedup();
    oids
}

/// The packs that clients wait for, and those built within [`KEPT`].
#[derive(Default)]
pub(crate) struct Clones(Mutex<HashMap<Key, Arc<Shared>>>);

struct Shared {
    pack: OnceCell<Result<GeneratedPack, Arc<GitError>>>,
    /// Only the current build may publish a prefix. The final result stays in `pack`.
    growing: watch::Sender<Option<Growing>>,
    opened: Instant,
    /// Done once the first client builds the pack or has left.
    first: CancellationToken,
    /// Done once the pack is there or has failed.
    built: CancellationToken,
    /// Done once nobody uses the pack or can find it.
    gone: CancellationToken,
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.gone.cancel();
    }
}

impl Shared {
    /// Whether only later clients would use the pack.
    fn is_kept(self: &Arc<Self>) -> bool {
        let is_free =
            |pack: &Result<GeneratedPack, _>| !pack.as_ref().is_ok_and(|pack| pack.is_shared());
        Arc::strong_count(self) == 1 && self.pack.get().is_some_and(is_free)
    }
}

impl Clones {
    /// Join the clients that ask for the same objects.
    pub(super) fn join(self: &Arc<Self>, key: Key, metrics: &Metrics) -> Joined {
        let mut entries = self.entries();
        let found = entries.get(&key).map(Arc::clone);
        let outcome = match &found {
            Some(shared) if shared.pack.initialized() => CacheOutcome::Hit,
            Some(_) => CacheOutcome::Coalesced,
            None => CacheOutcome::Miss,
        };
        metrics.record_cache(CacheAccess::GeneratedPack, outcome, 1);
        let is_first = found.is_none();
        let mut surplus = None;
        let shared = found.unwrap_or_else(|| {
            // Their clients left before anyone built the pack.
            entries.retain(|_, shared| shared.pack.initialized() || Arc::strong_count(shared) > 1);
            if entries.len() >= MAX_KEPT {
                surplus = take_oldest(&mut entries);
            }
            let shared = Arc::new(Shared {
                pack: OnceCell::new(),
                growing: watch::Sender::new(None),
                opened: Instant::now(),
                first: CancellationToken::new(),
                built: CancellationToken::new(),
                gone: CancellationToken::new(),
            });
            entries.insert(key, Arc::clone(&shared));
            shared
        });
        drop(entries);
        drop(surplus);
        Joined {
            clones: Arc::clone(self),
            shared,
            is_first,
        }
    }

    /// Give up the oldest pack that only later clients would use, if there is one.
    pub(crate) fn drop_oldest(&self) -> bool {
        // The pack's file is deleted after others can use the entries again.
        let oldest = take_oldest(&mut self.entries());
        oldest.is_some()
    }

    fn forget(&self, shared: &Weak<Shared>) {
        let is_it = |found: &Arc<Shared>| std::ptr::eq(Arc::as_ptr(found), shared.as_ptr());
        let forgotten = self.entries().extract_if(|_, found| is_it(found)).next();
        drop(forgotten);
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<Key, Arc<Shared>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Remove the oldest pack that nobody downloads.
///
/// Updates go first. They come with every push, and take less work than a clone.
fn take_oldest(entries: &mut HashMap<Key, Arc<Shared>>) -> Option<Arc<Shared>> {
    let kept = entries.iter().filter(|(_, shared)| shared.is_kept());
    let (key, _) = kept.min_by_key(|(key, shared)| (key.haves.is_empty(), shared.opened))?;
    let key = key.clone();
    entries.remove(&key)
}

/// One client among those that ask for the same objects.
pub(super) struct Joined {
    clones: Arc<Clones>,
    shared: Arc<Shared>,
    /// Whether this client came first, and so builds the pack unless it leaves.
    pub(super) is_first: bool,
}

impl Joined {
    pub(super) fn stream(&self) -> watch::Sender<Option<Growing>> {
        self.shared.growing.clone()
    }

    /// Clients without sideband-all need the shallow boundary before they can
    /// start their reply. A growing pack already has it.
    pub(super) async fn is_ready_within(&self, time: Duration) -> bool {
        if self.is_first {
            return false;
        }
        let mut growing = self.shared.growing.subscribe();
        tokio::select! {
            () = self.shared.built.cancelled() => true,
            Ok(_) = growing.wait_for(Option::is_some) => true,
            () = tokio::time::sleep(time) => false,
        }
    }

    /// Wait for the pack, or run `build` if no other client builds it.
    pub(super) async fn pack(
        &self,
        cancel: &CancellationToken,
        build: impl Future<Output = Result<GeneratedPack, GitError>>,
    ) -> Result<GeneratedPack, GitError> {
        if !self.is_first {
            // The first client holds the transfer slot that building takes. Whoever
            // built before it would wait for another slot, and it for that build.
            self.shared.first.cancelled().await;
        }
        let built = self.shared.pack.get_or_try_init(|| async {
            self.shared.first.cancel();
            match build.await {
                Ok(pack) => {
                    self.expire();
                    Ok(Ok(pack))
                }
                // A retry can take over only before a prefix is visible. Otherwise it
                // could make readers of an abandoned file report a successful transfer.
                Err(error)
                    if (cancel.is_cancelled() || matches!(error, GitError::Busy))
                        && self.shared.growing.borrow().is_none() =>
                {
                    Err(error)
                }
                Err(error) => Ok(Err(Arc::new(error))),
            }
        });
        let built = built.await?;
        if !self.shared.built.is_cancelled() {
            self.shared.built.cancel();
            self.shared.growing.send_replace(None);
        }
        built.clone().map_err(|error| {
            // Clients that come later try again.
            self.clones.forget(&Arc::downgrade(&self.shared));
            GitError::Shared(error)
        })
    }

    /// Return the disk space of the pack in a while, even if nobody asks for it again.
    fn expire(&self) {
        let clones = Arc::downgrade(&self.clones);
        let shared = Arc::downgrade(&self.shared);
        let gone = self.shared.gone.clone();
        tokio::spawn(async move {
            // Many packs are gone earlier, and their timers must not pile up.
            let expired = tokio::time::timeout(KEPT, gone.cancelled()).await.is_err();
            if expired && let Some(clones) = clones.upgrade() {
                clones.forget(&shared);
            }
        });
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        if self.is_first {
            self.shared.first.cancel();
        }
    }
}

#[cfg(test)]
#[path = "clones_tests.rs"]
mod tests;
