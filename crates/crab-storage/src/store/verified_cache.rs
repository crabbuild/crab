//! Verified range retention and process-local reuse of identity-bound bodies.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    ops::Range,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use object_store::path::Path;

use super::{ETag, Store};
use crate::StorageError;

/// Largest unit one entry retains, including small versioned objects.
const MAX_UNIT_BYTES: u64 = 64 * 1024;

// Two key copies, the value, recency ticks and map slots. Provider
// token strings are charged separately from their inline headers.
const ENTRY_OVERHEAD_BYTES: usize = 2 * size_of::<Key>() + size_of::<Body>() + 64;

/// Bounded in-memory retention for read units that passed verification.
///
/// Attach one cache to a long-lived service store with
/// [`super::Store::with_verified_read_cache`]; clones share it. Entries are bound
/// to the store's transport identity and path. Every hit is
/// verified again before use. Retention is disposable: reads never fail
/// because an entry is missing or the cache is unavailable.
#[derive(Clone)]
pub struct VerifiedReadCache {
    entries: Arc<Mutex<Entries>>,
    capsules: Option<Path>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    transport: (u64, [u8; 32]),
    path: Path,
    unit: Unit,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Unit {
    Range(Range<u64>),
    Listed([u8; 32]),
    Capsule,
}

#[derive(Clone)]
struct Body {
    bytes: Bytes,
    receipt: Option<ETag>,
}

struct Entries {
    capacity: usize,
    bytes: usize,
    tick: u64,
    values: HashMap<Key, (u64, Body)>,
    recency: BTreeMap<u64, Key>,
}

impl VerifiedReadCache {
    /// Retain at most `capacity` bytes, evicting the least recently used entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Arc::new(Mutex::new(Entries {
                capacity,
                bytes: 0,
                tick: 0,
                values: HashMap::new(),
                recency: BTreeMap::new(),
            })),
            capsules: None,
        }
    }

    /// Allow direct fetches to reuse verified ranges in the attached local capsule cache.
    #[must_use]
    pub fn with_local_capsules(mut self, repository: &str) -> Self {
        self.capsules = Some(Path::from(format!("{repository}/v2/capsules")));
        self
    }

    fn get(&self, key: &Key) -> Option<Body> {
        let mut entries = self.entries.lock().ok()?;
        let entries = &mut *entries;
        let (tick, body) = entries.values.get_mut(key)?;
        entries.tick += 1;
        entries.recency.remove(tick);
        *tick = entries.tick;
        entries.recency.insert(*tick, key.clone());
        Some(body.clone())
    }

    fn insert(&self, key: Key, bytes: &Bytes, receipt: Option<ETag>) {
        let cost = weight(&key, bytes.len(), receipt.as_ref());
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if cost > entries.capacity {
            return;
        }
        entries.remove(&key);
        while entries.bytes > entries.capacity - cost {
            let Some((_, oldest)) = entries.recency.pop_first() else {
                break;
            };
            if let Some((_, evicted)) = entries.values.remove(&oldest) {
                entries.bytes -= weight(&oldest, evicted.bytes.len(), evicted.receipt.as_ref());
            }
        }
        entries.tick += 1;
        let tick = entries.tick;
        entries.bytes += cost;
        entries.recency.insert(tick, key.clone());
        // Copy so a retained slice cannot pin a larger response allocation.
        entries.values.insert(
            key,
            (
                tick,
                Body {
                    bytes: Bytes::copy_from_slice(bytes),
                    receipt,
                },
            ),
        );
    }

    fn remove(&self, key: &Key) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(key);
        }
    }
}

// A shared leaf can be reached concurrently through several ref histories.
// Reserve once per key, including failed attempts, to bound sparse read-ahead.
pub(super) struct CapsuleReads {
    fetch: bool,
    remaining: usize,
    bodies: HashMap<Key, (u64, CapsuleCell)>,
}

type CapsuleCell = Arc<tokio::sync::OnceCell<Bytes>>;

fn reserve(cache: &Mutex<CapsuleReads>, key: Key, size: u64) -> crate::Result<Option<CapsuleCell>> {
    let Ok(mut cache) = cache.lock() else {
        return Ok(None);
    };
    if let Some((expected, cell)) = cache.bodies.get(&key) {
        if *expected != size {
            return Err(StorageError::CorruptObject {
                path: key.path.to_string(),
                reason: "conflicting lengths for the same immutable capsule".into(),
            });
        }
        return Ok(Some(Arc::clone(cell)));
    }
    let Some(remaining) = cache
        .remaining
        .checked_sub(weight(&key, size as usize, None))
    else {
        return Ok(None);
    };
    cache.remaining = remaining;
    let cell = CapsuleCell::default();
    cache.bodies.insert(key, (size, Arc::clone(&cell)));
    Ok(Some(cell))
}

impl crate::StoreLayout<Store> {
    /// Seed only the fetch-local cache. Derive the key from the bytes, never from a
    /// bundle's claim. Normal lookup still checks authority and the selected pointer.
    pub fn retain_bundled_capsule(&self, bytes: &[u8]) -> crate::Result<()> {
        let store = self.store();
        let Some(cache) = &store.capsule_reads else {
            return Ok(());
        };
        if !store.accepts_capsule_bundles() || bytes.len() > 1024 * 1024 {
            return Ok(());
        }
        let path = self.capsule_path(blake3::hash(bytes).to_hex().as_str());
        if let Some(key) = store.capsule_key(&path)
            && let Some(cell) = reserve(cache, key, bytes.len() as u64)?
            && cell.get().is_none()
        {
            let _ = cell.set(Bytes::copy_from_slice(bytes));
        }
        Ok(())
    }

    /// Coalesce history, admission, index and payload reads for small immutable runs.
    /// The caller still validates each requested section against its descriptor.
    pub fn retain_capsule<'a>(
        &'a self,
        hash: &'a str,
        size: u64,
    ) -> BoxFuture<'a, crate::Result<()>> {
        // This path is nested inside buffered ref walks on the push stack.
        Box::pin(async move {
            let store = self.store();
            let Some(cache) = &store.capsule_reads else {
                return Ok(());
            };
            // Bundled fetches can coalesce medium runs too. The same total
            // reservation bounds all originals and expanded copies together.
            if size > 1024 * 1024 && (size > 5 * 1024 * 1024 || !store.accepts_capsule_bundles()) {
                return Ok(());
            }
            let path = self.capsule_path(hash);
            let Some(key) = store.capsule_key(&path) else {
                return Ok(());
            };
            store.check_cached_read(&path).await?;
            let Some(cell) = reserve(cache, key, size)? else {
                return Ok(());
            };
            // A cancelled or failed initializer leaves the cell empty. Never
            // publish a slice of a rejected body to another reader.
            cell.get_or_try_init(|| async {
                let (bytes, _) = store.get_with_etag_bounded(&path, size).await?;
                if bytes.len() as u64 != size || blake3::hash(&bytes).to_hex().as_str() != hash {
                    return Err(StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: "capsule body does not match its immutable pointer".into(),
                    });
                }
                Ok(Bytes::copy_from_slice(&bytes))
            })
            .await?;
            Ok(())
        })
    }
}

impl Store {
    /// Retain small hash-verified runs for one fetch or maintenance operation.
    #[must_use]
    pub fn with_capsule_read_ahead(self) -> Self {
        self.read_ahead(false)
    }

    /// Fetch may use byte-identical copies. Maintenance must verify primary objects.
    #[must_use]
    pub fn with_fetch_read_ahead(self) -> Self {
        self.read_ahead(true)
    }

    fn read_ahead(mut self, fetch: bool) -> Self {
        self.capsule_reads = Some(Arc::new(Mutex::new(CapsuleReads {
            fetch,
            remaining: 64 * 1024 * 1024,
            bodies: HashMap::new(),
        })));
        self
    }

    /// Whether this operation can consume optional immutable copies.
    pub fn accepts_capsule_bundles(&self) -> bool {
        self.capsule_reads
            .as_ref()
            .is_some_and(|cache| cache.lock().is_ok_and(|c| c.fetch))
    }

    fn capsule_key(&self, path: &Path) -> Option<Key> {
        if self.cdn.is_some() {
            return None;
        }
        self.transport_key(path, Unit::Capsule)
    }

    // The conditional create proved these exact bytes at the origin. Bind
    // them to a content address too, so no mutable key can seed range reads.
    pub(super) fn retain_uploaded_capsule(&self, path: &Path, bytes: &Bytes) {
        if let Some(cache) = &self.verified_reads
            && bytes.len() as u64 <= MAX_UNIT_BYTES
            && let Some(key) = self.capsule_key(path)
            && path.filename() == Some(blake3::hash(bytes).to_hex().as_str())
        {
            cache.insert(key, bytes, None);
        }
    }

    /// Return a hash-verified body retained by this operation after checking current authority.
    /// Consumers must still validate their own source size and section descriptors.
    pub async fn retained_capsule(&self, path: &Path) -> crate::Result<Option<Bytes>> {
        let Some(cache) = &self.capsule_reads else {
            return Ok(None);
        };
        let Some(key) = self.capsule_key(path) else {
            return Ok(None);
        };
        let bytes = cache
            .lock()
            .ok()
            .and_then(|cache| cache.bodies.get(&key)?.1.get().cloned());
        if bytes.is_some() {
            self.check_cached_read(path).await?;
        }
        Ok(bytes)
    }

    /// The part of a retained capsule that `range` names, if that has all of it.
    pub(super) async fn retained_range(
        &self,
        path: &Path,
        range: &Range<u64>,
    ) -> crate::Result<Option<Bytes>> {
        let body = self.retained_capsule(path).await?;
        Ok(body
            .filter(|body| range.start < range.end && range.end <= body.len() as u64)
            .map(|body| body.slice(range.start as usize..range.end as usize)))
    }

    /// Retain small verified ranges and identity-bound bodies from this store and its clones.
    ///
    /// Only reads with a bound transport target are retained. CDN routes keep
    /// their own edge and local-cache contract, and [`Self::without_cdn_route`]
    /// drops retention for strict origin proofs.
    #[must_use]
    pub fn with_verified_read_cache(mut self, cache: VerifiedReadCache) -> Self {
        self.verified_reads = Some(cache);
        self
    }

    /// Read a complete object, reusing a verified GET only under a fresh identity proof.
    ///
    /// Bind the scope to the current authority. `matches` must compare size and
    /// every listed token, requiring a strong ETag or non-null version from
    /// a fresh listing. `verify` must check the bytes and their path binding
    /// without side effects. A racing GET returns its own
    /// receipt for the caller's snapshot retry. Never use a hit as a write fence.
    pub async fn read_retained_body<T, E>(
        &self,
        path: &Path,
        scope: [u8; 32],
        matches: impl Fn(u64, &ETag) -> bool,
        verify: impl Fn(&[u8]) -> std::result::Result<T, E>,
    ) -> std::result::Result<(T, ETag), E>
    where
        E: From<StorageError>,
    {
        let retention = self
            .cache_key(path, Unit::Listed(scope))
            .filter(|_| self.cdn.is_none());
        if let Some((cache, key)) = &retention {
            self.check_cached_read(path).await?;
            if let Some(Body {
                bytes,
                receipt: Some(receipt),
            }) = cache.get(key)
                && matches(bytes.len() as u64, &receipt)
            {
                if let Ok(value) = verify(&bytes) {
                    return Ok((value, receipt));
                }
                cache.remove(key);
            }
        }
        let (bytes, receipt) = self.get_with_etag(path).await?;
        let value = verify(&bytes)?;
        if let Some((cache, key)) = retention
            && bytes.len() as u64 <= MAX_UNIT_BYTES
            && matches(bytes.len() as u64, &receipt)
        {
            cache.insert(key, &bytes, Some(receipt.clone()));
        }
        Ok((value, receipt))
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
            let bytes = self.range_get_immutable(path, range.clone()).await?;
            self.verify_and_retain(path, range, bytes, &verify).await
        })
    }

    /// Verify an exact immutable range from a retained range or verified capsule.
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
        let Some((cache, key)) = self.verified_read_key(path, range.clone()) else {
            return Ok(None);
        };
        self.check_cached_read(path).await?;
        if let Some(Body { bytes, .. }) = cache.get(&key) {
            if let Ok(value) = verify(bytes).await {
                return Ok(Some(value));
            }
            cache.remove(&key);
        } else if let Some(capsule) = self.capsule_key(path)
            && let Some(body) = cache.get(&capsule)
            && range.end <= body.bytes.len() as u64
        {
            let section = body.bytes.slice(range.start as usize..range.end as usize);
            if let Ok(value) = verify(section).await {
                return Ok(Some(value));
            }
            cache.remove(&capsule);
        } else if let Some((local, digest, length)) = self.local_capsule(cache, &key)
            && let Some(bytes) = local.read(&digest, length).await
            && bytes.len() as u64 == length
        {
            // Loading a local batch can outlive the grant checked above.
            self.check_cached_read(path).await?;
            if let Ok(value) = verify(bytes.clone()).await {
                cache.insert(key, &bytes, None);
                return Ok(Some(value));
            }
        }
        // A failed proof always falls through to the authoritative origin.
        Ok(None)
    }

    /// Verify origin bytes for one exact immutable range and retain them.
    ///
    /// `bytes` must be exactly `range` of `path` as this store's origin
    /// returned it, never an edge response. Rejected bytes are not retained, and
    /// a local copy of them is dropped.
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
        let length = range.end.checked_sub(range.start);
        let retained = self
            .verified_read_key(path, range.clone())
            .filter(|_| length == Some(bytes.len() as u64))
            .map(|entry| (entry, bytes.clone()));
        let value = match verify(bytes).await {
            Ok(value) => value,
            Err(error) => {
                self.drop_local_blocks(path, &range);
                return Err(error);
            }
        };
        if let Some(((cache, key), bytes)) = retained {
            if let Some((local, digest, _)) = self.local_capsule(cache, &key) {
                local.retain(&digest, &bytes).await;
            }
            cache.insert(key, &bytes, None);
        }
        Ok(value)
    }

    // Only immutable capsule ranges cross sessions. CDN readers have their
    // own viewer check and namespace. Never persist a listed body's receipt.
    fn local_capsule(
        &self,
        cache: &VerifiedReadCache,
        key: &Key,
    ) -> Option<(&dyn crate::cdn::CapsuleControlCache, blake3::Hash, u64)> {
        let local = self.capsule_control_cache.as_deref()?;
        let Unit::Range(range) = &key.unit else {
            return None;
        };
        if self.cdn.is_some() || !key.path.prefix_matches(cache.capsules.as_ref()?) {
            return None;
        }
        let mut digest = blake3::Hasher::new_derive_key("Crab direct capsule range v1");
        digest.update(&key.transport.1);
        if let Some(namespace) = self.authorized_cache_namespace() {
            digest.update(b"view");
            digest.update(namespace);
        } else {
            digest.update(b"direct");
        }
        digest.update(&range.start.to_be_bytes());
        digest.update(&range.end.to_be_bytes());
        digest.update(key.path.as_ref().as_bytes());
        Some((local, digest.finalize(), range.end - range.start))
    }

    fn verified_read_key(
        &self,
        path: &Path,
        unit: Range<u64>,
    ) -> Option<(&VerifiedReadCache, Key)> {
        let length = unit.end.checked_sub(unit.start)?;
        if !(1..=MAX_UNIT_BYTES).contains(&length) {
            return None;
        }
        self.cache_key(path, Unit::Range(unit))
    }

    fn cache_key(&self, path: &Path, unit: Unit) -> Option<(&VerifiedReadCache, Key)> {
        let cache = self.verified_reads.as_ref()?;
        Some((cache, self.transport_key(path, unit)?))
    }

    fn transport_key(&self, path: &Path, unit: Unit) -> Option<Key> {
        // Routed and staged prefixes carry no transport proof.
        let target = self.read_prefix_target_identity(path)?;
        Some(Key {
            transport: (self.immutable_cache_identity, *target),
            path: path.clone(),
            unit,
        })
    }
}

impl Entries {
    fn remove(&mut self, key: &Key) {
        if let Some((tick, body)) = self.values.remove(key) {
            self.recency.remove(&tick);
            self.bytes -= weight(key, body.bytes.len(), body.receipt.as_ref());
        }
    }
}

fn weight(key: &Key, bytes: usize, receipt: Option<&ETag>) -> usize {
    let tokens = receipt.map_or(0, |token| {
        token
            .e_tag
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(token.version.as_ref().map_or(0, String::len))
    });
    bytes
        .saturating_add(tokens)
        .saturating_add(key.path.as_ref().len())
        .saturating_add(ENTRY_OVERHEAD_BYTES)
}

#[cfg(test)]
#[path = "verified_cache_tests.rs"]
mod tests;
