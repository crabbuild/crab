//! Thin wrapper over [`object_store::ObjectStore`] with CAS-oriented primitives.
//!
//! The wrapper exists so every call site in the crate funnels through one
//! place for:
//!
//! - Error mapping — raw `object_store::Error` values are translated via
//!   [`map_object_store_error`] into richer `StorageError` variants before
//!   reaching the caller, so the retry layer can branch on the classified
//!   variant without parsing error strings.
//! - Retry — each primitive wraps its inner call in [`retry`] using the
//!   policy configured on the `Store`; transient network failures are
//!   absorbed and conflicts get the state-dependent attempt budget.
//! - CAS semantics — `put` uses `PutMode::Create` with content-addressed
//!   idempotency, `create_strict` uses raw `PutMode::Create` for mutable
//!   coordination pointers, and `update` uses `PutMode::Update(etag)`.
//!   Callers never hand-build `PutOptions`.

mod cdn_read;
mod local_blocks;
mod parallel_read;
mod s3_checksum;
mod verified_cache;
pub use cdn_read::{
    CDN_PROBE_MAX_BYTES, CdnBindingInfo, CdnProbeResult, CdnReadAttempt, cdn_read_rejection,
};
pub use local_blocks::LocalBlocks;
pub use verified_cache::VerifiedReadCache;

use std::collections::HashSet;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use futures_util::StreamExt as _;
use object_store::path::Path;
use object_store::{
    Attributes, GetOptions, GetRange, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt,
    PutMode, PutOptions,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};

use crab_types::storage::StorageScope;

use crate::error::{Result, StorageError};
use crate::error_map::map_object_store_error;
use crate::identity::BucketIdentity;
use crate::multipart::upload_payload;
use crate::retry::{RetryPolicy, retry};

/// Opaque CAS token used by [`Store::update`] and returned by
/// reads/writes so callers can chain compare-and-swap flows.
///
/// Some backends populate `e_tag`, some `version`, and a few both; keep
/// the pair together because `PutMode::Update` consumes both.
pub type ETag = object_store::UpdateVersion;

/// Integrity evidence available after an acknowledged immutable PUT.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImmutableWriteVerification {
    /// The provider contract is not sufficient; stream the stored body back.
    #[default]
    ReadbackRequired,
    /// The provider accepted the request's explicit SHA-256 checksum.
    Sha256Checksum,
}

/// Result of a create-only immutable write whose occupied key is returned to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImmutableCreateOutcome {
    /// This call created and verified the bytes; identity belongs to that PUT or verified readback.
    Created(ETag),
    /// The key was occupied; identity belongs to this bounded GET, whose bytes remain untrusted.
    Existing { bytes: Bytes, identity: ETag },
}

/// Bounded-memory byte stream returned by object reads.
pub type StorageByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;

/// Bounded-memory stream of object metadata below one exact prefix.
pub type StorageObjectStream = Pin<Box<dyn Stream<Item = Result<ObjectMeta>> + Send + 'static>>;

const SIGNED_RANGE_CHUNK_BYTES: u64 = 512 * 1024 * 1024;
const SIGNED_RANGE_READ_CONCURRENCY: usize = 4;
const SIGNED_RANGE_WRITE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const SIGNED_RANGE_GET_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

struct SignedFileTarget<'a> {
    path: &'a std::path::Path,
    offset: u64,
    hash_length: u64,
}

/// Re-openable bounded source for a retryable multipart upload.
///
/// Each whole-upload retry may read the same ranges again. Implementations must
/// therefore keep the source immutable until this operation returns.
// async_trait adds `must_use` to boxed futures; newer Clippy flags that generated duplicate.
#[allow(clippy::double_must_use)]
#[async_trait::async_trait]
pub trait MultipartUploadSource: Send + Sync {
    /// Returns the complete source length.
    async fn byte_len(&self) -> Result<u64>;

    /// Reads exactly one source range without retaining prior ranges.
    async fn read_exact(&self, offset: u64, length: usize) -> Result<Bytes>;
}

struct LocalFileUploadSource {
    path: std::path::PathBuf,
}

#[async_trait::async_trait]
impl MultipartUploadSource for LocalFileUploadSource {
    async fn byte_len(&self) -> Result<u64> {
        Ok(tokio::fs::metadata(&self.path).await?.len())
    }

    async fn read_exact(&self, offset: u64, length: usize) -> Result<Bytes> {
        let mut file = tokio::fs::File::open(&self.path).await?;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let mut bytes = vec![0; length];
        file.read_exact(&mut bytes).await?;
        Ok(Bytes::from(bytes))
    }
}

fn next_cache_identity() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// CAS-aware facade over an `object_store::ObjectStore`.
///
/// Cheap to clone: the inner store is held behind `Arc`, the retry
/// policy is `Copy`.
///
#[derive(Clone)]
pub struct Store {
    inner: Arc<dyn ObjectStore>,
    immutable_cache_identity: u64,
    parallel_reads: Arc<tokio::sync::Semaphore>,
    retry: RetryPolicy,
    /// Stable bucket identity used for cross-scheme equality (same-
    /// bucket detection, safety rails). Defaults to
    /// [`BucketIdentity::local_unset`] for wrappers built without an
    /// explicit identity — typically tests and the in-memory store.
    identity: BucketIdentity,
    target_identity: Option<[u8; 32]>,
    pub(crate) native_cdn_origin: Option<Arc<crate::cdn::NativeCdnOrigin>>,
    immutable_write_verification: ImmutableWriteVerification,
    /// Optional parallel handle to the same underlying store viewed
    /// as a [`object_store::signer::Signer`]. Populated by storage
    /// provider builders for S3 backends (the only backend that
    /// implements `Signer` in `object_store` 0.14); `None` for GCS,
    /// Azure, and the in-memory / test stores. Kept separate from
    /// `inner` because `ObjectStore` does not expose `as_any`, so we
    /// cannot downcast after the fact.
    signer: Option<Arc<dyn object_store::signer::Signer>>,
    // Like CdnTransport, keep the HTTP pool out of downstream Send + Sync proofs.
    pub(crate) checksum_head:
        Option<Arc<dyn Fn(url::Url) -> reqwest::RequestBuilder + Send + Sync>>,
    pub(crate) read_wrapped: bool,
    pub(crate) pending: Option<crate::PendingObjects>,
    /// Low-level provider handle with stable explicit upload IDs.
    ///
    /// Present for S3 and GCS, including refreshing wrappers. Azure and
    /// generic `ObjectStore` implementations stay on whole-upload retry.
    multipart: Option<Arc<dyn object_store::multipart::MultipartStore>>,
    /// Exact physical destination identity for explicit multipart sessions.
    ///
    /// This is deliberately separate from `identity`: bucket identity drives
    /// cross-scheme equality and provider SDK selection, while resumable
    /// sessions must also distinguish custom endpoints.
    multipart_identity: Option<BucketIdentity>,
    storage_scope: Option<StorageScope>,
    read_routes: Option<Arc<Vec<ReadRoute>>>,
    staging_writes: Option<Arc<StagingWriteState>>,
    cdn: Option<Arc<crate::cdn::CdnRoute>>,
    capsule_control_cache: Option<Arc<dyn crate::cdn::CapsuleControlCache>>,
    verified_reads: Option<VerifiedReadCache>,
    /// Copies on the local disk, and `inner` as the loads that fill them use it.
    local_blocks: Option<(LocalBlocks, Arc<dyn ObjectStore>)>,
    capsule_reads: Option<Arc<Mutex<verified_cache::CapsuleReads>>>,
    pub(crate) read_authorization: Option<crate::read_authorization::BoundReadAuthorization>,
    direct_read_admissions: Vec<Arc<dyn crate::ReadAdmission>>,
    read_byte_observer: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    read_request_observer: Option<Arc<dyn Fn(StorageReadKind) + Send + Sync>>,
}

/// Provider-neutral kind of canonical storage read attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageReadKind {
    /// Complete immutable or mutable object body.
    Get,
    /// Exact provider object version.
    GetVersion,
    /// Streaming body, optionally ranged.
    Stream,
    /// Metadata-only request.
    Head,
    /// Bounded byte-range request.
    Range,
}

#[derive(Clone)]
struct ReadRoute {
    prefix: String,
    inner: Arc<dyn ObjectStore>,
}

#[derive(Default)]
struct StagingWriteState {
    prefix: String,
    write_inner: Option<Arc<dyn ObjectStore>>,
    writes: Arc<Mutex<Vec<StagedWrite>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedWrite {
    pub canonical_key: String,
    pub staged_key: String,
    pub blake3: String,
    pub size: u64,
}

impl Store {
    /// Wraps `inner` with the default retry policy.
    #[must_use]
    pub fn new(inner: Arc<dyn ObjectStore>) -> Self {
        Self {
            inner,
            immutable_cache_identity: next_cache_identity(),
            parallel_reads: Arc::new(tokio::sync::Semaphore::new(parallel_read::CONCURRENCY)),
            retry: RetryPolicy::DEFAULT,
            identity: BucketIdentity::local_unset(),
            target_identity: None,
            native_cdn_origin: None,
            immutable_write_verification: ImmutableWriteVerification::ReadbackRequired,
            signer: None,
            checksum_head: None,
            read_wrapped: false,
            pending: None,
            multipart: None,
            multipart_identity: None,
            storage_scope: None,
            read_routes: None,
            staging_writes: None,
            cdn: None,
            capsule_control_cache: None,
            verified_reads: None,
            local_blocks: None,
            capsule_reads: None,
            read_authorization: None,
            direct_read_admissions: Vec::new(),
            read_byte_observer: None,
            read_request_observer: None,
        }
    }

    /// Attach provider-qualified immutable-write integrity evidence.
    ///
    /// Callers must propagate this only from the provider builder that enabled
    /// the corresponding request checksum. Endpoint names and ETags are not
    /// qualification evidence.
    #[must_use]
    pub fn with_immutable_write_verification(
        mut self,
        verification: ImmutableWriteVerification,
    ) -> Self {
        self.immutable_write_verification = verification;
        self
    }

    /// Return the proof available after a successful immutable PUT.
    #[must_use]
    pub fn immutable_write_verification(&self) -> ImmutableWriteVerification {
        self.immutable_write_verification
    }

    /// Wraps `inner` with a custom retry policy.
    ///
    /// Callers that need distinct policies per call site (e.g., tighter
    /// budgets for ref CAS than for blob uploads) construct a separate
    /// `Store` per policy.
    #[must_use]
    pub fn with_retry(inner: Arc<dyn ObjectStore>, retry: RetryPolicy) -> Self {
        Self {
            inner,
            immutable_cache_identity: next_cache_identity(),
            parallel_reads: Arc::new(tokio::sync::Semaphore::new(parallel_read::CONCURRENCY)),
            retry,
            identity: BucketIdentity::local_unset(),
            target_identity: None,
            native_cdn_origin: None,
            immutable_write_verification: ImmutableWriteVerification::ReadbackRequired,
            signer: None,
            checksum_head: None,
            read_wrapped: false,
            pending: None,
            multipart: None,
            multipart_identity: None,
            storage_scope: None,
            read_routes: None,
            staging_writes: None,
            cdn: None,
            capsule_control_cache: None,
            verified_reads: None,
            local_blocks: None,
            capsule_reads: None,
            read_authorization: None,
            direct_read_admissions: Vec::new(),
            read_byte_observer: None,
            read_request_observer: None,
        }
    }

    /// Returns a clone that uses `retry` for subsequent storage operations.
    ///
    /// The underlying object store and routing state remain shared. Callers
    /// use this for operations whose outcome has a separate recovery protocol
    /// and therefore must not inherit the broad transport retry budget.
    #[must_use]
    pub fn with_retry_policy(&self, retry: RetryPolicy) -> Self {
        let mut store = self.clone();
        store.retry = retry;
        store
    }

    /// Attaches a [`BucketIdentity`] so [`Store::bucket_identity`]
    /// returns a meaningful value for cross-scheme comparisons.
    ///
    /// Production provider builders set this per cloud. Tests that
    /// don't care leave the default [`BucketIdentity::local_unset`].
    #[must_use]
    pub fn with_bucket_identity(mut self, identity: BucketIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// Attach the resolved transport identity from the provider construction owner.
    #[must_use]
    pub fn with_target_identity(mut self, identity: [u8; 32]) -> Self {
        self.target_identity = Some(identity);
        self
    }

    /// Return the bound transport identity; raw wrappers have no target proof.
    #[must_use]
    pub fn target_identity(&self) -> Option<&[u8; 32]> {
        self.target_identity.as_ref()
    }

    /// Propagate the native cloud origin recorded by the resolved provider builder.
    #[must_use]
    pub fn with_native_cdn_authority(
        mut self,
        origin: Option<crate::cdn::NativeCdnOrigin>,
    ) -> Self {
        self.native_cdn_origin = origin.map(Arc::new);
        self.cdn = None;
        self
    }

    /// Install a simulated origin in a test without cloud credentials.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_native_cdn_origin(self, origin: Option<String>) -> Self {
        self.with_native_cdn_authority(origin.map(crate::cdn::NativeCdnOrigin::fixture))
    }

    /// Canonical origin for CDN binding when native provider placement is known.
    #[must_use]
    pub fn native_cdn_origin(&self) -> Option<&str> {
        self.native_cdn_origin
            .as_deref()
            .map(crate::cdn::NativeCdnOrigin::address)
    }

    /// Return target proof only when every read beneath `prefix` uses the bound transport.
    #[must_use]
    pub fn read_prefix_target_identity(&self, prefix: &Path) -> Option<&[u8; 32]> {
        let overlaps = |route: &str| {
            prefix.as_ref().is_empty()
                || path_is_inside_prefix(prefix.as_ref(), route)
                || path_is_inside_prefix(route, prefix.as_ref())
        };
        // Scoped routes carry no resolved transport proof. A routed child can
        // make LIST and GET see different stores with coincident opaque tokens.
        if self
            .read_routes
            .as_ref()
            .is_some_and(|routes| routes.iter().any(|route| overlaps(&route.prefix)))
            || self
                .staging_writes
                .as_ref()
                .is_some_and(|state| overlaps(&state.prefix))
        {
            return None;
        }
        self.target_identity()
    }

    /// Attaches a URL-signer handle so [`Self::signed_url`] can
    /// produce presigned URLs.
    ///
    /// The passed `signer` must be the same underlying instance as
    /// `inner` so the credentials that sign match the credentials that
    /// would normally access the bucket. Other backends leave this unset
    /// and `signed_url` returns a descriptive "unsupported" error.
    #[must_use]
    pub fn with_signer(mut self, signer: Arc<dyn object_store::signer::Signer>) -> Self {
        self.signer = Some(signer);
        self
    }

    /// Attaches the provider's explicit multipart API.
    ///
    /// The handle must address the same physical store as `inner`; otherwise
    /// journal identity and provider sessions would diverge.
    #[must_use]
    pub fn with_multipart(
        mut self,
        multipart: Arc<dyn object_store::multipart::MultipartStore>,
        identity: BucketIdentity,
    ) -> Self {
        self.multipart = Some(multipart);
        self.multipart_identity = Some(identity);
        self
    }

    #[must_use]
    pub fn has_resumable_multipart(&self) -> bool {
        self.multipart.is_some()
            && self.multipart_identity.is_some()
            && self.staging_writes.is_none()
    }

    #[must_use]
    pub fn with_storage_scope(mut self, scope: StorageScope) -> Self {
        if self.storage_scope.as_ref() != Some(&scope) {
            self.cdn = None;
        }
        self.storage_scope = Some(scope);
        self
    }

    #[must_use]
    pub fn storage_scope(&self) -> Option<&StorageScope> {
        self.storage_scope.as_ref()
    }

    /// Routes reads for specific object prefixes through scoped stores.
    ///
    /// Used by protected push credentials when one cloud credential cannot
    /// safely cover every canonical read prefix. The longest prefix wins so
    /// narrow object scopes cannot be shadowed by broader directory scopes.
    #[must_use]
    pub fn with_read_routes(mut self, routes: Vec<(String, Arc<dyn ObjectStore>)>) -> Self {
        let mut routes = routes
            .into_iter()
            .map(|(prefix, inner)| ReadRoute {
                prefix: prefix.trim().trim_matches('/').to_owned(),
                inner,
            })
            .filter(|route| !route.prefix.is_empty())
            .collect::<Vec<_>>();
        routes.sort_by_key(|route| std::cmp::Reverse(route.prefix.len()));
        if !routes.is_empty() {
            self.read_routes = Some(Arc::new(routes));
        }
        self
    }

    /// Add caller-owned admission to GET/HEAD/listing on this store and its read routes.
    ///
    /// Apply after configuring read routes. Clones share the supplied admission;
    /// applying again nests the policies. Cloud stores built by `crab-storage`
    /// account provider retries, listing pages and response bytes at the HTTP
    /// boundary. Other stores account logical calls and successful object bodies.
    /// Writes retain their original behavior.
    #[must_use]
    pub fn with_read_admission(mut self, admission: Arc<dyn crate::ReadAdmission>) -> Self {
        self.direct_read_admissions.push(Arc::clone(&admission));
        let admitted = |inner, admission| -> Arc<dyn ObjectStore> {
            Arc::new(crate::read_admission::AdmittedStore { inner, admission })
        };
        let local_blocks = self.local_blocks.take();
        self = self.wrap_reads(|inner| admitted(inner, Arc::clone(&admission)));
        self.local_blocks = local_blocks.map(|(blocks, origin)| {
            let admission = Arc::new(local_blocks::LoadAdmission(admission));
            (blocks, admitted(origin, admission))
        });
        self
    }

    pub(crate) fn wrap_reads(
        mut self,
        wrap: impl Fn(Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore>,
    ) -> Self {
        self.read_wrapped = true;
        self.inner = wrap(self.inner);
        self.local_blocks = self
            .local_blocks
            .map(|(blocks, origin)| (blocks, wrap(origin)));
        self.read_routes = self.read_routes.map(|routes| {
            Arc::new(
                routes
                    .iter()
                    .map(|route| ReadRoute {
                        prefix: route.prefix.clone(),
                        inner: wrap(Arc::clone(&route.inner)),
                    })
                    .collect(),
            )
        });
        self
    }

    /// Observes all logical backend calls made through this store.
    ///
    /// Apply after configuring read routes and staging-write stores. Applying it
    /// again nests observers. The observer receives only fixed operation/outcome
    /// classes, durations, and byte counts; object paths, endpoints, and
    /// credentials never cross this boundary.
    #[must_use]
    pub fn with_storage_observer(mut self, observer: Arc<dyn crate::StorageObserver>) -> Self {
        let wrap = |inner: Arc<dyn ObjectStore>| -> Arc<dyn ObjectStore> {
            Arc::new(crate::observation::ObservedObjectStore::new(
                inner,
                Arc::clone(&observer),
            ))
        };
        self = self.wrap_reads(wrap);
        self.staging_writes = self.staging_writes.map(|state| {
            Arc::new(StagingWriteState {
                prefix: state.prefix.clone(),
                write_inner: state
                    .write_inner
                    .as_ref()
                    .map(|inner| wrap(Arc::clone(inner))),
                writes: Arc::clone(&state.writes),
            })
        });
        self.multipart = self.multipart.map(|multipart| {
            Arc::new(crate::observation::ObservedMultipartStore::new(
                multipart,
                Arc::clone(&observer),
            )) as Arc<dyn object_store::multipart::MultipartStore>
        });
        self
    }

    #[must_use]
    pub fn with_read_byte_observer(mut self, observer: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        self.read_byte_observer = Some(observer);
        self
    }

    /// Observe each provider read attempt using a bounded operation kind.
    ///
    /// The callback runs once inside the existing retry loop immediately
    /// before provider I/O. It receives no path, endpoint, or credentials.
    #[must_use]
    pub fn with_read_request_observer(
        mut self,
        observer: Arc<dyn Fn(StorageReadKind) + Send + Sync>,
    ) -> Self {
        self.read_request_observer = Some(observer);
        self
    }

    #[must_use]
    pub fn with_staging_writes(mut self, upload_prefix: String) -> Self {
        let prefix = upload_prefix.trim().trim_matches('/').to_owned();
        self.staging_writes = Some(Arc::new(StagingWriteState {
            prefix,
            write_inner: None,
            writes: Arc::new(Mutex::new(Vec::new())),
        }));
        self
    }

    #[must_use]
    pub fn with_staging_write_store(
        mut self,
        upload_prefix: String,
        write_inner: Arc<dyn ObjectStore>,
    ) -> Self {
        let prefix = upload_prefix.trim().trim_matches('/').to_owned();
        self.staging_writes = Some(Arc::new(StagingWriteState {
            prefix,
            write_inner: Some(write_inner),
            writes: Arc::new(Mutex::new(Vec::new())),
        }));
        self
    }

    #[must_use]
    pub fn staging_write_prefix(&self) -> Option<&str> {
        self.staging_writes
            .as_ref()
            .map(|state| state.prefix.as_str())
    }

    #[must_use]
    pub fn staged_writes(&self) -> Vec<StagedWrite> {
        let Some(state) = &self.staging_writes else {
            return Vec::new();
        };
        match state.writes.lock() {
            Ok(writes) => writes.clone(),
            Err(_) => Vec::new(),
        }
    }

    /// Waits for and confirms every recorded staging write is remotely complete.
    ///
    /// This is the publication barrier for protected pushes: no finalizer
    /// may run until all immutable uploads have completed and their durable
    /// object sizes match the locally recorded writes. Content verification
    /// remains the protected receive service's publication responsibility.
    pub async fn flush_staged_writes(&self, max_concurrency: usize) -> Result<Vec<StagedWrite>> {
        use futures_util::stream;

        let writes = self.staged_writes();
        let concurrency = max_concurrency.max(1);
        let write_inner = self.write_inner();
        stream::iter(writes.iter().cloned())
            .map(|write| {
                let inner = Arc::clone(&write_inner);
                async move {
                    let path = Path::from(write.staged_key.clone());
                    let meta = inner
                        .head(&path)
                        .await
                        .map_err(|error| map_object_store_error(error, path.as_ref()))?;
                    if meta.size != write.size {
                        return Err(StorageError::CorruptObject {
                            path: write.staged_key,
                            reason: format!(
                                "staged object size mismatch: expected {}, found {}",
                                write.size, meta.size
                            ),
                        });
                    }
                    Ok(())
                }
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        Ok(writes)
    }

    /// Waits for and confirms one exact staging control object is complete.
    pub async fn flush_staging_object(&self, path: &Path, expected_size: u64) -> Result<()> {
        let inner = self.write_inner();
        let meta = inner
            .head(path)
            .await
            .map_err(|error| map_object_store_error(error, path.as_ref()))?;
        if meta.size != expected_size {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "staging control object size mismatch: expected {expected_size}, found {}",
                    meta.size
                ),
            });
        }
        Ok(())
    }

    /// Returns the store's bucket identity.
    ///
    /// Cheap: clones two short `String`s. Used by same-bucket detection
    /// in the import pipeline and by safety rails that need to compare
    /// two stores without parsing URLs.
    #[must_use]
    pub fn bucket_identity(&self) -> BucketIdentity {
        self.identity.clone()
    }

    /// Borrow the inner object store for operations this wrapper does
    /// not yet cover (e.g., listing, multipart uploads).
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn ObjectStore> {
        &self.inner
    }

    /// Returns the process-local identity used to isolate immutable read caches.
    #[doc(hidden)]
    #[must_use]
    pub const fn immutable_cache_identity(&self) -> u64 {
        self.immutable_cache_identity
    }

    /// Writes `bytes` at `path` iff nothing exists there yet.
    ///
    /// Idempotent on conflict: if the backend reports `CasConflict` but
    /// the object already stored at `path` hashes to the same content we
    /// were about to write, the call succeeds. This matters because the
    /// retry layer may invoke the closure twice — the first attempt's
    /// write could have succeeded server-side before the client saw the
    /// response, and the second attempt then observes `AlreadyExists`
    /// even though the intended state is already on disk.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::StateConflict`] if an object with different
    /// content already occupies `path`. Providers that cannot honor
    /// create-only writes fail closed; Crab never retries them as an
    /// unconditional overwrite.
    pub async fn put(&self, path: &Path, bytes: Bytes) -> Result<()> {
        self.put_if_absent(path, bytes).await.map(|_| ())
    }

    /// Writes exact bytes only when absent and reports whether this call created them.
    ///
    /// Identical existing content returns `false`. Different existing content
    /// remains a state conflict, preserving the same immutable-object contract
    /// as [`Self::put`].
    pub async fn put_if_absent(&self, path: &Path, bytes: Bytes) -> Result<bool> {
        let write_path = self.write_path(path);
        let write_inner = self.write_inner();
        // Successful origin creates need no local digest. A retry that finds an
        // occupied key must still authenticate the stored body before reuse.
        let digest = std::sync::LazyLock::new(|| blake3::hash(&bytes));
        let created = retry(&self.retry, || async {
            let opts = PutOptions::from(PutMode::Create);
            let payload = upload_payload(bytes.clone());
            match write_inner.put_opts(&write_path, payload, opts).await {
                Ok(_) => Ok(true),
                Err(err) => {
                    let mapped = map_object_store_error(err, write_path.as_ref());
                    if matches!(mapped, StorageError::StateConflict { .. })
                        && self
                            .matches_write_target(&write_inner, &write_path, digest.as_bytes())
                            .await?
                    {
                        return Ok(false);
                    }
                    Err(mapped)
                }
            }
        })
        .await?;
        if self.staging_writes.is_some() {
            self.record_staged_write(path, &write_path, digest.as_bytes(), bytes.len() as u64);
        }
        Ok(created)
    }

    /// Writes immutable bytes and proves that the acknowledged object has exact content.
    ///
    /// A provider-qualified SHA-256 request checksum proves a newly created
    /// object's transfer integrity without another request. Other providers
    /// stream the object back and verify its BLAKE3 digest. An existing object
    /// was already read and verified by [`Self::put_if_absent`].
    pub async fn put_if_absent_verified(&self, path: &Path, bytes: Bytes) -> Result<bool> {
        self.verified_create(path, bytes, false).await
    }

    /// Request a signed SHA-256 receipt on a single direct capsule PUT.
    /// Missing proof, including multipart, retains full byte verification.
    pub async fn put_direct_capsule(&self, path: &Path, bytes: Bytes) -> Result<bool> {
        let created = self.verified_create(path, bytes.clone(), true).await?;
        self.retain_uploaded_capsule(path, &bytes);
        self.cache_capsule_blocks(path, &bytes).await;
        Ok(created)
    }

    async fn verified_create(&self, path: &Path, bytes: Bytes, checksum: bool) -> Result<bool> {
        let put = self.put_if_absent(path, bytes.clone());
        let (result, verified) = if checksum {
            crate::s3_upload::with_checksum(put).await
        } else {
            (put.await, false)
        };
        let created = result?;
        if !created
            || verified
            || self.immutable_write_verification == ImmutableWriteVerification::Sha256Checksum
        {
            return Ok(created);
        }
        let readback_path = self.write_path(path);
        let expected_hash = blake3::hash(&bytes);
        let maximum = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.verify_bounded(&readback_path, expected_hash.as_bytes(), maximum)
            .await?;
        Ok(created)
    }

    /// Creates and verifies immutable bytes, or returns the occupied key's bounded body.
    ///
    /// This is for logical content-addresses whose valid encodings may differ. Callers
    /// must authenticate every [`ImmutableCreateOutcome::Existing`] body against their
    /// logical identity before referencing it. Mutable CAS objects must use
    /// [`Self::create_strict`] or [`Self::update`].
    pub async fn create_or_read_immutable(
        &self,
        path: &Path,
        bytes: Bytes,
        max_existing_bytes: u64,
    ) -> Result<ImmutableCreateOutcome> {
        self.create_or_read_immutable_with_attributes(
            path,
            bytes,
            max_existing_bytes,
            Attributes::default(),
        )
        .await
    }

    /// Creates immutable bytes with object attributes, or returns the occupied key's body.
    ///
    /// Attributes apply only when this call creates the object. An existing content address is
    /// never mutated; the caller must authenticate the returned body before referencing it.
    pub async fn create_or_read_immutable_with_attributes(
        &self,
        path: &Path,
        bytes: Bytes,
        max_existing_bytes: u64,
        attributes: Attributes,
    ) -> Result<ImmutableCreateOutcome> {
        if self.staging_writes.is_some() {
            return Err(StorageError::Internal(
                "logical immutable create is unavailable for staged writes".to_owned(),
            ));
        }
        let expected_hash = *blake3::hash(&bytes).as_bytes();
        let created = retry(&self.retry, || {
            let path = path.clone();
            let bytes = bytes.clone();
            let attributes = attributes.clone();
            async move {
                let options = PutOptions {
                    mode: PutMode::Create,
                    attributes,
                    ..PutOptions::default()
                };
                let payload = upload_payload(bytes);
                match self.inner.put_opts(&path, payload, options).await {
                    Ok(result) => Ok(Some(ETag::from(result))),
                    Err(error) => {
                        let mapped = map_object_store_error(error, path.as_ref());
                        if matches!(mapped, StorageError::StateConflict { .. }) {
                            Ok(None)
                        } else {
                            Err(mapped)
                        }
                    }
                }
            }
        })
        .await?;
        let Some(mut identity) = created else {
            let (bytes, identity) = self.get_with_etag_bounded(path, max_existing_bytes).await?;
            return Ok(ImmutableCreateOutcome::Existing { bytes, identity });
        };
        if self.immutable_write_verification == ImmutableWriteVerification::ReadbackRequired {
            let maximum = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            let (_, observed_identity) = self.verified_body(path, &expected_hash, maximum).await?;
            // Bind proof to the object version whose bytes were verified. A
            // later HEAD may observe a replacement with a different encoding.
            identity = observed_identity;
        }
        Ok(ImmutableCreateOutcome::Created(identity))
    }

    /// Writes `bytes` at `path` iff nothing exists there yet.
    ///
    /// Unlike [`Self::put`], this method does not treat same-content
    /// conflicts as success and does not fall back to unconditional PUT when
    /// a backend mishandles conditional create. Use it for mutable
    /// coordination objects whose bytes carry writer identity, such as lock
    /// records and manifest pointers.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::StateConflict`] if any object already occupies
    /// `path`; transient errors are surfaced after the retry budget is
    /// exhausted.
    pub async fn create_strict(&self, path: &Path, bytes: Bytes) -> Result<()> {
        self.create_strict_with_etag(path, bytes).await.map(|_| ())
    }

    /// Writes `bytes` at `path` iff nothing exists there yet, returning
    /// the backend CAS token for callers that will immediately update
    /// the object they just created.
    ///
    /// Use this for mutable coordination objects when the next operation
    /// needs a holder-checked CAS update and an extra read would only
    /// recover the token the backend already returned from create.
    pub async fn create_strict_with_etag(&self, path: &Path, bytes: Bytes) -> Result<ETag> {
        let expected_hash = *blake3::hash(&bytes).as_bytes();
        let size = bytes.len() as u64;

        retry(&self.retry, || {
            let path = path.clone();
            let bytes = bytes.clone();
            async move {
                let write_path = self.write_path(&path);
                let write_inner = self.write_inner();
                let opts = PutOptions::from(PutMode::Create);
                let payload = upload_payload(bytes);
                match write_inner.put_opts(&write_path, payload, opts).await {
                    Ok(result) => {
                        self.record_staged_write(&path, &write_path, &expected_hash, size);
                        Ok(Ok(ETag::from(result)))
                    }
                    // Only the caller can re-read state and choose another CAS.
                    // Retrying this create could claim a key after its owner left.
                    Err(error) => match map_object_store_error(error, write_path.as_ref()) {
                        conflict @ StorageError::StateConflict { .. } => Ok(Err(conflict)),
                        error => Err(error),
                    },
                }
            }
        })
        .await?
    }

    /// Writes `bytes` at `path`, replacing any existing object.
    ///
    /// This is intentionally separate from [`Self::put`], whose
    /// create-if-absent contract protects Crab metadata and content
    /// objects. Export uses overwrite only when the user passes
    /// `--force`.
    pub async fn put_overwrite(&self, path: &Path, bytes: Bytes) -> Result<()> {
        retry(&self.retry, || {
            let path = path.clone();
            let bytes = bytes.clone();
            async move {
                let (write_path, write_inner, _record_staged_write) =
                    self.exact_write_target(&path);
                let payload = upload_payload(bytes);
                write_inner
                    .put_opts(&write_path, payload, PutOptions::default())
                    .await
                    .map(|_| ())
                    .map_err(|e| map_object_store_error(e, write_path.as_ref()))
            }
        })
        .await
    }

    async fn matches_in(
        inner: &Arc<dyn ObjectStore>,
        path: &Path,
        expected: &[u8; 32],
    ) -> Result<bool> {
        Self::streaming_meta_matches(inner, path, expected)
            .await
            .map(|(_, matches)| matches)
    }

    async fn streaming_meta_matches(
        inner: &Arc<dyn ObjectStore>,
        path: &Path,
        expected: &[u8; 32],
    ) -> Result<(ObjectMeta, bool)> {
        use futures_util::StreamExt;

        let get_result = inner
            .get(path)
            .await
            .map_err(|e| map_object_store_error(e, path.as_ref()))?;
        let meta = get_result.meta.clone();
        let mut stream = get_result.into_stream();
        let mut hasher = blake3::Hasher::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| map_object_store_error(e, path.as_ref()))?;
            hasher.update(&bytes);
        }
        Ok((meta, hasher.finalize().as_bytes() == expected))
    }

    async fn matches_write_target(
        &self,
        write_inner: &Arc<dyn ObjectStore>,
        path: &Path,
        expected: &[u8; 32],
    ) -> Result<bool> {
        match Self::matches_in(write_inner, path, expected).await {
            Ok(matches) => Ok(matches),
            Err(first_err) if self.read_routes.is_some() => {
                match Self::matches_in(&self.read_inner_for(path), path, expected).await {
                    Ok(matches) => Ok(matches),
                    Err(_) => Err(first_err),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Writes `bytes` at `path` iff the current version matches `etag`.
    ///
    /// Returns the new CAS token so callers can chain subsequent
    /// compare-and-swap updates without a fresh read.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::StateConflict`] if the stored version no
    /// longer matches `etag`. Unlike other storage primitives, `update`
    /// does **not** retry — a stale etag cannot be rescued by retrying
    /// with the same etag, and transient network errors can also leave
    /// the remote in an ambiguous state (the write may have succeeded
    /// before the client saw an error). Callers that need
    /// read-modify-write semantics should use
    /// the caller's higher-level CAS loop, which should re-read the current
    /// state on each iteration with a fresh etag.
    pub async fn update(&self, path: &Path, bytes: Bytes, etag: ETag) -> Result<ETag> {
        if self.staging_writes.is_some() {
            return Err(StorageError::Internal(
                "staging write store cannot update canonical objects".to_owned(),
            ));
        }
        let opts = PutOptions::from(PutMode::Update(etag));
        let payload = upload_payload(bytes);
        match self.inner.put_opts(path, payload, opts).await {
            Ok(result) => Ok(ETag::from(result)),
            Err(err) => Err(map_object_store_error(err, path.as_ref())),
        }
    }

    pub async fn put_exact(&self, path: &Path, bytes: Bytes) -> Result<()> {
        let expected_hash = *blake3::hash(&bytes).as_bytes();
        retry(&self.retry, || {
            let path = path.clone();
            let bytes = bytes.clone();
            async move {
                let (write_path, write_inner, record_staged_write) = self.exact_write_target(&path);
                let opts = PutOptions::from(PutMode::Create);
                let payload = upload_payload(bytes.clone());
                match write_inner.put_opts(&write_path, payload, opts).await {
                    Ok(_) => {
                        if record_staged_write {
                            self.record_staged_write(
                                &path,
                                &write_path,
                                &expected_hash,
                                bytes.len() as u64,
                            );
                        }
                        Ok(())
                    }
                    Err(err) => {
                        let mapped = map_object_store_error(err, write_path.as_ref());
                        if matches!(mapped, StorageError::StateConflict { .. })
                            && self
                                .matches_write_target(&write_inner, &write_path, &expected_hash)
                                .await?
                        {
                            if record_staged_write {
                                self.record_staged_write(
                                    &path,
                                    &write_path,
                                    &expected_hash,
                                    bytes.len() as u64,
                                );
                            }
                            return Ok(());
                        }
                        Err(mapped)
                    }
                }
            }
        })
        .await
    }

    /// Writes one exact object while bounding the complete transport attempt.
    ///
    /// This is for visibility boundaries whose outcome has an explicit
    /// readback protocol. The timeout also covers provider-client retries,
    /// which may otherwise outlive this store's retry policy.
    pub async fn put_exact_with_timeout(
        &self,
        path: &Path,
        bytes: Bytes,
        timeout: Duration,
    ) -> Result<()> {
        tokio::time::timeout(timeout, self.put_exact(path, bytes))
            .await
            .map_err(|_| StorageError::Io {
                source: std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("exact object write exceeded {timeout:?}: {path}"),
                ),
            })?
    }

    fn exact_write_target(&self, path: &Path) -> (Path, Arc<dyn ObjectStore>, bool) {
        let Some(state) = &self.staging_writes else {
            return (path.clone(), self.inner.clone(), false);
        };
        if path_is_inside_prefix(path.as_ref(), &state.prefix) {
            return (path.clone(), self.write_inner(), false);
        }
        (self.write_path(path), self.write_inner(), true)
    }

    fn write_path(&self, canonical: &Path) -> Path {
        let Some(state) = &self.staging_writes else {
            return canonical.clone();
        };
        Path::from(format!(
            "{}/objects/{}",
            state.prefix,
            canonical.as_ref().trim_start_matches('/')
        ))
    }

    fn write_inner(&self) -> Arc<dyn ObjectStore> {
        self.staging_writes
            .as_ref()
            .and_then(|state| state.write_inner.clone())
            .unwrap_or_else(|| self.inner.clone())
    }

    fn read_inner_for(&self, path: &Path) -> Arc<dyn ObjectStore> {
        let path = path.as_ref();
        if self
            .staging_writes
            .as_ref()
            .is_some_and(|state| path_is_inside_prefix(path, &state.prefix))
        {
            return self.write_inner();
        }
        if let Some(routes) = &self.read_routes {
            for route in routes.iter() {
                if path_is_inside_prefix(path, &route.prefix) {
                    return route.inner.clone();
                }
            }
        }
        self.inner.clone()
    }

    fn record_read_bytes(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(observer) = &self.read_byte_observer {
            observer(bytes);
        }
    }

    fn record_read_request(&self, kind: StorageReadKind) {
        if let Some(observer) = &self.read_request_observer {
            observer(kind);
        }
    }

    fn record_staged_write(&self, canonical: &Path, staged: &Path, hash: &[u8; 32], size: u64) {
        let Some(state) = &self.staging_writes else {
            return;
        };
        let entry = StagedWrite {
            canonical_key: canonical.as_ref().to_owned(),
            staged_key: staged.as_ref().to_owned(),
            blake3: hex_lower(hash),
            size,
        };
        if let Ok(mut writes) = state.writes.lock()
            && !writes.iter().any(|existing| existing == &entry)
        {
            writes.push(entry);
        }
    }

    /// Reads `path` and returns the body alongside its CAS token.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `path` does not exist.
    pub async fn get_with_etag(&self, path: &Path) -> Result<(Bytes, ETag)> {
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                let read_inner = self.read_inner_for(&path);
                self.record_read_request(StorageReadKind::Get);
                let got = read_inner
                    .get(&path)
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))?;
                let expected_size = got.meta.size;
                let etag = ETag {
                    e_tag: got.meta.e_tag.clone(),
                    version: got.meta.version.clone(),
                };
                let body = got
                    .bytes()
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))?;
                ensure_complete_body(&path, expected_size, body.len() as u64)?;
                self.record_read_bytes(body.len() as u64);
                Ok((body, etag))
            }
        })
        .await
    }

    /// Reads `path` into memory only when the provider advertises and
    /// delivers at most `max_bytes`.
    ///
    /// The metadata check happens before the response stream is consumed, so
    /// malformed or unexpectedly large immutable objects fail closed without
    /// allocating their full body. The streamed body is checked again because
    /// provider metadata and response bytes must agree.
    pub async fn get_with_etag_bounded(
        &self,
        path: &Path,
        max_bytes: u64,
    ) -> Result<(Bytes, ETag)> {
        let (body, meta) = self.get_bounded(path, None, max_bytes).await?;
        let token = ETag {
            e_tag: meta.e_tag,
            version: meta.version,
        };
        Ok((body, token))
    }

    /// Reads a bounded object body and verifies the exact provider version.
    pub async fn get_version_bounded(
        &self,
        path: &Path,
        version: &str,
        max_bytes: u64,
    ) -> Result<(Bytes, ObjectMeta)> {
        self.get_bounded(path, Some(version), max_bytes).await
    }

    async fn get_bounded(
        &self,
        path: &Path,
        version: Option<&str>,
        max_bytes: u64,
    ) -> Result<(Bytes, ObjectMeta)> {
        let kind = if version.is_some() {
            StorageReadKind::GetVersion
        } else {
            StorageReadKind::Get
        };
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                let read_inner = self.read_inner_for(&path);
                self.record_read_request(kind);
                let got = read_inner
                    .get_opts(
                        &path,
                        GetOptions {
                            version: version.map(str::to_owned),
                            ..GetOptions::default()
                        },
                    )
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))?;
                if let Some(version) = version
                    && got.meta.version.as_deref() != Some(version)
                {
                    return Err(StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: "provider did not return the requested object version".to_owned(),
                    });
                }
                let expected_size = got.meta.size;
                if expected_size > max_bytes {
                    return Err(StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: format!(
                            "object is {expected_size} bytes; bounded read supports at most {max_bytes} bytes"
                        ),
                    });
                }
                let meta = got.meta.clone();
                let capacity = usize::try_from(expected_size).map_err(|_| {
                    StorageError::Internal(format!(
                        "object size {expected_size} cannot be represented on this platform"
                    ))
                })?;
                let mut body = Vec::new();
                body.try_reserve_exact(capacity).map_err(|error| {
                    StorageError::Internal(format!(
                        "failed to reserve {expected_size} bytes for bounded object read: {error}"
                    ))
                })?;
                let mut stream = got.into_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| map_object_store_error(e, path.as_ref()))?;
                    let next_len = body.len().checked_add(chunk.len()).ok_or_else(|| {
                        StorageError::CorruptObject {
                            path: path.to_string(),
                            reason: "object body length overflowed while reading".to_owned(),
                        }
                    })?;
                    let next_size = u64::try_from(next_len).unwrap_or(u64::MAX);
                    if next_size > max_bytes {
                        return Err(StorageError::CorruptObject {
                            path: path.to_string(),
                            reason: format!(
                                "streamed body exceeds bounded read limit of {max_bytes} bytes"
                            ),
                        });
                    }
                    body.extend_from_slice(&chunk);
                }
                ensure_complete_body(&path, expected_size, body.len() as u64)?;
                self.record_read_bytes(body.len() as u64);
                Ok((Bytes::from(body), meta))
            }
        })
        .await
    }

    /// Reads one bounded object while bounding the complete transport attempt.
    pub async fn get_with_etag_bounded_with_timeout(
        &self,
        path: &Path,
        max_bytes: u64,
        timeout: Duration,
    ) -> Result<(Bytes, ETag)> {
        tokio::time::timeout(timeout, self.get_with_etag_bounded(path, max_bytes))
            .await
            .map_err(|_| StorageError::Io {
                source: std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("bounded object read exceeded {timeout:?}: {path}"),
                ),
            })?
    }

    /// Reads one exact provider object version and returns its metadata.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] when the path or requested version
    /// does not exist. Provider errors remain classified by the storage
    /// boundary and are retried according to this store's policy.
    pub async fn get_version(&self, path: &Path, version: &str) -> Result<(Bytes, ObjectMeta)> {
        retry(&self.retry, || {
            let path = path.clone();
            let version = version.to_owned();
            async move {
                self.record_read_request(StorageReadKind::GetVersion);
                let got = self
                    .read_inner_for(&path)
                    .get_opts(
                        &path,
                        GetOptions {
                            version: Some(version),
                            ..GetOptions::default()
                        },
                    )
                    .await
                    .map_err(|error| map_object_store_error(error, path.as_ref()))?;
                let meta = got.meta.clone();
                let body = got
                    .bytes()
                    .await
                    .map_err(|error| map_object_store_error(error, path.as_ref()))?;
                ensure_complete_body(&path, meta.size, body.len() as u64)?;
                self.record_read_bytes(body.len() as u64);
                Ok((body, meta))
            }
        })
        .await
    }

    /// Opens an object or one bounded range as a backpressured byte stream.
    ///
    /// Provider errors that occur after the response starts remain classified
    /// as [`StorageError`] values in the stream. Response ranges must match the
    /// request (clamped at EOF). Truncation and excess bytes produce
    /// [`StorageError::CorruptObject`]; consume through EOF to establish complete
    /// framing. Dropping the stream cancels the provider read.
    pub async fn get_stream(
        &self,
        path: &Path,
        range: Option<Range<u64>>,
    ) -> Result<(ObjectMeta, Range<u64>, StorageByteStream)> {
        let got = retry(&self.retry, || {
            self.open_read(path, range.clone(), StorageReadKind::Stream)
        })
        .await?;
        self.stream_response(path, range, got)
    }

    /// Reads a bounded range and its metadata from the same provider response.
    ///
    /// The range is clamped at EOF. Returns an error on inconsistent framing,
    /// including a short body. Callers requiring the exact range must also
    /// check the returned length against their expected size.
    pub async fn range_get_with_meta(
        &self,
        path: &Path,
        range: Range<u64>,
    ) -> Result<(Bytes, ObjectMeta)> {
        // A signed byte-only read cannot prove which object generation supplied
        // this range. Retry the entire buffered response before exposing bytes.
        retry(&self.retry, || async {
            let got = self
                .open_read(path, Some(range.clone()), StorageReadKind::Range)
                .await?;
            let (meta, actual, mut body) = self.stream_response(path, Some(range.clone()), got)?;
            let length = usize::try_from(actual.end - actual.start)
                .map_err(|_| StorageError::Internal("Range exceeds addressable memory".into()))?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| StorageError::Internal("Cannot allocate range buffer".into()))?;
            while let Some(chunk) = body.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok((Bytes::from(bytes), meta))
        })
        .await
    }

    async fn open_read(
        &self,
        path: &Path,
        range: Option<Range<u64>>,
        kind: StorageReadKind,
    ) -> Result<object_store::GetResult> {
        self.record_read_request(kind);
        self.read_inner_for(path)
            .get_opts(
                path,
                GetOptions {
                    range: range.map(GetRange::Bounded),
                    ..GetOptions::default()
                },
            )
            .await
            .map_err(|error| map_object_store_error(error, path.as_ref()))
    }

    fn stream_response(
        &self,
        path: &Path,
        range: Option<Range<u64>>,
        got: object_store::GetResult,
    ) -> Result<(ObjectMeta, Range<u64>, StorageByteStream)> {
        let meta = got.meta.clone();
        let expected_range = range
            .map(|range| GetRange::Bounded(range).as_range(meta.size))
            .transpose()
            .map_err(|error| StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!("provider accepted an invalid stream range: {error}"),
            })?
            .unwrap_or(0..meta.size);
        let result_range = got.range.clone();
        if result_range != expected_range {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "response range {result_range:?} does not match requested {expected_range:?}"
                ),
            });
        }
        let remaining = result_range.end - result_range.start;
        let observer = self.read_byte_observer.clone();
        // EOF is successful only after the declared range is consumed. Keep the
        // counter with the stream so partial reads never require whole-body buffering.
        let stream = futures_util::stream::try_unfold(
            (got.into_stream(), remaining, path.clone(), observer),
            |(mut stream, remaining, path, observer)| async move {
                let Some(chunk) = stream.next().await else {
                    return if remaining == 0 {
                        Ok(None)
                    } else {
                        Err(StorageError::CorruptObject {
                            path: path.to_string(),
                            reason: format!("response stream ended with {remaining} bytes missing"),
                        })
                    };
                };
                let bytes = chunk.map_err(|error| map_object_store_error(error, path.as_ref()))?;
                if let Some(observer) = &observer
                    && !bytes.is_empty()
                {
                    observer(bytes.len() as u64);
                }
                let remaining = remaining.checked_sub(bytes.len() as u64).ok_or_else(|| {
                    StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: "response stream exceeds declared range length".to_owned(),
                    }
                })?;
                Ok(Some((bytes, (stream, remaining, path, observer))))
            },
        )
        .boxed();
        Ok((meta, result_range, stream))
    }

    /// Stream `path` to a local filesystem destination.
    ///
    /// Unlike [`Self::get_with_etag`], this does not collect the full
    /// object body in memory. It is intended for large immutable blobs
    /// such as git packs that are immediately handed to a file-based
    /// verifier/indexer.
    pub async fn download_to_path(&self, path: &Path, dest: &std::path::Path) -> Result<u64> {
        self.download_to_path_bounded(path, dest, u64::MAX).await
    }

    /// Stream `path` to a local file while enforcing a maximum body size.
    ///
    /// The provider's advertised size is checked before creating the
    /// destination, and the streamed body is checked again so a changed or
    /// malformed response cannot fill the workspace beyond the caller's
    /// bound. Returned errors attempt to remove the partial file. Dropping this
    /// future bypasses that cleanup; the caller owns cancellation cleanup.
    pub async fn download_to_path_bounded(
        &self,
        path: &Path,
        dest: &std::path::Path,
        max_bytes: u64,
    ) -> Result<u64> {
        retry(&self.retry, || {
            let path = path.clone();
            let dest = dest.to_owned();
            async move {
                use futures_util::StreamExt;
                use tokio::io::AsyncWriteExt;

                let _ = tokio::fs::remove_file(&dest).await;
                let result = async {
                    let read_inner = self.read_inner_for(&path);
                    let got = read_inner
                        .get(&path)
                        .await
                        .map_err(|e| map_object_store_error(e, path.as_ref()))?;
                    if got.meta.size > max_bytes {
                        return Err(StorageError::CorruptObject {
                            path: path.as_ref().to_owned(),
                            reason: format!(
                                "object advertises {} bytes, bounded download allows {max_bytes}",
                                got.meta.size
                            ),
                        });
                    }
                    if got.range != (0..got.meta.size) {
                        return Err(StorageError::CorruptObject {
                            path: path.to_string(),
                            reason: "incomplete response range for full-object download".to_owned(),
                        });
                    }
                    let expected_size = got.meta.size;
                    let mut stream = got.into_stream();
                    let mut file = tokio::fs::File::create(&dest).await?;
                    let mut written = 0u64;

                    while let Some(chunk) = stream.next().await {
                        let chunk = chunk.map_err(|e| map_object_store_error(e, path.as_ref()))?;
                        let next = written.checked_add(chunk.len() as u64).ok_or_else(|| {
                            StorageError::CorruptObject {
                                path: path.as_ref().to_owned(),
                                reason: "streamed body size overflows u64".to_owned(),
                            }
                        })?;
                        if next > max_bytes {
                            return Err(StorageError::CorruptObject {
                                path: path.as_ref().to_owned(),
                                reason: format!(
                                    "streamed body exceeds bounded download limit of {max_bytes} bytes"
                                ),
                            });
                        }
                        if next > expected_size {
                            return Err(StorageError::CorruptObject {
                                path: path.to_string(),
                                reason: "response body exceeds declared object size".to_owned(),
                            });
                        }
                        file.write_all(&chunk).await?;
                        written = next;
                    }
                    file.flush().await?;
                    ensure_complete_body(&path, expected_size, written)?;
                    self.record_read_bytes(written);
                    Ok(written)
                }
                .await;
                if result.is_err() {
                    let _ = tokio::fs::remove_file(&dest).await;
                }
                result
            }
        })
        .await
    }

    /// Stream `path` into a blocking writer without collecting the full body.
    pub async fn stream_to_writer<W>(&self, path: &Path, writer: &mut W) -> Result<u64>
    where
        W: std::io::Write + ?Sized,
    {
        use futures_util::StreamExt;

        let read_inner = self.read_inner_for(path);
        let got = read_inner
            .get(path)
            .await
            .map_err(|e| map_object_store_error(e, path.as_ref()))?;
        let mut stream = got.into_stream();
        let mut written = 0u64;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| map_object_store_error(e, path.as_ref()))?;
            writer.write_all(&chunk)?;
            written = written.saturating_add(chunk.len() as u64);
        }
        writer.flush()?;
        self.record_read_bytes(written);
        Ok(written)
    }

    /// Reads `path` and verifies its Blake3 content hash matches `expected_hash`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CorruptObject`] when the computed hash
    /// differs from `expected_hash`. The retry layer treats
    /// `CorruptObject` as `FatalAfterOneRetry` so a single transient
    /// bit-flip on the wire gets one shot at self-healing before the
    /// error is surfaced.
    pub async fn verify(&self, path: &Path, expected_hash: &[u8; 32]) -> Result<Bytes> {
        self.verify_bounded(path, expected_hash, u64::MAX).await
    }

    /// Read and hash-verify an object without buffering more than `max_bytes`.
    ///
    /// Reject oversized metadata before polling the body; validate streamed
    /// length and content identity before returning. Integrity failures retain
    /// the same retry and error contract as [`Self::verify`].
    pub async fn verify_bounded(
        &self,
        path: &Path,
        expected_hash: &[u8; 32],
        max_bytes: u64,
    ) -> Result<Bytes> {
        self.verified_body(path, expected_hash, max_bytes)
            .await
            .map(|(bytes, _)| bytes)
    }

    // Readback and standalone verification share the corruption retry. Replay
    // only the GET: an acknowledged immutable PUT must not be repeated, and
    // its receipt must name the response whose bytes passed verification.
    async fn verified_body(
        &self,
        path: &Path,
        expected_hash: &[u8; 32],
        max_bytes: u64,
    ) -> Result<(Bytes, ETag)> {
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                let (bytes, identity) = self.get_with_etag_bounded(&path, max_bytes).await?;
                let actual = *blake3::hash(&bytes).as_bytes();
                if actual == *expected_hash {
                    Ok((bytes, identity))
                } else {
                    Err(StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: format!(
                            "expected blake3 {}, got {}",
                            hex_lower(expected_hash),
                            hex_lower(&actual)
                        ),
                    })
                }
            }
        })
        .await
    }

    /// Stream an immutable object and verify both its size and Blake3 identity.
    ///
    /// Unlike [`Self::verify`], this does not retain the body in memory and is
    /// suitable for existing multi-gigabyte packs and xorbs encountered by a
    /// resumable writer.
    pub async fn verify_size_and_hash(
        &self,
        path: &Path,
        expected_size: u64,
        expected_hash: &[u8; 32],
    ) -> Result<()> {
        retry(&self.retry, || async {
            let (meta, matches) =
                Self::streaming_meta_matches(&self.read_inner_for(path), path, expected_hash)
                    .await?;
            if meta.size != expected_size {
                return Err(StorageError::CorruptObject {
                    path: path.to_string(),
                    reason: format!("expected {expected_size} bytes, found {}", meta.size),
                });
            }
            if matches {
                Ok(())
            } else {
                Err(StorageError::CorruptObject {
                    path: path.to_string(),
                    reason: format!(
                        "Blake3 content hash did not match {}",
                        hex_lower(expected_hash)
                    ),
                })
            }
        })
        .await
    }

    /// Streams the physical destination selected for a write and verifies it.
    ///
    /// Protected pushes write beneath an unpublished staging prefix, so a
    /// canonical read cannot prove those bytes before publication.
    pub async fn verify_written_size_and_hash(
        &self,
        path: &Path,
        expected_size: u64,
        expected_hash: &[u8; 32],
    ) -> Result<()> {
        self.verify_written_size_and_hash_with_meta(path, expected_size, expected_hash)
            .await
            .map(|_| ())
    }

    /// Verifies the physical write destination and returns its bound metadata.
    pub async fn verify_written_size_and_hash_with_meta(
        &self,
        path: &Path,
        expected_size: u64,
        expected_hash: &[u8; 32],
    ) -> Result<ObjectMeta> {
        let (write_path, write_inner, _) = self.exact_write_target(path);
        retry(&self.retry, || async {
            let (meta, matches) =
                Self::streaming_meta_matches(&write_inner, &write_path, expected_hash).await?;
            if meta.size != expected_size {
                return Err(StorageError::CorruptObject {
                    path: write_path.to_string(),
                    reason: format!("expected {expected_size} bytes, found {}", meta.size),
                });
            }
            if matches {
                Ok(meta)
            } else {
                Err(StorageError::CorruptObject {
                    path: write_path.to_string(),
                    reason: format!(
                        "Blake3 content hash did not match {}",
                        hex_lower(expected_hash)
                    ),
                })
            }
        })
        .await
    }

    /// Fetches the metadata for `path` without reading its body.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `path` does not exist.
    pub async fn head(&self, path: &Path) -> Result<ObjectMeta> {
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                self.record_read_request(StorageReadKind::Head);
                self.read_inner_for(&path)
                    .head(&path)
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))
            }
        })
        .await
    }

    /// Reads the byte range `[range.start, range.end)` from `path`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `path` does not exist, or
    /// the backend's error if the range is unsatisfiable.
    pub async fn range_get(&self, path: &Path, range: Range<u64>) -> Result<Bytes> {
        if let Some(bytes) = self.retained_range(path, &range).await? {
            return Ok(bytes);
        }
        let large_range = range
            .end
            .checked_sub(range.start)
            .is_some_and(|length| length >= SIGNED_RANGE_GET_THRESHOLD_BYTES);
        if large_range && let Some(bytes) = self.try_signed_range_get(path, range.clone()).await? {
            return Ok(bytes);
        }
        retry(&self.retry, || {
            let path = path.clone();
            let range = range.clone();
            async move {
                self.record_read_request(StorageReadKind::Range);
                let bytes = self
                    .read_inner_for(&path)
                    .get_range(&path, range)
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))?;
                self.record_read_bytes(bytes.len() as u64);
                Ok(bytes)
            }
        })
        .await
    }

    fn can_read_signed(&self, path: &Path) -> bool {
        // Direct HTTP skips `inner`. Keep its routing, admission/cancellation,
        // and lifecycle observers authoritative even when a signer is attached later.
        self.signer.is_some()
            && self.read_routes.is_none()
            && !self.read_wrapped
            && self.pending.as_ref().is_none_or(|p| !p.may_hold(path))
    }

    async fn try_signed_range_get(&self, path: &Path, range: Range<u64>) -> Result<Option<Bytes>> {
        if !self.can_read_signed(path) {
            return Ok(None);
        }
        let url = self.signed_url(path, Duration::from_secs(300)).await?;
        let client = reqwest::Client::builder().build().map_err(|error| {
            StorageError::Internal(format!("signed object client failed: {error}"))
        })?;
        match self
            .download_signed_range(&client, &url, path.as_ref(), range)
            .await
        {
            Ok(bytes) => Ok(Some(bytes)),
            Err(StorageError::NotSupported { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Deletes `path`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::NotFound`] if `path` did not exist. Most
    /// callers can ignore that variant to keep deletes idempotent.
    pub async fn delete(&self, path: &Path) -> Result<()> {
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                self.inner
                    .delete(&path)
                    .await
                    .map_err(|e| map_object_store_error(e, path.as_ref()))
            }
        })
        .await
    }

    /// Copy `from` to `to`, replacing `to` if it already exists.
    pub async fn copy(&self, from: &Path, to: &Path) -> Result<()> {
        retry(&self.retry, || {
            let from = from.clone();
            let to = to.clone();
            async move {
                self.inner
                    .copy(&from, &to)
                    .await
                    .map_err(|e| map_object_store_error(e, to.as_ref()))
            }
        })
        .await
    }

    /// Copy `from` to `to` only when `to` does not already exist.
    pub async fn copy_if_not_exists(&self, from: &Path, to: &Path) -> Result<()> {
        retry(&self.retry, || async {
            // A completed create precondition check is definitive. Only the
            // caller can verify the winner. Retrying repeats the entire copy.
            match self.inner.copy_if_not_exists(from, to).await {
                Ok(()) => Ok(Ok(())),
                Err(error @ object_store::Error::AlreadyExists { .. }) => {
                    Ok(Err(map_object_store_error(error, to.as_ref())))
                }
                Err(error) => Err(map_object_store_error(error, to.as_ref())),
            }
        })
        .await?
    }

    /// Promotes an unreferenced staged object to a canonical content-addressed key.
    ///
    /// If the canonical key already contains the same content, this succeeds
    /// idempotently. If it contains different content, the repository is
    /// corrupt and the caller must not publish metadata that references it.
    pub async fn promote_staged_content_addressed_object(
        &self,
        staged: &Path,
        canonical: &Path,
        expected_hash: [u8; 32],
        expected_size: u64,
    ) -> Result<bool> {
        if self
            .canonical_matches(canonical, &expected_hash, expected_size)
            .await?
        {
            return Ok(false);
        }

        match self.copy_if_not_exists(staged, canonical).await {
            Ok(()) => {
                if self
                    .canonical_matches(canonical, &expected_hash, expected_size)
                    .await?
                {
                    Ok(true)
                } else {
                    Err(StorageError::CorruptObject {
                        path: canonical.to_string(),
                        reason: "promoted object content does not match expected hash".to_owned(),
                    })
                }
            }
            Err(StorageError::StateConflict { .. }) => {
                if self
                    .canonical_matches(canonical, &expected_hash, expected_size)
                    .await?
                {
                    Ok(false)
                } else {
                    Err(StorageError::CorruptObject {
                        path: canonical.to_string(),
                        reason: "canonical object exists with different content".to_owned(),
                    })
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn canonical_matches(
        &self,
        canonical: &Path,
        expected_hash: &[u8; 32],
        expected_size: u64,
    ) -> Result<bool> {
        retry(&self.retry, || async {
            match Self::streaming_meta_matches(
                &self.read_inner_for(canonical),
                canonical,
                expected_hash,
            )
            .await
            {
                Ok((meta, matches)) => Ok(meta.size == expected_size && matches),
                Err(StorageError::NotFound { .. }) => Ok(false),
                Err(e) => Err(e),
            }
        })
        .await
    }

    /// Begin a multipart upload for `path`.
    pub async fn create_multipart_upload(&self, path: &Path) -> Result<Box<dyn MultipartUpload>> {
        retry(&self.retry, || {
            let path = path.clone();
            async move {
                let (write_path, write_inner, _record_staged_write) =
                    self.exact_write_target(&path);
                write_inner
                    .put_multipart(&write_path)
                    .await
                    .map_err(|e| map_object_store_error(e, write_path.as_ref()))
            }
        })
        .await
    }

    /// Complete an upload begun by this store and record verified staging bytes.
    ///
    /// The caller must supply the size and Blake3 digest of the exact ordered
    /// parts. Failed completion retains the shared abort/error boundary and
    /// cannot add an object to the protected publication inventory.
    pub async fn complete_multipart_upload(
        &self,
        upload: &mut dyn MultipartUpload,
        path: &Path,
        size: u64,
        hash: &[u8; 32],
    ) -> Result<object_store::PutResult> {
        let (write_path, _, record) = self.exact_write_target(path);
        let result = crate::multipart::complete_upload_with_result(upload, &write_path).await?;
        if record {
            self.record_staged_write(path, &write_path, hash, size);
        }
        Ok(result)
    }

    /// Deletes every object under `prefix` and returns the number removed.
    ///
    /// Missing objects are ignored so concurrent or repeated cleanup stays
    /// idempotent.
    pub async fn delete_prefix(&self, prefix: &Path) -> Result<u64> {
        let mut deleted = 0;
        for meta in self.list_prefix(prefix).await? {
            match self.delete(&meta.location).await {
                Ok(()) => deleted += 1,
                Err(StorageError::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(deleted)
    }

    /// Lists object metadata under `prefix`.
    pub async fn list_prefix(&self, prefix: &Path) -> Result<Vec<ObjectMeta>> {
        let mut objects = Vec::new();
        let mut stream = self.list_stream(prefix);
        while let Some(item) = stream.next().await {
            objects.push(item?);
        }
        Ok(objects)
    }

    /// Streams object metadata below `prefix` without retaining the complete listing.
    ///
    /// The provider does not guarantee ordering. Callers must consume the stream to
    /// completion when they need a complete inventory and must not treat a prefix of
    /// the stream as a stable page.
    pub fn list_stream(&self, prefix: &Path) -> StorageObjectStream {
        let error_path = prefix.to_string();
        Box::pin(
            self.read_inner_for(prefix)
                .list(Some(prefix))
                .map(move |item| item.map_err(|error| map_object_store_error(error, &error_path))),
        )
    }

    /// Lists at most `limit` objects without buffering an unbounded prefix.
    ///
    /// Returns `None` when another object exists beyond the bound.
    pub async fn list_prefix_bounded(
        &self,
        prefix: &Path,
        limit: usize,
    ) -> Result<Option<Vec<ObjectMeta>>> {
        let mut objects = Vec::with_capacity(limit.min(1_024));
        let mut stream = self.list_stream(prefix);
        while let Some(item) = stream.next().await {
            let item = item?;
            if objects.len() == limit {
                return Ok(None);
            }
            objects.push(item);
        }
        Ok(Some(objects))
    }

    /// Upload `data` as a multipart object, retrying the *whole* upload
    /// on a transient part failure.
    ///
    /// Unlike the raw `ObjectStore::put_multipart`, this wraps a complete
    /// create → write-parts → finish attempt in [`retry`]. Each retry is a
    /// fresh multipart upload: the previous attempt is aborted first so no
    /// orphaned parts linger. This is the retry boundary that makes a single
    /// transient connect blip (the `error sending request` failure that
    /// otherwise aborts a push) retry instead of failing the whole ref.
    ///
    /// # Why the whole upload, not per-part
    ///
    /// `object_store`'s high-level [`MultipartUpload::put_part`] assigns
    /// `part_idx` by call order and increments an internal counter; it
    /// offers no way to re-pin an index on retry. Re-calling `put_part`
    /// for a failed part would upload to a *new* index and corrupt the
    /// `complete` sequence. So the safe, idempotent boundary is the entire
    /// upload: re-create and re-write every part from index 0. S3 completes
    /// with overwrite semantics, so a part re-sent at the same index
    /// replaces the stale copy from the aborted attempt.
    ///
    /// `cancel` is checked at part boundaries; cancellation surfaces as
    /// [`StorageError::Cancelled`] and aborts the in-flight attempt first.
    ///
    /// `on_part_done` is invoked with the byte count of each part that
    /// uploads successfully, so callers can drive a byte-granular progress
    /// bar while a single large object is in flight. Both callback modes use
    /// the same bounded part queue and abort-before-retry boundary.
    ///
    /// # Errors
    ///
    /// Transient errors (`NetworkTransient`, `Throttled`) retry under the
    /// store's [`RetryPolicy`]; the last error surfaces once the budget is
    /// exhausted. [`StorageError::Cancelled`] and other fatal classes propagate
    /// immediately — the retry layer never re-attempts them.
    pub async fn put_multipart_retry(
        &self,
        path: &Path,
        data: Bytes,
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<()> {
        if part_size == 0 {
            return Err(StorageError::Internal(
                "multipart part size must be greater than zero".to_owned(),
            ));
        }
        let expected_hash = *blake3::hash(&data).as_bytes();
        let size = data.len() as u64;
        let (write_path, write_inner, record_staged_write) = self.exact_write_target(path);

        // The closure passed to `retry` is `FnMut` and re-invoked per
        // attempt. We capture clones of the cheap handles (`Path`, `Bytes`
        // refcount bump, `CancellationToken` Arc handle) so each attempt is
        // independent. The `&dyn Fn` callback is shared (read-only), so it
        // is passed by reference into each attempt without `unsafe`.
        let result = retry(&self.retry, || {
            let path = write_path.clone();
            let data = data.clone();
            let cancel = cancel.clone();
            let inner = write_inner.clone();
            async move {
                Self::put_multipart_once(&inner, &path, &data, part_size, &cancel, on_part_done)
                    .await
            }
        })
        .await;
        if result.is_ok() && record_staged_write {
            self.record_staged_write(path, &write_path, &expected_hash, size);
        }
        result
    }

    /// Upload a local file as a multipart object, retrying the whole upload.
    ///
    /// This preserves [`Self::put_multipart_retry`]'s retry and abort
    /// boundary while avoiding a full in-memory `Bytes` body for payloads
    /// that already live on disk.
    pub async fn put_multipart_file_retry(
        &self,
        path: &Path,
        file_path: &std::path::Path,
        size: u64,
        expected_hash: [u8; 32],
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<()> {
        self.put_multipart_source_retry(
            path,
            Arc::new(LocalFileUploadSource {
                path: file_path.to_owned(),
            }),
            size,
            expected_hash,
            part_size,
            cancel,
            on_part_done,
        )
        .await
    }

    /// Upload a re-openable bounded source, retrying the whole multipart upload.
    ///
    /// This is the filesystem-neutral counterpart to
    /// [`Self::put_multipart_file_retry`]. It preserves the same hash, size,
    /// abort and retry boundary while allowing callers with an injected
    /// filesystem to supply ranges without materializing the complete object.
    pub async fn put_multipart_source_retry(
        &self,
        path: &Path,
        source: Arc<dyn MultipartUploadSource>,
        size: u64,
        expected_hash: [u8; 32],
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<()> {
        if part_size == 0 {
            return Err(StorageError::Internal(
                "multipart part size must be greater than zero".to_owned(),
            ));
        }
        let (write_path, write_inner, record_staged_write) = self.exact_write_target(path);

        let result = retry(&self.retry, || {
            let path = write_path.clone();
            let source = Arc::clone(&source);
            let cancel = cancel.clone();
            let inner = write_inner.clone();
            async move {
                Self::put_multipart_source_once(
                    &inner,
                    &path,
                    source,
                    size,
                    expected_hash,
                    part_size,
                    &cancel,
                    on_part_done,
                )
                .await
            }
        })
        .await;
        if result.is_ok() && record_staged_write {
            self.record_staged_write(path, &write_path, &expected_hash, size);
        }
        result
    }

    /// Uploads a content-addressed file with exclusive, durable part resume.
    ///
    /// The source is fully size/hash-verified before a provider session is
    /// claimed. An active owner is waited out rather than bypassed, every part
    /// mutation renews and checks the lease, and the completed remote body is
    /// streamed back through Blake3 verification before the journal row is
    /// removed.
    #[allow(clippy::too_many_arguments)]
    pub async fn put_multipart_file_resumable(
        &self,
        path: &Path,
        file_path: &std::path::Path,
        size: u64,
        expected_hash: [u8; 32],
        payload_hash: &[u8],
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
        journal: Option<&dyn crate::multipart::MultipartJournal>,
    ) -> Result<crate::multipart::ResumableUploadOutcome> {
        if part_size == 0 {
            return Err(StorageError::Internal(
                "multipart part size must be greater than zero".to_owned(),
            ));
        }
        Self::verify_local_file(file_path, size, &expected_hash, cancel).await?;
        if self.canonical_matches(path, &expected_hash, size).await? {
            return Ok(crate::multipart::ResumableUploadOutcome::AlreadyPresent);
        }

        let (Some(multipart), Some(journal), Some(target)) = (
            self.multipart.as_ref(),
            journal,
            self.multipart_target(path),
        ) else {
            self.put_multipart_file_retry(
                path,
                file_path,
                size,
                expected_hash,
                part_size,
                cancel,
                on_part_done,
            )
            .await?;
            self.verify_written_size_and_hash(path, size, &expected_hash)
                .await?;
            return Ok(crate::multipart::ResumableUploadOutcome::Uploaded);
        };

        let owner_token = random_owner_token();
        let mut repair_attempt = 0_u8;
        let mut credited_parts = HashSet::new();
        loop {
            if cancel.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            let claim = loop {
                match journal_call(
                    "claim",
                    journal
                        .claim(
                            &target,
                            payload_hash,
                            &expected_hash,
                            size,
                            part_size,
                            &owner_token,
                            unix_now(),
                            MULTIPART_LEASE_DURATION,
                        )
                        .await,
                )? {
                    crate::multipart::JournalClaimOutcome::Acquired(claim) => break claim,
                    crate::multipart::JournalClaimOutcome::Busy => {
                        tokio::select! {
                            () = tokio::time::sleep(MULTIPART_CLAIM_POLL) => {}
                            () = cancel.cancelled() => return Err(StorageError::Cancelled),
                        }
                    }
                }
            };

            let canonical_matches = await_with_heartbeat(
                journal,
                &claim.lease,
                cancel,
                self.canonical_matches(path, &expected_hash, size),
            )
            .await?;
            let canonical_matches = match canonical_matches {
                Ok(matches) => matches,
                Err(error) => {
                    release_journal(journal, &claim.lease).await;
                    return Err(error);
                }
            };
            if canonical_matches {
                let provider_state_released = match claim.upload_id.as_deref() {
                    Some(upload_id) => match await_with_heartbeat(
                        journal,
                        &claim.lease,
                        cancel,
                        self.abort_explicit_multipart(path, upload_id),
                    )
                    .await?
                    {
                        Ok(()) => true,
                        Err(error) => {
                            tracing::warn!(
                                path = %path,
                                error = %error,
                                "canonical object is complete but stale multipart cleanup failed"
                            );
                            false
                        }
                    },
                    None => true,
                };
                if provider_state_released {
                    require_journal_owner(
                        path,
                        "complete already-present upload",
                        journal.complete_owned(&claim.lease, unix_now()).await,
                    )?;
                } else {
                    release_journal(journal, &claim.lease).await;
                }
                return Ok(crate::multipart::ResumableUploadOutcome::AlreadyPresent);
            }

            let plan_matches = claim.payload_hash == payload_hash
                && claim.expected_hash == expected_hash
                && crate::multipart::compatible_parts(&claim, size, part_size).is_some()
                && (claim.upload_id.is_some() || claim.parts.is_empty());
            let mut claim = claim;
            if !plan_matches {
                if let Some(upload_id) = claim.upload_id.as_deref()
                    && let Err(error) = await_with_heartbeat(
                        journal,
                        &claim.lease,
                        cancel,
                        self.abort_explicit_multipart(path, upload_id),
                    )
                    .await?
                {
                    release_journal(journal, &claim.lease).await;
                    return Err(error);
                }
                require_journal_owner(
                    path,
                    "reset",
                    journal
                        .reset_owned(
                            &claim.lease,
                            payload_hash,
                            &expected_hash,
                            size,
                            part_size,
                            unix_now(),
                            MULTIPART_LEASE_DURATION,
                        )
                        .await,
                )?;
                claim.upload_id = None;
                claim.payload_hash = payload_hash.to_vec();
                claim.expected_hash = expected_hash;
                claim.size = size;
                claim.part_size = part_size;
                claim.parts.clear();
            }

            let resumed = claim.upload_id.is_some();
            let upload_id = match claim.upload_id.clone() {
                Some(upload_id) => upload_id,
                None => {
                    let created = await_with_heartbeat(
                        journal,
                        &claim.lease,
                        cancel,
                        multipart.create_multipart(path),
                    )
                    .await?;
                    let upload_id = match created {
                        Ok(upload_id) => upload_id,
                        Err(error) => {
                            release_journal(journal, &claim.lease).await;
                            return Err(map_object_store_error(error, path.as_ref()));
                        }
                    };
                    if let Err(error) = require_journal_owner(
                        path,
                        "bind upload",
                        journal
                            .bind_upload(
                                &claim.lease,
                                upload_id.as_ref(),
                                unix_now(),
                                MULTIPART_LEASE_DURATION,
                            )
                            .await,
                    ) {
                        if let Err(abort_error) = self
                            .abort_explicit_multipart(path, upload_id.as_ref())
                            .await
                        {
                            tracing::warn!(
                                path = %path,
                                error = %abort_error,
                                "failed to abort multipart session after journal bind failure"
                            );
                        }
                        release_journal(journal, &claim.lease).await;
                        return Err(error);
                    }
                    upload_id.to_string()
                }
            };

            let slots =
                crate::multipart::compatible_parts(&claim, size, part_size).ok_or_else(|| {
                    StorageError::Internal("multipart plan changed after reset".into())
                })?;
            let uploaded = await_with_heartbeat(
                journal,
                &claim.lease,
                cancel,
                self.upload_missing_parts(
                    multipart,
                    journal,
                    &claim.lease,
                    path,
                    file_path,
                    size,
                    expected_hash,
                    part_size,
                    &upload_id,
                    slots,
                    &mut credited_parts,
                    cancel,
                    on_part_done,
                ),
            )
            .await?;
            match uploaded {
                Ok(parts) => {
                    let provider_parts = parts
                        .iter()
                        .map(|part| object_store::multipart::PartId {
                            content_id: part.content_id.clone(),
                        })
                        .collect();
                    let completed = await_with_heartbeat(
                        journal,
                        &claim.lease,
                        cancel,
                        multipart.complete_multipart(
                            path,
                            &object_store::MultipartId::from(upload_id.as_str()),
                            provider_parts,
                        ),
                    )
                    .await?;
                    if let Err(provider_error) = completed {
                        if await_with_heartbeat(
                            journal,
                            &claim.lease,
                            cancel,
                            self.verify_size_and_hash(path, size, &expected_hash),
                        )
                        .await?
                        .is_ok()
                        {
                            require_journal_owner(
                                path,
                                "complete after uncertain provider response",
                                journal.complete_owned(&claim.lease, unix_now()).await,
                            )?;
                            return Ok(if resumed {
                                crate::multipart::ResumableUploadOutcome::Resumed
                            } else {
                                crate::multipart::ResumableUploadOutcome::Uploaded
                            });
                        }
                        if matches!(provider_error, object_store::Error::NotFound { .. }) {
                            require_journal_owner(
                                path,
                                "drop missing provider session",
                                journal.abandon_owned(&claim.lease, unix_now()).await,
                            )?;
                            if repair_attempt == 0 {
                                repair_attempt += 1;
                                continue;
                            }
                        } else {
                            release_journal(journal, &claim.lease).await;
                        }
                        return Err(map_object_store_error(provider_error, path.as_ref()));
                    }

                    match await_with_heartbeat(
                        journal,
                        &claim.lease,
                        cancel,
                        self.verify_size_and_hash(path, size, &expected_hash),
                    )
                    .await?
                    {
                        Ok(()) => {
                            require_journal_owner(
                                path,
                                "complete",
                                journal.complete_owned(&claim.lease, unix_now()).await,
                            )?;
                            return Ok(if resumed {
                                crate::multipart::ResumableUploadOutcome::Resumed
                            } else {
                                crate::multipart::ResumableUploadOutcome::Uploaded
                            });
                        }
                        Err(error) => {
                            require_journal_owner(
                                path,
                                "drop corrupt completed session",
                                journal.abandon_owned(&claim.lease, unix_now()).await,
                            )?;
                            if repair_attempt == 0 {
                                repair_attempt += 1;
                                continue;
                            }
                            return Err(error);
                        }
                    }
                }
                Err(error) => {
                    if matches!(error, StorageError::NotFound { .. }) {
                        // Providers return NotFound when a recorded upload ID
                        // was expired or externally aborted. Drop that exact
                        // owned row so it cannot trap every future retry.
                        require_journal_owner(
                            path,
                            "drop missing provider session",
                            journal.abandon_owned(&claim.lease, unix_now()).await,
                        )?;
                        if repair_attempt == 0 {
                            repair_attempt += 1;
                            continue;
                        }
                        return Err(error);
                    }
                    if matches!(
                        error,
                        StorageError::CorruptObject { .. } | StorageError::Io { .. }
                    ) {
                        match await_with_heartbeat(
                            journal,
                            &claim.lease,
                            cancel,
                            self.abort_explicit_multipart(path, &upload_id),
                        )
                        .await?
                        {
                            Ok(()) => require_journal_owner(
                                path,
                                "abandon changed local source",
                                journal.abandon_owned(&claim.lease, unix_now()).await,
                            )?,
                            Err(abort_error) => {
                                release_journal(journal, &claim.lease).await;
                                tracing::warn!(
                                    path = %path,
                                    error = %abort_error,
                                    "failed to abort multipart session after local source changed"
                                );
                            }
                        }
                        return Err(error);
                    }
                    release_journal(journal, &claim.lease).await;
                    return Err(error);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_missing_parts(
        &self,
        multipart: &Arc<dyn object_store::multipart::MultipartStore>,
        journal: &dyn crate::multipart::MultipartJournal,
        lease: &crate::multipart::JournalLease,
        path: &Path,
        file_path: &std::path::Path,
        size: u64,
        expected_hash: [u8; 32],
        part_size: usize,
        upload_id: &str,
        mut slots: Vec<Option<crate::multipart::JournalPart>>,
        credited_parts: &mut HashSet<usize>,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<Vec<crate::multipart::JournalPart>> {
        use futures_util::stream::{FuturesUnordered, StreamExt};

        const IN_FLIGHT_PARTS: usize = 4;

        let mut file = tokio::fs::File::open(file_path).await?;
        let mut hasher = blake3::Hasher::new();
        let mut remaining = size;
        let mut part_idx = 0_usize;
        let mut pending = FuturesUnordered::new();
        while remaining > 0 {
            if cancel.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            while pending.len() >= IN_FLIGHT_PARTS {
                let completed = pending.next().await;
                let (idx, bytes, result) = completed.ok_or_else(|| {
                    StorageError::Internal("multipart part queue ended while non-empty".into())
                })?;
                let provider_part: object_store::multipart::PartId = result?;
                let part = crate::multipart::JournalPart {
                    part_idx: idx,
                    content_id: provider_part.content_id,
                    size: bytes,
                };
                require_journal_owner(
                    path,
                    "record part",
                    journal
                        .record_part(lease, &part, unix_now(), MULTIPART_LEASE_DURATION)
                        .await,
                )?;
                if let Some(callback) = on_part_done
                    && credited_parts.insert(idx)
                {
                    callback(bytes);
                }
                slots[idx] = Some(part);
            }

            let want = remaining.min(part_size as u64) as usize;
            let mut buffer = vec![0_u8; want];
            file.read_exact(&mut buffer).await?;
            hasher.update(&buffer);
            if let Some(part) = &slots[part_idx] {
                if let Some(callback) = on_part_done
                    && credited_parts.insert(part_idx)
                {
                    callback(part.size);
                }
            } else {
                let multipart = Arc::clone(multipart);
                let retry_policy = self.retry;
                let path = path.clone();
                let upload_id = object_store::MultipartId::from(upload_id);
                let payload = upload_payload(Bytes::from(buffer));
                let bytes = want as u64;
                pending.push(async move {
                    let result = retry(&retry_policy, || {
                        let multipart = Arc::clone(&multipart);
                        let path = path.clone();
                        let upload_id = upload_id.clone();
                        let payload = payload.clone();
                        async move {
                            multipart
                                .put_part(&path, &upload_id, part_idx, payload)
                                .await
                                .map_err(|error| map_object_store_error(error, path.as_ref()))
                        }
                    })
                    .await;
                    (part_idx, bytes, result)
                });
            }
            remaining -= want as u64;
            part_idx += 1;
        }

        while !pending.is_empty() {
            let completed = pending.next().await;
            let (idx, bytes, result) = completed.ok_or_else(|| {
                StorageError::Internal("multipart part queue ended while non-empty".into())
            })?;
            let provider_part: object_store::multipart::PartId = result?;
            let part = crate::multipart::JournalPart {
                part_idx: idx,
                content_id: provider_part.content_id,
                size: bytes,
            };
            require_journal_owner(
                path,
                "record part",
                journal
                    .record_part(lease, &part, unix_now(), MULTIPART_LEASE_DURATION)
                    .await,
            )?;
            if let Some(callback) = on_part_done
                && credited_parts.insert(idx)
            {
                callback(bytes);
            }
            slots[idx] = Some(part);
        }

        let actual_hash = *hasher.finalize().as_bytes();
        if actual_hash != expected_hash {
            return Err(StorageError::CorruptObject {
                path: file_path.display().to_string(),
                reason: format!(
                    "local blake3 hash {} does not match expected {}",
                    hex_lower(&actual_hash),
                    hex_lower(&expected_hash)
                ),
            });
        }
        if file.metadata().await?.len() != size {
            return Err(StorageError::CorruptObject {
                path: file_path.display().to_string(),
                reason: "local file size changed during multipart upload".to_owned(),
            });
        }
        slots
            .into_iter()
            .enumerate()
            .map(|(idx, part)| {
                part.ok_or_else(|| {
                    StorageError::Internal(format!(
                        "multipart plan is missing completed part {idx}"
                    ))
                })
            })
            .collect()
    }

    async fn verify_local_file(
        file_path: &std::path::Path,
        size: u64,
        expected_hash: &[u8; 32],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        let mut file = tokio::fs::File::open(file_path).await?;
        let actual_size = file.metadata().await?.len();
        if actual_size != size {
            return Err(StorageError::CorruptObject {
                path: file_path.display().to_string(),
                reason: format!("local file has {actual_size} bytes; upload expects {size}"),
            });
        }
        let mut remaining = size;
        let mut buffer = vec![0_u8; 1024 * 1024];
        let mut hasher = blake3::Hasher::new();
        while remaining > 0 {
            if cancel.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
            let want = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..want]).await?;
            hasher.update(&buffer[..want]);
            remaining -= want as u64;
        }
        let actual_hash = *hasher.finalize().as_bytes();
        if actual_hash != *expected_hash {
            return Err(StorageError::CorruptObject {
                path: file_path.display().to_string(),
                reason: format!(
                    "local blake3 hash {} does not match expected {}",
                    hex_lower(&actual_hash),
                    hex_lower(expected_hash)
                ),
            });
        }
        Ok(())
    }

    #[must_use]
    pub fn multipart_target(&self, path: &Path) -> Option<crate::multipart::MultipartTarget> {
        if self.multipart.is_none() || self.staging_writes.is_some() {
            return None;
        }
        let identity = self.multipart_identity.as_ref()?;
        let provider = match identity.cloud {
            crate::identity::StorageProviderKind::S3 => "s3",
            crate::identity::StorageProviderKind::Gcs => "gcs",
            crate::identity::StorageProviderKind::Azure => "azure",
            crate::identity::StorageProviderKind::Local => "local",
        };
        Some(crate::multipart::MultipartTarget {
            provider: provider.to_owned(),
            host: identity.host.clone(),
            container: identity.container.clone(),
            key: path.to_string(),
        })
    }

    pub async fn abort_explicit_multipart(&self, path: &Path, upload_id: &str) -> Result<()> {
        let multipart = self
            .multipart
            .as_ref()
            .ok_or_else(|| StorageError::NotSupported {
                source: object_store::Error::NotSupported {
                    source: "store has no stable multipart upload-id API".into(),
                },
            })?;
        retry(&self.retry, || async {
            match multipart
                .abort_multipart(path, &object_store::MultipartId::from(upload_id))
                .await
            {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
                Err(error) => Err(map_object_store_error(error, path.as_ref())),
            }
        })
        .await
    }

    // One queue owns part ordering and cleanup in both callback modes; choosing
    // progress reporting must not change the remote upload's failure lifecycle.
    async fn put_multipart_once(
        inner: &Arc<dyn ObjectStore>,
        path: &Path,
        data: &[u8],
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<()> {
        use futures_util::stream::{FuturesUnordered, StreamExt};

        const IN_FLIGHT_PARTS: usize = 4;

        let mut upload = inner
            .put_multipart(path)
            .await
            .map_err(|e| map_object_store_error(e, path.as_ref()))?;

        // On any error path below we abort the upload before returning so
        // partially-uploaded parts don't linger until a lifecycle rule or
        // `fsck --repair` reclaims them.
        let abort_on = |mut upload: Box<dyn object_store::MultipartUpload>| async move {
            if let Err(e) = upload.abort().await {
                tracing::warn!(
                    path = %path,
                    error = %e,
                    "failed to abort multipart upload",
                );
            }
        };

        let mut pending = FuturesUnordered::new();
        for chunk in data.chunks(part_size) {
            if cancel.is_cancelled() {
                abort_on(upload).await;
                return Err(StorageError::Cancelled);
            }
            if pending.len() >= IN_FLIGHT_PARTS {
                match pending.next().await {
                    Some((Ok(()), bytes)) => {
                        if let Some(cb) = on_part_done {
                            cb(bytes);
                        }
                    }
                    Some((Err(e), _)) => {
                        abort_on(upload).await;
                        return Err(map_object_store_error(e, path.as_ref()));
                    }
                    None => {
                        abort_on(upload).await;
                        return Err(StorageError::Internal(
                            "multipart progress queue ended while non-empty".to_owned(),
                        ));
                    }
                }
            }
            let bytes = chunk.len() as u64;
            let payload = upload_payload(Bytes::copy_from_slice(chunk));
            let fut = upload.put_part(payload);
            pending.push(async move { (fut.await, bytes) });
        }

        while let Some((res, bytes)) = pending.next().await {
            match res {
                Ok(()) => {
                    if let Some(cb) = on_part_done {
                        cb(bytes);
                    }
                }
                Err(e) => {
                    abort_on(upload).await;
                    return Err(map_object_store_error(e, path.as_ref()));
                }
            }
        }

        if cancel.is_cancelled() {
            abort_on(upload).await;
            return Err(StorageError::Cancelled);
        }

        crate::multipart::complete_upload(&mut *upload, path).await
    }

    async fn put_multipart_source_once(
        inner: &Arc<dyn ObjectStore>,
        path: &Path,
        source: Arc<dyn MultipartUploadSource>,
        size: u64,
        expected_hash: [u8; 32],
        part_size: usize,
        cancel: &tokio_util::sync::CancellationToken,
        on_part_done: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<()> {
        use futures_util::stream::{FuturesUnordered, StreamExt};

        const IN_FLIGHT_PARTS: usize = 4;

        let abort_on = |mut upload: Box<dyn object_store::MultipartUpload>| async move {
            if let Err(e) = upload.abort().await {
                tracing::warn!(
                    path = %path,
                    error = %e,
                    "failed to abort multipart file upload",
                );
            }
        };

        let actual_size = source.byte_len().await?;
        if actual_size != size {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!("multipart source has {actual_size} bytes; upload expects {size}"),
            });
        }
        let mut upload = inner
            .put_multipart(path)
            .await
            .map_err(|e| map_object_store_error(e, path.as_ref()))?;
        let mut hasher = blake3::Hasher::new();
        let mut remaining = size;
        let mut offset = 0_u64;
        let mut pending = FuturesUnordered::new();
        while remaining > 0 {
            if cancel.is_cancelled() {
                abort_on(upload).await;
                return Err(StorageError::Cancelled);
            }
            if pending.len() >= IN_FLIGHT_PARTS {
                match pending.next().await {
                    Some((Ok(()), bytes)) => {
                        if let Some(cb) = on_part_done {
                            cb(bytes);
                        }
                    }
                    Some((Err(e), _)) => {
                        abort_on(upload).await;
                        return Err(map_object_store_error(e, path.as_ref()));
                    }
                    None => {
                        abort_on(upload).await;
                        return Err(StorageError::Internal(
                            "multipart file progress queue ended while non-empty".to_owned(),
                        ));
                    }
                }
            }

            let want = std::cmp::min(part_size as u64, remaining) as usize;
            let bytes = match source.read_exact(offset, want).await {
                Ok(bytes) if bytes.len() == want => bytes,
                Ok(bytes) => {
                    abort_on(upload).await;
                    return Err(StorageError::CorruptObject {
                        path: path.to_string(),
                        reason: format!(
                            "multipart source returned {} bytes for a {want}-byte range",
                            bytes.len()
                        ),
                    });
                }
                Err(error) => {
                    abort_on(upload).await;
                    return Err(error);
                }
            };
            hasher.update(&bytes);
            remaining -= want as u64;
            offset += want as u64;

            let byte_count = want as u64;
            let payload = upload_payload(bytes);
            let fut = upload.put_part(payload);
            pending.push(async move { (fut.await, byte_count) });
        }

        while let Some((res, bytes)) = pending.next().await {
            match res {
                Ok(()) => {
                    if let Some(cb) = on_part_done {
                        cb(bytes);
                    }
                }
                Err(e) => {
                    abort_on(upload).await;
                    return Err(map_object_store_error(e, path.as_ref()));
                }
            }
        }

        let actual_hash = *hasher.finalize().as_bytes();
        if actual_hash != expected_hash {
            abort_on(upload).await;
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "multipart source blake3 hash {} does not match expected {}",
                    hex_lower(&actual_hash),
                    hex_lower(&expected_hash)
                ),
            });
        }
        let final_size = match source.byte_len().await {
            Ok(size) => size,
            Err(error) => {
                abort_on(upload).await;
                return Err(error);
            }
        };
        if final_size != size {
            abort_on(upload).await;
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!(
                    "multipart source changed during upload: expected {size} bytes, found {final_size}"
                ),
            });
        }

        if cancel.is_cancelled() {
            abort_on(upload).await;
            return Err(StorageError::Cancelled);
        }

        crate::multipart::complete_upload(&mut *upload, path).await
    }

    /// Generate a presigned HTTPS URL for a GET of `path`, valid for
    /// `expires_in`.
    ///
    /// Works only for backends whose concrete `ObjectStore` impl also
    /// implements [`object_store::signer::Signer`] — today that's
    /// [`object_store::aws::AmazonS3`]. Other backends surface a
    /// [`StorageError::Internal`] carrying a "presign unsupported for
    /// this backend" marker; callers that present a user-facing
    /// "copy download link" action should pre-check via
    /// [`Self::bucket_identity`] and avoid calling this on non-S3
    /// stores, or catch the error and fall back to a regular
    /// download.
    ///
    /// # Expiry
    ///
    /// `expires_in` is handed to the underlying signer verbatim. S3
    /// caps signed URLs at 7 days; passing a longer `expires_in` on
    /// S3 yields a signer error rather than a silently-clamped URL.
    ///
    /// # Why this lives on `Store`
    ///
    /// The downcast to `AmazonS3` needs concrete-type visibility that
    /// higher-level callers should not have; otherwise they would link
    /// backend-specific signing and transport stacks directly. Keeping
    /// the helper here lets callers request a signed URL without caring
    /// about backend-specific plumbing.
    ///
    /// # Errors
    ///
    /// - [`StorageError::Internal`] when the backing `ObjectStore`
    ///   is not an S3 impl (the `Signer` trait isn't implemented).
    /// - [`StorageError::Internal`] for signer failures (credential
    ///   auth service failure, bogus `expires_in`, transport error while
    ///   computing the signature).
    ///
    /// # Example
    ///
    /// ```ignore
    /// use std::time::Duration;
    /// use object_store::path::Path;
    /// let url = store
    ///     .signed_url(&Path::from("repo/objects/artifact.bin"), Duration::from_secs(3600))
    ///     .await?;
    /// // `url` is a direct HTTPS download link valid for 1 hour.
    /// ```
    pub async fn signed_url(
        &self,
        path: &Path,
        expires_in: std::time::Duration,
    ) -> Result<url::Url> {
        let signer = self.signer.as_ref().ok_or_else(|| {
            StorageError::Internal(
                "presign unsupported for this backend — \
                 only S3-compatible stores can sign URLs today"
                    .to_owned(),
            )
        })?;

        signer
            .signed_url(reqwest::Method::GET, path, expires_in)
            .await
            .map_err(|e| StorageError::Internal(format!("signed_url failed: {e}")))
    }

    /// Download two authenticated ranges from one immutable S3 object.
    ///
    /// The pack range is split into bounded parallel requests and written at
    /// its exact local offsets; the second range is returned in memory for
    /// sidecar slicing. The consumed ranges are checked for exact lengths and
    /// the pack bytes are hashed after reassembly. Bytes outside those ranges
    /// are deliberately not downloaded: the source path and range commitments
    /// are already authenticated by the layered checkpoint.
    ///
    /// Returns `Ok(None)` when signing is unavailable or reads require routing,
    /// admission, or lifecycle observation through the object-store wrapper.
    /// Token cancellation interrupts network waits and retries, then drains all
    /// file writes before returning. The caller owns the private destination
    /// and must await completion before removing it; dropping the future is not a drain.
    pub async fn try_download_signed_ranges_to_path(
        &self,
        path: &Path,
        destination: &std::path::Path,
        expected_size: u64,
        expected_hash: &str,
        write_range: std::ops::Range<u64>,
        capture_range: std::ops::Range<u64>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<(Bytes, blake3::Hash)>> {
        if !self.can_read_signed(path) {
            return Ok(None);
        }
        let _expected_source_hash =
            blake3::Hash::from_hex(expected_hash).map_err(|error| StorageError::CorruptObject {
                path: path.to_string(),
                reason: format!("invalid expected source hash: {error}"),
            })?;
        if write_range.start == write_range.end
            || capture_range.start == capture_range.end
            || write_range.end > expected_size
            || write_range.start > write_range.end
            || capture_range.end > expected_size
            || capture_range.start > capture_range.end
        {
            return Err(StorageError::CorruptObject {
                path: path.to_string(),
                reason: "signed source extraction range is outside the source".to_owned(),
            });
        }
        let url = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(StorageError::Cancelled),
            result = self.signed_url(path, Duration::from_secs(300)) => result?,
        };
        let client = reqwest::Client::builder().build().map_err(|error| {
            StorageError::Internal(format!("signed object client failed: {error}"))
        })?;
        let destination = destination.to_owned();
        let path_text = path.to_string();
        let pack_length = write_range.end - write_range.start;
        let coalesce_capture = capture_range.start == write_range.end;
        let download_end = if coalesce_capture {
            capture_range.end
        } else {
            write_range.end
        };
        let download_length = download_end - write_range.start;
        let mut downloaded_pack_hash = None;
        let captured = if coalesce_capture {
            // Pack and sidecar bytes are contiguous in the immutable source.
            // One sequential read avoids making a local RustFS disk service
            // several large competing range requests for the same object.
            let combined_range = write_range.start..download_end;
            let mut output = tokio::fs::File::create(&destination).await?;
            output.set_len(download_length).await?;
            output.flush().await?;
            drop(output);
            let target = SignedFileTarget {
                path: &destination,
                offset: 0,
                hash_length: pack_length,
            };
            downloaded_pack_hash = Some(
                self.download_signed_range_to_path_with_hash(
                    &client,
                    &url,
                    &path_text,
                    target,
                    combined_range,
                    cancel,
                )
                .await?,
            );
            let capture_length = capture_range.end - capture_range.start;
            let mut input = tokio::fs::File::open(&destination).await?;
            input
                .seek(std::io::SeekFrom::Start(
                    capture_range.start - write_range.start,
                ))
                .await?;
            let mut captured = vec![
                0_u8;
                usize::try_from(capture_length).map_err(|_| {
                    StorageError::CorruptObject {
                        path: path_text.clone(),
                        reason: "signed sidecar range is too large to capture".to_owned(),
                    }
                })?
            ];
            input.read_exact(&mut captured).await?;
            let mut output = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&destination)
                .await?;
            output.set_len(pack_length).await?;
            output.flush().await?;
            Bytes::from(captured)
        } else {
            let mut pack_ranges = Vec::new();
            let mut start = write_range.start;
            while start < write_range.end {
                let end = start
                    .saturating_add(SIGNED_RANGE_CHUNK_BYTES)
                    .min(write_range.end);
                pack_ranges.push(start..end);
                start = end;
            }
            let mut output = tokio::fs::File::create(&destination).await?;
            output.set_len(pack_length).await?;
            output.flush().await?;
            drop(output);
            let downloads_cancel = cancel.child_token();
            let pack_downloads = async {
                let mut downloads =
                    futures_util::stream::iter(pack_ranges.into_iter().map(|range| {
                        let client = client.clone();
                        let url = url.clone();
                        let destination = destination.clone();
                        let path_text = path_text.clone();
                        let downloads_cancel = downloads_cancel.clone();
                        async move {
                            let offset = range.start - write_range.start;
                            let target = SignedFileTarget {
                                path: &destination,
                                offset,
                                hash_length: 0,
                            };
                            self.download_signed_range_to_path_with_hash(
                                &client,
                                &url,
                                &path_text,
                                target,
                                range,
                                &downloads_cancel,
                            )
                            .await
                            .map(|_| ())
                        }
                    }))
                    .buffer_unordered(SIGNED_RANGE_READ_CONCURRENCY);
                let mut failure = None;
                while let Some(result) = downloads.next().await {
                    if let Err(error) = result {
                        if failure.is_none() {
                            failure = Some(error);
                        }
                        downloads_cancel.cancel();
                    }
                }
                failure.map_or(Ok(()), Err)
            };
            let capture = async {
                let result = tokio::select! {
                    biased;
                    () = downloads_cancel.cancelled() => Err(StorageError::Cancelled),
                    result = self.download_signed_range(&client, &url, &path_text, capture_range.clone()) => result,
                };
                if result.is_err() {
                    downloads_cancel.cancel();
                }
                result
            };
            // A failed sibling signals cancellation, then all file writers drain.
            // try_join would drop in-flight writes before their caller removes staging.
            let (captured, downloaded) = tokio::join!(capture, pack_downloads);
            if let Err(error) = downloaded {
                if !matches!(error, StorageError::Cancelled) {
                    return Err(error);
                }
                captured?;
                return Err(error);
            }
            captured?
        };

        if captured.len() as u64 != capture_range.end - capture_range.start {
            return Err(StorageError::CorruptObject {
                path: path_text,
                reason: "signed range body failed its authenticated lengths".to_owned(),
            });
        }
        let pack_hash = if let Some(hash) = downloaded_pack_hash {
            hash
        } else {
            let mut input = tokio::fs::File::open(&destination).await?;
            let mut hasher = blake3::Hasher::new();
            let mut buffer = vec![0_u8; 1024 * 1024];
            let mut size = 0_u64;
            loop {
                if cancel.is_cancelled() {
                    return Err(StorageError::Cancelled);
                }
                let read = input.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                size =
                    size.checked_add(read as u64)
                        .ok_or_else(|| StorageError::CorruptObject {
                            path: path_text.clone(),
                            reason: "signed pack length overflowed".to_owned(),
                        })?;
                hasher.update(&buffer[..read]);
            }
            if size != pack_length {
                return Err(StorageError::CorruptObject {
                    path: path_text,
                    reason: "signed pack body length changed after download".to_owned(),
                });
            }
            hasher.finalize()
        };
        Ok(Some((captured, pack_hash)))
    }

    async fn download_signed_range(
        &self,
        client: &reqwest::Client,
        url: &url::Url,
        path: &str,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes> {
        retry(&self.retry, || {
            let client = client.clone();
            let url = url.clone();
            let path = path.to_owned();
            let range = range.clone();
            async move {
                let bytes = self
                    .download_signed_response(&client, &url, &path, range.clone())
                    .await?;
                if bytes.len() as u64 != range.end - range.start {
                    return Err(StorageError::CorruptObject {
                        path,
                        reason: "signed range body length does not match its request".to_owned(),
                    });
                }
                self.record_read_bytes(bytes.len() as u64);
                Ok(bytes)
            }
        })
        .await
    }

    async fn download_signed_range_to_path_with_hash(
        &self,
        client: &reqwest::Client,
        url: &url::Url,
        path: &str,
        target: SignedFileTarget<'_>,
        range: std::ops::Range<u64>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<blake3::Hash> {
        let hash_length = target.hash_length;
        if hash_length > range.end - range.start {
            return Err(StorageError::CorruptObject {
                path: path.to_owned(),
                reason: "signed hash prefix exceeds its requested range".to_owned(),
            });
        }
        crate::retry::retry_with_cancel(&self.retry, Some(cancel), || {
            let client = client.clone();
            let url = url.clone();
            let path = path.to_owned();
            let destination = target.path.to_owned();
            let range = range.clone();
            async move {
                let (response, mut observation) = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(StorageError::Cancelled),
                    result = self.download_signed_response_stream(&client, &url, &path, range.clone()) => result?,
                };
                let output = tokio::fs::OpenOptions::new()
                    .write(true)
                    .open(&destination)
                    .await?;
                let mut output = BufWriter::with_capacity(SIGNED_RANGE_WRITE_BUFFER_BYTES, output);
                output
                    .seek(std::io::SeekFrom::Start(target.offset))
                    .await?;
                let result = async {
                    let mut body = response.bytes_stream();
                    let mut size = 0_u64;
                    let mut hasher = blake3::Hasher::new();
                    loop {
                        let chunk = tokio::select! {
                            biased;
                            () = cancel.cancelled() => return Err(StorageError::Cancelled),
                            chunk = body.next() => chunk,
                        };
                        let Some(chunk) = chunk else { break };
                        let chunk = chunk.map_err(|error| StorageError::NetworkTransient {
                            source: object_store::Error::Generic {
                                store: "signed object range read",
                                source: Box::new(error),
                            },
                        })?;
                        if let Some(observation) = &mut observation {
                            observation.received(chunk.len());
                        }
                        let next_size = size.checked_add(chunk.len() as u64).ok_or_else(|| {
                            StorageError::CorruptObject {
                                path: path.clone(),
                                reason: "signed range length overflowed".to_owned(),
                            }
                        })?;
                        if next_size > range.end - range.start {
                            return Err(StorageError::CorruptObject {
                                path: path.clone(),
                                reason: "signed range body exceeded its request".to_owned(),
                            });
                        }
                        let hash_bytes = hash_length.saturating_sub(size).min(chunk.len() as u64);
                        if hash_bytes != 0 {
                            hasher.update(
                                &chunk[..usize::try_from(hash_bytes).map_err(|_| {
                                    StorageError::CorruptObject {
                                        path: path.clone(),
                                        reason: "signed hash prefix is too large".to_owned(),
                                    }
                                })?],
                            );
                        }
                        output.write_all(&chunk).await?;
                        size = next_size;
                    }
                    if size != range.end - range.start {
                        return Err(StorageError::CorruptObject {
                            path,
                            reason: "signed range body ended before its request".to_owned(),
                        });
                    }
                    self.record_read_bytes(size);
                    Ok(hasher.finalize())
                }
                .await;
                // Tokio file writes may still run after write_all returns.
                // Drain even on cancellation/error before staging can be removed.
                let flushed = output.flush().await.map_err(StorageError::from);
                result.and_then(|hash| flushed.map(|()| hash))
            }
        })
        .await
    }

    async fn download_signed_response(
        &self,
        client: &reqwest::Client,
        url: &url::Url,
        path: &str,
        range: std::ops::Range<u64>,
    ) -> Result<Bytes> {
        let (response, mut observation) = self
            .download_signed_response_stream(client, url, path, range)
            .await?;
        let bytes = response
            .bytes()
            .await
            .map_err(|error| StorageError::NetworkTransient {
                source: object_store::Error::Generic {
                    store: "signed object range read",
                    source: Box::new(error),
                },
            })?;
        if let Some(observation) = &mut observation {
            observation.received(bytes.len());
        }
        Ok(bytes)
    }

    async fn download_signed_response_stream(
        &self,
        client: &reqwest::Client,
        url: &url::Url,
        path: &str,
        range: std::ops::Range<u64>,
    ) -> Result<(
        reqwest::Response,
        Option<crate::native_read_telemetry::NativeReadObservation>,
    )> {
        let range_header = format!("bytes={}-{}", range.start, range.end - 1);
        self.record_read_request(StorageReadKind::Range);
        let mut observation = crate::native_read_telemetry::NativeReadObservation::start(
            &reqwest::Method::GET,
            Some(url.scheme()),
            url.host_str(),
        );
        let response = client
            .get(url.clone())
            .header(reqwest::header::RANGE, range_header)
            .send()
            .await
            .map_err(|error| StorageError::NetworkTransient {
                source: object_store::Error::Generic {
                    store: "signed object range read",
                    source: Box::new(error),
                },
            })?;
        let status = response.status();
        if let Some(observation) = &mut observation {
            observation.status(status.as_u16());
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(StorageError::NotFound {
                path: path.to_owned(),
            });
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(StorageError::Forbidden {
                path: path.to_owned(),
            });
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            return Err(StorageError::NetworkTransient {
                source: object_store::Error::Generic {
                    store: "signed object range read",
                    source: Box::new(std::io::Error::other(format!("HTTP status {status}"))),
                },
            });
        }
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(StorageError::NotSupported {
                source: object_store::Error::NotSupported {
                    source: Box::new(std::io::Error::other(format!(
                        "signed object range read returned HTTP status {status}"
                    ))),
                },
            });
        }
        // A same-length response can still contain bytes from another offset.
        // Direct HTTP must retain the range validation of the provider transport.
        if !crate::cdn::content_range(response.headers()).is_some_and(|(actual, _)| actual == range)
        {
            return Err(StorageError::CorruptObject {
                path: path.to_owned(),
                reason: "signed Content-Range does not match its request".to_owned(),
            });
        }
        if response.content_length() != Some(range.end - range.start) {
            return Err(StorageError::CorruptObject {
                path: path.to_owned(),
                reason: format!(
                    "signed range length {:?} does not match expected {}",
                    response.content_length(),
                    range.end - range.start
                ),
            });
        }
        Ok((response, observation))
    }
}

const MULTIPART_LEASE_DURATION: std::time::Duration = std::time::Duration::from_secs(60);
const MULTIPART_HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
const MULTIPART_CLAIM_POLL: std::time::Duration = std::time::Duration::from_millis(250);

async fn await_with_heartbeat<F, T>(
    journal: &dyn crate::multipart::MultipartJournal,
    lease: &crate::multipart::JournalLease,
    cancel: &tokio_util::sync::CancellationToken,
    future: F,
) -> Result<T>
where
    F: std::future::Future<Output = T>,
{
    if cancel.is_cancelled() {
        release_journal(journal, lease).await;
        return Err(StorageError::Cancelled);
    }
    // A disk read or a paused process can outlive its lease between phases.
    // Revalidate before polling a provider future, not only on a later tick.
    if let Err(error) = require_journal_owner(
        &Path::from(lease.entry_id.as_str()),
        "renew lease",
        journal
            .renew(lease, unix_now(), MULTIPART_LEASE_DURATION)
            .await,
    ) {
        release_journal(journal, lease).await;
        return Err(error);
    }
    let result = {
        tokio::pin!(future);
        let start = tokio::time::Instant::now() + MULTIPART_HEARTBEAT_INTERVAL;
        let mut heartbeat = tokio::time::interval_at(start, MULTIPART_HEARTBEAT_INTERVAL);
        loop {
            tokio::select! {
                output = &mut future => break Ok(output),
                () = cancel.cancelled() => break Err(StorageError::Cancelled),
                _ = heartbeat.tick() => {
                    if let Err(error) = require_journal_owner(
                        &Path::from(lease.entry_id.as_str()),
                        "renew lease",
                        journal.renew(
                            lease,
                            unix_now(),
                            MULTIPART_LEASE_DURATION,
                        )
                        .await,
                    ) {
                        break Err(error);
                    }
                }
            }
        }
    };
    if result.is_err() {
        // Drop the transport future before another process can acquire the
        // released lease and start using the recorded provider upload ID.
        release_journal(journal, lease).await;
    }
    result
}

fn journal_call<T>(
    operation: &'static str,
    result: crate::multipart::JournalResult<T>,
) -> Result<T> {
    result.map_err(|source| StorageError::MultipartJournal { operation, source })
}

fn require_journal_owner(
    path: &Path,
    operation: &'static str,
    result: crate::multipart::JournalResult<bool>,
) -> Result<()> {
    if journal_call(operation, result)? {
        Ok(())
    } else {
        Err(StorageError::StateConflict {
            path: path.to_string(),
        })
    }
}

async fn release_journal(
    journal: &dyn crate::multipart::MultipartJournal,
    lease: &crate::multipart::JournalLease,
) {
    match journal.release_owned(lease, unix_now()).await {
        Ok(true) => {}
        Ok(false) => tracing::debug!(
            entry_id = %lease.entry_id,
            "multipart lease already changed while releasing"
        ),
        Err(error) => tracing::warn!(
            entry_id = %lease.entry_id,
            error = %error,
            "failed to release multipart lease"
        ),
    }
}

fn random_owner_token() -> String {
    use rand::Rng as _;
    format!("{:032x}", rand::rng().random::<u128>())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or(0)
}

fn ensure_complete_body(path: &Path, expected: u64, actual: u64) -> Result<()> {
    if actual == expected {
        return Ok(());
    }
    Err(StorageError::CorruptObject {
        path: path.as_ref().to_owned(),
        reason: format!("response body has {actual} bytes, object metadata declares {expected}"),
    })
}

fn path_is_inside_prefix(path: &str, prefix: &str) -> bool {
    let path = path.trim_start_matches('/');
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
        return false;
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn hex_lower(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        // Two hex digits per byte; `write!` to a String is infallible.
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
mod tests;
