//! Process-local retention for small verified immutable reads.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    ops::Range,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use object_store::path::Path;

use super::Store;
use crate::StorageError;

/// Largest unit one entry retains: capsule controls and metadata pages.
const MAX_UNIT_BYTES: u64 = 64 * 1024;

// Accounts for the key, map slots and recency index of one entry.
const ENTRY_OVERHEAD_BYTES: usize = 256;

/// Bounded in-memory retention for immutable units that passed verification.
///
/// Attach one cache to a long-lived service store with
/// [`super::Store::with_verified_read_cache`]; clones share it. Entries are bound
/// to the store's transport identity and exact byte range, and every hit is
/// verified again before use. Retention is disposable: reads never fail
/// because an entry is missing or the cache is unavailable.
#[derive(Clone)]
pub struct VerifiedReadCache(Arc<Mutex<Entries>>);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) transport: (u64, [u8; 32]),
    pub(super) path: Path,
    pub(super) range: Range<u64>,
}

struct Entries {
    capacity: usize,
    bytes: usize,
    tick: u64,
    values: HashMap<Key, (u64, Bytes)>,
    recency: BTreeMap<u64, Key>,
}

impl VerifiedReadCache {
    /// Retain at most `capacity` bytes, evicting the least recently used entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self(Arc::new(Mutex::new(Entries {
            capacity,
            bytes: 0,
            tick: 0,
            values: HashMap::new(),
            recency: BTreeMap::new(),
        })))
    }

    pub(super) fn get(&self, key: &Key) -> Option<Bytes> {
        let mut entries = self.0.lock().ok()?;
        let entries = &mut *entries;
        let (tick, bytes) = entries.values.get_mut(key)?;
        entries.tick += 1;
        entries.recency.remove(tick);
        *tick = entries.tick;
        entries.recency.insert(*tick, key.clone());
        Some(bytes.clone())
    }

    pub(super) fn insert(&self, key: Key, bytes: &Bytes) {
        let cost = weight(&key, bytes.len());
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        if cost > entries.capacity {
            return;
        }
        entries.remove(&key);
        while entries.bytes + cost > entries.capacity {
            let Some((_, oldest)) = entries.recency.pop_first() else {
                break;
            };
            if let Some((_, evicted)) = entries.values.remove(&oldest) {
                entries.bytes -= weight(&oldest, evicted.len());
            }
        }
        entries.tick += 1;
        let tick = entries.tick;
        entries.bytes += cost;
        entries.recency.insert(tick, key.clone());
        // Copy so a retained slice cannot pin a larger response allocation.
        entries
            .values
            .insert(key, (tick, Bytes::copy_from_slice(bytes)));
    }

    pub(super) fn remove(&self, key: &Key) {
        if let Ok(mut entries) = self.0.lock() {
            entries.remove(key);
        }
    }
}

impl Store {
    /// Retain small verified immutable reads from this store and its clones.
    ///
    /// Only reads with a bound transport target are retained. CDN routes keep
    /// their own edge and local-cache contract, and [`Self::without_cdn_route`]
    /// drops retention for strict origin proofs.
    #[must_use]
    pub fn with_verified_read_cache(mut self, cache: VerifiedReadCache) -> Self {
        self.verified_reads = Some(cache);
        self
    }

    /// Read and verify one immutable range from the origin, never a CDN edge.
    ///
    /// The range must come from an authenticated descriptor and the verifier must
    /// only perform format and integrity checks. Stores with a
    /// [`VerifiedReadCache`] reuse bytes retained after an earlier verification.
    pub fn read_retained<'a, T, E, F, Fut>(
        &'a self,
        path: &'a Path,
        range: Range<u64>,
        verify: F,
    ) -> BoxFuture<'a, std::result::Result<T, E>>
    where
        T: Send + 'a,
        E: From<StorageError> + Send + 'a,
        F: Fn(Bytes) -> Fut + Send + Sync + 'a,
        Fut: Future<Output = std::result::Result<T, E>> + Send + 'a,
    {
        // Boxed like `read_verified`, so retention does not deepen every
        // metadata caller's future past the compiler's layout limit.
        Box::pin(async move {
            if let Some(value) = self.reuse_verified(path, range.clone(), &verify).await? {
                return Ok(value);
            }
            let bytes = self.range_get(path, range.clone()).await?;
            self.verify_and_retain(path, range, bytes, &verify).await
        })
    }

    /// Verify bytes retained for one exact immutable range.
    ///
    /// Returns `None` when nothing is retained or the retained bytes no longer
    /// verify; the caller then reads the origin and calls
    /// [`Self::verify_and_retain`]. The verifier runs again on every hit.
    pub async fn reuse_verified<T, E, F, Fut>(
        &self,
        path: &Path,
        range: Range<u64>,
        verify: &F,
    ) -> std::result::Result<Option<T>, E>
    where
        E: From<StorageError>,
        F: Fn(Bytes) -> Fut,
        Fut: Future<Output = std::result::Result<T, E>>,
    {
        let Some((cache, key)) = self.verified_read_key(path, range) else {
            return Ok(None);
        };
        self.check_cached_read(path).await?;
        let Some(bytes) = cache.get(&key) else {
            return Ok(None);
        };
        if let Ok(value) = verify(bytes).await {
            return Ok(Some(value));
        }
        // Retained bytes passed an earlier verifier; a different verdict now
        // must not mask the origin's answer.
        cache.remove(&key);
        Ok(None)
    }

    /// Verify origin bytes for one exact immutable range and retain them.
    ///
    /// `bytes` must be exactly `range` of `path` as this store's origin
    /// returned it, never an edge response. Rejected bytes are not retained.
    pub async fn verify_and_retain<T, E, F, Fut>(
        &self,
        path: &Path,
        range: Range<u64>,
        bytes: Bytes,
        verify: &F,
    ) -> std::result::Result<T, E>
    where
        F: Fn(Bytes) -> Fut,
        Fut: Future<Output = std::result::Result<T, E>>,
    {
        let retained = self
            .verified_read_key(path, range)
            .filter(|(_, key)| key.range.end - key.range.start == bytes.len() as u64)
            .map(|entry| (entry, bytes.clone()));
        let value = verify(bytes).await?;
        if let Some(((cache, key), bytes)) = retained {
            cache.insert(key, &bytes);
        }
        Ok(value)
    }

    fn verified_read_key(
        &self,
        path: &Path,
        unit: Range<u64>,
    ) -> Option<(&VerifiedReadCache, Key)> {
        let cache = self.verified_reads.as_ref()?;
        // Routed and staged prefixes carry no transport proof; their reads
        // must not reuse bytes captured through another physical store.
        let target = self.read_prefix_target_identity(path)?;
        let length = unit.end.checked_sub(unit.start)?;
        (length != 0 && length <= MAX_UNIT_BYTES).then(|| {
            (
                cache,
                Key {
                    transport: (self.immutable_cache_identity, *target),
                    path: path.clone(),
                    range: unit,
                },
            )
        })
    }
}

impl Entries {
    fn remove(&mut self, key: &Key) {
        if let Some((tick, bytes)) = self.values.remove(key) {
            self.recency.remove(&tick);
            self.bytes -= weight(key, bytes.len());
        }
    }
}

fn weight(key: &Key, bytes: usize) -> usize {
    bytes
        .saturating_add(key.path.as_ref().len())
        .saturating_add(ENTRY_OVERHEAD_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn counted(retain: bool, bound: bool) -> (Store, Path, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reads);
        let mut store = Store::new(Arc::new(InMemory::new()));
        if bound {
            store = store.with_target_identity([3; 32]);
        }
        if retain {
            store = store.with_verified_read_cache(VerifiedReadCache::new(1 << 20));
        }
        let path = Path::from("repo/v2/capsules/aa/object");
        store
            .put(&path, Bytes::from_static(b"0123456789"))
            .await
            .unwrap();
        let store = store.with_read_request_observer(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        (store, path, reads)
    }

    async fn accept(bytes: Bytes) -> std::result::Result<Bytes, StorageError> {
        Ok(bytes)
    }

    #[tokio::test]
    async fn verified_ranges_reach_the_origin_once() {
        let (store, path, reads) = counted(true, true).await;
        for _ in 0..2 {
            store
                .read_verified(&path, 10, Some(2..6), accept)
                .await
                .unwrap();
            store.read_retained(&path, 2..6, accept).await.unwrap();
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn retained_bytes_failing_verification_fall_back_to_the_origin() {
        let (store, path, reads) = counted(true, true).await;
        // Simulate retained bytes that no longer match the origin.
        store
            .verify_and_retain(&path, 2..6, Bytes::from_static(b"XXXX"), &accept)
            .await
            .unwrap();
        let expect = |bytes: Bytes| async move {
            if bytes == "2345" {
                Ok(bytes)
            } else {
                Err(StorageError::Internal("unexpected bytes".to_owned()))
            }
        };
        for _ in 0..2 {
            store.read_retained(&path, 2..6, expect).await.unwrap();
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn reads_reach_the_origin_without_retention() {
        let cases = [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ];
        let mut origin_reads = Vec::new();
        for (retain, bound, strict) in cases {
            let (store, path, reads) = counted(retain, bound).await;
            let store = if strict {
                store.without_cdn_route()
            } else {
                store
            };
            for _ in 0..2 {
                store.read_retained(&path, 2..6, accept).await.unwrap();
            }
            origin_reads.push(reads.load(Ordering::Relaxed));
        }
        assert_eq!(origin_reads, [2, 2, 2]);
    }

    #[tokio::test]
    async fn rejected_or_partial_bytes_are_not_retained() {
        let (store, path, _) = counted(true, true).await;
        let reject =
            |_: Bytes| async { Err::<Bytes, _>(StorageError::Internal("rejected".to_owned())) };
        let full = Bytes::from_static(b"2345");
        let partial = Bytes::from_static(b"23");
        assert!(
            store
                .verify_and_retain(&path, 2..6, full, &reject)
                .await
                .is_err()
        );
        store
            .verify_and_retain(&path, 2..6, partial, &accept)
            .await
            .unwrap();
        let retained = store.reuse_verified(&path, 2..6, &accept).await.unwrap();
        assert_eq!(retained, None);
    }

    fn key(path: &str, range: Range<u64>) -> Key {
        Key {
            transport: (1, [7; 32]),
            path: Path::from(path),
            range,
        }
    }

    #[test]
    fn eviction_keeps_recently_used_entries_within_capacity() {
        let body = Bytes::from(vec![1; 1024]);
        let cache = VerifiedReadCache::new(3 * weight(&key("a", 0..1024), body.len()));
        cache.insert(key("a", 0..1024), &body);
        cache.insert(key("b", 0..1024), &body);
        cache.insert(key("c", 0..1024), &body);
        assert!(cache.get(&key("a", 0..1024)).is_some());
        cache.insert(key("d", 0..1024), &body);

        let retained = ["a", "b", "c", "d"].map(|path| cache.get(&key(path, 0..1024)).is_some());
        assert_eq!(retained, [true, false, true, true]);
    }

    #[test]
    fn entries_bind_the_exact_range_and_transport() {
        let cache = VerifiedReadCache::new(1 << 20);
        cache.insert(key("a", 0..4), &Bytes::from_static(b"body"));
        let other_transport = Key {
            transport: (2, [7; 32]),
            ..key("a", 0..4)
        };
        let lookups =
            [key("a", 0..4), key("a", 0..3), other_transport].map(|key| cache.get(&key).is_some());
        assert_eq!(lookups, [true, false, false]);
    }

    #[test]
    fn oversized_units_are_not_retained() {
        let cache = VerifiedReadCache::new(64);
        cache.insert(key("a", 0..128), &Bytes::from(vec![0; 128]));
        assert!(cache.get(&key("a", 0..128)).is_none());
    }
}
