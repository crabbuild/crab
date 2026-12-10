//! Git pack production from verified remote entries and negotiated thin bases.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crab_git::pack::VerifiedPackIdentity;
use crab_metadata::git_object_locator::{GitObjectLocator, GitPackInventoryEntry};
use crab_metadata::git_visibility::GitCatalogVisibilityIndex;
use crab_xet::hash::MerkleHash;
use flate2::{Compression, write::ZlibEncoder};
use futures_util::stream::{self, StreamExt as _};
use gix_hash::ObjectId;
use gix_pack::data::entry::Header;
use sha1::{Digest, Sha1};
use tempfile::NamedTempFile;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::{BudgetDimension, Error, OperationKind, RemoteGitObject, RemoteGitRepository, Result};

// Keep enough packed entries together for delta dependencies to cross the
// default read batch boundary. Operation object and byte budgets still bound
// the total selection and each coalesced range bounds transient range memory.
const OBJECT_BATCH_SIZE: usize = 50_000;
// A generation part's packed entries and range buffers stay resident until the
// part is written, and a write slice's materialized objects until the slice is.
// One eighth of the resident envelope for each leaves room for coalesced gaps,
// deeper delta bases and concurrent operations; object counts cannot bound bytes.
const GENERATION_PART_SHARE: usize = 8;
const SIDEBAND_PAYLOAD: usize = 65_515;
pub const GENERATED_PACK_CACHE_VERSION: u32 = 4;
// Request-cached shallow clones carry their boundary; this bounds about 24,000 commits.
const GENERATED_PACK_DESCRIPTOR_MAX_BYTES: u64 = 1024 * 1024;
const GENERATED_PACK_UPLOAD_PART_BYTES: usize = 8 * 1024 * 1024;
/// Smallest no-have response that the generated-pack cache shares.
const GENERATED_PACK_CACHE_MIN_OBJECTS: usize = 64;
// Generated response packs can require a large catalog lookup plus pack
// production. Match the repository lease safety window and renew well before
// expiry so a short object-store stall cannot create duplicate producers.
const GENERATED_PACK_LEASE_TTL: Duration = Duration::from_secs(5 * 60);
const GENERATED_PACK_LEASE_RENEWAL: Duration = Duration::from_secs(60);
// Waiters poll an immutable descriptor. Starting near one GET's latency finds a
// short production promptly; doubling to the cap keeps long waits to a few polls.
const GENERATED_PACK_CACHE_POLL_INITIAL: Duration = Duration::from_millis(100);
const GENERATED_PACK_CACHE_POLL_MAX: Duration = Duration::from_secs(30);
const GENERATED_PACK_LEASE_PROBE_MAX: Duration = Duration::from_secs(60);
const GENERATED_PACK_TAKEOVER_JITTER_MAX: Duration = Duration::from_secs(30);
const COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS: usize = 100_000;
const SELECTED_PACK_ASSEMBLY_MIN_OBJECTS: usize = 1;
const SELECTED_PACK_REPACK_MIN_OBJECTS: usize = 100_000;
const SELECTED_PACK_UNION_MIN_OBJECTS: usize = 100_000;
const SOURCE_PACK_DOWNLOAD_CONCURRENCY: usize = 4;

struct SelectedPackGroup {
    inventory: GitPackInventoryEntry,
    objects: Vec<ObjectId>,
}

pub(crate) struct PackStreamVerifier {
    git_sha1: Sha1,
    content_hash: blake3::Hasher,
    trailer: Vec<u8>,
    header: [u8; 12],
    header_len: usize,
}

impl Default for PackStreamVerifier {
    fn default() -> Self {
        Self {
            git_sha1: Sha1::new(),
            content_hash: blake3::Hasher::new(),
            trailer: Vec::new(),
            header: [0; 12],
            header_len: 0,
        }
    }
}

impl PackStreamVerifier {
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        if self.header_len < self.header.len() {
            let remaining = self.header.len() - self.header_len;
            let copied = remaining.min(bytes.len());
            let end = self.header_len + copied;
            self.header[self.header_len..end].copy_from_slice(&bytes[..copied]);
            self.header_len = end;
        }
        self.content_hash.update(bytes);

        let hash_len = self
            .trailer
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(20);
        if hash_len == 0 {
            self.trailer.extend_from_slice(bytes);
            return;
        }
        if hash_len <= self.trailer.len() {
            self.git_sha1.update(&self.trailer[..hash_len]);
            self.trailer.drain(..hash_len);
            self.trailer.extend_from_slice(bytes);
            return;
        }

        self.git_sha1.update(&self.trailer);
        let bytes_to_hash = hash_len - self.trailer.len();
        self.git_sha1.update(&bytes[..bytes_to_hash]);
        self.trailer.clear();
        self.trailer.extend_from_slice(&bytes[bytes_to_hash..]);
    }

    pub(crate) fn finish(self, expected_object_count: Option<u32>) -> Result<VerifiedPackIdentity> {
        let version = u32::from_be_bytes([
            self.header[4],
            self.header[5],
            self.header[6],
            self.header[7],
        ]);
        let object_count = u32::from_be_bytes([
            self.header[8],
            self.header[9],
            self.header[10],
            self.header[11],
        ]);
        if self.header_len != self.header.len()
            || &self.header[..4] != b"PACK"
            || !matches!(version, 2 | 3)
            || expected_object_count.is_some_and(|expected| object_count != expected)
            || self.trailer.len() != 20
        {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::PackEntry,
            });
        }
        let mut trailer = [0_u8; 20];
        trailer.copy_from_slice(&self.trailer);
        let git_sha1: [u8; 20] = self.git_sha1.finalize().into();
        if git_sha1 != trailer {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::PackEntry,
            });
        }
        Ok(VerifiedPackIdentity {
            git_sha1,
            content_hash: *self.content_hash.finalize().as_bytes(),
        })
    }
}

/// Immutable key for one authorization- and generation-bound response pack.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeneratedPackCacheKey {
    digest: [u8; 32],
    selection_digest: [u8; 32],
}

/// Immutable key for a response pack coordinated before object planning.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeneratedPackRequestCacheKey {
    digest: [u8; 32],
}

/// Failure from request-bound generated-pack caching.
#[derive(Debug)]
pub enum GeneratedPackRequestCacheError<E> {
    /// Planning or pack production failed.
    Producer(E),
    /// Cache storage or cross-process coordination failed.
    Cache(Error),
}

impl<E: std::fmt::Display> std::fmt::Display for GeneratedPackRequestCacheError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Producer(source) => source.fmt(formatter),
            Self::Cache(source) => source.fmt(formatter),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for GeneratedPackRequestCacheError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Producer(source) => Some(source),
            Self::Cache(source) => Some(source),
        }
    }
}

/// Source-preserving failure returned by a product-owned lease integration.
#[derive(Debug)]
pub struct GeneratedPackLeaseError {
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl GeneratedPackLeaseError {
    /// Wrap a concrete coordination error without discarding its source.
    pub fn new(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

impl std::fmt::Display for GeneratedPackLeaseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(formatter)
    }
}

impl std::error::Error for GeneratedPackLeaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// One acquired cross-process lease for generated response-pack production.
pub trait GeneratedPackLease: Send {
    /// Renew the lease before its configured lifetime expires.
    fn renew(
        &mut self,
    ) -> futures_util::future::BoxFuture<'_, std::result::Result<(), GeneratedPackLeaseError>>;

    /// Release the lease with holder-checked semantics.
    fn release(
        self: Box<Self>,
    ) -> futures_util::future::BoxFuture<'static, std::result::Result<(), GeneratedPackLeaseError>>;
}

/// Result of one non-blocking generated-pack lease acquisition attempt.
pub enum GeneratedPackLeaseAttempt {
    /// The caller owns response-pack production until release or expiry.
    Acquired(Box<dyn GeneratedPackLease>),
    /// Another producer owns the lease for at most `retry_after` longer.
    Held { retry_after: Duration },
}

/// Product-owned cross-process coordination for generated pack production.
pub trait GeneratedPackLeaseProvider: Send + Sync {
    /// Try to acquire one opaque repository-scoped resource.
    fn try_acquire<'a>(
        &'a self,
        resource: &'a str,
        ttl: Duration,
    ) -> futures_util::future::BoxFuture<
        'a,
        std::result::Result<GeneratedPackLeaseAttempt, GeneratedPackLeaseError>,
    >;

    /// Acquire bounded capacity before downloading one published pack artifact.
    fn acquire_read<'a>(
        &'a self,
        cancellation: &'a CancellationToken,
        max_wait: Duration,
    ) -> futures_util::future::BoxFuture<
        'a,
        std::result::Result<Box<dyn GeneratedPackLease>, GeneratedPackLeaseError>,
    >;
}

impl GeneratedPackCacheKey {
    fn hex(self) -> String {
        self.digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn matches_selection(self, object_ids: &[ObjectId]) -> bool {
        self.selection_digest == selected_object_digest(object_ids)
    }
}

impl std::fmt::Debug for GeneratedPackCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GeneratedPackCacheKey(<redacted>)")
    }
}

impl GeneratedPackRequestCacheKey {
    fn hex(self) -> String {
        self.digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

impl std::fmt::Debug for GeneratedPackRequestCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GeneratedPackRequestCacheKey(<redacted>)")
    }
}

#[derive(Debug)]
struct GeneratedPackDescriptor {
    version: u32,
    request_hash: String,
    content_hash: String,
    checksum: String,
    size: u64,
    object_count: u32,
    selection_object_count: u64,
    shallow: Vec<ObjectId>,
}

/// A temporary, checksummed Git pack generated from one pinned snapshot.
#[derive(Clone)]
pub struct GeneratedPack {
    file: Arc<NamedTempFile>,
    size: u64,
    checksum: [u8; 20],
    content_hash: [u8; 32],
    object_count: u32,
    shallow_boundary: Arc<[ObjectId]>,
}

/// A temporary exact canonical pack inventory ready for local Git installation.
#[derive(Debug)]
pub struct DownloadedPackInventory {
    _workspace: tempfile::TempDir,
    packs: Vec<crab_git::repack::RepackSource>,
}

/// Aggregate progress while canonical Git packs are downloaded for local installation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackDownloadProgress {
    /// Pack bodies and sidecars fully downloaded and verified.
    pub packs_completed: u64,
    /// Total canonical packs selected for download.
    pub packs_total: u64,
    /// Pack-body bytes written locally.
    pub bytes_downloaded: u64,
    /// Total pack-body bytes selected for download.
    pub total_bytes: u64,
}

impl DownloadedPackInventory {
    /// Return the verified pack bodies and committed Git index sidecars.
    #[must_use]
    pub fn packs(&self) -> &[crab_git::repack::RepackSource] {
        &self.packs
    }
}

impl std::fmt::Debug for GeneratedPack {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeneratedPack")
            .field("size", &self.size)
            .field("object_count", &self.object_count)
            .finish()
    }
}

impl GeneratedPack {
    /// Attach the shallow boundary that a request-cached shallow clone response declares.
    ///
    /// The request cache publishes the boundary with the pack, so every caller
    /// sharing the response writes the same `shallow` lines.
    #[must_use]
    pub fn with_shallow_boundary(mut self, boundary: Vec<ObjectId>) -> Self {
        self.shallow_boundary = boundary.into();
        self
    }

    /// Return the shallow boundary published with this response pack.
    #[must_use]
    pub fn shallow_boundary(&self) -> &[ObjectId] {
        &self.shallow_boundary
    }

    /// Return the temporary pack path while this generated pack is alive.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        self.file.path()
    }

    /// Return the complete pack size, including its trailing checksum.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Return the number of objects in the pack.
    #[must_use]
    pub const fn object_count(&self) -> u32 {
        self.object_count
    }

    /// Return the pack checksum.
    #[must_use]
    pub const fn checksum(&self) -> [u8; 20] {
        self.checksum
    }

    /// Return the pack checksum as lowercase hexadecimal text.
    #[must_use]
    pub fn checksum_hex(&self) -> String {
        self.checksum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn content_hash_hex(&self) -> String {
        self.content_hash
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Stream the pack through protocol-v2 sideband channel 1.
    ///
    /// Success includes flushing bounded wire batches; cancellation or I/O failure
    /// leaves an incomplete response that the caller must not report as complete.
    pub async fn write_sideband<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let file = tokio::fs::File::open(self.file.path())
            .await
            .map_err(io_error)?;
        // Refill from disk in batches; Git's packet bound still controls each
        // outgoing frame, not the size of a filesystem read.
        let mut file =
            tokio::io::BufReader::with_capacity(crate::reader::PACK_FILE_BUFFER_BYTES, file);
        // Batch packet prefixes and payloads for unbuffered CLI output while
        // bounding queued HTTP bytes. Flush before callers append response framing.
        let mut writer = tokio::io::BufWriter::with_capacity(1024 * 1024, writer);
        let mut chunk = vec![0u8; SIDEBAND_PAYLOAD];
        loop {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let read = tokio::io::AsyncReadExt::read(&mut file, &mut chunk)
                .await
                .map_err(io_error)?;
            if read == 0 {
                break;
            }
            write_packet(&mut writer, &chunk[..read], Some(1), cancellation).await?;
        }
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(Error::Cancelled),
            result = writer.flush() => result.map_err(io_error),
        }
    }
}

impl RemoteGitRepository {
    fn complete_catalog_is_visible(
        repository_catalog: Option<crab_metadata::git_object_locator::GitObjectCatalogIdentity>,
        repository_validation_digest: &str,
        visibility_catalog: crab_metadata::git_object_locator::GitObjectCatalogIdentity,
        visibility_validation_digest: &str,
        visible_objects: u64,
        maximum_objects: u64,
    ) -> Result<bool> {
        if repository_catalog != Some(visibility_catalog)
            || repository_validation_digest != visibility_validation_digest
        {
            return Err(Error::RepositoryState {
                reason: crate::RepositoryStateError::VisibilityProofMismatch,
            });
        }
        if visible_objects > maximum_objects {
            return Err(Error::LimitExceeded {
                limit: "upload-pack planned objects",
                actual: visible_objects,
                maximum: maximum_objects,
            });
        }
        Ok(visible_objects == visibility_catalog.object_count)
    }

    /// Download the canonical pack inventory when visible refs cover the complete catalog.
    ///
    /// The visibility proof must match this repository's generation-pinned catalog. Pack
    /// transfer overlaps the exact catalog/index comparison, and no inventory is returned
    /// until that integrity check passes. `None` means the visible selection is incomplete
    /// or too small for a complete-inventory clone.
    pub async fn download_complete_pack_inventory(
        &self,
        visibility: &GitCatalogVisibilityIndex,
        visible_ref_names: &[String],
        workspace_parent: &Path,
        cancellation: &CancellationToken,
        progress: Option<&(dyn Fn(PackDownloadProgress) + Send + Sync)>,
    ) -> Result<Option<DownloadedPackInventory>> {
        visibility.validate().map_err(Error::Metadata)?;
        let catalog_identity = visibility.catalog_identity().map_err(Error::Metadata)?;
        let visible_objects = u64::try_from(
            visibility.object_count_for_refs(visible_ref_names.iter().map(String::as_str)),
        )
        .unwrap_or(u64::MAX);
        let complete_catalog_visible = Self::complete_catalog_is_visible(
            self.state.catalog_identity,
            &self.state.git_validation_digest,
            catalog_identity,
            &visibility.git_validation_digest,
            visible_objects,
            self.state.options.operation_limits().max_logical_objects,
        )?;
        let inventory = self.state.inventory.values().copied().collect::<Vec<_>>();
        let inventory_objects = inventory
            .iter()
            .fold(0_u64, |total, pack| total.saturating_add(pack.object_count));
        let source_artifact_bytes = repack_source_artifact_bytes(&inventory)?;
        if visible_objects < COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64
            || !complete_catalog_visible
            || inventory.is_empty()
            || inventory_objects < visible_objects
            || source_artifact_bytes > self.state.options.operation_limits().max_fetched_bytes
        {
            return Ok(None);
        }

        // Both operations must descend from the same child. Cancelling it on
        // either failure stops already-running body reads in the sibling.
        let concurrent_cancellation = cancellation.child_token();
        // Pack streams do not query the locator. Keeping them on a separate
        // operation lets transfer start while the exact catalog scan runs.
        let operation = crate::OperationContext::open_pack_transfer(
            Arc::clone(&self.state),
            &concurrent_cancellation,
            self.state.options.operation_limits(),
        )
        .await?;
        let result = async {
            // Keep the temporary inventory on the clone destination's
            // filesystem so installation can hard-link multi-gigabyte packs.
            let workspace = tempfile::tempdir_in(workspace_parent).map_err(io_error)?;
            let download_dir = workspace.path().join("source-packs");
            std::fs::create_dir_all(&download_dir).map_err(io_error)?;
            let download = async {
                let result =
                    download_repack_sources(&operation, inventory, &download_dir, progress).await;
                if result.is_err() {
                    concurrent_cancellation.cancel();
                }
                result
            };
            let catalog = async {
                let result = async {
                    let catalog_operation = self
                        .operation(OperationKind::UploadPack, &concurrent_cancellation)
                        .await?;
                    let object_ids = catalog_operation.all_catalog_object_ids().await;
                    catalog_operation.finish(object_ids).await
                }
                .await;
                if result.is_err() {
                    concurrent_cancellation.cancel();
                }
                result
            };
            // Await both operations so each one closes its pinned metadata session even
            // when its sibling fails. Cancellation stops unnecessary origin reads, while
            // the result merge retains the error that caused sibling cancellation.
            let (packs, selected_oids) = tokio::join!(download, catalog);
            let (packs, selected_oids) = merge_inventory_parts(packs, selected_oids)?;
            if u64::try_from(selected_oids.len()).unwrap_or(u64::MAX)
                != catalog_identity.object_count
            {
                return Err(Error::Corrupt {
                    stage: crate::CorruptionStage::Locator,
                });
            }
            let check_packs = packs.clone();
            let covers = tokio::task::spawn_blocking(move || {
                crab_git::repack::source_pack_inventory_covers_object_ids(
                    &check_packs,
                    &selected_oids,
                )
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?
            .map_err(|source| Error::ResponsePackConsolidation { source })?;
            if !covers {
                return Err(Error::Corrupt {
                    stage: crate::CorruptionStage::Inventory,
                });
            }
            operation
                .charge(BudgetDimension::LogicalObjects, inventory_objects)
                .await?;
            Ok(Some(DownloadedPackInventory {
                _workspace: workspace,
                packs,
            }))
        }
        .await;
        operation.finish(result).await
    }

    /// Bind an exact object selection to this pinned repository and authorization state.
    ///
    /// Request policy is intentionally excluded after planning: shallow boundaries and
    /// filters travel separately on the wire, while a self-contained pack is determined
    /// by its authorized object set and thin-pack mode.
    #[must_use]
    pub fn generated_pack_cache_key(
        &self,
        authorization_digest: [u8; 32],
        object_ids: &[ObjectId],
        thin_pack: bool,
    ) -> GeneratedPackCacheKey {
        generated_pack_cache_key(
            &self.state.identity,
            &self.state.git_validation_digest,
            authorization_digest,
            object_ids,
            thin_pack,
        )
    }

    /// Bind an exact fetch request to this pinned repository and authorization state.
    ///
    /// This key permits identical callers to coordinate before an expensive object plan is
    /// materialized. The caller-provided digest must cover every request semantic that can
    /// affect the response pack.
    #[must_use]
    pub fn generated_pack_request_cache_key(
        &self,
        authorization_digest: [u8; 32],
        request_digest: [u8; 32],
    ) -> GeneratedPackRequestCacheKey {
        generated_pack_request_cache_key(
            &self.state.identity,
            &self.state.git_validation_digest,
            authorization_digest,
            request_digest,
        )
    }

    /// Generate a self-contained pack from verified object IDs in this pinned
    /// repository generation. An exact single-pack closure reuses its verified
    /// immutable pack; other selections are read and written in bounded batches.
    pub async fn generate_pack(
        &self,
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_with_bases_mode(object_ids, &[], false, false, cancellation)
            .await
    }

    /// Generate one exact pack for an existing shallow client's negotiation.
    ///
    /// The pinned immutable pack inventory is materialized locally so Git can
    /// apply its shallow-boundary graph semantics without object-store reads
    /// per traversed object. The generated object index is checked against
    /// Git's exact revision selection before the pack is returned.
    pub async fn generate_shallow_fetch_pack(
        &self,
        wants: &[ObjectId],
        common_haves: &[ObjectId],
        shallow: &[ObjectId],
        included_tags: &[crab_git::repack::ShallowFetchTag],
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        let operation = self
            .operation(OperationKind::UploadPack, cancellation)
            .await?;
        let result = async {
            let inventory = self.state.inventory.values().copied().collect::<Vec<_>>();
            let inventory_bytes = inventory
                .iter()
                .fold(0_u64, |total, pack| total.saturating_add(pack.pack_size));
            let source_artifact_bytes = repack_source_artifact_bytes(&inventory)?;
            if source_artifact_bytes > operation.max_fetched_bytes() {
                return Err(Error::LimitExceeded {
                    limit: "native shallow source bytes",
                    actual: source_artifact_bytes,
                    maximum: operation.max_fetched_bytes(),
                });
            }

            let started = Instant::now();
            let source_pack_count = inventory.len();
            let workspace = tempfile::tempdir().map_err(io_error)?;
            let download_dir = workspace.path().join("source-packs");
            std::fs::create_dir_all(&download_dir).map_err(io_error)?;
            let source_download_started = Instant::now();
            let sources =
                download_repack_sources(&operation, inventory, &download_dir, None).await?;
            let source_download_ms = source_download_started.elapsed().as_millis() as u64;
            let wants = wants.to_vec();
            let common_haves = common_haves.to_vec();
            let shallow = shallow.to_vec();
            let included_tags = included_tags.to_vec();
            let maximum_objects =
                usize::try_from(operation.max_logical_objects()).unwrap_or(usize::MAX);
            let repacked = tokio::task::spawn_blocking(move || {
                crab_git::repack::repack_shallow_fetch(
                    &sources,
                    &wants,
                    &common_haves,
                    &shallow,
                    &included_tags,
                    maximum_objects,
                )
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?
            .map_err(|source| Error::ResponsePackConsolidation { source })?;
            let pack = adopt_repacked_pack(&operation, repacked, cancellation).await?;
            tracing::info!(
                target: "crab_remote_git::telemetry",
                telemetry_event = "pack_generation",
                strategy = "native_shallow_negotiation",
                source_pack_count,
                object_count = pack.object_count,
                source_bytes = inventory_bytes,
                source_download_ms,
                response_bytes = pack.size,
                pack_generation_ms = started.elapsed().as_millis() as u64,
                "remote Git shallow response pack generated from pinned packs"
            );
            Ok(pack)
        }
        .await;
        operation.finish(result).await
    }

    /// Generate a pack that may retain deltas against client-proven base
    /// objects. Every base not in `object_ids` must already be held by the
    /// receiving Git client under the pinned negotiation result.
    pub async fn generate_pack_with_bases(
        &self,
        object_ids: &[ObjectId],
        thin_bases: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_with_bases_mode(object_ids, thin_bases, false, false, cancellation)
            .await
    }

    /// Generate a thin pack for an unfiltered, non-shallow client whose common
    /// haves prove the complete prior object closure.
    ///
    /// Callers must only use this for the terminal Git negotiation where the
    /// request has no filter or shallow boundary and the client advertised
    /// `thin-pack`. Git's common-have contract then permits delta entries to
    /// retain any base already reachable from those haves; other requests use
    /// [`Self::generate_pack_with_bases`] and materialize those bases.
    pub async fn generate_pack_with_external_bases(
        &self,
        object_ids: &[ObjectId],
        thin_bases: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_with_bases_mode(object_ids, thin_bases, false, true, cancellation)
            .await
    }

    async fn generate_pack_with_bases_mode(
        &self,
        object_ids: &[ObjectId],
        thin_bases: &[ObjectId],
        allow_dense_selected_assembly: bool,
        allow_external_bases: bool,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        let allow_external_bases = allow_external_bases && !thin_bases.is_empty();
        let operation = self
            .operation(OperationKind::UploadPack, cancellation)
            .await?;
        let maximum = usize::try_from(operation.max_logical_objects()).unwrap_or(usize::MAX);
        let capacity = object_ids.len().min(maximum);
        let mut unique = Vec::with_capacity(capacity);
        let mut seen = HashSet::with_capacity(capacity);
        let result = if object_ids.len() > capacity {
            Err(Error::LimitExceeded {
                limit: "pack object count",
                actual: object_ids.len() as u64,
                maximum: operation.max_logical_objects(),
            })
        } else {
            let mut result = Ok(());
            for oid in object_ids {
                if seen.insert(*oid) {
                    if unique.len() >= maximum {
                        result = Err(Error::LimitExceeded {
                            limit: "pack object count",
                            actual: unique.len().saturating_add(1) as u64,
                            maximum: operation.max_logical_objects(),
                        });
                        break;
                    }
                    unique.push(*oid);
                }
            }
            result.map(|()| unique)
        };
        // Keep propagation inside this scope so every generation failure still
        // reaches explicit locator-session closure with its semantic error.
        let result = async {
            match result {
                Ok(unique) => {
                    match try_reuse_exact_pack(
                        self,
                        &operation,
                        &unique,
                        if allow_external_bases {
                            thin_bases
                        } else {
                            &[]
                        },
                        cancellation,
                    )
                    .await
                    {
                        Ok(Some(pack)) => Ok(pack),
                        Ok(None) => {
                            if thin_bases.is_empty() {
                                match Self::try_consolidate_complete_pack(
                                    self,
                                    &operation,
                                    &unique,
                                    cancellation,
                                )
                                .await?
                                {
                                    Some(pack) => Ok(pack),
                                    None => {
                                        let assembled = if allow_dense_selected_assembly {
                                            Self::try_assemble_selected_pack(
                                                self,
                                                &operation,
                                                &unique,
                                                cancellation,
                                            )
                                            .await?
                                        } else {
                                            None
                                        };
                                        match assembled {
                                            Some(pack) => Ok(pack),
                                            None => {
                                                let concatenated =
                                                    Self::try_concatenate_selected_packs(
                                                        self,
                                                        &operation,
                                                        &unique,
                                                        &[],
                                                        cancellation,
                                                    )
                                                    .await?;
                                                match concatenated {
                                                    Some(pack) => Ok(pack),
                                                    None => match Self::try_repack_selected_pack(
                                                        self,
                                                        &operation,
                                                        &unique,
                                                        cancellation,
                                                    )
                                                    .await?
                                                    {
                                                        Some(pack) => Ok(pack),
                                                        None => {
                                                            generate_pack_with_operation(
                                                                &operation,
                                                                &unique,
                                                                thin_bases,
                                                                None,
                                                                allow_external_bases,
                                                                "packed_entries",
                                                                cancellation,
                                                            )
                                                            .await
                                                        }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                // A negotiated thin response can still be the exact union of
                                // complete immutable members. Keep those packed entries and their
                                // proven cross-member REF_DELTA bases intact instead of inflating
                                // every entry through the response writer. Any overlap, missing
                                // member, or unproven base falls through to the bounded generator.
                                let selected_object_set =
                                    unique.iter().copied().collect::<HashSet<_>>();
                                if unique.len() >= SELECTED_PACK_UNION_MIN_OBJECTS {
                                    // Locator admission is itself a remote read. Do not probe a
                                    // small frontier that can never amortize downloading complete
                                    // members and their sidecars; the normal bounded writer is
                                    // cheaper for those fetches.
                                    let mut allowed_external_bases = thin_bases.to_vec();
                                    allowed_external_bases.extend(unique.iter().copied());
                                    match Self::try_concatenate_selected_packs(
                                        self,
                                        &operation,
                                        &unique,
                                        &allowed_external_bases,
                                        cancellation,
                                    )
                                    .await?
                                    {
                                        Some(pack) => Ok(pack),
                                        None => {
                                            generate_pack_with_operation(
                                                &operation,
                                                &unique,
                                                thin_bases,
                                                Some(&selected_object_set),
                                                allow_external_bases,
                                                "packed_entries",
                                                cancellation,
                                            )
                                            .await
                                        }
                                    }
                                } else {
                                    generate_pack_with_operation(
                                        &operation,
                                        &unique,
                                        thin_bases,
                                        Some(&selected_object_set),
                                        allow_external_bases,
                                        "packed_entries",
                                        cancellation,
                                    )
                                    .await
                                }
                            }
                        }
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            }
        }
        .await;
        operation.finish(result).await
    }

    async fn try_assemble_selected_pack(
        repository: &RemoteGitRepository,
        operation: &crate::OperationContext,
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<Option<GeneratedPack>> {
        let (inventory_objects, inventory_bytes) =
            repository
                .state
                .inventory
                .values()
                .fold((0_u64, 0_u64), |(objects, bytes), pack| {
                    (
                        objects.saturating_add(pack.object_count),
                        bytes.saturating_add(pack.pack_size),
                    )
                });
        if !Self::selected_pack_repack_candidate(
            inventory_objects,
            object_ids.len(),
            SELECTED_PACK_ASSEMBLY_MIN_OBJECTS,
        ) || (object_ids.len() as u64).saturating_mul(2) < inventory_objects
            || inventory_bytes > operation.max_fetched_bytes()
        {
            return Ok(None);
        }

        // REF_DELTA names its base by OID, so the base may be emitted in a
        // later batch. OFS_DELTA is rewritten by PackWriter before it leaves
        // this path, making a dependency sort unnecessary for dense reads.
        let selected_objects = object_ids.iter().copied().collect::<HashSet<_>>();
        let pack = generate_pack_with_operation(
            operation,
            object_ids,
            &[],
            Some(&selected_objects),
            false,
            "selected_packed_entries",
            cancellation,
        )
        .await?;
        Ok(Some(pack))
    }

    async fn try_concatenate_selected_packs(
        repository: &RemoteGitRepository,
        operation: &crate::OperationContext,
        object_ids: &[ObjectId],
        allowed_external_bases: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<Option<GeneratedPack>> {
        if object_ids.len() < 2 || repository.state.inventory.len() < 2 {
            return Ok(None);
        }

        let locators = operation.lookup_packed_entry_locators(object_ids).await?;
        let Some(grouped) = Self::complete_selected_pack_groups(
            object_ids,
            &locators,
            &repository.state.inventory,
        )?
        else {
            return Ok(None);
        };

        for group in &grouped {
            if operation
                .single_pack_checksum_for_exact_objects(
                    group.inventory.pack_id,
                    &group.objects,
                    allowed_external_bases,
                )
                .await?
                .is_none()
            {
                return Ok(None);
            }
        }
        let selected = grouped
            .into_iter()
            .map(|group| group.inventory)
            .collect::<Vec<_>>();

        let source_artifact_bytes = repack_source_artifact_bytes(&selected)?;
        if source_artifact_bytes > operation.max_fetched_bytes() {
            return Ok(None);
        }
        let response_bytes = selected.iter().try_fold(12_u64, |total, pack| {
            total
                .checked_add(pack.pack_size)
                .and_then(|total| total.checked_sub(12))
                .ok_or(Error::Corrupt {
                    stage: crate::CorruptionStage::Inventory,
                })
        })?;
        if response_bytes > operation.max_response_bytes() {
            return Ok(None);
        }

        let started = Instant::now();
        let workspace = tempfile::tempdir().map_err(io_error)?;
        let download_dir = workspace.path().join("source-packs");
        std::fs::create_dir_all(&download_dir).map_err(io_error)?;
        let sources = download_repack_sources(operation, selected, &download_dir, None).await?;
        let source_pack_count = sources.len();
        let concatenated = tokio::task::spawn_blocking(move || {
            crab_git::repack::concatenate_complete_pack_inventory(&sources)
        })
        .await
        .map_err(|source| Error::DecodeTask { source })?
        .map_err(|source| Error::ResponsePackConsolidation { source })?;
        let pack = adopt_concatenated_pack(operation, concatenated, cancellation).await?;
        drop(workspace);
        tracing::info!(
            target: "crab_remote_git::telemetry",
            telemetry_event = "pack_generation",
            strategy = "selected_complete_pack_concatenation",
            source_pack_count,
            selected_objects = object_ids.len(),
            source_bytes = source_artifact_bytes,
            response_bytes = pack.size,
            thin_pack = !allowed_external_bases.is_empty(),
            pack_generation_ms = started.elapsed().as_millis() as u64,
            "remote Git response pack concatenated from complete selected members"
        );
        Ok(Some(pack))
    }

    async fn try_consolidate_complete_pack(
        repository: &RemoteGitRepository,
        operation: &crate::OperationContext,
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<Option<GeneratedPack>> {
        let inventory = repository
            .state
            .inventory
            .values()
            .copied()
            .collect::<Vec<_>>();
        let inventory_objects = inventory
            .iter()
            .fold(0_u64, |total, pack| total.saturating_add(pack.object_count));
        let source_artifact_bytes = repack_source_artifact_bytes(&inventory)?;
        let exact_candidate = Self::complete_pack_consolidation_candidate(
            inventory.len(),
            inventory_objects,
            object_ids.len(),
        );
        let near_candidate = Self::near_complete_pack_consolidation_candidate(
            inventory.len(),
            inventory_objects,
            object_ids.len(),
        );
        if !exact_candidate && !near_candidate {
            return Ok(None);
        }
        if source_artifact_bytes > operation.max_fetched_bytes() {
            return Ok(None);
        }

        let started = Instant::now();
        let source_pack_count = inventory.len();
        let workspace = tempfile::tempdir().map_err(io_error)?;
        let download_dir = workspace.path().join("source-packs");
        std::fs::create_dir_all(&download_dir).map_err(io_error)?;
        let source_download_started = Instant::now();
        let sources = download_repack_sources(operation, inventory, &download_dir, None).await?;
        let source_download_ms = source_download_started.elapsed().as_millis() as u64;
        let inventory_check_started = Instant::now();
        let check_sources = sources.clone();
        let selected_oids = object_ids.to_vec();
        let source_inventory_covers = tokio::task::spawn_blocking(move || {
            crab_git::repack::source_pack_inventory_covers_object_ids(
                &check_sources,
                &selected_oids,
            )
        })
        .await
        .map_err(|source| Error::DecodeTask { source })?
        .map_err(|source| Error::ResponsePackConsolidation { source })?;
        let source_inventory_check_ms = inventory_check_started.elapsed().as_millis() as u64;
        tracing::debug!(
            source_inventory_covers,
            source_inventory_check_ms,
            "checked staged pack indexes against the exact response object set"
        );
        if source_inventory_covers {
            let concat_sources = sources.clone();
            let concatenated = tokio::task::spawn_blocking(move || {
                crab_git::repack::concatenate_complete_pack_inventory(&concat_sources)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?;
            match concatenated {
                Ok(concatenated) => {
                    let pack =
                        adopt_concatenated_pack(operation, concatenated, cancellation).await?;
                    drop(workspace);
                    tracing::info!(
                        target: "crab_remote_git::telemetry",
                        telemetry_event = "pack_generation",
                        strategy = "complete_pack_concatenation",
                        source_pack_count,
                        object_count = pack.object_count,
                        inventory_objects,
                        selected_objects = object_ids.len(),
                        source_download_ms,
                        source_inventory_check_ms,
                        response_bytes = pack.size,
                        pack_generation_ms = started.elapsed().as_millis() as u64,
                        "remote Git response pack produced from staged pack inventory"
                    );
                    return Ok(Some(pack));
                }
                Err(error) => {
                    tracing::debug!(
                        error = %error,
                        error_debug = ?error,
                        "complete pack concatenation was not usable; falling back to Git consolidation"
                    );
                }
            }
        }

        let (repacked, strategy) = if near_candidate && !source_inventory_covers {
            let selected_oids = object_ids.to_vec();
            let repack_sources = sources.clone();
            let repacked = tokio::task::spawn_blocking(move || {
                crab_git::repack::repack_selected_objects(&repack_sources, &selected_oids)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?
            .map_err(|source| Error::ResponsePackConsolidation { source })?;
            (repacked, "selected_object_repack")
        } else {
            let repack_sources = sources.clone();
            let repacked = tokio::task::spawn_blocking(move || {
                crab_git::repack::consolidate_pack_suffix_for_response(&repack_sources)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?
            .map_err(|source| Error::ResponsePackConsolidation { source })?;
            let strategy = if exact_candidate {
                "complete_pack_consolidation"
            } else {
                "near_complete_pack_consolidation"
            };
            (repacked, strategy)
        };
        let generated = repacked.packs().first().ok_or(Error::InternalInvariant {
            invariant: "complete pack consolidation produced no pack",
        })?;
        let matches_selection = generated_pack_matches_object_ids(generated, object_ids)?;
        let (repacked, strategy) = if matches_selection {
            (repacked, strategy)
        } else if near_candidate {
            tracing::debug!(
                inventory_objects,
                selected_objects = object_ids.len(),
                "near-complete pack consolidation contained a different object set; reusing staged sources for exact selected repack"
            );
            drop(repacked);
            let repack_sources = sources.clone();
            let selected_oids = object_ids.to_vec();
            let repacked = tokio::task::spawn_blocking(move || {
                crab_git::repack::repack_selected_objects(&repack_sources, &selected_oids)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })?
            .map_err(|source| Error::ResponsePackConsolidation { source })?;
            (repacked, "selected_object_repack")
        } else {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory,
            });
        };
        let pack = adopt_repacked_pack(operation, repacked, cancellation).await?;
        drop(workspace);
        tracing::info!(
            target: "crab_remote_git::telemetry",
            telemetry_event = "pack_generation",
            strategy,
            source_pack_count,
            object_count = pack.object_count,
            inventory_objects,
            selected_objects = object_ids.len(),
            source_download_ms,
            source_inventory_check_ms,
            response_bytes = pack.size,
            pack_generation_ms = started.elapsed().as_millis() as u64,
            "remote Git response pack produced from staged pack inventory"
        );
        Ok(Some(pack))
    }

    async fn try_repack_selected_pack(
        repository: &RemoteGitRepository,
        operation: &crate::OperationContext,
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<Option<GeneratedPack>> {
        let inventory = repository
            .state
            .inventory
            .values()
            .copied()
            .collect::<Vec<_>>();
        let inventory_objects = inventory
            .iter()
            .fold(0_u64, |total, pack| total.saturating_add(pack.object_count));
        // A large branch can cover less than half a repository's union. Keep
        // that selection on the file-backed exact-object repack path instead
        // of accumulating decoded objects in the conservative batch writer.
        // Selected source admission and fetched/response byte limits still
        // apply; the output index must contain exactly the requested OIDs.
        if !Self::selected_pack_repack_candidate(
            inventory_objects,
            object_ids.len(),
            SELECTED_PACK_REPACK_MIN_OBJECTS,
        ) {
            return Ok(None);
        }
        let inventory =
            Self::selected_repack_inventory(operation, &inventory, object_ids, cancellation)
                .await?;
        let inventory_bytes = inventory
            .iter()
            .fold(0_u64, |total, pack| total.saturating_add(pack.pack_size));
        let source_artifact_bytes = repack_source_artifact_bytes(&inventory)?;
        if source_artifact_bytes > operation.max_fetched_bytes() {
            return Ok(None);
        }

        let started = Instant::now();
        let source_pack_count = inventory.len();
        let workspace = tempfile::tempdir().map_err(io_error)?;
        let download_dir = workspace.path().join("source-packs");
        std::fs::create_dir_all(&download_dir).map_err(io_error)?;
        let source_download_started = Instant::now();
        let sources = download_repack_sources(operation, inventory, &download_dir, None).await?;
        let source_download_ms = source_download_started.elapsed().as_millis() as u64;
        let selected_oids = object_ids.to_vec();
        let repacked = tokio::task::spawn_blocking(move || {
            crab_git::repack::repack_selected_objects(&sources, &selected_oids)
        })
        .await
        .map_err(|source| Error::DecodeTask { source })?
        .map_err(|source| Error::ResponsePackConsolidation { source })?;
        let pack = adopt_repacked_pack(operation, repacked, cancellation).await?;
        drop(workspace);
        tracing::info!(
            target: "crab_remote_git::telemetry",
            telemetry_event = "pack_generation",
            strategy = "selected_object_repack",
            source_pack_count,
            object_count = pack.object_count,
            source_bytes = inventory_bytes,
            source_download_ms,
            response_bytes = pack.size,
            pack_generation_ms = started.elapsed().as_millis() as u64,
            "remote Git response pack repacked from selected objects"
        );
        Ok(Some(pack))
    }

    async fn selected_repack_inventory(
        operation: &crate::OperationContext,
        inventory: &[GitPackInventoryEntry],
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<Vec<GitPackInventoryEntry>> {
        let inventory_by_id = inventory
            .iter()
            .copied()
            .map(|entry| (entry.pack_id, entry))
            .collect::<HashMap<_, _>>();
        let mut pending = object_ids.to_vec();
        let mut queued = pending.iter().copied().collect::<HashSet<_>>();
        let mut selected_pack_ids = HashSet::new();
        while !pending.is_empty() {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let requested = std::mem::take(&mut pending);
            let locators = operation.lookup_packed_entry_locators(&requested).await?;
            if locators.len() != requested.len() {
                return Err(Error::Corrupt {
                    stage: crate::CorruptionStage::Locator,
                });
            }
            Self::extend_selected_repack_inventory(
                &inventory_by_id,
                locators,
                &mut queued,
                &mut pending,
                &mut selected_pack_ids,
            )?;
        }
        let selected = inventory
            .iter()
            .copied()
            .filter(|entry| selected_pack_ids.contains(&entry.pack_id))
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory,
            });
        }
        Ok(selected)
    }

    fn extend_selected_repack_inventory(
        inventory: &HashMap<MerkleHash, GitPackInventoryEntry>,
        locators: Vec<GitObjectLocator>,
        queued: &mut HashSet<ObjectId>,
        pending: &mut Vec<ObjectId>,
        selected_pack_ids: &mut HashSet<MerkleHash>,
    ) -> Result<()> {
        for locator in locators {
            if !inventory.contains_key(&locator.pack_id) {
                return Err(Error::Corrupt {
                    stage: crate::CorruptionStage::Inventory,
                });
            }
            selected_pack_ids.insert(locator.pack_id);
            if let Some(base) = locator.metadata.delta_base_oid {
                let base = ObjectId::from(base);
                if queued.insert(base) {
                    pending.push(base);
                }
            }
        }
        Ok(())
    }

    fn complete_selected_pack_groups(
        object_ids: &[ObjectId],
        locators: &[GitObjectLocator],
        inventory: &HashMap<MerkleHash, GitPackInventoryEntry>,
    ) -> Result<Option<Vec<SelectedPackGroup>>> {
        if object_ids.len() != locators.len() {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::Locator,
            });
        }
        let mut unique = HashSet::with_capacity(object_ids.len());
        if !object_ids.iter().copied().all(|oid| unique.insert(oid)) {
            return Ok(None);
        }
        let mut grouped = HashMap::<MerkleHash, Vec<ObjectId>>::new();
        for (oid, locator) in object_ids.iter().copied().zip(locators.iter().copied()) {
            grouped.entry(locator.pack_id).or_default().push(oid);
        }
        if grouped.len() < 2 {
            return Ok(None);
        }
        let mut complete = Vec::with_capacity(grouped.len());
        for (pack_id, mut objects) in grouped {
            objects.sort_unstable();
            let Some(pack) = inventory.get(&pack_id).copied() else {
                return Err(Error::Corrupt {
                    stage: crate::CorruptionStage::Inventory,
                });
            };
            if pack.object_count != objects.len() as u64 {
                return Ok(None);
            }
            complete.push(SelectedPackGroup {
                inventory: pack,
                objects,
            });
        }
        complete.sort_unstable_by(|left, right| {
            left.inventory
                .pack_id
                .to_string()
                .cmp(&right.inventory.pack_id.to_string())
        });
        Ok(Some(complete))
    }

    fn complete_pack_consolidation_candidate(
        pack_count: usize,
        inventory_objects: u64,
        selected_objects: usize,
    ) -> bool {
        pack_count > 1
            && selected_objects >= COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS
            && inventory_objects == selected_objects as u64
    }

    fn near_complete_pack_consolidation_candidate(
        pack_count: usize,
        inventory_objects: u64,
        selected_objects: usize,
    ) -> bool {
        // Incremental packs can repeat OIDs already present in older packs.
        let selected_objects = u64::try_from(selected_objects).unwrap_or(u64::MAX);
        let extra_objects = inventory_objects.saturating_sub(selected_objects);
        pack_count > 1
            && selected_objects >= COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64
            && extra_objects > 0
            && extra_objects <= selected_objects / 100
    }

    fn selected_pack_repack_candidate(
        inventory_objects: u64,
        selected_objects: usize,
        minimum_objects: usize,
    ) -> bool {
        let selected_objects = u64::try_from(selected_objects).unwrap_or(u64::MAX);
        selected_objects >= u64::try_from(minimum_objects).unwrap_or(u64::MAX)
            && selected_objects < inventory_objects
    }

    /// Whether a no-have response of `object_count` objects should be shared
    /// through [`Self::generate_pack_cached`] rather than generated directly.
    ///
    /// A cache miss publishes the pack under a cross-process lease: several
    /// sequential storage round trips. Rebuilding a smaller response for each
    /// requester costs less, and Git's one-object lazy fetches are this small.
    #[must_use]
    pub fn shares_generated_pack(object_count: usize) -> bool {
        object_count >= GENERATED_PACK_CACHE_MIN_OBJECTS
    }

    /// Whether a response planned from this pinned snapshot can be large enough to share.
    ///
    /// Request-bound caching coordinates before planning. A snapshot smaller than
    /// the sharing threshold only yields responses that are cheaper to rebuild.
    #[must_use]
    pub fn shares_generated_responses(&self) -> bool {
        let objects = self
            .state
            .inventory
            .values()
            .fold(0_u64, |total, pack| total.saturating_add(pack.object_count));
        Self::shares_generated_pack(usize::try_from(objects).unwrap_or(usize::MAX))
    }

    /// Reuse or publish one immutable generation- and authorization-bound pack.
    ///
    /// Callers must use this only for no-have requests. Incremental fetches
    /// retain their request-local negotiation and are never artifact cached.
    pub async fn generate_pack_cached(
        &self,
        object_ids: &[ObjectId],
        cache_key: GeneratedPackCacheKey,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_cached_mode(object_ids, cache_key, false, cancellation)
            .await
    }

    /// Reuse or publish a response pack for a catalog-exact dense filter.
    ///
    /// Callers must restrict this entry point to no-have requests using only
    /// `blob:none` or `object:type` catalog filters without shallow state.
    pub async fn generate_pack_cached_with_dense_selection(
        &self,
        object_ids: &[ObjectId],
        cache_key: GeneratedPackCacheKey,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_cached_mode(object_ids, cache_key, true, cancellation)
            .await
    }

    /// Reuse or publish one self-contained response pack for an exact request.
    ///
    /// Coordination happens before `producer` is polled, so identical processes do not repeat
    /// object planning. The request key must bind every planning semantic and callers must
    /// produce a verified self-contained pack. The producer must observe its
    /// supplied cancellation token and finish cleanup before returning.
    pub async fn generate_pack_request_cached<E, F, Fut>(
        &self,
        cache_key: GeneratedPackRequestCacheKey,
        producer: F,
        cancellation: &CancellationToken,
    ) -> std::result::Result<GeneratedPack, GeneratedPackRequestCacheError<E>>
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = std::result::Result<GeneratedPack, E>>,
    {
        produce_request_cached_pack(self, cache_key, producer, cancellation).await
    }

    async fn generate_pack_cached_mode(
        &self,
        object_ids: &[ObjectId],
        cache_key: GeneratedPackCacheKey,
        allow_dense_selected_assembly: bool,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        if !cache_key.matches_selection(object_ids) {
            return Err(Error::InternalInvariant {
                invariant: "generated pack cache key does not match object selection",
            });
        }
        if let Some(pack) = load_cached_pack_retrying_transient(
            self,
            cache_key.hex(),
            Some(object_ids.len()),
            true,
            cancellation,
        )
        .await?
        {
            record_generated_pack_cache(self, crate::CacheOutcome::Hit, 1);
            return Ok(pack);
        }
        record_generated_pack_cache(self, crate::CacheOutcome::Miss, 1);
        let repository = self.clone();
        let object_ids = object_ids.to_vec();
        let runtime = Arc::clone(&self.state.runtime);
        let generated = runtime
            .generate_pack_singleflight(
                cache_key,
                self.state.options,
                cancellation,
                move |background_cancellation| async move {
                    produce_cached_pack(
                        &repository,
                        &object_ids,
                        cache_key,
                        allow_dense_selected_assembly,
                        &background_cancellation,
                    )
                    .await
                },
            )
            .await?;
        Ok(generated.as_ref().clone())
    }
}

fn merge_inventory_parts<T, U>(packs: Result<T>, catalog: Result<U>) -> Result<(T, U)> {
    let packs = packs.map_err(|error| error.after_interruption(false));
    let catalog = catalog.map_err(|error| error.after_interruption(false));
    match (packs, catalog) {
        (Ok(packs), Ok(catalog)) => Ok((packs, catalog)),
        (Err(Error::Cancelled), Err(catalog_error))
            if !matches!(catalog_error, Error::Cancelled) =>
        {
            Err(catalog_error)
        }
        (Err(pack_error), Err(Error::Cancelled)) if !matches!(pack_error, Error::Cancelled) => {
            Err(pack_error)
        }
        (Err(pack_error), _) => Err(pack_error),
        (_, Err(catalog_error)) => Err(catalog_error),
    }
}

fn generated_pack_matches_object_ids(
    generated: &crab_git::repack::GeometricRepackedPack,
    object_ids: &[ObjectId],
) -> Result<bool> {
    if generated.object_count != u64::try_from(object_ids.len()).unwrap_or(u64::MAX) {
        return Ok(false);
    }
    let locations = crab_git::pack_locator::PackLocationIter::open(
        generated.index_path(),
        generated.reverse_index_path(),
        generated.pack_size,
    )
    .map_err(|source| Error::ResponsePackConsolidation {
        source: crab_git::repack::RepackError::from(source),
    })?;
    // Git v2 indexes already keep OIDs sorted; compare against that order
    // instead of allocating a hash table for every object in a large response.
    let mut expected = object_ids.to_vec();
    expected.sort_unstable();
    Ok(locations.matches_sorted_object_ids(&expected))
}

async fn adopt_repacked_pack(
    operation: &crate::OperationContext,
    repacked: crab_git::repack::GeometricRepackedRepository,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let generated = repacked.packs().first().ok_or(Error::InternalInvariant {
        invariant: "Git repack produced no pack",
    })?;
    let pack = adopt_pack_path(
        operation,
        generated.pack_path(),
        generated.pack_size,
        &generated.git_sha1,
        generated.pack_hash,
        generated.object_count,
        cancellation,
    )
    .await?;
    drop(repacked);
    Ok(pack)
}

async fn adopt_concatenated_pack(
    operation: &crate::OperationContext,
    concatenated: crab_git::repack::ConcatenatedPack,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let pack = adopt_pack_path(
        operation,
        concatenated.pack_path(),
        concatenated.pack_size,
        &concatenated.git_sha1,
        concatenated.pack_hash,
        concatenated.object_count,
        cancellation,
    )
    .await?;
    drop(concatenated);
    Ok(pack)
}

async fn adopt_pack_path(
    operation: &crate::OperationContext,
    pack_path: &Path,
    pack_size: u64,
    git_sha1: &str,
    content_hash: [u8; 32],
    object_count: u64,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    operation
        .charge(BudgetDimension::LogicalObjects, object_count)
        .await?;
    operation
        .charge(BudgetDimension::ResponseBytes, pack_size)
        .await?;
    let checksum = decode_hex::<20>(git_sha1).ok_or(Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    })?;
    let destination = NamedTempFile::new().map_err(io_error)?;
    let destination_path = destination.path().to_owned();
    let destination = destination.into_temp_path();
    std::fs::remove_file(&destination_path).map_err(io_error)?;
    std::fs::rename(pack_path, &destination_path).map_err(io_error)?;
    let file = std::fs::File::open(&destination_path).map_err(io_error)?;
    let file = NamedTempFile::from_parts(file, destination);
    let pack = GeneratedPack {
        file: Arc::new(file),
        size: pack_size,
        checksum,
        content_hash,
        object_count: u32::try_from(object_count).map_err(|_| Error::LimitExceeded {
            limit: "pack object count",
            actual: object_count,
            maximum: u32::MAX as u64,
        })?,
        shallow_boundary: Arc::default(),
    };
    // The producer validated and hashed these bytes before ownership transfer.
    // Rehashing here would scan the response pack before publication and streaming.
    Ok(pack)
}

async fn download_repack_sources(
    operation: &crate::OperationContext,
    inventory: Vec<GitPackInventoryEntry>,
    download_dir: &Path,
    progress: Option<&(dyn Fn(PackDownloadProgress) + Send + Sync)>,
) -> Result<Vec<crab_git::repack::RepackSource>> {
    let cancellation = operation.cancellation();
    let packs_total = inventory.len() as u64;
    let total_bytes = inventory
        .iter()
        .fold(0_u64, |total, pack| total.saturating_add(pack.pack_size));
    let bytes_downloaded = AtomicU64::new(0);
    let packs_completed = AtomicU64::new(0);
    if let Some(progress) = progress {
        progress(PackDownloadProgress {
            packs_completed: 0,
            packs_total,
            bytes_downloaded: 0,
            total_bytes,
        });
    }
    download_repack_sources_with(
        inventory,
        download_dir.to_owned(),
        cancellation,
        SOURCE_PACK_DOWNLOAD_CONCURRENCY,
        |pack, path| {
            let bytes_downloaded = &bytes_downloaded;
            let packs_completed = &packs_completed;
            async move {
                let index_maximum =
                    crab_git::max_pack_index_size(pack.object_count).ok_or(Error::Corrupt {
                        stage: crate::CorruptionStage::Inventory,
                    })?;
                let reverse_maximum =
                    crab_git::pack_reverse_index_size(pack.object_count).ok_or(Error::Corrupt {
                        stage: crate::CorruptionStage::Inventory,
                    })?;
                let index_path = path.with_extension("idx");
                let reverse_index_path = path.with_extension("rev");
                let report_bytes = |bytes: u64| {
                    let bytes_downloaded = bytes_downloaded
                        .fetch_add(bytes, Ordering::Relaxed)
                        .saturating_add(bytes);
                    if let Some(progress) = progress {
                        progress(PackDownloadProgress {
                            packs_completed: packs_completed.load(Ordering::Relaxed),
                            packs_total,
                            bytes_downloaded,
                            total_bytes,
                        });
                    }
                };
                // The body and its immutable sidecars are independent objects.
                // Keep the pack-level fanout bounded by the surrounding stream,
                // while overlapping their latency under the runtime origin
                // semaphore.
                let body = async {
                    operation
                        .download_pack_to_path(
                            pack.pack_id,
                            pack.pack_size,
                            &path,
                            Some(&report_bytes),
                        )
                        .await
                        .inspect_err(|_| cancellation.cancel())
                };
                let index = async {
                    operation
                        .download_pack_index_to_path(pack.pack_id, index_maximum, &index_path)
                        .await
                        .inspect_err(|_| cancellation.cancel())
                };
                let reverse_index = async {
                    operation
                        .download_pack_reverse_index_to_path(
                            pack.pack_id,
                            reverse_maximum,
                            &reverse_index_path,
                        )
                        .await
                        .inspect_err(|_| cancellation.cancel())
                };
                // Await every writer after a failure. Dropping a Tokio file
                // future can leave queued writes alive past workspace cleanup.
                let (body, index, reverse_index) = tokio::join!(body, index, reverse_index);
                let sidecars = merge_inventory_parts(index, reverse_index);
                let (verified_identity, _) = merge_inventory_parts(body, sidecars)?;
                let completed = packs_completed.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(progress) = progress {
                    progress(PackDownloadProgress {
                        packs_completed: completed,
                        packs_total,
                        bytes_downloaded: bytes_downloaded.load(Ordering::Relaxed),
                        total_bytes,
                    });
                }
                Ok(Some(verified_identity))
            }
        },
    )
    .await
}

async fn download_repack_sources_with<F, Fut>(
    inventory: Vec<GitPackInventoryEntry>,
    download_dir: PathBuf,
    cancellation: &CancellationToken,
    max_concurrency: usize,
    download: F,
) -> Result<Vec<crab_git::repack::RepackSource>>
where
    F: Fn(GitPackInventoryEntry, PathBuf) -> Fut + Sync,
    Fut: Future<Output = Result<Option<crab_git::pack::VerifiedPackIdentity>>> + Send,
{
    let concurrency = inventory.len().min(max_concurrency.max(1)).max(1);
    let mut downloads = stream::iter(inventory.into_iter().enumerate().map(|(index, pack)| {
        let path = download_dir.join(format!("pack-{index}-{}.pack", pack.pack_id));
        let index_path = path.with_extension("idx");
        let reverse_index_path = path.with_extension("rev");
        let download = &download;
        async move {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            std::fs::File::create(&path).map_err(io_error)?;
            std::fs::File::create(&index_path).map_err(io_error)?;
            std::fs::File::create(&reverse_index_path).map_err(io_error)?;
            let verified_identity = download(pack, path.clone()).await?;
            Ok::<_, Error>((
                index,
                crab_git::repack::RepackSource {
                    canonical_id: pack.pack_id.to_string(),
                    path,
                    index_path,
                    reverse_index_path,
                    size: pack.pack_size,
                    object_count: pack.object_count,
                    verified_identity,
                },
            ))
        }
    }))
    .buffer_unordered(concurrency);
    let mut sources = Vec::new();
    let mut failure = None;
    while let Some(result) = downloads.next().await {
        match result {
            Ok(source) => sources.push(source),
            Err(error) => {
                cancellation.cancel();
                let error = error.after_interruption(false);
                // A sibling may observe cancellation before the failing source
                // is yielded. Keep the source error, while draining all writers.
                if failure.is_none() || matches!(failure, Some(Error::Cancelled)) {
                    failure = Some(error);
                }
            }
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    sources.sort_unstable_by_key(|(index, _)| *index);
    Ok(sources.into_iter().map(|(_, source)| source).collect())
}

fn repack_source_artifact_bytes(inventory: &[GitPackInventoryEntry]) -> Result<u64> {
    inventory.iter().try_fold(0_u64, |total, pack| {
        let index_size =
            crab_git::max_pack_index_size(pack.object_count).ok_or(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory,
            })?;
        let reverse_index_size =
            crab_git::pack_reverse_index_size(pack.object_count).ok_or(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory,
            })?;
        total
            .checked_add(pack.pack_size)
            .and_then(|value| value.checked_add(index_size))
            .and_then(|value| value.checked_add(reverse_index_size))
            .ok_or(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory,
            })
    })
}

fn generated_pack_cache_key(
    identity: &crate::RepositoryIdentity,
    git_validation_digest: &str,
    authorization_digest: [u8; 32],
    object_ids: &[ObjectId],
    thin_pack: bool,
) -> GeneratedPackCacheKey {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.generated-pack.selection.v1\0");
    hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
    identity.hash_cache_identity(&mut hash);
    hash.update(git_validation_digest.as_bytes());
    hash.update(&authorization_digest);
    hash.update(&[u8::from(thin_pack)]);
    let selection_digest = selected_object_digest(object_ids);
    hash.update(&selection_digest);
    GeneratedPackCacheKey {
        digest: *hash.finalize().as_bytes(),
        selection_digest,
    }
}

fn generated_pack_request_cache_key(
    identity: &crate::RepositoryIdentity,
    git_validation_digest: &str,
    authorization_digest: [u8; 32],
    request_digest: [u8; 32],
) -> GeneratedPackRequestCacheKey {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.generated-pack.preplanned-request.v1\0");
    hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
    identity.hash_cache_identity(&mut hash);
    hash.update(git_validation_digest.as_bytes());
    hash.update(&authorization_digest);
    hash.update(&request_digest);
    GeneratedPackRequestCacheKey {
        digest: *hash.finalize().as_bytes(),
    }
}

fn selected_object_digest(object_ids: &[ObjectId]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.generated-pack.selection.v1\0");
    hash.update(&(object_ids.len() as u64).to_be_bytes());
    // The response bytes are order-independent for cache identity. Sorting
    // only this digest lets concurrent clients with the same dense selection
    // share one immutable artifact even when their catalog traversal order
    // differs.
    let mut sorted = object_ids.to_vec();
    sorted.sort_unstable();
    for oid in sorted {
        hash.update(oid.as_bytes());
    }
    *hash.finalize().as_bytes()
}

async fn produce_cached_pack(
    repository: &RemoteGitRepository,
    object_ids: &[ObjectId],
    cache_key: GeneratedPackCacheKey,
    allow_dense_selected_assembly: bool,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let Some(provider) = repository.generated_pack_lease_provider.as_ref() else {
        return produce_cached_pack_without_lease(
            repository,
            object_ids,
            cache_key,
            allow_dense_selected_assembly,
            cancellation,
        )
        .await;
    };
    let deadline =
        tokio::time::Instant::now() + repository.state.options.operation_limits().max_duration;
    let resource = format!("generated-pack-{}", cache_key.hex());
    let mut recorded_waiter = false;
    let mut cache_wait_attempt = 0_usize;
    let wait_seed = generated_pack_wait_seed(cache_key.hex());
    let mut lease_retry_at = None;
    loop {
        if let Some(pack) = load_cached_pack_retrying_transient(
            repository,
            cache_key.hex(),
            Some(object_ids.len()),
            true,
            cancellation,
        )
        .await?
        {
            return Ok(pack);
        }
        if lease_retry_at.is_some_and(|retry_at| tokio::time::Instant::now() < retry_at) {
            let delay = generated_pack_cache_poll(cache_wait_attempt, wait_seed);
            cache_wait_attempt = cache_wait_attempt.saturating_add(1);
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep_until(deadline) => {
                    return Err(Error::Timeout { operation: "upload-pack" });
                }
                () = tokio::time::sleep(delay) => {}
            }
            continue;
        }
        let acquire = provider.try_acquire(&resource, GENERATED_PACK_LEASE_TTL);
        let lock = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            () = tokio::time::sleep_until(deadline) => {
                return Err(Error::Timeout { operation: "upload-pack" });
            }
            result = acquire => match result {
                Ok(GeneratedPackLeaseAttempt::Acquired(lock)) => lock,
                Ok(GeneratedPackLeaseAttempt::Held { retry_after }) => {
                    if !recorded_waiter {
                        record_generated_pack_cache(repository, crate::CacheOutcome::Coalesced, 1);
                        recorded_waiter = true;
                    }
                    // A held lease proves another producer is alive. Poll only the
                    // immutable descriptor until that lease can actually expire;
                    // probing coordination on every poll creates a storage herd.
                    lease_retry_at = Some(
                        tokio::time::Instant::now()
                            + generated_pack_takeover_delay(retry_after, wait_seed),
                    );
                    continue;
                }
                Err(source) => {
                    tracing::warn!(
                        generated_pack_resource = %resource,
                        error = %source,
                        error_debug = ?source,
                        "generated response-pack lease attempt failed"
                    );
                    if recorded_waiter {
                        lease_retry_at = Some(
                            tokio::time::Instant::now()
                                + generated_pack_retry_delay(wait_seed, cache_wait_attempt),
                        );
                        continue;
                    }
                    return Err(Error::GeneratedPackLease { source });
                }
            }
        };
        return produce_cached_pack_under_lease(
            repository,
            object_ids,
            cache_key,
            allow_dense_selected_assembly,
            lock,
            cancellation,
        )
        .await;
    }
}

fn generated_pack_cache_poll(attempt: usize, seed: u64) -> Duration {
    // Jitter keeps independent helper processes from polling the same descriptor
    // at once while preserving a bounded publication-detection delay.
    let exponent = attempt.min(9) as u32;
    let multiplier = 1_u32.checked_shl(exponent).unwrap_or(u32::MAX);
    let ceiling = GENERATED_PACK_CACHE_POLL_INITIAL
        .saturating_mul(multiplier)
        .min(GENERATED_PACK_CACHE_POLL_MAX);
    let floor = ceiling / 2;
    let jitter_span = ceiling.saturating_sub(floor).as_millis() as u64;
    floor
        + Duration::from_millis(
            generated_pack_wait_mix(seed, attempt) % jitter_span.saturating_add(1),
        )
}

fn generated_pack_takeover_delay(retry_after: Duration, seed: u64) -> Duration {
    let retry_after = retry_after.min(GENERATED_PACK_LEASE_PROBE_MAX);
    let jitter_max = (retry_after / 4).min(GENERATED_PACK_TAKEOVER_JITTER_MAX);
    retry_after
        + Duration::from_millis(
            generated_pack_wait_mix(seed, usize::MAX) % (jitter_max.as_millis() as u64 + 1),
        )
}

fn generated_pack_retry_delay(seed: u64, attempt: usize) -> Duration {
    GENERATED_PACK_CACHE_POLL_MAX
        + Duration::from_millis(
            generated_pack_wait_mix(seed, attempt)
                % (GENERATED_PACK_CACHE_POLL_MAX.as_millis() as u64 + 1),
        )
}

fn generated_pack_wait_seed(request_hash: String) -> u64 {
    request_hash.bytes().fold(
        0xcbf2_9ce4_8422_2325_u64 ^ u64::from(std::process::id()),
        |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3),
    )
}

fn generated_pack_wait_mix(seed: u64, attempt: usize) -> u64 {
    let mut value = seed ^ (attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

async fn produce_cached_pack_under_lease(
    repository: &RemoteGitRepository,
    object_ids: &[ObjectId],
    cache_key: GeneratedPackCacheKey,
    allow_dense_selected_assembly: bool,
    lock: Box<dyn GeneratedPackLease>,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let producer = |producer_cancellation: CancellationToken| async move {
        let cancellation = &producer_cancellation;
        if let Some(pack) = load_cached_pack_retrying_transient(
            repository,
            cache_key.hex(),
            Some(object_ids.len()),
            false,
            cancellation,
        )
        .await?
        {
            return Ok(pack);
        }
        let generated = repository
            .generate_pack_with_bases_mode(
                object_ids,
                &[],
                allow_dense_selected_assembly,
                false,
                cancellation,
            )
            .await?;
        publish_cached_pack(
            repository,
            cache_key.hex(),
            object_ids.len(),
            &generated,
            cancellation,
        )
        .await?;
        Ok(generated)
    };
    run_with_generated_pack_lease(lock, cancellation, producer, std::convert::identity).await
}

async fn produce_cached_pack_without_lease(
    repository: &RemoteGitRepository,
    object_ids: &[ObjectId],
    cache_key: GeneratedPackCacheKey,
    allow_dense_selected_assembly: bool,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    if let Some(pack) = load_cached_pack_retrying_transient(
        repository,
        cache_key.hex(),
        Some(object_ids.len()),
        false,
        cancellation,
    )
    .await?
    {
        return Ok(pack);
    }
    let generated = repository
        .generate_pack_with_bases_mode(
            object_ids,
            &[],
            allow_dense_selected_assembly,
            false,
            cancellation,
        )
        .await?;
    publish_cached_pack(
        repository,
        cache_key.hex(),
        object_ids.len(),
        &generated,
        cancellation,
    )
    .await?;
    Ok(generated)
}

async fn produce_request_cached_pack<E, F, Fut>(
    repository: &RemoteGitRepository,
    cache_key: GeneratedPackRequestCacheKey,
    producer: F,
    cancellation: &CancellationToken,
) -> std::result::Result<GeneratedPack, GeneratedPackRequestCacheError<E>>
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = std::result::Result<GeneratedPack, E>>,
{
    if let Some(pack) =
        load_cached_pack_retrying_transient(repository, cache_key.hex(), None, true, cancellation)
            .await
            .map_err(GeneratedPackRequestCacheError::Cache)?
    {
        record_generated_pack_cache(repository, crate::CacheOutcome::Hit, 1);
        return Ok(pack);
    }
    record_generated_pack_cache(repository, crate::CacheOutcome::Miss, 1);

    let Some(provider) = repository.generated_pack_lease_provider.as_ref() else {
        let generated = producer(cancellation.child_token())
            .await
            .map_err(GeneratedPackRequestCacheError::Producer)?;
        let object_count = usize::try_from(generated.object_count()).unwrap_or(usize::MAX);
        publish_cached_pack(
            repository,
            cache_key.hex(),
            object_count,
            &generated,
            cancellation,
        )
        .await
        .map_err(GeneratedPackRequestCacheError::Cache)?;
        return Ok(generated);
    };

    let deadline =
        tokio::time::Instant::now() + repository.state.options.operation_limits().max_duration;
    let resource = format!("generated-pack-{}", cache_key.hex());
    let mut recorded_waiter = false;
    let mut cache_wait_attempt = 0_usize;
    let wait_seed = generated_pack_wait_seed(cache_key.hex());
    let mut lease_retry_at = None;
    let mut producer = Some(producer);
    loop {
        if let Some(pack) = load_cached_pack_retrying_transient(
            repository,
            cache_key.hex(),
            None,
            true,
            cancellation,
        )
        .await
        .map_err(GeneratedPackRequestCacheError::Cache)?
        {
            record_generated_pack_cache(repository, crate::CacheOutcome::Hit, 1);
            return Ok(pack);
        }
        if lease_retry_at.is_some_and(|retry_at| tokio::time::Instant::now() < retry_at) {
            let delay = generated_pack_cache_poll(cache_wait_attempt, wait_seed);
            cache_wait_attempt = cache_wait_attempt.saturating_add(1);
            tokio::select! {
                biased;
                () = cancellation.cancelled() => {
                    return Err(GeneratedPackRequestCacheError::Cache(Error::Cancelled));
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(GeneratedPackRequestCacheError::Cache(Error::Timeout {
                        operation: "upload-pack",
                    }));
                }
                () = tokio::time::sleep(delay) => {}
            }
            continue;
        }
        let acquire = provider.try_acquire(&resource, GENERATED_PACK_LEASE_TTL);
        let lock = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(GeneratedPackRequestCacheError::Cache(Error::Cancelled));
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err(GeneratedPackRequestCacheError::Cache(Error::Timeout {
                    operation: "upload-pack",
                }));
            }
            result = acquire => match result {
                Ok(GeneratedPackLeaseAttempt::Acquired(lock)) => lock,
                Ok(GeneratedPackLeaseAttempt::Held { retry_after }) => {
                    if !recorded_waiter {
                        record_generated_pack_cache(repository, crate::CacheOutcome::Coalesced, 1);
                        recorded_waiter = true;
                    }
                    // Request-bound coalescing obeys the same lease lifecycle as
                    // selection-bound caching; only immutable publication is polled.
                    lease_retry_at = Some(
                        tokio::time::Instant::now()
                            + generated_pack_takeover_delay(retry_after, wait_seed),
                    );
                    continue;
                }
                Err(source) => {
                    if recorded_waiter {
                        tracing::warn!(
                            generated_pack_resource = %resource,
                            error = %source,
                            "generated response-pack takeover probe failed; continuing publication wait"
                        );
                        lease_retry_at = Some(
                            tokio::time::Instant::now()
                                + generated_pack_retry_delay(wait_seed, cache_wait_attempt),
                        );
                        continue;
                    }
                    return Err(GeneratedPackRequestCacheError::Cache(
                        Error::GeneratedPackLease { source },
                    ));
                }
            }
        };
        let producer = producer.take().ok_or_else(|| {
            GeneratedPackRequestCacheError::Cache(Error::InternalInvariant {
                invariant: "request pack producer was consumed before lease acquisition",
            })
        })?;
        return produce_request_cached_pack_under_lease(
            repository,
            cache_key,
            producer,
            lock,
            cancellation,
        )
        .await;
    }
}

async fn produce_request_cached_pack_under_lease<E, F, Fut>(
    repository: &RemoteGitRepository,
    cache_key: GeneratedPackRequestCacheKey,
    producer: F,
    lock: Box<dyn GeneratedPackLease>,
    cancellation: &CancellationToken,
) -> std::result::Result<GeneratedPack, GeneratedPackRequestCacheError<E>>
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = std::result::Result<GeneratedPack, E>>,
{
    let work = |producer_cancellation: CancellationToken| async move {
        let cancellation = &producer_cancellation;
        if let Some(pack) = load_cached_pack_retrying_transient(
            repository,
            cache_key.hex(),
            None,
            false,
            cancellation,
        )
        .await
        .map_err(GeneratedPackRequestCacheError::Cache)?
        {
            return Ok(pack);
        }
        let generated = producer(cancellation.clone())
            .await
            .map_err(GeneratedPackRequestCacheError::Producer)?;
        let object_count = usize::try_from(generated.object_count()).unwrap_or(usize::MAX);
        publish_cached_pack(
            repository,
            cache_key.hex(),
            object_count,
            &generated,
            cancellation,
        )
        .await
        .map_err(GeneratedPackRequestCacheError::Cache)?;
        Ok(generated)
    };
    run_with_generated_pack_lease(
        lock,
        cancellation,
        work,
        GeneratedPackRequestCacheError::Cache,
    )
    .await
}

async fn run_with_generated_pack_lease<T, E, F, Fut, Map>(
    mut lease: Box<dyn GeneratedPackLease>,
    cancellation: &CancellationToken,
    work: F,
    map_error: Map,
) -> std::result::Result<T, E>
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
    Map: Fn(Error) -> E,
{
    // Lease loss cancels only this producer. Await its cleanup before releasing
    // ownership; dropping it here can race file writes and strand child work.
    let cancellation = cancellation.child_token();
    let work = work(cancellation.clone());
    tokio::pin!(work);
    let mut renewal = tokio::time::interval(GENERATED_PACK_LEASE_RENEWAL);
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    renewal.tick().await;
    let mut renewal_error = None;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut work => break match renewal_error {
                Some(source) => Err(map_error(Error::GeneratedPackLease { source })),
                None => result,
            },
            _ = renewal.tick(), if renewal_error.is_none() => {
                if let Err(source) = lease.renew().await {
                    cancellation.cancel();
                    renewal_error = Some(source);
                }
            }
        }
    };
    let release = lease.release().await;
    match (result, release) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(source)) => Err(map_error(Error::GeneratedPackLease { source })),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(source)) => {
            tracing::warn!(
                telemetry_event = "generated_pack_lease_release",
                error = %source,
                "generated response-pack lease release failed after operation error"
            );
            Err(error)
        }
    }
}

fn record_generated_pack_cache(
    repository: &RemoteGitRepository,
    cache: crate::CacheOutcome,
    value: u64,
) {
    repository
        .state
        .runtime
        .metrics()
        .record(crate::MetricObservation {
            kind: crate::MetricKind::Cache,
            value,
            duration: None,
            outcome: None,
            cache: Some(cache),
        });
    tracing::info!(
        target: "crab_remote_git::telemetry",
        telemetry_event = "generated_pack_cache",
        cache_event = ?cache,
        value,
        "generated response-pack cache event"
    );
}

async fn load_cached_pack_retrying_transient(
    repository: &RemoteGitRepository,
    request_hash: String,
    expected_objects: Option<usize>,
    acquire_read_admission: bool,
    cancellation: &CancellationToken,
) -> Result<Option<GeneratedPack>> {
    let deadline =
        tokio::time::Instant::now() + repository.state.options.operation_limits().max_duration;
    let wait_seed = generated_pack_wait_seed(request_hash.clone());
    let mut attempt = 0_usize;
    loop {
        match load_cached_pack(
            repository,
            request_hash.clone(),
            expected_objects,
            acquire_read_admission,
            cancellation,
        )
        .await
        {
            Ok(pack) => return Ok(pack),
            Err(error) if generated_pack_cache_read_retryable(&error) => {
                let delay = generated_pack_cache_poll(attempt, wait_seed);
                tracing::debug!(
                    attempt,
                    delay_ms = delay.as_millis() as u64,
                    error = %error,
                    "generated response-pack cache read will retry"
                );
                attempt = attempt.saturating_add(1);
                tokio::select! {
                    biased;
                    () = cancellation.cancelled() => return Err(Error::Cancelled),
                    () = tokio::time::sleep_until(deadline) => {
                        return Err(Error::Timeout { operation: "upload-pack" });
                    }
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn generated_pack_cache_read_retryable(error: &Error) -> bool {
    matches!(
        error,
        Error::Storage(source)
            if matches!(
                crab_storage::retry_class(source),
                crab_storage::RetryClass::Transient
                    | crab_storage::RetryClass::Throttled { .. }
                    | crab_storage::RetryClass::InspectErrno
            )
    )
}

async fn load_cached_pack(
    repository: &RemoteGitRepository,
    request_hash: String,
    expected_objects: Option<usize>,
    acquire_read_admission: bool,
    cancellation: &CancellationToken,
) -> Result<Option<GeneratedPack>> {
    let descriptor_path = repository
        .state
        .layout
        .generated_pack_descriptor_path(&request_hash);
    let (bytes, _) = match tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(Error::Cancelled),
        result = repository.state.store.get_with_etag_bounded(
            &descriptor_path,
            GENERATED_PACK_DESCRIPTOR_MAX_BYTES,
        ) => result,
    } {
        Ok(value) => value,
        Err(crab_storage::StorageError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let descriptor = decode_generated_pack_descriptor(&bytes)?;
    if !generated_pack_descriptor_matches_request(
        &descriptor,
        &request_hash,
        expected_objects,
        repository
            .state
            .options
            .operation_limits()
            .max_logical_objects,
    ) {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    let maximum = repository
        .state
        .options
        .operation_limits()
        .max_response_bytes;
    if descriptor.size > maximum {
        return Err(Error::LimitExceeded {
            limit: "pack response bytes",
            actual: descriptor.size,
            maximum,
        });
    }
    let checksum = decode_hex::<20>(&descriptor.checksum).ok_or(Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    })?;
    let content_hash = decode_hex::<32>(&descriptor.content_hash).ok_or(Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    })?;
    let artifact_path = repository
        .state
        .layout
        .generated_pack_artifact_path(&descriptor.content_hash);
    // Waiters release session admission while production is in flight. Reacquire
    // it only after immutable publication so a fanout miss cannot deadlock the
    // producer and a fanout hit cannot herd unbounded downloads into storage.
    let read_admission = if acquire_read_admission {
        match repository.generated_pack_lease_provider.as_ref() {
            Some(provider) => Some(
                provider
                    .acquire_read(
                        cancellation,
                        repository.state.options.operation_limits().max_duration,
                    )
                    .await
                    .map_err(|source| Error::GeneratedPackLease { source })?,
            ),
            None => None,
        }
    } else {
        None
    };
    let load = |read_cancellation: CancellationToken| async move {
        let cancellation = &read_cancellation;
        let file = NamedTempFile::new().map_err(io_error)?;
        download_cached_pack_to_path(
            repository,
            &artifact_path,
            file.path(),
            descriptor.size,
            descriptor.object_count,
            checksum,
            content_hash,
            cancellation,
        )
        .await?;
        Ok(GeneratedPack {
            file: Arc::new(file),
            size: descriptor.size,
            checksum,
            content_hash,
            object_count: descriptor.object_count,
            shallow_boundary: descriptor.shallow.into(),
        })
    };
    let result = match read_admission {
        Some(admission) => {
            run_with_generated_pack_lease(admission, cancellation, load, std::convert::identity)
                .await
        }
        None => load(cancellation.child_token()).await,
    };
    result.map(Some)
}

async fn download_cached_pack_to_path(
    repository: &RemoteGitRepository,
    artifact_path: &object_store::path::Path,
    destination: &Path,
    expected_size: u64,
    expected_objects: u32,
    expected_checksum: [u8; 20],
    expected_content_hash: [u8; 32],
    cancellation: &CancellationToken,
) -> Result<()> {
    // Cache artifacts are immutable and descriptor-bound; verify while writing
    // so a cache hit does not perform a second repository-sized disk traversal.
    if expected_size < 32 {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    let admission = Some(repository.state.runtime.origin_admission());
    let (metadata, range, stream) = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(Error::Cancelled),
        result = repository.state.store.get_parallel_stream(artifact_path, expected_size, admission, cancellation) => result?,
    };
    if metadata.size > expected_size {
        return Err(crab_storage::StorageError::CorruptObject {
            path: artifact_path.to_string(),
            reason: format!(
                "object advertises {} bytes, bounded download allows {expected_size} bytes",
                metadata.size
            ),
        }
        .into());
    }
    if metadata.size != expected_size || range != (0..expected_size) {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    let file = tokio::fs::File::create(destination)
        .await
        .map_err(io_error)?;
    let mut file = tokio::io::BufWriter::with_capacity(crate::reader::PACK_FILE_BUFFER_BYTES, file);
    let expected_hash = blake3::Hash::from_bytes(expected_content_hash)
        .to_hex()
        .to_string();
    let identity = crate::reader::write_verified_pack_stream(
        &mut file,
        stream,
        &expected_hash,
        expected_size,
        Some(expected_objects),
        cancellation,
        None,
    )
    .await?;
    if identity.git_sha1 != expected_checksum {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    Ok(())
}

fn generated_pack_descriptor_matches_request(
    descriptor: &GeneratedPackDescriptor,
    request_hash: &str,
    expected_objects: Option<usize>,
    max_logical_objects: u64,
) -> bool {
    descriptor.version == GENERATED_PACK_CACHE_VERSION
        && descriptor.request_hash == request_hash
        && descriptor.content_hash.len() == 64
        && descriptor.checksum.len() == 40
        && descriptor.size >= 32
        && expected_objects.is_none_or(|expected| {
            descriptor.selection_object_count == u64::try_from(expected).unwrap_or(u64::MAX)
        })
        && u64::from(descriptor.object_count) >= descriptor.selection_object_count
        && u64::from(descriptor.object_count) <= max_logical_objects
        // Only request keys bind the shallow semantics a boundary answers.
        && (expected_objects.is_none() || descriptor.shallow.is_empty())
}

async fn publish_cached_pack(
    repository: &RemoteGitRepository,
    request_hash: String,
    selection_object_count: usize,
    generated: &GeneratedPack,
    cancellation: &CancellationToken,
) -> Result<()> {
    // Every `GeneratedPack` constructor validates the complete file before it
    // escapes generation or cache loading. Rehashing it here would add another
    // repository-sized read on every cold cache miss before the multipart upload.
    let content_hash = generated.content_hash_hex();
    let artifact_path = repository
        .state
        .layout
        .generated_pack_artifact_path(&content_hash);
    repository
        .state
        .store
        .put_multipart_file_retry(
            &artifact_path,
            generated.path(),
            generated.size,
            generated.content_hash,
            GENERATED_PACK_UPLOAD_PART_BYTES,
            cancellation,
            None,
        )
        .await?;
    let mut descriptor = serde_json::json!({
        "version": GENERATED_PACK_CACHE_VERSION,
        "request_hash": request_hash.clone(),
        "content_hash": content_hash,
        "checksum": generated.checksum_hex(),
        "size": generated.size,
        "object_count": generated.object_count,
        "selection_object_count": selection_object_count,
    });
    if !generated.shallow_boundary.is_empty() {
        descriptor["shallow"] = generated
            .shallow_boundary
            .iter()
            .map(ToString::to_string)
            .collect();
    }
    let bytes = serde_json::to_vec(&descriptor).map_err(|_| Error::InternalInvariant {
        invariant: "generated pack descriptor serialization failed",
    })?;
    if bytes.len() as u64 > GENERATED_PACK_DESCRIPTOR_MAX_BYTES {
        return Err(Error::InternalInvariant {
            invariant: "generated pack descriptor exceeds its fixed bound",
        });
    }
    let descriptor_path = repository
        .state
        .layout
        .generated_pack_descriptor_path(&request_hash);
    match repository
        .state
        .store
        .create_strict(&descriptor_path, bytes.into())
        .await
    {
        Ok(()) => Ok(()),
        Err(crab_storage::StorageError::StateConflict { .. }) => {
            match load_cached_pack_retrying_transient(
                repository,
                request_hash,
                Some(selection_object_count),
                false,
                cancellation,
            )
            .await?
            {
                Some(_) => Ok(()),
                None => Err(Error::Corrupt {
                    stage: crate::CorruptionStage::PackEntry,
                }),
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn decode_generated_pack_descriptor(bytes: &[u8]) -> Result<GeneratedPackDescriptor> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).map_err(|_| Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    })?;
    let object = value.as_object().ok_or(Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    })?;
    let number = |name: &str| object.get(name).and_then(serde_json::Value::as_u64);
    let string = |name: &str| object.get(name).and_then(serde_json::Value::as_str);
    let corrupt = || Error::Corrupt {
        stage: crate::CorruptionStage::PackEntry,
    };
    let version = u32::try_from(number("version").ok_or_else(corrupt)?).map_err(|_| corrupt())?;
    if version != GENERATED_PACK_CACHE_VERSION {
        return Err(corrupt());
    }
    let shallow = match object.get("shallow") {
        None => Vec::new(),
        Some(value) => {
            let boundary = value
                .as_array()
                .ok_or_else(corrupt)?
                .iter()
                .map(|oid| {
                    oid.as_str()
                        .and_then(|oid| ObjectId::from_hex(oid.as_bytes()).ok())
                        .ok_or_else(corrupt)
                })
                .collect::<Result<Vec<_>>>()?;
            if boundary.is_empty() {
                return Err(corrupt());
            }
            boundary
        }
    };
    if object.len() != 7 + usize::from(!shallow.is_empty()) {
        return Err(corrupt());
    }
    Ok(GeneratedPackDescriptor {
        version,
        request_hash: string("request_hash").ok_or_else(corrupt)?.to_owned(),
        content_hash: string("content_hash").ok_or_else(corrupt)?.to_owned(),
        checksum: string("checksum").ok_or_else(corrupt)?.to_owned(),
        size: number("size").ok_or_else(corrupt)?,
        object_count: u32::try_from(number("object_count").ok_or_else(corrupt)?)
            .map_err(|_| corrupt())?,
        selection_object_count: number("selection_object_count").ok_or_else(corrupt)?,
        shallow,
    })
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N.saturating_mul(2) {
        return None;
    }
    let mut output = [0u8; N];
    for (index, byte) in output.iter_mut().enumerate() {
        let start = index.saturating_mul(2);
        *byte = u8::from_str_radix(value.get(start..start + 2)?, 16).ok()?;
    }
    Some(output)
}

async fn try_reuse_exact_pack(
    repository: &RemoteGitRepository,
    operation: &crate::OperationContext,
    object_ids: &[ObjectId],
    allowed_external_bases: &[ObjectId],
    cancellation: &CancellationToken,
) -> Result<Option<GeneratedPack>> {
    let inventories = repository.exact_pack_reuse_inventory();
    let exact_pack_count = inventories.len();
    for inventory in inventories {
        if inventory.object_count != object_ids.len() as u64 {
            continue;
        }
        let Some(expected_checksum) = operation
            .single_pack_checksum_for_exact_objects(
                inventory.pack_id,
                object_ids,
                allowed_external_bases,
            )
            .await?
        else {
            continue;
        };
        if inventory.pack_size > operation.max_response_bytes() {
            return Err(Error::LimitExceeded {
                limit: "pack response bytes",
                actual: inventory.pack_size,
                maximum: operation.max_response_bytes(),
            });
        }

        let started = Instant::now();
        let file = NamedTempFile::new().map_err(io_error)?;
        let path = file.path().to_owned();
        let verified_identity = operation
            .download_pack_to_path(inventory.pack_id, inventory.pack_size, file.path(), None)
            .await?;
        if verified_identity.git_sha1 != expected_checksum {
            return Err(Error::Corrupt {
                stage: crate::CorruptionStage::PackEntry,
            });
        }
        let token = cancellation.clone();
        tokio::task::spawn_blocking(move || {
            inspect_reused_pack(&path, inventory.pack_size, inventory.object_count, &token)
        })
        .await
        .map_err(|source| Error::DecodeTask { source })??;
        operation
            .charge(BudgetDimension::ResponseBytes, inventory.pack_size)
            .await?;
        let object_count =
            u32::try_from(inventory.object_count).map_err(|_| Error::LimitExceeded {
                limit: "pack object count",
                actual: inventory.object_count,
                maximum: u32::MAX as u64,
            })?;
        tracing::info!(
            target: "crab_remote_git::telemetry",
            telemetry_event = "pack_generation",
            strategy = if exact_pack_count == 1 {
                "canonical_pack"
            } else {
                "exact_pack_member"
            },
            object_count,
            copied_entries = object_count,
            converted_deltas = 0u64,
            materialized_entries = 0u64,
            source_bytes = inventory.pack_size,
            response_bytes = inventory.pack_size,
            pack_generation_ms = started.elapsed().as_millis() as u64,
            "remote Git response pack reused"
        );
        return Ok(Some(GeneratedPack {
            file: Arc::new(file),
            size: inventory.pack_size,
            checksum: verified_identity.git_sha1,
            content_hash: verified_identity.content_hash,
            object_count,
            shallow_boundary: Arc::default(),
        }));
    }
    Ok(None)
}

fn inspect_reused_pack(
    path: &std::path::Path,
    expected_size: u64,
    expected_objects: u64,
    cancellation: &CancellationToken,
) -> Result<()> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if expected_size < 32 {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    let mut file = std::fs::File::open(path).map_err(io_error)?;
    if file.metadata().map_err(io_error)?.len() != expected_size {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::Inventory,
        });
    }
    let mut header = [0u8; 12];
    file.read_exact(&mut header).map_err(io_error)?;
    let version = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let object_count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    if &header[..4] != b"PACK"
        || !matches!(version, 2 | 3)
        || u64::from(object_count) != expected_objects
    {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        });
    }
    Ok(())
}

async fn generate_pack_with_operation(
    operation: &crate::OperationContext,
    object_ids: &[ObjectId],
    thin_bases: &[ObjectId],
    selected_objects: Option<&HashSet<ObjectId>>,
    allow_external_bases: bool,
    strategy: &'static str,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let started = Instant::now();
    let object_count = u32::try_from(object_ids.len()).map_err(|_| Error::LimitExceeded {
        limit: "pack object count",
        actual: object_ids.len() as u64,
        maximum: u32::MAX as u64,
    })?;
    let mut writer = PackWriter::new(object_count, operation.max_response_bytes())?;
    let thin_bases = thin_bases.iter().copied().collect::<HashSet<_>>();
    let mut emitted = HashSet::with_capacity(object_ids.len());
    let mut stats = PackAssemblyStats::default();
    // Resolve proven selections once, then batch in pack order. OID-order
    // batches repeatedly coalesce overlapping source ranges; REF_DELTA links
    // allow physical ordering even when a base belongs to a later batch.
    let locator_plan = if selected_objects.is_some() {
        let locators = operation.lookup_packed_entry_locators(object_ids).await?;
        if locators.len() != object_ids.len() {
            return Err(Error::InternalInvariant {
                invariant: "dense pack locator plan does not match object selection",
            });
        }
        let mut entries = object_ids.iter().copied().zip(locators).collect::<Vec<_>>();
        let ordering_cancellation = cancellation.clone();
        Some(
            tokio::task::spawn_blocking(move || {
                if ordering_cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                entries.sort_unstable_by_key(|(_, locator)| {
                    (locator.pack_id, locator.location.pack_offset)
                });
                if ordering_cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                Ok(entries)
            })
            .await
            .map_err(|source| Error::DecodeTask { source })??,
        )
    } else {
        None
    };
    let mut selected_packs = locator_plan
        .as_ref()
        .map(|plan| {
            plan.iter()
                .map(|(oid, locator)| (*oid, locator.pack_id))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let part_bytes = (operation.runtime().resident.maximum() / GENERATION_PART_SHARE) as u64;
    for (batch_index, batch) in object_ids.chunks(OBJECT_BATCH_SIZE).enumerate() {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let conservative;
        let planned = match locator_plan.as_ref() {
            Some(plan) => {
                let start = batch_index.saturating_mul(OBJECT_BATCH_SIZE);
                let end = start.saturating_add(batch.len());
                plan.get(start..end).ok_or(Error::InternalInvariant {
                    invariant: "dense pack locator plan does not match object batches",
                })?
            }
            None => {
                let locators = operation.lookup_packed_entry_locators(batch).await?;
                if locators.len() != batch.len() {
                    return Err(Error::InternalInvariant {
                        invariant: "pack locator batch does not match object selection",
                    });
                }
                let mut entries = batch.iter().copied().zip(locators).collect::<Vec<_>>();
                // Pack order places same-pack bases in this or an earlier part,
                // where the conservative writer has already emitted them.
                entries.sort_unstable_by_key(|(_, locator)| {
                    (locator.pack_id, locator.location.pack_offset)
                });
                conservative = entries;
                &conservative
            }
        };
        for part in generation_parts(planned, part_bytes) {
            let (oids, locators): (Vec<_>, Vec<_>) = part.iter().copied().unzip();
            let entries = operation
                .read_packed_entries_with_locators(&oids, &locators)
                .await?;
            if locator_plan.is_none() {
                // Earlier conservative parts already emitted their bases;
                // only the current part can introduce a new dependency cycle.
                selected_packs.clear();
            }
            for entry in &entries {
                selected_packs.insert(entry.oid, entry.pack_id);
            }
            // Combining representations from different packs can turn two valid
            // physical chains into an OID cycle. Materialize the displaced edges
            // before rewriting local deltas into the response's OID namespace.
            let displaced = entries
                .iter()
                .filter(|entry| delta_base_is_displaced(entry, &selected_packs))
                .map(|entry| entry.oid)
                .collect::<HashSet<_>>();
            // Selected dense responses preserve REF_DELTA dependencies by object
            // ID. Conservative responses order entries for their historical
            // OFS_DELTA handling. External thin packs rewrite OFS_DELTA entries
            // to REF_DELTA and have a client-proven base closure, so sorting the
            // full part only adds CPU and memory without changing correctness.
            let entries = if selected_objects.is_none() && !allow_external_bases {
                order_packed_entries(entries, &displaced)?
            } else {
                entries
            };
            let materialize = entries
                .iter()
                .map(|entry| {
                    let materialize = displaced.contains(&entry.oid)
                        || should_materialize_entry(
                            entry,
                            selected_objects,
                            &emitted,
                            &thin_bases,
                            allow_external_bases,
                        );
                    if selected_objects.is_none() {
                        emitted.insert(entry.oid);
                    }
                    materialize
                })
                .collect::<Vec<_>>();
            // A small delta can expand to a large object, so packed part bytes
            // cannot bound materialization. Write each slice before expanding the
            // next; every call sees the whole part for in-part delta bases.
            let mut start = 0;
            for (end, oids) in materialization_slices(&entries, &materialize, part_bytes)? {
                let objects = operation
                    .materialize_packed_entries(entries.clone(), &oids)
                    .await?;
                let materialized = objects
                    .into_iter()
                    .map(|object| (object.oid, object))
                    .collect::<HashMap<_, _>>();
                let slice = entries[start..end].to_vec();
                start = end;
                let part_cancellation = cancellation.clone();
                let (next_writer, part_stats) = tokio::task::spawn_blocking(move || {
                    writer.write_entries(slice, materialized, &part_cancellation)
                })
                .await
                .map_err(|source| Error::DecodeTask { source })??;
                writer = next_writer;
                stats.add(part_stats);
            }
        }
    }

    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let finish_cancellation = cancellation.clone();
    let pack = tokio::task::spawn_blocking(move || writer.finish(&finish_cancellation))
        .await
        .map_err(|source| Error::DecodeTask { source })??;
    let size = pack.size;
    operation
        .charge(BudgetDimension::ResponseBytes, size)
        .await?;
    tracing::info!(
        target: "crab_remote_git::telemetry",
        telemetry_event = "pack_generation",
        strategy,
        object_count,
        copied_entries = stats.copied_entries,
        converted_deltas = stats.converted_deltas,
        materialized_entries = stats.materialized_entries,
        external_bases = allow_external_bases,
        source_bytes = stats.source_bytes,
        response_bytes = size,
        pack_generation_ms = started.elapsed().as_millis() as u64,
        "remote Git response pack generated"
    );
    Ok(pack)
}

/// Split pack-ordered entries into parts of at most `part_bytes` packed bytes.
///
/// An entry larger than `part_bytes` forms its own part; per-entry reader
/// limits, not the part size, decide whether it is admissible.
fn generation_parts(
    entries: &[(ObjectId, GitObjectLocator)],
    part_bytes: u64,
) -> impl Iterator<Item = &[(ObjectId, GitObjectLocator)]> {
    let mut rest = entries;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut bytes = 0_u64;
        let end = rest
            .iter()
            .position(|(_, locator)| {
                bytes = bytes.saturating_add(locator.location.entry_len);
                bytes > part_bytes
            })
            .map_or(rest.len(), |end| end.max(1));
        let (part, tail) = rest.split_at(end);
        rest = tail;
        Some(part)
    })
}

/// Split one ordered part into write slices whose materialized objects and
/// their immediate delta bases fit `slice_bytes`.
///
/// Returns each slice's exclusive end and the objects it materializes. One
/// object larger than `slice_bytes` forms its own slice; per-object reader
/// limits decide whether it is admissible.
fn materialization_slices(
    entries: &[crate::reader::RemoteGitPackedEntry],
    materialize: &[bool],
    slice_bytes: u64,
) -> Result<Vec<(usize, Vec<ObjectId>)>> {
    let mut inflate = gix_features::zlib::Inflate::default();
    let mut slices = Vec::new();
    let mut oids = Vec::new();
    let mut bytes = 0_u64;
    for (index, (entry, materialize)) in entries.iter().zip(materialize).enumerate() {
        if !*materialize {
            continue;
        }
        let cost = crate::reader::materialized_bytes(entry, &mut inflate)?;
        if !oids.is_empty() && bytes.saturating_add(cost) > slice_bytes {
            slices.push((index, std::mem::take(&mut oids)));
            bytes = 0;
        }
        bytes = bytes.saturating_add(cost);
        oids.push(entry.oid);
    }
    slices.push((entries.len(), oids));
    Ok(slices)
}

fn should_materialize_selected_entry(
    entry: &crate::reader::RemoteGitPackedEntry,
    selected: &HashSet<ObjectId>,
    thin_bases: &HashSet<ObjectId>,
) -> bool {
    entry
        .base_oid
        .is_some_and(|base| !selected.contains(&base) && !thin_bases.contains(&base))
}

fn should_materialize_entry(
    entry: &crate::reader::RemoteGitPackedEntry,
    selected_objects: Option<&HashSet<ObjectId>>,
    emitted: &HashSet<ObjectId>,
    thin_bases: &HashSet<ObjectId>,
    allow_external_bases: bool,
) -> bool {
    selected_objects.map_or_else(
        || {
            !allow_external_bases
                && entry
                    .base_oid
                    .is_some_and(|base| !emitted.contains(&base) && !thin_bases.contains(&base))
        },
        |selected| should_materialize_selected_entry(entry, selected, thin_bases),
    )
}

fn delta_base_is_displaced(
    entry: &crate::reader::RemoteGitPackedEntry,
    selected_packs: &HashMap<ObjectId, MerkleHash>,
) -> bool {
    entry
        .base_oid
        .and_then(|base| selected_packs.get(&base))
        .is_some_and(|pack| *pack != entry.pack_id)
}

fn order_packed_entries(
    entries: Vec<crate::reader::RemoteGitPackedEntry>,
    materialized: &HashSet<ObjectId>,
) -> Result<Vec<crate::reader::RemoteGitPackedEntry>> {
    let positions = entries
        .iter()
        .enumerate()
        .map(|(position, entry)| (entry.oid, position))
        .collect::<HashMap<_, _>>();
    if positions.len() != entries.len() {
        return Err(Error::InternalInvariant {
            invariant: "pack assembler received duplicate objects",
        });
    }
    let mut dependencies = vec![0u8; entries.len()];
    let mut dependents = vec![Vec::new(); entries.len()];
    for (position, entry) in entries.iter().enumerate() {
        if materialized.contains(&entry.oid) {
            continue;
        }
        let Some(base) = entry
            .base_oid
            .and_then(|base| positions.get(&base).copied())
        else {
            continue;
        };
        dependencies[position] = 1;
        dependents[base].push(position);
    }
    let mut ready = dependencies
        .iter()
        .enumerate()
        .filter_map(|(position, dependencies)| (*dependencies == 0).then_some(Reverse(position)))
        .collect::<BinaryHeap<_>>();
    let mut order = Vec::with_capacity(entries.len());
    while let Some(Reverse(position)) = ready.pop() {
        order.push(position);
        for dependent in &dependents[position] {
            dependencies[*dependent] = dependencies[*dependent].saturating_sub(1);
            if dependencies[*dependent] == 0 {
                ready.push(Reverse(*dependent));
            }
        }
    }
    if order.len() != entries.len() {
        return Err(Error::Corrupt {
            stage: crate::CorruptionStage::Delta,
        });
    }
    let mut entries = entries.into_iter().map(Some).collect::<Vec<_>>();
    order
        .into_iter()
        .map(|position| {
            entries
                .get_mut(position)
                .and_then(Option::take)
                .ok_or(Error::InternalInvariant {
                    invariant: "pack assembler dependency order is invalid",
                })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Default)]
struct PackAssemblyStats {
    copied_entries: u64,
    converted_deltas: u64,
    materialized_entries: u64,
    source_bytes: u64,
}

impl PackAssemblyStats {
    fn add(&mut self, other: Self) {
        self.copied_entries = self.copied_entries.saturating_add(other.copied_entries);
        self.converted_deltas = self.converted_deltas.saturating_add(other.converted_deltas);
        self.materialized_entries = self
            .materialized_entries
            .saturating_add(other.materialized_entries);
        self.source_bytes = self.source_bytes.saturating_add(other.source_bytes);
    }
}

struct PackWriter {
    file: NamedTempFile,
    hash: Sha1,
    content_hash: blake3::Hasher,
    object_count: u32,
    max_bytes: u64,
}

impl PackWriter {
    fn new(object_count: u32, max_bytes: u64) -> Result<Self> {
        if max_bytes < 20 {
            return Err(Error::LimitExceeded {
                limit: "pack response bytes",
                actual: 20,
                maximum: max_bytes,
            });
        }
        let mut file = NamedTempFile::new().map_err(io_error)?;
        let mut hash = Sha1::new();
        let mut content_hash = blake3::Hasher::new();
        {
            let mut sink = HashingWriter {
                file: file.as_file_mut(),
                hash: &mut hash,
                content_hash: &mut content_hash,
                written: 0,
                max_bytes: Some(max_bytes - 20),
            };
            sink.write_all(b"PACK").map_err(io_error)?;
            sink.write_all(&2u32.to_be_bytes()).map_err(io_error)?;
            sink.write_all(&object_count.to_be_bytes())
                .map_err(io_error)?;
        }
        Ok(Self {
            file,
            hash,
            content_hash,
            object_count,
            max_bytes,
        })
    }

    fn write_entries(
        mut self,
        entries: Vec<crate::reader::RemoteGitPackedEntry>,
        mut materialized: HashMap<ObjectId, RemoteGitObject>,
        cancellation: &CancellationToken,
    ) -> Result<(Self, PackAssemblyStats)> {
        let written = self.file.stream_position().map_err(io_error)?;
        let mut sink = HashingWriter {
            file: self.file.as_file_mut(),
            hash: &mut self.hash,
            content_hash: &mut self.content_hash,
            written,
            max_bytes: Some(self.max_bytes - 20),
        };
        let mut stats = PackAssemblyStats::default();
        for entry in entries {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            stats.source_bytes = stats.source_bytes.saturating_add(entry.bytes.len() as u64);
            let result = if let Some(object) = materialized.remove(&entry.oid) {
                stats.materialized_entries = stats.materialized_entries.saturating_add(1);
                write_object(&mut sink, &object)
            } else {
                match (entry.header, entry.base_oid) {
                    (_, None) | (Header::RefDelta { .. }, Some(_)) => {
                        stats.copied_entries = stats.copied_entries.saturating_add(1);
                        sink.write_all(&entry.bytes)
                    }
                    (Header::OfsDelta { .. }, Some(base_oid)) => {
                        stats.converted_deltas = stats.converted_deltas.saturating_add(1);
                        Header::RefDelta { base_id: base_oid }
                            .write_to(entry.decompressed_size, &mut sink)
                            .and_then(|_| sink.write_all(&entry.bytes[entry.header_size..]))
                            .map(|_| ())
                    }
                    (Header::Commit | Header::Tree | Header::Blob | Header::Tag, Some(_)) => {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "base pack entry unexpectedly names a delta base",
                        ))
                    }
                }
            };
            result.map_err(|error| map_pack_write_error(error, self.max_bytes))?;
        }
        if !materialized.is_empty() {
            return Err(Error::InternalInvariant {
                invariant: "pack assembler did not consume every materialized object",
            });
        }
        Ok((self, stats))
    }

    fn finish(mut self, cancellation: &CancellationToken) -> Result<GeneratedPack> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let checksum: [u8; 20] = self.hash.finalize().into();
        self.content_hash.update(&checksum);
        let content_hash = *self.content_hash.finalize().as_bytes();
        let body_size = self.file.as_file().metadata().map_err(io_error)?.len();
        self.file
            .as_file_mut()
            .write_all(&checksum)
            .and_then(|_| self.file.as_file_mut().flush())
            .map_err(io_error)?;
        let size = self.file.as_file().metadata().map_err(io_error)?.len();
        if size > self.max_bytes || body_size.saturating_add(20) > self.max_bytes {
            return Err(Error::LimitExceeded {
                limit: "pack response bytes",
                actual: size.max(body_size.saturating_add(20)),
                maximum: self.max_bytes,
            });
        }
        self.file
            .as_file_mut()
            .seek(SeekFrom::Start(0))
            .map_err(io_error)?;
        let pack = GeneratedPack {
            file: Arc::new(self.file),
            size,
            checksum,
            content_hash,
            object_count: self.object_count,
            shallow_boundary: Arc::default(),
        };
        // HashingWriter covered every header and entry write. Re-scanning this
        // file would add a second repository-sized read to every assembled
        // response; cache loads and repack outputs retain independent checks.
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(pack)
    }
}

fn write_object(sink: &mut HashingWriter<'_>, object: &RemoteGitObject) -> io::Result<()> {
    let type_code = match object.kind {
        gix_object::Kind::Commit => 1,
        gix_object::Kind::Tree => 2,
        gix_object::Kind::Blob => 3,
        gix_object::Kind::Tag => 4,
    };
    write_pack_header(sink, type_code, object.data.len() as u64)?;
    let mut encoder = ZlibEncoder::new(sink, Compression::default());
    encoder.write_all(&object.data)?;
    let _ = encoder.finish()?;
    Ok(())
}

fn map_pack_write_error(error: io::Error, maximum: u64) -> Error {
    if error.kind() == io::ErrorKind::FileTooLarge {
        Error::LimitExceeded {
            limit: "pack response bytes",
            actual: maximum.saturating_add(1),
            maximum,
        }
    } else {
        io_error(error)
    }
}

fn write_pack_header(writer: &mut impl Write, type_code: u8, size: u64) -> io::Result<()> {
    let mut value = size;
    let mut byte = (value & 0x0f) as u8 | (type_code << 4);
    value >>= 4;
    if value != 0 {
        byte |= 0x80;
    }
    writer.write_all(&[byte])?;
    while value != 0 {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        writer.write_all(&[byte])?;
    }
    Ok(())
}

struct HashingWriter<'a> {
    file: &'a mut std::fs::File,
    hash: &'a mut Sha1,
    content_hash: &'a mut blake3::Hasher,
    written: u64,
    max_bytes: Option<u64>,
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.max_bytes.is_some_and(|maximum| {
            u64::try_from(bytes.len()).unwrap_or(u64::MAX) > maximum.saturating_sub(self.written)
        }) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "generated pack exceeds its response limit",
            ));
        }
        self.file.write_all(bytes)?;
        self.hash.update(bytes);
        self.content_hash.update(bytes);
        self.written = self.written.saturating_add(bytes.len() as u64);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    band: Option<u8>,
    cancellation: &CancellationToken,
) -> Result<()> {
    let payload_len = bytes.len() + band.map_or(0, |_| 1);
    let length = payload_len + 4;
    if length > 0xffff {
        return Err(Error::LimitExceeded {
            limit: "packet-line bytes",
            actual: length as u64,
            maximum: 0xffff,
        });
    }
    write_all_cancellable(writer, format!("{length:04x}").as_bytes(), cancellation).await?;
    if let Some(band) = band {
        write_all_cancellable(writer, &[band], cancellation).await?;
    }
    write_all_cancellable(writer, bytes, cancellation).await?;
    Ok(())
}

async fn write_all_cancellable<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> Result<()> {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(Error::Cancelled),
        result = writer.write_all(bytes) => result.map_err(io_error),
    }
}

fn io_error(error: io::Error) -> Error {
    Error::Metadata(crab_metadata::error::MetadataError::Io { source: error })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use bytes::Bytes;
    use crab_xet::hash::MerkleHash;

    #[tokio::test]
    async fn generated_pack_lease_drains_work_on_cancellation_and_lease_loss() {
        struct Lease {
            finished: Arc<AtomicUsize>,
            released_after_finish: Arc<AtomicUsize>,
            fail_renewal: bool,
        }
        impl GeneratedPackLease for Lease {
            fn renew(
                &mut self,
            ) -> futures_util::future::BoxFuture<'_, std::result::Result<(), GeneratedPackLeaseError>>
            {
                Box::pin(async {
                    if self.fail_renewal {
                        Err(GeneratedPackLeaseError::new(io::Error::other(
                            "test lease lost",
                        )))
                    } else {
                        Ok(())
                    }
                })
            }

            fn release(
                self: Box<Self>,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<(), GeneratedPackLeaseError>,
            > {
                Box::pin(async move {
                    self.released_after_finish
                        .store(self.finished.load(Ordering::SeqCst), Ordering::SeqCst);
                    Ok(())
                })
            }
        }
        for (source_failure, fail_renewal) in [(false, false), (true, false), (false, true)] {
            let finished = Arc::new(AtomicUsize::new(0));
            let released_after_finish = Arc::new(AtomicUsize::new(0));
            let lease = Box::new(Lease {
                finished: Arc::clone(&finished),
                released_after_finish: Arc::clone(&released_after_finish),
                fail_renewal,
            });
            let cancellation = CancellationToken::new();
            let work = |cancellation: CancellationToken| async move {
                if fail_renewal {
                    cancellation.cancelled().await;
                } else {
                    cancellation.cancel();
                }
                tokio::task::yield_now().await;
                finished.store(1, Ordering::SeqCst);
                Err::<(), _>(if source_failure {
                    Error::Corrupt {
                        stage: crate::CorruptionStage::PackEntry,
                    }
                } else {
                    Error::Cancelled
                })
            };
            let result = tokio::time::timeout(
                GENERATED_PACK_LEASE_RENEWAL + Duration::from_secs(5),
                run_with_generated_pack_lease(lease, &cancellation, work, std::convert::identity),
            )
            .await
            .expect("lease cancellation drains its work");
            assert!(!cancellation.is_cancelled());
            assert_eq!(released_after_finish.load(Ordering::SeqCst), 1);
            assert!(matches!(
                (source_failure, fail_renewal, result),
                (true, false, Err(Error::Corrupt { .. }))
                    | (false, false, Err(Error::Cancelled))
                    | (false, true, Err(Error::GeneratedPackLease { .. }))
            ));
        }
    }

    #[test]
    fn generated_pack_key_binds_repository_identity_and_manifest_digest() {
        let identity =
            crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
        let moved_identity = crate::RepositoryIdentity::new("memory", "org/repo", 2)
            .expect("moved repository identity");
        let objects = [ObjectId::from([1; 20])];
        let key = |identity, validation_digest| {
            generated_pack_cache_key(identity, validation_digest, [2; 32], &objects, false)
        };

        let base = key(&identity, "validation-a");
        assert_ne!(base, key(&moved_identity, "validation-a"));
        assert_ne!(base, key(&identity, "validation-b"));
    }

    #[test]
    fn preplanned_pack_key_binds_request_authorization_and_repository_generation() {
        let identity =
            crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
        let moved_identity = crate::RepositoryIdentity::new("memory", "org/repo", 2)
            .expect("moved repository identity");
        let key = |identity, validation, authorization, request| {
            generated_pack_request_cache_key(identity, validation, authorization, request)
        };

        let base = key(&identity, "validation-a", [2; 32], [3; 32]);
        assert_ne!(base, key(&moved_identity, "validation-a", [2; 32], [3; 32]));
        assert_ne!(base, key(&identity, "validation-b", [2; 32], [3; 32]));
        assert_ne!(base, key(&identity, "validation-a", [4; 32], [3; 32]));
        assert_ne!(base, key(&identity, "validation-a", [2; 32], [5; 32]));
    }

    #[test]
    fn generated_pack_cache_key_separates_descriptor_versions() {
        let identity =
            crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
        let objects = [ObjectId::from([1; 20])];
        let current = generated_pack_cache_key(&identity, "validation", [2; 32], &objects, false);

        let selection_digest = selected_object_digest(&objects);
        let mut previous_hash = blake3::Hasher::new();
        previous_hash.update(b"crab.generated-pack.request\0");
        previous_hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
        identity.hash_cache_identity(&mut previous_hash);
        previous_hash.update(b"validation");
        previous_hash.update(&[2; 32]);
        previous_hash.update(&[3; 32]);
        previous_hash.update(&[0]);
        previous_hash.update(&selection_digest);
        let previous = GeneratedPackCacheKey {
            digest: *previous_hash.finalize().as_bytes(),
            selection_digest,
        };

        assert_ne!(current, previous);
    }

    #[test]
    fn generated_pack_wait_delays_are_jittered_and_bounded() {
        for (attempt, ceiling) in [
            100_u64, 200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000, 30_000,
        ]
        .into_iter()
        .enumerate()
        {
            let ceiling = Duration::from_millis(ceiling);
            for seed in [0, 1, 0xfeed_beef] {
                let delay = generated_pack_cache_poll(attempt, seed);
                assert!(delay >= ceiling / 2);
                assert!(delay <= ceiling);
            }
        }

        for seed in [0, 1, 0xfeed_beef] {
            let retry_after = Duration::from_secs(5 * 60);
            let takeover = generated_pack_takeover_delay(retry_after, seed);
            assert!(takeover >= GENERATED_PACK_LEASE_PROBE_MAX);
            assert!(takeover <= GENERATED_PACK_LEASE_PROBE_MAX * 5 / 4);

            let retry = generated_pack_retry_delay(seed, 7);
            assert!(retry >= GENERATED_PACK_CACHE_POLL_MAX);
            assert!(retry <= GENERATED_PACK_CACHE_POLL_MAX * 2);
        }
    }

    #[test]
    fn generated_pack_selection_digest_is_order_independent() {
        let identity =
            crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
        let first = ObjectId::from([1; 20]);
        let second = ObjectId::from([2; 20]);
        let key = |objects: &[ObjectId]| {
            generated_pack_cache_key(&identity, "validation", [2; 32], objects, false)
        };

        assert_eq!(key(&[first, second]), key(&[second, first]));
    }

    #[test]
    fn complete_pack_consolidation_requires_the_full_large_multi_pack_inventory() {
        assert!(RemoteGitRepository::complete_pack_consolidation_candidate(
            2,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS,
        ));
        assert!(!RemoteGitRepository::complete_pack_consolidation_candidate(
            1,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS,
        ));
        assert!(!RemoteGitRepository::complete_pack_consolidation_candidate(
            2,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS - 1,
        ));
        assert!(!RemoteGitRepository::complete_pack_consolidation_candidate(
            2,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64 + 1,
            COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS,
        ));
    }

    #[test]
    fn near_complete_pack_consolidation_allows_small_duplicate_slack() {
        assert!(
            RemoteGitRepository::near_complete_pack_consolidation_candidate(2, 101_000, 100_000,)
        );
        assert!(
            !RemoteGitRepository::near_complete_pack_consolidation_candidate(2, 102_001, 100_000,)
        );
        assert!(
            !RemoteGitRepository::near_complete_pack_consolidation_candidate(2, 99_999, 100_000,)
        );
        assert!(
            !RemoteGitRepository::near_complete_pack_consolidation_candidate(1, 101_000, 100_000,)
        );
    }

    #[test]
    fn selected_pack_groups_require_complete_unique_members() {
        let first_pack = MerkleHash::from([1; 32]);
        let second_pack = MerkleHash::from([2; 32]);
        let first = ObjectId::from([1; 20]);
        let second = ObjectId::from([2; 20]);
        let inventory = HashMap::from([
            (
                first_pack,
                GitPackInventoryEntry {
                    pack_id: first_pack,
                    object_count: 1,
                    pack_size: 100,
                },
            ),
            (
                second_pack,
                GitPackInventoryEntry {
                    pack_id: second_pack,
                    object_count: 1,
                    pack_size: 100,
                },
            ),
        ]);
        let locator = |pack_id| GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: crab_metadata::git_object_locator::GitObjectLocation {
                pack_offset: 12,
                entry_len: 10,
                crc32: 0,
            },
            metadata: Default::default(),
        };

        let complete = RemoteGitRepository::complete_selected_pack_groups(
            &[first, second],
            &[locator(first_pack), locator(second_pack)],
            &inventory,
        )
        .expect("complete selected pack grouping");
        assert_eq!(complete.as_ref().map(|groups| groups.len()), Some(2));
        assert!(
            RemoteGitRepository::complete_selected_pack_groups(
                &[first, second],
                &[locator(first_pack), locator(first_pack)],
                &inventory,
            )
            .expect("partial selected pack grouping")
            .is_none()
        );
        assert!(
            RemoteGitRepository::complete_selected_pack_groups(
                &[first, first],
                &[locator(first_pack), locator(second_pack)],
                &inventory,
            )
            .expect("duplicate selected pack grouping")
            .is_none()
        );
    }

    #[test]
    fn selected_repack_inventory_includes_external_delta_base_pack() {
        let target_pack = MerkleHash::from([3; 32]);
        let base_pack = MerkleHash::from([4; 32]);
        let unknown_pack = MerkleHash::from([5; 32]);
        let target = ObjectId::from([3; 20]);
        let base = ObjectId::from([4; 20]);
        let inventory = HashMap::from([
            (
                target_pack,
                GitPackInventoryEntry {
                    pack_id: target_pack,
                    object_count: 1,
                    pack_size: 100,
                },
            ),
            (
                base_pack,
                GitPackInventoryEntry {
                    pack_id: base_pack,
                    object_count: 1,
                    pack_size: 100,
                },
            ),
        ]);
        let locator = |pack_id, delta_base_oid| GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: crab_metadata::git_object_locator::GitObjectLocation {
                pack_offset: 12,
                entry_len: 10,
                crc32: 0,
            },
            metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                delta_base_oid,
                ..Default::default()
            },
        };
        let mut queued = HashSet::from([target]);
        let mut pending = Vec::new();
        let mut selected_pack_ids = HashSet::new();
        RemoteGitRepository::extend_selected_repack_inventory(
            &inventory,
            vec![locator(target_pack, Some([4; 20]))],
            &mut queued,
            &mut pending,
            &mut selected_pack_ids,
        )
        .expect("target locator is in the inventory");
        assert_eq!(selected_pack_ids, HashSet::from([target_pack]));
        assert_eq!(pending, vec![base]);

        let requested = std::mem::take(&mut pending);
        assert_eq!(requested, vec![base]);
        RemoteGitRepository::extend_selected_repack_inventory(
            &inventory,
            vec![locator(base_pack, None)],
            &mut queued,
            &mut pending,
            &mut selected_pack_ids,
        )
        .expect("delta base locator is in the inventory");
        assert_eq!(selected_pack_ids, HashSet::from([target_pack, base_pack]));
        assert!(pending.is_empty());
        assert!(matches!(
            RemoteGitRepository::extend_selected_repack_inventory(
                &inventory,
                vec![locator(unknown_pack, None)],
                &mut queued,
                &mut pending,
                &mut selected_pack_ids,
            ),
            Err(Error::Corrupt {
                stage: crate::CorruptionStage::Inventory
            })
        ));
    }

    #[test]
    fn complete_inventory_requires_matching_fully_visible_catalog() {
        let catalog = crab_metadata::git_object_locator::GitObjectCatalogIdentity {
            generation: 7,
            pack_index_hash: MerkleHash::from([1; 32]),
            object_count: 100_000,
            catalog_digest: MerkleHash::from([2; 32]),
        };
        assert!(
            RemoteGitRepository::complete_catalog_is_visible(
                Some(catalog),
                "validation",
                catalog,
                "validation",
                catalog.object_count,
                catalog.object_count,
            )
            .expect("matching complete catalog")
        );
        assert!(
            !RemoteGitRepository::complete_catalog_is_visible(
                Some(catalog),
                "validation",
                catalog,
                "validation",
                catalog.object_count - 1,
                catalog.object_count,
            )
            .expect("partial visibility")
        );

        let mismatched = crab_metadata::git_object_locator::GitObjectCatalogIdentity {
            generation: catalog.generation + 1,
            ..catalog
        };
        assert!(matches!(
            RemoteGitRepository::complete_catalog_is_visible(
                Some(catalog),
                "validation",
                mismatched,
                "validation",
                mismatched.object_count,
                mismatched.object_count,
            ),
            Err(Error::RepositoryState {
                reason: crate::RepositoryStateError::VisibilityProofMismatch,
            })
        ));
        assert!(matches!(
            RemoteGitRepository::complete_catalog_is_visible(
                Some(catalog),
                "validation",
                catalog,
                "other-validation",
                catalog.object_count,
                catalog.object_count,
            ),
            Err(Error::RepositoryState {
                reason: crate::RepositoryStateError::VisibilityProofMismatch,
            })
        ));
        assert!(matches!(
            RemoteGitRepository::complete_catalog_is_visible(
                Some(catalog),
                "validation",
                catalog,
                "validation",
                catalog.object_count,
                catalog.object_count - 1,
            ),
            Err(Error::LimitExceeded {
                limit: "upload-pack planned objects",
                actual,
                maximum,
            }) if actual == catalog.object_count && maximum == catalog.object_count - 1
        ));
    }

    #[test]
    fn concurrent_inventory_errors_retain_the_failure_that_cancelled_its_sibling() {
        let pack_error = Error::InternalInvariant {
            invariant: "pack failure",
        };
        let catalog_error = Error::InternalInvariant {
            invariant: "catalog failure",
        };

        assert!(matches!(
            merge_inventory_parts::<(), ()>(Err(Error::Cancelled), Err(catalog_error)),
            Err(Error::InternalInvariant {
                invariant: "catalog failure",
            })
        ));
        assert!(matches!(
            merge_inventory_parts::<(), ()>(Err(pack_error), Err(Error::Cancelled)),
            Err(Error::InternalInvariant {
                invariant: "pack failure",
            })
        ));
        for wrapped in [
            Error::Storage(crab_storage::StorageError::Cancelled),
            Error::Metadata(crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::Cancelled,
            }),
        ] {
            assert!(matches!(
                merge_inventory_parts::<(), ()>(
                    Err(wrapped),
                    Err(Error::Corrupt {
                        stage: crate::CorruptionStage::PackIndex
                    }),
                ),
                Err(Error::Corrupt {
                    stage: crate::CorruptionStage::PackIndex
                })
            ));
        }
    }

    #[test]
    fn selected_pack_repack_admits_large_branches_below_half_the_inventory() {
        assert!(RemoteGitRepository::selected_pack_repack_candidate(
            854_496, 408_915, 100_000,
        ));
        assert!(RemoteGitRepository::selected_pack_repack_candidate(
            200_000, 100_000, 100_000,
        ));
        assert!(!RemoteGitRepository::selected_pack_repack_candidate(
            200_000, 99_999, 100_000,
        ));
        assert!(!RemoteGitRepository::selected_pack_repack_candidate(
            200_000, 200_000, 100_000,
        ));
        assert!(!RemoteGitRepository::selected_pack_repack_candidate(
            200_000, 100_000, 100_001,
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dense_selected_pack_reads_each_source_window_once_across_batches() {
        use crate::reader::{
            ReaderLimits, RemoteGitPackSource, RemoteGitReader, SnapshotLookupSources,
        };
        use crab_metadata::git_object_locator::GitObjectLocation;

        let base_oid = blob_oid(b"hello world");
        let target_oid = blob_oid(b"hello world!");
        let mut entries = vec![valid_packed_entry(
            target_oid,
            Header::RefDelta { base_id: base_oid },
            &[0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'],
            Some(base_oid),
        )];
        // OID sorting scatters each batch across the same physical pack. The
        // forward delta also requires its selected base in a later batch.
        for number in 0..2 * OBJECT_BATCH_SIZE + 1 {
            let data = format!("selected blob {number}");
            entries.push(valid_packed_entry(
                blob_oid(data.as_bytes()),
                Header::Blob,
                data.as_bytes(),
                None,
            ));
        }
        let excluded = entries.last().unwrap().oid;
        entries.push(valid_packed_entry(
            base_oid,
            Header::Blob,
            b"hello world",
            None,
        ));
        let mut source = b"PACK\0\0\0\x02".to_vec();
        source.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        let mut locations = Vec::new();
        for entry in entries {
            locations.push((
                entry.oid,
                GitObjectLocation {
                    pack_offset: source.len() as u64,
                    entry_len: entry.bytes.len() as u64,
                    crc32: gix_features::hash::crc32(&entry.bytes),
                },
            ));
            source.extend_from_slice(&entry.bytes);
        }
        source.extend_from_slice(&Sha1::digest(&source));
        let pack_size = source.len() as u64;
        let pack_id = MerkleHash::from_hex(blake3::hash(&source).to_hex().as_str()).unwrap();
        let inventory = GitPackInventoryEntry {
            pack_id,
            pack_size,
            object_count: locations.len() as u64,
        };
        let locators = locations
            .into_iter()
            .enumerate()
            .map(|(ordinal, (oid, location))| {
                (
                    oid.as_bytes().try_into().unwrap(),
                    GitObjectLocator {
                        ordinal: ordinal as u32,
                        pack_id,
                        location,
                        metadata: Default::default(),
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let mut selected = locators
            .keys()
            .copied()
            .map(ObjectId::from)
            .filter(|oid| *oid != excluded)
            .collect::<Vec<_>>();
        selected.sort_unstable();
        let workspace = tempfile::tempdir().unwrap();
        let index_pack = |pack_path: &Path, index_path: &Path| {
            let output = std::process::Command::new("git")
                .args(["index-pack", "--strict", "-o"])
                .arg(index_path)
                .arg(pack_path)
                .current_dir(workspace.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let source_path = workspace.path().join("source.pack");
        let source_index = workspace.path().join("source.idx");
        let source_reverse = workspace.path().join("source.rev");
        std::fs::write(&source_path, &source).unwrap();
        index_pack(&source_path, &source_index);
        crab_git::pack_locator::write_pack_reverse_index(&source_index, &source_reverse).unwrap();

        for embedded in [false, true] {
            let runtime = Arc::new(crate::RemoteGitRuntime::default());
            let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
            let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
            let identity = crate::RepositoryIdentity::new("memory", "repository", 1).unwrap();
            let mut lookup =
                SnapshotLookupSources::default().with_inline_locators(locators.clone());
            if embedded {
                let path = object_store::path::Path::from("repository/embedded");
                let mut bytes = vec![0; 17];
                bytes.extend_from_slice(&source);
                store.put(&path, Bytes::from(bytes)).await.unwrap();
                lookup = lookup.with_pack_sources(HashMap::from([(
                    pack_id,
                    RemoteGitPackSource::embedded(
                        path,
                        17,
                        pack_size,
                        Bytes::from(std::fs::read(&source_index).unwrap()),
                        Bytes::from(std::fs::read(&source_reverse).unwrap()),
                        None,
                    )
                    .unwrap(),
                )]));
            } else {
                store
                    .put(&layout.pack_path(&pack_id), Bytes::copy_from_slice(&source))
                    .await
                    .unwrap();
            }
            let reader = RemoteGitReader::from_pinned_with_preferred_pack_indexes(
                store.clone(),
                "repository",
                [inventory],
                lookup,
                ReaderLimits::default(),
                runtime.clone(),
                identity.clone(),
                1,
            )
            .unwrap();
            let limits = crate::OperationLimits {
                max_logical_objects: selected.len() as u64,
                max_fetched_bytes: pack_size,
                ..crate::OperationLimits::default()
            };
            let repository = RemoteGitRepository {
                generated_pack_lease_provider: None,
                state: Arc::new(crate::state::RepositoryState {
                    pointer_catalog: None,
                    pointer_intent_unavailable: false,
                    store,
                    layout,
                    runtime: runtime.clone(),
                    identity,
                    options: crate::RepositoryOptions::new(crate::ObjectLimits::default(), limits)
                        .unwrap(),
                    generation: 1,
                    pack_index_hash: Arc::from("index"),
                    git_validation_digest: Arc::from("validation"),
                    manifest_etag: "etag".to_owned(),
                    shard_index_hash: Arc::from("shards"),
                    catalog_identity: None,
                    lookup_catalog_identity: None,
                    inventory: HashMap::from([(pack_id, inventory)]),
                    refs: crate::RepositoryRefs::default(),
                    reader: Some(Arc::new(reader)),
                    commit_graph: None,
                    path_state_hash: None,
                    path_state: tokio::sync::OnceCell::new(),
                    shallow_closure: None,
                }),
            };
            let cancellation = CancellationToken::new();
            let operation = repository
                .operation(OperationKind::UploadPack, &cancellation)
                .await
                .unwrap();
            let result = RemoteGitRepository::try_assemble_selected_pack(
                &repository,
                &operation,
                &selected,
                &cancellation,
            )
            .await;
            let usage = operation.budget_usage().await;
            let result = operation.finish(result).await;
            runtime.shutdown().await;
            let generated = result.unwrap().unwrap();
            assert_eq!(usage.amount(BudgetDimension::FetchedBytes), pack_size - 32);
            let output_path = workspace.path().join("selected.pack");
            let output_index = workspace.path().join("selected.idx");
            std::fs::copy(generated.path(), &output_path).unwrap();
            index_pack(&output_path, &output_index);
            let index = gix_pack::index::File::at(&output_index, gix_hash::Kind::Sha1).unwrap();
            assert_eq!(
                index.iter().map(|entry| entry.oid).collect::<Vec<_>>(),
                selected
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn source_download_failure_finishes_pack_generation_with_its_error() {
        #[derive(Default)]
        struct Metrics {
            errors: AtomicUsize,
            cancelled: AtomicUsize,
        }
        impl crate::RemoteGitMetrics for Metrics {
            fn record(&self, observation: crate::MetricObservation) {
                if observation.kind != crate::MetricKind::Operation {
                    return;
                }
                match observation.outcome {
                    Some(crate::MetricOutcome::Error) => {
                        self.errors.fetch_add(1, Ordering::SeqCst);
                    }
                    Some(crate::MetricOutcome::Cancelled) => {
                        self.cancelled.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
        }
        let metrics = Arc::new(Metrics::default());
        let runtime = Arc::new(
            crate::RemoteGitRuntime::new(crate::RuntimeOptions::default(), metrics.clone())
                .unwrap(),
        );
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let identity = crate::RepositoryIdentity::new("memory", "repository", 1).unwrap();
        let inventory = (1..=2)
            .map(|index| {
                let pack_id = MerkleHash::from_hex(&format!("{index:064x}")).unwrap();
                (
                    pack_id,
                    GitPackInventoryEntry {
                        pack_id,
                        object_count: COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64 / 2,
                        pack_size: 100,
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let reader = crate::reader::RemoteGitReader::from_pinned(
            store.clone(),
            "repository",
            inventory.values().copied(),
            crate::reader::ReaderLimits::default(),
            runtime.clone(),
            identity.clone(),
            1,
        )
        .unwrap();
        let repository = RemoteGitRepository {
            generated_pack_lease_provider: None,
            state: Arc::new(crate::state::RepositoryState {
                pointer_catalog: None,
                pointer_intent_unavailable: false,
                layout: crab_storage::StoreLayout::new(store.clone(), "repository".to_owned()),
                store,
                runtime: runtime.clone(),
                identity,
                options: crate::RepositoryOptions::new(
                    crate::ObjectLimits::default(),
                    crate::OperationLimits {
                        max_logical_objects: COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS as u64,
                        ..crate::OperationLimits::default()
                    },
                )
                .unwrap(),
                generation: 1,
                pack_index_hash: Arc::from("index"),
                git_validation_digest: Arc::from("validation"),
                manifest_etag: "etag".to_owned(),
                shard_index_hash: Arc::from("shards"),
                catalog_identity: None,
                lookup_catalog_identity: None,
                inventory,
                refs: crate::RepositoryRefs::default(),
                reader: Some(Arc::new(reader)),
                commit_graph: None,
                path_state_hash: None,
                path_state: tokio::sync::OnceCell::new(),
                shallow_closure: None,
            }),
        };
        let selected = (0..COMPLETE_PACK_CONSOLIDATION_MIN_OBJECTS)
            .map(|index| {
                let mut oid = [0; 20];
                oid[..8].copy_from_slice(&(index as u64).to_be_bytes());
                ObjectId::from(oid)
            })
            .collect::<Vec<_>>();
        let cancellation = CancellationToken::new();
        let result = repository.generate_pack(&selected, &cancellation).await;
        runtime.shutdown().await;
        assert!(
            matches!(
                result,
                Err(Error::Storage(crab_storage::StorageError::NotFound { .. }))
            ),
            "{result:?}"
        );
        assert_eq!(metrics.errors.load(Ordering::SeqCst), 1);
        assert_eq!(metrics.cancelled.load(Ordering::SeqCst), 0);
        assert!(!cancellation.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_source_downloads_drain_started_writers_before_returning() {
        for cancel_caller in [false, true] {
            let workspace = tempfile::tempdir().unwrap();
            let inventory = (1..=8)
                .map(|index| GitPackInventoryEntry {
                    pack_id: MerkleHash::from_hex(&format!("{index:064x}")).unwrap(),
                    object_count: index,
                    pack_size: 1,
                })
                .collect();
            let parent = CancellationToken::new();
            let cancellation = parent.child_token();
            let started = AtomicUsize::new(0);
            let completed = AtomicUsize::new(0);
            let barrier = tokio::sync::Barrier::new(3);
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                download_repack_sources_with(
                    inventory,
                    workspace.path().to_owned(),
                    &cancellation,
                    3,
                    |pack, path| {
                        let cancellation = &cancellation;
                        let started = &started;
                        let completed = &completed;
                        let barrier = &barrier;
                        async move {
                            started.fetch_add(1, Ordering::SeqCst);
                            barrier.wait().await;
                            if pack.object_count == 1 {
                                if cancel_caller {
                                    cancellation.cancel();
                                    return Err(Error::Cancelled);
                                }
                                return Err(Error::Corrupt {
                                    stage: crate::CorruptionStage::PackIndex,
                                });
                            }
                            cancellation.cancelled().await;
                            // Completion includes pending destination work, not just
                            // cancellation acknowledgement or dropping the future.
                            tokio::fs::write(path, b"drained").await.map_err(io_error)?;
                            completed.fetch_add(1, Ordering::SeqCst);
                            Err(Error::Cancelled)
                        }
                    },
                ),
            )
            .await
            .expect("source failure must cancel and drain siblings");
            assert_eq!(started.load(Ordering::SeqCst), 3);
            assert_eq!(completed.load(Ordering::SeqCst), 2);
            assert!(!parent.is_cancelled());
            if cancel_caller {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::Corrupt {
                        stage: crate::CorruptionStage::PackIndex
                    })
                ));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn source_pack_downloads_are_bounded_and_restore_inventory_order() {
        let workspace = tempfile::tempdir().expect("source download workspace");
        let inventory = (0..8)
            .map(|index| GitPackInventoryEntry {
                pack_id: MerkleHash::from_hex(&format!("{:064x}", index + 1))
                    .expect("pack identity"),
                object_count: index + 1,
                pack_size: 1,
            })
            .collect::<Vec<_>>();
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let cancellation = CancellationToken::new();
        let sources = download_repack_sources_with(
            inventory,
            workspace.path().to_owned(),
            &cancellation,
            3,
            {
                let active = Arc::clone(&active);
                let maximum = Arc::clone(&maximum);
                move |pack, path| {
                    let active = Arc::clone(&active);
                    let maximum = Arc::clone(&maximum);
                    async move {
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        maximum.fetch_max(current, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        tokio::fs::write(&path, pack.pack_id.as_bytes())
                            .await
                            .map_err(io_error)?;
                        tokio::fs::write(path.with_extension("idx"), b"index")
                            .await
                            .map_err(io_error)?;
                        tokio::fs::write(path.with_extension("rev"), b"reverse")
                            .await
                            .map_err(io_error)?;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(None)
                    }
                }
            },
        )
        .await
        .expect("bounded source downloads");

        assert_eq!(maximum.load(Ordering::SeqCst), 3);
        assert_eq!(
            sources
                .iter()
                .map(|source| source.object_count)
                .collect::<Vec<_>>(),
            (1..=8).collect::<Vec<_>>()
        );
        assert!(sources.iter().all(|source| source.path.is_file()));
        assert!(sources.iter().all(|source| source.index_path.is_file()));
        assert!(
            sources
                .iter()
                .all(|source| source.reverse_index_path.is_file())
        );
    }

    fn packed_entry(oid: u8, base_oid: Option<u8>) -> crate::reader::RemoteGitPackedEntry {
        let oid = ObjectId::from([oid; 20]);
        let base_oid = base_oid.map(|base| ObjectId::from([base; 20]));
        crate::reader::RemoteGitPackedEntry {
            pack_id: MerkleHash::default(),
            base_locator: None,
            oid,
            pack_offset: 0,
            header: base_oid.map_or(Header::Blob, |base_id| Header::RefDelta { base_id }),
            decompressed_size: 1,
            header_size: 1,
            base_oid,
            bytes: Bytes::from_static(&[0, 0]),
        }
    }

    #[test]
    fn pack_entries_are_ordered_base_first_across_a_deep_chain() {
        let entries = vec![
            packed_entry(3, Some(2)),
            packed_entry(2, Some(1)),
            packed_entry(1, None),
        ];

        let ordered = order_packed_entries(entries, &HashSet::new()).expect("acyclic delta chain");

        assert_eq!(
            ordered
                .into_iter()
                .map(|entry| entry.oid)
                .collect::<Vec<_>>(),
            vec![
                ObjectId::from([1; 20]),
                ObjectId::from([2; 20]),
                ObjectId::from([3; 20]),
            ]
        );
    }

    #[test]
    fn selected_pack_reuses_a_base_that_is_read_after_its_delta() {
        let selected = [ObjectId::from([1; 20]), ObjectId::from([2; 20])]
            .into_iter()
            .collect::<HashSet<_>>();
        let entry = packed_entry(2, Some(1));

        assert!(!should_materialize_selected_entry(
            &entry,
            &selected,
            &HashSet::new(),
        ));
    }

    #[test]
    fn selected_pack_materializes_a_delta_base_outside_the_selection() {
        let selected = [ObjectId::from([2; 20])]
            .into_iter()
            .collect::<HashSet<_>>();
        let entry = packed_entry(2, Some(1));

        assert!(should_materialize_selected_entry(
            &entry,
            &selected,
            &HashSet::new(),
        ));
    }

    #[test]
    fn external_thin_pack_retains_a_delta_without_materializing_its_base() {
        let entry = packed_entry(2, Some(1));
        let emitted = HashSet::new();
        let thin_bases = HashSet::new();

        assert!(!should_materialize_entry(
            &entry,
            None,
            &emitted,
            &thin_bases,
            true,
        ));
        assert!(should_materialize_entry(
            &entry,
            None,
            &emitted,
            &thin_bases,
            false,
        ));
    }

    #[test]
    fn pack_writer_accepts_a_ref_delta_before_its_base() {
        let base_data = b"hello world";
        let target_data = b"hello world!";
        let base_oid = blob_oid(base_data);
        let target_oid = blob_oid(target_data);
        let delta = [0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'];
        let target = valid_packed_entry(
            target_oid,
            Header::RefDelta { base_id: base_oid },
            &delta,
            Some(base_oid),
        );
        let base = valid_packed_entry(base_oid, Header::Blob, base_data, None);
        let cancellation = CancellationToken::new();
        let writer = PackWriter::new(2, 1024).expect("pack header fits response bound");
        let (writer, stats) = writer
            .write_entries(vec![target, base], HashMap::new(), &cancellation)
            .expect("forward REF delta is writable");
        let generated = writer.finish(&cancellation).expect("finish generated pack");

        assert_strict_pack(&generated);
        assert_eq!(stats.copied_entries, 2);
        assert_eq!(stats.materialized_entries, 0);
    }

    #[test]
    fn pack_writer_rewrites_an_ofs_delta_before_its_base() {
        let base_data = b"hello world";
        let target_data = b"hello world!";
        let base_oid = blob_oid(base_data);
        let target_oid = blob_oid(target_data);
        let delta = [0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'];
        let target = valid_packed_entry(
            target_oid,
            Header::OfsDelta { base_distance: 1 },
            &delta,
            Some(base_oid),
        );
        let base = valid_packed_entry(base_oid, Header::Blob, base_data, None);
        let cancellation = CancellationToken::new();
        let writer = PackWriter::new(2, 1024).expect("pack header fits response bound");
        let (writer, stats) = writer
            .write_entries(vec![target, base], HashMap::new(), &cancellation)
            .expect("forward OFS delta is writable");
        let generated = writer.finish(&cancellation).expect("finish generated pack");

        assert_strict_pack(&generated);
        assert_eq!(stats.converted_deltas, 1);
        assert_eq!(stats.materialized_entries, 0);
    }

    #[test]
    fn pack_writer_finish_returns_the_checksums_streamed_during_writes() {
        let data = b"streamed checksum proof";
        let oid = blob_oid(data);
        let entry = valid_packed_entry(oid, Header::Blob, data, None);
        let cancellation = CancellationToken::new();
        let writer = PackWriter::new(1, 1024).expect("pack header fits response bound");
        let (writer, _) = writer
            .write_entries(vec![entry], HashMap::new(), &cancellation)
            .expect("write pack entry");
        let generated = writer.finish(&cancellation).expect("finish generated pack");
        let bytes = std::fs::read(generated.path()).expect("read generated pack");

        let checksum: [u8; 20] = Sha1::digest(&bytes[..bytes.len() - 20]).into();
        assert_eq!(generated.checksum, checksum);
        assert_eq!(generated.content_hash, *blake3::hash(&bytes).as_bytes());
    }

    #[tokio::test]
    async fn generated_pack_sideband_preserves_framing_with_short_writes() {
        let pack = sideband_test_pack();
        let bytes = std::fs::read(pack.path()).expect("read generated pack");
        for maximum_write in [usize::MAX, 2_047] {
            let mut output = SidebandTestWriter::new(maximum_write);
            pack.write_sideband(&mut output, &CancellationToken::new())
                .await
                .expect("stream sideband pack");
            let mut wire = output.bytes.as_slice();
            let mut decoded = Vec::new();
            while !wire.is_empty() {
                let length = usize::from_str_radix(
                    std::str::from_utf8(&wire[..4]).expect("hex packet length"),
                    16,
                )
                .expect("valid packet length");
                assert!((6..=SIDEBAND_PAYLOAD + 5).contains(&length));
                assert_eq!(wire[4], 1, "only pack channel expected");
                decoded.extend_from_slice(&wire[5..length]);
                wire = &wire[length..];
            }
            assert_eq!(decoded, bytes, "maximum write {maximum_write}");
        }
    }

    #[tokio::test]
    async fn generated_pack_sideband_batches_small_wire_writes() {
        let pack = sideband_test_pack();
        let mut output = SidebandTestWriter::new(usize::MAX);
        pack.write_sideband(&mut output, &CancellationToken::new())
            .await
            .expect("stream sideband pack");

        assert!(
            output.writes.len() <= 3 && output.writes.iter().all(|size| *size <= 1024 * 1024),
            "bounded transfer batches expected, got {:?}",
            output.writes
        );
    }

    #[tokio::test]
    async fn generated_pack_sideband_propagates_write_and_flush_errors() {
        let pack = sideband_test_pack();
        for fault in [SidebandFault::WriteError, SidebandFault::FlushError] {
            let mut output = SidebandTestWriter::new(usize::MAX);
            output.fault = fault;
            let result = pack
                .write_sideband(&mut output, &CancellationToken::new())
                .await;

            assert!(matches!(
                result,
                Err(Error::Metadata(crab_metadata::error::MetadataError::Io { source }))
                    if source.kind() == io::ErrorKind::BrokenPipe
            ));
        }
    }

    #[tokio::test]
    async fn generated_pack_sideband_cancels_pending_write_and_flush() {
        let pack = sideband_test_pack();
        for fault in [SidebandFault::CancelWrite, SidebandFault::CancelFlush] {
            let cancellation = CancellationToken::new();
            let mut output = SidebandTestWriter::new(usize::MAX);
            output.fault = fault;
            output.cancellation = cancellation.clone();
            let result = pack.write_sideband(&mut output, &cancellation).await;

            assert!(matches!(result, Err(Error::Cancelled)));
        }
    }

    fn sideband_test_pack() -> GeneratedPack {
        let mut state = 0x9e37_79b9_u32;
        let data: Vec<u8> = (0..1024 * 1024 + SIDEBAND_PAYLOAD + 1)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let entry = valid_packed_entry(blob_oid(&data), Header::Blob, &data, None);
        let cancellation = CancellationToken::new();
        let (writer, _) = PackWriter::new(1, data.len() as u64 + 1024)
            .expect("pack fits response bound")
            .write_entries(vec![entry], HashMap::new(), &cancellation)
            .expect("write generated pack");
        writer.finish(&cancellation).expect("finish generated pack")
    }

    #[derive(Clone, Copy)]
    enum SidebandFault {
        None,
        WriteError,
        FlushError,
        CancelWrite,
        CancelFlush,
    }

    struct SidebandTestWriter {
        bytes: Vec<u8>,
        writes: Vec<usize>,
        maximum_write: usize,
        fault: SidebandFault,
        cancellation: CancellationToken,
    }

    impl SidebandTestWriter {
        fn new(maximum_write: usize) -> Self {
            Self {
                bytes: Vec::new(),
                writes: Vec::new(),
                maximum_write,
                fault: SidebandFault::None,
                cancellation: CancellationToken::new(),
            }
        }
    }

    impl AsyncWrite for SidebandTestWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            bytes: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            match self.fault {
                SidebandFault::WriteError => {
                    return std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                }
                SidebandFault::CancelWrite => {
                    self.cancellation.cancel();
                    return std::task::Poll::Pending;
                }
                _ => {}
            }
            let size = bytes.len().min(self.maximum_write);
            self.bytes.extend_from_slice(&bytes[..size]);
            self.writes.push(size);
            std::task::Poll::Ready(Ok(size))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            match self.fault {
                SidebandFault::FlushError => {
                    std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
                }
                SidebandFault::CancelFlush => {
                    self.cancellation.cancel();
                    std::task::Poll::Pending
                }
                _ => std::task::Poll::Ready(Ok(())),
            }
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            self.poll_flush(cx)
        }
    }

    fn assert_strict_pack(pack: &GeneratedPack) {
        let output = std::process::Command::new("git")
            .args(["index-pack", "--strict", "--stdin"])
            .stdin(std::process::Stdio::from(
                std::fs::File::open(pack.path()).expect("open generated pack"),
            ))
            .output()
            .expect("run strict index-pack");
        assert!(
            output.status.success(),
            "strict index-pack failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn blob_oid(data: &[u8]) -> ObjectId {
        let mut object = format!("blob {}\0", data.len()).into_bytes();
        object.extend_from_slice(data);
        ObjectId::from(<[u8; 20]>::from(Sha1::digest(object)))
    }

    fn valid_packed_entry(
        oid: ObjectId,
        header: Header,
        data: &[u8],
        base_oid: Option<ObjectId>,
    ) -> crate::reader::RemoteGitPackedEntry {
        let mut bytes = Vec::new();
        let header_size = header
            .write_to(data.len() as u64, &mut bytes)
            .expect("write pack entry header");
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).expect("compress pack entry");
        bytes.extend(encoder.finish().expect("finish pack entry compression"));
        crate::reader::RemoteGitPackedEntry {
            pack_id: MerkleHash::default(),
            base_locator: None,
            oid,
            pack_offset: 12,
            header,
            decompressed_size: data.len() as u64,
            header_size,
            base_oid,
            bytes: Bytes::from(bytes),
        }
    }

    #[tokio::test]
    async fn response_packs_preserve_bytes_across_displaced_delta_bases() {
        for representation in crate::reader::duplicate_representation_tests::Representation::ALL {
            for selected in [true, false] {
                let (repository, session, oids) =
                    crate::reader::duplicate_representation_tests::fixture(representation, true)
                        .await;
                session.close().await.unwrap();
                let cancellation = CancellationToken::new();
                let operation = repository
                    .operation(OperationKind::UploadPack, &cancellation)
                    .await
                    .unwrap();
                let selected_oids = oids.into_iter().collect::<HashSet<_>>();
                let result = generate_pack_with_operation(
                    &operation,
                    &oids,
                    &[],
                    selected.then_some(&selected_oids),
                    false,
                    "test",
                    &cancellation,
                )
                .await;
                let result = operation.finish(result).await;
                repository.state.runtime.shutdown().await;
                let pack = result.unwrap();
                let workspace = tempfile::tempdir().unwrap();
                let path = workspace.path().join("response.pack");
                let index_path = workspace.path().join("response.idx");
                std::fs::copy(pack.path(), &path).unwrap();
                let output = std::process::Command::new("git")
                    .args(["index-pack", "--strict", "-o"])
                    .arg(&index_path)
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "representation={representation:?}, selected={selected}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let index = gix_pack::index::File::at(&index_path, gix_hash::Kind::Sha1).unwrap();
                let actual = index.iter().map(|entry| entry.oid).collect::<HashSet<_>>();
                assert_eq!(actual, selected_oids);
            }
        }
    }

    #[test]
    fn pack_entry_dependency_cycles_fail_closed() {
        let entries = vec![packed_entry(1, Some(2)), packed_entry(2, Some(1))];

        assert!(matches!(
            order_packed_entries(entries, &HashSet::new()),
            Err(Error::Corrupt {
                stage: crate::CorruptionStage::Delta
            })
        ));
    }

    #[test]
    fn pack_object_contains_raw_git_payload_without_loose_header() {
        let mut file = NamedTempFile::new().expect("temporary pack object");
        let mut hash = Sha1::new();
        let mut content_hash = blake3::Hasher::new();
        {
            let mut sink = HashingWriter {
                file: file.as_file_mut(),
                hash: &mut hash,
                content_hash: &mut content_hash,
                written: 0,
                max_bytes: None,
            };
            let object = RemoteGitObject {
                oid: ObjectId::from_hex(b"0000000000000000000000000000000000000000")
                    .expect("object ID"),
                kind: gix_object::Kind::Blob,
                data: Bytes::from_static(b"hello"),
            };
            write_object(&mut sink, &object).expect("write pack object");
        }
        file.as_file_mut().flush().expect("flush pack object");

        let bytes = std::fs::read(file.path()).expect("read pack object");
        assert_eq!(
            bytes[0], 0x35,
            "blob header must encode a five-byte payload"
        );
        let mut decoder = flate2::read::ZlibDecoder::new(&bytes[1..]);
        let mut payload = Vec::new();
        decoder
            .read_to_end(&mut payload)
            .expect("decode pack object");
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn pack_header_uses_seven_bit_continuation_groups() {
        let mut header = Vec::new();
        write_pack_header(&mut header, 3, 4096).expect("write large pack header");
        assert_eq!(header, [0xb0, 0x80, 0x02]);
    }

    #[test]
    fn pack_writer_rejects_response_limit_before_writing_an_unbounded_temp_pack() {
        let mut writer = PackWriter::new(1, 32).expect("pack header fits the response bound");
        let object = RemoteGitObject {
            oid: ObjectId::from_hex(b"0000000000000000000000000000000000000000")
                .expect("object ID"),
            kind: gix_object::Kind::Blob,
            data: Bytes::from(vec![b'x'; 128]),
        };
        let written = writer.file.stream_position().expect("pack position");
        let maximum = writer.max_bytes;
        let mut sink = HashingWriter {
            file: writer.file.as_file_mut(),
            hash: &mut writer.hash,
            content_hash: &mut writer.content_hash,
            written,
            max_bytes: Some(maximum - 20),
        };
        let result =
            write_object(&mut sink, &object).map_err(|error| map_pack_write_error(error, maximum));
        assert!(matches!(result, Err(Error::LimitExceeded { .. })));
    }

    #[test]
    fn generation_parts_bound_packed_bytes_and_admit_one_oversized_entry() {
        let locator = |entry_len| GitObjectLocator {
            ordinal: 0,
            pack_id: MerkleHash::default(),
            location: crab_metadata::git_object_locator::GitObjectLocation {
                pack_offset: 0,
                entry_len,
                crc32: 0,
            },
            metadata: Default::default(),
        };
        for (lengths, expected) in [
            (vec![], vec![]),
            (vec![10, 10, 10], vec![vec![10, 10], vec![10]]),
            (vec![30, 5, 15], vec![vec![30], vec![5, 15]]),
            (vec![5, 30], vec![vec![5], vec![30]]),
        ] {
            let entries = lengths
                .iter()
                .map(|length| (ObjectId::null(gix_hash::Kind::Sha1), locator(*length)))
                .collect::<Vec<_>>();
            let parts = generation_parts(&entries, 20)
                .map(|part| {
                    part.iter()
                        .map(|(_, locator)| locator.location.entry_len)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            assert_eq!(parts, expected, "entry lengths {lengths:?}");
        }
    }

    #[test]
    fn materialization_slices_bound_expanded_bytes_and_admit_one_oversized_object() {
        let base = ObjectId::from([9; 20]);
        // Delta programs declaring (base size, result size); slices charge both.
        let entries = [None, Some((10, 10)), Some((5, 15)), None, Some((10, 20))]
            .into_iter()
            .enumerate()
            .map(|(index, sizes)| {
                let oid = ObjectId::from([index as u8; 20]);
                match sizes {
                    None => valid_packed_entry(oid, Header::Blob, b"blob", None),
                    Some((base_size, result_size)) => valid_packed_entry(
                        oid,
                        Header::RefDelta { base_id: base },
                        &[base_size, result_size],
                        Some(base),
                    ),
                }
            })
            .collect::<Vec<_>>();
        let materialize = entries
            .iter()
            .map(|entry| entry.base_oid.is_some())
            .collect::<Vec<_>>();
        let oid = |index: u8| ObjectId::from([index; 20]);
        for (slice_bytes, expected) in [
            (100, vec![(5, vec![oid(1), oid(2), oid(4)])]),
            (40, vec![(4, vec![oid(1), oid(2)]), (5, vec![oid(4)])]),
            (
                25,
                vec![(2, vec![oid(1)]), (4, vec![oid(2)]), (5, vec![oid(4)])],
            ),
        ] {
            let slices = materialization_slices(&entries, &materialize, slice_bytes)
                .expect("delta size headers parse");
            assert_eq!(slices, expected, "slice bytes {slice_bytes}");
        }
        assert_eq!(
            materialization_slices(&entries, &[false; 5], 1).expect("nothing to size"),
            vec![(5, Vec::new())]
        );
    }

    #[test]
    fn generation_batch_covers_the_default_operation_object_bound() {
        let maximum = usize::try_from(crate::OperationLimits::default().max_logical_objects)
            .expect("default logical-object bound fits usize");

        assert!(OBJECT_BATCH_SIZE >= maximum);
    }

    #[test]
    fn generated_pack_cache_allows_delta_bases_beyond_the_selected_objects() {
        let descriptor = GeneratedPackDescriptor {
            version: GENERATED_PACK_CACHE_VERSION,
            request_hash: "request".to_owned(),
            content_hash: "a".repeat(64),
            checksum: "b".repeat(40),
            size: 64,
            object_count: 5,
            selection_object_count: 3,
            shallow: Vec::new(),
        };

        assert!(generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            Some(3),
            10,
        ));
        assert!(!generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            Some(5),
            10,
        ));
        assert!(generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            None,
            10,
        ));
    }

    #[test]
    fn generated_pack_cache_rejects_an_artifact_smaller_than_the_selection() {
        let descriptor = GeneratedPackDescriptor {
            version: GENERATED_PACK_CACHE_VERSION,
            request_hash: "request".to_owned(),
            content_hash: "a".repeat(64),
            checksum: "b".repeat(40),
            size: 64,
            object_count: 2,
            selection_object_count: 3,
            shallow: Vec::new(),
        };

        assert!(!generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            Some(3),
            10,
        ));
    }

    #[test]
    fn only_request_cache_descriptors_carry_a_shallow_boundary() {
        let oid = "1".repeat(40);
        let mut fields = serde_json::json!({
            "version": GENERATED_PACK_CACHE_VERSION,
            "request_hash": "request",
            "content_hash": "a".repeat(64),
            "checksum": "b".repeat(40),
            "size": 64,
            "object_count": 3,
            "selection_object_count": 3,
            "shallow": [oid],
        });
        let descriptor = decode_generated_pack_descriptor(&serde_json::to_vec(&fields).unwrap())
            .expect("a request descriptor carries its boundary");

        assert_eq!(
            descriptor.shallow,
            [ObjectId::from_hex(oid.as_bytes()).unwrap()]
        );
        assert!(generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            None,
            10,
        ));
        assert!(!generated_pack_descriptor_matches_request(
            &descriptor,
            "request",
            Some(3),
            10,
        ));
        fields["shallow"] = serde_json::json!([]);
        assert!(decode_generated_pack_descriptor(&serde_json::to_vec(&fields).unwrap()).is_err());
    }

    #[test]
    fn generated_pack_cache_rejects_retired_descriptor_shape() {
        let bytes = serde_json::json!({
            "version": 1,
            "request_hash": "request",
            "content_hash": "a".repeat(64),
            "checksum": "b".repeat(40),
            "size": 64,
            "object_count": 3,
        });

        assert!(decode_generated_pack_descriptor(&serde_json::to_vec(&bytes).unwrap()).is_err());
    }
}
