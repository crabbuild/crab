use std::sync::Arc;

use bytes::Bytes;
use crab_cache::{LocalCache, default_cache_root};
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
    origin.with_capsule_control_cache(Arc::new(LocalControls(cache)))
}

#[cfg(test)]
#[path = "capsule_control_tests.rs"]
mod tests;
