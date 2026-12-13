//! Bounded-memory byte ingestion with native descriptor validation at its boundary.
//!
//! The staging schema keys chunk rows by file hash. Local files are read once
//! into a provisional staging key, then the staged rows are adopted under the
//! finalized Blake3 file hash after the read completes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::StagingArea;
use crate::index::{ExistingChunkWrite, PreparedChunkClaim, RecordingAuthorityState};
use crate::push_plan::{ExistingChunkCandidate, ExistingChunkLookup, move_prepared_xorb};
use crate::{Result, StagingError as CrabError};
use crab_xet::chunker::GearChunker;
use crab_xet::hash::MerkleHash;
use crab_xet::xorb::builder::{RunId, SerializedPayloadPool, XorbBuilder, XorbResult};
use crab_xet::xorb::format::{Chunk, ChunkPlacement};

type PreparedXorbWriteHook = Arc<dyn Fn(&Path) -> Result<()> + Send + Sync>;

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(CrabError::Cancelled);
    }
    Ok(())
}

/// File read buffer size for both streaming passes.
pub const READ_BUF_SIZE: usize = 1024 * 1024;

/// Maximum CDC chunks held before flushing a staging batch.
///
/// Default chunks target 64 KiB and are capped at 128 KiB. The byte cap keeps
/// peak memory near the previous worst case, while the larger chunk cap lets
/// typical data batch closer to 64 MiB before touching the staging index.
pub const STAGE_BATCH_CHUNKS: usize = 1024;
pub const STAGE_BATCH_TARGET_BYTES: u64 = 64 * 1024 * 1024;
const DIRECT_XORB_STAGE_BATCH_TARGET_BYTES: u64 = 64 * 1024 * 1024;

/// Optional progress counters updated while streaming a file.
#[derive(Clone, Default)]
pub struct StreamStageProgress {
    /// Bytes read while hashing the file.
    pub bytes_done: Option<Arc<AtomicU64>>,
    /// Bytes read while CDC chunking and staging the file.
    pub chunk_bytes_done: Option<Arc<AtomicU64>>,
    /// CDC chunks emitted while streaming the file.
    pub chunks_done: Option<Arc<AtomicU64>>,
    /// Optional add-time xorb builder used by local `crab add` fast paths.
    pub xorb_builder: Option<StreamStageXorbBuilder>,
    /// Optional generation-pinned remote classifier shared by add workers.
    pub existing_lookup: Option<Arc<dyn ExistingChunkLookup>>,
}

/// Factory for per-file add-time xorb builders.
#[derive(Clone)]
pub struct StreamStageXorbBuilder {
    build: Arc<dyn Fn() -> XorbBuilder + Send + Sync>,
    admission: Arc<Semaphore>,
    materialization: Arc<Semaphore>,
    promotion: Arc<Semaphore>,
    serialized_payload_pool: SerializedPayloadPool,
    coordination: Option<Arc<PreparedAuthorityCoordination>>,
}

struct PreparedAuthorityCoordination {
    preparation_id: crate::AddPreparationId,
    changed: Notify,
    failed: AtomicBool,
}

impl StreamStageXorbBuilder {
    pub fn new<F>(max_in_flight: usize, build: F) -> Self
    where
        F: Fn() -> XorbBuilder + Send + Sync + 'static,
    {
        let max_in_flight = max_in_flight.max(1);
        Self {
            build: Arc::new(build),
            admission: Arc::new(Semaphore::new(max_in_flight)),
            materialization: Arc::new(Semaphore::new(1)),
            promotion: Arc::new(Semaphore::new(1)),
            serialized_payload_pool: SerializedPayloadPool::new(1),
            coordination: None,
        }
    }

    #[must_use]
    pub fn bind_preparation(mut self, preparation_id: crate::AddPreparationId) -> Self {
        self.coordination = Some(Arc::new(PreparedAuthorityCoordination {
            preparation_id,
            changed: Notify::new(),
            failed: AtomicBool::new(false),
        }));
        self
    }

    #[must_use]
    pub fn preparation_id(&self) -> Option<&crate::AddPreparationId> {
        self.coordination
            .as_ref()
            .map(|coordination| &coordination.preparation_id)
    }

    pub fn fail_preparation(&self) {
        if let Some(coordination) = &self.coordination {
            coordination.failed.store(true, Relaxed);
            coordination.changed.notify_waiters();
        }
    }

    fn authority_changed(&self) {
        if let Some(coordination) = &self.coordination {
            coordination.changed.notify_waiters();
        }
    }

    async fn wait_for_recording_authority(
        &self,
        staging: &StagingArea,
        batch_id: &crate::StagingBatchId,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Some(coordination) = &self.coordination else {
            return Ok(());
        };
        loop {
            let changed = coordination.changed.notified();
            match staging.recording_authority_state(batch_id)? {
                RecordingAuthorityState::Complete => return Ok(()),
                RecordingAuthorityState::Missing => {
                    return Err(CrabError::StagingCorrupt(format!(
                        "direct add batch {} has no complete prepared, segment, or remote authority",
                        batch_id.as_str()
                    )));
                }
                RecordingAuthorityState::Pending => {}
            }
            if coordination.failed.load(Relaxed) {
                return Err(CrabError::Internal(
                    "another file failed while resolving preparation-wide chunk ownership"
                        .to_owned(),
                ));
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                () = changed => {}
            }
        }
    }

    async fn build(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(OwnedSemaphorePermit, XorbBuilder)> {
        let admission = Arc::clone(&self.admission);
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            permit = admission.acquire_owned() => permit.map_err(|_| {
                CrabError::Internal("stream xorb builder admission closed".to_owned())
            })?,
        };
        let builder =
            (self.build)().with_serialized_payload_pool(self.serialized_payload_pool.clone());
        Ok((permit, builder))
    }

    async fn acquire_materialization(
        &self,
        cancel: &CancellationToken,
    ) -> Result<OwnedSemaphorePermit> {
        let materialization = Arc::clone(&self.materialization);
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(CrabError::Cancelled),
            permit = materialization.acquire_owned() => permit.map_err(|_| {
                CrabError::Internal("stream xorb materialization admission closed".to_owned())
            }),
        }
    }

    async fn acquire_promotion(&self) -> Result<OwnedSemaphorePermit> {
        Arc::clone(&self.promotion)
            .acquire_owned()
            .await
            .map_err(|_| CrabError::Internal("stream xorb promotion admission closed".to_owned()))
    }

    #[cfg(test)]
    fn available_permits(&self) -> usize {
        self.admission.available_permits()
    }

    #[cfg(test)]
    fn available_materialization_permits(&self) -> usize {
        self.materialization.available_permits()
    }
}

/// Prepared xorb produced from the verified streaming pass.
#[derive(Debug)]
pub struct StreamStagePreparedXorb {
    pub hash: MerkleHash,
    pub payload_hash: String,
    pub bytes: u64,
    pub payload_path: PathBuf,
    pub placements: Vec<ChunkPlacement>,
}

struct StreamPreparedXorbRequest {
    permit: OwnedSemaphorePermit,
    sequence: usize,
    result: XorbResult,
}

struct StreamPreparedXorbWriter {
    sender: Option<mpsc::Sender<StreamPreparedXorbRequest>>,
    task: tokio::task::JoinHandle<Result<PreparedXorbWriteResult>>,
    next_sequence: usize,
    factory: StreamStageXorbBuilder,
}

struct PreparedXorbWriteResult {
    xorbs: Vec<StreamStagePreparedXorb>,
    duration: Duration,
}

impl StreamPreparedXorbWriter {
    fn spawn(
        staging_root: PathBuf,
        file_hash: MerkleHash,
        factory: &StreamStageXorbBuilder,
        hooks: StreamStageHooks,
    ) -> Self {
        let (sender, mut receiver) = mpsc::channel::<StreamPreparedXorbRequest>(1);
        let serialized_payload_pool = factory.serialized_payload_pool.clone();
        let task = tokio::spawn(async move {
            let mut prepared_xorbs = Vec::new();
            let mut duration = Duration::ZERO;
            while let Some(request) = receiver.recv().await {
                let StreamPreparedXorbRequest {
                    permit,
                    sequence,
                    result,
                } = request;
                let write_start = Instant::now();
                let write_result = stream_prepared_xorb(
                    &staging_root,
                    &file_hash,
                    sequence,
                    result,
                    hooks.before_prepared_xorb_write.as_ref(),
                )
                .await;
                duration = duration.saturating_add(write_start.elapsed());
                // Keep admission through pool return so the next rollover reuses
                // this allocation instead of briefly overlapping it.
                match write_result {
                    Ok((prepared, serialized)) => {
                        serialized_payload_pool.recycle_serialized_bytes(serialized);
                        drop(permit);
                        prepared_xorbs.push(prepared);
                    }
                    Err(error) => {
                        drop(permit);
                        return Err(error);
                    }
                }
            }
            Ok(PreparedXorbWriteResult {
                xorbs: prepared_xorbs,
                duration,
            })
        });
        Self {
            sender: Some(sender),
            task,
            next_sequence: 0,
            factory: factory.clone(),
        }
    }

    async fn submit_reserved(
        &mut self,
        result: XorbResult,
        permit: OwnedSemaphorePermit,
    ) -> Result<()> {
        let request = Self::reserved_request(&mut self.next_sequence, result, permit)?;
        let sender = self.sender.as_ref().ok_or_else(|| {
            CrabError::Internal("stream prepared xorb writer already finished".to_owned())
        })?;
        sender.send(request).await.map_err(|_| {
            CrabError::Internal(
                "stream prepared xorb writer stopped before accepting work".to_owned(),
            )
        })
    }

    fn submit_reserved_blocking(
        sender: &mpsc::Sender<StreamPreparedXorbRequest>,
        next_sequence: &mut usize,
        result: XorbResult,
        permit: OwnedSemaphorePermit,
    ) -> Result<()> {
        let request = Self::reserved_request(next_sequence, result, permit)?;
        // This path is confined to the packer's spawn_blocking task; Tokio
        // rejects blocking_send from an asynchronous execution context.
        sender.blocking_send(request).map_err(|_| {
            CrabError::Internal(
                "stream prepared xorb writer stopped before accepting work".to_owned(),
            )
        })
    }

    fn reserved_request(
        next_sequence: &mut usize,
        result: XorbResult,
        permit: OwnedSemaphorePermit,
    ) -> Result<StreamPreparedXorbRequest> {
        let sequence = *next_sequence;
        *next_sequence = next_sequence.checked_add(1).ok_or_else(|| {
            CrabError::Internal("stream prepared xorb sequence overflow".to_owned())
        })?;
        Ok(StreamPreparedXorbRequest {
            permit,
            sequence,
            result,
        })
    }

    async fn finish(mut self) -> Result<PreparedXorbWriteResult> {
        self.sender.take();
        self.task
            .await
            .map_err(|error| CrabError::Internal(format!("prepared xorb writer failed: {error}")))?
    }
}

/// Result of streaming and staging one local file.
#[derive(Debug)]
pub struct StreamStageResult {
    pub batch_id: crate::StagingBatchId,
    pub abs_path: PathBuf,
    pub file_hash: [u8; 32],
    pub size: u64,
    pub chunks: usize,
    pub recipe: crate::recipe::FileRecipe,
    pub prepared_xorbs: Vec<StreamStagePreparedXorb>,
    pub index_stat: Option<VerifiedIndexStat>,
    pub timings: StreamStageTimings,
    pub duration_ms: u64,
}

/// Cumulative worker time spent in the expensive add preparation phases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamStageTimings {
    /// Cumulative time spent finding CDC boundaries in worker tasks.
    pub chunking_duration_ms: u64,
    /// Cumulative time spent consulting the bucket-global remote index.
    pub remote_lookup_duration_ms: u64,
    /// Cumulative time spent packing and finalizing compressed xorbs.
    pub compression_duration_ms: u64,
    /// Cumulative time spent materializing and installing prepared payloads.
    pub payload_write_duration_ms: u64,
}

#[derive(Default)]
struct StreamStageTimingAccumulator {
    chunking: Duration,
    remote_lookup: Duration,
    compression: Duration,
    payload_write: Duration,
}

impl StreamStageTimingAccumulator {
    fn finish(self) -> StreamStageTimings {
        StreamStageTimings {
            chunking_duration_ms: duration_ms(self.chunking),
            remote_lookup_duration_ms: duration_ms(self.remote_lookup),
            compression_duration_ms: duration_ms(self.compression),
            payload_write_duration_ms: duration_ms(self.payload_write),
        }
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Git-index stat fields captured while the staged bytes were verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedIndexStat {
    pub stat: gix_index::entry::Stat,
    pub len: u64,
}

/// Whole-file hash and stat captured by one descriptor-safe verified read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedFileHash {
    pub hash: [u8; 32],
    pub size: u64,
    pub index_stat: VerifiedIndexStat,
}

impl VerifiedIndexStat {
    pub fn from_path_no_follow(path: &Path) -> Option<Self> {
        Self::from_metadata(&gix_index::fs::Metadata::from_path_no_follow(path).ok()?).ok()
    }

    pub fn from_file(file: &std::fs::File) -> Option<Self> {
        Self::from_metadata(&gix_index::fs::Metadata::from_file(file).ok()?).ok()
    }

    /// Capture stat fields exactly as Git records them in its index.
    ///
    /// Returns an error when a file time cannot be represented in the index.
    pub fn from_metadata(
        metadata: &gix_index::fs::Metadata,
    ) -> std::result::Result<Self, std::time::SystemTimeError> {
        let mut stat = gix_index::entry::Stat::from_fs(metadata)?;
        stat.size = git_index_size(metadata.len());
        Ok(Self {
            stat,
            len: metadata.len(),
        })
    }
}

/// Git's 32-bit index size field for a file of `len` bytes.
///
/// Git keeps the low 32 bits, except that a non-zero multiple of 4 GiB is
/// stored as 0x80000000 (`munge_st_size`): zero marks a racily clean entry,
/// so a truncated size makes every status re-run the file's clean filter.
fn git_index_size(len: u64) -> u32 {
    match len as u32 {
        0 if len != 0 => 0x8000_0000,
        size => size,
    }
}

async fn open_regular_file_no_follow(path: &Path) -> Result<std::fs::File> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || open_regular_file_no_follow_sync(&path))
        .await
        .map_err(|error| CrabError::Internal(format!("no-follow open task failed: {error}")))?
}

#[cfg(windows)]
fn open_regular_file_no_follow_sync(path: &Path) -> Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    // Inspect and read through one no-follow handle. A path-only check followed
    // by File::open would allow a reparse point to replace the checked file.
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path).map_err(CrabError::Io)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(CrabError::Configuration {
            key: path.display().to_string(),
            origin: "staging refuses reparse points".to_owned(),
        });
    }
    if !metadata.file_type().is_file() {
        return Err(CrabError::Configuration {
            key: path.display().to_string(),
            origin: "staging requires a regular file".to_owned(),
        });
    }
    Ok(file)
}

#[cfg(not(windows))]
fn open_regular_file_no_follow_sync(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    if path.symlink_metadata()?.file_type().is_symlink() {
        return Err(CrabError::Configuration {
            key: path.display().to_string(),
            origin: "staging refuses symbolic links".to_owned(),
        });
    }

    let file = options.open(path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return CrabError::Configuration {
                key: path.display().to_string(),
                origin: "staging refuses symbolic links".to_owned(),
            };
        }
        CrabError::Io(error)
    })?;
    if !file.metadata()?.file_type().is_file() {
        return Err(CrabError::Configuration {
            key: path.display().to_string(),
            origin: "staging requires a regular file".to_owned(),
        });
    }
    Ok(file)
}

/// Stream a local file into the staging area with bounded memory.
pub async fn stage_file_streaming(
    abs_path: &Path,
    repo_root: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
) -> Result<StreamStageResult> {
    stage_file_streaming_inner(
        abs_path,
        repo_root,
        None,
        None,
        staging,
        progress,
        cancel,
        StreamStageHooks::default(),
    )
    .await
}

/// Stream a local file into staging while recording a caller-provided repo path.
pub async fn stage_file_streaming_as(
    abs_path: &Path,
    repo_root: &Path,
    repo_path: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
) -> Result<StreamStageResult> {
    stage_file_streaming_inner(
        abs_path,
        repo_root,
        Some(repo_path),
        None,
        staging,
        progress,
        cancel,
        StreamStageHooks::default(),
    )
    .await
}

/// Stream an already-open regular file into staging under an explicit repository path.
///
/// The descriptor must permit reads and refer to `abs_path`. This avoids reopening
/// caller-owned temporary files while retaining the same path/descriptor validation.
pub async fn stage_file_streaming_from_descriptor_as(
    mut descriptor: std::fs::File,
    abs_path: &Path,
    repo_root: &Path,
    repo_path: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
) -> Result<StreamStageResult> {
    use std::io::{Seek as _, SeekFrom};

    descriptor.seek(SeekFrom::Start(0))?;
    stage_file_streaming_inner(
        abs_path,
        repo_root,
        Some(repo_path),
        Some(descriptor),
        staging,
        progress,
        cancel,
        StreamStageHooks::default(),
    )
    .await
}

#[derive(Clone, Default)]
struct StreamStageHooks {
    after_batch_flush: Option<Arc<dyn Fn() + Send + Sync>>,
    before_prepared_xorb_write: Option<PreparedXorbWriteHook>,
    before_prepared_xorb_promote: Option<PreparedXorbWriteHook>,
}

#[cfg(test)]
async fn stage_file_streaming_with_hooks(
    abs_path: &Path,
    repo_root: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
    hooks: StreamStageHooks,
) -> Result<StreamStageResult> {
    stage_file_streaming_inner(
        abs_path, repo_root, None, None, staging, progress, cancel, hooks,
    )
    .await
}

async fn stage_file_streaming_inner(
    abs_path: &Path,
    repo_root: &Path,
    repo_path: Option<&Path>,
    descriptor: Option<std::fs::File>,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
    hooks: StreamStageHooks,
) -> Result<StreamStageResult> {
    let start = Instant::now();
    let rel_path = repo_path.map_or_else(
        || {
            abs_path
                .strip_prefix(repo_root)
                .unwrap_or(abs_path)
                .to_path_buf()
        },
        Path::to_path_buf,
    );
    let descriptor = match descriptor {
        Some(descriptor) => descriptor,
        None => open_regular_file_no_follow(abs_path)
            .await
            .map_err(|error| with_path(abs_path, error))?,
    };
    let before_stream_stat =
        VerifiedIndexStat::from_file(&descriptor).ok_or_else(|| CrabError::Configuration {
            key: abs_path.display().to_string(),
            origin: "staging could not capture descriptor identity".to_owned(),
        })?;
    if VerifiedIndexStat::from_path_no_follow(abs_path) != Some(before_stream_stat) {
        return Err(CrabError::FileChangedDuringStaging {
            path: abs_path.display().to_string(),
            first_hash: "unread".to_owned(),
            second_hash: "unread".to_owned(),
            first_size: before_stream_stat.len,
            second_size: VerifiedIndexStat::from_path_no_follow(abs_path).map_or(0, |s| s.len),
        });
    }
    let mut read_file = tokio::fs::File::from_std(descriptor.try_clone()?);
    let result = stage_reader_inner(
        &mut read_file,
        abs_path,
        &rel_path,
        staging,
        progress,
        cancel,
        hooks,
        |file_hash, size| {
            let after_descriptor_stat = VerifiedIndexStat::from_file(&descriptor);
            let after_path_stat = VerifiedIndexStat::from_path_no_follow(abs_path);
            if after_descriptor_stat != Some(before_stream_stat)
                || after_path_stat != after_descriptor_stat
            {
                return Err(CrabError::FileChangedDuringStaging {
                    path: abs_path.display().to_string(),
                    first_hash: file_hash.hex(),
                    second_hash: "unread".to_owned(),
                    first_size: size,
                    second_size: after_path_stat.map_or(0, |stat| stat.len),
                });
            }
            Ok(after_descriptor_stat.filter(|stat| stat.len == size))
        },
    )
    .await;
    match result {
        Ok(mut result) => {
            result.duration_ms = start.elapsed().as_millis() as u64;
            Ok(result)
        }
        Err(CrabError::FileChangedDuringStaging {
            first_hash,
            first_size,
            ..
        }) => {
            let second = stream_hash_file(abs_path, None, cancel)
                .await
                .map_err(|error| with_path(abs_path, error))?;
            Err(CrabError::FileChangedDuringStaging {
                path: abs_path.display().to_string(),
                first_hash,
                second_hash: MerkleHash::from(second.hash).hex(),
                first_size,
                second_size: second.size,
            })
        }
        Err(error) => Err(error),
    }
}

/// Stage supplied bytes without opening, seeking or trusting a source path.
///
/// `path` identifies the recipe lease only. The returned version has durable
/// payloads and an open batch; the caller owns publication or rollback.
/// `abs_path` preserves this logical identity and `index_stat` is always absent.
/// Cancellation must use the token while awaiting the operation so cleanup runs.
pub async fn stage_reader_streaming<R: AsyncRead + Unpin>(
    reader: &mut R,
    path: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
) -> Result<StreamStageResult> {
    stage_reader_inner(
        reader,
        path,
        path,
        staging,
        progress,
        cancel,
        StreamStageHooks::default(),
        |_, _| Ok(None),
    )
    .await
}

async fn stage_reader_inner<R: AsyncRead + Unpin>(
    reader: &mut R,
    abs_path: &Path,
    rel_path: &Path,
    staging: &StagingArea,
    progress: StreamStageProgress,
    cancel: &CancellationToken,
    hooks: StreamStageHooks,
    validate: impl FnOnce(MerkleHash, u64) -> Result<Option<VerifiedIndexStat>>,
) -> Result<StreamStageResult> {
    let start = Instant::now();
    let batch_id = staging.create_batch()?;
    let mut xorb_builder = progress.xorb_builder.clone();
    let owned_preparation = if let Some(builder) = xorb_builder.as_mut()
        && builder.preparation_id().is_none()
    {
        let preparation_id = staging.create_add_preparation()?;
        *builder = builder.clone().bind_preparation(preparation_id.clone());
        Some(preparation_id)
    } else {
        None
    };
    if let Some(preparation_id) = xorb_builder
        .as_ref()
        .and_then(StreamStageXorbBuilder::preparation_id)
        && let Err(error) = staging.attach_add_preparation_batch(preparation_id, &batch_id)
    {
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, error));
    }
    let provisional_merkle = provisional_file_hash(rel_path, &batch_id);
    let retired = staging.retire_file(&provisional_merkle)?;
    if retired.rows_deleted > 0 {
        debug!(
            file_hash = %provisional_merkle.hex(),
            rows = retired.rows_deleted,
            segments_touched = retired.segments_touched.len(),
            "retired stale provisional staging rows before streaming add"
        );
    }
    staging.unregister_file(&provisional_merkle)?;

    if xorb_builder.is_some() {
        cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
    }
    staging.pre_register_file_with_path(&provisional_merkle, 0, &rel_path.to_string_lossy())?;
    let stage_result = stream_chunk_and_stage(
        reader,
        &provisional_merkle,
        staging,
        &batch_id,
        progress.bytes_done.as_ref(),
        progress.chunk_bytes_done.as_ref(),
        progress.chunks_done.as_ref(),
        xorb_builder.as_ref(),
        progress.existing_lookup.as_deref(),
        cancel,
        &hooks,
    )
    .await;

    let mut stage_stats = match stage_result {
        Ok(stats) => stats,
        Err(err) => {
            if let Some(builder) = &xorb_builder {
                builder.fail_preparation();
            }
            if let Some(preparation_id) = &owned_preparation {
                let _ = staging.abort_add_preparation(preparation_id);
            }
            cleanup_staged_file(
                staging,
                &provisional_merkle,
                abs_path,
                "stream staging failed",
            );
            cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
            let _ = staging.rollback_batch(&batch_id);
            return Err(with_path(abs_path, err));
        }
    };

    let file_merkle = MerkleHash::from(stage_stats.file_hash);
    let recipe = match stage_stats
        .recipe_recorder
        .seal(file_merkle, stage_stats.size)
    {
        Ok(recipe) => recipe,
        Err(error) => {
            fail_stream_preparation(staging, xorb_builder.as_ref(), owned_preparation.as_ref());
            let _ = staging.rollback_batch(&batch_id);
            return Err(with_path(abs_path, error));
        }
    };
    let index_stat = match validate(file_merkle, stage_stats.size) {
        Ok(stat) => stat,
        Err(error) => {
            fail_stream_preparation(staging, xorb_builder.as_ref(), owned_preparation.as_ref());
            cleanup_staged_file(
                staging,
                &provisional_merkle,
                abs_path,
                "source validation failed",
            );
            cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
            let _ = staging.rollback_batch(&batch_id);
            return Err(with_path(abs_path, error));
        }
    };

    // A renamed or copied path can resolve entirely to proven remote chunks
    // while the same canonical recipe is still indexed locally. Its partial
    // provisional rows are redundant; comparing them with the complete
    // canonical recipe would falsely report divergent content.
    let adopt_result = if staging.has_verified_local_recipe(&recipe)? {
        staging
            .retire_file(&provisional_merkle)
            .and_then(|_| staging.unregister_file(&provisional_merkle))
            .map(|_| ())
    } else {
        staging
            .adopt_staged_file(&provisional_merkle, &file_merkle, stage_stats.size)
            .map(|_| ())
    };
    if let Err(err) = adopt_result {
        fail_stream_preparation(staging, xorb_builder.as_ref(), owned_preparation.as_ref());
        cleanup_staged_file(
            staging,
            &provisional_merkle,
            abs_path,
            "failed to adopt provisional stream staging",
        );
        cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }

    let authority_write_start = Instant::now();
    if xorb_builder.is_some()
        && let Err(err) = persist_stream_prepared_authority(
            staging,
            &batch_id,
            &mut stage_stats.prepared_xorbs,
            xorb_builder.as_ref(),
            &hooks,
        )
        .await
    {
        if let Some(builder) = &xorb_builder {
            builder.fail_preparation();
        }
        if let Some(preparation_id) = &owned_preparation {
            let _ = staging.abort_add_preparation(preparation_id);
        }
        let _ = staging.retire_file_if_unleased(&file_merkle);
        cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }
    if xorb_builder.is_some() {
        stage_stats.timings.payload_write = stage_stats
            .timings
            .payload_write
            .saturating_add(authority_write_start.elapsed());
    }
    if let Some(builder) = &xorb_builder {
        builder.authority_changed();
    }

    if let Some(builder) = &xorb_builder
        && let Err(err) = builder
            .wait_for_recording_authority(staging, &batch_id, cancel)
            .await
    {
        builder.fail_preparation();
        if let Some(preparation_id) = &owned_preparation {
            let _ = staging.abort_add_preparation(preparation_id);
        }
        let _ = staging.retire_file_if_unleased(&file_merkle);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }

    // A supplied stream cannot be reopened after its pointer is returned.
    // Flush segment authority before sealing the caller-owned version lease.
    if let Err(error) = staging.flush_pending().await {
        fail_stream_preparation(staging, xorb_builder.as_ref(), owned_preparation.as_ref());
        let _ = staging.retire_file_if_unleased(&file_merkle);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, error));
    }

    if let Err(err) = staging.record_verified_recipe_lease(&batch_id, rel_path, &recipe) {
        if let Some(builder) = &xorb_builder {
            builder.fail_preparation();
        }
        if let Some(preparation_id) = &owned_preparation {
            let _ = staging.abort_add_preparation(preparation_id);
        }
        let _ = staging.retire_file_if_unleased(&file_merkle);
        cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }

    if let Err(err) = staging.record_file_path(&file_merkle, &rel_path.to_string_lossy()) {
        fail_stream_preparation(staging, xorb_builder.as_ref(), owned_preparation.as_ref());
        cleanup_stream_prepared_xorb_dir(staging.root(), &provisional_merkle, abs_path);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }

    if let Some(preparation_id) = &owned_preparation
        && let Err(err) = staging.finalize_add_preparation(preparation_id)
    {
        let _ = staging.abort_add_preparation(preparation_id);
        let _ = staging.rollback_batch(&batch_id);
        return Err(with_path(abs_path, err));
    }

    Ok(StreamStageResult {
        batch_id,
        abs_path: abs_path.to_path_buf(),
        file_hash: stage_stats.file_hash,
        size: stage_stats.size,
        chunks: stage_stats.chunks,
        recipe,
        prepared_xorbs: stage_stats.prepared_xorbs,
        index_stat,
        timings: stage_stats.timings.finish(),
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

fn fail_stream_preparation(
    staging: &StagingArea,
    builder: Option<&StreamStageXorbBuilder>,
    owned_preparation: Option<&crate::AddPreparationId>,
) {
    if let Some(builder) = builder {
        builder.fail_preparation();
    }
    if let Some(preparation_id) = owned_preparation {
        let _ = staging.abort_add_preparation(preparation_id);
    }
}

fn cleanup_staged_file(
    staging: &StagingArea,
    file_merkle: &MerkleHash,
    path: &Path,
    reason: &'static str,
) {
    match staging.retire_file(file_merkle) {
        Ok(retired) => {
            if retired.rows_deleted > 0 {
                debug!(
                    file_hash = %file_merkle.hex(),
                    path = %path.display(),
                    rows = retired.rows_deleted,
                    segments_touched = retired.segments_touched.len(),
                    reason,
                    "retired partial staging rows after stream-stage failure"
                );
            }
        }
        Err(cleanup_err) => {
            warn!(
                file_hash = %file_merkle.hex(),
                path = %path.display(),
                error = %cleanup_err,
                reason,
                "failed to retire partial staging rows after stream-stage failure"
            );
        }
    }
    if let Err(cleanup_err) = staging.unregister_file(file_merkle) {
        warn!(
            file_hash = %file_merkle.hex(),
            path = %path.display(),
            error = %cleanup_err,
            reason,
            "failed to unregister partial staged file after stream-stage failure"
        );
    }
}

pub async fn stream_hash_file(
    path: &Path,
    bytes_done: Option<&Arc<AtomicU64>>,
    cancel: &CancellationToken,
) -> Result<VerifiedFileHash> {
    let descriptor = open_regular_file_no_follow(path).await?;
    let before = VerifiedIndexStat::from_file(&descriptor);
    if VerifiedIndexStat::from_path_no_follow(path) != before {
        return Err(CrabError::Configuration {
            key: path.display().to_string(),
            origin: "file path changed during descriptor-safe open".to_owned(),
        });
    }
    let mut file = tokio::fs::File::from_std(descriptor.try_clone()?);
    let mut buf = vec![0u8; READ_BUF_SIZE];
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;

    loop {
        check_cancelled(cancel)?;
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        if let Some(counter) = bytes_done {
            counter.fetch_add(n as u64, Relaxed);
        }
    }

    let after = VerifiedIndexStat::from_file(&descriptor);
    if before != after || VerifiedIndexStat::from_path_no_follow(path) != after {
        return Err(CrabError::FileChangedDuringStaging {
            path: path.display().to_string(),
            first_hash: MerkleHash::from(*hasher.finalize().as_bytes()).hex(),
            second_hash: "changed".to_owned(),
            first_size: total,
            second_size: after.map_or(0, |stat| stat.len),
        });
    }
    let index_stat = after.ok_or_else(|| CrabError::Configuration {
        key: path.display().to_string(),
        origin: "file stat unavailable after descriptor-safe hash".to_owned(),
    })?;
    Ok(VerifiedFileHash {
        hash: *hasher.finalize().as_bytes(),
        size: total,
        index_stat,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "streaming state is explicit to keep chunking and staging allocation-free"
)]
async fn stream_chunk_and_stage<R: AsyncRead + Unpin>(
    file: &mut R,
    file_hash: &MerkleHash,
    staging: &StagingArea,
    batch_id: &crate::StagingBatchId,
    bytes_done: Option<&Arc<AtomicU64>>,
    chunk_bytes_done: Option<&Arc<AtomicU64>>,
    chunks_done: Option<&Arc<AtomicU64>>,
    xorb_builder_factory: Option<&StreamStageXorbBuilder>,
    existing_lookup: Option<&dyn ExistingChunkLookup>,
    cancel: &CancellationToken,
    hooks: &StreamStageHooks,
) -> Result<ChunkStageStats> {
    let mut xorb_writer = xorb_builder_factory.map(|factory| {
        StreamPreparedXorbWriter::spawn(
            staging.root().to_path_buf(),
            *file_hash,
            factory,
            hooks.clone(),
        )
    });
    let stage_result = stream_chunk_and_stage_producer(
        file,
        file_hash,
        staging,
        batch_id,
        bytes_done,
        chunk_bytes_done,
        chunks_done,
        xorb_builder_factory,
        existing_lookup,
        xorb_writer.as_mut(),
        cancel,
        hooks,
    )
    .await;
    let writer_result = match xorb_writer {
        Some(writer) => writer.finish().await,
        None => Ok(PreparedXorbWriteResult {
            xorbs: Vec::new(),
            duration: Duration::ZERO,
        }),
    };

    match stage_result {
        Ok(mut stats) => {
            let writes = writer_result?;
            stats.timings.payload_write =
                stats.timings.payload_write.saturating_add(writes.duration);
            stats.prepared_xorbs = writes.xorbs;
            Ok(stats)
        }
        Err(error) => {
            if let Err(writer_error) = writer_result {
                warn!(
                    producer_error = %error,
                    "stream producer also failed after prepared xorb writer failure"
                );
                return Err(writer_error);
            }
            Err(error)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "producer state stays explicit while writer lifecycle is owned by its caller"
)]
async fn stream_chunk_and_stage_producer<R: AsyncRead + Unpin>(
    file: &mut R,
    file_hash: &MerkleHash,
    staging: &StagingArea,
    batch_id: &crate::StagingBatchId,
    bytes_done: Option<&Arc<AtomicU64>>,
    chunk_bytes_done: Option<&Arc<AtomicU64>>,
    chunks_done: Option<&Arc<AtomicU64>>,
    xorb_builder_factory: Option<&StreamStageXorbBuilder>,
    existing_lookup: Option<&dyn ExistingChunkLookup>,
    mut xorb_writer: Option<&mut StreamPreparedXorbWriter>,
    cancel: &CancellationToken,
    hooks: &StreamStageHooks,
) -> Result<ChunkStageStats> {
    let mut chunker = GearChunker::new();
    let mut hasher = blake3::Hasher::new();
    let mut batch: Vec<(MerkleHash, Bytes)> = Vec::with_capacity(STAGE_BATCH_CHUNKS);
    let mut batch_payload_bytes = 0u64;
    let mut recipe_recorder =
        crate::recipe::RecipeRecorder::new(crate::recipe::ChunkingPolicyId::XetGearV1_64KiB);
    let (_xorb_builder_permit, mut xorb_builder) = match xorb_builder_factory {
        Some(factory) => {
            let (permit, builder) = factory.build(cancel).await?;
            (Some(permit), Some(builder))
        }
        None => (None, None),
    };
    let mut chunk_index_offset = 0u64;
    let mut recipe_byte_offset = 0u64;
    let mut total_chunks = 0usize;
    let mut remote_existing_chunks = 0u64;
    let mut total = 0u64;
    let mut timings = StreamStageTimingAccumulator::default();
    let mut flush_scratch = FlushBatchScratch::default();

    loop {
        check_cancelled(cancel)?;
        let mut buf = BytesMut::with_capacity(READ_BUF_SIZE);
        // Short packet/prefix reads must not retain a full allocation per
        // fragment in zero-copy chunks. Fill one bounded block before CDC.
        while buf.len() < READ_BUF_SIZE {
            let n = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                read = file.read_buf(&mut buf) => read?,
            };
            if n == 0 {
                break;
            }
        }
        let n = buf.len();
        if n == 0 {
            break;
        }
        hasher.update(&buf);
        total += n as u64;
        if let Some(counter) = bytes_done {
            counter.fetch_add(n as u64, Relaxed);
        }
        if let Some(counter) = chunk_bytes_done {
            counter.fetch_add(n as u64, Relaxed);
        }
        let chunking_start = Instant::now();
        let emitted = chunker.feed_bytes(&buf.freeze());
        timings.chunking = timings.chunking.saturating_add(chunking_start.elapsed());
        append_emitted_chunks(
            emitted,
            &mut batch,
            &mut batch_payload_bytes,
            &mut recipe_recorder,
            chunks_done,
            &mut total_chunks,
        )?;
        flush_full_batches(
            file_hash,
            staging,
            batch_id,
            &mut batch,
            &mut batch_payload_bytes,
            &mut chunk_index_offset,
            &mut recipe_byte_offset,
            &mut xorb_builder,
            &mut xorb_writer,
            existing_lookup,
            &mut remote_existing_chunks,
            &mut flush_scratch,
            &mut timings,
            cancel,
            hooks,
        )
        .await?;
    }

    let chunking_start = Instant::now();
    let final_chunk = chunker.finalize();
    timings.chunking = timings.chunking.saturating_add(chunking_start.elapsed());
    if let Some(last) = final_chunk {
        append_emitted_chunks(
            vec![last],
            &mut batch,
            &mut batch_payload_bytes,
            &mut recipe_recorder,
            chunks_done,
            &mut total_chunks,
        )?;
    }
    flush_batch(
        file_hash,
        staging,
        batch_id,
        &mut batch,
        &mut batch_payload_bytes,
        &mut chunk_index_offset,
        &mut recipe_byte_offset,
        &mut xorb_builder,
        &mut xorb_writer,
        existing_lookup,
        &mut remote_existing_chunks,
        &mut flush_scratch,
        &mut timings,
        cancel,
        hooks,
    )
    .await?;

    if let Some(builder) = xorb_builder {
        let writer = xorb_writer.as_mut().ok_or_else(|| {
            CrabError::Internal("direct xorb writer disappeared before finalization".to_owned())
        })?;
        let mut permit = if builder.staged_count() > 0 {
            Some(writer.factory.acquire_materialization(cancel).await?)
        } else {
            None
        };
        let compression_start = Instant::now();
        let finalized = tokio::task::spawn_blocking(move || builder.finalize())
            .await
            .map_err(|error| {
                CrabError::Internal(format!("direct xorb finalization task failed: {error}"))
            })??;
        timings.compression = timings
            .compression
            .saturating_add(compression_start.elapsed());
        if finalized.len() > 1 {
            return Err(CrabError::Internal(format!(
                "direct xorb finalization produced {} results after batch draining",
                finalized.len()
            )));
        }
        for result in finalized {
            let permit = permit.take().ok_or_else(|| {
                CrabError::Internal("final xorb was sealed without admission".to_owned())
            })?;
            writer.submit_reserved(result, permit).await?;
        }
    }

    Ok(ChunkStageStats {
        file_hash: *hasher.finalize().as_bytes(),
        size: total,
        chunks: total_chunks,
        recipe_recorder,
        prepared_xorbs: Vec::new(),
        timings,
    })
}

fn provisional_file_hash(path: &Path, batch_id: &crate::StagingBatchId) -> MerkleHash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab provisional add staging v1\0");
    hasher.update(&super::staging_path_bytes(path));
    hasher.update(batch_id.as_str().as_bytes());
    MerkleHash::from(*hasher.finalize().as_bytes())
}

struct ChunkStageStats {
    file_hash: [u8; 32],
    size: u64,
    chunks: usize,
    recipe_recorder: crate::recipe::RecipeRecorder,
    prepared_xorbs: Vec<StreamStagePreparedXorb>,
    timings: StreamStageTimingAccumulator,
}

#[derive(Default)]
struct FlushBatchScratch {
    terms: Vec<(MerkleHash, u64)>,
    remote_authority: Vec<ExistingChunkWrite>,
    existing: Vec<Option<ExistingChunkCandidate>>,
    misses: Vec<(MerkleHash, u64)>,
    to_pack: Vec<(Chunk, RunId)>,
}

fn append_emitted_chunks(
    chunks: Vec<crab_xet::chunker::Chunk>,
    batch: &mut Vec<(MerkleHash, Bytes)>,
    batch_payload_bytes: &mut u64,
    recipe_recorder: &mut crate::recipe::RecipeRecorder,
    chunks_done: Option<&Arc<AtomicU64>>,
    total_chunks: &mut usize,
) -> Result<()> {
    let count = chunks.len();
    for chunk in chunks {
        let hash = MerkleHash::from(<[u8; 32]>::from(chunk.hash));
        let size = chunk.data.len() as u64;
        recipe_recorder.record(hash, size)?;
        *batch_payload_bytes = batch_payload_bytes.checked_add(size).ok_or_else(|| {
            CrabError::StagingCorrupt("stream staging batch byte count overflow".to_owned())
        })?;
        batch.push((hash, chunk.data));
    }
    *total_chunks += count;
    if count > 0
        && let Some(counter) = chunks_done
    {
        counter.fetch_add(count as u64, Relaxed);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "batch flush owns several mutable staging buffers without packing them into a transient struct"
)]
async fn flush_full_batches(
    file_hash: &MerkleHash,
    staging: &StagingArea,
    batch_id: &crate::StagingBatchId,
    batch: &mut Vec<(MerkleHash, Bytes)>,
    batch_payload_bytes: &mut u64,
    chunk_index_offset: &mut u64,
    recipe_byte_offset: &mut u64,
    xorb_builder: &mut Option<XorbBuilder>,
    xorb_writer: &mut Option<&mut StreamPreparedXorbWriter>,
    existing_lookup: Option<&dyn ExistingChunkLookup>,
    remote_existing_chunks: &mut u64,
    scratch: &mut FlushBatchScratch,
    timings: &mut StreamStageTimingAccumulator,
    cancel: &CancellationToken,
    hooks: &StreamStageHooks,
) -> Result<()> {
    let target_bytes = stage_batch_target_bytes(xorb_builder.is_some());
    while batch_needs_flush(batch, *batch_payload_bytes, target_bytes) {
        let (flush_len, flush_bytes) = batch_flush_prefix(batch, target_bytes);
        let tail = batch.split_off(flush_len);
        let mut full = std::mem::replace(batch, tail);
        let mut full_payload_bytes = flush_bytes;
        *batch_payload_bytes = batch_payload_bytes.saturating_sub(flush_bytes);
        flush_batch(
            file_hash,
            staging,
            batch_id,
            &mut full,
            &mut full_payload_bytes,
            chunk_index_offset,
            recipe_byte_offset,
            xorb_builder,
            xorb_writer,
            existing_lookup,
            remote_existing_chunks,
            scratch,
            timings,
            cancel,
            hooks,
        )
        .await?;
        check_cancelled(cancel)?;
    }
    Ok(())
}

fn stage_batch_target_bytes(building_xorbs: bool) -> u64 {
    if building_xorbs {
        DIRECT_XORB_STAGE_BATCH_TARGET_BYTES
    } else {
        STAGE_BATCH_TARGET_BYTES
    }
}

fn batch_needs_flush(
    batch: &[(MerkleHash, Bytes)],
    batch_payload_bytes: u64,
    target_bytes: u64,
) -> bool {
    batch.len() >= STAGE_BATCH_CHUNKS || batch_payload_bytes >= target_bytes
}

fn batch_flush_prefix(batch: &[(MerkleHash, Bytes)], target_bytes: u64) -> (usize, u64) {
    batch_flush_prefix_from_lengths(batch.iter().map(|(_, data)| data.len()), target_bytes)
}

fn batch_flush_prefix_from_lengths(
    lengths: impl IntoIterator<Item = usize>,
    target_bytes: u64,
) -> (usize, u64) {
    let mut bytes = 0u64;
    let mut count = 0usize;
    for (idx, len) in lengths.into_iter().enumerate() {
        count = idx + 1;
        bytes = bytes.saturating_add(len as u64);
        if idx + 1 >= STAGE_BATCH_CHUNKS || bytes >= target_bytes {
            return (idx + 1, bytes);
        }
    }
    (count, bytes)
}

#[expect(
    clippy::too_many_arguments,
    reason = "batch state and writer lifecycle stay explicit across the blocking pack boundary"
)]
async fn flush_batch(
    file_hash: &MerkleHash,
    staging: &StagingArea,
    batch_id: &crate::StagingBatchId,
    batch: &mut Vec<(MerkleHash, Bytes)>,
    batch_payload_bytes: &mut u64,
    chunk_index_offset: &mut u64,
    recipe_byte_offset: &mut u64,
    xorb_builder: &mut Option<XorbBuilder>,
    xorb_writer: &mut Option<&mut StreamPreparedXorbWriter>,
    existing_lookup: Option<&dyn ExistingChunkLookup>,
    remote_existing_chunks: &mut u64,
    scratch: &mut FlushBatchScratch,
    timings: &mut StreamStageTimingAccumulator,
    cancel: &CancellationToken,
    hooks: &StreamStageHooks,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }

    let batch_start = *chunk_index_offset;
    let lookup_start = Instant::now();
    classify_existing_batch(
        batch,
        existing_lookup,
        cancel,
        &mut scratch.terms,
        &mut scratch.existing,
    )
    .await?;
    let existing = &mut scratch.existing;
    timings.remote_lookup = timings.remote_lookup.saturating_add(lookup_start.elapsed());
    for (candidate, (_, data)) in existing.iter_mut().zip(batch.iter()) {
        if candidate.as_ref().is_some_and(|candidate| {
            u64::from(candidate.xorb_ref.uncompressed_size) != data.len() as u64
                || candidate.placement_id == [0; 32]
                || candidate.origin_proof_id == [0; 32]
        }) {
            *candidate = None;
        }
    }
    scratch.remote_authority.clear();
    scratch
        .remote_authority
        .extend(
            batch
                .iter()
                .zip(existing.iter())
                .filter_map(|((chunk_hash, _), candidate)| {
                    candidate.map(|candidate| ExistingChunkWrite {
                        chunk_hash: (*chunk_hash).into(),
                        xorb_hash: candidate.xorb_ref.xorb_hash.into(),
                        chunk_index: candidate.xorb_ref.chunk_index,
                        uncompressed_size: candidate.xorb_ref.uncompressed_size,
                        placement_id: candidate.placement_id,
                        origin_proof_id: candidate.origin_proof_id,
                    })
                }),
        );
    if xorb_builder.is_none() {
        let mut start = 0usize;
        while start < batch.len() {
            while start < batch.len() && existing[start].is_some() {
                start += 1;
            }
            if start == batch.len() {
                break;
            }
            let mut end = start + 1;
            while end < batch.len() && existing[end].is_none() {
                end += 1;
            }
            staging
                .stage_owned_chunks_batch_for_retired_file(
                    batch[start..end].to_vec(),
                    file_hash,
                    batch_start.checked_add(start as u64).ok_or_else(|| {
                        CrabError::StagingCorrupt(
                            "stream staging miss-run offset overflow".to_owned(),
                        )
                    })?,
                )
                .await?;
            start = end;
        }
    }
    scratch.terms.clear();
    scratch
        .terms
        .extend(batch.iter().map(|(hash, data)| (*hash, data.len() as u64)));
    staging.append_recording_batch(
        batch_id,
        *chunk_index_offset,
        *recipe_byte_offset,
        &scratch.terms,
        &scratch.remote_authority,
    )?;
    *remote_existing_chunks = remote_existing_chunks
        .checked_add(scratch.remote_authority.len() as u64)
        .ok_or_else(|| {
            CrabError::StagingCorrupt("remote existing chunk count overflow".to_owned())
        })?;
    *recipe_byte_offset =
        scratch
            .terms
            .iter()
            .try_fold(*recipe_byte_offset, |offset, (_, size)| {
                offset.checked_add(*size).ok_or_else(|| {
                    CrabError::StagingCorrupt("stream recipe byte offset overflow".to_owned())
                })
            })?;
    let batch_len = u64::try_from(batch.len()).map_err(|_| {
        CrabError::StagingCorrupt(format!(
            "stream staging batch length {} cannot be represented",
            batch.len()
        ))
    })?;
    *chunk_index_offset = chunk_index_offset.checked_add(batch_len).ok_or_else(|| {
        CrabError::StagingCorrupt(format!(
            "stream staging chunk index overflow at offset {}",
            *chunk_index_offset
        ))
    })?;
    if xorb_builder.is_some() {
        let coordination = xorb_writer
            .as_ref()
            .and_then(|writer| writer.factory.coordination.as_ref());
        let mut to_pack = std::mem::take(&mut scratch.to_pack);
        to_pack.clear();
        let to_pack = if let Some(coordination) = coordination {
            scratch.misses.clear();
            scratch
                .misses
                .extend(batch.iter().zip(existing.iter()).filter_map(
                    |((hash, data), candidate)| {
                        candidate.is_none().then_some((*hash, data.len() as u64))
                    },
                ));
            let claims = staging.claim_prepared_chunks(
                &coordination.preparation_id,
                batch_id,
                &scratch.misses,
            )?;
            let mut claims = claims.into_iter();
            for ((hash, data), candidate) in batch.iter().zip(existing.iter()) {
                if candidate.is_some() {
                    continue;
                }
                let claim = claims.next().ok_or_else(|| {
                    CrabError::Internal(
                        "prepared ownership claim cardinality was truncated".to_owned(),
                    )
                })?;
                if matches!(claim, PreparedChunkClaim::Claimed) {
                    to_pack.push((
                        Chunk {
                            hash: *hash,
                            data: data.clone(),
                        },
                        RunId(0),
                    ));
                }
            }
            if claims.next().is_some() {
                return Err(CrabError::Internal(
                    "prepared ownership claim cardinality exceeded input".to_owned(),
                ));
            }
            to_pack
        } else {
            to_pack.extend(
                batch
                    .iter()
                    .zip(existing.iter())
                    .filter(|(_, candidate)| candidate.is_none())
                    .map(|((hash, data), _)| {
                        (
                            Chunk {
                                hash: *hash,
                                data: data.clone(),
                            },
                            RunId(0),
                        )
                    }),
            );
            to_pack
        };
        let mut builder = xorb_builder.take().ok_or_else(|| {
            CrabError::Internal("direct xorb builder disappeared before pack".to_owned())
        })?;
        let writer = xorb_writer.take().ok_or_else(|| {
            CrabError::Internal("direct xorb writer disappeared before pack".to_owned())
        })?;
        let writer_factory = writer.factory.clone();
        let sender = writer.sender.as_ref().cloned().ok_or_else(|| {
            CrabError::Internal("direct xorb writer already finished before pack".to_owned())
        })?;
        let mut next_sequence = writer.next_sequence;
        let runtime = tokio::runtime::Handle::current();
        let pack_cancel = cancel.clone();
        let compression_start = Instant::now();
        let (returned_builder, returned_sequence, returned_to_pack) =
            tokio::task::spawn_blocking(move || {
                builder.push_batch_with_rollover_admission(
                    &to_pack,
                    || runtime.block_on(writer_factory.acquire_materialization(&pack_cancel)),
                    |result, permit| {
                        StreamPreparedXorbWriter::submit_reserved_blocking(
                            &sender,
                            &mut next_sequence,
                            result,
                            permit,
                        )
                    },
                )?;
                Ok::<_, CrabError>((builder, next_sequence, to_pack))
            })
            .await
            .map_err(|error| {
                CrabError::Internal(format!("direct xorb pack task failed: {error}"))
            })??;
        timings.compression = timings
            .compression
            .saturating_add(compression_start.elapsed());
        *xorb_builder = Some(returned_builder);
        writer.next_sequence = returned_sequence;
        *xorb_writer = Some(writer);
        scratch.to_pack = returned_to_pack;
        scratch.to_pack.clear();
    }
    batch.clear();
    *batch_payload_bytes = 0;
    if let Some(hook) = &hooks.after_batch_flush {
        hook();
    }
    Ok(())
}

async fn classify_existing_batch(
    batch: &[(MerkleHash, Bytes)],
    lookup: Option<&dyn ExistingChunkLookup>,
    cancel: &CancellationToken,
    terms: &mut Vec<(MerkleHash, u64)>,
    existing: &mut Vec<Option<ExistingChunkCandidate>>,
) -> Result<()> {
    existing.clear();
    let Some(lookup) = lookup else {
        existing.resize(batch.len(), None);
        return Ok(());
    };
    terms.clear();
    terms.extend(batch.iter().map(|(hash, data)| (*hash, data.len() as u64)));
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(CrabError::Cancelled),
        result = lookup.lookup_existing_candidates(terms) => result,
    };
    match result {
        Ok(candidates) if candidates.len() == batch.len() => {
            existing.extend(candidates);
        }
        Ok(candidates) => {
            warn!(
                returned = candidates.len(),
                requested = batch.len(),
                "remote chunk classifier returned malformed cardinality; packing batch locally"
            );
            existing.resize(batch.len(), None);
        }
        Err(CrabError::Cancelled) => return Err(CrabError::Cancelled),
        Err(error) => {
            warn!(
                error = %error,
                chunks = batch.len(),
                "remote chunk classifier unavailable; packing batch locally"
            );
            existing.resize(batch.len(), None);
        }
    }
    Ok(())
}

async fn persist_stream_prepared_authority(
    staging: &StagingArea,
    batch_id: &crate::StagingBatchId,
    prepared_xorbs: &mut [StreamStagePreparedXorb],
    xorb_builder: Option<&StreamStageXorbBuilder>,
    hooks: &StreamStageHooks,
) -> Result<()> {
    let xorb_builder = xorb_builder.ok_or_else(|| {
        CrabError::Internal("direct prepared authority has no add preparation".to_owned())
    })?;
    let preparation_id = xorb_builder.preparation_id().ok_or_else(|| {
        CrabError::Internal("direct prepared authority has no add preparation".to_owned())
    })?;
    let _promotion_permit = if prepared_xorbs.is_empty() {
        None
    } else {
        // Concurrent fsync-backed promotion increases tail latency on the same disk.
        // Keep chunking parallel, then serialize this operation's authority boundary.
        Some(xorb_builder.acquire_promotion().await?)
    };
    for prepared in prepared_xorbs.iter_mut() {
        if let Some(before_promote) = &hooks.before_prepared_xorb_promote {
            before_promote(&prepared.payload_path)?;
        }
        let expected_payload_hash =
            blake3::Hash::from_hex(&prepared.payload_hash).map_err(|error| {
                CrabError::StagingCorrupt(format!(
                    "stream-prepared xorb {} has an invalid payload digest: {error}",
                    prepared.hash.hex()
                ))
            })?;
        let written = move_prepared_xorb(
            staging.root(),
            &prepared.hash,
            &prepared.payload_path,
            expected_payload_hash.as_bytes(),
        )
        .await?;
        if written != prepared.bytes {
            return Err(CrabError::StagingCorrupt(format!(
                "stream-prepared xorb {} changed size while becoming authoritative: expected {} bytes, found {written}",
                prepared.hash.hex(),
                prepared.bytes
            )));
        }
    }
    staging.register_preparation_payloads(preparation_id, batch_id, prepared_xorbs)?;
    Ok(())
}

async fn stream_prepared_xorb(
    staging_root: &Path,
    file_hash: &MerkleHash,
    sequence: usize,
    result: XorbResult,
    before_write: Option<&PreparedXorbWriteHook>,
) -> Result<(StreamStagePreparedXorb, Bytes)> {
    let staging_root = staging_root.to_path_buf();
    let file_hash = *file_hash;
    let before_write = before_write.cloned();
    tokio::task::spawn_blocking(move || {
        stream_prepared_xorb_sync(
            &staging_root,
            &file_hash,
            sequence,
            result,
            before_write.as_ref(),
        )
    })
    .await
    .map_err(|error| CrabError::Internal(format!("prepared xorb write task failed: {error}")))?
}

fn stream_prepared_xorb_sync(
    staging_root: &Path,
    file_hash: &MerkleHash,
    sequence: usize,
    result: XorbResult,
    before_write: Option<&PreparedXorbWriteHook>,
) -> Result<(StreamStagePreparedXorb, Bytes)> {
    let XorbResult {
        bytes: serialized,
        hash,
        payload_digest: _,
        placements,
    } = result;
    let bytes = u64::try_from(serialized.len()).map_err(|_| {
        CrabError::Internal(format!(
            "prepared xorb {} length cannot be represented",
            hash.hex()
        ))
    })?;
    let payload_hash = blake3::hash(&serialized).to_hex().to_string();
    let payload_path = stream_prepared_xorb_path(staging_root, file_hash, &hash, sequence);
    if let Some(before_write) = before_write {
        before_write(&payload_path)?;
    }
    let parent = payload_path
        .parent()
        .ok_or_else(|| CrabError::Internal("stream prepared xorb path has no parent".to_owned()))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(&payload_path, &serialized)?;
    let prepared = StreamStagePreparedXorb {
        hash,
        payload_hash,
        bytes,
        payload_path,
        placements,
    };
    Ok((prepared, serialized))
}

fn stream_prepared_xorb_path(
    staging_root: &Path,
    file_hash: &MerkleHash,
    xorb_hash: &MerkleHash,
    sequence: usize,
) -> PathBuf {
    staging_root
        .join("stream-prepared-xorbs")
        .join(file_hash.hex())
        .join(format!("{sequence:016x}-{}.xorb", xorb_hash.hex()))
}

pub fn cleanup_stream_prepared_xorbs(prepared_xorbs: &[StreamStagePreparedXorb]) {
    for prepared in prepared_xorbs {
        if !prepared
            .payload_path
            .components()
            .any(|component| component.as_os_str() == "stream-prepared-xorbs")
        {
            continue;
        }
        match std::fs::remove_file(&prepared.payload_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!(
                path = %prepared.payload_path.display(),
                error = %e,
                "failed to remove stream-prepared xorb temp file"
            ),
        }
        if let Some(parent) = prepared.payload_path.parent() {
            match std::fs::remove_dir(parent) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(e) => warn!(
                    path = %parent.display(),
                    error = %e,
                    "failed to remove stream-prepared xorb temp directory"
                ),
            }
        }
    }
}

fn cleanup_stream_prepared_xorb_dir(staging_root: &Path, file_hash: &MerkleHash, path: &Path) {
    let dir = staging_root
        .join("stream-prepared-xorbs")
        .join(file_hash.hex());
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(
            path = %path.display(),
            temp_dir = %dir.display(),
            error = %e,
            "failed to remove stream-prepared xorb temp directory"
        ),
    }
}

fn with_path(path: &Path, err: CrabError) -> CrabError {
    match err {
        CrabError::Io(e) => CrabError::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        )),
        other => other,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "stream_tests.rs"]
mod tests;
