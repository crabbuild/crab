//! Git pack production from verified remote entries and negotiated thin bases.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use crab_git::pack::VerifiedPackIdentity;
use crab_metadata::capsule_protocol::{CapturedVisibility, Closure};
use crab_metadata::git_object_locator::{GitObjectLocator, GitPackInventoryEntry};
use crab_metadata::git_visibility::GitCatalogVisibilityIndex;
use flate2::{Compression, write::ZlibEncoder};
use futures_util::future::try_join;
use futures_util::stream::{self, StreamExt as _};
use gix_hash::ObjectId;
use gix_pack::data::entry::Header;
use sha1::{Digest, Sha1};
use tempfile::NamedTempFile;
use tokio::io::AsyncWrite;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::delta_order::DeltaOrder;
use crate::pack_space::ResponseSpace;
use crate::reader::PACK_FILE_BUFFER_BYTES;
use crate::runtime::INLINE_BYTES;
use crate::sideband::{self, GrowingPack, SIDEBAND_PAYLOAD};
use crate::versions::{VersionPair, relate};
use crate::{BudgetDimension, Error, OperationKind, RemoteGitObject, RemoteGitRepository, Result};

// A generation part's packed entries and range buffers stay resident until the
// part is written, and a write slice's materialized objects until the slice is.
// Each kind has a room of a quarter of the resident envelope, so two parts of one
// eighth proceed at once. Object counts cannot bound bytes.
const GENERATION_PART_SHARE: usize = 8;
// The descriptions of small entries take more memory than the entries themselves.
pub(crate) const GENERATION_PART_OBJECTS: usize = 50_000;
/// Largest pack that a client gets only once all of it is written. A larger one consists
/// of parts of this size.
const STREAMED_PART_BYTES: u64 = 8 * 1024 * 1024;
/// Parts of a response that are read while another one is written.
const PARTS_AHEAD: usize = 4;
/// Bytes of a pack beside its entries.
const PACK_FRAME_BYTES: u64 = 12 + 20;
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
const SOURCE_PACK_DOWNLOAD_CONCURRENCY: usize = 4;

/// Closures that a client has in full once it has a response.
///
/// A response can repeat what its client has, but it omits nothing that the client
/// lacks. So the client has whatever these closures hold and the response leaves out.
#[derive(Clone)]
pub struct CompletedClosures {
    visibility: CapturedVisibility,
    closures: Vec<Closure>,
}

impl CompletedClosures {
    /// Name closures that `visibility` knows.
    #[must_use]
    pub fn new(visibility: CapturedVisibility, closures: Vec<Closure>) -> Self {
        Self {
            visibility,
            closures,
        }
    }
}

impl std::fmt::Debug for CompletedClosures {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("CompletedClosures");
        debug
            .field("closures", &self.closures)
            .finish_non_exhaustive()
    }
}

/// Objects outside a response that its deltas can name as their bases.
#[derive(Default)]
struct ThinBases<'a> {
    /// Objects that the client is known to have.
    held: HashSet<ObjectId>,
    completed: Option<&'a CompletedClosures>,
}

impl ThinBases<'_> {
    /// Find out which of `bases` the client has. The response must hold none of them.
    async fn learn(
        &mut self,
        bases: impl IntoIterator<Item = ObjectId>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let Some(completed) = self.completed else {
            return Ok(());
        };
        let open = bases.into_iter().filter(|base| !self.held.contains(base));
        let open = open.collect::<BTreeSet<_>>();
        let oids = open.iter().map(|oid| oid.as_bytes().try_into());
        let oids = oids
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| Error::UnsupportedObjectFormat)?;
        let found = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            found = completed.visibility.contains_in_any(&completed.closures, &oids) => found?,
        };
        let found = open.into_iter().zip(found);
        self.held
            .extend(found.filter_map(|(base, is_held)| is_held.then_some(base)));
        Ok(())
    }

    /// Whether no delta can build on an object of the client.
    fn is_empty(&self) -> bool {
        self.held.is_empty() && self.completed.is_none()
    }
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

/// Takes a large pack before all of it is written, so that a client can read along.
///
/// Never gets a small pack, or one that fails before its first part is written.
pub type PackFollower<'a> = Box<dyn FnOnce(GrowingPack) + Send + 'a>;

/// A temporary, checksummed Git pack generated from one pinned snapshot.
#[derive(Clone)]
pub struct GeneratedPack {
    file: Arc<NamedTempFile>,
    // Declared after the file, which is thus deleted before its space is free.
    space: ResponseSpace,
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
    /// Stage a self-contained response and check every reconstructed object against the selection.
    ///
    /// Run on a blocking worker with a cancellable reader. The caller bounds the
    /// declared size and supplies disk admission for both the result and quarantine.
    pub fn verify_response(
        mut reader: impl Read,
        size: u64,
        content_hash: [u8; 32],
        selected: &[ObjectId],
        disk: Arc<dyn crate::PackSpace>,
        scratch: &crab_git::incoming_pack::ScratchSpace,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        use crab_git::incoming_pack::{ReceiveLimits, verify_staged};

        let invalid = || Error::Corrupt {
            stage: crate::CorruptionStage::PackEntry,
        };
        let started = Instant::now();
        let object_count = u32::try_from(selected.len()).map_err(|_| invalid())?;
        if size < PACK_FRAME_BYTES || selected.is_empty() {
            return Err(invalid());
        }
        let space = ResponseSpace::new(Some(disk));
        if !space.try_grow_to(size)? {
            return Err(Error::ResponseSpaceBusy);
        }
        let create = Instant::now();
        let mut file = space.file().map_err(io_error)?;
        let create = create.elapsed();
        let mut reads = Duration::ZERO;
        let mut writes = Duration::ZERO;
        let mut hash = blake3::Hasher::new();
        let mut remaining = size;
        // SyncIoBridge drives all short TLS reads for a block in one
        // runtime entry. Bound every write by the charged Content-Length.
        let mut buffer = vec![0; size.min(256 << 10) as usize];
        while remaining != 0 {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let n = remaining.min(buffer.len() as u64) as usize;
            let chunk = &mut buffer[..n];
            let reading = Instant::now();
            let read = reader.read_exact(chunk);
            reads += reading.elapsed();
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            read.map_err(io_error)?;
            let writing = Instant::now();
            file.write_all(chunk).map_err(io_error)?;
            writes += writing.elapsed();
            hash.update(chunk);
            remaining -= n as u64;
        }
        // A matching prefix never proves that the peer sent exactly one pack.
        if reader.read(&mut [0]).map_err(io_error)? != 0
            || hash.finalize().as_bytes() != &content_hash
        {
            return Err(invalid());
        }
        let staged = Instant::now();
        // A correct digest can still describe extra objects. Resolve even
        // forward deltas from this file alone, with no repository lookups.
        let limits = ReceiveLimits {
            max_pack_bytes: size,
            max_objects: object_count,
            max_object_bytes: 32 << 20,
            max_inflated_bytes: 1 << 30,
            max_delta_depth: 50,
        };
        let verified = verify_staged(&mut file, scratch, limits, selected, || {
            cancel.is_cancelled()
        });
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let verified = verified
            .map_err(|error| io_error(io::Error::new(io::ErrorKind::InvalidData, error)))?;
        let checksum = verified.as_bytes().try_into().map_err(|_| invalid())?;
        let verified_at = Instant::now();
        // These are nested in transfer. Buffered writes measure caller stall,
        // not eventual device flush or the worker's own staging time.
        tracing::debug!(target: "crab_remote_git::pack",
            stage_create_us = create.as_micros() as u64,
            peer_read_us = reads.as_micros() as u64,
            stage_write_us = writes.as_micros() as u64, "Git response staging");
        tracing::debug!(target: "crab_remote_git::pack",
            transfer_us = (staged - started).as_micros() as u64,
            verify_us = (verified_at - staged).as_micros() as u64, "Git response verified");
        Ok(Self {
            file: Arc::new(file),
            space,
            size,
            checksum,
            content_hash,
            object_count,
            shallow_boundary: Arc::from([]),
        })
    }

    /// Attach the shallow boundary that a depth clone's response declares.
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

    /// Whether other copies of this handle keep the pack on disk too.
    #[must_use]
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.file) > 1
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

    /// Return the BLAKE3 digest of the complete pack.
    #[must_use]
    pub const fn content_hash(&self) -> &[u8; 32] {
        &self.content_hash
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

    /// Return `head` and after it what [`Self::write_sideband`] writes.
    ///
    /// All of it is in memory, so callers bound [`Self::size`] first.
    pub async fn read_sideband(&self, head: Vec<u8>) -> Result<Vec<u8>> {
        // Callers read a small pack right after it was written, before it leaves memory.
        if self.size < INLINE_BYTES {
            return self.append_sideband(head).map_err(io_error);
        }
        let pack = self.clone();
        let read = tokio::task::spawn_blocking(move || pack.append_sideband(head));
        let read = read.await.map_err(|source| Error::DecodeTask { source })?;
        read.map_err(io_error)
    }

    fn append_sideband(&self, mut reply: Vec<u8>) -> io::Result<Vec<u8>> {
        let file = std::fs::File::open(self.file.path())?;
        let mut rest = self.size;
        let packets = rest.div_ceil(SIDEBAND_PAYLOAD as u64);
        // Callers often append a flush packet.
        reply.reserve_exact((rest + packets * 5 + 4) as usize);
        while rest > 0 {
            let length = rest.min(SIDEBAND_PAYLOAD as u64);
            write!(reply, "{:04x}\u{1}", length + 5)?;
            let read = (&file).take(length).read_to_end(&mut reply)?;
            if read as u64 != length {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            rest -= length;
        }
        Ok(reply)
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
        let is_complete = watch::Sender::new(true).subscribe();
        sideband::send(file, is_complete, Duration::MAX, writer, cancellation).await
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
            &self.state.manifest()?.git_validation_digest,
            catalog_identity,
            &visibility.git_validation_digest,
            visible_objects,
            self.state.options.operation_limits().max_logical_objects,
        )?;
        let inventory = self.state.inventory.packs().copied().collect::<Vec<_>>();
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
        generated_pack_request_cache_key(&self.state.identity, authorization_digest, request_digest)
    }

    /// Generate a self-contained pack from verified object IDs in this pinned
    /// repository generation. An exact single-pack closure reuses its verified
    /// immutable pack; other selections are read and written in bounded parts.
    pub async fn generate_pack(
        &self,
        object_ids: &[ObjectId],
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        self.generate_pack_with_bases(object_ids, &[], None, &[], None, cancellation)
            .await
    }

    /// Whether [`Self::generate_native_fetch_pack`] can copy every pack of the pinned
    /// inventory to the local disk and write its response beside them.
    pub fn can_fetch_natively(&self) -> Result<bool> {
        let inventory = self.state.inventory.packs().copied().collect::<Vec<_>>();
        let bytes = repack_source_artifact_bytes(&inventory)?;
        Ok(
            bytes <= self.state.options.operation_limits().max_fetched_bytes
                && SourcePacks::space_for(bytes) <= self.state.response_capacity(),
        )
    }

    /// Generate one exact pack for a negotiation that Git evaluates natively.
    ///
    /// The pinned immutable pack inventory is materialized locally so Git can
    /// apply its shallow-boundary, depth and filter semantics without
    /// object-store reads per traversed object. The generated object index is
    /// checked against Git's exact revision selection before the pack is
    /// returned, carrying the boundary a depth clone's response declares.
    pub async fn generate_native_fetch_pack(
        &self,
        fetch: &crab_git::repack::NativeFetch,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        let operation = self
            .operation(OperationKind::UploadPack, cancellation)
            .await?;
        let result = async {
            let inventory = self.state.inventory.packs().copied().collect::<Vec<_>>();
            let inventory_bytes = inventory
                .iter()
                .fold(0_u64, |total, pack| total.saturating_add(pack.pack_size));
            let source_artifact_bytes = repack_source_artifact_bytes(&inventory)?;
            if source_artifact_bytes > operation.max_fetched_bytes() {
                return Err(Error::LimitExceeded {
                    limit: "native fetch source bytes",
                    actual: source_artifact_bytes,
                    maximum: operation.max_fetched_bytes(),
                });
            }

            let started = Instant::now();
            let source_pack_count = inventory.len();
            let sources = SourcePacks::download(&operation, inventory, cancellation).await?;
            let source_download_ms = sources.download_ms;
            let native = fetch.clone();
            let maximum_objects =
                usize::try_from(operation.max_logical_objects()).unwrap_or(usize::MAX);
            let (repacked, boundary) = sources
                .build(move |sources, workplace| {
                    crab_git::repack::repack_native_fetch(
                        sources,
                        &native,
                        maximum_objects,
                        workplace,
                    )
                })
                .await?;
            let pack = if repacked.packs().is_empty() {
                // The client has all that it wants.
                drop(sources);
                let nothing = HashSet::new();
                let bases = ThinBases::default();
                copy_packed_entries(&operation, &[], &nothing, bases, &[], None, cancellation)
                    .await?
            } else {
                adopt_repacked_pack(&operation, sources, repacked, cancellation).await?
            };
            let pack = pack.with_shallow_boundary(boundary);
            tracing::info!(
                target: "crab_remote_git::telemetry",
                telemetry_event = "pack_generation",
                strategy = "native_negotiation",
                source_pack_count,
                object_count = pack.object_count,
                deepen = fetch.deepen,
                filter = fetch.filter.as_deref(),
                shallow = pack.shallow_boundary.len(),
                source_bytes = inventory_bytes,
                source_download_ms,
                response_bytes = pack.size,
                pack_generation_ms = started.elapsed().as_millis() as u64,
                "remote Git response pack generated natively from pinned packs"
            );
            Ok(pack)
        }
        .await;
        operation.finish(result).await
    }

    /// Generate a pack whose deltas can build on objects that the client has.
    ///
    /// The client must have `thin_bases` under the pinned negotiation result, and the
    /// `completed` closures once it has `object_ids`. A delta with any other base
    /// outside the pack is sent as a whole object. `versions` tells which objects can
    /// become deltas of others in the pack, starting with the newest ones. A `follower`
    /// can send a large pack while the rest of it is written.
    pub async fn generate_pack_with_bases(
        &self,
        object_ids: &[ObjectId],
        thin_bases: &[ObjectId],
        completed: Option<&CompletedClosures>,
        versions: &[VersionPair],
        mut follower: Option<PackFollower<'_>>,
        cancellation: &CancellationToken,
    ) -> Result<GeneratedPack> {
        let thin_bases = ThinBases {
            held: thin_bases.iter().copied().collect(),
            completed,
        };
        let operation = self
            .operation(OperationKind::UploadPack, cancellation)
            .await?;
        let maximum = operation.max_logical_objects();
        if object_ids.len() as u64 > maximum {
            let refused = Err(Error::LimitExceeded {
                limit: "pack object count",
                actual: object_ids.len() as u64,
                maximum,
            });
            return operation.finish(refused).await;
        }
        let mut selected = HashSet::with_capacity(object_ids.len());
        let unique = object_ids.iter().filter(|oid| selected.insert(**oid));
        let unique = unique.copied().collect::<Vec<_>>();
        let operation = operation.with_response_read_ahead(&unique);
        // Keep propagation inside this scope so every generation failure still
        // reaches explicit locator-session closure with its semantic error.
        let result = async {
            let reused =
                try_reuse_exact_pack(self, &operation, &unique, &mut follower, cancellation);
            if let Some(pack) = reused.await? {
                return Ok(pack);
            }
            copy_packed_entries(
                &operation,
                &unique,
                &selected,
                thin_bases,
                versions,
                follower,
                cancellation,
            )
            .await
        }
        .await;
        operation.finish(result).await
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
            .packs()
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
                        &background_cancellation,
                    )
                    .await
                },
            )
            .await?;
        Ok(generated.as_ref().clone())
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

/// Packs and indexes on local disk from which Git builds one response.
struct SourcePacks {
    packs: Vec<crab_git::repack::RepackSource>,
    directory: tempfile::TempDir,
    download_ms: u64,
    /// Disk space that the sources take.
    bytes: u64,
    cancellation: CancellationToken,
    // Declared after the directory, which is thus deleted before its space is free.
    space: ResponseSpace,
}

impl SourcePacks {
    /// Disk space of sources of `bytes` and of the response that Git writes beside them.
    ///
    /// A response takes both at once. Two that each held only their sources could wait
    /// for each other.
    const fn space_for(bytes: u64) -> u64 {
        bytes.saturating_mul(2)
    }

    async fn download(
        operation: &crate::OperationContext,
        inventory: Vec<GitPackInventoryEntry>,
        cancellation: &CancellationToken,
    ) -> Result<Arc<Self>> {
        let bytes = repack_source_artifact_bytes(&inventory)?;
        let space = operation
            .state()
            .response_space(Self::space_for(bytes), cancellation)
            .await?;
        let started = Instant::now();
        let directory = space.workspace().map_err(io_error)?;
        let packs = download_repack_sources(operation, inventory, directory.path(), None).await?;
        Ok(Arc::new(Self {
            packs,
            directory,
            download_ms: started.elapsed().as_millis() as u64,
            bytes,
            cancellation: cancellation.clone(),
            space,
        }))
    }

    /// Run `work` on the sources, which stay on disk until it ends even if the caller stops.
    ///
    /// Its Git processes stop soon after the caller, or when the local disk has no room for
    /// what they write.
    async fn build<T, F>(self: &Arc<Self>, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(
                &[crab_git::repack::RepackSource],
                crab_git::repack::Workplace<'_>,
            ) -> std::result::Result<T, crab_git::repack::RepackError>
            + Send
            + 'static,
    {
        let sources = Arc::clone(self);
        let stopped = self.cancellation.child_token();
        let _caller = stopped.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            let refusal = std::cell::Cell::new(None);
            let admit = |written| match sources.admit(written, &stopped) {
                Ok(()) => true,
                Err(error) => {
                    refusal.set(Some(error));
                    false
                }
            };
            let workplace = crab_git::repack::Workplace {
                directory: sources.directory.path(),
                admit: &admit,
            };
            let built = work(&sources.packs, workplace);
            match refusal.take() {
                Some(refused) => Err(refused),
                None => built.map_err(|source| Error::ResponsePackConsolidation { source }),
            }
        })
        .await
        .map_err(|source| Error::DecodeTask { source })?
    }

    /// Hold disk space for `written` bytes beside the sources.
    ///
    /// A response can outgrow its sources, for example when it lacks the base of deltas.
    fn admit(&self, written: u64, stopped: &CancellationToken) -> Result<()> {
        if stopped.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match self.space.try_grow_to(self.bytes.saturating_add(written))? {
            true => Ok(()),
            false => Err(Error::ResponseSpaceBusy),
        }
    }
}

async fn adopt_repacked_pack(
    operation: &crate::OperationContext,
    sources: Arc<SourcePacks>,
    repacked: crab_git::repack::GeometricRepackedRepository,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let generated = repacked.packs().first().ok_or(Error::InternalInvariant {
        invariant: "Git repack produced no pack",
    })?;
    let pack = adopt_pack_path(
        operation,
        &sources.space,
        generated.pack_path(),
        generated.pack_size,
        &generated.git_sha1,
        generated.pack_hash,
        generated.object_count,
        cancellation,
    )
    .await?;
    drop(repacked);
    drop(sources);
    pack.space.shrink_to(pack.size);
    Ok(pack)
}

async fn adopt_pack_path(
    operation: &crate::OperationContext,
    space: &ResponseSpace,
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
    let destination = space.file().map_err(io_error)?;
    let destination_path = destination.path().to_owned();
    let destination = destination.into_temp_path();
    std::fs::remove_file(&destination_path).map_err(io_error)?;
    std::fs::rename(pack_path, &destination_path).map_err(io_error)?;
    let file = std::fs::File::open(&destination_path).map_err(io_error)?;
    let file = NamedTempFile::from_parts(file, destination);
    let pack = GeneratedPack {
        file: Arc::new(file),
        space: space.clone(),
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
    authorization_digest: [u8; 32],
    object_ids: &[ObjectId],
    thin_pack: bool,
) -> GeneratedPackCacheKey {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.generated-pack.selection.v1\0");
    hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
    identity.hash_cache_identity(&mut hash);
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
    authorization_digest: [u8; 32],
    request_digest: [u8; 32],
) -> GeneratedPackRequestCacheKey {
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab.generated-pack.preplanned-request.v1\0");
    hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
    identity.hash_cache_identity(&mut hash);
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
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let Some(provider) = repository.generated_pack_lease_provider.as_ref() else {
        return produce_cached_pack_without_lease(repository, object_ids, cache_key, cancellation)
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
        let generated = repository.generate_pack(object_ids, cancellation).await?;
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
    let generated = repository.generate_pack(object_ids, cancellation).await?;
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
    repository.state.runtime.metrics().record_cache(
        crate::CacheAccess::GeneratedPack,
        cache,
        value,
    );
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
        let space = repository
            .state
            .response_space(descriptor.size, cancellation)
            .await?;
        let file = space.file().map_err(io_error)?;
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
            space,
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
    let mut file = tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, file);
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
    follower: &mut Option<PackFollower<'_>>,
    cancellation: &CancellationToken,
) -> Result<Option<GeneratedPack>> {
    let inventories = repository.exact_pack_reuse_inventory(object_ids);
    let exact_pack_count = inventories.len();
    for inventory in inventories {
        if inventory.object_count != object_ids.len() as u64 {
            continue;
        }
        let pack = operation.pack_of_exact_objects(inventory.pack_id, object_ids);
        let Some(expected_checksum) = pack.await? else {
            continue;
        };
        operation
            .charge(BudgetDimension::LogicalObjects, inventory.object_count)
            .await?;
        if inventory.pack_size > operation.max_response_bytes() {
            return Err(Error::LimitExceeded {
                limit: "pack response bytes",
                actual: inventory.pack_size,
                maximum: operation.max_response_bytes(),
            });
        }

        let space = operation
            .state()
            .response_space(inventory.pack_size, cancellation)
            .await?;
        let started = Instant::now();
        let file = space.file().map_err(io_error)?;
        let path = file.path().to_owned();
        let progress = watch::Sender::new(false);
        if inventory.pack_size > STREAMED_PART_BYTES
            && let Some(follow) = follower.take()
        {
            follow(GrowingPack::open(&file, &space, &progress)?);
        }
        let written = AtomicU64::new(0);
        let grown = |bytes| {
            // The file grows by one buffer at a time, and whoever reads along looks at it
            // after each call.
            let buffers = |bytes| bytes / PACK_FILE_BUFFER_BYTES as u64;
            let before = written.fetch_add(bytes, Ordering::Relaxed);
            if buffers(before + bytes) > buffers(before) {
                progress.send_replace(false);
            }
        };
        let download = operation.download_pack_to_path(
            inventory.pack_id,
            inventory.pack_size,
            file.path(),
            Some(&grown),
        );
        let verified_identity = download.await?;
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
        progress.send_replace(true);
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
            space,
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

/// Write a pack of `object_ids`, which are unique and make up `selected`.
///
/// Stored entries go into the pack as they are, in the order of their packs. A delta
/// names its base by ID, so it can come before it, unless [`DeltaOrder`] forbids that. Only
/// a delta whose base the client neither gets nor has becomes a whole object, unless
/// [`relate`] finds it another base.
async fn copy_packed_entries(
    operation: &crate::OperationContext,
    object_ids: &[ObjectId],
    selected: &HashSet<ObjectId>,
    mut thin_bases: ThinBases<'_>,
    versions: &[VersionPair],
    follower: Option<PackFollower<'_>>,
    cancellation: &CancellationToken,
) -> Result<GeneratedPack> {
    let started = Instant::now();
    let object_count = u32::try_from(object_ids.len()).map_err(|_| Error::LimitExceeded {
        limit: "pack object count",
        actual: object_ids.len() as u64,
        maximum: u32::MAX as u64,
    })?;
    let runtime = operation.runtime();
    let largest = (runtime.resident.maximum() / GENERATION_PART_SHARE) as u64;
    let plan = plan_packed_entries(operation, object_ids, cancellation).await?;
    let mut parts = generation_parts(&plan, largest).collect::<Vec<_>>();
    // What builds on the objects of a part is known only if there is no other one.
    let versions = if parts.len() == 1 { versions } else { &[] };
    if versions.is_empty() {
        parts = generation_parts(&plan, largest.min(STREAMED_PART_BYTES)).collect();
    }
    // Take the space of all parts in one step. Two large responses that each held only
    // a part of theirs would wait for each other.
    let copies = plan
        .iter()
        .map(|(_, locator)| longest_copy(locator.location.entry_len));
    let expected = copies.fold(PACK_FRAME_BYTES, u64::saturating_add);
    let space = operation.state().response_space(expected, cancellation);
    let space = space.await?;
    let mut follower = follower.filter(|_| expected > STREAMED_PART_BYTES);
    let mut writer = PackWriter::new(object_count, operation.max_response_bytes(), space)?;
    let mut stats = PackAssemblyStats::default();
    let mut chains = DeltaChains::default();
    let mut order = (!thin_bases.is_empty()).then(DeltaOrder::default);
    let (queue, mut queued) = mpsc::channel(PARTS_AHEAD);
    let read = operation.read_packed_parts(&parts, queue);
    let write = async {
        while let Some((entries, _packed_room)) = queued.recv().await {
            // Ask about the bases of a whole part at once, since each question reads pages.
            let bases = entries.iter().filter_map(|entry| entry.base_oid);
            thin_bases
                .learn(bases.filter(|base| !selected.contains(base)), cancellation)
                .await?;
            // What each entry builds on if it stays a delta.
            let held = &thin_bases.held;
            let mut bases = entries
                .iter()
                .map(|entry| kept_base(entry, selected, held, &mut chains))
                .collect::<Vec<_>>();
            let mut entries = Arc::new(entries);
            let related = relate(operation, &entries, &bases, versions, largest, cancellation);
            let mut related = related.await?;
            for (entry, base) in entries.iter().zip(&mut bases) {
                *base = related.get(&entry.oid).map(|delta| delta.base).or(*base);
            }
            if let Some(order) = &mut order {
                let oids = entries.iter().map(|entry| entry.oid).collect::<Vec<_>>();
                let order = order.arrange(&oids, &mut bases, selected);
                entries = Arc::new(order.iter().map(|at| entries[*at].clone()).collect());
                bases = order.iter().map(|at| bases[*at]).collect();
            }
            let materialize = entries
                .iter()
                .zip(&bases)
                .map(|(entry, base)| entry.base_oid.is_some() && base.is_none())
                .collect::<Vec<_>>();
            // A small delta can expand to a large object, so packed part bytes
            // cannot bound materialization. Write each slice before expanding the
            // next; every call sees the whole part for in-part delta bases.
            let mut start = 0;
            for slice in materialization_slices(&entries, &materialize, largest)? {
                let room = &runtime.expanded_room;
                let _expanded_room = room.take(slice.bytes, cancellation).await?;
                let range = start..slice.end;
                start = slice.end;
                let deltas = range.clone().filter(|at| bases[*at].is_some());
                let deltas = deltas.filter_map(|at| related.remove_entry(&entries[at].oid));
                let deltas = deltas.map(|(oid, delta)| (oid, Replacement::Delta(delta.entry)));
                let mut replaced = deltas.collect::<HashMap<_, _>>();
                if !slice.oids.is_empty() {
                    let objects =
                        operation.materialize_packed_entries(entries.to_vec(), &slice.oids);
                    let objects = objects.await?.into_iter();
                    replaced
                        .extend(objects.map(|object| (object.oid, Replacement::Object(object))));
                }
                let bytes = writer
                    .reserve(&entries[range.clone()], &replaced, cancellation)
                    .await?;
                let (entries, cancelled) = (Arc::clone(&entries), cancellation.clone());
                let write = move || writer.write_entries(&entries[range], replaced, &cancelled);
                let written = runtime.run_sized(bytes, cancellation, write).await?;
                writer = written.0;
                stats.add(written.1);
            }
            if let Some(follow) = follower.take() {
                let (file, space) = (&writer.file, &writer.space);
                follow(GrowingPack::open(file, space, &writer.progress)?);
            }
        }
        Ok(writer)
    };
    let ((), writer) = try_join(read, write).await?;

    let (bytes, finish_cancellation) = (writer.size, cancellation.clone());
    let finish = move || writer.finish(&finish_cancellation);
    let pack = runtime.run_sized(bytes, cancellation, finish).await?;
    let size = pack.size;
    operation
        .charge(BudgetDimension::ResponseBytes, size)
        .await?;
    tracing::info!(
        target: "crab_remote_git::telemetry",
        telemetry_event = "pack_generation",
        strategy = "packed_entries",
        object_count,
        copied_entries = stats.copied_entries,
        converted_deltas = stats.converted_deltas,
        related_entries = stats.related_entries,
        materialized_entries = stats.materialized_entries,
        thin_bases = thin_bases.held.len(),
        source_bytes = stats.source_bytes,
        response_bytes = size,
        pack_generation_ms = started.elapsed().as_millis() as u64,
        "remote Git response pack generated"
    );
    Ok(pack)
}

/// Locate every object and return them in the order of their packs.
///
/// Parts in another order would read overlapping ranges of a pack again and again.
async fn plan_packed_entries(
    operation: &crate::OperationContext,
    object_ids: &[ObjectId],
    cancellation: &CancellationToken,
) -> Result<Vec<(ObjectId, GitObjectLocator)>> {
    // An empty repository has no locators, but can still answer with an empty pack.
    if object_ids.is_empty() {
        return Ok(Vec::new());
    }
    let locators = operation.lookup_packed_entry_locators(object_ids).await?;
    let mut entries = object_ids.iter().copied().zip(locators).collect::<Vec<_>>();
    let bytes = size_of_val(entries.as_slice()) as u64;
    let sort = move || {
        entries
            .sort_unstable_by_key(|(_, locator)| (locator.pack_id, locator.location.pack_offset));
        Ok(entries)
    };
    operation
        .runtime()
        .run_sized(bytes, cancellation, sort)
        .await
}

/// Split pack-ordered entries into parts of at most `part_bytes` packed bytes and
/// [`GENERATION_PART_OBJECTS`] entries.
///
/// Gaps that a range reads between two entries count too. An entry larger than
/// `part_bytes` forms its own part; per-entry reader limits, not the part size,
/// decide whether it is admissible.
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
        let mut last = None;
        let longest = &rest[..rest.len().min(GENERATION_PART_OBJECTS)];
        let end = longest
            .iter()
            .position(|(_, locator)| {
                let gap = last.map_or(0, |last| crate::reader::coalesced_gap(last, locator));
                last = Some(locator);
                bytes = bytes.saturating_add(gap.saturating_add(locator.location.entry_len));
                bytes > part_bytes
            })
            .map_or(longest.len(), |end| end.max(1));
        let (part, tail) = rest.split_at(end);
        rest = tail;
        Some(part)
    })
}

/// Most bytes that a stored entry takes in a response, where a delta names its base by ID.
const fn longest_copy(entry_len: u64) -> u64 {
    entry_len.saturating_add(20)
}

/// Entries of a part that are written together.
#[derive(Debug, Default, PartialEq, Eq)]
struct Slice {
    /// Position after the last entry.
    end: usize,
    /// Objects to materialize.
    oids: Vec<ObjectId>,
    /// Size of these objects with their immediate delta bases. Resolving a longer
    /// chain holds two of its objects at a time.
    bytes: u64,
}

/// Split one ordered part into write slices whose materialized objects and
/// their immediate delta bases fit `slice_bytes`.
///
/// One object larger than `slice_bytes` forms its own slice; per-object reader
/// limits decide whether it is admissible.
fn materialization_slices(
    entries: &[crate::reader::RemoteGitPackedEntry],
    materialize: &[bool],
    slice_bytes: u64,
) -> Result<Vec<Slice>> {
    let mut inflate = gix_features::zlib::Inflate::default();
    let mut slices = Vec::new();
    let mut slice = Slice::default();
    for (index, (entry, materialize)) in entries.iter().zip(materialize).enumerate() {
        if !*materialize {
            continue;
        }
        let cost = crate::reader::materialized_bytes(entry, &mut inflate)?;
        if !slice.oids.is_empty() && slice.bytes.saturating_add(cost) > slice_bytes {
            slice.end = index;
            slices.push(std::mem::take(&mut slice));
        }
        slice.bytes = slice.bytes.saturating_add(cost);
        slice.oids.push(entry.oid);
    }
    slice.end = entries.len();
    slices.push(slice);
    Ok(slices)
}

/// The base of a stored delta that the client can resolve.
///
/// Call this once for each entry. `chains` holds the deltas that stay.
fn kept_base(
    entry: &crate::reader::RemoteGitPackedEntry,
    selected: &HashSet<ObjectId>,
    thin_bases: &HashSet<ObjectId>,
    chains: &mut DeltaChains,
) -> Option<ObjectId> {
    entry.base_oid.filter(|base| {
        if selected.contains(base) {
            // Copies from different packs can build on each other in a circle,
            // although each chain is sound in its own pack.
            chains.link(entry.oid, *base)
        } else {
            thin_bases.contains(base)
        }
    })
}

/// What the deltas of one response build on.
#[derive(Default)]
struct DeltaChains {
    /// For each delta an object that it builds on, not always the direct one.
    below: HashMap<ObjectId, ObjectId>,
}

impl DeltaChains {
    /// Let the delta `oid` build on `base`, unless `base` builds on `oid` already.
    ///
    /// Call this once for each delta.
    fn link(&mut self, oid: ObjectId, base: ObjectId) -> bool {
        // So far nothing is known below `oid`, so a chain through it ends there.
        let is_new = self.end(base) != oid;
        if is_new {
            self.below.insert(oid, base);
        }
        is_new
    }

    /// Follow a chain as far as it is known.
    fn end(&mut self, start: ObjectId) -> ObjectId {
        let mut end = start;
        while let Some(below) = self.below.get(&end) {
            end = *below;
        }
        // The next walk from any of these objects takes one step.
        let mut oid = start;
        while oid != end {
            let below = self.below.insert(oid, end);
            oid = below.unwrap_or(end);
        }
        end
    }
}

/// What a pack gets in place of a stored entry.
enum Replacement {
    Object(RemoteGitObject),
    /// An entry that names another base.
    Delta(Bytes),
}

#[derive(Debug, Clone, Copy, Default)]
struct PackAssemblyStats {
    copied_entries: u64,
    converted_deltas: u64,
    related_entries: u64,
    materialized_entries: u64,
    source_bytes: u64,
}

impl PackAssemblyStats {
    fn add(&mut self, other: Self) {
        self.copied_entries = self.copied_entries.saturating_add(other.copied_entries);
        self.converted_deltas = self.converted_deltas.saturating_add(other.converted_deltas);
        self.related_entries = self.related_entries.saturating_add(other.related_entries);
        self.materialized_entries = self
            .materialized_entries
            .saturating_add(other.materialized_entries);
        self.source_bytes = self.source_bytes.saturating_add(other.source_bytes);
    }
}

struct PackWriter {
    file: NamedTempFile,
    space: ResponseSpace,
    /// Tells whoever sends the file already that it has grown.
    progress: watch::Sender<bool>,
    size: u64,
    hash: Sha1,
    content_hash: blake3::Hasher,
    object_count: u32,
    max_bytes: u64,
}

impl PackWriter {
    fn new(object_count: u32, max_bytes: u64, space: ResponseSpace) -> Result<Self> {
        if max_bytes < 20 {
            return Err(Error::LimitExceeded {
                limit: "pack response bytes",
                actual: 20,
                maximum: max_bytes,
            });
        }
        let mut file = space.file().map_err(io_error)?;
        let mut hash = Sha1::new();
        let mut content_hash = blake3::Hasher::new();
        let size = {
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
            sink.written
        };
        Ok(Self {
            file,
            space,
            progress: watch::Sender::new(false),
            size,
            hash,
            content_hash,
            object_count,
            max_bytes,
        })
    }

    /// Hold the disk space that writing `entries` needs at most, and return its size.
    async fn reserve(
        &self,
        entries: &[crate::reader::RemoteGitPackedEntry],
        replaced: &HashMap<ObjectId, Replacement>,
        cancellation: &CancellationToken,
    ) -> Result<u64> {
        let written = |entry: &crate::reader::RemoteGitPackedEntry| {
            match replaced.get(&entry.oid) {
                // Beside its data, an object has a header and what zlib adds to data that
                // it can't compress.
                Some(Replacement::Object(object)) => {
                    let data = object.data.len() as u64;
                    data + data / 1024 + 64
                }
                Some(Replacement::Delta(delta)) => delta.len() as u64,
                None => longest_copy(entry.bytes.len() as u64),
            }
        };
        let added = entries.iter().map(written).sum::<u64>();
        self.space
            .grow_to(self.size + added + 20, cancellation)
            .await?;
        Ok(added)
    }

    fn write_entries(
        mut self,
        entries: &[crate::reader::RemoteGitPackedEntry],
        mut replaced: HashMap<ObjectId, Replacement>,
        cancellation: &CancellationToken,
    ) -> Result<(Self, PackAssemblyStats)> {
        // Batch small entries below the hash and response-size checks.
        let mut output = io::BufWriter::with_capacity(256 * 1024, self.file.as_file_mut());
        let mut sink = HashingWriter {
            file: &mut output,
            hash: &mut self.hash,
            content_hash: &mut self.content_hash,
            written: self.size,
            max_bytes: Some(self.max_bytes - 20),
        };
        let mut stats = PackAssemblyStats::default();
        for entry in entries {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            stats.source_bytes = stats.source_bytes.saturating_add(entry.bytes.len() as u64);
            let result = match replaced.remove(&entry.oid) {
                Some(Replacement::Object(object)) => {
                    stats.materialized_entries = stats.materialized_entries.saturating_add(1);
                    write_object(&mut sink, &object)
                }
                Some(Replacement::Delta(delta)) => {
                    stats.related_entries = stats.related_entries.saturating_add(1);
                    sink.write_all(&delta)
                }
                None => match (entry.header, entry.base_oid) {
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
                },
            };
            result.map_err(|error| map_pack_write_error(error, self.max_bytes))?;
        }
        if !replaced.is_empty() {
            return Err(Error::InternalInvariant {
                invariant: "pack assembler did not consume every replacement",
            });
        }
        self.size = sink.written;
        output.flush().map_err(io_error)?;
        drop(output);
        self.progress.send_replace(false);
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
        self.space.shrink_to(size);
        let pack = GeneratedPack {
            file: Arc::new(self.file),
            space: self.space,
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
        self.progress.send_replace(true);
        Ok(pack)
    }
}

fn write_object(out: &mut impl Write, object: &RemoteGitObject) -> io::Result<()> {
    let header = match object.kind {
        gix_object::Kind::Commit => Header::Commit,
        gix_object::Kind::Tree => Header::Tree,
        gix_object::Kind::Blob => Header::Blob,
        gix_object::Kind::Tag => Header::Tag,
    };
    write_entry(out, header, &object.data)
}

/// Write a pack entry of `data`, which is an object or a delta.
pub(crate) fn write_entry(out: &mut impl Write, header: Header, data: &[u8]) -> io::Result<()> {
    header.write_to(data.len() as u64, out)?;
    let mut encoder = ZlibEncoder::new(out, Compression::default());
    encoder.write_all(data)?;
    encoder.finish()?;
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

struct HashingWriter<'a> {
    file: &'a mut dyn Write,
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

pub(crate) fn io_error(error: io::Error) -> Error {
    Error::Metadata(crab_metadata::error::MetadataError::Io { source: error })
}

#[cfg(test)]
#[path = "pack_tests.rs"]
pub(crate) mod tests;
