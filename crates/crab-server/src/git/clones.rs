//! One pack for all clones that ask for the same objects.
//!
//! The jobs of a pipeline clone one commit at about the same time. The server plans
//! and builds their pack once.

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
use tokio::{sync::OnceCell, time::Instant};
use tokio_util::sync::CancellationToken;

use super::GitError;
use crate::metrics::Metrics;

/// How long a pack stays for later clones.
const KEPT: Duration = Duration::from_secs(5 * 60);
/// Packs that stay at once. Each one is an open file.
const MAX_KEPT: usize = 64;

/// All that decides which objects the pack of a clone holds.
///
/// What a commit reaches never changes, so the pack stays right when refs move. Each
/// request still has to prove that it may see its wants.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    repository: RepositoryIdentity,
    wants: Vec<ObjectId>,
    deepen: Option<u32>,
    deepen_since: Option<i64>,
    filter: UploadPackFilter,
    /// Digest of the annotated tags that can join the pack.
    tags: Option<blake3::Hash>,
}

impl Key {
    /// Returns `None` if anything else decides about the pack, such as history that
    /// the client has, or if nobody else is likely to ask for it.
    pub(super) fn new(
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
        let mut wants = request.wants.clone();
        wants.sort_unstable();
        wants.dedup();
        if request.deepen.is_none() && request.deepen_since.is_none() {
            // Partial clones fetch files one by one when they need them.
            let tips = refs.entries.iter().map(|reference| reference.target);
            let tips = tips.collect::<HashSet<_>>();
            if !wants.iter().all(|want| tips.contains(want)) {
                return None;
            }
        }
        let tags = request.include_tags.then(|| {
            let mut digest = blake3::Hasher::new();
            for tag in refs.entries.iter().filter(|tag| tag.peeled.is_some()) {
                digest.update(tag.target.as_bytes());
            }
            digest.finalize()
        });
        Some(Self {
            repository: repository.identity().placement(),
            wants,
            deepen: request.deepen,
            deepen_since: request.deepen_since,
            filter: request.filter.clone(),
            tags,
        })
    }
}

/// The packs that clones wait for, and those built within [`KEPT`].
#[derive(Default)]
pub(crate) struct Clones(Mutex<HashMap<Key, Arc<Shared>>>);

struct Shared {
    pack: OnceCell<Result<GeneratedPack, Arc<GitError>>>,
    opened: Instant,
    /// Done once the first client builds the pack or has left.
    first: CancellationToken,
    /// Done once the pack is there or has failed.
    built: CancellationToken,
}

impl Shared {
    /// Whether only later clones would use the pack.
    fn is_kept(self: &Arc<Self>) -> bool {
        let is_free =
            |pack: &Result<GeneratedPack, _>| !pack.as_ref().is_ok_and(|pack| pack.is_shared());
        Arc::strong_count(self) == 1 && self.pack.get().is_some_and(is_free)
    }
}

impl Clones {
    /// Join the clients that clone the same objects.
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
                opened: Instant::now(),
                first: CancellationToken::new(),
                built: CancellationToken::new(),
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

    /// Give up the oldest pack that only later clones would use, if there is one.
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
fn take_oldest(entries: &mut HashMap<Key, Arc<Shared>>) -> Option<Arc<Shared>> {
    let kept = entries.iter().filter(|(_, shared)| shared.is_kept());
    let (key, _) = kept.min_by_key(|(_, shared)| shared.opened)?;
    let key = key.clone();
    entries.remove(&key)
}

/// One client among those that clone the same objects.
pub(super) struct Joined {
    clones: Arc<Clones>,
    shared: Arc<Shared>,
    /// Whether this client came first, and so builds the pack unless it leaves.
    pub(super) is_first: bool,
}

impl Joined {
    /// Wait for the pack of another client, but no longer than `time`.
    ///
    /// Returns whether [`Self::pack`] now answers at once.
    pub(super) async fn is_built_within(&self, time: Duration) -> bool {
        let built = self.shared.built.cancelled();
        !self.is_first && tokio::time::timeout(time, built).await.is_ok()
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
                // Only this client fails. The next one that waits starts over.
                Err(error) if cancel.is_cancelled() || matches!(error, GitError::Busy) => {
                    Err(error)
                }
                Err(error) => Ok(Err(Arc::new(error))),
            }
        });
        let built = built.await?;
        self.shared.built.cancel();
        built.clone().map_err(|error| {
            // Clients that come later try again.
            self.clones.forget(&Arc::downgrade(&self.shared));
            GitError::Shared(error)
        })
    }

    /// Return the disk space of the pack in a while, even if nobody clones again.
    fn expire(&self) {
        let clones = Arc::downgrade(&self.clones);
        let shared = Arc::downgrade(&self.shared);
        tokio::spawn(async move {
            tokio::time::sleep(KEPT).await;
            if let Some(clones) = clones.upgrade() {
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
