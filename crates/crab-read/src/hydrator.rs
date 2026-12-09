use std::io::Write;
use std::sync::Arc;

mod artifact;
pub use artifact::{ArtifactPointer, CapturedArtifact, ProjectedArtifact, ProjectionSession};
mod buffer;
mod chunk_page;
pub use chunk_page::FileChunkPage;
#[cfg(test)]
mod cache_completion_tests;
#[cfg(test)]
mod failure_tests;
mod output;
#[cfg(test)]
mod range_tests;
mod stream;
use buffer::ReconstructionBuffer;
pub use stream::{ReconstructionStream, ReconstructionWork, verify_reconstruction_stream};

use crab_cache_store::{CachingStore, XorbReadMode};
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use xet_client::cas_client::adaptive_concurrency::AdaptiveConcurrencyController;
use xet_client::cas_types::FileRange;
use xet_runtime::config::ReconstructionConfig;
use xet_runtime::core::XetContext;
use xet_runtime::utils::adjustable_semaphore::AdjustableSemaphore;

use crab_metadata::file_index_lookup::SharedFileIndexLookup;
use tokio_util::sync::CancellationToken;

use crate::{
    ReadError, ReadMetrics, Result, StoreClient, XorbAvailability, store_client::ProjectionFile,
};

const HYDRATE_CONCURRENCY_TAG: &str = "crab-read";

pub type ReadStoreLayout = crab_storage::StoreLayout<crab_storage::Store>;

/// Builder for the shared read-side cache/store/hydrator runtime.
pub struct ReadRuntimeBuilder {
    store: CachingStore,
    router: ReadStoreLayout,
    download_concurrency: usize,
    buffer_budget_bytes: u64,
    availability: Option<Arc<dyn XorbAvailability>>,
    file_index_lookup: Option<SharedFileIndexLookup>,
}

impl ReadRuntimeBuilder {
    /// Start a runtime with resolved storage and download concurrency.
    #[must_use]
    pub fn new(store: CachingStore, router: ReadStoreLayout, download_concurrency: usize) -> Self {
        Self {
            store,
            router,
            download_concurrency,
            // Admission counts decoded output; fetching, decoding and cache I/O
            // also retain bytes. Reserve headroom for those overlapping allocations.
            buffer_budget_bytes: 128 * 1024 * 1024,
            availability: None,
            file_index_lookup: None,
        }
    }

    /// Bound decoded bytes queued ahead of reconstruction writers.
    #[must_use]
    pub fn with_buffer_budget(mut self, bytes: u64) -> Self {
        self.buffer_budget_bytes = bytes.max(1);
        self
    }

    #[must_use]
    pub fn with_availability(mut self, availability: Arc<dyn XorbAvailability>) -> Self {
        self.availability = Some(availability);
        self
    }

    /// Bind reconstruction to a caller-captured immutable file-index view.
    #[must_use]
    pub fn with_file_index_lookup(mut self, lookup: SharedFileIndexLookup) -> Self {
        self.file_index_lookup = Some(lookup);
        self
    }

    /// Build the canonical shared hydrator.
    ///
    /// # Errors
    ///
    /// Returns an error when the Xet download controller cannot be created.
    pub fn build(self) -> Result<ShardHydrator> {
        let concurrency = fixed_hydrate_concurrency(self.download_concurrency)?;
        let local = self.store.local_cache();
        let catalog = local.catalog();
        let chunk_cache = if catalog.max_bytes() == Some(0) {
            // No range can be read from a zero-budget disk cache. Opening it
            // would still create and sync directories for each HTTP projection.
            None
        } else {
            let directory = local.root().join("chunks");
            match crab_cache::XetChunkCacheHandle::open(&directory, catalog.clone()) {
                Ok(handle) => Some(handle.cache),
                Err(error) => {
                    tracing::warn!(
                        family = "decoded-range",
                        operation = "open",
                        path = %directory.display(),
                        recovery = "use-verified-origin",
                        %error,
                        "local cache unavailable"
                    );
                    None
                }
            }
        };
        Ok(ShardHydrator {
            store: self.store,
            router: self.router,
            concurrency,
            buffer_semaphore: AdjustableSemaphore::new(
                self.buffer_budget_bytes,
                (self.buffer_budget_bytes, self.buffer_budget_bytes),
            ),
            chunk_cache,
            term_flights: Arc::default(),
            metrics: None,
            availability: self.availability,
            file_index_lookup: self.file_index_lookup,
            retention: None,
            projection_file: None,
        })
    }
}

/// Read-side hydrator for reconstructing Crab pointers.
#[derive(Clone)]
pub struct ShardHydrator {
    store: CachingStore,
    router: ReadStoreLayout,
    concurrency: Arc<AdaptiveConcurrencyController>,
    buffer_semaphore: Arc<AdjustableSemaphore>,
    chunk_cache: Option<Arc<dyn xet_client::chunk_cache::ChunkCache>>,
    // Concurrent reconstructions, such as a hydrate's files, share term fetches.
    term_flights: Arc<crate::store_client::TermFlights>,
    metrics: Option<Arc<dyn ReadMetrics>>,
    availability: Option<Arc<dyn XorbAvailability>>,
    file_index_lookup: Option<SharedFileIndexLookup>,
    retention: Option<crab_coordination::read_retention_runtime::RetainedRead>,
    projection_file: Option<Arc<ProjectionFile>>,
}

impl ShardHydrator {
    #[cfg(feature = "local-staging")]
    pub(crate) fn authorized_cache_namespace(&self) -> Option<[u8; 32]> {
        self.router.store().authorized_cache_namespace().copied()
    }

    #[cfg(feature = "local-staging")]
    pub(crate) async fn check_read_authority(&self, cancel: &CancellationToken) -> Result<()> {
        crate::read_retention::check_read_authority(
            self.retention.as_ref(),
            self.router.store(),
            cancel,
        )
        .await
    }

    #[cfg(feature = "local-staging")]
    pub(crate) async fn read_lfs_range(
        &self,
        pointer: &crab_git::LfsPointer,
        range: std::ops::Range<u64>,
        cancel: &CancellationToken,
        session: &crab_lfs::LfsReadSession,
    ) -> Result<bytes::Bytes> {
        crate::read_retention::read(self.retention.as_ref(), cancel, |_, cancel| async move {
            self.read_lfs_range_inner(pointer, range, &cancel, session)
                .await
        })
        .await
    }

    #[cfg(feature = "local-staging")]
    async fn read_lfs_range_inner(
        &self,
        pointer: &crab_git::LfsPointer,
        range: std::ops::Range<u64>,
        cancel: &CancellationToken,
        session: &crab_lfs::LfsReadSession,
    ) -> Result<bytes::Bytes> {
        use futures_util::StreamExt;

        // Xet also admits buffered output before a connection. Keep that order
        // so mixed LFS/Crab reads cannot hold each other's admission in a cycle.
        let _buffer = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ReadError::Cancelled),
            result = self.buffer_semaphore.acquire_many(range.end - range.start) => result.map_err(std::io::Error::other)?,
        };
        let _download = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ReadError::Cancelled),
            result = self.concurrency.acquire_connection_permit() => result.map_err(std::io::Error::other)?,
        };
        let store =
            crab_lfs::LfsObjectStore::new(self.router.store().clone(), self.router.repo_prefix());
        let read = async {
            let (_, mut stream) = store
                .stream_content(
                    &pointer.oid,
                    pointer.size,
                    Some(range.clone()),
                    Some(session),
                )
                .await?;
            let expected =
                usize::try_from(range.end - range.start).map_err(std::io::Error::other)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(expected)
                .map_err(|source| std::io::Error::new(std::io::ErrorKind::OutOfMemory, source))?;
            // Integrity includes stream EOF; no range enters the VFS cache
            // while a later verification error can still revoke its bytes.
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok(bytes::Bytes::from(bytes))
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ReadError::Cancelled),
            result = read => result,
        }
    }

    #[cfg(feature = "local-staging")]
    pub(crate) async fn captured_shard(&self, pointer: &Pointer) -> Result<Option<MerkleHash>> {
        let Some(lookup) = &self.file_index_lookup else {
            return Ok(None);
        };
        crate::read_retention::read(
            self.retention.as_ref(),
            &CancellationToken::new(),
            |_, cancel| async move {
                let hash = MerkleHash::from(pointer.file_hash);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(ReadError::Cancelled),
                    result = lookup.lookup(&hash) => result.map_err(Into::into),
                }
            },
        )
        .await
    }

    /// Scope origin admission while sharing cache, download and buffer budgets.
    #[must_use]
    pub fn with_read_admission(mut self, admission: Arc<dyn crab_storage::ReadAdmission>) -> Self {
        self.store = self.store.with_read_admission(Arc::clone(&admission));
        self.router = crab_storage::StoreLayout::with_global_prefix(
            self.router.store().clone().with_read_admission(admission),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        self
    }

    /// Create a lazy, write-free lookup from the caller's pinned shard inventory.
    #[must_use]
    pub fn file_index_lookup(
        &self,
        shard_index_hash: String,
        generation: u64,
        limits: crab_metadata::file_index_lookup::FileIndexLookupLimits,
    ) -> SharedFileIndexLookup {
        let router = crab_storage::StoreLayout::with_global_prefix(
            self.store.cache_aware_storage(),
            self.router.repo_prefix().to_owned(),
            self.router.global_prefix().to_owned(),
        );
        SharedFileIndexLookup::for_shard_index(router, shard_index_hash, generation, limits)
    }

    fn store_client(&self) -> StoreClient {
        let mut client = StoreClient::new(
            self.store.clone(),
            self.router.clone(),
            Arc::clone(&self.concurrency),
        )
        .with_term_flights(Arc::clone(&self.term_flights));
        if let Some(metrics) = self.metrics.clone() {
            client = client.with_dyn_metrics(metrics);
        }
        if let Some(availability) = self.availability.clone() {
            client = client.with_availability(availability);
        }
        client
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
    pub fn with_availability(mut self, availability: Arc<dyn XorbAvailability>) -> Self {
        self.availability = Some(availability);
        self
    }

    /// Bind reconstruction to a caller-captured immutable file-index view.
    #[must_use]
    pub fn with_file_index_lookup(mut self, lookup: SharedFileIndexLookup) -> Self {
        self.file_index_lookup = Some(lookup);
        self
    }

    /// Query literal Git intent from this hydrator's immutable captured lookup.
    pub fn is_literal_blob(&self, oid: &str, size: u64) -> Result<bool> {
        self.file_index_lookup.as_ref().map_or(Ok(false), |lookup| {
            lookup.is_literal_blob(oid, size).map_err(Into::into)
        })
    }

    /// Retain this exact captured catalog through readers and reconstruction workers.
    #[must_use]
    pub fn with_read_retention(
        mut self,
        retention: crab_coordination::read_retention_runtime::RetainedRead,
    ) -> Self {
        self.retention = Some(retention);
        self
    }

    /// Reconstruct a pointer into memory and verify its whole-file hash.
    pub async fn reconstruct_from_pointer(&self, pointer_bytes: &[u8]) -> Result<Vec<u8>> {
        let ptr = Pointer::parse(pointer_bytes)?;
        self.reconstruct_file(&ptr).await
    }

    /// Reconstruct a pointer into `dest` and verify its whole-file hash.
    pub async fn reconstruct_to_path(&self, ptr: &Pointer, dest: &std::path::Path) -> Result<u64> {
        self.reconstruct_to_path_with_cancel(ptr, dest, &CancellationToken::new())
            .await
    }

    pub(crate) async fn reconstruct_to_path_with_cancel(
        &self,
        ptr: &Pointer,
        dest: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        self.reconstruct_writer(
            ptr,
            |_| Ok(std::fs::File::create(dest)?),
            None,
            None,
            cancel,
        )
        .await
    }

    /// Reconstruct `[start, end)` into `dest` without buffering the selected range.
    ///
    /// The range is clamped to the pointer's declared size. Partial reconstruction
    /// verifies the selected Xet chunks and exact output length, but cannot verify
    /// the pointer's whole-file hash because unread bytes are not reconstructed.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed ranges, unavailable or corrupt Xet data,
    /// output-length mismatches, or destination I/O failures.
    pub async fn reconstruct_range_to_path(
        &self,
        ptr: &Pointer,
        start: u64,
        end: u64,
        dest: &std::path::Path,
    ) -> Result<u64> {
        let (start, end) = checked_range(ptr.size, start, end, "reconstruct_range_to_path")?;
        self.reconstruct_writer(
            ptr,
            |_| Ok(std::fs::File::create(dest)?),
            Some((FileRange::new(start, end), XorbReadMode::Selective)),
            None,
            &CancellationToken::new(),
        )
        .await
    }

    /// Reconstruct a pointer into a blocking writer and verify its hash.
    pub async fn reconstruct_to_writer<W>(&self, ptr: &Pointer, writer: W) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.reconstruct_to_writer_with_cancel(ptr, writer, None, &CancellationToken::new())
            .await
    }

    /// Reconstruct into a writer with caller-owned cancellation and lookup lifetime.
    pub async fn reconstruct_to_writer_with_cancel<W>(
        &self,
        ptr: &Pointer,
        writer: W,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.reconstruct_writer(ptr, |_| Ok(writer), None, file_index_lookup, cancel)
            .await
    }

    /// Reconstruct an exact range into a writer with caller-owned cancellation.
    ///
    /// Rejects ranges outside the pointer size. Verifies chunks and output size,
    /// not the whole-file hash. The writer must provide bounded backpressure.
    pub async fn reconstruct_range_to_writer_with_cancel<W>(
        &self,
        ptr: &Pointer,
        range: std::ops::Range<u64>,
        writer: W,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        self.reconstruct_range_writer(
            ptr,
            range,
            |_| Ok(writer),
            file_index_lookup,
            cancel,
            XorbReadMode::SelectiveCdn,
        )
        .await
    }

    async fn reconstruct_range_writer<W>(
        &self,
        ptr: &Pointer,
        range: std::ops::Range<u64>,
        open_writer: impl FnOnce(&CancellationToken) -> Result<W> + Send,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
        mode: XorbReadMode,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        if range.start > range.end || range.end > ptr.size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "reconstruction range is outside the declared file size",
            )
            .into());
        }
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        if range.is_empty() {
            return Ok(0);
        }
        self.reconstruct_writer(
            ptr,
            open_writer,
            Some((FileRange::new(range.start, range.end), mode)),
            file_index_lookup,
            cancel,
        )
        .await
    }

    /// Stream an exact range with bounded backpressure and drop cancellation.
    ///
    /// Selected Xet chunks and the exact output length are verified. Source or
    /// integrity failures discovered after delivery starts are returned by the
    /// stream, so callers must consume it through successful EOF. Queued bytes
    /// and EOF require a current retention claim and online grant where bound.
    pub fn reconstruct_range_stream(
        &self,
        ptr: &Pointer,
        range: std::ops::Range<u64>,
    ) -> Result<ReconstructionStream> {
        stream::reconstruct_range(self, ptr.clone(), range)
    }

    /// Prepare a verified content stream and its worker for a retained catalog.
    ///
    /// The worker closes an operation-owned lookup when present. The caller must
    /// drain the worker with the transfer's admission.
    fn prepare_captured_range_stream(
        &self,
        pointer: &Pointer,
        range: std::ops::Range<u64>,
        lookup: Option<SharedFileIndexLookup>,
        cancel: &CancellationToken,
        mode: XorbReadMode,
    ) -> Result<(ReconstructionStream, ReconstructionWork)> {
        let mut pointer = pointer.clone();
        // A pointer hint can name any shard in the physical store. The captured
        // repository catalog is the only source allowed for this read.
        pointer.shard_hint = None;
        let full = range == (0..pointer.size);
        let size = range.end.saturating_sub(range.start);
        let hash = pointer.file_hash;
        let (stream, work) = stream::prepare(self, pointer, range, lookup, cancel.clone(), mode)?;
        Ok((verify_reconstruction_stream(stream, size, hash, full), work))
    }

    async fn reconstruct_writer<W>(
        &self,
        ptr: &Pointer,
        open_writer: impl FnOnce(&CancellationToken) -> Result<W> + Send,
        range: Option<(FileRange, XorbReadMode)>,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        crate::read_retention::read(self.retention.as_ref(), cancel, |pin, cancel| async move {
            self.reconstruct_pinned_writer(ptr, open_writer, range, file_index_lookup, &cancel, pin)
                .await
        })
        .await
    }

    async fn reconstruct_pinned_writer<W>(
        &self,
        ptr: &Pointer,
        open_writer: impl FnOnce(&CancellationToken) -> Result<W> + Send,
        range: Option<(FileRange, XorbReadMode)>,
        file_index_lookup: Option<&SharedFileIndexLookup>,
        cancel: &CancellationToken,
        pin: Option<Arc<crab_coordination::read_retention_runtime::ReadRetentionPin>>,
    ) -> Result<u64>
    where
        W: Write + Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        // A rejected retained read must not create or truncate its file.
        let writer = open_writer(cancel)?;
        let (range, mode) = range.map_or((None, XorbReadMode::Whole), |(range, mode)| {
            (Some(range), mode)
        });
        let expected_size = range.map_or(ptr.size, |range| range.end - range.start);
        if range.is_some() && expected_size == 0 {
            return Ok(0);
        }
        let file_hash = MerkleHash::from(ptr.file_hash);
        let client = self
            .store_client_for_pointer(ptr, file_index_lookup)
            .with_xorb_read_mode(mode)
            .with_read_retention(pin)
            .with_cancellation(cancel.clone());
        if range.is_none() {
            self.preflight_shard_coverage(&client, ptr).await?;
        }

        let (actual_hash, bytes_written) = self
            .reconstruct_bounded_to_writer(client, file_hash, writer, range, expected_size, cancel)
            .await?;

        if let Some(actual_hash) = actual_hash
            && actual_hash != ptr.file_hash
        {
            return Err(ReadError::HashMismatch {
                requested: crab_types::pointer::hex_encode(&ptr.file_hash),
                actual: crab_types::pointer::hex_encode(&actual_hash),
            });
        }
        if bytes_written != expected_size {
            return Err(ReadError::CorruptObject {
                path: file_hash.hex(),
                reason: format!(
                    "reconstruction size mismatch: expected {}, got {}",
                    expected_size, bytes_written
                ),
            });
        }
        Ok(bytes_written)
    }

    /// Reconstruct bytes covering `[start, end)` of the original file.
    pub async fn reconstruct_range_from_pointer(
        &self,
        pointer_bytes: &[u8],
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        let ptr = Pointer::parse(pointer_bytes)?;
        let (start, end) = checked_range(ptr.size, start, end, "reconstruct_range_from_pointer")?;
        if start >= end {
            return Ok(Vec::new());
        }

        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        self.reconstruct_range_with_cancel(&ptr, start..end, &cancel)
            .await
    }

    pub(crate) async fn reconstruct_range_with_cancel(
        &self,
        ptr: &Pointer,
        range: std::ops::Range<u64>,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>> {
        let buffer = ReconstructionBuffer::new(range.end - range.start)?;
        let file_hash = MerkleHash::from(ptr.file_hash);

        let outcome = self
            .reconstruct_range_to_writer_with_cancel(ptr, range, buffer.writer(), None, cancel)
            .await
            .map(|_| ());
        buffer.finish(outcome, &file_hash)
    }

    fn store_client_for_pointer(
        &self,
        ptr: &Pointer,
        file_index_lookup: Option<&SharedFileIndexLookup>,
    ) -> StoreClient {
        let file_hash = MerkleHash::from(ptr.file_hash);
        let mut client = self.store_client();
        if let Some(file) = &self.projection_file {
            return client.with_projection_file(Arc::clone(file));
        }
        if let Some(lookup) = file_index_lookup
            .cloned()
            .or_else(|| self.file_index_lookup.clone())
        {
            client = client.with_file_index_lookup(lookup);
        }
        match ptr.shard_hint {
            Some(hint) => client.with_shard_hint(file_hash, MerkleHash::from(hint)),
            None => client,
        }
    }

    async fn reconstruct_file(&self, ptr: &Pointer) -> Result<Vec<u8>> {
        let buffer = ReconstructionBuffer::new(ptr.size)?;
        let cancel = CancellationToken::new();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let outcome = self
            .reconstruct_to_writer_with_cancel(ptr, buffer.writer(), None, &cancel)
            .await
            .map(|_| ());
        buffer.finish(outcome, &MerkleHash::from(ptr.file_hash))
    }

    async fn reconstruct_to_writer_unverified<W>(
        &self,
        client: StoreClient,
        file_hash: MerkleHash,
        writer: W,
        range: Option<FileRange>,
        cancel: &CancellationToken,
    ) -> Result<()>
    where
        W: Write + Send + 'static,
    {
        let xet_context = XetContext::default()?;
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        // Attach observations after advisory preflight, and never to the shared
        // hydrator: concurrent reconstructions must not inherit each other's errors.
        let failures = Arc::new(crate::error::OperationFailures::default());
        let client = match self.chunk_cache.clone() {
            Some(cache) => {
                client.with_chunk_cache(cache, xet_context.config.data.default_prefix.clone())
            }
            None => client,
        };
        let client: Arc<dyn xet_client::cas_client::Client> =
            Arc::new(client.with_operation(Arc::clone(&failures), cancel.clone()));
        let output = output::OutputOwner::new(writer);
        let writer = output.writer(Arc::clone(&failures));
        let reconstructor =
            xet_data::file_reconstruction::FileReconstructor::new(&xet_context, &client, file_hash)
                .with_config(largest_term_blocks(&xet_context.config.reconstruction))
                .with_buffer_semaphore(Arc::clone(&self.buffer_semaphore))
                .with_cancellation_token(cancel.child_token());
        let reconstructor = match range {
            Some(range) => reconstructor.with_byte_range(range),
            None => reconstructor,
        };
        let outcome = reconstructor.reconstruct_to_writer(writer).await;
        drop(output);
        if let Err(error) = outcome {
            let source = failures.finish(error);
            if !source.has_writer_error() && (cancel.is_cancelled() || source.is_cancelled()) {
                return Err(ReadError::Cancelled);
            }
            return Err(ReadError::Reconstruction {
                file_hash: file_hash.hex(),
                source,
            });
        }
        // Xet returns Ok(0) for cancellation without a recorded error. Preserve
        // that outcome before incomplete output becomes a hash/size failure.
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        Ok(())
    }

    async fn reconstruct_bounded_to_writer<W>(
        &self,
        client: StoreClient,
        file_hash: MerkleHash,
        writer: W,
        range: Option<FileRange>,
        expected_size: u64,
        cancel: &CancellationToken,
    ) -> Result<(Option<[u8; 32]>, u64)>
    where
        W: Write + Send + 'static,
    {
        let tap_state = Arc::new(std::sync::Mutex::new(GenericHasherTapState {
            writer: Some(writer),
            hasher: range.is_none().then(blake3::Hasher::new),
            bytes_written: 0,
            expected_size,
            exceeded: false,
        }));
        let _writer_owner = GenericHasherTapOwner(Arc::clone(&tap_state));
        let writer = GenericHasherTap {
            shared: Arc::clone(&tap_state),
        };

        let operation_cancel = cancel.child_token();
        let _cancel_on_drop = operation_cancel.clone().drop_guard();
        let outcome = self
            .reconstruct_to_writer_unverified(client, file_hash, writer, range, &operation_cancel)
            .await;

        let mut guard = tap_state
            .lock()
            .map_err(|_| ReadError::internal("hasher tap poisoned"))?;
        let mut writer = guard.writer.take();
        if guard.exceeded {
            return Err(ReadError::CorruptObject {
                path: file_hash.hex(),
                reason: format!(
                    "reconstruction exceeds declared output size of {expected_size} bytes"
                ),
            });
        }
        outcome?;
        if let Some(writer) = writer.as_mut() {
            // A final-flush failure follows written output, just like an
            // Xet writer failure; retain the same source and replay policy.
            writer.flush().map_err(|error| ReadError::Reconstruction {
                file_hash: file_hash.hex(),
                source: crate::error::ReconstructionError::from(
                    xet_data::file_reconstruction::FileReconstructionError::from(error),
                ),
            })?;
        }
        drop(writer);
        let hash = guard
            .hasher
            .as_ref()
            .map(|hasher| *hasher.finalize().as_bytes());
        Ok((hash, guard.bytes_written))
    }

    async fn preflight_shard_coverage(&self, client: &StoreClient, ptr: &Pointer) -> Result<()> {
        use xet_client::cas_client::Client;
        let file_hash = MerkleHash::from(ptr.file_hash);
        let info = match client.get_file_reconstruction_info(&file_hash).await {
            Ok(Some((info, _))) => info,
            Err(error) => {
                let source = crate::error::ReconstructionError::from(
                    xet_data::file_reconstruction::FileReconstructionError::from(error),
                );
                if crate::error::terminal_read_failure(&source) {
                    return Err(ReadError::Reconstruction {
                        file_hash: file_hash.hex(),
                        source,
                    });
                }
                return Ok(());
            }
            Ok(None) => return Ok(()),
        };

        let covered = info
            .segments
            .iter()
            .try_fold(0_u64, |total, segment| {
                total.checked_add(u64::from(segment.unpacked_segment_bytes))
            })
            .ok_or_else(|| ReadError::CorruptObject {
                path: file_hash.hex(),
                reason: "reconstruction coverage size overflow".into(),
            })?;
        if covered >= ptr.size {
            return Ok(());
        }

        let example = info.segments.first().map_or_else(
            || (0, String::new()),
            |s| (s.chunk_index_start, s.xorb_hash.hex()),
        );

        Err(ReadError::IncompleteShardReconstruction {
            file_hash: file_hash.hex(),
            uncovered_chunks: 1,
            example_chunk_hash: example.1,
            example_chunk_index: example.0,
        })
    }
}

fn checked_range(size: u64, start: u64, end: u64, operation: &str) -> Result<(u64, u64)> {
    if end < start {
        return Err(ReadError::internal(format!(
            "{operation}: end ({end}) < start ({start})"
        )));
    }
    Ok((start.min(size), end.min(size)))
}

/// Query a reconstruction's terms in Xet's largest blocks.
///
/// Xet splits a term that crosses a block boundary, and each part of a
/// whole-xorb read downloads the complete xorb. Xet ends each block at the
/// requested range or the end of the file, and Crab answers block queries from
/// the file's captured shard, so a larger block costs nothing extra. Blocks stay
/// within Xet's maximum: a block keeps each downloaded xorb range in memory
/// until the last of its terms that reads the range is written.
fn largest_term_blocks(config: &ReconstructionConfig) -> ReconstructionConfig {
    ReconstructionConfig {
        min_reconstruction_fetch_size: config.max_reconstruction_fetch_size,
        ..config.clone()
    }
}

fn fixed_hydrate_concurrency(concurrency: usize) -> Result<Arc<AdaptiveConcurrencyController>> {
    let context = XetContext::default()?;
    Ok(AdaptiveConcurrencyController::new_fixed(
        context,
        HYDRATE_CONCURRENCY_TAG,
        concurrency,
    ))
}

struct GenericHasherTapState<W: Write> {
    writer: Option<W>,
    hasher: Option<blake3::Hasher>,
    bytes_written: u64,
    expected_size: u64,
    exceeded: bool,
}

impl<W: Write> GenericHasherTapState<W> {
    fn admit_write(&mut self, mut lengths: impl Iterator<Item = usize>) -> std::io::Result<()> {
        let total = lengths.try_fold(self.bytes_written, |total, len| {
            total.checked_add(len as u64)
        });
        if self.exceeded || total.is_none_or(|total| total > self.expected_size) {
            self.exceeded = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "reconstructed output exceeds declared size",
            ));
        }
        Ok(())
    }
}

struct GenericHasherTapOwner<W: Write>(Arc<std::sync::Mutex<GenericHasherTapState<W>>>);

impl<W: Write> Drop for GenericHasherTapOwner<W> {
    fn drop(&mut self) {
        // Xet may retain tap clones after cancellation. Ownership stays here
        // so returning or dropping this future closes the actual destination.
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(state.writer.take());
    }
}

struct GenericHasherTap<W: Write> {
    shared: Arc<std::sync::Mutex<GenericHasherTapState<W>>>,
}

fn hash_vectored_prefix(
    hasher: &mut blake3::Hasher,
    bufs: &[std::io::IoSlice<'_>],
    mut written: usize,
) {
    for buf in bufs {
        if written == 0 {
            break;
        }
        let take = written.min(buf.len());
        hasher.update(&buf[..take]);
        written -= take;
    }
}

impl<W: Write> Write for GenericHasherTap<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("hasher tap mutex poisoned"))?;
        guard.admit_write(std::iter::once(buf.len()))?;
        let written = guard
            .writer
            .as_mut()
            .ok_or_else(|| std::io::Error::other("hasher tap: writer already taken"))?
            .write(buf)?;
        if let Some(hasher) = &mut guard.hasher {
            hasher.update(&buf[..written]);
        }
        guard.bytes_written += written as u64;
        Ok(written)
    }

    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("hasher tap mutex poisoned"))?;
        let lengths = bufs.iter().map(|buf| buf.len());
        guard.admit_write(lengths)?;
        let written = guard
            .writer
            .as_mut()
            .ok_or_else(|| std::io::Error::other("hasher tap: writer already taken"))?
            .write_vectored(bufs)?;
        if let Some(hasher) = &mut guard.hasher {
            hash_vectored_prefix(hasher, bufs, written);
        }
        guard.bytes_written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("hasher tap mutex poisoned"))?;
        match guard.writer.as_mut() {
            Some(writer) => writer.flush(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{IoSlice, Write};
    use std::sync::{Arc, Mutex};

    use super::{GenericHasherTap, GenericHasherTapState};

    #[derive(Debug)]
    struct RejectFullXorbReads {
        inner: Arc<dyn object_store::ObjectStore>,
        reject_head: bool,
    }

    impl std::fmt::Display for RejectFullXorbReads {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("RejectFullXorbReads")
        }
    }

    #[async_trait::async_trait]
    impl object_store::ObjectStore for RejectFullXorbReads {
        async fn put_opts(
            &self,
            location: &object_store::path::Path,
            payload: object_store::PutPayload,
            options: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.inner.put_opts(location, payload, options).await
        }

        async fn put_multipart_opts(
            &self,
            location: &object_store::path::Path,
            options: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.inner.put_multipart_opts(location, options).await
        }

        async fn get_opts(
            &self,
            location: &object_store::path::Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            if ((!options.head && options.range.is_none()) || (options.head && self.reject_head))
                && location.as_ref().contains("/xorbs/")
            {
                return Err(object_store::Error::Generic {
                    store: "RejectFullXorbReads",
                    source: Box::new(std::io::Error::other(
                        "test forbids this native xorb request",
                    )),
                });
            }
            self.inner.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: futures_util::stream::BoxStream<
                'static,
                object_store::Result<object_store::path::Path>,
            >,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
        {
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
        {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &object_store::path::Path,
            to: &object_store::path::Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    pub(super) async fn reconstruction_fixture(
        root: &std::path::Path,
        corrupt_origin: bool,
    ) -> (super::ShardHydrator, crab_types::pointer::Pointer, Vec<u8>) {
        let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        reconstruction_fixture_with_origin(root, corrupt_origin, origin).await
    }

    pub(super) async fn reconstruction_fixture_with_origin(
        root: &std::path::Path,
        corrupt_origin: bool,
        origin: crab_storage::Store,
    ) -> (super::ShardHydrator, crab_types::pointer::Pointer, Vec<u8>) {
        reconstruction_fixture_with_recipe(root, corrupt_origin, origin, &[(0, 4)]).await
    }

    async fn reconstruction_fixture_with_recipe(
        root: &std::path::Path,
        corrupt_origin: bool,
        origin: crab_storage::Store,
        recipe: &[(u32, u32)],
    ) -> (super::ShardHydrator, crab_types::pointer::Pointer, Vec<u8>) {
        use crab_xet::shard::{
            FileDataSequenceEntry, FileDataSequenceHeader, MDBFileInfo, MDBXorbInfo, ShardWriter,
            XorbChunkSequenceEntry, XorbChunkSequenceHeader,
        };
        use crab_xet::xorb::builder::{RunId, XorbBuilder};

        const CHUNK_SIZE: usize = 32 * 1024;
        let payloads = (0_u8..4)
            .map(|value| vec![42 + value; CHUNK_SIZE])
            .collect::<Vec<_>>();
        let data = recipe
            .iter()
            .flat_map(|&(start, end)| payloads[start as usize..end as usize].iter().flatten())
            .copied()
            .collect::<Vec<_>>();
        let chunks = payloads
            .into_iter()
            .map(|payload| crab_xet::xorb::format::Chunk::new(bytes::Bytes::from(payload)))
            .collect::<Vec<_>>();
        let mut builder = XorbBuilder::new();
        for chunk in &chunks {
            builder.push(chunk, RunId(0)).unwrap();
        }
        let xorb = builder.finalize().unwrap().remove(0);
        let file_hash = *blake3::hash(&data).as_bytes();
        let mut shard = ShardWriter::new();
        shard
            .add_xorb(Arc::new(MDBXorbInfo {
                metadata: XorbChunkSequenceHeader::new(
                    xorb.hash,
                    chunks.len() as u32,
                    chunks.len() * CHUNK_SIZE,
                ),
                chunks: chunks
                    .iter()
                    .scan(0_u32, |offset, chunk| {
                        let entry = XorbChunkSequenceEntry::new(
                            chunk.hash,
                            chunk.data.len() as u32,
                            *offset,
                        );
                        *offset += chunk.data.len() as u32;
                        Some(entry)
                    })
                    .collect(),
            }))
            .unwrap();
        shard
            .add_file(MDBFileInfo {
                metadata: FileDataSequenceHeader::new(
                    file_hash.into(),
                    recipe.len() as u32,
                    false,
                    false,
                ),
                segments: recipe
                    .iter()
                    .map(|&(start, end)| {
                        let bytes = (end - start) * CHUNK_SIZE as u32;
                        FileDataSequenceEntry::new(xorb.hash, bytes, start, end)
                    })
                    .collect(),
                verification: vec![],
                metadata_ext: None,
            })
            .unwrap();
        let (shard_bytes, shard_hash) = shard.finalize().unwrap();
        let hydrator = runtime_with_origin(root, 1024 * 1024, origin);
        hydrator
            .store
            .origin()
            .put(&hydrator.router.shard_path(&shard_hash), shard_bytes.into())
            .await
            .unwrap();
        let mut xorb_bytes = xorb.bytes.to_vec();
        if corrupt_origin {
            *xorb_bytes.last_mut().unwrap() ^= 0xFF;
        }
        hydrator
            .store
            .origin()
            .put(&hydrator.router.xorb_path(&xorb.hash), xorb_bytes.into())
            .await
            .unwrap();
        let pointer = crab_types::pointer::Pointer {
            file_hash,
            size: data.len() as u64,
            shard_hint: Some(shard_hash.into()),
        };
        (hydrator, pointer, data)
    }

    fn source_of<'a, T: std::error::Error + 'static>(
        error: &'a (dyn std::error::Error + 'static),
    ) -> Option<&'a T> {
        let mut current = Some(error);
        while let Some(error) = current {
            if let Some(source) = error.downcast_ref::<T>() {
                return Some(source);
            }
            current = error.source();
        }
        None
    }

    #[derive(Debug, thiserror::Error)]
    #[error("restore denied for {path}")]
    struct RestoreDenied {
        path: String,
    }

    struct FailingAvailability {
        calls: std::sync::atomic::AtomicUsize,
        cancel: Option<tokio_util::sync::CancellationToken>,
        reports_cancelled: bool,
    }

    #[async_trait::async_trait]
    impl crate::XorbAvailability for FailingAvailability {
        async fn ensure_available(&self, path: &object_store::path::Path) -> crate::Result<()> {
            if path.to_string().contains("shards/") {
                return Ok(());
            }
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
            if self.reports_cancelled {
                return Err(crate::ReadError::Cancelled);
            }
            Err(crate::ReadError::availability(RestoreDenied {
                path: path.to_string(),
            }))
        }
    }

    #[tokio::test]
    async fn reconstruction_preserves_origin_integrity_source() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), true).await;
        let error = hydrator
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap_err();
        let source = source_of::<crab_cache_store::CacheStoreError>(&error)
            .unwrap_or_else(|| panic!("missing origin-integrity source in {error:#?}"));
        assert!(matches!(
            source,
            crab_cache_store::CacheStoreError::OriginIntegrity { .. }
        ));
        assert!(source_of::<crab_cache::CacheError>(&error).is_some());
    }

    #[tokio::test]
    async fn reconstruction_preserves_availability_source() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let availability = Arc::new(FailingAvailability {
            calls: std::sync::atomic::AtomicUsize::new(0),
            cancel: None,
            reports_cancelled: false,
        });
        let hydrator = hydrator.with_availability(availability.clone());
        let error = hydrator
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap_err();
        let source = source_of::<RestoreDenied>(&error)
            .unwrap_or_else(|| panic!("missing availability source in {error:#?}"));
        assert!(source.path.contains("/xorbs/"));
        assert_eq!(
            availability.calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_reconstruction_failures_retain_availability_source_on_every_surface() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let availability = Arc::new(FailingAvailability {
            calls: std::sync::atomic::AtomicUsize::new(0),
            cancel: None,
            reports_cancelled: false,
        });
        let hydrator = hydrator.with_availability(availability);
        for attempt in 0..256 {
            let error = match attempt % 3 {
                0 => hydrator
                    .reconstruct_from_pointer(&pointer.serialize())
                    .await
                    .unwrap_err(),
                1 => hydrator
                    .reconstruct_to_writer(&pointer, std::io::sink())
                    .await
                    .unwrap_err(),
                _ => hydrator
                    .reconstruct_range_from_pointer(&pointer.serialize(), 0, 1024)
                    .await
                    .unwrap_err(),
            };
            assert!(
                source_of::<RestoreDenied>(&error).is_some(),
                "attempt {attempt} lost the availability source: {error:#?}"
            );
        }
    }

    struct FailingWriter(Arc<std::sync::atomic::AtomicBool>);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "writer denied",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Drop for FailingWriter {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct FailingFlush {
        calls: usize,
        fail_on: usize,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Write for FailingFlush {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.calls += 1;
            if self.calls == self.fail_on {
                return Err(std::io::Error::other("flush failed"));
            }
            Ok(())
        }
    }

    impl Drop for FailingFlush {
        fn drop(&mut self) {
            self.dropped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn upstream_and_final_flush_failures_share_writer_error_policy() {
        for fail_on in [1, 2] {
            let directory = tempfile::tempdir().unwrap();
            let (hydrator, pointer, _) =
                reconstruction_fixture(&directory.path().join("cache"), false).await;
            let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let writer = FailingFlush {
                calls: 0,
                fail_on,
                dropped: dropped.clone(),
            };
            let error = hydrator
                .reconstruct_to_writer(&pointer, writer)
                .await
                .unwrap_err();
            assert!(matches!(error, crate::ReadError::Reconstruction { .. }));
            assert_eq!(
                source_of::<std::io::Error>(&error).unwrap().to_string(),
                "flush failed"
            );
            assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn reconstruction_preserves_writer_error_and_releases_writer() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let error = hydrator
            .reconstruct_to_writer(&pointer, FailingWriter(dropped.clone()))
            .await
            .unwrap_err();
        assert_eq!(
            source_of::<std::io::Error>(&error).unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancellation_during_availability_releases_writer() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let cancel = tokio_util::sync::CancellationToken::new();
        let availability = Arc::new(FailingAvailability {
            calls: std::sync::atomic::AtomicUsize::new(0),
            cancel: Some(cancel.clone()),
            reports_cancelled: false,
        });
        let hydrator = hydrator.with_availability(availability.clone());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let error = hydrator
            .reconstruct_to_writer_with_cancel(
                &pointer,
                FailingWriter(dropped.clone()),
                None,
                &cancel,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, crate::ReadError::Cancelled));
        assert_eq!(
            availability.calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn dropping_reconstruction_closes_writer_while_source_is_pending() {
        struct PendingAvailability(tokio::sync::Notify);

        #[async_trait::async_trait]
        impl crate::XorbAvailability for PendingAvailability {
            async fn ensure_available(&self, _: &object_store::path::Path) -> crate::Result<()> {
                self.0.notify_one();
                std::future::pending().await
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let availability = Arc::new(PendingAvailability(tokio::sync::Notify::new()));
        let hydrator = hydrator.with_availability(availability.clone());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut reconstruction =
            Box::pin(hydrator.reconstruct_to_writer(&pointer, FailingWriter(dropped.clone())));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                result = &mut reconstruction => panic!("pending source unexpectedly completed: {result:?}"),
                () = availability.0.notified() => {}
            }
        }).await.unwrap();
        drop(reconstruction);
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn reconstruction_fixture_returns_byte_identical_content() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, original) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        assert_eq!(
            hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await
                .unwrap(),
            original
        );
    }

    #[tokio::test]
    async fn reconstruction_handles_repeated_xorb_starts_with_different_lengths() {
        let directory = tempfile::tempdir().unwrap();
        let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let (hydrator, pointer, original) = reconstruction_fixture_with_recipe(
            &directory.path().join("cache"),
            false,
            origin,
            &[(0, 1), (0, 3)],
        )
        .await;
        let pointer = pointer.serialize();
        let start = 1024;
        let end = 3 * 32 * 1024 + 1024;
        assert_eq!(
            hydrator
                .reconstruct_range_from_pointer(&pointer, start as u64, end as u64)
                .await
                .unwrap(),
            original[start..end],
        );
        assert_eq!(
            hydrator.reconstruct_from_pointer(&pointer).await.unwrap(),
            original,
        );
    }

    #[tokio::test]
    async fn largest_term_blocks_download_a_split_xorb_once_per_block() {
        use xet_data::file_reconstruction::FileReconstructor;
        use xet_runtime::config::ReconstructionConfig;

        // The fixture's file is one term over four 32 KiB chunks. Xet splits
        // it at each block boundary, and each part of a whole-xorb read
        // downloads the complete xorb.
        let blocks = |max: u64| ReconstructionConfig {
            min_reconstruction_fetch_size: (32 * 1024).into(),
            max_reconstruction_fetch_size: max.into(),
            min_prefetch_buffer: (32 * 1024).into(),
            ..ReconstructionConfig::default()
        };
        let configs = [
            blocks(32 * 1024),
            super::largest_term_blocks(&blocks(1024 * 1024)),
            super::largest_term_blocks(&blocks(64 * 1024)),
        ];
        let mut xorb_reads = Vec::new();
        for config in configs {
            let directory = tempfile::tempdir().unwrap();
            let origin = Arc::new(crab_storage::test_support::CountingObjectStore::new(
                Arc::new(object_store::memory::InMemory::new()),
            ));
            let (hydrator, pointer, _) = reconstruction_fixture_with_origin(
                &directory.path().join("cache"),
                false,
                crab_storage::Store::new(origin.clone()),
            )
            .await;
            let client: Arc<dyn xet_client::cas_client::Client> =
                Arc::new(hydrator.store_client_for_pointer(&pointer, None));
            let context = xet_runtime::core::XetContext::default().unwrap();
            let file_hash = crab_xet::hash::MerkleHash::from(pointer.file_hash);
            // Load the file's shard first so the count covers only xorb reads.
            client.get_reconstruction(&file_hash, None).await.unwrap();
            let before = origin.counts().full;
            FileReconstructor::new(&context, &client, file_hash)
                .with_config(&config)
                .reconstruct_to_writer(std::fs::File::create(directory.path().join("out")).unwrap())
                .await
                .unwrap();
            xorb_reads.push(origin.counts().full - before);
        }
        // Fixed 32 KiB blocks, one block, and blocks capped at 64 KiB.
        assert_eq!(xorb_reads, [4, 1, 2]);
    }

    #[tokio::test]
    async fn closed_retention_rejects_even_warm_reconstruction() {
        use crab_coordination::read_retention::{ReadRetentionLease, RetainedReadRoot};
        use crab_coordination::read_retention_runtime::ReadRetentionSession;

        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, original) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let session = ReadRetentionSession::default();
        let root = RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap();
        let lease = ReadRetentionLease::create(
            Arc::new(object_store::memory::InMemory::new()),
            "repo/v2/readers/owner/claim".into(),
            root,
        )
        .await
        .unwrap();
        let hydrator =
            hydrator.with_read_retention(session.capture().unwrap().retain(lease).unwrap());
        assert_eq!(
            hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await
                .unwrap(),
            original
        );
        session.shutdown().await.unwrap();
        assert!(matches!(
            hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await,
            Err(crate::ReadError::Retention(_))
        ));
    }

    #[tokio::test]
    async fn closed_retention_preserves_file_destinations() {
        use crab_coordination::read_retention::{ReadRetentionLease, RetainedReadRoot};
        use crab_coordination::read_retention_runtime::ReadRetentionSession;

        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, original) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let session = ReadRetentionSession::default();
        let root = RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap();
        let lease = ReadRetentionLease::create(
            Arc::new(object_store::memory::InMemory::new()),
            "repo/v2/readers/owner/claim".into(),
            root,
        )
        .await
        .unwrap();
        let hydrator =
            hydrator.with_read_retention(session.capture().unwrap().retain(lease).unwrap());
        let destination = directory.path().join("selected");
        let written = hydrator
            .reconstruct_range_to_path(&pointer, 1024, 8192, &destination)
            .await
            .unwrap();
        assert_eq!(written, 8192 - 1024);
        assert_eq!(std::fs::read(&destination).unwrap(), original[1024..8192]);

        session.shutdown().await.unwrap();
        std::fs::write(&destination, b"existing data").unwrap();
        for range in [Some((1024, 8192)), Some((7, 7)), None] {
            let result = match range {
                Some((start, end)) => {
                    hydrator
                        .reconstruct_range_to_path(&pointer, start, end, &destination)
                        .await
                }
                None => hydrator.reconstruct_to_path(&pointer, &destination).await,
            };
            assert!(
                matches!(result, Err(crate::ReadError::Retention(_))),
                "{result:?}"
            );
            assert_eq!(std::fs::read(&destination).unwrap(), b"existing data");
        }
    }

    #[tokio::test]
    async fn retained_reconstruction_drains_source_workers_before_releasing_claim() {
        use crab_coordination::read_retention::{
            ReadRetentionLease, RetainedReadRoot, load_read_retention_root,
        };
        use crab_coordination::read_retention_runtime::ReadRetentionSession;

        struct PendingXorb(tokio::sync::Notify);
        #[async_trait::async_trait]
        impl crate::XorbAvailability for PendingXorb {
            async fn ensure_available(&self, path: &object_store::path::Path) -> crate::Result<()> {
                if path.as_ref().contains("shards/") {
                    return Ok(());
                }
                self.0.notify_one();
                std::future::pending().await
            }
        }

        for abandon in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let (hydrator, pointer, _) =
                reconstruction_fixture(&directory.path().join("cache"), false).await;
            let availability = Arc::new(PendingXorb(tokio::sync::Notify::new()));
            let session = ReadRetentionSession::default();
            let store: Arc<dyn object_store::ObjectStore> =
                Arc::new(object_store::memory::InMemory::new());
            let path = object_store::path::Path::from("repo/v2/readers/owner/claim");
            let root =
                RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap();
            let lease = ReadRetentionLease::create(store.clone(), path.clone(), root)
                .await
                .unwrap();
            let hydrator = hydrator
                .with_read_retention(session.capture().unwrap().retain(lease).unwrap())
                .with_availability(availability.clone());
            let mut read = Box::pin(hydrator.reconstruct_to_writer(&pointer, std::io::sink()));
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::select! {
                    result = &mut read => panic!("source completed before shutdown: {result:?}"),
                    () = availability.0.notified() => {}
                }
            })
            .await
            .unwrap();
            assert!(
                load_read_retention_root(&store, &path)
                    .await
                    .unwrap()
                    .is_some()
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                if abandon {
                    drop(read);
                    session.shutdown().await.unwrap();
                } else {
                    let (read, shutdown) = tokio::join!(read, session.shutdown());
                    assert!(matches!(read, Err(crate::ReadError::Retention(_))));
                    shutdown.unwrap();
                }
            })
            .await
            .unwrap();
            assert!(
                load_read_retention_root(&store, &path)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    async fn capture_fixture_catalog(
        hydrator: &super::ShardHydrator,
        pointer: &crab_types::pointer::Pointer,
    ) -> crab_metadata::file_index_lookup::SharedFileIndexLookup {
        let shard_hash = pointer.shard_hint.expect("fixture shard hint");
        let file_hash = crab_xet::hash::MerkleHash::from(pointer.file_hash);
        let mut catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
        catalog
            .insert_file(
                file_hash.hex(),
                crab_metadata::capsule_protocol::FileCatalogEntry::new(
                    pointer.size,
                    crab_xet::hash::MerkleHash::from(shard_hash).hex(),
                ),
            )
            .unwrap();
        let router = crab_storage::StoreLayout::with_global_prefix(
            hydrator.store.origin().clone(),
            hydrator.router.repo_prefix().to_owned(),
            hydrator.router.global_prefix().to_owned(),
        );
        let (body, _) = router
            .store()
            .get_with_etag(&router.shard_path(&crab_xet::hash::MerkleHash::from(shard_hash)))
            .await
            .unwrap();
        let mut chunks = std::collections::BTreeMap::<_, Vec<_>>::new();
        crab_xet::shard_parse::visit_xorb_chunks_from_reader(
            &mut std::io::Cursor::new(&body),
            |xorb, _, chunk, size| {
                chunks.entry(xorb).or_default().push(
                    crab_metadata::capsule_protocol::XorbChunkEntry::new(chunk.hex(), size),
                );
                Ok(())
            },
        )
        .unwrap();
        let xorb_hashes = chunks.keys().map(|hash| hash.hex()).collect();
        catalog
            .insert_shard(
                crab_xet::hash::MerkleHash::from(shard_hash).hex(),
                crab_metadata::capsule_protocol::ShardCatalogEntry::new(
                    body.len() as u64,
                    xorb_hashes,
                ),
            )
            .unwrap();
        for (hash, entries) in chunks {
            let (body, _) = router
                .store()
                .get_with_etag(&router.xorb_path(&hash))
                .await
                .unwrap();
            catalog
                .insert_xorb(
                    hash.hex(),
                    crab_metadata::capsule_protocol::XorbCatalogEntry::new(
                        body.len() as u64,
                        blake3::hash(&body).to_hex().to_string(),
                        entries,
                    ),
                )
                .unwrap();
        }
        let pack = crab_metadata::capsule_protocol::CapsuleGitPack::new(
            bytes::Bytes::from_static(b"pack"),
            bytes::Bytes::from_static(b"index"),
            bytes::Bytes::from_static(b"reverse"),
            bytes::Bytes::from_static(b"locator"),
            "1".repeat(40),
            1,
        )
        .unwrap();
        let source = crab_metadata::capsule_protocol::PackLayer::build(&pack)
            .unwrap()
            .source_descriptor()
            .unwrap();
        let checkpoint = crab_metadata::capsule_protocol::LayeredCheckpoint::build(
            1,
            &"3".repeat(64),
            vec![source],
            catalog,
            None,
        )
        .unwrap();
        checkpoint.publish_catalog(&router).await.unwrap();
        router
            .store()
            .put_overwrite(
                &router.capsule_checkpoint_path(checkpoint.hash()),
                checkpoint.bytes().clone(),
            )
            .await
            .unwrap();
        let control = crab_metadata::capsule_protocol::LayeredCheckpoint::decode_control(
            checkpoint
                .bytes()
                .slice(checkpoint.control_offset() as usize..),
            checkpoint.bytes().len() as u64,
            checkpoint.control_offset(),
            checkpoint.hash(),
            checkpoint.footer_hash(),
        )
        .unwrap();
        let captured = control
            .pointer_catalog_lookup(&router, 1024 * 1024)
            .unwrap();
        crab_metadata::file_index_lookup::SharedFileIndexLookup::for_pointer_catalog(
            router, captured,
        )
    }

    #[tokio::test]
    async fn pinned_file_index_lookup_keeps_reconstruction_on_captured_catalog() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, mut pointer, expected) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let lookup = capture_fixture_catalog(&hydrator, &pointer).await;
        pointer.shard_hint = None;
        let hydrator = hydrator.with_file_index_lookup(lookup.clone());

        let mut inspected = pointer.clone();
        inspected.shard_hint = Some([0xff; 32]);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut actual = Vec::new();
        let mut start = 0;
        loop {
            let page = hydrator
                .chunk_page(&inspected, Some(&lookup), start, 2, &cancel)
                .await
                .unwrap();
            assert_eq!((page.chunk_count, page.xorb_count), (4, Some(1)));
            actual.extend(
                page.chunks
                    .into_iter()
                    .map(|chunk| (chunk.offset, chunk.len, chunk.chunk_hash)),
            );
            let Some(next) = page.next else {
                break;
            };
            start = next;
        }
        let expected_chunks = expected
            .chunks(32 * 1024)
            .enumerate()
            .map(|(index, bytes)| {
                (
                    index as u64 * 32 * 1024,
                    bytes.len() as u64,
                    crab_xet::hash::compute_data_hash(bytes),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected_chunks);
        inspected.size += 1;
        assert!(matches!(
            hydrator
                .chunk_page(&inspected, Some(&lookup), 0, 2, &cancel)
                .await,
            Err(crate::ReadError::CorruptObject { .. })
        ));

        assert_eq!(
            hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await
                .unwrap(),
            expected
        );
        #[cfg(feature = "local-staging")]
        {
            let unavailable = directory.path().join("unavailable-staging");
            std::fs::write(&unavailable, b"not a staging directory").unwrap();
            let reader =
                crate::PointerReader::new(Some(Arc::new(hydrator)), Some(unavailable), None);
            assert_eq!(
                reader
                    .read_range(
                        &pointer,
                        0..pointer.size,
                        &tokio_util::sync::CancellationToken::new()
                    )
                    .await
                    .unwrap()
                    .bytes
                    .as_ref(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn captured_shard_cdn_reconstructs_a_projected_file_and_keeps_denial_terminal() {
        use crab_storage::cdn::{CdnAccess, CdnCredential, CdnCredentials, CdnRoute, CdnTransport};
        use object_store::path::Path;
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        struct ShardGrant(Path);

        #[async_trait::async_trait]
        impl CdnCredentials for ShardGrant {
            async fn credential(
                &self,
                key: &Path,
                rejected: Option<u64>,
            ) -> crab_storage::Result<Option<CdnCredential>> {
                Ok((key == &self.0 && rejected.is_none())
                    .then(|| CdnCredential::bearer(0, "fixture-viewer".into())))
            }
        }

        for (origin_shard, corrupt, denied) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let target = [1; 32];
            let scope = crab_storage::StorageScope {
                repo_prefix: format!("runtime-test/acl-views/v1/{}/1-fixture", "a".repeat(64)),
                global_prefix: format!(
                    "runtime-test/acl-views/v1/{}/1-fixture/.crab",
                    "a".repeat(64)
                ),
                source_repo: "runtime-test".into(),
                scope_hash: "a".repeat(64),
            };
            let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
                .with_target_identity(target)
                .with_storage_scope(scope.clone());
            let (fixture, mut pointer, expected) = reconstruction_fixture_with_origin(
                &directory.path().join("fixture-cache"),
                false,
                store.clone(),
            )
            .await;
            let lookup = capture_fixture_catalog(&fixture, &pointer).await;
            let location = lookup
                .lookup_shard(&pointer.file_hash.into())
                .await
                .unwrap()
                .unwrap();
            let path = fixture.router.shard_path(&location.hash);
            let (body, _) = store.get_with_etag(&path).await.unwrap();
            assert_eq!(location.encoded_size, Some(body.len() as u64));
            if !origin_shard {
                store.delete(&path).await.unwrap();
            }
            // Force authoritative catalog selection even when a stale pointer hint is present.
            pointer.shard_hint = Some([0xff; 32]);

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
            let request_path = path.clone();
            let response = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                assert!(request.starts_with(&format!("GET /{request_path} HTTP/1.1\r\n")));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer fixture-viewer\r\n")
                );
                if denied {
                    stream
                        .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                } else {
                    let mut body = body.to_vec();
                    if corrupt {
                        body[0] ^= 0xff;
                    }
                    let header =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                    stream.write_all(header.as_bytes()).await.unwrap();
                    stream.write_all(&body).await.unwrap();
                }
            });
            let store = store
                .with_cdn_route(CdnRoute::new(
                    target,
                    scope.repo_prefix,
                    Some(scope.global_prefix),
                    CdnAccess::Private(Arc::new(ShardGrant(path))),
                    transport,
                    Duration::from_secs(5),
                ))
                .unwrap();
            let hydrator = runtime_with_origin(&directory.path().join("cache"), 1024 * 1024, store)
                .with_file_index_lookup(lookup.clone());
            let result = hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await;
            if denied {
                assert!(matches!(
                    crab_storage::store::cdn_read_rejection(&result.unwrap_err()),
                    Some(crab_storage::StorageError::Forbidden { .. })
                ));
            } else {
                assert_eq!(result.unwrap(), expected);
            }
            tokio::time::timeout(Duration::from_secs(2), response)
                .await
                .unwrap()
                .unwrap();
            lookup.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn reconstructed_ranges_match_exact_clamped_lengths() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, original) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        for (start, end) in [
            (0, 1),
            (1, pointer.size - 1),
            (0, pointer.size),
            (pointer.size - 1, u64::MAX),
            (pointer.size, u64::MAX),
            (7, 7),
        ] {
            let bytes = hydrator
                .reconstruct_range_from_pointer(&pointer.serialize(), start, end)
                .await
                .unwrap();
            assert_eq!(
                bytes,
                original[start.min(pointer.size) as usize..end.min(pointer.size) as usize]
            );
        }
        assert!(
            hydrator
                .reconstruct_range_from_pointer(&pointer.serialize(), 8, 7)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn sparse_range_stream_verifies_only_the_needed_xorb_bytes_from_cdn() {
        for range_cap in [64, 1024] {
            reconstruct_over_cdn(Some(1024..8192), range_cap, false).await;
        }
    }

    #[tokio::test]
    async fn complete_hydration_uses_cdn_ranges_when_full_get_is_disabled() {
        reconstruct_over_cdn(None, 64, false).await;
    }

    #[tokio::test]
    async fn range_stream_covering_every_chunk_uses_one_whole_cdn_get() {
        reconstruct_over_cdn(Some(1..4 * 32 * 1024 - 1), 1024, true).await;
    }

    async fn reconstruct_over_cdn(
        window: Option<std::ops::Range<u64>>,
        range_cap: usize,
        expect_whole_get: bool,
    ) {
        use crab_storage::cdn::{
            CdnAccess, CdnCredential, CdnCredentials, CdnReadFamily, CdnRoute, CdnTransport,
        };
        use crab_xet::xorb::{
            format::FOOTER_SIZE,
            parser::{XorbParser, xorb_metadata_region},
        };
        use futures_util::TryStreamExt as _;
        use object_store::{ObjectStore, ObjectStoreExt, memory::InMemory, path::Path};
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        struct XorbGrant(Path);

        #[async_trait::async_trait]
        impl CdnCredentials for XorbGrant {
            async fn credential(
                &self,
                path: &Path,
                rejected: Option<u64>,
            ) -> crab_storage::Result<Option<CdnCredential>> {
                Ok((path == &self.0 && rejected.is_none())
                    .then(|| CdnCredential::bearer(0, "fixture-viewer".into())))
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let native = Arc::new(InMemory::new());
        let target = [17; 32];
        let (fixture, mut pointer, original) = reconstruction_fixture_with_origin(
            &directory.path().join("seed"),
            false,
            crab_storage::Store::new(native.clone()).with_target_identity(target),
        )
        .await;
        let lookup = capture_fixture_catalog(&fixture, &pointer).await;
        // Resolve the file through the authenticated catalog before selecting
        // spans. Neither this metadata lookup nor the edge read needs a HEAD.
        pointer.shard_hint = None;
        let xorb = native
            .list(Some(&Path::from(".crab/xorbs")))
            .try_next()
            .await
            .unwrap()
            .unwrap();
        let body = native
            .get(&xorb.location)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let size = body.len();
        let range_cap = range_cap.min(size);
        let spans = if expect_whole_get {
            Vec::new()
        } else if window.is_some() {
            let footer = size - FOOTER_SIZE..size;
            let metadata = xorb_metadata_region(size, &body[footer.clone()]).unwrap();
            let parsed = XorbParser::parse(body.clone()).unwrap();
            let first = parsed.chunk_meta(0).unwrap();
            let first_start = first.offset as usize;
            let payload = first_start..first_start + first.compressed_len as usize;
            let suffix = metadata.offset..size;
            if suffix.len() <= range_cap {
                vec![suffix, payload]
            } else {
                vec![
                    footer,
                    metadata.offset..metadata.offset + metadata.len,
                    payload,
                ]
            }
        } else {
            std::iter::once(0..size).collect()
        };
        let mut expected = spans
            .into_iter()
            .flat_map(|range| {
                (range.start..range.end)
                    .step_by(range_cap)
                    .map(move |start| Some((start, (start + range_cap).min(range.end) - 1)))
            })
            .collect::<Vec<_>>();
        if expect_whole_get {
            expected.push(None);
        } else if window.is_some() {
            assert!(
                expected
                    .iter()
                    .flatten()
                    .map(|(start, end)| end - start + 1)
                    .sum::<usize>()
                    < size
            );
        }

        expected.sort_unstable();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
        let path = xorb.location;
        let full_limit = if window.is_some() { size } else { 0 };
        let route = CdnRoute::new(
            target,
            "runtime-test".into(),
            Some(".crab".into()),
            CdnAccess::Private(Arc::new(XorbGrant(path.clone()))),
            transport,
            Duration::from_secs(10),
        )
        .with_loopback_read_limits(
            CdnReadFamily::Xorb,
            &format!("{full_limit} {size} {range_cap} 10000"),
        )
        .unwrap();
        let origin = crab_storage::Store::new(Arc::new(RejectFullXorbReads {
            inner: native,
            reject_head: true,
        }))
        .with_target_identity(target)
        .with_cdn_route(route)
        .unwrap();
        let requests = expected.len();
        let edge = tokio::spawn(async move {
            let mut observed = Vec::new();
            for _ in 0..requests {
                let (socket, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(socket);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                assert!(request.starts_with(&format!("GET /{path} HTTP/1.1\r\n")));
                let request = request.to_ascii_lowercase();
                assert!(request.contains("authorization: bearer fixture-viewer\r\n"));
                let range = request
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes="))
                    .map(|value| {
                        let (start, end) = value.split_once('-').unwrap();
                        (
                            start.parse::<usize>().unwrap(),
                            end.parse::<usize>().unwrap(),
                        )
                    });
                let (status, bytes) = match range {
                    Some((start, end)) => (
                        format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{size}"),
                        &body[start..=end],
                    ),
                    None => ("200 OK".to_owned(), body.as_ref()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.write_all(bytes).await.unwrap();
                observed.push(range);
            }
            observed.sort_unstable();
            assert_eq!(observed, expected);
        });
        let hydrator = runtime_with_origin(&directory.path().join("cache"), 1024 * 1024, origin)
            .with_file_index_lookup(lookup.clone());
        if let Some(window) = window {
            let expected = &original[window.start as usize..window.end as usize];
            let result = hydrator
                .reconstruct_range_stream(&pointer, window)
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
            assert_eq!(result.concat(), expected);
        } else {
            let destination = directory.path().join("hydrated");
            let size = hydrator
                .reconstruct_to_path(&pointer, &destination)
                .await
                .unwrap();
            assert_eq!(size, original.len() as u64);
            assert_eq!(std::fs::read(destination).unwrap(), original);
        }
        tokio::time::timeout(Duration::from_secs(2), edge)
            .await
            .unwrap()
            .unwrap();
        lookup.close().await.unwrap();
    }

    #[tokio::test]
    async fn range_to_path_returns_exact_bytes_without_full_xorb_reads() {
        let directory = tempfile::tempdir().unwrap();
        let guarded = Arc::new(RejectFullXorbReads {
            inner: Arc::new(object_store::memory::InMemory::new()),
            reject_head: false,
        });
        let origin = crab_storage::Store::new(guarded);
        let (hydrator, pointer, original) =
            reconstruction_fixture_with_origin(&directory.path().join("cache"), false, origin)
                .await;
        let dest = directory.path().join("selected");

        let written = hydrator
            .reconstruct_range_to_path(&pointer, 1024, 8192, &dest)
            .await
            .unwrap();

        assert_eq!(written, 8192 - 1024);
        assert_eq!(std::fs::read(dest).unwrap(), original[1024..8192]);
    }

    #[tokio::test]
    async fn invalid_range_does_not_truncate_destination() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let dest = directory.path().join("selected");
        std::fs::write(&dest, b"keep").unwrap();

        assert!(
            hydrator
                .reconstruct_range_to_path(&pointer, 9, 8, &dest)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(dest).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn incomplete_range_output_is_not_success() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, mut pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        pointer.size += 5;
        let error = hydrator
            .reconstruct_range_from_pointer(&pointer.serialize(), 0, pointer.size)
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::ReadError::CorruptObject { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn oversized_reconstruction_is_an_integrity_failure_for_memory_and_streaming() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, mut pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        pointer.size -= 1;
        let memory_error = hydrator
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap_err();
        assert!(
            matches!(memory_error, crate::ReadError::CorruptObject { .. }),
            "{memory_error:?}"
        );
        let stream_error = hydrator
            .reconstruct_to_writer(&pointer, std::io::sink())
            .await
            .unwrap_err();
        assert!(
            matches!(stream_error, crate::ReadError::CorruptObject { .. }),
            "{stream_error:?}"
        );
    }

    #[tokio::test]
    async fn source_reported_cancellation_does_not_become_internal_failure() {
        let directory = tempfile::tempdir().unwrap();
        let (hydrator, pointer, _) =
            reconstruction_fixture(&directory.path().join("cache"), false).await;
        let availability = Arc::new(FailingAvailability {
            calls: std::sync::atomic::AtomicUsize::new(0),
            cancel: None,
            reports_cancelled: true,
        });
        let hydrator = hydrator.with_availability(availability);
        for attempt in 0..256 {
            let error = hydrator
                .reconstruct_from_pointer(&pointer.serialize())
                .await
                .unwrap_err();
            assert!(
                matches!(error, crate::ReadError::Cancelled),
                "attempt {attempt} lost source-reported cancellation: {error:#?}"
            );
        }
    }

    fn runtime(root: &std::path::Path, max_bytes: u64) -> super::ShardHydrator {
        let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        runtime_with_origin(root, max_bytes, origin)
    }

    fn runtime_with_origin(
        root: &std::path::Path,
        max_bytes: u64,
        origin: crab_storage::Store,
    ) -> super::ShardHydrator {
        let local = Arc::new(crab_cache::LocalCache::with_limits(
            root.to_owned(),
            max_bytes,
            Some(max_bytes),
        ));
        let caching = crab_cache_store::CachingStore::new_with_local_cache(
            origin.clone(),
            crab_cache_store::CacheConfig::default(),
            local,
        )
        .expect("caching store");
        let layout = super::ReadStoreLayout::new(origin, "runtime-test".into());
        super::ReadRuntimeBuilder::new(caching, layout, 2)
            .build()
            .expect("runtime")
    }

    #[test]
    fn zero_disk_budget_leaves_the_decoded_cache_root_unopened() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("cache");
        let hydrator = runtime(&root, 0);

        assert!(hydrator.chunk_cache.is_none());
        assert!(!root.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_uses_object_cache_root_and_budget_without_caller_attachment() {
        use xet_client::cas_types::{ChunkRange, Key};

        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("private-cache");
        let budget = 1024 * 1024;
        let hydrator = runtime(&root, budget);
        let cache = hydrator
            .chunk_cache
            .clone()
            .expect("automatically attached cache");
        let range = ChunkRange::new(0, 1);
        let key = Key {
            prefix: "runtime".into(),
            hash: crab_xet::hash::MerkleHash::from([1, 2, 3, 4]),
        };
        cache.put(&key, &range, &[0, 3], b"abc").await.unwrap();
        drop(cache);
        drop(hydrator);

        let reopened = runtime(&root, budget);
        let cache = reopened.chunk_cache.clone().expect("reopened cache");
        assert_eq!(cache.get(&key, &range).await.unwrap().unwrap().data, b"abc");

        let oversized_key = Key {
            prefix: "runtime".into(),
            hash: crab_xet::hash::MerkleHash::from([5, 6, 7, 8]),
        };
        let oversized = vec![0; 2 * 1024 * 1024];
        cache
            .put(&oversized_key, &range, &[0, 2 * 1024 * 1024], &oversized)
            .await
            .unwrap();
        assert!(cache.get(&oversized_key, &range).await.unwrap().is_none());
        assert_eq!(
            crab_cache::xet_chunk_cache_stats(&root.join("chunks"))
                .await
                .unwrap()
                .entries,
            1
        );
    }

    #[tokio::test]
    async fn reopened_decoded_cache_reconstructs_without_origin_xorb() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("cache");
        let (hydrator, pointer, original) = reconstruction_fixture(&root, false).await;
        hydrator
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap();
        let shard = hydrator
            .router
            .shard_path(&crab_xet::hash::MerkleHash::from(
                pointer.shard_hint.unwrap(),
            ));
        let (metadata, _) = hydrator.store.origin().get_with_etag(&shard).await.unwrap();
        drop(hydrator);
        let reopened = runtime(&root, 1024 * 1024);
        reopened.store.origin().put(&shard, metadata).await.unwrap();
        let bytes = reopened
            .reconstruct_from_pointer(&pointer.serialize())
            .await
            .unwrap();
        assert_eq!(bytes, original);
    }

    #[test]
    fn unsafe_cache_does_not_prevent_runtime_construction() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("not-a-directory");
        std::fs::write(&root, b"untouched").unwrap();
        let hydrator = runtime(&root, 1024 * 1024);
        assert!(hydrator.chunk_cache.is_none());
        assert_eq!(std::fs::read(root).unwrap(), b"untouched");
    }

    #[test]
    fn conflicting_live_budget_disables_only_the_second_runtime_cache() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("private-cache");
        let first = runtime(&root, 1024 * 1024);

        let second = runtime(&root, 512 * 1024);

        assert!(first.chunk_cache.is_some());
        assert!(second.chunk_cache.is_none());
    }

    struct PartialVectoredWriter;

    impl Write for PartialVectoredWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len().min(5))
        }

        fn write_vectored(&mut self, _bufs: &[IoSlice<'_>]) -> std::io::Result<usize> {
            Ok(5)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn generic_hasher_tap_hashes_only_partial_vectored_write() {
        let shared = Arc::new(Mutex::new(GenericHasherTapState {
            writer: Some(PartialVectoredWriter),
            hasher: Some(blake3::Hasher::new()),
            bytes_written: 0,
            expected_size: 7,
            exceeded: false,
        }));
        let mut tap = GenericHasherTap {
            shared: Arc::clone(&shared),
        };
        let bufs = [IoSlice::new(b"abc"), IoSlice::new(b"defg")];

        let written = tap.write_vectored(&bufs).expect("partial vectored write");
        let guard = shared.lock().expect("hasher state");
        let actual = *guard.hasher.as_ref().unwrap().finalize().as_bytes();

        assert_eq!(
            (written, guard.bytes_written, actual),
            (5, 5, *blake3::hash(b"abcde").as_bytes())
        );
    }

    #[test]
    fn hasher_tap_rejects_overrun_before_forwarding_bytes() {
        for vectored in [false, true] {
            let shared = Arc::new(Mutex::new(GenericHasherTapState {
                writer: Some(Vec::new()),
                hasher: Some(blake3::Hasher::new()),
                bytes_written: 0,
                expected_size: 2,
                exceeded: false,
            }));
            let mut tap = GenericHasherTap {
                shared: Arc::clone(&shared),
            };
            tap.write_all(b"a").unwrap();
            let result = if vectored {
                tap.write_vectored(&[IoSlice::new(b"b"), IoSlice::new(b"c")])
            } else {
                tap.write(b"bc")
            };
            assert!(result.is_err());
            let state = shared.lock().unwrap();
            assert_eq!(state.writer.as_ref().unwrap(), b"a");
            assert_eq!(state.bytes_written, 1);
        }
    }
}
