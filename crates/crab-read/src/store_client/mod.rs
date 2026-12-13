//! xet-core `Client` Adapter over Crab cache, storage, metadata, and Xet xorbs.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use crab_cache::CacheKey;
use crab_cache_store::{CachingStore, XorbReadHint, XorbReadMode};
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_metadata::file_index_lookup::{
    FileIndexLookupSession, ShardLocation, SharedFileIndexLookup,
};
use crab_xet::hash::MerkleHash;
use crab_xet::shard::{MDBFileInfo, ShardReader};
use crab_xet::shard_parse::MAX_SHARD_SIZE_BYTES;
use crab_xet::xorb::format::SerializedXorbObject;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use xet_client::cas_client::ShardUploadProgressCallback;
use xet_client::cas_client::adaptive_concurrency::{
    AdaptiveConcurrencyController, ConnectionPermit,
};
use xet_client::cas_client::progress_tracked_streams::ProgressCallback;
use xet_client::cas_client::{Client, URLProvider};
use xet_client::cas_types::{
    BatchQueryReconstructionResponse, ChunkRange, FileChunkHashesResponse, FileRange,
    HexMerkleHash, HttpRange, QueryReconstructionResponseV2, XorbMultiRangeFetch,
    XorbRangeDescriptor, XorbReconstructionFetchInfo, XorbReconstructionTerm,
};
use xet_client::error::{ClientError, Result as ClientResult};

use crate::{ReadError, Result};

mod term_cache;
mod term_flights;

pub(crate) use term_flights::TermFlights;

type StoreLayout = crab_storage::StoreLayout<crab_storage::Store>;

type SharedShardHints = Arc<RwLock<HashMap<MerkleHash, MerkleHash>>>;

/// Invocation-local observations emitted by the canonical read adapter.
pub trait ReadMetrics: Send + Sync {
    fn shard_hint_hit(&self);

    fn shard_hint_miss(&self);
}

#[allow(
    clippy::double_must_use,
    reason = "async_trait marks boxed futures must-use; Result is also must-use"
)]
#[async_trait::async_trait]
/// Checks whether an immutable xorb or shard object must be restored before a read.
pub trait XorbAvailability: Send + Sync {
    /// Ensure the object addressed by `path` is readable from the origin.
    async fn ensure_available(&self, path: &object_store::path::Path) -> Result<()>;
}

const XORB_URL_PREFIX: &str = "crab-xorb://";
const MAX_PROJECTED_SHARD_BYTES: u64 = 256 * 1024;
const MAX_PROJECTED_XORB_HINTS: usize = 4096;

pub(crate) struct ProjectionFile {
    hash: MerkleHash,
    size: u64,
    shard: MerkleHash,
    shard_size: u64,
    xorb_sizes: HashMap<MerkleHash, u64>,
    reader: tokio::sync::OnceCell<Arc<ShardReader>>,
}

impl ProjectionFile {
    pub(crate) fn new(hash: MerkleHash, size: u64, selected: &PointerCatalog) -> Result<Self> {
        let path = hash.hex();
        let malformed = |reason: &str| ReadError::CorruptObject {
            path: path.clone(),
            reason: reason.into(),
        };
        let file = selected
            .files()
            .get(&path)
            .ok_or(ReadError::UnauthorizedObject)?;
        let shard = selected
            .shards()
            .get(file.shard_hash())
            .ok_or_else(|| malformed("projection file has no captured shard"))?;
        let parse_hash = |key: &str| {
            MerkleHash::from_hex(key).map_err(|_| malformed("invalid captured dependency hash"))
        };
        let xorb_sizes = selected
            .xorbs()
            .iter()
            .take(MAX_PROJECTED_XORB_HINTS)
            .map(|(key, entry)| Ok((parse_hash(key)?, entry.encoded_size())))
            .collect::<Result<_>>()?;
        Ok(Self {
            hash,
            size,
            shard: parse_hash(file.shard_hash())?,
            shard_size: shard.encoded_size(),
            xorb_sizes,
            reader: tokio::sync::OnceCell::new(),
        })
    }

    pub(crate) fn size(&self) -> u64 {
        self.size
    }
}

/// Read-only Adapter implementing xet-core's `Client` trait.
pub struct StoreClient {
    store: CachingStore,
    router: StoreLayout,
    concurrency: Arc<AdaptiveConcurrencyController>,
    file_index_lookup: Option<SharedFileIndexLookup>,
    shard_hints: SharedShardHints,
    captured_shard: tokio::sync::Mutex<Option<(ShardLocation, Arc<ShardReader>)>>,
    projection_file: Option<Arc<ProjectionFile>>,
    metrics: Option<Arc<dyn ReadMetrics>>,
    availability: Option<Arc<dyn XorbAvailability>>,
    failures: Option<Arc<crate::error::OperationFailures>>,
    cancellation: CancellationToken,
    chunk_cache: Option<term_cache::TermCache>,
    term_flights: Arc<TermFlights>,
    xorb_read_mode: XorbReadMode,
    // Xet tasks may outlive the caller future. Its shared client keeps the
    // admitted read pinned until the last source worker exits.
    _retention: Option<Arc<crab_coordination::read_retention_runtime::ReadRetentionPin>>,
}

impl StoreClient {
    #[must_use]
    pub fn new(
        store: CachingStore,
        router: StoreLayout,
        concurrency: Arc<AdaptiveConcurrencyController>,
    ) -> Self {
        Self {
            store,
            router,
            concurrency,
            file_index_lookup: None,
            shard_hints: Arc::new(RwLock::new(HashMap::new())),
            captured_shard: tokio::sync::Mutex::new(None),
            projection_file: None,
            metrics: None,
            availability: None,
            failures: None,
            cancellation: CancellationToken::new(),
            chunk_cache: None,
            term_flights: Arc::default(),
            xorb_read_mode: XorbReadMode::Whole,
            _retention: None,
        }
    }

    #[must_use]
    pub fn with_file_index_lookup(mut self, lookup: SharedFileIndexLookup) -> Self {
        self.file_index_lookup = Some(lookup);
        self
    }

    #[must_use]
    pub fn with_metrics<M>(mut self, metrics: Arc<M>) -> Self
    where
        M: ReadMetrics + 'static,
    {
        self.metrics = Some(metrics);
        self
    }

    #[must_use]
    pub fn with_dyn_metrics(mut self, metrics: Arc<dyn ReadMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    #[must_use]
    pub fn with_availability(mut self, availability: Arc<dyn XorbAvailability>) -> Self {
        self.availability = Some(availability);
        self
    }

    pub(crate) fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub(crate) fn with_read_retention(
        mut self,
        retention: Option<Arc<crab_coordination::read_retention_runtime::ReadRetentionPin>>,
    ) -> Self {
        self._retention = retention;
        self
    }

    #[must_use]
    pub fn with_shard_hint(self, file_hash: MerkleHash, shard_hash: MerkleHash) -> Self {
        self.insert_shard_hint(file_hash, shard_hash);
        self
    }

    pub(crate) fn with_operation(
        mut self,
        failures: Arc<crate::error::OperationFailures>,
        cancellation: CancellationToken,
    ) -> Self {
        self.failures = Some(failures);
        self.cancellation = cancellation;
        self
    }

    pub(crate) fn with_chunk_cache(
        mut self,
        cache: Arc<dyn xet_client::chunk_cache::ChunkCache>,
        prefix: String,
    ) -> Self {
        self.chunk_cache = Some(term_cache::TermCache::new(cache, prefix));
        self
    }

    /// Share term fetches with the other store clients of one hydrator.
    pub(crate) fn with_term_flights(mut self, flights: Arc<TermFlights>) -> Self {
        self.term_flights = flights;
        self
    }

    pub(crate) fn with_xorb_read_mode(mut self, mode: XorbReadMode) -> Self {
        self.xorb_read_mode = mode;
        self
    }

    pub(crate) fn with_projection_file(mut self, file: Arc<ProjectionFile>) -> Self {
        self.projection_file = Some(file);
        self
    }

    fn record_error(&self, error: ClientError) -> ClientError {
        match &self.failures {
            Some(failures) => failures.read_error(error),
            None => error,
        }
    }

    fn map_read_error(&self, error: ReadError) -> ClientError {
        self.record_error(ClientError::internal(error))
    }

    fn insert_shard_hint(&self, file_hash: MerkleHash, shard_hash: MerkleHash) {
        let mut hints = match self.shard_hints.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        hints.insert(file_hash, shard_hash);
    }

    fn shard_hint(&self, file_hash: &MerkleHash) -> Option<MerkleHash> {
        let hints = match self.shard_hints.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        hints.get(file_hash).copied()
    }

    async fn load_shard_for_file(
        &self,
        file_hash: &MerkleHash,
    ) -> ClientResult<Option<(Arc<ShardReader>, MerkleHash)>> {
        if let Some(file) = &self.projection_file {
            if file.hash != *file_hash {
                return Err(self.map_read_error(ReadError::UnauthorizedObject));
            }
            let reader = self
                .load_projected_shard(file)
                .await
                .map_err(|error| self.map_read_error(error))?;
            return Ok(Some((reader, file.shard)));
        }
        // A pointer hint alone cannot authorize an edge request or supply a size.
        if let Some(hint_hash) = self.shard_hint(file_hash)
            && !self.shard_uses_cdn(&hint_hash)
        {
            match self
                .load_shard(ShardLocation {
                    hash: hint_hash,
                    encoded_size: None,
                })
                .await
            {
                Ok(shard) if shard.has_file(file_hash) => {
                    debug!(
                        file_hash = %file_hash.hex(),
                        shard_hash = %hint_hash.hex(),
                        "read store_client: shard-hint hit"
                    );
                    if let Some(metrics) = &self.metrics {
                        metrics.shard_hint_hit();
                    }
                    return Ok(Some((shard, hint_hash)));
                }
                Ok(_) => {
                    debug!(
                        file_hash = %file_hash.hex(),
                        shard_hash = %hint_hash.hex(),
                        "read store_client: shard-hint stale, falling back to file-index"
                    );
                }
                // Admission failure is terminal; trying the index would hide
                // the rejected work behind an unrelated missing-index error.
                Err(e) if crab_storage::read_rejection(&e).is_some() => {
                    return Err(self.map_read_error(e));
                }
                Err(e) => {
                    debug!(
                        file_hash = %file_hash.hex(),
                        shard_hash = %hint_hash.hex(),
                        error = %e,
                        "read store_client: shard-hint fetch failed, falling back to file-index"
                    );
                }
            }
            if let Some(metrics) = &self.metrics {
                metrics.shard_hint_miss();
            }
        }

        let location = match self.resolve_file_index(file_hash).await {
            Ok(location) => location,
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(self.map_read_error(e)),
        };

        let shard_hash = location.hash;
        if !(location.encoded_size.is_some() && self.shard_uses_cdn(&shard_hash))
            && !self.store.has_cache_service()
            && !self
                .store
                .local_cache()
                .contains(&CacheKey::Shard(shard_hash))
                .await
        {
            let shard_path = self.router.shard_path(&shard_hash);
            match crab_metadata::bloom_prefilter::check_shard_file_bloom(
                self.store.origin(),
                &shard_path,
                file_hash,
            )
            .await
            {
                Ok(crab_metadata::bloom_prefilter::BloomCheck::DefinitelyAbsent) => {
                    debug!(
                        file_hash = %file_hash.hex(),
                        shard_hash = %shard_hash.hex(),
                        "bloom pre-filter: file absent from shard, skipping download"
                    );
                    return Ok(None);
                }
                Ok(_) => {}
                Err(e) if crab_storage::read_rejection(&e).is_some() => {
                    return Err(self.map_read_error(e.into()));
                }
                Err(e) => {
                    debug!(
                        shard_hash = %shard_hash.hex(),
                        error = %e,
                        "bloom pre-filter failed, falling back to full shard download"
                    );
                }
            }
        }

        match self.load_shard(location).await {
            Ok(shard) => Ok(Some((shard, shard_hash))),
            Err(ReadError::NotFound { .. }) => Ok(None),
            Err(e) => Err(self.map_read_error(e)),
        }
    }

    async fn resolve_file_index(&self, file_hash: &MerkleHash) -> Result<ShardLocation> {
        let hit = match &self.file_index_lookup {
            Some(lookup) => lookup.lookup_shard(file_hash).await?,
            None => {
                let storage = self.store.cache_aware_storage();
                let session =
                    FileIndexLookupSession::open_for_storage(&storage, self.router.repo_prefix())
                        .await?;
                let result = session.lookup_shard(file_hash).await;
                if let Err(close_error) = session.close().await {
                    warn!(error = %close_error, "read store_client: file-index lookup close failed");
                }
                result?
            }
        };

        match hit {
            Some(shard_hash) => Ok(shard_hash),
            None => Err(ReadError::NotFound {
                path: format!("file_index:{}", file_hash.hex()),
            }),
        }
    }

    async fn resolve_file_indexes_batch(
        &self,
        file_hashes: &[MerkleHash],
    ) -> Result<Vec<Option<ShardLocation>>> {
        if self.projection_file.is_some() {
            // A single-file projection must never widen to a mutable lookup.
            return Err(ReadError::UnauthorizedObject);
        }
        if let Some(lookup) = &self.file_index_lookup {
            return lookup
                .lookup_shards_batch(file_hashes)
                .await
                .map_err(Into::into);
        }

        let storage = self.store.cache_aware_storage();
        let session =
            FileIndexLookupSession::open_for_storage(&storage, self.router.repo_prefix()).await?;
        let result = session.lookup_shards_batch(file_hashes).await;
        if let Err(close_err) = session.close().await {
            warn!(
                err = %close_err,
                "read store_client: file-index lookup session close failed after batch read"
            );
        }
        result.map_err(Into::into)
    }

    fn shard_uses_cdn(&self, hash: &MerkleHash) -> bool {
        self.store
            .origin()
            .cdn_attempt(&self.router.shard_path(hash))
            .is_some()
    }

    async fn load_projected_shard(&self, file: &ProjectionFile) -> Result<Arc<ShardReader>> {
        let path = self.router.shard_path(&file.shard);
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(ReadError::Cancelled),
            result = async {
                self.store.origin().check_cached_read(&path).await?;
                let read = || async {
                    let bytes = self.store.get_captured_shard(&path, file.shard, file.shard_size).await?;
                    Ok(Arc::new(ShardReader::from_bytes(bytes, file.shard)))
                };
                // Retain small authenticated shard bodies within the bounded
                // file cache. Larger shards still use the verified location.
                if file.shard_size <= MAX_PROJECTED_SHARD_BYTES {
                    file.reader.get_or_try_init(read).await.cloned()
                } else {
                    read().await
                }
            } => result,
        }
    }

    async fn load_shard(&self, location: ShardLocation) -> Result<Arc<ShardReader>> {
        let path = self.router.shard_path(&location.hash);
        if let Some(availability) = &self.availability {
            tokio::select! {
                biased;
                () = self.cancellation.cancelled() => return Err(ReadError::Cancelled),
                result = availability.ensure_available(&path) => result?,
            }
        }
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(ReadError::Cancelled),
            result = async {
                debug!(shard_hash = %location.hash.hex(), "read store_client: downloading shard");
                if let Some(size) = location.encoded_size
                    && self.store.origin().cdn_attempt(&path).is_some()
                {
                    // The coverage preflight and Xet term queries share the
                    // same verified reader, including for diskless scoped shards.
                    let mut cached = self.captured_shard.lock().await;
                    self.store.origin().check_cached_read(&path).await?;
                    if let Some((selected, reader)) = cached.as_ref()
                        && *selected == location
                    {
                        return Ok(reader.clone());
                    }
                    *cached = None;
                    let data = self.store.get_captured_shard(&path, location.hash, size).await?;
                    let reader = Arc::new(ShardReader::from_bytes(data, location.hash));
                    *cached = Some((location, reader.clone()));
                    return Ok(reader);
                }
                let (data, _) = self.store.get_with_etag_bounded(&path, MAX_SHARD_SIZE_BYTES as u64).await?;
                Ok(Arc::new(ShardReader::from_bytes(data, location.hash)))
            } => result,
        }
    }

    /// Read one term's decoded range from the local cache.
    async fn cached_term(
        &self,
        xorb_path: &object_store::path::Path,
        xorb_hash: MerkleHash,
        chunk_ranges: &[ChunkRange],
    ) -> Option<(Bytes, Vec<u32>)> {
        let cached = self
            .chunk_cache
            .as_ref()?
            .read(xorb_hash, chunk_ranges)
            .await?;
        // Disk cache checks its stored data. Hydration still verifies the
        // reconstructed file hash before publishing these decoded chunks.
        if !cached.0.is_empty() {
            self.store
                .origin()
                .observe_verified_xorb_cache_hit(xorb_path);
        }
        Some(cached)
    }

    /// Fetch one term from its xorb's sources and publish its decoded range.
    async fn fetch_term(
        &self,
        xorb_path: &object_store::path::Path,
        xorb_hash: MerkleHash,
        chunk_ranges: &[ChunkRange],
        chunk_count: Option<usize>,
    ) -> ClientResult<(Bytes, Vec<u32>)> {
        // A fetch that finished after this caller's cache check published it.
        if let Some(cached) = self.cached_term(xorb_path, xorb_hash, chunk_ranges).await {
            return Ok(cached);
        }
        let ranges = chunk_ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect::<Vec<_>>();
        let encoded_size = if self.store.origin().cdn_attempt(xorb_path).is_some() {
            match (&self.projection_file, &self.file_index_lookup) {
                (Some(file), _) => file.xorb_sizes.get(&xorb_hash).copied(),
                (_, Some(lookup)) => lookup.cached_xorb_encoded_size(&xorb_hash).await,
                _ => None,
            }
        } else {
            None
        };
        let decoded = self
            .store
            .get_xorb_chunks_with_mode(
                xorb_path,
                &xorb_hash,
                &ranges,
                self.xorb_read_mode,
                XorbReadHint {
                    encoded_size,
                    chunk_count,
                },
            )
            .await
            .map_err(ReadError::from)
            .map_err(|error| self.map_read_error(error))?;
        // Keep cache publication within the download and decoded-buffer admission.
        // Returning first would let a detached put retain bytes after permit release.
        if let Some(cache) = &self.chunk_cache {
            cache
                .write(xorb_hash, chunk_ranges, &decoded.0, &decoded.1)
                .await;
        }
        Ok(decoded)
    }
}

fn xorb_url(hash: &MerkleHash, chunks: &[ChunkRange], chunk_count: Option<usize>) -> String {
    let mut url = format!("{XORB_URL_PREFIX}{}", hash.hex());
    if !chunks.is_empty() {
        url.push_str("?chunks=");
        for (i, range) in chunks.iter().enumerate() {
            if i > 0 {
                url.push(',');
            }
            url.push_str(&range.to_string());
        }
        if let Some(count) = chunk_count {
            use std::fmt::Write as _;
            let _ = write!(url, "&entries={count}");
        }
    }
    url
}

fn parse_xorb_url(url: &str) -> ClientResult<(MerkleHash, Vec<ChunkRange>, Option<usize>)> {
    let body = url
        .strip_prefix(XORB_URL_PREFIX)
        .ok_or_else(|| ClientError::Other(format!("unrecognized xorb url: {url}")))?;

    let (hex, chunks_part) = match body.split_once("?chunks=") {
        Some((hex, chunks)) => (hex, Some(chunks)),
        None => (body, None),
    };

    let hash = MerkleHash::from_hex(hex)
        .map_err(|e| ClientError::Other(format!("invalid xorb url hash: {e}")))?;

    let (chunks_part, chunk_count) = match chunks_part.and_then(|part| part.split_once("&entries="))
    {
        Some((ranges, count)) => (
            Some(ranges),
            Some(
                count
                    .parse()
                    .map_err(|_| ClientError::Other("invalid xorb chunk count".to_owned()))?,
            ),
        ),
        None => (chunks_part, None),
    };
    let ranges = match chunks_part {
        None => Vec::new(),
        Some(s) => s
            .split(',')
            .filter(|seg| !seg.is_empty())
            .map(|seg| {
                seg.parse::<ChunkRange>()
                    .map_err(|e| ClientError::Other(format!("invalid chunk range {seg:?}: {e}")))
            })
            .collect::<ClientResult<Vec<_>>>()?,
    };

    Ok((hash, ranges, chunk_count))
}

fn retain_longest_fetches<T>(
    xorbs: &mut HashMap<HexMerkleHash, Vec<T>>,
    chunk_range: impl Fn(&T) -> ChunkRange,
) {
    // Xet reuses each download by xorb and start chunk. The shared
    // fetch must cover every term with that start.
    for fetches in xorbs.values_mut() {
        fetches.sort_unstable_by_key(|fetch| {
            let range = chunk_range(fetch);
            (range.start, std::cmp::Reverse(range.end))
        });
        fetches.dedup_by_key(|fetch| chunk_range(fetch).start);
    }
}

fn build_response_v2(file_info: &MDBFileInfo) -> QueryReconstructionResponseV2 {
    let mut terms = Vec::with_capacity(file_info.segments.len());
    let mut xorbs: HashMap<HexMerkleHash, Vec<XorbMultiRangeFetch>> = HashMap::new();

    for seg in &file_info.segments {
        let chunks = ChunkRange::new(seg.chunk_index_start, seg.chunk_index_end);
        terms.push(XorbReconstructionTerm {
            hash: HexMerkleHash::from(seg.xorb_hash),
            unpacked_length: seg.unpacked_segment_bytes,
            range: chunks,
        });

        let fetch = XorbMultiRangeFetch {
            url: xorb_url(&seg.xorb_hash, std::slice::from_ref(&chunks), None),
            ranges: vec![XorbRangeDescriptor {
                chunks,
                bytes: HttpRange::new(0, u64::from(seg.unpacked_segment_bytes)),
            }],
        };
        xorbs
            .entry(HexMerkleHash::from(seg.xorb_hash))
            .or_default()
            .push(fetch);
    }

    retain_longest_fetches(&mut xorbs, |fetch| fetch.ranges[0].chunks);
    QueryReconstructionResponseV2 {
        offset_into_first_range: 0,
        terms,
        xorbs,
    }
}

fn build_range_response_v2(
    file_info: &MDBFileInfo,
    shard: &ShardReader,
    requested: FileRange,
) -> ClientResult<Option<QueryReconstructionResponseV2>> {
    if requested.end < requested.start {
        return Err(ClientError::InvalidRange);
    }
    let file_size = file_info
        .segments
        .iter()
        .try_fold(0_u64, |total, segment| {
            total.checked_add(u64::from(segment.unpacked_segment_bytes))
        })
        .ok_or_else(|| ClientError::Other("reconstruction file size overflow".to_owned()))?;
    if requested.start >= file_size {
        return Ok(None);
    }
    let requested = FileRange::new(requested.start, requested.end.min(file_size));
    let mut terms = Vec::new();
    let mut xorbs: HashMap<HexMerkleHash, Vec<XorbMultiRangeFetch>> = HashMap::new();
    let mut segment_start = 0_u64;
    let mut offset_into_first_range = None;

    for segment in &file_info.segments {
        let segment_end = segment_start
            .checked_add(u64::from(segment.unpacked_segment_bytes))
            .ok_or_else(|| ClientError::Other("reconstruction segment overflow".to_owned()))?;
        if segment_end <= requested.start {
            segment_start = segment_end;
            continue;
        }
        if segment_start >= requested.end {
            break;
        }

        let xorb = shard
            .get_xorb_info(&segment.xorb_hash)
            .map_err(ClientError::internal)?
            .ok_or_else(|| {
                ClientError::Other(format!(
                    "reconstruction shard lacks xorb metadata for {}",
                    segment.xorb_hash.hex()
                ))
            })?;
        let chunk_start = usize::try_from(segment.chunk_index_start)
            .map_err(|_| ClientError::Other("xorb chunk index overflow".to_owned()))?;
        let chunk_end = usize::try_from(segment.chunk_index_end)
            .map_err(|_| ClientError::Other("xorb chunk index overflow".to_owned()))?;
        let chunks = xorb.chunks.get(chunk_start..chunk_end).ok_or_else(|| {
            ClientError::Other(format!(
                "reconstruction chunk range {}..{} exceeds xorb {} metadata",
                segment.chunk_index_start,
                segment.chunk_index_end,
                segment.xorb_hash.hex()
            ))
        })?;
        let declared_size = chunks.iter().try_fold(0_u64, |total, chunk| {
            total.checked_add(u64::from(chunk.unpacked_segment_bytes))
        });
        if declared_size != Some(u64::from(segment.unpacked_segment_bytes)) {
            return Err(ClientError::Other(format!(
                "reconstruction segment size does not match xorb {} chunk metadata",
                segment.xorb_hash.hex()
            )));
        }

        let mut selected_start = 0_usize;
        let mut selected_chunk_file_start = segment_start;
        while selected_start < chunks.len() {
            let next = selected_chunk_file_start
                .checked_add(u64::from(chunks[selected_start].unpacked_segment_bytes))
                .ok_or_else(|| ClientError::Other("reconstruction chunk overflow".to_owned()))?;
            if next > requested.start {
                break;
            }
            selected_chunk_file_start = next;
            selected_start += 1;
        }

        let mut selected_end = selected_start;
        let mut selected_size = 0_u64;
        let mut selected_chunk_file_end = selected_chunk_file_start;
        while selected_end < chunks.len() && selected_chunk_file_end < requested.end {
            let size = u64::from(chunks[selected_end].unpacked_segment_bytes);
            selected_size = selected_size
                .checked_add(size)
                .ok_or_else(|| ClientError::Other("reconstruction chunk overflow".to_owned()))?;
            selected_chunk_file_end = selected_chunk_file_end
                .checked_add(size)
                .ok_or_else(|| ClientError::Other("reconstruction chunk overflow".to_owned()))?;
            selected_end += 1;
        }
        if selected_start == selected_end {
            segment_start = segment_end;
            continue;
        }

        if offset_into_first_range.is_none() {
            offset_into_first_range = Some(requested.start - selected_chunk_file_start);
        }
        let selected_start = segment
            .chunk_index_start
            .checked_add(
                u32::try_from(selected_start).map_err(|_| {
                    ClientError::Other("selected xorb chunk index overflow".to_owned())
                })?,
            )
            .ok_or_else(|| ClientError::Other("selected xorb chunk index overflow".to_owned()))?;
        let selected_end = segment
            .chunk_index_start
            .checked_add(
                u32::try_from(selected_end).map_err(|_| {
                    ClientError::Other("selected xorb chunk index overflow".to_owned())
                })?,
            )
            .ok_or_else(|| ClientError::Other("selected xorb chunk index overflow".to_owned()))?;
        let chunks = ChunkRange::new(selected_start, selected_end);
        let unpacked_length = u32::try_from(selected_size)
            .map_err(|_| ClientError::Other("selected xorb range exceeds u32".to_owned()))?;
        terms.push(XorbReconstructionTerm {
            hash: HexMerkleHash::from(segment.xorb_hash),
            unpacked_length,
            range: chunks,
        });
        xorbs
            .entry(HexMerkleHash::from(segment.xorb_hash))
            .or_default()
            .push(XorbMultiRangeFetch {
                url: xorb_url(
                    &segment.xorb_hash,
                    std::slice::from_ref(&chunks),
                    Some(xorb.chunks.len()),
                ),
                ranges: vec![XorbRangeDescriptor {
                    chunks,
                    // This adapter encodes chunk addressing in its private URL;
                    // Xet still requires a well-formed inclusive HTTP range.
                    bytes: HttpRange::new(0, selected_size - 1),
                }],
            });
        segment_start = segment_end;
    }

    retain_longest_fetches(&mut xorbs, |fetch| fetch.ranges[0].chunks);
    Ok(Some(QueryReconstructionResponseV2 {
        offset_into_first_range: offset_into_first_range.unwrap_or(0),
        terms,
        xorbs,
    }))
}

#[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
#[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
impl Client for StoreClient {
    async fn get_file_reconstruction_info(
        &self,
        file_hash: &MerkleHash,
    ) -> ClientResult<Option<(MDBFileInfo, Option<MerkleHash>)>> {
        let Some((shard, shard_hash)) = self.load_shard_for_file(file_hash).await? else {
            return Ok(None);
        };

        let Some(info) = shard
            .get_file_info(file_hash)
            .map_err(|e| self.map_read_error(e.into()))?
        else {
            warn!(
                file_hash = %file_hash.hex(),
                shard_hash = %shard_hash.hex(),
                "file-index points at shard that does not contain the file"
            );
            return Ok(None);
        };
        Ok(Some((info, Some(shard_hash))))
    }

    async fn get_reconstruction(
        &self,
        file_id: &MerkleHash,
        bytes_range: Option<FileRange>,
    ) -> ClientResult<Option<QueryReconstructionResponseV2>> {
        let Some((shard, shard_hash)) = self.load_shard_for_file(file_id).await? else {
            return Err(self.map_read_error(ReadError::NotFound {
                path: format!("file_index:{}", file_id.hex()),
            }));
        };

        let Some(file_info) = shard
            .get_file_info(file_id)
            .map_err(|e| self.map_read_error(e.into()))?
        else {
            return Err(self.map_read_error(ReadError::CorruptObject {
                path: self.router.shard_path(&shard_hash).to_string(),
                reason: format!("shard does not contain indexed file {}", file_id.hex()),
            }));
        };

        match bytes_range {
            Some(range) => build_range_response_v2(&file_info, &shard, range),
            None => Ok(Some(build_response_v2(&file_info))),
        }
    }

    async fn batch_get_reconstruction(
        &self,
        file_ids: &[MerkleHash],
    ) -> ClientResult<BatchQueryReconstructionResponse> {
        let mut files = HashMap::new();
        let mut fetch_info: HashMap<HexMerkleHash, Vec<XorbReconstructionFetchInfo>> =
            HashMap::new();
        if file_ids.is_empty() {
            return Ok(BatchQueryReconstructionResponse { files, fetch_info });
        }

        let shard_locations = self
            .resolve_file_indexes_batch(file_ids)
            .await
            .map_err(|error| self.map_read_error(error))?;
        let mut files_by_shard: HashMap<ShardLocation, Vec<MerkleHash>> = HashMap::new();
        for (file_id, shard_location) in file_ids.iter().zip(shard_locations) {
            if let Some(shard_location) = shard_location {
                files_by_shard
                    .entry(shard_location)
                    .or_default()
                    .push(*file_id);
            }
        }

        for (location, shard_file_ids) in files_by_shard {
            let shard = match self.load_shard(location).await {
                Ok(shard) => shard,
                Err(ReadError::NotFound { .. }) => continue,
                Err(e) => return Err(self.map_read_error(e)),
            };

            for file_id in shard_file_ids {
                let Some(file_info) = shard
                    .get_file_info(&file_id)
                    .map_err(|e| self.map_read_error(e.into()))?
                else {
                    warn!(
                        file_hash = %file_id.hex(),
                        shard_hash = %location.hash.hex(),
                        "file-index points at shard that does not contain the file"
                    );
                    continue;
                };
                let response = build_response_v2(&file_info);
                files.insert(HexMerkleHash::from(file_id), response.terms);
                for (xorb_hash, fetches) in response.xorbs {
                    let entries = fetch_info.entry(xorb_hash).or_default();
                    for fetch in fetches {
                        for range in fetch.ranges {
                            entries.push(XorbReconstructionFetchInfo {
                                range: range.chunks,
                                url: fetch.url.clone(),
                                url_range: range.bytes,
                            });
                        }
                    }
                }
            }
        }

        retain_longest_fetches(&mut fetch_info, |fetch| fetch.range);
        Ok(BatchQueryReconstructionResponse { files, fetch_info })
    }

    async fn acquire_download_permit(&self) -> ClientResult<ConnectionPermit> {
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(self.map_read_error(ReadError::Cancelled)),
            result = self.concurrency.acquire_connection_permit() => {
                result.map_err(|error| self.record_error(error))
            }
        }
    }

    async fn get_file_term_data(
        &self,
        url_info: Box<dyn URLProvider>,
        _download_permit: ConnectionPermit,
        _progress_callback: Option<ProgressCallback>,
        _uncompressed_size_if_known: Option<usize>,
    ) -> ClientResult<(Bytes, Vec<u32>)> {
        // Xet's final writer join waits for its source futures. Cancel the
        // read at this adapter boundary so a pending source can release that
        // join instead of retaining the destination after caller cancellation.
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(self.map_read_error(ReadError::Cancelled)),
            result = async {
        let (url, _http_ranges) = url_info
            .retrieve_url()
            .await
            .map_err(|error| self.record_error(error))?;
        let (xorb_hash, chunk_ranges, chunk_count) =
            parse_xorb_url(&url).map_err(|error| self.record_error(error))?;

        let xorb_path = self.router.xorb_path(&xorb_hash);
        self.store.origin().check_cached_read(&xorb_path).await
            .map_err(ReadError::from)
            .map_err(|error| self.map_read_error(error))?;
        if let Some(cached) = self.cached_term(&xorb_path, xorb_hash, &chunk_ranges).await {
            return Ok(cached);
        }
        if let Some(availability) = &self.availability {
            availability
                .ensure_available(&xorb_path)
                .await
                .map_err(|error| self.map_read_error(error))?;
        }
        // Identical files reconstruct the same terms together. Later callers
        // wait for a running fetch, through its decoded-range write, instead
        // of downloading the whole xorb again; each passed its own checks above.
        let flight = self.term_flights.join(xorb_hash, &chunk_ranges, self.xorb_read_mode);
        flight
            .term(|| self.fetch_term(&xorb_path, xorb_hash, &chunk_ranges, chunk_count))
            .await
            } => result,
        }
    }

    async fn query_for_global_dedup_shard(
        &self,
        _prefix: &str,
        _chunk_hash: &MerkleHash,
    ) -> ClientResult<Option<Bytes>> {
        Ok(None)
    }

    async fn acquire_upload_permit(&self) -> ClientResult<ConnectionPermit> {
        Err(ClientError::Other(
            "StoreClient is read-only; uploads go through the crab push pipeline".into(),
        ))
    }

    async fn upload_shard(
        &self,
        _shard_data: Bytes,
        _upload_permit: ConnectionPermit,
        _progress_callback: Option<ShardUploadProgressCallback>,
    ) -> ClientResult<Option<MerkleHash>> {
        Err(ClientError::Other(
            "StoreClient is read-only; shard uploads go through the crab push pipeline".into(),
        ))
    }

    async fn get_file_chunk_hashes(
        &self,
        _file_id: &MerkleHash,
        _dirty_ranges: Vec<FileRange>,
    ) -> ClientResult<FileChunkHashesResponse> {
        Err(ClientError::Other(
            "StoreClient is read-only; file chunk hash queries go through the crab push pipeline"
                .into(),
        ))
    }

    async fn upload_xorb(
        &self,
        _prefix: &str,
        _serialized_xorb_object: SerializedXorbObject,
        _progress_callback: Option<ProgressCallback>,
        _upload_permit: ConnectionPermit,
    ) -> ClientResult<u64> {
        Err(ClientError::Other(
            "StoreClient is read-only; xorb uploads go through the crab push pipeline".into(),
        ))
    }
}

#[cfg(test)]
mod tests;
