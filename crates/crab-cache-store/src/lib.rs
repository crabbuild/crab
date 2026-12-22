//! Client-side store wrapper that routes immutable reads through a local
//! disk cache and an optional feature-gated remote cache service, falling back
//! to the origin store on any cache error.
//!
//! The local cache (`LocalCache`) is always active - it provides
//! hash-verified, LRU-evicted caching of shards, xorbs, and manifests on
//! disk at `~/.cache/crab/`. The remote cache
//! service is compiled only with the `remote-client` feature and used when
//! `config.cache.service_url` is set and the service is healthy.
//!
//! All code paths (smudge, hydrate, FUSE, fetch, push) benefit from
//! caching without per-callsite changes because `CachingStore` mirrors
//! the [`Store`] interface.

#[cfg(feature = "remote-client")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use object_store::path::Path;
use object_store::{
    Attributes, CopyOptions, GetOptions, GetRange, GetResult, GetResultPayload, ListResult,
    MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions,
    PutPayload, PutResult,
};

#[cfg(feature = "remote-client")]
use crab_cache::path_class::cache_route_contract_matches_current;
use crab_cache::path_class::{PathClass, classify_path};
#[cfg(feature = "remote-client")]
use crab_cache::{CacheClient, CacheServiceCapabilities};
use crab_cache::{
    CacheError, CacheKey, CacheObjectHead, CacheObjectRange, CacheServiceAuth, CacheServiceMode,
    DedupQueryResult, LocalCache, MAX_CACHE_CHUNK_BYTES, MAX_CACHE_SHARD_BYTES, cache_key_for_path,
    default_cache_root,
};
use crab_storage::{ETag, StorageError, Store};
use crab_xet::hash::MerkleHash;
use crab_xet::xorb::format::MAX_XORB_SIZE;

mod capsule_control;
pub mod git_pack;
#[cfg(feature = "lfs")]
pub mod lfs;
mod observation;
mod shard_read;
mod xorb_read;
pub use capsule_control::{CapsuleHistory, cache_capsule_controls};
use observation::NoopCacheObserver;
pub use observation::{CacheObserver, CacheReadObservation, CacheReadOutcome, CacheSource};
pub use xorb_read::{VerifiedXorbCache, XorbReadHint, XorbReadMode};

/// Result alias for cache/storage adapter operations.
pub type Result<T> = std::result::Result<T, CacheStoreError>;

#[cfg(feature = "remote-client")]
const DEDUP_QUERY_MAX_UNIQUE_HASHES: usize = 50_000;

/// Errors raised by the read-through cache/storage adapter.
#[derive(Debug, thiserror::Error)]
pub enum CacheStoreError {
    /// Local or remote cache behavior failed.
    // Keep the domain error in the chain: transparent would skip its type,
    // losing terminal auth/integrity classification at reconstruction callers.
    #[error("{0}")]
    Cache(#[from] CacheError),
    /// Origin object-store behavior failed.
    #[error("{0}")]
    Storage(#[from] StorageError),
    /// Origin bytes were readable but failed data-plane integrity checks.
    #[error("origin object at {path} failed integrity verification: {source}")]
    OriginIntegrity {
        path: String,
        #[source]
        source: CacheError,
    },
}

/// Cache-service options needed by [`CachingStore`].
#[derive(Debug, Clone)]
pub struct CacheConfig {
    /// Product-wide disk-retention budget; `None` is unlimited.
    pub max_bytes: Option<u64>,
    /// Cache service URL.
    pub service_url: Option<String>,
    /// Service mode: cache, dedup, or both.
    pub service_mode: CacheServiceMode,
    /// Warm cache on push.
    pub push_warming: bool,
    /// Authentication mode for the cache service.
    pub service_auth: CacheServiceAuth,
    /// Path to a PEM CA bundle for connecting to cache services using private CAs.
    pub service_ca_cert: Option<PathBuf>,
    /// Path to the PEM client certificate chain for native mTLS.
    pub service_client_cert: Option<PathBuf>,
    /// Path to the PEM private key for native mTLS.
    pub service_client_key: Option<PathBuf>,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_bytes: None,
            service_url: None,
            service_mode: CacheServiceMode::CacheAndDedup,
            push_warming: true,
            service_auth: CacheServiceAuth::None,
            service_ca_cert: None,
            service_client_cert: None,
            service_client_key: None,
        }
    }
}

impl From<&CacheConfig> for CacheConfig {
    fn from(config: &CacheConfig) -> Self {
        config.clone()
    }
}

/// Store wrapper that routes immutable reads through a local disk cache
/// and an optional feature-gated remote cache service.
///
/// The local cache is always active. The remote cache client requires the
/// `remote-client` feature and configuration; [`Self::try_build_healthy`] also
/// probes startup health. Optional cache read failures fall back to origin.
///
/// Cheap to clone: `Store` is `Arc`-backed, `LocalCache` is `Arc`-wrapped,
/// and the feature-gated `CacheClient` is clone-cheap as well.
#[derive(Clone)]
pub struct CachingStore {
    origin: Store,
    /// Local disk cache - always present, always active.
    local_cache: Arc<LocalCache>,
    /// Optional remote cache service client.
    #[cfg(feature = "remote-client")]
    cache_client: Option<CacheClient>,
    #[cfg(feature = "remote-client")]
    mode: CacheServiceMode,
    push_warming: bool,
    xorb_reads: Arc<VerifiedXorbCache>,
    xorb_namespace: [u8; 32],
    observer: Arc<dyn CacheObserver>,
    #[cfg(feature = "remote-client")]
    max_push_warming_object_bytes: Option<u64>,
}

impl CachingStore {
    /// Build a `CachingStore` from an origin store and cache config.
    ///
    /// The local disk cache is always constructed. When `service_url`
    /// is `None` the remote cache client is omitted - reads still
    /// benefit from the local cache.
    pub fn new<S, C>(origin: S, cache_config: C) -> Result<Self>
    where
        S: Into<Store>,
        C: Into<CacheConfig>,
    {
        let cache_config = cache_config.into();
        Self::new_with_local_cache(
            origin,
            cache_config.clone(),
            Arc::new(LocalCache::with_limits(
                default_cache_root(),
                cache_config.max_bytes,
                cache_config.max_bytes,
            )),
        )
    }

    /// Build a `CachingStore` with an explicit local cache instance.
    ///
    /// This keeps callers that already own cache placement from relying on
    /// process-wide cache-root environment state. The supplied cache retains
    /// its own limits; `CacheConfig::max_bytes` does not reconfigure it.
    pub fn new_with_local_cache<S, C>(
        origin: S,
        cache_config: C,
        local_cache: Arc<LocalCache>,
    ) -> Result<Self>
    where
        S: Into<Store>,
        C: Into<CacheConfig>,
    {
        let origin = origin.into();
        let local_cache = if let Some(namespace) = origin.authorized_cache_namespace() {
            Arc::new(local_cache.for_authorized_reads(namespace))
        } else {
            local_cache
        };
        let cache_config = cache_config.into();
        tracing::debug!(
            service_url = ?cache_config.service_url,
            mode = ?cache_config.service_mode,
            push_warming = cache_config.push_warming,
            "building CachingStore",
        );

        #[cfg(feature = "remote-client")]
        let cache_client = match &cache_config.service_url {
            Some(url) => Some(CacheClient::new(
                url,
                &cache_config.service_auth,
                cache_config.service_ca_cert.as_deref(),
                cache_config.service_client_cert.as_deref(),
                cache_config.service_client_key.as_deref(),
            )?),
            None => None,
        };

        #[cfg(not(feature = "remote-client"))]
        if cache_config.service_url.is_some() {
            return Err(CacheError::Service {
                reason: "cache service URL configured but crab-cache-store remote-client feature is disabled"
                    .to_string(),
            }
            .into());
        }

        Ok(Self {
            origin,
            local_cache,
            #[cfg(feature = "remote-client")]
            cache_client,
            #[cfg(feature = "remote-client")]
            mode: cache_config.service_mode,
            push_warming: cache_config.push_warming,
            xorb_reads: Arc::new(VerifiedXorbCache::default()),
            xorb_namespace: [0; 32],
            observer: Arc::new(NoopCacheObserver),
            #[cfg(feature = "remote-client")]
            max_push_warming_object_bytes: None,
        })
    }

    /// Build a `CachingStore` with local disk cache always active and
    /// the remote cache service enabled only when configured and healthy.
    ///
    /// Returns `None` if client/configuration construction fails. Otherwise,
    /// an absent, unhealthy, or incompatible service leaves local caching active.
    /// Remote access requires successful health and capability checks. Callers
    /// choose their origin policy when construction returns `None`.
    pub async fn try_build_healthy<S, C>(origin: S, cache_config: C) -> Option<Self>
    where
        S: Into<Store>,
        C: Into<CacheConfig>,
    {
        let cache_config = cache_config.into();
        let cs = match Self::new(origin, &cache_config) {
            Ok(cs) => cs,
            Err(e) => {
                tracing::debug!(error = %e, "failed to build CachingStore");
                return None;
            }
        };

        #[cfg(feature = "remote-client")]
        {
            let mut cs = cs;
            let Some(client) = &cs.cache_client else {
                return Some(cs);
            };
            if !client.is_healthy().await {
                tracing::info!("cache service not healthy, using local cache only");
                cs.cache_client = None;
                return Some(cs);
            }
            let capabilities = match client.capabilities().await {
                Ok(capabilities) => capabilities,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "cache service capabilities unavailable, using local cache only"
                    );
                    cs.cache_client = None;
                    return Some(cs);
                }
            };
            if !cache_service_capabilities_route_contract_current(&capabilities) {
                tracing::warn!(
                    "cache service route contract missing or mismatched, using local cache only"
                );
                cs.cache_client = None;
                return Some(cs);
            }
            let max_object_bytes = capabilities.limits.max_object_bytes;
            cs.max_push_warming_object_bytes = Some(max_object_bytes);
            tracing::info!(
                url = %cache_config.service_url.as_deref().unwrap_or(""),
                max_object_bytes,
                "cache service healthy, enabling cache-accelerated push"
            );
            Some(cs)
        }

        #[cfg(not(feature = "remote-client"))]
        {
            Some(cs)
        }
    }

    /// Borrow the underlying origin store.
    pub fn origin(&self) -> &Store {
        &self.origin
    }

    /// Borrow the local disk cache.
    pub fn local_cache(&self) -> &Arc<LocalCache> {
        &self.local_cache
    }

    /// Share verified xorb ranges within a caller-provided immutable storage namespace.
    /// Shared callers must bind the namespace to the repository and storage authority.
    #[must_use]
    pub fn with_verified_xorb_cache(
        mut self,
        cache: Arc<VerifiedXorbCache>,
        namespace: [u8; 32],
    ) -> Self {
        self.xorb_reads = cache;
        self.xorb_namespace = namespace;
        self
    }

    /// Observe bounded cache routing without exposing object identities.
    #[must_use]
    pub fn with_cache_observer(mut self, observer: Arc<dyn CacheObserver>) -> Self {
        self.observer = observer;
        self
    }

    fn observe_cache_read(&self, source: CacheSource, outcome: CacheReadOutcome, bytes: usize) {
        self.observe_cache_read_bytes(source, outcome, u64::try_from(bytes).unwrap_or(u64::MAX));
    }

    fn observe_cache_read_bytes(&self, source: CacheSource, outcome: CacheReadOutcome, bytes: u64) {
        self.observer.read(CacheReadObservation {
            source,
            outcome,
            bytes,
        });
    }

    fn observe_local_write_failure(&self) {
        self.observer.local_write_failure();
    }

    /// Whether a cache service is configured (regardless of mode).
    pub fn has_cache_service(&self) -> bool {
        #[cfg(feature = "remote-client")]
        {
            self.cache_client.is_some()
        }
        #[cfg(not(feature = "remote-client"))]
        {
            false
        }
    }

    /// Expose this cache-aware store as an [`ObjectStore`] for read-only
    /// dependencies such as SlateDB.
    ///
    /// Unconditional immutable reads may return synthetic metadata without an
    /// origin ETag or version. Streamed origin misses preserve their actual metadata and
    /// response streams, including HEAD; [`Self::head`] always asks origin.
    /// Conditional and versioned requests bypass caches to preserve origin
    /// preconditions and metadata; mutable paths always bypass caches.
    pub fn object_store(&self) -> Arc<dyn ObjectStore> {
        Arc::new(CacheAwareObjectStore {
            store: self.clone(),
        })
    }

    /// Build a cache-aware storage facade for read-only metadata consumers.
    ///
    /// The returned facade preserves the origin store's bucket/transport identity and
    /// storage scope so scoped readers keep their no-checkpoint-write mode
    /// while immutable metadata reads still use the cache service.
    pub fn cache_aware_storage(&self) -> Store {
        let mut storage =
            Store::new(self.object_store()).with_bucket_identity(self.origin.bucket_identity());
        // Mutable reads preserve actual origin tokens. Scoped routes carry no
        // prefix-wide transport proof; do not broaden their cache authority.
        if let Some(identity) = self.origin.read_prefix_target_identity(&Path::from("")) {
            storage = storage.with_target_identity(*identity);
        }
        if let Some(scope) = self.origin.storage_scope().cloned() {
            storage = storage.with_storage_scope(scope);
        }
        capsule_control::attach(
            storage.inherit_cdn_route(&self.origin),
            Arc::clone(&self.local_cache),
        )
    }

    /// Scope origin-body admission while preserving shared cache state.
    #[must_use]
    pub fn with_read_admission(mut self, admission: Arc<dyn crab_storage::ReadAdmission>) -> Self {
        self.origin = self.origin.with_read_admission(admission);
        self
    }

    /// Whether the cache leg is active for reads.
    fn cache_reads_enabled(&self) -> bool {
        #[cfg(feature = "remote-client")]
        {
            self.cache_client.is_some() && self.mode.cache_reads_enabled()
        }
        #[cfg(not(feature = "remote-client"))]
        {
            false
        }
    }

    #[cfg(feature = "remote-client")]
    fn dedup_enabled(&self) -> bool {
        self.cache_client.is_some() && self.mode.dedup_enabled()
    }

    /// Read object bytes and their origin token when available.
    ///
    /// Mutable paths go directly to origin. Immutable reads try local disk,
    /// then the optional cache service, then origin. Eligible origin reads
    /// warm the local cache for subsequent requests.
    ///
    /// Cache hits return an [`ETag`] with no `e_tag` or `version`; that
    /// synthetic token cannot authorize CAS updates. Use [`Self::head`] when
    /// origin metadata is required, and retain conditional origin checks when
    /// publishing a write.
    pub async fn get_with_etag(&self, path: &Path) -> Result<(Bytes, ETag)> {
        if let Some(max_bytes) = immutable_read_limit(path) {
            return self.get_with_etag_bounded(path, max_bytes).await;
        }
        let is_immutable = classify_path(path.as_ref()) == PathClass::Immutable;

        if is_immutable {
            self.origin.check_cached_read(path).await?;
            // Try local disk cache first.
            if let Some(key) = cache_key_for_path(path.as_ref()) {
                match self
                    .local_cache
                    .get_or_fetch_with(&key, || async {
                        Err(CacheStoreError::Storage(StorageError::NotFound {
                            path: path.as_ref().to_string(),
                        }))
                    })
                    .await
                {
                    Ok(data) => {
                        self.observe_cache_read(
                            CacheSource::Local,
                            CacheReadOutcome::Hit,
                            data.len(),
                        );
                        let etag = ETag {
                            e_tag: None,
                            version: None,
                        };
                        return Ok((data, etag));
                    }
                    Err(_) => {
                        self.observe_cache_read(CacheSource::Local, CacheReadOutcome::Miss, 0)
                    }
                }
            }

            // Try remote cache service.
            match self.get_cache_service_object(path).await {
                Ok(Some(data)) => {
                    self.observe_cache_read(
                        CacheSource::Service,
                        CacheReadOutcome::Hit,
                        data.len(),
                    );
                    let etag = ETag {
                        e_tag: None,
                        version: None,
                    };
                    return Ok((data, etag));
                }
                Ok(None) => {
                    if self.cache_reads_enabled() {
                        self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Miss, 0);
                    }
                }
                Err(error) if crab_storage::read_rejection(&error).is_some() => {
                    return Err(error);
                }
                Err(e) => {
                    self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
                    tracing::warn!(
                        path = %path,
                        error = %e,
                        "cache service unavailable, falling back to origin",
                    );
                }
            }
        }

        // Origin fetch.
        let result = self.origin.get_with_etag(path).await?;

        // Write back immutable objects to local cache.
        if is_immutable
            && let Some(key) = cache_key_for_path(path.as_ref())
            && let Err(e) = self.local_cache.put_bytes(&key, result.0.clone()).await
        {
            self.observe_local_write_failure();
            if cache_integrity_error(&e) {
                return Err(e.into());
            }
            tracing::warn!(
                path = %path,
                error = %e,
                "failed to write origin response to local cache",
            );
        }

        Ok(result)
    }

    /// Read an object while enforcing a maximum body size before consumption.
    pub async fn get_with_etag_bounded(
        &self,
        path: &Path,
        max_bytes: u64,
    ) -> Result<(Bytes, ETag)> {
        let max_bytes = immutable_read_limit(path).map_or(max_bytes, |limit| max_bytes.min(limit));
        let key = cache_key_for_path(path.as_ref());
        if let Some(key) = key.as_ref() {
            self.origin.check_cached_read(path).await?;
            if let Some(data) = self.bounded_cached_body(path, key, max_bytes).await {
                return Ok((
                    data,
                    ETag {
                        e_tag: None,
                        version: None,
                    },
                ));
            }
        }

        let result = self.origin.get_with_etag_bounded(path, max_bytes).await?;
        if let Some(key) = key {
            self.install_bounded_body(path, &key, result.0.clone())
                .await?;
        }
        Ok(result)
    }

    async fn bounded_cached_body(
        &self,
        path: &Path,
        key: &CacheKey,
        max_bytes: u64,
    ) -> Option<Bytes> {
        match self
            .local_cache
            .get_or_fetch_bounded_with(key, max_bytes, || async {
                Err::<Bytes, CacheStoreError>(CacheStoreError::Storage(StorageError::NotFound {
                    path: path.as_ref().to_owned(),
                }))
            })
            .await
        {
            Ok(data) => {
                self.observe_cache_read(CacheSource::Local, CacheReadOutcome::Hit, data.len());
                return Some(data);
            }
            Err(_) => self.observe_cache_read(CacheSource::Local, CacheReadOutcome::Miss, 0),
        }

        // The HTTP client bounds both advertised and streamed body bytes.
        // Size rejection is a cache failure, so it must reach origin fallback.
        match self.get_cache_service_object_bounded(path, max_bytes).await {
            Ok(Some(data)) => {
                self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Hit, data.len());
                return Some(data);
            }
            Ok(None) => {
                if self.cache_reads_enabled() {
                    self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Miss, 0);
                }
            }
            Err(error) => {
                self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
                tracing::warn!(
                    family = "remote-object",
                    operation = "bounded-read",
                    path = %path,
                    recovery = "use-bounded-origin",
                    error = %error,
                    "cache service bounded read failed"
                );
            }
        }
        None
    }

    async fn install_bounded_body(&self, path: &Path, key: &CacheKey, body: Bytes) -> Result<()> {
        if let Err(error) = self.local_cache.put_bytes(key, body).await {
            self.observe_local_write_failure();
            if cache_integrity_error(&error) {
                return Err(error.into());
            }
            tracing::warn!(
                path = %path,
                error = %error,
                "failed to write bounded origin response to local cache"
            );
        }
        Ok(())
    }

    /// Read an immutable object from the cache service without origin fallback.
    ///
    /// Returns `Ok(None)` when cache-service reads are not enabled. Any cache
    /// service or integrity failure is returned to the caller so proof paths can
    /// treat the object as unverified instead of silently querying origin.
    pub async fn get_cache_service_object(&self, path: &Path) -> Result<Option<Bytes>> {
        self.origin.check_cached_read(path).await?;
        let Some(data) = self.get_cache_service_object_without_install(path).await? else {
            return Ok(None);
        };
        #[cfg(feature = "remote-client")]
        {
            self.store_cache_service_response(path, &data).await?;
            Ok(Some(data))
        }
        #[cfg(not(feature = "remote-client"))]
        {
            let _ = data;
            Ok(None)
        }
    }

    async fn get_cache_service_object_bounded(
        &self,
        path: &Path,
        max_bytes: u64,
    ) -> Result<Option<Bytes>> {
        let Some(data) = self
            .get_cache_service_object_without_install_limit(path, Some(max_bytes))
            .await?
        else {
            return Ok(None);
        };
        #[cfg(feature = "remote-client")]
        {
            self.store_cache_service_response(path, &data).await?;
            Ok(Some(data))
        }
        #[cfg(not(feature = "remote-client"))]
        {
            let _ = data;
            Ok(None)
        }
    }

    /// Read an immutable object from the cache service without updating the
    /// local cache. Used by full-object hydrate reads that intentionally avoid
    /// installing a second local copy before reconstruction consumes the body.
    async fn get_cache_service_object_without_install(&self, path: &Path) -> Result<Option<Bytes>> {
        self.get_cache_service_object_without_install_limit(path, immutable_read_limit(path))
            .await
    }

    async fn get_cache_service_object_without_install_limit(
        &self,
        path: &Path,
        max_bytes: Option<u64>,
    ) -> Result<Option<Bytes>> {
        if classify_path(path.as_ref()) == PathClass::Mutable {
            return Ok(None);
        }
        if !self.cache_reads_enabled() {
            return Ok(None);
        }

        #[cfg(feature = "remote-client")]
        {
            let Some(client) = &self.cache_client else {
                return Ok(None);
            };
            let data = match max_bytes {
                Some(max_bytes) => client.get_bounded(path.as_ref(), max_bytes).await?,
                None => client.get(path.as_ref()).await?,
            };
            Ok(Some(data))
        }
        #[cfg(not(feature = "remote-client"))]
        {
            let _ = max_bytes;
            Ok(None)
        }
    }

    #[cfg(feature = "remote-client")]
    async fn get_cache_service_stream(&self, path: &Path) -> Result<Option<GetResult>> {
        if classify_path(path.as_ref()) == PathClass::Mutable || !self.cache_reads_enabled() {
            return Ok(None);
        }

        let Some(client) = &self.cache_client else {
            return Ok(None);
        };
        let Some(response) = client.get_stream(path.as_ref()).await? else {
            return Ok(None);
        };
        let Some(size) = response.content_length() else {
            return Err(CacheError::Service {
                reason: format!("cache service omitted Content-Length for {path}"),
            }
            .into());
        };

        use futures_util::StreamExt as _;

        // Consumers can observe bytes immediately after get_opts returns.
        // Finish the cache body first so a later HTTP failure cannot leak a
        // partial prefix or prevent whole-object origin fallback.
        let Some(stream) = response.complete(&self.local_cache).await? else {
            return Ok(None);
        };
        let stream = stream
            .map(|result| {
                result.map_err(|error| object_store::Error::Generic {
                    store: "crab-cache",
                    source: Box::new(error),
                })
            })
            .boxed();
        Ok(Some(GetResult {
            payload: GetResultPayload::Stream(stream),
            meta: ObjectMeta {
                location: path.clone(),
                last_modified: SystemTime::now().into(),
                size,
                e_tag: None,
                version: None,
            },
            range: 0..size,
            attributes: Attributes::default(),
            extensions: Default::default(),
        }))
    }

    /// Read cache-service object metadata without origin fallback.
    ///
    /// Returns `Ok(None)` when cache-service reads are not enabled.
    pub async fn head_cache_service_object(&self, path: &Path) -> Result<Option<CacheObjectHead>> {
        self.origin.check_cached_read(path).await?;
        if classify_path(path.as_ref()) == PathClass::Mutable {
            return Ok(None);
        }
        if !self.cache_reads_enabled() {
            return Ok(None);
        }

        #[cfg(feature = "remote-client")]
        {
            let Some(client) = &self.cache_client else {
                return Ok(None);
            };

            Ok(client.head(path.as_ref()).await.map(Some)?)
        }
        #[cfg(not(feature = "remote-client"))]
        {
            Ok(None)
        }
    }

    /// Read a cache-service object range without origin fallback.
    ///
    /// Returns `Ok(None)` when cache-service reads are not enabled.
    pub async fn range_get_cache_service_object(
        &self,
        path: &Path,
        range: Range<u64>,
    ) -> Result<Option<CacheObjectRange>> {
        self.origin.check_cached_read(path).await?;
        #[cfg(not(feature = "remote-client"))]
        let _ = range;

        if classify_path(path.as_ref()) == PathClass::Mutable {
            return Ok(None);
        }
        if !self.cache_reads_enabled() {
            return Ok(None);
        }
        if let Some(max_bytes) = immutable_read_limit(path) {
            let requested_bytes =
                range
                    .end
                    .checked_sub(range.start)
                    .ok_or_else(|| CacheError::Service {
                        reason: format!("invalid cache range {}..{}", range.start, range.end),
                    })?;
            if requested_bytes > max_bytes {
                return Err(CacheError::CorruptObject {
                    path: path.to_string(),
                    reason: format!(
                        "cache range is {requested_bytes} bytes; bounded read supports at most {max_bytes} bytes"
                    ),
                }
                .into());
            }
        }

        #[cfg(feature = "remote-client")]
        {
            let Some(client) = &self.cache_client else {
                return Ok(None);
            };

            client
                .get_range_with_status(path.as_ref(), range)
                .await
                .map(Some)
                .map_err(Into::into)
        }
        #[cfg(not(feature = "remote-client"))]
        {
            Ok(None)
        }
    }

    #[cfg(feature = "remote-client")]
    async fn store_cache_service_response(&self, path: &Path, data: &Bytes) -> Result<()> {
        let Some(key) = cache_key_for_path(path.as_ref()) else {
            return Ok(());
        };
        match self.local_cache.put_bytes(&key, data.clone()).await {
            Ok(()) => Ok(()),
            Err(e) if cache_integrity_error(&e) => {
                self.observe_local_write_failure();
                Err(e.into())
            }
            Err(e) => {
                self.observe_local_write_failure();
                tracing::warn!(
                    path = %path,
                    error = %e,
                    "failed to write cache service response to local cache",
                );
                Ok(())
            }
        }
    }

    /// Read a byte range from an object.
    ///
    /// Immutable paths are routed through the cache when available.
    pub async fn range_get(&self, path: &Path, range: Range<u64>) -> Result<Bytes> {
        let is_immutable = classify_path(path.as_ref()) == PathClass::Immutable;

        if is_immutable {
            self.origin.check_cached_read(path).await?;
            if let Some((data, _, _)) = self
                .local_cached_range_with_size(path, &GetRange::Bounded(range.clone()))
                .await
            {
                self.observe_cache_read(CacheSource::Local, CacheReadOutcome::Hit, data.len());
                return Ok(data);
            }
            self.observe_cache_read(CacheSource::Local, CacheReadOutcome::Miss, 0);
        }

        if is_immutable {
            #[cfg(feature = "remote-client")]
            if self.cache_reads_enabled()
                && let Some(client) = &self.cache_client
            {
                match client.get_range(path.as_ref(), range.clone()).await {
                    Ok(data) => {
                        self.observe_cache_read(
                            CacheSource::Service,
                            CacheReadOutcome::Hit,
                            data.len(),
                        );
                        return Ok(data);
                    }
                    Err(e) => {
                        self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
                        tracing::warn!(
                            path = %path,
                            error = %e,
                            "cache service range read failed, falling back to origin",
                        );
                    }
                }
            }
        }

        Ok(self.origin.range_get(path, range).await?)
    }

    async fn local_cached_range_with_size(
        &self,
        path: &Path,
        requested: &GetRange,
    ) -> Option<(Bytes, Range<u64>, u64)> {
        let key = cache_key_for_path(path.as_ref())?;
        if let CacheKey::Xorb(hash) = &key {
            let (data, size) = self
                .local_cache
                .get_xorb_range_with_size_if_present(hash, |size| requested.as_range(size).ok())
                .await?;
            return Some((data, requested.as_range(size).ok()?, size));
        }

        let data = self
            .local_cache
            .get_or_fetch_bounded_with(
                &key,
                immutable_read_limit(path).unwrap_or(u64::MAX),
                || async {
                    Err(CacheStoreError::Storage(StorageError::NotFound {
                        path: path.as_ref().to_string(),
                    }))
                },
            )
            .await
            .ok()?;
        let total_size = data.len() as u64;
        let range = requested.as_range(total_size).ok()?;
        let slice = slice_cached_range(&data, &range)?;
        Some((slice, range, total_size))
    }

    /// Write an object to the origin store.
    ///
    /// Immutable objects are also written to the local disk cache.
    /// When `push_warming` is enabled the object is additionally PUT
    /// to the remote cache service. Warming failures are non-fatal.
    pub async fn put(&self, path: &Path, bytes: Bytes) -> Result<()> {
        let is_immutable = classify_path(path.as_ref()) == PathClass::Immutable;
        let cache_key = if is_immutable {
            cache_key_for_path(path.as_ref())
        } else {
            None
        };

        if let Some(key) = &cache_key {
            LocalCache::validate_bytes(key, &bytes)?;
        }

        self.origin.put(path, bytes.clone()).await?;

        // Write to local cache for immutable objects.
        if let Some(key) = &cache_key {
            match self.local_cache.put_bytes(key, bytes.clone()).await {
                Ok(()) => {}
                Err(e) if cache_integrity_error(&e) => {
                    self.observe_local_write_failure();
                    return Err(e.into());
                }
                Err(e) => {
                    self.observe_local_write_failure();
                    tracing::warn!(
                        path = %path,
                        error = %e,
                        "failed to write uploaded object to local cache",
                    );
                }
            }
        }

        // Remote push warming.
        if self.push_warming
            && is_immutable
            && let Err(e) = self
                .warm_remote_object(path, bytes, "cache push warming")
                .await
        {
            tracing::warn!(
                path = %path,
                error = %e,
                "cache push warming failed, continuing",
            );
        }

        Ok(())
    }

    /// Stream an object to a local file, using the remote cache service for
    /// immutable paths when it is enabled and falling back to origin.
    ///
    /// The byte bound protects fetch callers from a cache response that is
    /// larger than the manifest commitment. Cache failures are advisory: the
    /// authoritative origin remains the correctness path.
    pub async fn download_to_path_bounded(
        &self,
        path: &Path,
        dest: &std::path::Path,
        max_bytes: u64,
    ) -> Result<u64> {
        if classify_path(path.as_ref()) == PathClass::Immutable {
            self.origin.check_cached_read(path).await?;
            #[cfg(feature = "remote-client")]
            if self.cache_reads_enabled()
                && let Some(client) = &self.cache_client
            {
                match client
                    .download_to_path_bounded(path.as_ref(), dest, max_bytes)
                    .await
                {
                    Ok(Some(bytes)) => {
                        self.observe_cache_read_bytes(
                            CacheSource::Service,
                            CacheReadOutcome::Hit,
                            bytes,
                        );
                        return Ok(bytes);
                    }
                    Ok(None) => {
                        self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Miss, 0);
                        tracing::debug!(path = %path, "cache service stream miss, using origin")
                    }
                    Err(error) => {
                        self.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
                        tracing::warn!(
                            path = %path,
                            error = %error,
                            "cache service stream failed, falling back to origin",
                        );
                    }
                }
            }
        }

        self.origin
            .download_to_path_bounded(path, dest, max_bytes)
            .await
            .map_err(Into::into)
    }

    /// Stream an object to a local file without buffering the body.
    pub async fn download_to_path(&self, path: &Path, dest: &std::path::Path) -> Result<u64> {
        self.download_to_path_bounded(path, dest, u64::MAX).await
    }

    /// Batch dedup query against the cache service's chunk index.
    ///
    /// Requests contain at most 50,000 unique hashes. A failed request marks
    /// only its batch unknown; successful batches and duplicate input
    /// positions retain their results.
    pub async fn dedup_query(
        &self,
        repo_path: &str,
        hashes: &[[u8; 32]],
    ) -> Result<DedupQueryResult> {
        #[cfg(not(feature = "remote-client"))]
        let _ = repo_path;

        #[cfg(feature = "remote-client")]
        if self.dedup_enabled() && self.cache_client.is_some() {
            let mut unique_indexes: HashMap<[u8; 32], usize> = HashMap::with_capacity(hashes.len());
            let mut unique_hashes = Vec::with_capacity(hashes.len());
            let mut input_indexes: Vec<Vec<usize>> = Vec::with_capacity(hashes.len());
            for (input_index, hash) in hashes.iter().copied().enumerate() {
                if let Some(&unique_index) = unique_indexes.get(&hash) {
                    input_indexes[unique_index].push(input_index);
                    continue;
                }
                let unique_index = unique_hashes.len();
                unique_indexes.insert(hash, unique_index);
                unique_hashes.push(hash);
                input_indexes.push(vec![input_index]);
            }
            if let Some(result) = self.query_dedup_batches(repo_path, &unique_hashes).await {
                let known_by_index = result
                    .known
                    .into_iter()
                    .map(|hit| (hit.index, hit))
                    .collect::<HashMap<_, _>>();
                let mut known = Vec::new();
                let mut unknown = Vec::new();
                for (unique_index, occurrences) in input_indexes.into_iter().enumerate() {
                    match known_by_index.get(&unique_index) {
                        Some(hit) => {
                            known.extend(occurrences.into_iter().map(|index| {
                                crab_cache::KnownChunk {
                                    index,
                                    xorb_hash: hit.xorb_hash.clone(),
                                    chunk_index: hit.chunk_index,
                                    length: hit.length,
                                    cache_verified: hit.cache_verified,
                                }
                            }));
                        }
                        None => unknown.extend(occurrences),
                    }
                }
                known.sort_unstable_by_key(|hit| hit.index);
                unknown.sort_unstable();
                return Ok(DedupQueryResult { known, unknown });
            }
        }

        // All unknown - indices 0..N.
        Ok(DedupQueryResult {
            known: Vec::new(),
            unknown: (0..hashes.len()).collect(),
        })
    }

    /// Query the cache service when the input hashes are already unique.
    ///
    /// Push classification supplies unique hashes, so this path avoids the
    /// duplicate-expansion maps and occurrence vectors required by
    /// [`Self::dedup_query`]. Callers must not pass duplicate hashes.
    pub async fn dedup_query_unique(
        &self,
        repo_path: &str,
        hashes: &[[u8; 32]],
    ) -> Result<DedupQueryResult> {
        #[cfg(not(feature = "remote-client"))]
        let _ = repo_path;

        #[cfg(feature = "remote-client")]
        if let Some(result) = self.query_dedup_batches(repo_path, hashes).await {
            return Ok(result);
        }

        Ok(DedupQueryResult {
            known: Vec::new(),
            unknown: (0..hashes.len()).collect(),
        })
    }

    #[cfg(feature = "remote-client")]
    async fn query_dedup_batches(
        &self,
        repo_path: &str,
        hashes: &[[u8; 32]],
    ) -> Option<DedupQueryResult> {
        if !self.dedup_enabled() {
            return None;
        }
        let client = self.cache_client.as_ref()?;
        let mut known = Vec::new();
        let mut unknown = Vec::new();
        let mut batch_slots = Vec::new();
        for (batch_index, batch) in hashes.chunks(DEDUP_QUERY_MAX_UNIQUE_HASHES).enumerate() {
            let batch_start = batch_index * DEDUP_QUERY_MAX_UNIQUE_HASHES;
            batch_slots.clear();
            batch_slots.resize_with(batch.len(), || None);
            match client.dedup_query(repo_path, batch).await {
                Ok(result) => {
                    for mut known in result.known {
                        let Some(index) = batch_start.checked_add(known.index) else {
                            tracing::warn!(
                                repo_path = %repo_path,
                                batch = batch_index,
                                index = known.index,
                                count = batch.len(),
                                "cache service dedup response index overflowed"
                            );
                            continue;
                        };
                        let Some(slot) = batch_slots.get_mut(known.index) else {
                            tracing::warn!(
                                repo_path = %repo_path,
                                batch = batch_index,
                                index = known.index,
                                count = batch.len(),
                                "cache service dedup response referenced an out-of-range batch index"
                            );
                            continue;
                        };
                        known.index = index;
                        *slot = Some(known);
                    }
                    for (batch_offset, hit) in batch_slots.drain(..).enumerate() {
                        if let Some(hit) = hit {
                            known.push(hit);
                        } else {
                            unknown.push(batch_start + batch_offset);
                        }
                    }
                }
                Err(error) => {
                    // Dedup is advisory. Preserve successes from other
                    // batches and classify only this batch as unknown.
                    tracing::warn!(
                        repo_path = %repo_path,
                        batch = batch_index,
                        count = batch.len(),
                        error = %error,
                        "dedup query batch failed, treating this batch as unknown",
                    );
                    unknown.extend(batch_start..batch_start + batch.len());
                }
            }
        }
        known.sort_unstable_by_key(|hit| hit.index);
        unknown.sort_unstable();
        Some(DedupQueryResult { known, unknown })
    }

    /// Query the cache service for cache-local dedup candidates.
    ///
    /// Converts between `MerkleHash` and `[u8; 32]` so callers in the
    /// push pipeline don't need to know about the wire format. Results
    /// are candidates only; publication must independently prove the
    /// canonical origin object is durable.
    ///
    /// On any error, returns an empty set so the caller proceeds
    /// normally - dedup is an optimisation, not a correctness gate.
    pub async fn query_known_chunks(
        &self,
        repo_path: &str,
        chunk_hashes: &[MerkleHash],
    ) -> HashSet<MerkleHash> {
        let raw: Vec<[u8; 32]> = chunk_hashes.iter().map(|h| (*h).into()).collect();

        match self.dedup_query(repo_path, &raw).await {
            Ok(result) => result
                .known
                .iter()
                .filter(|k| k.cache_verified)
                .filter_map(|k| {
                    if let Some(hash) = raw.get(k.index) {
                        Some(MerkleHash::from(*hash))
                    } else {
                        tracing::warn!(
                            index = k.index,
                            candidates = raw.len(),
                            "cache service dedup response referenced an out-of-range chunk index"
                        );
                        None
                    }
                })
                .collect(),
            Err(e) => {
                tracing::warn!(
                    repo_path = %repo_path,
                    error = %e,
                    "query_known_chunks failed, treating all as unknown",
                );
                HashSet::new()
            }
        }
    }

    /// Fetch object metadata. Always goes direct to origin because
    /// metadata (size, last-modified) is mutable.
    pub async fn head(&self, path: &Path) -> Result<ObjectMeta> {
        Ok(self.origin.head(path).await?)
    }

    /// Delete an object. Always goes direct to origin.
    pub async fn delete(&self, path: &Path) -> Result<()> {
        Ok(self.origin.delete(path).await?)
    }

    /// PUT to the remote cache service only (no origin upload).
    ///
    /// Used for post-push warming where origin already has the data.
    /// Failures are non-fatal - a warning is logged and `Ok(())` is
    /// returned regardless.
    pub async fn warm_remote_only(&self, path: &Path, bytes: Bytes) -> Result<()> {
        if let Err(e) = self
            .warm_remote_object(path, bytes, "remote cache warming")
            .await
        {
            tracing::warn!(path = %path, error = %e, "remote cache warming failed");
        }
        Ok(())
    }

    /// Whether remote cache warming would attempt to send this object.
    #[must_use]
    pub fn should_warm_remote_object(&self, path: &Path, len: u64) -> bool {
        #[cfg(not(feature = "remote-client"))]
        let _ = len;

        if classify_path(path.as_ref()) == PathClass::Mutable {
            return false;
        }
        if !self.push_warming {
            return false;
        }

        #[cfg(not(feature = "remote-client"))]
        {
            false
        }
        #[cfg(feature = "remote-client")]
        {
            if self.cache_client.is_none() {
                return false;
            }
            self.max_push_warming_object_bytes
                .is_none_or(|max_bytes| len <= max_bytes)
        }
    }

    async fn warm_remote_object(
        &self,
        path: &Path,
        bytes: Bytes,
        operation: &'static str,
    ) -> Result<()> {
        #[cfg(not(feature = "remote-client"))]
        let _ = (&bytes, operation);

        if classify_path(path.as_ref()) == PathClass::Mutable {
            return Ok(());
        }
        if !self.push_warming {
            return Ok(());
        }

        #[cfg(feature = "remote-client")]
        {
            let Some(client) = &self.cache_client else {
                return Ok(());
            };
            if let Some(max_bytes) = self.max_push_warming_object_bytes
                && bytes.len() as u64 > max_bytes
            {
                tracing::debug!(
                    path = %path,
                    bytes = bytes.len(),
                    max_bytes,
                    operation,
                    "skipping oversized cache service push warming body"
                );
                return Ok(());
            }
            return client.put(path.as_ref(), bytes).await.map_err(Into::into);
        }

        #[cfg(not(feature = "remote-client"))]
        return Ok(());
    }
}

#[derive(Clone)]
struct CacheAwareObjectStore {
    store: CachingStore,
}

impl fmt::Debug for CacheAwareObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheAwareObjectStore")
            .finish_non_exhaustive()
    }
}

impl fmt::Display for CacheAwareObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CacheAwareObjectStore")
    }
}

#[async_trait]
impl ObjectStore for CacheAwareObjectStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        let warm_body = (self.store.push_warming
            && classify_path(location.as_ref()) == PathClass::Immutable)
            .then(|| Bytes::from(payload.clone()));
        let result = self
            .store
            .origin()
            .inner()
            .put_opts(location, payload, opts)
            .await?;

        if let Some(body) = warm_body
            && let Err(e) = self.store.warm_remote_only(location, body).await
        {
            tracing::warn!(
                path = %location,
                error = %e,
                "object-store cache push warming failed, continuing",
            );
        }

        Ok(result)
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.store
            .origin()
            .inner()
            .put_multipart_opts(location, opts)
            .await
    }

    async fn get_opts(
        &self,
        location: &Path,
        mut options: GetOptions,
    ) -> object_store::Result<GetResult> {
        // Cache metadata cannot evaluate origin preconditions or select a
        // version. Forward the complete request before consulting any cache.
        if !cacheable_get_options(&options)
            || classify_path(location.as_ref()) == PathClass::Mutable
        {
            return self
                .store
                .origin()
                .inner()
                .get_opts(location, options)
                .await;
        }
        self.store
            .origin()
            .check_cached_read(location)
            .await
            .map_err(|error| cache_error(location, error.into()))?;

        if options.head {
            // Preserve real origin identity on a miss so later immutable ranges
            // can pin it and bypass cache range resolution without repeated HEADs.
            let meta = match cached_object_head(&self.store, location).await? {
                Some(meta) => meta,
                None => self.store.origin().inner().head(location).await?,
            };
            return Ok(GetResult {
                meta,
                range: 0..0,
                attributes: Attributes::default(),
                extensions: Default::default(),
                payload: GetResultPayload::Stream(Box::pin(futures_util::stream::empty())),
            });
        }
        let (body, returned_range, object_size) = if let Some(range) = options.range.clone() {
            let Some(cached) = cached_object_range(&self.store, location, range).await? else {
                // Azure rejects suffix headers. Resolve once at origin and pin
                // that source; bounded ranges need no additional size probe.
                if let Some(range @ GetRange::Suffix(_)) = options.range.clone() {
                    let mut head_options = options.clone();
                    head_options.head = true;
                    head_options.range = None;
                    let mut head = self
                        .store
                        .origin()
                        .inner()
                        .get_opts(location, head_options)
                        .await?;
                    let range = range.as_range(head.meta.size).map_err(|source| {
                        object_store::Error::Generic {
                            store: "crab-cache",
                            source: Box::new(source),
                        }
                    })?;
                    if range.is_empty() {
                        head.range = range;
                        head.payload =
                            GetResultPayload::Stream(Box::pin(futures_util::stream::empty()));
                        return Ok(head);
                    }
                    options.range = Some(GetRange::Bounded(range));
                    options.if_match = head.meta.e_tag;
                    options.version = head.meta.version;
                }
                return self
                    .store
                    .origin()
                    .inner()
                    .get_opts(location, options)
                    .await;
            };
            cached
        } else {
            // Packs have no local byte-cache key. Keep origin reads streaming
            // in both feature sets instead of collecting repository-sized bodies.
            if cache_key_for_path(location.as_ref()).is_none() {
                #[cfg(feature = "remote-client")]
                match self.store.get_cache_service_stream(location).await {
                    Ok(Some(result)) => {
                        self.store.observe_cache_read(
                            CacheSource::Service,
                            CacheReadOutcome::Hit,
                            0,
                        );
                        return Ok(result);
                    }
                    Ok(None) => {
                        if self.store.cache_reads_enabled() {
                            self.store.observe_cache_read(
                                CacheSource::Service,
                                CacheReadOutcome::Miss,
                                0,
                            );
                        }
                    }
                    Err(error) => {
                        self.store.observe_cache_read(
                            CacheSource::Service,
                            CacheReadOutcome::Failure,
                            0,
                        );
                        tracing::warn!(
                            path = %location,
                            error = %error,
                            "cache service stream failed, falling back to origin",
                        );
                    }
                }

                return self
                    .store
                    .origin()
                    .inner()
                    .get_opts(location, options)
                    .await;
            }

            let (body, _) = self
                .store
                .get_with_etag(location)
                .await
                .map_err(|e| cache_error(location, e))?;
            let len = body.len() as u64;
            (body, 0..len, len)
        };

        Ok(bytes_get_result(
            location.clone(),
            body,
            returned_range,
            object_size,
        ))
    }

    fn delete_stream(
        &self,
        locations: futures_util::stream::BoxStream<'static, object_store::Result<Path>>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<Path>> {
        self.store.origin().inner().delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.store.origin().inner().list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.store
            .origin()
            .inner()
            .list_with_delimiter(prefix)
            .await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.store
            .origin()
            .inner()
            .copy_opts(from, to, options)
            .await
    }
}

fn cacheable_get_options(options: &GetOptions) -> bool {
    options.if_match.is_none()
        && options.if_none_match.is_none()
        && options.if_modified_since.is_none()
        && options.if_unmodified_since.is_none()
        && options.version.is_none()
}

async fn cached_object_range(
    store: &CachingStore,
    location: &Path,
    requested: GetRange,
) -> object_store::Result<Option<(Bytes, Range<u64>, u64)>> {
    requested
        .is_valid()
        .map_err(|error| object_store::Error::Generic {
            store: "crab-cache",
            source: Box::new(error),
        })?;
    if let Some(result) = store
        .local_cached_range_with_size(location, &requested)
        .await
    {
        store.observe_cache_read(CacheSource::Local, CacheReadOutcome::Hit, result.0.len());
        return Ok(Some(result));
    }
    store.observe_cache_read(CacheSource::Local, CacheReadOutcome::Miss, 0);
    let range = match requested {
        GetRange::Bounded(range) => range,
        other => {
            let Some(head) = cached_object_head(store, location).await? else {
                return Ok(None);
            };
            let range =
                other
                    .as_range(head.size)
                    .map_err(|source| object_store::Error::Generic {
                        store: "crab-cache",
                        source: Box::new(source),
                    })?;
            if range.is_empty() {
                // Empty suffixes are valid, but the service's bounded-range
                // endpoint requires a positive length.
                return Ok(Some((Bytes::new(), range, head.size)));
            }
            range
        }
    };
    match store.range_get_cache_service_object(location, range).await {
        Ok(Some(range)) => {
            store.observe_cache_read(
                CacheSource::Service,
                CacheReadOutcome::Hit,
                range.data.len(),
            );
            return Ok(Some((range.data, range.range, range.total_size)));
        }
        Ok(None) => {
            if store.cache_reads_enabled() {
                store.observe_cache_read(CacheSource::Service, CacheReadOutcome::Miss, 0);
            }
        }
        Err(error) if crab_storage::read_rejection(&error).is_some() => {
            return Err(cache_error(location, error));
        }
        Err(error) => {
            store.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
            tracing::warn!(path = %location, error = %error,
                    "cache service bounded range read failed, falling back to origin");
        }
    }
    Ok(None)
}

async fn cached_object_head(
    store: &CachingStore,
    location: &Path,
) -> object_store::Result<Option<ObjectMeta>> {
    match store.head_cache_service_object(location).await {
        Ok(Some(head)) => {
            store.observe_cache_read(CacheSource::Service, CacheReadOutcome::Hit, 0);
            return Ok(Some(ObjectMeta {
                location: location.clone(),
                last_modified: SystemTime::now().into(),
                size: head.size,
                e_tag: None,
                version: None,
            }));
        }
        Ok(None) => {
            if store.cache_reads_enabled() {
                store.observe_cache_read(CacheSource::Service, CacheReadOutcome::Miss, 0);
            }
        }
        Err(error) if crab_storage::read_rejection(&error).is_some() => {
            return Err(cache_error(location, error));
        }
        Err(e) => {
            store.observe_cache_read(CacheSource::Service, CacheReadOutcome::Failure, 0);
            tracing::warn!(
                path = %location,
                error = %e,
                "cache service HEAD failed, falling back to origin",
            );
        }
    }

    Ok(None)
}

#[cfg(feature = "remote-client")]
fn cache_service_capabilities_route_contract_current(
    capabilities: &CacheServiceCapabilities,
) -> bool {
    capabilities
        .routes
        .as_ref()
        .is_some_and(cache_route_contract_matches_current)
}

fn bytes_get_result(location: Path, body: Bytes, range: Range<u64>, object_size: u64) -> GetResult {
    let payload =
        GetResultPayload::Stream(Box::pin(futures_util::stream::once(async { Ok(body) })));
    GetResult {
        payload,
        meta: ObjectMeta {
            location,
            last_modified: SystemTime::now().into(),
            size: object_size,
            e_tag: None,
            version: None,
        },
        range,
        attributes: Attributes::default(),
        extensions: Default::default(),
    }
}

fn cache_error(path: &Path, error: CacheStoreError) -> object_store::Error {
    if matches!(
        error,
        CacheStoreError::Storage(StorageError::NotFound { .. })
    ) {
        object_store::Error::NotFound {
            path: path.to_string(),
            source: Box::new(error),
        }
    } else {
        object_store::Error::Generic {
            store: "crab-cache",
            source: Box::new(error),
        }
    }
}

fn cache_integrity_error(error: &CacheError) -> bool {
    matches!(
        error,
        CacheError::HashMismatch { .. } | CacheError::CorruptObject { .. }
    )
}

fn slice_cached_range(data: &Bytes, range: &Range<u64>) -> Option<Bytes> {
    let start = usize::try_from(range.start).ok()?;
    let end = usize::try_from(range.end).ok()?;
    if start > end || end > data.len() {
        return None;
    }
    Some(data.slice(start..end))
}

fn immutable_read_limit(path: &Path) -> Option<u64> {
    match cache_key_for_path(path.as_ref())? {
        CacheKey::Chunk(_) => Some(MAX_CACHE_CHUNK_BYTES),
        CacheKey::Shard(_) => Some(MAX_CACHE_SHARD_BYTES),
        CacheKey::Xorb(_) => Some(MAX_XORB_SIZE as u64),
        CacheKey::RefTransaction(_) | CacheKey::Stage(_) | CacheKey::Manifest { .. } => None,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
#[cfg_attr(
    feature = "remote-client",
    expect(clippy::expect_used, reason = "remote service test assertions")
)]
mod tests;
