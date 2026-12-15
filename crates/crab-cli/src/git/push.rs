//! Shared push policy, outcomes, and metadata maintenance.

#[cfg(test)]
use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use crab_auth::{CrabAuthProvider, PushRefUpdate};
use crab_coordination::active_active::ActiveActiveReplicationConfig;
use crab_coordination::write_coordinator::{CommitOutcome, PushTransactionState, WriteCoordinator};
use crab_metadata::commit_graph::CommitEntry;
use crab_metadata::pack_metadata::PackMetadata;
use crab_metadata::split_commit_graph::{
    CommitGraphInput, append_split_commit_graph, upload_split_commit_graph,
};
use object_store::path::Path as ObjectPath;
use serde::Serialize;
#[cfg(test)]
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::audit::{AuditEvent, AuditOutcome, NewAuditEvent, append_event};
use crate::core::error::{CrabError, Result};
use crate::core::perf_phase::PerfPhaseSink;
use crate::git::remote_helper::PushSpec;
use crate::metadata::manifest::Manifest;
#[cfg(test)]
use crate::metadata::manifest::PackManifestEntry;
use crate::replication::ReplicationConfig;
#[cfg(test)]
use crate::storage::StoreLayout;
use crate::storage::store::Store;

pub(crate) async fn upsert_pack_metadata(
    store: &Store,
    path: &ObjectPath,
    pack_id: &str,
    object_count: u64,
    ref_tips: Vec<String>,
    max_retries: u32,
) -> Result<PackMetadata> {
    let mut requested_tips = ref_tips.into_iter().collect::<BTreeSet<_>>();
    if store.staging_write_prefix().is_some() {
        let (metadata, body) =
            pack_metadata_for_write(pack_id, object_count, requested_tips.into_iter().collect())?;
        store.put_exact(path, Bytes::from(body)).await?;
        return Ok(metadata);
    }

    // A newly generated content-addressed pack normally has no sidecar yet;
    // create-first avoids a guaranteed read on the first publication.
    let (metadata, body) = pack_metadata_for_write(
        pack_id,
        object_count,
        requested_tips.iter().cloned().collect(),
    )?;
    match store.create_strict(path, Bytes::from(body)).await {
        Ok(()) => return Ok(metadata),
        Err(CrabError::CasConflict { .. }) => {}
        Err(error) => return Err(error),
    }

    for _ in 0..max_retries.max(1) {
        match store
            .get_with_etag_bounded(path, crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES)
            .await
        {
            Ok((body, etag)) => {
                let mut metadata =
                    crab_metadata::pack_metadata::parse_pack_metadata(&body, path.as_ref())
                        .map_err(CrabError::from)?;
                if metadata.pack_id != pack_id || metadata.object_count != object_count {
                    return Err(CrabError::CorruptObject {
                        path: path.to_string(),
                        reason: "pack metadata conflicts with content-addressed pack identity"
                            .to_owned(),
                    });
                }
                let before = metadata.ref_tips.iter().cloned().collect::<BTreeSet<_>>();
                if before.is_empty() && !requested_tips.is_empty() {
                    // An empty hint may be a deliberate legacy fallback after a
                    // previous union exceeded the bound. It cannot be enriched
                    // without proving the complete ref-tip set again.
                    return Ok(pack_metadata_without_ref_tips(pack_id, object_count));
                }
                requested_tips.extend(before.iter().cloned());
                if requested_tips == before {
                    metadata.ref_tips = before.into_iter().collect();
                    return Ok(metadata);
                }
                metadata.ref_tips = requested_tips.iter().cloned().collect();
                let Some(next) =
                    crab_metadata::pack_metadata::serialize_pack_metadata_bounded(&metadata)
                        .map_err(CrabError::from)?
                else {
                    tracing::warn!(
                        pack_id,
                        maximum_bytes = crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES,
                        "pack metadata ref-tip union exceeded its bound; using legacy pack selection"
                    );
                    return Ok(pack_metadata_without_ref_tips(pack_id, object_count));
                };
                match store.update(path, Bytes::from(next), etag).await {
                    Ok(_) => return Ok(metadata),
                    Err(CrabError::CasConflict { .. }) => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(CrabError::NotFound { .. }) => {
                let (metadata, body) = pack_metadata_for_write(
                    pack_id,
                    object_count,
                    requested_tips.iter().cloned().collect(),
                )?;
                match store.create_strict(path, Bytes::from(body)).await {
                    Ok(()) => return Ok(metadata),
                    Err(CrabError::CasConflict { .. }) => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => {
                if matches!(&error, CrabError::CorruptObject { .. })
                    && existing_pack_metadata_is_oversized(store, path).await
                {
                    tracing::warn!(
                        pack_id,
                        maximum_bytes = crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES,
                        "existing oversized pack metadata is treated as a legacy hint"
                    );
                    return Ok(pack_metadata_without_ref_tips(pack_id, object_count));
                }
                return Err(error);
            }
        }
    }

    Err(CrabError::CasConflict {
        path: path.to_string(),
        expected_etag: None,
    })
}

fn pack_metadata_without_ref_tips(pack_id: &str, object_count: u64) -> PackMetadata {
    PackMetadata {
        pack_id: pack_id.to_owned(),
        ref_tips: Vec::new(),
        object_count,
    }
}

fn pack_metadata_for_write(
    pack_id: &str,
    object_count: u64,
    ref_tips: Vec<String>,
) -> Result<(PackMetadata, Vec<u8>)> {
    let metadata = PackMetadata {
        pack_id: pack_id.to_owned(),
        ref_tips,
        object_count,
    };
    if let Some(body) = crab_metadata::pack_metadata::serialize_pack_metadata_bounded(&metadata)
        .map_err(CrabError::from)?
    {
        return Ok((metadata, body));
    }

    tracing::warn!(
        pack_id,
        maximum_bytes = crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES,
        "pack metadata ref-tip hint exceeded its bound; publishing an empty hint"
    );
    let fallback = pack_metadata_without_ref_tips(pack_id, object_count);
    let body = crab_metadata::pack_metadata::serialize_pack_metadata_bounded(&fallback)
        .map_err(CrabError::from)?
        .ok_or_else(|| {
            CrabError::Internal("empty pack metadata hint exceeded its size bound".to_owned())
        })?;
    Ok((fallback, body))
}

async fn existing_pack_metadata_is_oversized(store: &Store, path: &ObjectPath) -> bool {
    match store.head(path).await {
        Ok(meta) => meta.size > crab_metadata::pack_metadata::MAX_PACK_METADATA_BYTES,
        Err(error) => {
            tracing::debug!(
                path = %path,
                error = %error,
                "could not confirm oversized pack metadata during legacy fallback"
            );
            false
        }
    }
}

/// Parameters for a single ref update during a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefUpdate {
    /// Full ref name, e.g. `refs/heads/main`.
    pub ref_name: String,
    /// SHA of the current remote ref (`None` for new refs).
    pub old_sha: Option<String>,
    /// SHA the ref should point to after the push.
    pub new_sha: String,
    /// Whether the `+` force prefix was used.
    pub force: bool,
}

const MAX_GIT_OBJECT_CANDIDATES: usize = 2_000_000;
const MAX_GIT_OBJECT_ENUM_BYTES: usize = 256 * 1024 * 1024;

fn enumerate_git_object_candidates_blocking(
    git_dir: Option<PathBuf>,
    tips: Vec<String>,
    excluded_tips: Vec<String>,
) -> Result<Option<Vec<gix_hash::ObjectId>>> {
    use std::process::{Command, Stdio};

    let mut command = Command::new("git");
    if let Some(git_dir) = git_dir {
        command.arg("--git-dir").arg(git_dir);
    }
    command
        .arg("rev-list")
        .arg("--objects")
        .arg("--no-object-names")
        .args(&tips);
    if !excluded_tips.is_empty() {
        command.arg("--not").args(&excluded_tips);
    }
    command
        .stdout(std::process::Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(CrabError::Io)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CrabError::Internal("git rev-list stdout unavailable".to_owned()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CrabError::Internal("git rev-list stderr unavailable".to_owned()))?;
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(stderr)
            .take(1024 * 1024)
            .read_to_end(&mut bytes);
        bytes
    });

    let mut objects = Vec::new();
    let mut bytes_read = 0usize;
    let mut exceeded = false;
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(CrabError::Io)?;
        bytes_read = bytes_read.saturating_add(line.len() + 1);
        if bytes_read > MAX_GIT_OBJECT_ENUM_BYTES || objects.len() >= MAX_GIT_OBJECT_CANDIDATES {
            exceeded = true;
            let _ = child.kill();
            break;
        }
        let oid = gix_hash::ObjectId::from_hex(line.as_bytes()).map_err(|error| {
            CrabError::Internal(format!("git rev-list returned invalid object id: {error}"))
        })?;
        objects.push(oid);
    }
    let status = child.wait().map_err(CrabError::Io)?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CrabError::Internal("git rev-list stderr reader panicked".to_owned()))?;
    if exceeded {
        return Ok(None);
    }
    if !status.success() {
        return Err(CrabError::Internal(format!(
            "git rev-list failed: {}",
            String::from_utf8_lossy(&stderr)
        )));
    }
    objects.sort_unstable();
    objects.dedup();
    Ok(Some(objects))
}

/// Outcome of the ref-update precondition check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefUpdateDecision {
    /// Proceed with a conditional write using the given `ETag`.
    Proceed {
        /// `ETag` from the current ref object (for CAS). `None` when
        /// creating a new ref (uses `PutMode::Create`).
        etag: Option<String>,
    },
    /// Rejected for a structured reason. Carries the full
    /// [`PushRejectReason`] so pass-1 evaluation can surface policy
    /// violations, non-fast-forwards, lock contention, etc. without
    /// losing detail by the time the outcome map lands in the remote
    /// helper response.
    Reject(PushRejectReason),
}

pub(crate) fn duplicate_destination_result(specs: &[PushSpec]) -> Option<PushResult> {
    let mut destinations = BTreeSet::new();
    let duplicate = specs
        .iter()
        .find(|spec| !destinations.insert(spec.dst.as_str()))?
        .dst
        .clone();
    let reason = PushRejectReason::DuplicateDestination {
        ref_name: duplicate,
    };
    Some(PushResult::new(
        specs
            .iter()
            .map(|spec| (spec.dst.clone(), RefPushOutcome::Rejected(reason.clone())))
            .collect(),
    ))
}

/// Check whether a ref update should proceed.
///
/// `is_fast_forward` indicates whether `new_sha` is a descendant of
/// `old_sha`. For new refs (`old_sha` is `None`), this is always
/// considered a fast-forward.
///
/// Returns [`RefUpdateDecision::Proceed`] with the `ETag` when the push
/// should go ahead, or
/// [`RefUpdateDecision::Reject`] carrying a
/// [`PushRejectReason::NonFastForward`] when a non-force push fails
/// the ancestry check.
#[must_use]
pub fn check_ref_update(
    update: &RefUpdate,
    is_fast_forward: bool,
    current_etag: Option<String>,
) -> RefUpdateDecision {
    // New ref creation is always allowed.
    if update.old_sha.is_none() {
        return RefUpdateDecision::Proceed { etag: current_etag };
    }

    // Force push skips the fast-forward check entirely.
    if update.force {
        return RefUpdateDecision::Proceed { etag: current_etag };
    }

    // Normal push requires fast-forward.
    if is_fast_forward {
        RefUpdateDecision::Proceed { etag: current_etag }
    } else {
        // Preserve the have/want SHAs so downstream formatters can
        // render a useful error line without re-plumbing `update`
        // back through the call chain.
        let have = update
            .old_sha
            .clone()
            .unwrap_or_else(|| "(none)".to_owned());
        let want = update.new_sha.clone();
        RefUpdateDecision::Reject(PushRejectReason::NonFastForward { have, want })
    }
}

/// Recognize stderr signatures that `git merge-base --is-ancestor`
/// emits when the queried SHA exists only on the remote. Shallow
/// clients that don't have the old tip locally hit this path; the
/// caller should fall back to the commit-graph summary ancestry.
#[must_use]
pub(super) fn is_missing_object_error(stderr: &str) -> bool {
    stderr.contains("Not a valid commit name")
        || stderr.contains("not our ref")
        || stderr.contains("bad revision")
        || stderr.contains("bad object")
}

// --- Push pipeline configuration and types ---

/// Default maximum concurrent xorb uploads.
const DEFAULT_UPLOAD_CONCURRENCY: usize = 16;

/// Default retry budget for transient HEAD/LIST failures in step 6.
///
/// Matches the `Config::max_retries` default; a standalone constant keeps
/// `PushConfig::default()` self-contained for tests.
const DEFAULT_MAX_RETRIES: u32 = 5;

/// Default batch size for staging chunk reads in step 5.
///
/// Matches `StagingConfig::batch_read_size` default and keeps
/// `PushConfig::default()` self-contained for tests.
const DEFAULT_BATCH_READ_SIZE: usize = 256;

/// Default maximum CAS retry attempts for the unified manifest pointer.
const DEFAULT_MAX_CAS_RETRIES: u32 = 64;

#[derive(Clone)]
pub struct ActiveActiveWriteCoordinator {
    inner: Arc<dyn WriteCoordinator>,
}

impl ActiveActiveWriteCoordinator {
    #[must_use]
    pub fn new(inner: Arc<dyn WriteCoordinator>) -> Self {
        Self { inner }
    }
}

impl AsRef<dyn WriteCoordinator + 'static> for ActiveActiveWriteCoordinator {
    fn as_ref(&self) -> &(dyn WriteCoordinator + 'static) {
        self.inner.as_ref()
    }
}

impl fmt::Debug for ActiveActiveWriteCoordinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveActiveWriteCoordinator")
            .finish_non_exhaustive()
    }
}

/// Configuration for the push pipeline.
#[derive(Debug, Clone)]
pub struct PushConfig {
    /// Optional caller-owned display; service and background publishers stay silent.
    pub progress: Option<Arc<crate::git::progress::NativePushProgress>>,
    /// Maximum concurrent uploads; Git pack transactions are additionally capped at four.
    pub upload_concurrency: usize,
    /// Maximum number of concurrent HEAD/LIST requests for the HEAD-check
    /// resume step (step 6). Defaults to 64.
    pub head_check_concurrency: usize,
    /// Maximum retry attempts for transient HEAD/LIST failures in the
    /// resume step. Mirrors `Config::max_retries`; defaults to 5.
    pub max_retries: u32,
    /// Heartbeat interval for the push lock, or `None` to disable.
    ///
    /// Should be obtained from `Config::clamped_heartbeat_interval(ttl)`.
    /// When set, step 12 spawns a `LockHeartbeat` that extends the lock
    /// TTL at this cadence.
    pub heartbeat_interval: Option<Duration>,
    /// TTL for the push lock. Defaults to 5 minutes.
    pub lock_ttl: Duration,
    /// How long to wait for contested push locks before returning lock contention.
    pub lock_wait: Duration,
    /// When `true`, use adaptive compression (BG4 + entropy probe).
    /// When `false`, use fixed compression with the configured algorithm.
    pub compression_adaptive: bool,
    /// Reserved for adaptive upload concurrency; currently logs and uses a
    /// bounded fixed semaphore because the pinned xet-core API keeps final
    /// transfer reporting crate-private.
    pub adaptive_concurrency: bool,
    /// Lower bound for the adaptive concurrency controller.
    pub min_concurrency: usize,
    /// Upper bound for the adaptive concurrency controller.
    pub max_concurrency: usize,
    /// When `true`, dynamically adjust xorb target size based on upload throughput.
    pub adaptive_xorb_size: bool,
    /// Target xorb size in bytes for the packer before adaptive updates.
    pub xorb_target_size: u64,
    /// Minimum xorb target size in bytes for adaptive sizing.
    pub min_xorb_size: u64,
    /// Maximum xorb target size in bytes for adaptive sizing.
    pub max_xorb_size: u64,
    /// Minimum remaining run bytes to trigger xorb extension.
    pub min_run_tail: u64,
    /// Maximum xorb overshoot as a fraction of target size.
    pub max_xorb_overshoot_percent: f64,
    /// Prefer file boundary within this distance when splitting.
    pub split_prefer_boundary: u64,
    /// Rolling window size for the `DefragPrevention` estimator.
    pub defrag_window_size: usize,
    /// Minimum chunks-per-range threshold for `DefragPrevention`.
    pub min_chunks_per_range: f64,
    /// Batch size for staging chunk reads in step 5.
    pub batch_read_size: usize,
    /// Memory ceiling for the in-memory ChunkIndex HashMap (bytes).
    /// When exceeded, new shards spill to on-disk `MDBShardFile` handles.
    pub shard_chunk_index_table_max_size: u64,
    /// Maximum CAS retry attempts for the unified manifest pointer.
    /// On each conflict the pipeline re-reads the current manifest,
    /// checks for ref conflicts, and retries if non-conflicting.
    pub max_cas_retries: u32,
    /// When `true`, multi-ref pushes commit atomically: if any ref is
    /// rejected in pass 1, the entire batch aborts with zero manifest
    /// writes. When `false` (default), rejected refs are skipped and
    /// the rest of the batch commits in a single manifest generation.
    /// Flipped by the remote-helper `option atomic true` from git's
    /// `push --atomic` invocation.
    pub atomic: bool,
    /// Exact ref values required by the caller, rechecked after locking and on retry.
    /// A present key with `None` requires that the ref does not exist.
    pub expected_refs: BTreeMap<String, Option<String>>,
    /// Maximum size of each generated pack, in bytes. Mirrors git's
    /// `receive.maxInputSize`. Aggregate closures are split into bounded
    /// packs; a single object that cannot fit is rejected. `0` disables
    /// the bound.
    pub receive_max_input_size: u64,
    /// When `true`, a `git push :ref` delete-refspec is rejected with
    /// [`PushRejectReason::DenyDeletes`]. Mirrors git's
    /// `receive.denyDeletes`. Server-side policy knob, independent of
    /// any client-side flag.
    pub receive_deny_deletes: bool,
    /// When `true`, non-fast-forward updates are rejected with
    /// [`PushRejectReason::DenyNonFastForward`] even when the client
    /// sent `force`. Mirrors git's `receive.denyNonFastForwards` —
    /// admin policy takes precedence over the pusher's `+refspec`.
    pub receive_deny_non_fast_forwards: bool,
    /// Behavior when a push targets the remote's HEAD symref. One of
    /// `"refuse"` (reject with [`PushRejectReason::DenyCurrentBranch`]),
    /// `"warn"` (allow with a `tracing::warn!` event), or `"ignore"`
    /// (no check). Any other value degrades to `"ignore"` with a log
    /// line at construction time. Mirrors git's
    /// `receive.denyCurrentBranch`.
    pub receive_deny_current_branch: String,
    /// Upper bound on commits walked by the commit-graph
    /// ancestry fallback used by the FF precomputation when
    /// `git merge-base --is-ancestor` can't resolve the question
    /// (shallow/sparse clients, missing local objects). `0` disables
    /// the fallback and conservatively rejects the push as
    /// non-fast-forward.
    pub receive_ff_summary_window_commits: u64,
    /// `[metadb]` TOML surface, used when constructing the push
    /// pipeline's `MetaDbGuard`. Defaults to an empty struct (all
    /// fields `None`), preserving the derived [`MetaDbConfig::for_repo`]
    /// defaults when the operator hasn't tuned anything.
    pub metadb: crate::core::config::MetaDbTomlConfig,
    /// Active-active replication settings copied from the resolved config.
    ///
    /// When set, the pipeline must commit through a linearizable
    /// coordinator instead of falling back to the object-store manifest CAS.
    pub active_active_replication: Option<ReplicationConfig>,
    /// Preferred active-active writer name, selected by the caller.
    pub active_active_writer: Option<String>,
    /// Linearizable active-active coordinator used for ref commits.
    pub active_active_coordinator: Option<ActiveActiveWriteCoordinator>,
    /// Optional JSONL sink for stable `perf.phase` events.
    pub perf_phase_sink: Option<PerfPhaseSink>,
    /// Explicit git directory for callers that publish a repository
    /// other than the process current directory.
    pub git_dir: Option<PathBuf>,
    /// Include the complete outgoing Git and LFS closure instead of excluding
    /// objects reachable from current remote tips.
    pub force_full_graph: bool,
    /// Validated internal mirror-plan identity for durable commit attribution.
    pub mirror_plan_id: Option<String>,
    pub protected_push: Option<ProtectedPushSession>,
}

#[derive(Debug, Clone)]
pub struct ProtectedPushSession {
    pub ref_updates: Vec<PushRefUpdate>,
    pub push_id: String,
    pub upload_prefix: String,
    pub active_active_writer: Option<String>,
    pub backend: ProtectedPushBackend,
}

#[derive(Debug, Clone)]
pub enum ProtectedPushBackend {
    CrabAuth {
        auth: Arc<CrabAuthProvider>,
        bucket: String,
        prefix: String,
        active_active_replication: Option<ActiveActiveReplicationConfig>,
    },
    Managed {
        token_cache_directory: PathBuf,
        repository: crab_git::ManagedRepository,
        push_id: uuid::Uuid,
        request: crab_auth::managed::PushFinalizeRequest,
    },
}

/// Default push lock TTL: 5 minutes.
const DEFAULT_LOCK_TTL: Duration = Duration::from_secs(300);

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            progress: None,
            upload_concurrency: DEFAULT_UPLOAD_CONCURRENCY,
            head_check_concurrency: crate::core::config::DEFAULT_PUSH_HEAD_CHECK_CONCURRENCY,
            max_retries: DEFAULT_MAX_RETRIES,
            heartbeat_interval: None,
            lock_ttl: DEFAULT_LOCK_TTL,
            lock_wait: Duration::ZERO,
            compression_adaptive: true,
            adaptive_concurrency: false,
            min_concurrency: 4,
            max_concurrency: 64,
            adaptive_xorb_size: false,
            xorb_target_size: 64 * 1024 * 1024,
            min_xorb_size: 16 * 1024 * 1024,
            max_xorb_size: 256 * 1024 * 1024,
            min_run_tail: 1024 * 1024,
            max_xorb_overshoot_percent: 0.10,
            split_prefer_boundary: 2 * 1024 * 1024,
            defrag_window_size: 10,
            min_chunks_per_range: 16.0,
            batch_read_size: DEFAULT_BATCH_READ_SIZE,
            shard_chunk_index_table_max_size: 64 * 1024 * 1024,
            max_cas_retries: DEFAULT_MAX_CAS_RETRIES,
            atomic: false,
            expected_refs: BTreeMap::new(),
            receive_max_input_size: 2 * 1024 * 1024 * 1024,
            receive_deny_deletes: false,
            receive_deny_non_fast_forwards: false,
            receive_deny_current_branch: String::from("ignore"),
            receive_ff_summary_window_commits: 1000,
            metadb: crate::core::config::MetaDbTomlConfig::default(),
            active_active_replication: None,
            active_active_writer: None,
            active_active_coordinator: None,
            perf_phase_sink: None,
            git_dir: None,
            force_full_graph: false,
            mirror_plan_id: None,
            protected_push: None,
        }
    }
}

impl PushConfig {
    /// Build a `PushConfig` from the resolved [`Config`].
    ///
    /// Maps the top-level config fields into the push-specific struct,
    /// including the clamped heartbeat interval.
    #[must_use]
    pub fn from_config(config: &crate::core::config::Config) -> Self {
        Self {
            progress: None,
            upload_concurrency: config.upload_concurrency,
            head_check_concurrency: config.push_head_check_concurrency,
            max_retries: config.max_retries,
            lock_ttl: std::time::Duration::from_secs(config.push_lock_ttl_secs),
            lock_wait: std::time::Duration::from_secs(config.push_lock_wait_secs),
            heartbeat_interval: config.clamped_heartbeat_interval(config.push_lock_ttl_secs),
            compression_adaptive: config.compression_adaptive,
            adaptive_concurrency: config.push_adaptive_concurrency,
            min_concurrency: config.push_min_concurrency,
            max_concurrency: config.push_max_concurrency,
            adaptive_xorb_size: config.adaptive_xorb_size,
            xorb_target_size: config.xorb_target_size,
            min_xorb_size: config.min_xorb_size,
            max_xorb_size: config.max_xorb_size,
            min_run_tail: config.min_run_tail,
            max_xorb_overshoot_percent: config.max_xorb_overshoot_percent,
            split_prefer_boundary: config.split_prefer_boundary,
            defrag_window_size: config.defrag_window_size,
            min_chunks_per_range: config.min_chunks_per_range,
            batch_read_size: config.staging.batch_read_size,
            shard_chunk_index_table_max_size: config.shard_chunk_index_table_max_size,
            max_cas_retries: config.push_max_cas_retries,
            atomic: false,
            expected_refs: BTreeMap::new(),
            receive_max_input_size: config.receive_max_input_size,
            receive_deny_deletes: config.receive_deny_deletes,
            receive_deny_non_fast_forwards: config.receive_deny_non_fast_forwards,
            receive_deny_current_branch: config.receive_deny_current_branch.clone(),
            receive_ff_summary_window_commits: config.receive_ff_summary_window_commits,
            metadb: config.metadb.clone(),
            active_active_replication: config
                .replication
                .as_ref()
                .filter(|replication| replication.is_active_active())
                .cloned(),
            active_active_writer: None,
            active_active_coordinator: None,
            perf_phase_sink: None,
            git_dir: None,
            force_full_graph: false,
            mirror_plan_id: None,
            protected_push: None,
        }
    }

    /// Build the compression policy determined by the config.
    ///
    /// When `compression_adaptive` is `true`, returns an [`AdaptiveCompression`]
    /// policy (BG4 + entropy probe). Otherwise returns [`FixedCompression`].
    #[must_use]
    pub fn compression_policy(&self) -> Box<dyn crab_xet::xorb::builder::CompressionPolicy> {
        use crab_xet::xorb::builder::{AdaptiveCompression, FixedCompression};

        if self.compression_adaptive {
            Box::new(AdaptiveCompression::default())
        } else {
            Box::new(FixedCompression::default())
        }
    }

    /// Applies split-decision parameters from this config to the builder.
    ///
    /// Wires size bounds, the configured target size, overshoot budget,
    /// and `DefragPrevention` parameters into the builder. The target is
    /// clamped to `[min_xorb_size, max_xorb_size]`, and overshoot is
    /// derived from that clamped target so the knobs move together.
    #[must_use]
    pub fn configure_builder(
        &self,
        builder: crab_xet::xorb::builder::XorbBuilder,
    ) -> crab_xet::xorb::builder::XorbBuilder {
        let min_size = self.min_xorb_size as usize;
        let max_size = self.max_xorb_size as usize;
        let max_size = max_size.max(min_size);
        let target_size = (self.xorb_target_size as usize).clamp(min_size, max_size);
        let overshoot_percent = if self.max_xorb_overshoot_percent.is_finite()
            && self.max_xorb_overshoot_percent > 0.0
        {
            self.max_xorb_overshoot_percent
        } else {
            0.0
        };
        let max_overshoot = (target_size as f64 * overshoot_percent) as usize;

        #[expect(
            clippy::cast_possible_truncation,
            reason = "min_chunks_per_range is a small float, safe to narrow to f32"
        )]
        let min_cpr = self.min_chunks_per_range as f32;

        let mut builder = builder
            .with_size_bounds(min_size, max_size)
            .with_defrag_params(self.defrag_window_size, min_cpr, 0.5);
        builder.set_target_size(target_size);
        builder.with_max_overshoot(max_overshoot)
    }
}

/// Wires the configured active-active coordinator into a push config.
///
/// Active-active writes fail closed unless the remote URL maps to one enabled
/// writer and the configured coordinator backend can prove write admission.
pub async fn configure_active_active_push_coordinator(
    config: &crate::core::config::Config,
    remote_url: Option<&str>,
    repo_prefix: &str,
    push_config: &mut PushConfig,
) -> Result<()> {
    let Some(replication) = config
        .replication
        .as_ref()
        .filter(|replication| replication.is_active_active())
    else {
        return Ok(());
    };

    crate::replication::validate_active_active_config(replication)?;
    push_config.active_active_writer = Some(
        crate::replication::active_active_writer_name_for_remote(replication, remote_url)?,
    );
    if matches!(
        config.auth.provider,
        crate::core::config::AuthProvider::CrabAuth
    ) {
        return Ok(());
    }

    let coordinator =
        crate::replication::active_active_write_coordinator_for_repo(config, repo_prefix).await?;
    push_config.active_active_coordinator = Some(ActiveActiveWriteCoordinator::new(coordinator));
    Ok(())
}

///
/// `expires_at_unix` is the lease expiry read from the lock payload.
/// Returns `0` when the lease has already passed, when no expiry was
/// recorded (payload unreadable), or when the system clock is behind
/// the lease's absolute timestamp by more than `u64::MAX` seconds
/// (not physically possible on wall-clock hardware). The caller can
/// interpret `0` as "retry immediately and let the next acquire()
/// reclaim the expired lease".
#[must_use]
pub fn lock_ttl_remaining(expires_at_unix: Option<u64>) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};

    let Some(expires_at) = expires_at_unix else {
        return 0;
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    expires_at.saturating_sub(now)
}

/// Structured reject reason for a per-ref push failure.
///
/// Each variant maps to a stable short protocol string the remote helper
/// emits (via [`PushRejectReason::protocol_tag`]) so git clients and
/// scripts can parse outcomes reliably, and to a human-readable detail
/// via its [`fmt::Display`] impl. Modeled on smart-HTTP's
/// `report-status` reasons (non-fast-forward, stale info, etc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushRejectReason {
    /// New tip is not a descendant of the current ref.
    NonFastForward {
        /// Current SHA on the remote.
        have: String,
        /// SHA the push attempted to write.
        want: String,
    },
    /// A delete refspec failed.
    Deleted(String),
    /// The push failed because the local view of the ref was stale
    /// (CAS conflict with no matching ref conflict).
    StaleInfo,
    /// More than one refspec targeted the same destination in one batch.
    DuplicateDestination {
        /// Destination ref named by multiple refspecs.
        ref_name: String,
    },
    /// The ref passed its own checks but the transaction did not commit
    /// because another ref aborted the indivisible batch.
    AtomicAbort {
        /// Destination ref whose failure caused the batch abort.
        blocked_by: String,
    },
    /// Server policy prohibits deleting refs.
    DenyDeletes,
    /// Server policy prohibits non-fast-forward updates.
    DenyNonFastForward,
    /// Server policy prohibits updating the current branch.
    DenyCurrentBranch,
    /// Connectivity check failed: an object reachable from the new tip
    /// is missing from the local ODB, so the pack would have landed
    /// incomplete.
    ConnectivityMissing {
        /// Hex OID of the first missing object.
        oid: String,
    },
    /// The local repository does not contain enough history to prove
    /// or package the requested push.
    ShallowBoundary {
        /// Tip or boundary OID that could not be traversed locally.
        oid: String,
    },
    /// Pack generation or upload failed.
    UnpackFailed(String),
    /// The ref name is malformed.
    BadRefname(String),
    /// The push lock was held by another pusher. `holder` identifies
    /// the competing session (usually `pid-{pid}-{uuid}`) so scripts
    /// can distinguish retries from truly stuck locks;
    /// `ttl_remaining_secs` is the number of seconds until the lease
    /// expires so clients can back off for at least that long. A
    /// remaining TTL of `0` either means the lock just expired (retry
    /// immediately) or the lease payload could not be read.
    LockContention {
        /// Holder identity from the lease payload.
        holder: String,
        /// Seconds until the existing lease expires. Saturates at
        /// `u64::MAX`; truncated to `0` when the lease has already
        /// passed or the payload could not be parsed.
        ttl_remaining_secs: u64,
    },
    /// One generated pack exceeded the `receive.maxInputSize` limit.
    /// Aggregate closures are split; this normally means one object
    /// cannot fit in a bounded pack.
    PackTooLarge {
        /// Actual pack size in bytes.
        size_bytes: u64,
        /// Configured limit in bytes (0 means disabled, so this
        /// variant is never emitted for that case).
        limit_bytes: u64,
    },
    /// Server-side hook declined the push. `name` identifies which
    /// hook fired (`"branch-protection"`, `"webhook"`, etc.) so
    /// clients can distinguish policy enforcement from validation
    /// hooks; `message` is the human-readable reason surfaced by the
    /// hook implementation.
    HookDeclined {
        /// Hook identifier (e.g. `"webhook"`, `"branch-protection"`).
        name: String,
        /// Hook-provided message explaining the decline.
        message: String,
    },
    /// A push-cert was required by server policy but none was
    /// provided by the client.
    NotSigned,
    /// The push-cert's signer fingerprint was not on the repo's
    /// allowlist. Carrying the fingerprint lets admins diagnose
    /// which key was rejected without re-running the push.
    SignerNotAllowed {
        /// Fingerprint of the signing key (GPG / SSH). Diagnostic
        /// only; never used to bypass the allowlist on retry.
        fingerprint: String,
    },
    /// Ref name parsed cleanly but refers to something that does not
    /// exist or should not exist on the remote — a peeled tag-target
    /// ref, a ref hidden by `transfer.hideRefs`, or any other name
    /// that passes lexical validation yet isn't addressable. Distinct
    /// from [`Self::BadRefname`] (which rejects malformed names
    /// before they reach the manifest).
    UnknownRefname {
        /// Offending ref name.
        name: String,
    },
    /// Object-level fsck caught a malformed object in the push pack.
    /// Surfaces before the manifest CAS so the bad object never
    /// lands in the reachable graph.
    MalformedObject {
        /// Hex object id of the failing object.
        oid: String,
        /// Validation scope reported by Git. Pack-index validation uses
        /// `"pack"` because index-pack owns object decoding and diagnostics.
        kind: String,
        /// Short explanation of the failure mode (e.g. `"tree
        /// entries out of order"`).
        detail: String,
    },
    /// Command-layer integration failed while trying to make an
    /// otherwise retryable current-branch push fast-forward.
    IntegrationFailed {
        /// Integration command Crab ran.
        command: String,
        /// Diagnostic output from the integration command.
        message: String,
    },
    /// A publication may have committed; reconcile before any explicit retry.
    CommitIndeterminate { commit_identity: String },
    /// Object-store transport failed after its bounded retry policy.
    NetworkTransient(String),
    /// Object-store throttling persisted after bounded retries.
    Throttled {
        /// Provider retry hint rounded up to whole seconds.
        retry_after_secs: Option<u64>,
    },
    /// Everything else — kept as a last resort so we always have a
    /// variant for uncategorized errors during pipeline failures.
    Internal(String),
}

impl PushRejectReason {
    /// Stable short string suitable for the remote-helper
    /// `error {ref} {tag}` response line. Parseable by scripts and
    /// clients that key off the tag.
    #[must_use]
    pub fn protocol_tag(&self) -> &'static str {
        match self {
            Self::NonFastForward { .. } => "non-fast-forward",
            Self::Deleted(_) => "delete-failed",
            Self::StaleInfo => "stale info",
            Self::DuplicateDestination { .. } => "duplicate-destination",
            Self::AtomicAbort { .. } => "atomic-abort",
            Self::DenyDeletes => "deny-deletes",
            Self::DenyNonFastForward => "deny-non-fast-forward",
            Self::DenyCurrentBranch => "deny-current-branch",
            Self::ConnectivityMissing { .. } => "missing-object",
            Self::ShallowBoundary { .. } => "shallow-boundary",
            Self::UnpackFailed(_) => "unpack-failed",
            Self::BadRefname(_) => "bad-refname",
            Self::LockContention { .. } => "lock-contention",
            Self::PackTooLarge { .. } => "pack-too-large",
            Self::HookDeclined { .. } => "hook-declined",
            Self::NotSigned => "not-signed",
            Self::SignerNotAllowed { .. } => "signer-not-allowed",
            Self::UnknownRefname { .. } => "unknown-refname",
            Self::MalformedObject { .. } => "malformed-object",
            Self::IntegrationFailed { .. } => "integration-failed",
            Self::CommitIndeterminate { .. } => "indeterminate",
            Self::NetworkTransient(_) | Self::Throttled { .. } => "transient",
            Self::Internal(_) => "internal",
        }
    }

    /// Whether retrying the same push can reasonably succeed without user
    /// edits or policy changes.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::LockContention { .. }
                | Self::StaleInfo
                | Self::NetworkTransient(_)
                | Self::Throttled { .. }
        )
    }

    /// Suggested retry delay in seconds, when the reason carries one.
    #[must_use]
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::LockContention {
                ttl_remaining_secs, ..
            } => Some(*ttl_remaining_secs),
            Self::Throttled {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }

    /// Classify a [`CrabError`] into a structured reject reason.
    ///
    /// Errors that carry ref-level context or retry semantics map to specific
    /// variants; every other error falls back to `Internal(e.to_string())` so
    /// diagnostic detail is not dropped.
    #[must_use]
    pub fn from_error(err: &CrabError) -> Self {
        if let Some(commit_identity) = uncertain_commit_identity(err) {
            return Self::CommitIndeterminate {
                commit_identity: commit_identity.to_owned(),
            };
        }
        match err {
            CrabError::NonFastForward { have, want, .. } => Self::NonFastForward {
                have: have.clone(),
                want: want.clone(),
            },
            CrabError::PushConnectivityMissing { oid, .. } => {
                Self::ConnectivityMissing { oid: oid.clone() }
            }
            CrabError::BeyondShallowBoundary { oid } => Self::ShallowBoundary { oid: oid.clone() },
            CrabError::PushLockHeld {
                holder,
                expires_at_unix,
                ..
            } => Self::LockContention {
                holder: holder.clone(),
                ttl_remaining_secs: lock_ttl_remaining(*expires_at_unix),
            },
            CrabError::PackTooLarge { size, limit } => Self::PackTooLarge {
                size_bytes: *size,
                limit_bytes: *limit,
            },
            CrabError::PushMalformedObject { oid, kind, detail } => Self::MalformedObject {
                oid: oid.clone(),
                kind: kind.clone(),
                detail: detail.clone(),
            },
            CrabError::NetworkTransient(_) => Self::NetworkTransient(err.to_string()),
            CrabError::Throttled { retry_after, .. } => Self::Throttled {
                retry_after_secs: retry_after.map(|delay| {
                    delay
                        .as_secs()
                        .saturating_add(u64::from(delay.subsec_nanos() != 0))
                }),
            },
            // CAS conflicts mean the pusher's view of the manifest
            // diverged from the remote's current state; `stale info`
            // is the git `report-status` convention for that case.
            CrabError::CasConflict { .. } => Self::StaleInfo,
            _ => Self::Internal(err.to_string()),
        }
    }
}

fn uncertain_commit_identity(error: &CrabError) -> Option<&str> {
    let CrabError::Io(io_error) = error else {
        return None;
    };
    let source = io_error.get_ref()?;
    if let Some(write_error) = source.downcast_ref::<crab_write::WriteError>() {
        return match write_error {
            crab_write::WriteError::CapsuleCommitUncertain { transaction_id, .. } => {
                Some(transaction_id)
            }
            crab_write::WriteError::CapsuleCheckpointCommitUncertain {
                checkpoint_hash, ..
            } => Some(checkpoint_hash),
            crab_write::WriteError::CapsuleMaintenanceCommitUncertain { fence_id, .. } => {
                Some(fence_id)
            }
            _ => None,
        };
    }
    match source.downcast_ref::<crab_metadata::error::MetadataError>()? {
        crab_metadata::error::MetadataError::RefJournalCommitUncertain {
            transaction_id, ..
        } => Some(transaction_id),
        crab_metadata::error::MetadataError::ManifestCommitUncertain {
            candidate_digest, ..
        } => Some(candidate_digest),
        _ => None,
    }
}

impl fmt::Display for PushRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFastForward { have, want } => {
                write!(f, "non-fast-forward (have {have}, want {want})")
            }
            Self::Deleted(msg) => write!(f, "delete failed: {msg}"),
            Self::StaleInfo => write!(f, "stale info"),
            Self::DuplicateDestination { ref_name } => {
                write!(f, "multiple refspecs target {ref_name}")
            }
            Self::AtomicAbort { blocked_by } => {
                write!(f, "batch aborted because {blocked_by} was rejected")
            }
            Self::DenyDeletes => write!(f, "deletion not allowed by server policy"),
            Self::DenyNonFastForward => {
                write!(f, "non-fast-forward update not allowed by server policy")
            }
            Self::DenyCurrentBranch => {
                write!(f, "updates to the current branch are not allowed")
            }
            Self::ConnectivityMissing { oid } => {
                write!(f, "missing object {oid}; pack would be incomplete")
            }
            Self::ShallowBoundary { oid } => write!(
                f,
                "local history is incomplete at {oid}; run `git fetch --deepen=N` or `git fetch --unshallow` and retry"
            ),
            Self::UnpackFailed(msg) => write!(f, "unpack failed: {msg}"),
            Self::BadRefname(name) => write!(f, "invalid ref name: {name}"),
            Self::LockContention {
                holder,
                ttl_remaining_secs,
            } => write!(
                f,
                "lock held by {holder}; retry after {ttl_remaining_secs}s"
            ),
            Self::PackTooLarge {
                size_bytes,
                limit_bytes,
            } => write!(
                f,
                "pack size {size_bytes} bytes exceeds {limit_bytes} byte limit"
            ),
            Self::HookDeclined { name, message } => {
                write!(f, "hook {name} declined: {message}")
            }
            Self::NotSigned => {
                write!(f, "push requires signing (push-cert not provided)")
            }
            Self::SignerNotAllowed { fingerprint } => {
                write!(f, "signer fingerprint {fingerprint} not on allowlist")
            }
            Self::UnknownRefname { name } => write!(f, "unknown ref name: {name}"),
            Self::MalformedObject { oid, kind, detail } => {
                write!(f, "malformed {kind} {oid}: {detail}")
            }
            Self::IntegrationFailed { command, message } => {
                write!(f, "{command} failed: {message}")
            }
            Self::CommitIndeterminate { commit_identity } => write!(
                f,
                "commit outcome indeterminate for {commit_identity}; reconcile durable evidence before retrying"
            ),
            Self::NetworkTransient(message) => write!(f, "transient network failure: {message}"),
            Self::Throttled {
                retry_after_secs: Some(delay),
            } => write!(f, "storage throttled; retry after {delay}s"),
            Self::Throttled {
                retry_after_secs: None,
            } => write!(f, "storage throttled"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

/// Outcome of a single ref push within a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefPushOutcome {
    /// The ref was updated successfully.
    Ok,
    /// The ref push failed with a structured reject reason.
    Rejected(PushRejectReason),
}

impl RefPushOutcome {
    /// Returns the protocol tag for this outcome — `"ok"` on success
    /// or the reject reason's tag on failure. Used by the remote
    /// helper to emit stable `ok {ref}` / `error {ref} {tag}` lines.
    #[must_use]
    pub fn protocol_tag(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Rejected(reason) => reason.protocol_tag(),
        }
    }
}

impl fmt::Display for RefPushOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => write!(f, "ok"),
            Self::Rejected(reason) => write!(f, "error: {reason}"),
        }
    }
}

/// Stable push-pipeline stage attached to a rejected batch for diagnostics.
///
/// This is deliberately separate from [`PushRejectReason::protocol_tag`]: Git
/// consumes the reason tag, while operators need the stage to attribute a
/// transient failure without parsing provider-specific error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PushFailureStage {
    /// Repository admission ticket acquisition or renewal.
    Admission,
    /// Write-store, control-plane, or protected-push setup.
    StoreResolve,
    /// Native Git and remote-frontier discovery before pipeline delegation.
    Discovery,
    /// Canonical manifest or repository snapshot read.
    RemoteState,
    /// Ref policy, ancestry, and base-bound decision planning.
    Preflight,
    /// Pointer, staging, and chunk classification.
    Classify,
    /// Per-ref push-lock acquisition or renewal.
    Lock,
    /// Xorb payload packing.
    XorbPack,
    /// Xorb payload upload or durability verification.
    XorbUpload,
    /// Git reachability and pack preparation.
    GitPackPrepare,
    /// Reconstruction shard construction.
    ShardBuild,
    /// Reconstruction shard and file-index upload.
    ShardUpload,
    /// Git pack upload.
    GitPackUpload,
    /// Reachability verification before refs move.
    Connectivity,
    /// Commit-graph summary publication.
    CommitGraph,
    /// Manifest/ref transaction commit.
    RefCommit,
}

impl PushFailureStage {
    /// Return the stable name used by audit and structured push telemetry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::StoreResolve => "store-resolve",
            Self::Discovery => "discovery",
            Self::RemoteState => "remote-state",
            Self::Preflight => "preflight",
            Self::Classify => "classify",
            Self::Lock => "lock",
            Self::XorbPack => "xorb-pack",
            Self::XorbUpload => "xorb-upload",
            Self::GitPackPrepare => "git-pack-prepare",
            Self::ShardBuild => "shard-build",
            Self::ShardUpload => "shard-upload",
            Self::GitPackUpload => "git-pack-upload",
            Self::Connectivity => "connectivity",
            Self::CommitGraph => "commit-graph",
            Self::RefCommit => "ref-commit",
        }
    }
}

/// Result of a push batch: per-ref outcomes keyed by destination ref name.
#[derive(Debug, Clone)]
pub struct PushResult {
    /// Per-ref outcomes, keyed by the destination ref name (e.g. `refs/heads/main`).
    pub outcomes: HashMap<String, RefPushOutcome>,
    /// Coordinator commit metadata when active-active mode accepted this push.
    pub active_active_commit: Option<PushCommitMetadata>,
    /// Pipeline stage responsible for a rejected batch, when known.
    pub failure_stage: Option<PushFailureStage>,
    /// Immutable payloads uploaded by this push. `None` for rejected pushes
    /// that did not enter the transfer pipeline.
    pub transfer_stats: Option<PushTransferStats>,
}

/// Counts of newly uploaded immutable payloads for one push.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushTransferStats {
    /// Number of xorb payloads written to the origin.
    pub xorbs_uploaded: u64,
    /// Number of shard payloads written to the origin.
    pub shards_uploaded: u64,
    /// Bytes in newly uploaded xorb payloads.
    pub xorb_bytes_uploaded: u64,
}

/// Coordinator metadata attached to a successful active-active push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushCommitMetadata {
    pub operation_id: String,
    pub coordinator_epoch: u64,
    pub writer: String,
    pub writer_region: String,
    // Managed API v1 does not return a consensus sequence.
    pub commit_sequence: Option<u64>,
    pub commit_state: PushTransactionState,
}

impl From<CommitOutcome> for PushCommitMetadata {
    fn from(outcome: CommitOutcome) -> Self {
        Self {
            operation_id: outcome.operation_id,
            coordinator_epoch: outcome.coordinator_epoch,
            writer: outcome.writer,
            writer_region: outcome.region,
            commit_sequence: Some(outcome.commit_sequence),
            commit_state: outcome.state,
        }
    }
}

impl PushCommitMetadata {
    #[must_use]
    pub fn commit_state_name(&self) -> &'static str {
        match self.commit_state {
            PushTransactionState::Pending => "pending",
            PushTransactionState::ObjectsUploaded => "objects_uploaded",
            PushTransactionState::Committed => "committed",
            PushTransactionState::Materialized => "materialized",
            PushTransactionState::Aborted => "aborted",
        }
    }
}

impl PushResult {
    #[must_use]
    pub fn new(outcomes: HashMap<String, RefPushOutcome>) -> Self {
        Self {
            outcomes,
            active_active_commit: None,
            failure_stage: None,
            transfer_stats: None,
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self::new(HashMap::new())
    }

    #[must_use]
    pub fn with_active_active_commit(mut self, commit: PushCommitMetadata) -> Self {
        self.active_active_commit = Some(commit);
        self
    }

    #[must_use]
    pub fn with_failure_stage(mut self, stage: PushFailureStage) -> Self {
        self.failure_stage = Some(stage);
        self
    }

    #[must_use]
    pub fn with_transfer_stats(mut self, stats: PushTransferStats) -> Self {
        self.transfer_stats = Some(stats);
        self
    }

    /// Returns `true` when every ref in the batch succeeded.
    #[must_use]
    pub fn all_ok(&self) -> bool {
        self.outcomes
            .values()
            .all(|o| matches!(o, RefPushOutcome::Ok))
    }
}

#[derive(Debug, Serialize)]
struct PushAuditPayload<'a> {
    repo_prefix: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_stage: Option<PushFailureStage>,
    refs: Vec<PushAuditRef<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_active: Option<PushAuditActiveActive<'a>>,
}

#[derive(Debug, Serialize)]
struct PushAuditRef<'a> {
    dst: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    src: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    force: Option<bool>,
    status: &'static str,
    reason_tag: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct PushAuditActiveActive<'a> {
    operation_id: &'a str,
    coordinator_epoch: u64,
    writer: &'a str,
    writer_region: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_sequence: Option<u64>,
    commit_state: &'static str,
}

pub fn record_push_audit_event(
    audit_path: &Path,
    repository: Option<&str>,
    repo_prefix: &str,
    specs: &[PushSpec],
    result: &PushResult,
    duration_ms: Option<u64>,
) -> Result<()> {
    if specs.is_empty() && result.outcomes.is_empty() {
        return Ok(());
    }
    let details = PushAuditPayload {
        repo_prefix,
        duration_ms,
        failure_stage: result.failure_stage,
        refs: push_audit_refs(specs, result),
        active_active: result
            .active_active_commit
            .as_ref()
            .map(|commit| PushAuditActiveActive {
                operation_id: &commit.operation_id,
                coordinator_epoch: commit.coordinator_epoch,
                writer: &commit.writer,
                writer_region: &commit.writer_region,
                commit_sequence: commit.commit_sequence,
                commit_state: commit.commit_state_name(),
            }),
    };
    let details = serde_json::to_value(details)
        .map_err(|err| CrabError::Internal(format!("serialize push audit details: {err}")))?;
    let event = AuditEvent::new(NewAuditEvent {
        operation: "push".to_owned(),
        outcome: if result.all_ok() {
            AuditOutcome::Success
        } else {
            AuditOutcome::Failure
        },
        actor: None,
        repository: repository.map(str::to_owned),
        details,
    });
    append_event(audit_path, &event)
}

fn push_audit_refs<'a>(specs: &'a [PushSpec], result: &'a PushResult) -> Vec<PushAuditRef<'a>> {
    let mut by_dst: HashMap<&str, &PushSpec> = HashMap::new();
    let mut keys = BTreeSet::new();
    for spec in specs {
        by_dst.insert(&spec.dst, spec);
        keys.insert(spec.dst.as_str());
    }
    for dst in result.outcomes.keys() {
        keys.insert(dst.as_str());
    }

    keys.into_iter()
        .map(|dst| {
            let outcome = result.outcomes.get(dst);
            let spec = by_dst.get(dst).copied();
            PushAuditRef {
                dst,
                src: spec
                    .map(|spec| spec.src.as_str())
                    .filter(|src| !src.is_empty()),
                force: spec.map(|spec| spec.force),
                status: match outcome {
                    Some(RefPushOutcome::Ok) => "ok",
                    Some(_) => "rejected",
                    None => "missing",
                },
                reason_tag: outcome.map_or("missing", RefPushOutcome::protocol_tag),
                reason: outcome
                    .filter(|outcome| !matches!(outcome, RefPushOutcome::Ok))
                    .map(ToString::to_string),
            }
        })
        .collect()
}

/// Publish the generation-bound Git object visibility proof from a local ODB.
pub(crate) async fn publish_git_visibility_index_from_git_dir(
    git_dir: &Path,
    manifest: &Manifest,
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
) -> Result<()> {
    let storage = store.as_storage();
    let storage_router =
        crab_storage::StoreLayout::new(storage.clone(), router.repo_prefix().to_owned());
    publish_git_visibility_index_from_storage_git_dir(git_dir, manifest, &storage, &storage_router)
        .await
}

/// Publish the same visibility proof for callers that already own the shared
/// storage-domain store, such as metadata rebuild and maintenance commands.
pub(crate) async fn publish_git_visibility_index_from_storage_git_dir(
    git_dir: &Path,
    manifest: &Manifest,
    store: &crab_storage::Store,
    router: &crab_storage::StoreLayout<crab_storage::Store>,
) -> Result<()> {
    let index = build_git_visibility_index_from_storage_git_dir(git_dir, manifest).await?;
    crab_metadata::git_visibility::upload_if_absent(store, router, &index)
        .await
        .map_err(CrabError::from)
}

/// Build and upload a complete split commit graph from a fully materialized ODB.
pub(crate) async fn rebuild_split_commit_graph_from_storage_git_dir(
    git_dir: &Path,
    manifest: &Manifest,
    store: &crab_storage::Store,
    router: &crab_storage::StoreLayout<crab_storage::Store>,
) -> Result<String> {
    let refs = manifest
        .refs
        .iter()
        .map(|(name, oid)| {
            (
                name.clone(),
                manifest.peeled_refs.get(name).unwrap_or(oid).clone(),
            )
        })
        .collect::<Vec<_>>();
    let git_dir = git_dir.to_owned();
    let git_dir_display = git_dir.display().to_string();
    let shallow_git_dir = git_dir.clone();
    let (entries, inputs) = tokio::task::spawn_blocking(move || {
        let entries = collect_commit_entries(&git_dir, &refs)?;
        let inputs = collect_split_commit_graph_inputs(&git_dir, &entries)?;
        Ok::<_, CrabError>((entries, inputs))
    })
    .await
    .map_err(|error| CrabError::Internal(format!("commit graph rebuild join: {error}")))??;
    let roots = manifest
        .refs
        .iter()
        .map(|(name, oid)| manifest.peeled_refs.get(name).unwrap_or(oid))
        .map(|oid| parse_sha1_array(oid, "commit graph rebuild root"))
        .collect::<Result<Vec<_>>>()?;
    let write = append_split_commit_graph(
        None,
        manifest.generation,
        manifest.pack_index_hash.clone(),
        manifest.git_validation_digest.clone(),
        &roots,
        inputs,
    )?
    .ok_or_else(|| CrabError::CorruptObject {
        path: git_dir_display,
        reason: "materialized Git ODB does not contain every manifest ref commit".to_owned(),
    })?;
    upload_split_commit_graph(store, router, &write).await?;
    let _ = rebuild_shallow_closure_index_from_storage_git_dir(
        shallow_git_dir.as_path(),
        manifest,
        store,
        router,
    )
    .await?;
    info!(
        generation = manifest.generation,
        commits = entries.len(),
        layers = write.layers.len(),
        descriptor_hash = %write.descriptor_hash,
        "rebuilt complete split commit graph"
    );
    Ok(write.descriptor_hash)
}

const MAX_SHALLOW_CLOSURE_TIPS: usize = 128;

/// Build the exact shallow object closures used by the generation-bound
/// upload-pack accelerator.
pub(crate) async fn rebuild_shallow_closure_index_from_storage_git_dir(
    git_dir: &Path,
    manifest: &Manifest,
    store: &crab_storage::Store,
    router: &crab_storage::StoreLayout<crab_storage::Store>,
) -> Result<bool> {
    if manifest.refs.is_empty() {
        return Ok(false);
    }
    let roots = shallow_closure_roots(manifest)?;
    if roots.len() > MAX_SHALLOW_CLOSURE_TIPS {
        warn!(
            roots = roots.len(),
            maximum = MAX_SHALLOW_CLOSURE_TIPS,
            "skipping shallow closure index because the repository has too many advertised tips"
        );
        return Ok(false);
    }
    let git_dir = git_dir.to_owned();
    let entries = tokio::task::spawn_blocking(move || {
        let refs = roots
            .iter()
            .map(|(tip, _)| ("refs/heads/crab-tip".to_owned(), tip.clone()))
            .collect::<Vec<_>>();
        let commits = collect_commit_entries(&git_dir, &refs)?;
        build_shallow_closure_entries(&git_dir, &commits, &roots)
    })
    .await
    .map_err(|error| CrabError::Internal(format!("shallow closure rebuild join: {error}")))??;
    let Some(entries) = entries else {
        return Ok(false);
    };
    let write = crab_metadata::shallow_closure::build_shallow_closure_write(
        manifest.generation,
        manifest.pack_index_hash.clone(),
        manifest.git_validation_digest.clone(),
        entries,
    )
    .map_err(CrabError::from)?;
    crab_metadata::shallow_closure::upload_shallow_closure(
        store,
        router,
        &manifest.git_validation_digest,
        &write,
    )
    .await
    .map_err(CrabError::from)?;
    info!(
        generation = manifest.generation,
        entries = write.entries.len(),
        descriptor_bytes = write.descriptor_bytes.len(),
        "published generation-bound shallow closure index"
    );
    Ok(true)
}

fn shallow_closure_roots(manifest: &Manifest) -> Result<Vec<(String, [u8; 20])>> {
    let mut roots = BTreeMap::new();
    for (name, oid) in &manifest.refs {
        let peeled = manifest.peeled_refs.get(name).unwrap_or(oid);
        let parsed = parse_sha1_array(peeled, "shallow closure root")?;
        roots.entry(parsed).or_insert_with(|| peeled.clone());
    }
    Ok(roots.into_iter().map(|(oid, hex)| (hex, oid)).collect())
}

fn build_shallow_closure_entries(
    git_dir: &Path,
    commits: &[CommitEntry],
    roots: &[(String, [u8; 20])],
) -> Result<Option<Vec<crab_metadata::shallow_closure::ShallowClosureEntry>>> {
    let mut parents = HashMap::<[u8; 20], Vec<[u8; 20]>>::with_capacity(commits.len());
    for commit in commits {
        let oid = parse_sha1_array(&commit.oid, "shallow closure commit")?;
        let commit_parents = commit
            .parents
            .iter()
            .map(|parent| parse_sha1_array(parent, "shallow closure parent"))
            .collect::<Result<Vec<_>>>()?;
        parents.insert(oid, commit_parents);
    }

    let mut entries = Vec::with_capacity(
        roots
            .len()
            .saturating_mul(crab_metadata::shallow_closure::DEFAULT_SHALLOW_CLOSURE_DEPTHS.len()),
    );
    for (tip_hex, tip) in roots {
        for &depth in crab_metadata::shallow_closure::DEFAULT_SHALLOW_CLOSURE_DEPTHS {
            let shallow = shallow_closure_boundaries(*tip, depth, &parents)?;
            let repository = create_shallow_enumeration_repository(git_dir, tip_hex, &shallow)?;
            let objects = enumerate_git_object_candidates_blocking(
                Some(repository.path().join("repo.git")),
                vec![tip_hex.clone()],
                Vec::new(),
            )?;
            let Some(objects) = objects else {
                warn!(
                    tip = %tip_hex,
                    depth,
                    "skipping shallow closure index because object enumeration exceeded its bound"
                );
                return Ok(None);
            };
            let object_ids = objects
                .into_iter()
                .map(|oid| {
                    oid.as_bytes().try_into().map_err(|_| {
                        CrabError::Internal(
                            "shallow closure enumeration returned a non-SHA-1 object".to_owned(),
                        )
                    })
                })
                .collect::<Result<Vec<[u8; 20]>>>()?;
            entries.push(crab_metadata::shallow_closure::ShallowClosureEntry {
                tip: *tip,
                depth,
                object_ids,
                shallow,
            });
        }
    }
    Ok(Some(entries))
}

fn shallow_closure_boundaries(
    tip: [u8; 20],
    depth: u32,
    parents: &HashMap<[u8; 20], Vec<[u8; 20]>>,
) -> Result<Vec<[u8; 20]>> {
    let mut queue = VecDeque::from([(tip, 1_u32)]);
    let mut visited = HashMap::<[u8; 20], u32>::new();
    let mut shallow = BTreeSet::new();
    while let Some((oid, current_depth)) = queue.pop_front() {
        if visited
            .get(&oid)
            .is_some_and(|previous| *previous <= current_depth)
        {
            continue;
        }
        visited.insert(oid, current_depth);
        if current_depth >= depth {
            shallow.insert(oid);
            continue;
        }
        let commit_parents = parents.get(&oid).ok_or_else(|| CrabError::CorruptObject {
            path: oid.iter().map(|byte| format!("{byte:02x}")).collect(),
            reason: "shallow closure commit parent is absent from the complete commit graph"
                .to_owned(),
        })?;
        queue.extend(
            commit_parents
                .iter()
                .copied()
                .map(|parent| (parent, current_depth.saturating_add(1))),
        );
    }
    Ok(shallow.into_iter().collect())
}

fn create_shallow_enumeration_repository(
    source_git_dir: &Path,
    tip: &str,
    shallow: &[[u8; 20]],
) -> Result<tempfile::TempDir> {
    let temporary = tempfile::tempdir().map_err(CrabError::Io)?;
    let repository = temporary.path().join("repo.git");
    let output = std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&repository)
        .output()
        .map_err(CrabError::Io)?;
    if !output.status.success() {
        return Err(CrabError::Internal(format!(
            "git init for shallow closure enumeration failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let source_objects = crate::git::discover::resolve_common_dir(source_git_dir).join("objects");
    let alternates = repository.join("objects/info/alternates");
    std::fs::create_dir_all(alternates.parent().ok_or_else(|| {
        CrabError::Internal("shallow closure alternates path has no parent".to_owned())
    })?)
    .map_err(CrabError::Io)?;
    std::fs::write(&alternates, format!("{}\n", source_objects.display()))
        .map_err(CrabError::Io)?;
    let reference = repository.join("refs/heads/crab-tip");
    std::fs::create_dir_all(
        reference.parent().ok_or_else(|| {
            CrabError::Internal("shallow closure ref path has no parent".to_owned())
        })?,
    )
    .map_err(CrabError::Io)?;
    std::fs::write(reference, format!("{tip}\n")).map_err(CrabError::Io)?;
    if !shallow.is_empty() {
        let mut body = String::new();
        for oid in shallow {
            body.push_str(&sha1_hex(oid));
            body.push('\n');
        }
        std::fs::write(repository.join("shallow"), body).map_err(CrabError::Io)?;
    }
    Ok(temporary)
}

/// Build the generation-bound Git visibility proof from a local ODB.
pub(crate) async fn build_git_visibility_index_from_storage_git_dir(
    git_dir: &Path,
    manifest: &Manifest,
) -> Result<crab_metadata::git_visibility::GitVisibilityIndex> {
    if manifest.refs.is_empty() {
        return crab_metadata::git_visibility::GitVisibilityIndex::new(
            manifest.generation,
            manifest.pack_index_hash.clone(),
            manifest.git_validation_digest.clone(),
            BTreeMap::new(),
        )
        .map_err(CrabError::from);
    }
    let refs = manifest
        .refs
        .iter()
        .map(|(name, oid)| (name.clone(), oid.clone()))
        .collect::<Vec<_>>();
    let peeled_refs = manifest.peeled_refs.clone();
    // Linked worktrees keep objects in the shared Git directory while the
    // per-worktree directory only contains refs, an index, and metadata.
    // Visibility walks always need the object-bearing common directory.
    let git_dir = crate::git::discover::resolve_common_dir(git_dir);
    let closures = tokio::task::spawn_blocking(move || {
        crab_git::walk::walk_reachable_by_ref_bounded(
            &git_dir,
            &refs,
            &peeled_refs,
            crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS as usize,
        )
    })
    .await
    .map_err(|error| CrabError::Internal(format!("Git visibility walk join failed: {error}")))?
    .map_err(CrabError::from)?;

    let refs = closures
        .into_iter()
        .map(|(name, closure)| {
            let mut objects = BTreeSet::new();
            objects.extend(closure.commits.iter().map(sha1_hex));
            objects.extend(closure.trees.iter().map(sha1_hex));
            objects.extend(closure.blobs.iter().map(sha1_hex));
            objects.extend(closure.tags.iter().map(sha1_hex));
            (name, objects.into_iter().collect::<Vec<_>>())
        })
        .collect();
    let index = crab_metadata::git_visibility::GitVisibilityIndex::new(
        manifest.generation,
        manifest.pack_index_hash.clone(),
        manifest.git_validation_digest.clone(),
        refs,
    )
    .map_err(CrabError::from)?;
    Ok(index)
}

pub(crate) fn enumerate_visibility_difference(
    git_dir: &Path,
    include: &str,
    exclude: Option<&str>,
    maximum: usize,
) -> Result<Option<Vec<String>>> {
    let mut revisions = vec![include.to_owned()];
    revisions.extend(exclude.map(|exclude| format!("^{exclude}")));
    // Visibility needs only object IDs. Optional pathname hints are ambiguous
    // and can make the text reader reject otherwise valid raw Git paths.
    list_revisions(
        git_dir,
        &["--objects", "--no-object-names"],
        &revisions,
        maximum,
    )
}

/// List sorted unique object IDs that `git rev-list` prints for `revisions`.
///
/// Revisions go through standard input, so long exclusion lists cannot exceed
/// argument limits. Returns `None` past `maximum` objects or when a named
/// object is missing.
pub(crate) fn list_revisions(
    git_dir: &Path,
    arguments: &[&str],
    revisions: &[String],
    maximum: usize,
) -> Result<Option<Vec<String>>> {
    let mut command = crab_git::raw_object_command(git_dir);
    command
        .arg("rev-list")
        .args(arguments)
        .arg("--stdin")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(CrabError::Io)?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| CrabError::Internal("git rev-list stdin unavailable".to_owned()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CrabError::Internal("git rev-list stdout unavailable".to_owned()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CrabError::Internal("git rev-list stderr unavailable".to_owned()))?;
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(stderr)
            .take(1024 * 1024)
            .read_to_end(&mut bytes);
        bytes
    });
    // rev-list reads every revision before it prints. A partial list would
    // silently drop tips, so a write failure decides the result unless Git
    // already failed on an earlier revision.
    let mut writer = std::io::BufWriter::new(stdin);
    let written = revisions
        .iter()
        .try_for_each(|revision| writeln!(writer, "{revision}"))
        .and_then(|()| writer.flush());
    drop(writer);

    let mut objects = Vec::new();
    let mut exceeded = false;
    let mut operation_error = None;
    for line in BufReader::new(stdout).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                operation_error = Some(CrabError::Io(error));
                let _ = child.kill();
                break;
            }
        };
        if objects.len() == maximum {
            exceeded = true;
            let _ = child.kill();
            break;
        }
        let oid = match gix_hash::ObjectId::from_hex(line.as_bytes()) {
            Ok(oid) => oid,
            Err(error) => {
                operation_error = Some(CrabError::Internal(format!(
                    "git rev-list returned an invalid object id: {error}"
                )));
                let _ = child.kill();
                break;
            }
        };
        objects.push(oid.to_hex().to_string());
    }
    let status = child.wait().map_err(CrabError::Io)?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| CrabError::Internal("git rev-list stderr reader panicked".to_owned()))?;
    if let Some(error) = operation_error {
        return Err(error);
    }
    if exceeded {
        return Ok(None);
    }
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        if is_missing_object_error(&stderr) {
            return Ok(None);
        }
        return Err(CrabError::Internal(format!(
            "git rev-list failed: {stderr}"
        )));
    }
    written.map_err(CrabError::Io)?;
    objects.sort_unstable();
    objects.dedup();
    Ok(Some(objects))
}

fn sha1_hex(oid: &[u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(40);
    for byte in oid {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

///
/// Walks commits reachable from the tips using `gix-traverse`, recording each
/// commit's OID and parent OIDs. The split-graph builder derives corrected
/// commit dates after it topologically orders the complete parent closure.
fn collect_commit_entries(
    git_dir: &std::path::Path,
    refs: &[(String, String)],
) -> Result<Vec<CommitEntry>> {
    use gix_hash::ObjectId;

    let objects_dir = git_dir.join("objects");
    if !objects_dir.is_dir() {
        return Ok(Vec::new());
    }

    let odb = gix_odb::at(&objects_dir).map_err(|e| {
        CrabError::Internal(format!(
            "failed to open git ODB at {}: {e}",
            objects_dir.display()
        ))
    })?;

    let tips: Vec<ObjectId> = refs
        .iter()
        .filter_map(|(ref_name, sha)| {
            match ObjectId::from_hex(sha.as_bytes()) {
                Ok(oid) => Some(oid),
                Err(e) => {
                    warn!(ref_name = %ref_name, sha = %sha, error = %e, "skipping ref with invalid SHA");
                    None
                }
            }
        })
        .collect();

    if tips.is_empty() {
        return Ok(Vec::new());
    }

    let commit_walk = gix_traverse::commit::Simple::new(tips, &odb);
    let mut entries = Vec::new();

    for info_result in commit_walk {
        let info =
            info_result.map_err(|e| CrabError::Internal(format!("commit walk error: {e}")))?;

        let oid_hex = info.id.to_hex().to_string();
        let parent_oids: Vec<String> = info
            .parent_ids
            .iter()
            .map(|p| p.to_hex().to_string())
            .collect();

        // gen_number is filled in after the walk via topological sort.
        // See S1-P1-6 — BFS visits children before parents, so the old
        // inline computation always produced gen_number=0.
        entries.push(CommitEntry {
            oid: oid_hex,
            gen_number: 0,
            parents: parent_oids,
        });
    }

    crab_metadata::commit_graph::fill_generation_numbers(&mut entries);

    Ok(entries)
}

fn collect_split_commit_graph_inputs(
    git_dir: &Path,
    entries: &[CommitEntry],
) -> Result<Vec<CommitGraphInput>> {
    use gix_hash::ObjectId;
    use gix_object::FindExt as _;

    let objects_dir = crate::git::discover::resolve_common_dir(git_dir).join("objects");
    let odb = gix_odb::at(&objects_dir).map_err(|error| {
        CrabError::Internal(format!(
            "failed to open Git ODB at {} for commit graph: {error}",
            objects_dir.display()
        ))
    })?;
    let mut inputs = Vec::with_capacity(entries.len());
    for entry in entries {
        let oid = ObjectId::from_hex(entry.oid.as_bytes()).map_err(|error| {
            CrabError::Internal(format!("invalid commit graph OID {}: {error}", entry.oid))
        })?;
        let mut tree_buffer = Vec::new();
        let mut tree_iter = odb
            .find_commit_iter(&oid, &mut tree_buffer)
            .map_err(|error| {
                CrabError::Internal(format!("failed to read commit {oid} for graph: {error}"))
            })?;
        let tree_oid = tree_iter.tree_id().map_err(|error| {
            CrabError::Internal(format!("failed to read tree for commit {oid}: {error}"))
        })?;
        let mut signature_buffer = Vec::new();
        let commit_time = odb
            .find_commit_iter(&oid, &mut signature_buffer)
            .map_err(|error| {
                CrabError::Internal(format!("failed to read commit {oid} for graph: {error}"))
            })?
            .committer()
            .map_err(|error| {
                CrabError::Internal(format!("failed to read committer for {oid}: {error}"))
            })?
            .time()
            .map(|time| time.seconds)
            .unwrap_or(0);
        inputs.push(CommitGraphInput {
            oid: commit_graph_oid_bytes(&oid),
            tree_oid: commit_graph_oid_bytes(&tree_oid),
            commit_time,
            parents: entry
                .parents
                .iter()
                .map(|parent| parse_sha1_array(parent, "commit graph parent"))
                .collect::<Result<Vec<_>>>()?,
        });
    }
    Ok(inputs)
}

fn parse_sha1_array(value: &str, context: &str) -> Result<[u8; 20]> {
    let oid = gix_hash::ObjectId::from_hex(value.as_bytes())
        .map_err(|error| CrabError::Internal(format!("invalid {context} {value}: {error}")))?;
    Ok(commit_graph_oid_bytes(&oid))
}

fn commit_graph_oid_bytes(oid: &gix_hash::oid) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes.copy_from_slice(oid.as_bytes());
    bytes
}

/// Compute a short per-repo hash for local cache namespacing.
///
/// Returns the first 16 hex characters of `blake3(repo_prefix)`, giving
/// a 64-bit collision-resistant namespace for per-repo state directories.
pub(crate) fn compute_repo_hash(repo_prefix: &str) -> String {
    let digest = blake3::hash(repo_prefix.as_bytes());
    let hex = digest.to_hex();
    hex[..16].to_string()
}

fn hash_file_blake3(path: &Path) -> Result<([u8; 32], u64)> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok((*hasher.finalize().as_bytes(), size))
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
