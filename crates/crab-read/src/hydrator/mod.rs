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
mod tests;
