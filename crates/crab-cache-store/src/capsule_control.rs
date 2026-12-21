use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use crab_cache::{LocalCache, default_cache_root, local_cache::CAPSULE_HISTORY_BYTES};
use crab_storage::{Store, cdn::CapsuleControlCache};

struct LocalControls(Arc<LocalCache>);

#[async_trait::async_trait]
impl CapsuleControlCache for LocalControls {
    async fn read(&self, key: &blake3::Hash, bytes: u64) -> Option<Bytes> {
        match self.0.read_capsule_control(key, bytes).await {
            Ok(result) => result,
            Err(error) => {
                tracing::debug!(%error, "capsule control cache read failed");
                None
            }
        }
    }

    async fn retain(&self, key: &blake3::Hash, bytes: &Bytes) {
        if let Err(error) = self.0.put_capsule_control(key, bytes).await {
            tracing::debug!(%error, "capsule control cache retention failed");
        }
    }
}

/// Attach local capsule retention to a selected native reader without wrapping its transport.
#[must_use]
pub fn cache_capsule_controls(origin: Store, max_bytes: Option<u64>) -> Store {
    if origin.cdn_binding().is_none() {
        return origin;
    }
    let mut cache = LocalCache::with_limits(default_cache_root(), max_bytes, max_bytes);
    if let Some(namespace) = origin.authorized_cache_namespace() {
        cache = cache.for_authorized_reads(namespace);
    }
    attach(origin, Arc::new(cache))
}

pub(super) fn attach(origin: Store, cache: Arc<LocalCache>) -> Store {
    if origin.cdn_binding().is_some() {
        origin.with_capsule_control_cache(Arc::new(LocalControls(cache)))
    } else {
        origin
    }
}

/// A direct fetch's disposable, target-bound batch of immutable capsule ranges.
pub struct CapsuleHistory {
    cache: Arc<LocalCache>,
    key: blake3::Hash,
    entries: tokio::sync::OnceCell<Mutex<Entries>>,
}

// The length follows a 32-byte range key. Limit map overhead independently
// of the disk budget, even when a local file contains only one-byte ranges.
const HEADER: usize = 32 + 4;
const MAX_ENTRIES: usize = 1 << 16;
const MAX_RANGE: usize = 64 << 10;

#[derive(Default)]
struct Entries {
    previous: HashMap<blake3::Hash, Bytes>,
    ranges: HashMap<blake3::Hash, Bytes>,
    encoded: usize,
    dirty: bool,
}

impl Entries {
    fn insert(&mut self, key: blake3::Hash, body: Bytes) -> bool {
        let previous = self.ranges.get(&key).map_or(0, |old| old.len() + HEADER);
        let encoded = self.encoded - previous + HEADER + body.len();
        if !(1..=MAX_RANGE).contains(&body.len())
            || encoded as u64 > CAPSULE_HISTORY_BYTES
            || (previous == 0 && self.ranges.len() >= MAX_ENTRIES)
        {
            return false;
        }
        self.encoded = encoded;
        self.ranges.insert(key, body);
        true
    }

    fn decode(mut bytes: Bytes) -> Option<Self> {
        use bytes::Buf as _;
        let mut entries = Self::default();
        while !bytes.is_empty() {
            let key = blake3::Hash::from_slice(bytes.get(..32)?).ok()?;
            bytes.advance(32);
            let length = bytes.try_get_u32().ok()? as usize;
            if length > bytes.len() || !entries.insert(key, bytes.split_to(length)) {
                return None;
            }
        }
        // A repack can retire most of the file. Only ranges selected again
        // should compete with new history for the next snapshot's budget.
        Some(Self {
            previous: entries.ranges,
            ..Self::default()
        })
    }

    fn encode(self) -> Bytes {
        let mut bytes = Vec::with_capacity(self.encoded);
        for (key, body) in self.ranges {
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&body);
        }
        bytes.into()
    }
}

impl super::CachingStore {
    /// Bind one upload-pack session to the selected origin and local cache budget.
    pub fn fetch_session(&self, prefix: &str) -> (Store, Option<Arc<CapsuleHistory>>) {
        let store = self.cache_aware_storage();
        let Some(target) = store
            .target_identity()
            .filter(|_| store.cdn_binding().is_none())
        else {
            return (store, None);
        };
        let mut scope = blake3::Hasher::new_derive_key("Crab direct capsule history v1");
        scope.update(target);
        scope.update(prefix.as_bytes());
        let history = Arc::new(CapsuleHistory {
            cache: self.local_cache().clone(),
            key: scope.finalize(),
            entries: tokio::sync::OnceCell::new(),
        });
        (
            store.with_capsule_control_cache(history.clone()),
            Some(history),
        )
    }
}

impl CapsuleHistory {
    async fn entries(&self) -> &Mutex<Entries> {
        // Discovery without a fetch should never open the disk catalog.
        self.entries
            .get_or_init(|| async {
                let loaded = match self.cache.read_capsule_history(&self.key).await {
                    Ok(Some(body)) => tokio::task::spawn_blocking(move || Entries::decode(body))
                        .await
                        .ok()
                        .flatten(),
                    Ok(None) => None,
                    Err(error) => {
                        tracing::debug!(%error, "capsule history cache read failed");
                        None
                    }
                };
                Mutex::new(loaded.unwrap_or_default())
            })
            .await
    }

    /// Save once after successful admission release. Concurrent fills can only lose cache hits.
    pub async fn finish(&self) {
        let Some(entries) = self.entries.get().and_then(|entries| {
            entries
                .lock()
                .ok()
                .map(|mut entries| std::mem::take(&mut *entries))
        }) else {
            return;
        };
        if entries.dirty
            && let Ok(bytes) = tokio::task::spawn_blocking(move || entries.encode()).await
            && let Err(error) = self.cache.put_capsule_history(&self.key, &bytes).await
        {
            tracing::debug!(%error, "capsule history cache retention failed");
        }
    }
}

#[async_trait::async_trait]
impl CapsuleControlCache for CapsuleHistory {
    async fn read(&self, key: &blake3::Hash, bytes: u64) -> Option<Bytes> {
        let mut entries = self.entries().await.lock().ok()?;
        let body = entries
            .ranges
            .get(key)
            .or_else(|| entries.previous.get(key))?
            .clone();
        if body.len() as u64 != bytes {
            return None;
        }
        entries.insert(*key, body.clone());
        Some(body)
    }

    async fn retain(&self, key: &blake3::Hash, bytes: &Bytes) {
        // Never pin a coalesced transfer for the lifetime of a small range.
        let body = Bytes::copy_from_slice(bytes);
        if let Ok(mut entries) = self.entries().await.lock()
            && entries.insert(*key, body)
        {
            entries.dirty = true;
        }
    }
}

#[cfg(test)]
#[path = "capsule_control_tests.rs"]
mod tests;
