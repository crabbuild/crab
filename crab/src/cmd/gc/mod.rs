//! `crab gc` — garbage collection for the remote object store.
//!
//! GC flow:
//! 1. Snapshot refs AND shard-list generation at T0
//! 2. Walk reachable set via `git::walk::walk_reachable`
//! 3. Enumerate storage candidates (prefix-sharded parallel LIST)
//! 4. Compute unreachable = listed − reachable (excluding post-T0 shards)
//! 5. Grace-period filter: retain objects with `last_modified >= T0 − grace`
//! 6. `--dry-run` → report and exit; otherwise parallel deletes + manifest CAS
//! 7. Structured outcome logging
//!
//! The `CancellationToken` is checked between sweep phases so that SIGINT
//! causes a clean exit without partial manifest corruption.

pub mod bucket;
pub mod class_aware;
pub mod closure;
mod iceberg;
pub mod inventory;
pub mod journal;
pub mod marks;
pub mod parallel_enum;
mod read_retention;

#[cfg(test)]
mod capsule_cleanup_tests;
#[cfg(test)]
pub(crate) mod captured_index_tests;

use std::collections::HashSet;
#[cfg(test)]
use std::future::Future;
use std::io::Stdout;
#[cfg(test)]
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

#[cfg(test)]
use futures_util::stream::FuturesUnordered;
use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::event_payloads::{FileDonePayload, WarningPayload};
use crate::core::output::{JsonlStream, OutputMode};
use crate::storage::StoreLayout;
use crate::storage::store::Store;
use crate::tier::classes::StorageClass;

const REPO_GC_PREFIXES: &[&str] = &[
    "packs/",
    "generated-packs/",
    "metadata/",
    "manifests/",
    "workflow/artifacts/",
    "refs/crab/artifacts/",
    "workflow/stages/",
    "workflow/exp/",
    "workflow/xorbs/",
    "refs/crab/stages/",
    "refs/crab/exp/",
    "refs/crab/exp-meta/",
];
const DEFAULT_DELETE_CONCURRENCY: usize = 64;
const DEFAULT_LIST_CONCURRENCY: usize = 32;
#[cfg(test)]
const GENERATED_PACK_DESCRIPTOR_MAX_BYTES: u64 = 4 * 1024;

// ---------------------------------------------------------------------------
// GC arguments
// ---------------------------------------------------------------------------

/// CLI arguments for `crab gc`.
#[derive(Debug, Clone)]
pub struct GcArgs {
    /// List unreachable objects without deleting anything.
    pub dry_run: bool,
    /// Bypass v1 grace; protocol-v2 repository GC preserves reader grace.
    /// Requires `yes` or interactive confirmation.
    pub force: bool,
    /// Skip interactive confirmation when `--force` is used.
    pub yes: bool,
    /// Output mode resolved from `--json` / `--jsonl` flags.
    pub mode: OutputMode,
    /// Delete objects even if they are within their storage class's minimum
    /// retention window. Requires `yes_really` as a safety gate.
    pub force_early_delete: bool,
    /// Confirm destructive operations that bypass safety guards
    /// (`--force-early-delete`).
    pub yes_really: bool,
    /// Maximum concurrent object-store DELETE requests.
    pub delete_concurrency: usize,
    /// Maximum concurrent object-store LIST and history-closure reads.
    pub list_concurrency: usize,
    /// Resume a durable destructive run by UUIDv7 run id.
    pub resume_run_id: Option<String>,
}

impl Default for GcArgs {
    fn default() -> Self {
        Self {
            dry_run: false,
            force: false,
            yes: false,
            mode: OutputMode::Text,
            force_early_delete: false,
            yes_really: false,
            delete_concurrency: DEFAULT_DELETE_CONCURRENCY,
            list_concurrency: DEFAULT_LIST_CONCURRENCY,
            resume_run_id: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Object metadata returned by storage enumeration
// ---------------------------------------------------------------------------

/// Metadata for a single object discovered during storage enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    /// Full storage key (e.g. `xorbs/ab/abcdef...`).
    pub key: String,
    /// Object size in bytes.
    pub size: u64,
    /// Last-modified timestamp from the object store.
    pub last_modified: SystemTime,
    /// Provider ETag observed while planning the candidate.
    pub e_tag: Option<String>,
    /// Provider object version observed while planning the candidate.
    pub version: Option<String>,
    /// Provider-native storage class, if known.
    ///
    /// Populated when `gc.class_aware = true`; `None` otherwise.
    pub storage_class: Option<StorageClass>,
    /// When the object was last transitioned to a different storage class.
    ///
    /// Populated when `gc.class_aware = true`; `None` otherwise.
    /// Falls back to `last_modified` when the provider does not expose a
    /// dedicated transition timestamp (e.g. S3).
    pub transitioned_at: Option<SystemTime>,
}

// ---------------------------------------------------------------------------
// GC outcome
// ---------------------------------------------------------------------------

/// Structured outcome of a GC run, used for logging and reporting.
#[derive(Debug, Clone, Default)]
pub struct GcOutcome {
    pub packs_deleted: u64,
    pub derived_index_objects_deleted: u64,
    pub table_objects_deleted: u64,
    pub xorbs_deleted: u64,
    pub shards_deleted: u64,
    pub bytes_reclaimed: u64,
    pub list_requests: u64,
    pub list_parallelism: usize,
    pub list_wall_seconds: f64,
    /// `true` when the run was dry-run (no mutations).
    pub dry_run: bool,
    /// `true` when the run was cancelled mid-sweep.
    pub cancelled: bool,
    /// `true` when one or more LIST requests failed — enumeration was
    /// partial and GC may not have considered all objects. See S1-P5-1.
    pub partial_enumeration: bool,
    /// Number of object DELETE requests that failed.
    pub delete_failures: u64,
    /// Whether post-delete metadata reconciliation failed.
    pub reconciliation_failed: bool,
    pub active_pack_bytes: u64,
    pub retained_history_pack_bytes: u64,
    pub grace_period_pack_bytes: u64,
    pub collectible_pack_bytes: u64,
}

impl GcOutcome {
    fn log(&self) {
        if self.dry_run {
            info!(
                packs = self.packs_deleted,
                derived_index_objects = self.derived_index_objects_deleted,
                table_objects = self.table_objects_deleted,
                xorbs = self.xorbs_deleted,
                shards = self.shards_deleted,
                bytes = self.bytes_reclaimed,
                list_requests = self.list_requests,
                list_parallelism = self.list_parallelism,
                list_wall_secs = format!("{:.2}", self.list_wall_seconds),
                "gc dry-run complete (no objects deleted)"
            );
        } else if self.cancelled || self.delete_failures > 0 || self.reconciliation_failed {
            warn!(
                packs = self.packs_deleted,
                derived_index_objects = self.derived_index_objects_deleted,
                table_objects = self.table_objects_deleted,
                xorbs = self.xorbs_deleted,
                shards = self.shards_deleted,
                bytes = self.bytes_reclaimed,
                delete_failures = self.delete_failures,
                reconciliation_failed = self.reconciliation_failed,
                cancelled = self.cancelled,
                "gc incomplete — partial results"
            );
        } else {
            info!(
                packs = self.packs_deleted,
                derived_index_objects = self.derived_index_objects_deleted,
                table_objects = self.table_objects_deleted,
                xorbs = self.xorbs_deleted,
                shards = self.shards_deleted,
                bytes = self.bytes_reclaimed,
                list_requests = self.list_requests,
                list_parallelism = self.list_parallelism,
                list_wall_secs = format!("{:.2}", self.list_wall_seconds),
                "gc complete"
            );
        }
    }

    /// Convert to the structured output summary payload.
    pub fn to_summary(&self) -> GcSummary {
        GcSummary {
            packs_deleted: self.packs_deleted,
            derived_index_objects_deleted: self.derived_index_objects_deleted,
            table_objects_deleted: self.table_objects_deleted,
            xorbs_deleted: self.xorbs_deleted,
            shards_deleted: self.shards_deleted,
            file_index_entries_deleted: 0,
            bytes_reclaimed: self.bytes_reclaimed,
            dry_run: self.dry_run,
            cancelled: self.cancelled,
            partial_enumeration: self.partial_enumeration,
            delete_failures: self.delete_failures,
            reconciliation_failed: self.reconciliation_failed,
            active_pack_bytes: self.active_pack_bytes,
            retained_history_pack_bytes: self.retained_history_pack_bytes,
            grace_period_pack_bytes: self.grace_period_pack_bytes,
            collectible_pack_bytes: self.collectible_pack_bytes,
        }
    }
}

/// Metadata about the LIST phase, fed into the outcome.
#[derive(Debug, Clone, Default)]
pub struct ListOutcome {
    pub requests: u64,
    pub parallelism: usize,
    pub wall_seconds: f64,
    /// Prefixes whose LIST call failed. When non-empty, enumeration was
    /// partial — GC may not have considered all objects for collection.
    /// Each entry is `"{dimension}:{prefix}"`. See finding S1-P5-1.
    pub failed_prefixes: Vec<String>,
}

/// Terminal result payload for `--json` / `--jsonl` structured output.
///
/// Capsule source-byte classes describe pre-sweep storage: complete run and
/// pack-layer objects, including embedded indexes, but not checkpoint/history
/// records. Shared sources count once, with active reachability taking priority.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GcSummary {
    /// Number of pack objects deleted (or would-be-deleted in dry-run).
    pub packs_deleted: u64,
    /// Number of unreachable v2 browse-index objects deleted or planned.
    #[serde(default)]
    pub derived_index_objects_deleted: u64,
    /// Number of unreachable managed Iceberg objects deleted or planned.
    pub table_objects_deleted: u64,
    /// Number of xorb objects deleted.
    pub xorbs_deleted: u64,
    /// Number of shard objects deleted.
    pub shards_deleted: u64,
    /// Number of stale per-repository file-index rows tombstoned.
    #[serde(default)]
    pub file_index_entries_deleted: u64,
    /// Total bytes reclaimed.
    pub bytes_reclaimed: u64,
    /// Whether this was a dry-run (no mutations).
    pub dry_run: bool,
    /// Whether the run was cancelled mid-sweep.
    pub cancelled: bool,
    /// Whether enumeration was partial (some LIST requests failed).
    /// When `true`, GC may not have considered all objects for
    /// collection; re-running GC after transient S3 issues clear is
    /// recommended. See finding S1-P5-1.
    #[serde(default)]
    pub partial_enumeration: bool,
    /// Number of object deletions that failed.
    #[serde(default)]
    pub delete_failures: u64,
    /// Whether post-delete metadata reconciliation failed.
    #[serde(default)]
    pub reconciliation_failed: bool,
    /// Physical bytes of currently reachable Git source objects.
    #[serde(default)]
    pub active_pack_bytes: u64,
    /// Source bytes retained only by history or other protection roots.
    #[serde(default)]
    pub retained_history_pack_bytes: u64,
    /// Unreachable source bytes retained by the grace period.
    #[serde(default)]
    pub grace_period_pack_bytes: u64,
    /// Unreachable source bytes eligible for collection.
    #[serde(default)]
    pub collectible_pack_bytes: u64,
}

// ---------------------------------------------------------------------------
// Shard-list snapshot (T0 safety)
// ---------------------------------------------------------------------------

/// A snapshot of the shard-list generation taken at T0.
///
/// Shards added after this generation are excluded from the unreachable set
/// so that concurrent pushes between the walk and the sweep are safe.
#[derive(Debug, Clone)]
pub struct ShardListSnapshot {
    /// The generation counter at snapshot time.
    pub generation: u64,
    /// The set of shard keys present at T0.
    pub shard_keys: HashSet<String>,
}

// ---------------------------------------------------------------------------
// Grace-period filtering
// ---------------------------------------------------------------------------

/// Minimum allowed grace period (1 hour).
const MIN_GRACE_PERIOD: Duration = Duration::from_secs(3600);

/// Filter out objects that are within the grace period relative to T0.
///
/// Objects with `last_modified >= t0 - grace` are retained (not deleted).
/// When `force` is true, the grace period is bypassed entirely.
///
/// Returns the subset of `candidates` that are eligible for deletion.
#[must_use]
pub fn apply_grace_filter(
    candidates: Vec<ObjectMeta>,
    t0: SystemTime,
    grace: Duration,
    force: bool,
) -> Vec<ObjectMeta> {
    if force {
        return candidates;
    }

    let effective_grace = grace.max(MIN_GRACE_PERIOD);
    let cutoff = t0 - effective_grace;

    candidates
        .into_iter()
        .filter(|obj| obj.last_modified < cutoff)
        .collect()
}

/// Partition unreachable objects into those eligible for deletion and those
/// retained by the grace period.
///
/// Returns `(to_delete, grace_skipped)`.
#[must_use]
pub fn partition_grace_filter(
    candidates: &[ObjectMeta],
    t0: SystemTime,
    grace: Duration,
    force: bool,
) -> (Vec<ObjectMeta>, Vec<ObjectMeta>) {
    if force {
        return (candidates.to_vec(), Vec::new());
    }

    let effective_grace = grace.max(MIN_GRACE_PERIOD);
    let cutoff = t0 - effective_grace;

    let mut to_delete = Vec::new();
    let mut skipped = Vec::new();
    for obj in candidates {
        if obj.last_modified < cutoff {
            to_delete.push(obj.clone());
        } else {
            skipped.push(obj.clone());
        }
    }
    (to_delete, skipped)
}

/// Compute the set of unreachable objects from the listed candidates.
///
/// An object is unreachable if its key is NOT in the `reachable_keys` set
/// AND it was present in the shard-list snapshot at T0 (for shard-type
/// objects). Non-shard objects (xorbs, packs) are unreachable if simply
/// absent from the reachable set.
#[must_use]
pub fn compute_unreachable(
    listed: Vec<ObjectMeta>,
    reachable_keys: &HashSet<String, impl std::hash::BuildHasher>,
    coordinator_protected_keys: &HashSet<String, impl std::hash::BuildHasher>,
    shard_snapshot: &ShardListSnapshot,
) -> Vec<ObjectMeta> {
    listed
        .into_iter()
        .filter(|obj| {
            if reachable_keys.contains(&obj.key) {
                return false;
            }
            if coordinator_protected_keys.contains(&obj.key) {
                return false;
            }
            // For shard-prefixed objects, exclude those added after T0.
            if obj.key.starts_with("shards/") && !shard_snapshot.shard_keys.contains(&obj.key) {
                return false;
            }
            true
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Deletion tracking
// ---------------------------------------------------------------------------

fn categorize_key(key: &str) -> ObjectCategory {
    if key.starts_with("packs/") || key.contains("/packs/") {
        ObjectCategory::Pack
    } else if key.starts_with("xorbs/") || key.contains("/xorbs/") {
        ObjectCategory::Xorb
    } else if key.starts_with("shards/") || key.contains("/shards/") {
        ObjectCategory::Shard
    } else {
        ObjectCategory::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectCategory {
    Pack,
    Xorb,
    Shard,
    Other,
}

fn tally(category: ObjectCategory, outcome: &mut GcOutcome, size: u64) {
    match category {
        ObjectCategory::Pack => outcome.packs_deleted += 1,
        ObjectCategory::Xorb => outcome.xorbs_deleted += 1,
        ObjectCategory::Shard => outcome.shards_deleted += 1,
        ObjectCategory::Other => {}
    }
    outcome.bytes_reclaimed += size;
}

// ---------------------------------------------------------------------------
// Force-mode confirmation
// ---------------------------------------------------------------------------

/// Check `--force` preconditions: require `--yes` or interactive confirmation.
///
/// Returns `Ok(true)` if the user confirmed, `Ok(false)` if they declined.
fn confirm_force(args: &GcArgs) -> Result<bool> {
    use std::io::Write;

    if !args.force {
        return Ok(true);
    }

    warn!(
        "--force may bypass v1 grace and endanger concurrent pushes; protocol-v2 repository GC retains reader grace"
    );

    if args.yes {
        return Ok(true);
    }

    eprint!("Proceed with force GC? [y/N] ");
    std::io::stderr().flush()?;

    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let answer = input.trim().to_lowercase();
    Ok(answer == "y" || answer == "yes")
}

// ---------------------------------------------------------------------------
// Deleter trait — abstraction over object store DELETE + manifest CAS
// ---------------------------------------------------------------------------

/// Trait abstracting the DELETE operation for testability.
///
/// In production, this wraps `store.delete(&path)` and the manifest CAS.
/// In tests, a mock tracks which keys were deleted.
pub trait ObjectDeleter: Send + Sync {
    /// Delete a single object by key.
    fn delete(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    /// Revalidates a durable candidate before deleting it.
    fn delete_candidate<'a>(
        &'a self,
        object: &'a ObjectMeta,
        _policy: DeletePolicy,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<CandidateDelete>> + Send + 'a>>
    {
        Box::pin(async move {
            self.delete(&object.key).await?;
            Ok(CandidateDelete::Deleted)
        })
    }

    /// Perform manifest CAS to remove deleted entries.
    ///
    /// Called once after all deletes complete when [`Self::reconciliation_required`]
    /// is true. The `deleted_keys` are the keys that were successfully deleted.
    fn reconcile_manifest(
        &self,
        deleted_keys: &[String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    /// Whether the caller must retain deleted keys for reconciliation.
    ///
    /// Store-only deletion has no manifest to update, so durable sweeps can
    /// keep memory bounded by the journal batch size. Implementations that
    /// maintain a secondary index keep the default and receive the complete
    /// durable key set at the reconciliation boundary.
    fn reconciliation_required(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DeletePolicy {
    snapshot_at: SystemTime,
    grace_period: Duration,
    force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "retained candidates must not be counted as deleted"]
pub enum CandidateDelete {
    Deleted,
    Retained,
}

/// A no-op deleter for dry-run mode and tests.
pub struct NullDeleter;

impl ObjectDeleter for NullDeleter {
    fn delete(
        &self,
        _key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn reconcile_manifest(
        &self,
        _deleted_keys: &[String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn reconciliation_required(&self) -> bool {
        false
    }
}

/// Object-store deleter used by production repo-scope remote GC.
pub struct StoreObjectDeleter {
    store: Store,
}

impl StoreObjectDeleter {
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

impl ObjectDeleter for StoreObjectDeleter {
    fn delete(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        let store = self.store.clone();
        let path = ObjectPath::from(key.to_owned());
        Box::pin(async move { store.delete(&path).await })
    }

    fn reconcile_manifest(
        &self,
        _deleted_keys: &[String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn reconciliation_required(&self) -> bool {
        false
    }

    fn delete_candidate<'a>(
        &'a self,
        object: &'a ObjectMeta,
        policy: DeletePolicy,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<CandidateDelete>> + Send + 'a>>
    {
        Box::pin(async move {
            let path = ObjectPath::from(object.key.clone());
            let current = match self.store.head(&path).await {
                Ok(current) => current,
                Err(CrabError::NotFound { .. }) => return Ok(CandidateDelete::Deleted),
                Err(error) => return Err(error),
            };
            let has_identity = object.e_tag.is_some() || object.version.is_some();
            if !has_identity {
                return Err(CrabError::Configuration {
                    key: "gc.object_identity".to_owned(),
                    origin: format!(
                        "provider returned no stable ETag or version for {}",
                        object.key
                    ),
                });
            }
            let identity_matches = object
                .e_tag
                .as_ref()
                .is_none_or(|e_tag| current.e_tag.as_ref() == Some(e_tag))
                && object
                    .version
                    .as_ref()
                    .is_none_or(|version| current.version.as_ref() == Some(version));
            let cutoff = policy.snapshot_at - policy.grace_period.max(MIN_GRACE_PERIOD);
            if !identity_matches
                || current.size != object.size
                || (!policy.force && SystemTime::from(current.last_modified) >= cutoff)
            {
                return Ok(CandidateDelete::Retained);
            }
            self.store.delete(&path).await?;
            Ok(CandidateDelete::Deleted)
        })
    }
}

/// List repo-local immutable objects that repo-scope remote GC may delete.
///
/// Shared `.crab/` dedup objects remain bucket-scoped because they need a
/// bucket-wide reachability proof across every registered repo.
pub async fn list_repo_gc_candidates(
    store: &Store,
    router: &StoreLayout,
) -> Result<(Vec<ObjectMeta>, ListOutcome)> {
    list_repo_gc_candidates_with_concurrency(store, router, DEFAULT_LIST_CONCURRENCY).await
}

async fn list_repo_gc_candidates_with_concurrency(
    store: &Store,
    router: &StoreLayout,
    concurrency: usize,
) -> Result<(Vec<ObjectMeta>, ListOutcome)> {
    let started = Instant::now();
    let parallelism = concurrency.max(1).min(REPO_GC_PREFIXES.len());
    let batches =
        futures_util::stream::iter(REPO_GC_PREFIXES.iter().copied().map(|prefix| async move {
            let object_prefix = router.repo_path(prefix);
            store
                .inner()
                .list(Some(&object_prefix))
                .try_collect()
                .await
                .map_err(CrabError::Storage)
        }))
        .buffer_unordered(parallelism)
        .try_collect::<Vec<Vec<object_store::ObjectMeta>>>()
        .await?;
    let candidates = batches
        .into_iter()
        .flatten()
        .map(|meta| ObjectMeta {
            key: meta.location.to_string(),
            size: meta.size,
            last_modified: meta.last_modified.into(),
            e_tag: meta.e_tag,
            version: meta.version,
            storage_class: None,
            transitioned_at: None,
        })
        .collect();

    Ok((
        candidates,
        ListOutcome {
            requests: REPO_GC_PREFIXES.len() as u64,
            parallelism,
            wall_seconds: started.elapsed().as_secs_f64(),
            failed_prefixes: Vec::new(),
        },
    ))
}

/// Streams repo-local LIST results directly into the durable candidate plan.
/// The old helper remains available to callers that need a preview vector;
/// destructive runs never retain the full candidate namespace in memory.
#[cfg(test)]
async fn plan_repo_gc_candidates_streaming(
    store: &Store,
    router: &StoreLayout,
    reachable_keys: &mut marks::DurableMarkReader,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    t0: SystemTime,
    grace_period: Duration,
    force: bool,
    journal: &mut journal::GcRunJournal,
) -> Result<ListOutcome> {
    let started = Instant::now();
    let cutoff = t0 - grace_period.max(MIN_GRACE_PERIOD);
    let mut batch = Vec::with_capacity(journal::DEFAULT_BATCH_SIZE);
    for prefix in REPO_GC_PREFIXES {
        check_cancelled(cancel)?;
        let object_prefix = router.repo_path(prefix);
        let mut objects = store.inner().list(Some(&object_prefix));
        while let Some(meta) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            next = objects.try_next() => next.map_err(CrabError::Storage)?,
        } {
            let object = ObjectMeta {
                key: meta.location.to_string(),
                size: meta.size,
                last_modified: meta.last_modified.into(),
                e_tag: meta.e_tag,
                version: meta.version,
                storage_class: None,
                transitioned_at: None,
            };
            if reachable_keys.contains(&object.key).await?
                || coordinator_protected_keys.contains(&object.key)
                || (!force && object.last_modified >= cutoff)
            {
                continue;
            }
            batch.push(object);
            if batch.len() == journal::DEFAULT_BATCH_SIZE {
                journal.append_candidates(&batch).await?;
                batch.clear();
            }
        }
    }
    if !batch.is_empty() {
        journal.append_candidates(&batch).await?;
    }
    journal.finish_plan().await?;
    Ok(ListOutcome {
        requests: REPO_GC_PREFIXES.len() as u64,
        parallelism: 1,
        wall_seconds: started.elapsed().as_secs_f64(),
        failed_prefixes: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// Main GC entry point
// ---------------------------------------------------------------------------

/// Run garbage collection.
///
/// Orchestrates the full GC flow: compute unreachable → grace filter →
/// confirm force → dry-run or delete → manifest CAS → log outcome.
///
/// The `cancel` token is checked between phases. On cancellation, partial
/// results are logged and the function returns `Err(CrabError::Cancelled)`.
///
/// # Errors
///
/// Returns [`CrabError::Cancelled`] on SIGINT, or propagates storage errors.
#[expect(
    clippy::too_many_arguments,
    reason = "GC orchestrator needs all these inputs; a context struct would just move the problem"
)]
pub async fn run_gc(
    args: &GcArgs,
    listed_objects: Vec<ObjectMeta>,
    reachable_keys: &HashSet<String, impl std::hash::BuildHasher>,
    coordinator_protected_keys: &HashSet<String, impl std::hash::BuildHasher>,
    shard_snapshot: &ShardListSnapshot,
    cancel: &CancellationToken,
    delete_concurrency: usize,
    grace_period: Duration,
    list_outcome: ListOutcome,
    deleter: &dyn ObjectDeleter,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
) -> Result<GcOutcome> {
    run_gc_impl(
        args,
        listed_objects,
        reachable_keys,
        coordinator_protected_keys,
        shard_snapshot,
        cancel,
        delete_concurrency,
        grace_period,
        list_outcome,
        deleter,
        jsonl_stream,
        None,
        None,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "The durable GC execution seam keeps storage, policy, cancellation, and output explicit"
)]
#[cfg(test)]
async fn finish_repo_gc_from_marks(
    args: &GcArgs,
    store: &Store,
    router: &StoreLayout,
    mut journal: journal::GcRunJournal,
    t0: SystemTime,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    grace_period: Duration,
    deleter: &dyn ObjectDeleter,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    sweep_lease: Option<&crate::maintenance::GcSweepLease>,
) -> Result<GcOutcome> {
    if journal.state().phase != journal::GcRunPhase::Planning {
        return Err(CrabError::Configuration {
            key: "gc.journal".to_owned(),
            origin: "durable repository GC can only seal a plan from the planning phase".to_owned(),
        });
    }
    let mut reachable_reader = marks::DurableMarkReader::new_keys(
        store.clone(),
        journal.marks_prefix(),
        "reachable-objects",
    );
    let list_outcome = plan_repo_gc_candidates_streaming(
        store,
        router,
        &mut reachable_reader,
        coordinator_protected_keys,
        cancel,
        t0,
        grace_period,
        args.force,
        &mut journal,
    )
    .await?;
    if sweep_lease.is_none() {
        let seal = crate::maintenance::GcSweepLease::acquire_for_run(
            store,
            router.repo_prefix(),
            &journal.state().run_id,
            cancel,
        )
        .await?;
        let roots = stream_repo_reachability(
            store,
            router,
            args.list_concurrency,
            coordinator_protected_keys,
            cancel,
            t0,
            grace_period,
            !args.force,
            None,
        )
        .await;
        let sealed = match roots {
            Ok(roots) => {
                journal.ensure_root_identity(&roots.root_identity)?;
                journal.seal_fence_epoch(seal.epoch()).await
            }
            Err(error) => Err(error),
        };
        let release = seal.release().await;
        match (sealed, release) {
            (Ok(()), Ok(())) => {}
            (Err(error), _) | (Ok(()), Err(error)) => return Err(error),
        }
    }
    let mut outcome = GcOutcome {
        list_requests: list_outcome.requests,
        list_parallelism: list_outcome.parallelism,
        list_wall_seconds: list_outcome.wall_seconds,
        dry_run: false,
        partial_enumeration: !list_outcome.failed_prefixes.is_empty(),
        ..GcOutcome::default()
    };
    for key in journal.deleted_keys().await? {
        match categorize_key(&key) {
            ObjectCategory::Pack => outcome.packs_deleted = outcome.packs_deleted.saturating_add(1),
            ObjectCategory::Xorb => outcome.xorbs_deleted = outcome.xorbs_deleted.saturating_add(1),
            ObjectCategory::Shard => {
                outcome.shards_deleted = outcome.shards_deleted.saturating_add(1)
            }
            ObjectCategory::Other => {}
        }
    }
    outcome.bytes_reclaimed = journal.deleted_bytes_reclaimed().await?;
    check_cancelled(cancel)?;
    let delete_outcome = execute_journaled_deletes(
        &mut journal,
        cancel,
        args.delete_concurrency,
        deleter,
        &mut outcome,
        jsonl_stream,
        sweep_lease
            .is_none()
            .then_some((store, router.repo_prefix())),
    )
    .await;
    if cancel.is_cancelled() {
        outcome.cancelled = true;
        outcome.log();
        return Err(CrabError::Cancelled);
    }
    check_cancelled(cancel)?;
    outcome.delete_failures = delete_outcome.failure_count;
    let reconciliation_error =
        if delete_outcome.first_error.is_none() && deleter.reconciliation_required() {
            deleter
                .reconcile_manifest(&delete_outcome.deleted_keys)
                .await
                .err()
        } else {
            None
        };
    outcome.reconciliation_failed = reconciliation_error.is_some();
    if delete_outcome.first_error.is_none() && reconciliation_error.is_none() {
        journal.complete().await?;
    }
    outcome.log();
    if let Some(source) = delete_outcome.first_error {
        if matches!(&source, CrabError::PushLockHeld { .. }) {
            return Err(source);
        }
        return Err(CrabError::GcPartialFailure {
            objects_deleted: delete_outcome.deleted_count,
            delete_failures: outcome.delete_failures,
            reconciliation_failed: outcome.reconciliation_failed,
            source: Box::new(source),
        });
    }
    if let Some(source) = reconciliation_error {
        return Err(CrabError::GcPartialFailure {
            objects_deleted: delete_outcome.deleted_count,
            delete_failures: outcome.delete_failures,
            reconciliation_failed: outcome.reconciliation_failed,
            source: Box::new(source),
        });
    }
    Ok(outcome)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The repository sweep boundary keeps the durable journal, root walk, policy, and lease explicit"
)]
#[cfg(test)]
async fn run_repo_gc_durable_streaming_roots(
    args: &GcArgs,
    store: &Store,
    router: &StoreLayout,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    grace_period: Duration,
    deleter: &dyn ObjectDeleter,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    sweep_lease: Option<&crate::maintenance::GcSweepLease>,
) -> Result<GcOutcome> {
    if args.force && !confirm_force(args)? {
        return Ok(GcOutcome {
            dry_run: false,
            ..GcOutcome::default()
        });
    }

    let (mut journal, t0, planning) = match args.resume_run_id.as_deref() {
        Some(run_id) => {
            let journal = journal::GcRunJournal::resume(
                store.clone(),
                router.repo_prefix(),
                run_id,
                "repo",
                router.repo_prefix(),
            )
            .await?;
            journal.ensure_policy(grace_period, args.force)?;
            let t0 = journal.snapshot_at()?;
            let planning = journal.state().phase == journal::GcRunPhase::Planning;
            (journal, t0, planning)
        }
        None => {
            let t0 = SystemTime::now();
            let journal = journal::GcRunJournal::start(
                store.clone(),
                router.repo_prefix(),
                "repo",
                router.repo_prefix(),
                t0,
                grace_period,
                args.force,
            )
            .await?;
            (journal, t0, true)
        }
    };

    if !planning {
        let roots = stream_repo_reachability(
            store,
            router,
            args.list_concurrency,
            coordinator_protected_keys,
            cancel,
            t0,
            grace_period,
            !args.force,
            None,
        )
        .await?;
        journal.ensure_root_identity(&roots.root_identity)?;
        return resume_gc_run(
            args,
            &mut journal,
            cancel,
            args.delete_concurrency,
            deleter,
            jsonl_stream,
            ListOutcome::default(),
            sweep_lease
                .is_none()
                .then_some((store, router.repo_prefix())),
        )
        .await;
    }

    if args.resume_run_id.is_some() {
        journal.reset_partial_plan().await?;
    }
    let mut reachable_marks = marks::DurableMarkWriter::new_keys(
        store.clone(),
        journal.marks_prefix(),
        "reachable-objects",
    );
    let roots = stream_repo_reachability(
        store,
        router,
        args.list_concurrency,
        coordinator_protected_keys,
        cancel,
        t0,
        grace_period,
        !args.force,
        Some(&mut reachable_marks),
    )
    .await?;
    reachable_marks.finish().await?;
    if journal.state().root_identity.is_empty() {
        journal.set_root_identity(&roots.root_identity).await?;
    } else {
        journal.ensure_root_identity(&roots.root_identity)?;
    }
    finish_repo_gc_from_marks(
        args,
        store,
        router,
        journal,
        t0,
        coordinator_protected_keys,
        cancel,
        grace_period,
        deleter,
        jsonl_stream,
        sweep_lease,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "GC implementation keeps the existing testable seam while adding an optional journal"
)]
async fn run_gc_impl(
    args: &GcArgs,
    listed_objects: Vec<ObjectMeta>,
    reachable_keys: &HashSet<String, impl std::hash::BuildHasher>,
    coordinator_protected_keys: &HashSet<String, impl std::hash::BuildHasher>,
    shard_snapshot: &ShardListSnapshot,
    cancel: &CancellationToken,
    delete_concurrency: usize,
    grace_period: Duration,
    list_outcome: ListOutcome,
    deleter: &dyn ObjectDeleter,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    mut journal: Option<&mut journal::GcRunJournal>,
    sweep: Option<(&Store, &str)>,
) -> Result<GcOutcome> {
    let t0 = SystemTime::now();
    let partial_enumeration = !list_outcome.failed_prefixes.is_empty();
    let mut outcome = GcOutcome {
        list_requests: list_outcome.requests,
        list_parallelism: list_outcome.parallelism,
        list_wall_seconds: list_outcome.wall_seconds,
        dry_run: args.dry_run,
        partial_enumeration,
        ..GcOutcome::default()
    };

    // Phase 1: Compute unreachable set.
    check_cancelled(cancel)?;
    let unreachable = compute_unreachable(
        listed_objects,
        reachable_keys,
        coordinator_protected_keys,
        shard_snapshot,
    );
    debug!(
        unreachable_count = unreachable.len(),
        "computed unreachable set"
    );

    // Phase 2: Grace-period filter.
    check_cancelled(cancel)?;
    let (to_delete, grace_skipped) =
        partition_grace_filter(&unreachable, t0, grace_period, args.force);
    debug!(
        to_delete_count = to_delete.len(),
        grace_skipped = grace_skipped.len(),
        "after grace-period filter"
    );

    // Emit warning events for grace-period skips in JSONL mode.
    if let Some(stream) = jsonl_stream
        && let Ok(mut s) = stream.lock()
    {
        for obj in &grace_skipped {
            let output = s.emit_warning(WarningPayload {
                code: "gc-grace-skip".to_owned(),
                message: format!("skipped (within grace period): {}", obj.key),
                path: Some(obj.key.clone()),
            });
            crate::core::output::report_progress_output(output);
        }
    }

    // Phase 3: Force confirmation.
    if args.force && !args.dry_run && !confirm_force(args)? {
        info!("force GC aborted by user");
        outcome.log();
        return Ok(outcome);
    }

    // Phase 4: Dry-run path — report only, no mutations.
    if args.dry_run {
        for obj in &to_delete {
            info!(key = %obj.key, size = obj.size, "would delete (dry-run)");
            tally(categorize_key(&obj.key), &mut outcome, obj.size);

            // Emit file_done per xorb considered in JSONL mode.
            if let Some(stream) = jsonl_stream
                && let Ok(mut s) = stream.lock()
            {
                let output = s.emit_file_done(FileDonePayload {
                    path: obj.key.clone(),
                    bytes: obj.size,
                    duration_ms: 0,
                    status: "skipped".to_owned(),
                });
                crate::core::output::report_progress_output(output);
            }
        }
        outcome.log();
        return Ok(outcome);
    }

    // Phase 5: Parallel deletes bounded by delete_concurrency.
    check_cancelled(cancel)?;
    let delete_outcome = if let Some(journal) = journal.as_deref_mut() {
        journal.plan(&to_delete).await?;
        execute_journaled_deletes(
            journal,
            cancel,
            delete_concurrency,
            deleter,
            &mut outcome,
            jsonl_stream,
            sweep,
        )
        .await
    } else {
        execute_deletes(
            &to_delete,
            cancel,
            delete_concurrency,
            deleter,
            &mut outcome,
            jsonl_stream,
            None,
        )
        .await
    };

    if cancel.is_cancelled() {
        outcome.cancelled = true;
        outcome.log();
        return Err(CrabError::Cancelled);
    }

    // Phase 6: Manifest CAS to remove deleted entries.
    check_cancelled(cancel)?;
    outcome.delete_failures = delete_outcome.failure_count;
    let reconciliation_error =
        if delete_outcome.first_error.is_none() && deleter.reconciliation_required() {
            deleter
                .reconcile_manifest(&delete_outcome.deleted_keys)
                .await
                .err()
        } else {
            None
        };
    outcome.reconciliation_failed = reconciliation_error.is_some();

    if reconciliation_error.is_none()
        && delete_outcome.first_error.is_none()
        && let Some(journal) = journal
    {
        journal.complete().await?;
    }

    // Phase 7: Log structured outcome.
    outcome.log();
    if let Some(source) = delete_outcome.first_error {
        if matches!(&source, CrabError::PushLockHeld { .. }) {
            return Err(source);
        }
        return Err(CrabError::GcPartialFailure {
            objects_deleted: delete_outcome.deleted_count,
            delete_failures: outcome.delete_failures,
            reconciliation_failed: outcome.reconciliation_failed,
            source: Box::new(source),
        });
    }
    if let Some(source) = reconciliation_error {
        return Err(CrabError::GcPartialFailure {
            objects_deleted: delete_outcome.deleted_count,
            delete_failures: outcome.delete_failures,
            reconciliation_failed: outcome.reconciliation_failed,
            source: Box::new(source),
        });
    }
    Ok(outcome)
}

/// Execute deletes with bounded concurrency, checking cancellation between
/// batches. Returns the list of successfully deleted keys.
///
/// Each chunk of size `concurrency` is issued in parallel via a semaphore,
/// then we wait for all deletes in the chunk to complete before moving to
/// the next one. This gives up to `concurrency`-way parallelism while
/// keeping results and cancellation coordinated batch-by-batch. The
/// This keeps the concurrency setting effective while preserving coordinated
/// cancellation and result accounting between batches.
struct DeleteOutcome {
    deleted_keys: Vec<String>,
    deleted_count: u64,
    failure_count: u64,
    first_error: Option<CrabError>,
}

async fn execute_journaled_deletes(
    journal: &mut journal::GcRunJournal,
    cancel: &CancellationToken,
    concurrency: usize,
    deleter: &dyn ObjectDeleter,
    outcome: &mut GcOutcome,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    sweep: Option<(&Store, &str)>,
) -> DeleteOutcome {
    let mut aggregate = DeleteOutcome {
        deleted_keys: Vec::new(),
        deleted_count: 0,
        failure_count: 0,
        first_error: None,
    };
    loop {
        let objects = match journal.next_batch().await {
            Ok(Some(objects)) => objects,
            Ok(None) => break,
            Err(error) => {
                aggregate.first_error = Some(error);
                break;
            }
        };
        let lease = match sweep {
            Some((store, domain)) => {
                match crate::maintenance::GcSweepLease::acquire_for_run(
                    store,
                    domain,
                    &journal.state().run_id,
                    cancel,
                )
                .await
                {
                    Ok(lease) => {
                        if let Err(error) = journal.ensure_next_fence_epoch(lease.epoch()) {
                            let _ = lease.release().await;
                            aggregate.first_error = Some(error);
                            break;
                        }
                        Some(lease)
                    }
                    Err(error) => {
                        aggregate.first_error = Some(error);
                        break;
                    }
                }
            }
            None => None,
        };
        let batch = execute_deletes(
            &objects,
            cancel,
            concurrency,
            deleter,
            outcome,
            jsonl_stream,
            Some(DeletePolicy {
                snapshot_at: match journal.snapshot_at() {
                    Ok(snapshot_at) => snapshot_at,
                    Err(error) => {
                        aggregate.first_error = Some(error);
                        if let Some(lease) = lease {
                            let _ = lease.release().await;
                        }
                        break;
                    }
                },
                grace_period: Duration::from_secs(journal.state().grace_secs),
                force: journal.state().force,
            }),
        )
        .await;
        aggregate.deleted_keys.extend(
            batch
                .deleted_keys
                .iter()
                .filter(|_| deleter.reconciliation_required())
                .cloned(),
        );
        aggregate.deleted_count = aggregate.deleted_count.saturating_add(batch.deleted_count);
        aggregate.failure_count = aggregate.failure_count.saturating_add(batch.failure_count);
        let batch_failed = batch.failure_count > 0 || batch.first_error.is_some();
        if aggregate.first_error.is_none() {
            aggregate.first_error = batch.first_error;
        }
        if cancel.is_cancelled() || batch_failed {
            if let Some(lease) = lease {
                if let Err(error) = lease.release().await
                    && aggregate.first_error.is_none()
                {
                    aggregate.first_error = Some(error);
                }
            }
            break;
        }
        if let Err(error) = check_cancelled(cancel) {
            aggregate.first_error = Some(error);
            if let Some(lease) = lease {
                let _ = lease.release().await;
            }
            break;
        }
        journal::crash_at("after-provider-delete");
        let bytes = batch
            .deleted_keys
            .iter()
            .filter_map(|key| objects.iter().find(|object| object.key == *key))
            .try_fold(0u64, |total, object| total.checked_add(object.size))
            .unwrap_or(u64::MAX);
        let fence_epoch = lease.as_ref().map(crate::maintenance::GcSweepLease::epoch);
        if let Err(error) = journal
            .complete_batch(&batch.deleted_keys, bytes, fence_epoch)
            .await
        {
            aggregate.first_error = Some(error);
            if let Some(lease) = lease {
                let _ = lease.release().await;
            }
            break;
        }
        if let Some(lease) = lease
            && let Err(error) = lease.release().await
        {
            aggregate.first_error = Some(error);
            break;
        }
    }
    aggregate
}

#[cfg(test)]
async fn resume_gc_run(
    args: &GcArgs,
    journal: &mut journal::GcRunJournal,
    cancel: &CancellationToken,
    delete_concurrency: usize,
    deleter: &dyn ObjectDeleter,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    list_outcome: ListOutcome,
    sweep: Option<(&Store, &str)>,
) -> Result<GcOutcome> {
    if args.dry_run {
        return Err(CrabError::Configuration {
            key: "gc.resume".to_owned(),
            origin: "a durable destructive GC run cannot be resumed as a dry-run".to_owned(),
        });
    }
    let mut outcome = GcOutcome {
        list_requests: list_outcome.requests,
        list_parallelism: list_outcome.parallelism,
        list_wall_seconds: list_outcome.wall_seconds,
        dry_run: false,
        partial_enumeration: !list_outcome.failed_prefixes.is_empty(),
        ..GcOutcome::default()
    };
    check_cancelled(cancel)?;
    let delete_outcome = execute_journaled_deletes(
        journal,
        cancel,
        delete_concurrency,
        deleter,
        &mut outcome,
        jsonl_stream,
        sweep,
    )
    .await;
    if cancel.is_cancelled() {
        outcome.cancelled = true;
        outcome.log();
        return Err(CrabError::Cancelled);
    }
    check_cancelled(cancel)?;
    outcome.delete_failures = delete_outcome.failure_count;
    let (objects_deleted, reconciliation_error) = if deleter.reconciliation_required() {
        if delete_outcome.first_error.is_none() {
            let mut all_deleted_keys = journal.deleted_keys().await?;
            all_deleted_keys.extend(delete_outcome.deleted_keys.iter().cloned());
            all_deleted_keys.sort_unstable();
            all_deleted_keys.dedup();
            let objects_deleted =
                u64::try_from(all_deleted_keys.len()).map_err(|_| CrabError::CorruptObject {
                    path: "gc/runs".to_owned(),
                    reason: "GC deleted-key count overflows".to_owned(),
                })?;
            let reconciliation_error = deleter.reconcile_manifest(&all_deleted_keys).await.err();
            (objects_deleted, reconciliation_error)
        } else {
            let objects_deleted = journal
                .deleted_key_count()
                .await?
                .saturating_add(delete_outcome.deleted_count);
            (objects_deleted, None)
        }
    } else {
        let objects_deleted = journal
            .deleted_key_count()
            .await?
            .saturating_add(delete_outcome.deleted_count);
        (objects_deleted, None)
    };
    outcome.reconciliation_failed = reconciliation_error.is_some();
    if delete_outcome.first_error.is_none() && reconciliation_error.is_none() {
        journal.complete().await?;
    }
    outcome.log();
    if let Some(source) = delete_outcome.first_error.or(reconciliation_error) {
        if matches!(&source, CrabError::PushLockHeld { .. }) {
            return Err(source);
        }
        return Err(CrabError::GcPartialFailure {
            objects_deleted,
            delete_failures: outcome.delete_failures,
            reconciliation_failed: outcome.reconciliation_failed,
            source: Box::new(source),
        });
    }
    Ok(outcome)
}

async fn execute_deletes(
    objects: &[ObjectMeta],
    cancel: &CancellationToken,
    concurrency: usize,
    deleter: &dyn ObjectDeleter,
    outcome: &mut GcOutcome,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    policy: Option<DeletePolicy>,
) -> DeleteOutcome {
    let mut deleted_keys = Vec::new();
    let mut deleted_count = 0u64;
    let mut failure_count = 0u64;
    let mut first_error = None;
    let start = Instant::now();
    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));

    for chunk in objects.chunks(concurrency.max(1)) {
        if cancel.is_cancelled() {
            break;
        }

        // Launch all deletes in this chunk concurrently.
        let mut tasks: Vec<_> = Vec::with_capacity(chunk.len());
        for obj in chunk {
            let permit = Arc::clone(&semaphore).acquire_owned().await;
            let object = obj.clone();
            tasks.push(async move {
                let _permit = permit;
                let t_start = Instant::now();
                let result = match policy {
                    Some(policy) => deleter.delete_candidate(&object, policy).await,
                    None => deleter
                        .delete(&object.key)
                        .await
                        .map(|()| CandidateDelete::Deleted),
                };
                (object.key, object.size, result, t_start.elapsed())
            });
        }

        // Collect results — tally outcome and emit events sequentially so
        // outcome/jsonl_stream remain single-writer.
        let results = futures_util::future::join_all(tasks).await;
        for (key, size, result, _elapsed) in results {
            match result {
                Ok(CandidateDelete::Deleted) => {
                    tally(categorize_key(&key), outcome, size);
                    deleted_keys.push(key.clone());
                    deleted_count = deleted_count.saturating_add(1);
                    debug!(key = %key, "deleted");

                    if let Some(stream) = jsonl_stream
                        && let Ok(mut s) = stream.lock()
                    {
                        let output = s.emit_file_done(FileDonePayload {
                            path: key,
                            bytes: size,
                            duration_ms: start.elapsed().as_millis() as u64,
                            status: "ok".to_owned(),
                        });
                        crate::core::output::report_progress_output(output);
                    }
                }
                Ok(CandidateDelete::Retained) => {
                    debug!(key = %key, "retained after delete-time revalidation");
                }
                Err(CrabError::NotFound { .. }) => {
                    // Deletes are idempotent across crash/retry boundaries.
                    tally(categorize_key(&key), outcome, size);
                    deleted_keys.push(key);
                    deleted_count = deleted_count.saturating_add(1);
                }
                Err(e) => {
                    warn!(key = %key, error = %e, "delete failed, skipping");
                    failure_count += 1;
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
    }

    DeleteOutcome {
        deleted_keys,
        deleted_count,
        failure_count,
        first_error,
    }
}

/// Production-ready parallel delete using `Arc<dyn ObjectDeleter>`.
///
/// Spawns up to `concurrency` tasks at a time via a semaphore. Each task
/// independently deletes one object. Results are aggregated via atomics. A
/// zero concurrency request is normalized to one so malformed or externally
/// supplied settings cannot panic while creating the semaphore or chunks.
pub async fn execute_deletes_parallel(
    objects: &[ObjectMeta],
    cancel: &CancellationToken,
    concurrency: usize,
    deleter: Arc<dyn ObjectDeleter>,
) -> (Vec<String>, DeleteStats) {
    let concurrency = concurrency.max(1);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let packs = Arc::new(AtomicU64::new(0));
    let xorbs = Arc::new(AtomicU64::new(0));
    let shards = Arc::new(AtomicU64::new(0));
    let bytes = Arc::new(AtomicU64::new(0));

    let deleted_keys = Arc::new(tokio::sync::Mutex::new(Vec::new()));

    for chunk in objects.chunks(concurrency) {
        if cancel.is_cancelled() {
            break;
        }

        let mut handles = Vec::with_capacity(chunk.len());

        for obj in chunk {
            let key = obj.key.clone();
            let size = obj.size;
            let category = categorize_key(&key);
            let sem = Arc::clone(&semaphore);
            let deleter = Arc::clone(&deleter);
            let packs = Arc::clone(&packs);
            let xorbs = Arc::clone(&xorbs);
            let shards = Arc::clone(&shards);
            let bytes_c = Arc::clone(&bytes);
            let del_keys = Arc::clone(&deleted_keys);

            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await;
                if let Ok(()) = deleter.delete(&key).await {
                    match category {
                        ObjectCategory::Pack => {
                            packs.fetch_add(1, Ordering::Relaxed);
                        }
                        ObjectCategory::Xorb => {
                            xorbs.fetch_add(1, Ordering::Relaxed);
                        }
                        ObjectCategory::Shard => {
                            shards.fetch_add(1, Ordering::Relaxed);
                        }
                        ObjectCategory::Other => {}
                    }
                    bytes_c.fetch_add(size, Ordering::Relaxed);
                    del_keys.lock().await.push(key);
                }
            }));
        }

        for handle in handles {
            let _ = handle.await;
        }
    }

    let stats = DeleteStats {
        packs: packs.load(Ordering::Relaxed),
        xorbs: xorbs.load(Ordering::Relaxed),
        shards: shards.load(Ordering::Relaxed),
        bytes: bytes.load(Ordering::Relaxed),
    };

    let keys = match Arc::try_unwrap(deleted_keys) {
        Ok(mutex) => mutex.into_inner(),
        Err(arc) => {
            // Fallback: block on the lock. This only happens if a spawned
            // task still holds a reference, which shouldn't occur after
            // joining all handles.
            arc.blocking_lock().clone()
        }
    };

    (keys, stats)
}

/// Aggregated delete statistics.
#[derive(Debug, Default)]
pub struct DeleteStats {
    pub packs: u64,
    pub xorbs: u64,
    pub shards: u64,
    pub bytes: u64,
}

// ---------------------------------------------------------------------------
// Manifest-aware reachability scan
// ---------------------------------------------------------------------------

/// Read the manifest pointer and follow content hashes to build the
/// reachable set of segmented shard/pack metadata objects.
///
/// Returns the manifest and the set of bulk manifest object keys that
/// are referenced by the current manifest pointer (e.g.
/// `{repo}/metadata/shard/indexes/{hash}.json` and referenced segments.
pub async fn reachable_bulk_objects_from_manifest(
    store: &Store,
    router: &StoreLayout,
) -> Result<(crate::metadata::manifest::Manifest, HashSet<String>)> {
    let (manifest, _etag) = crate::metadata::manifest::read_manifest(store, router).await?;
    let mut reachable = HashSet::new();

    extend_reachable_bulk_objects(store, router, &manifest, &mut reachable).await?;
    if let Some(path) = current_git_visibility_pending_root(router, &manifest) {
        reachable.insert(path);
    }

    debug!(
        reachable_bulk_objects = reachable.len(),
        generation = manifest.generation,
        "manifest reachability scan complete"
    );

    Ok((manifest, reachable))
}

async fn extend_reachable_bulk_objects(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
    reachable: &mut HashSet<String>,
) -> Result<()> {
    if !manifest.shard_index_hash.is_empty() {
        let path = router.repo_path(&crab_metadata::segmented::index_relative_path(
            crab_metadata::segmented::SegmentKind::Shard,
            &manifest.shard_index_hash,
        ));
        reachable.insert(path.as_ref().to_string());
        let index =
            crate::metadata::manifest::read_shard_index(store, router, &manifest.shard_index_hash)
                .await?;
        for segment in index.segments {
            reachable.insert(router.repo_path(&segment.path).as_ref().to_string());
        }
    }

    if !manifest.pack_index_hash.is_empty() {
        let path = router.repo_path(&crab_metadata::segmented::index_relative_path(
            crab_metadata::segmented::SegmentKind::Pack,
            &manifest.pack_index_hash,
        ));
        reachable.insert(path.as_ref().to_string());
        let index =
            crate::metadata::manifest::read_pack_index(store, router, &manifest.pack_index_hash)
                .await?;
        for segment in index.segments {
            reachable.insert(router.repo_path(&segment.path).as_ref().to_string());
        }
    }

    if let Some(ref hash) = manifest.commit_graph_hash {
        let path = router.bulk_manifest_path("commit-graph", hash);
        reachable.insert(path.as_ref().to_string());
    }

    if let Some(ref hash) = manifest.path_state_hash {
        let path = router.bulk_manifest_path("path-state", hash);
        reachable.insert(path.as_ref().to_string());
        let storage_layout = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let descriptor = crab_metadata::path_state::load_path_state_descriptor(
            store.as_storage(),
            &storage_layout,
            hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await?;
        for layer in descriptor.layers {
            reachable.insert(router.repo_path(&layer.path).as_ref().to_string());
        }
    } else {
        let storage_layout = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        if let Some(checkpoint) = crab_metadata::path_state::load_path_state_checkpoint_record(
            store.as_storage(),
            &storage_layout,
            &manifest.git_validation_digest,
        )
        .await?
        {
            reachable.insert(
                router
                    .repo_path(&crab_metadata::path_state::path_state_checkpoint_path(
                        &manifest.git_validation_digest,
                    ))
                    .as_ref()
                    .to_string(),
            );
            reachable.insert(
                router
                    .bulk_manifest_path("path-state", &checkpoint.descriptor_hash)
                    .as_ref()
                    .to_string(),
            );
            let descriptor = crab_metadata::path_state::load_path_state_descriptor(
                store.as_storage(),
                &storage_layout,
                &checkpoint.descriptor_hash,
                crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
            )
            .await?;
            for layer in descriptor.layers {
                reachable.insert(router.repo_path(&layer.path).as_ref().to_string());
            }
        }
    }

    if let Some(ref hash) = manifest.ref_registry_hash {
        let path = router.bulk_manifest_path("ref-registry", hash);
        reachable.insert(path.as_ref().to_string());
    }

    if !manifest.refs.is_empty() && !manifest.pack_index_hash.is_empty() {
        reachable.insert(
            router
                .git_visibility_path(&manifest.git_validation_digest)
                .as_ref()
                .to_string(),
        );
        reachable.insert(
            router
                .git_visibility_catalog_path(&manifest.git_validation_digest)
                .as_ref()
                .to_string(),
        );
        extend_shallow_closure_reachable(store, router, manifest, reachable).await?;
    }

    Ok(())
}

fn current_git_visibility_pending_root(
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
) -> Option<String> {
    (!manifest.refs.is_empty() && !manifest.pack_index_hash.is_empty()).then(|| {
        router
            .git_visibility_pending_path(&manifest.git_validation_digest)
            .as_ref()
            .to_owned()
    })
}

async fn extend_shallow_closure_reachable(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
    reachable: &mut HashSet<String>,
) -> Result<()> {
    let descriptor_path = router.shallow_closure_path(&manifest.git_validation_digest);
    match store.get_with_etag(&descriptor_path).await {
        Ok((bytes, _)) => {
            reachable.insert(descriptor_path.as_ref().to_owned());
            match crab_metadata::shallow_closure::decode_shallow_closure_descriptor(
                &bytes,
                descriptor_path.as_ref(),
            ) {
                Ok(descriptor) => {
                    for entry in descriptor.entries {
                        reachable.insert(router.repo_path(&entry.path).as_ref().to_owned());
                    }
                }
                Err(error) => {
                    warn!(
                        path = %descriptor_path,
                        error = %error,
                        "retaining all shallow closure entries after descriptor validation failure"
                    );
                    reachable.extend(
                        list_shallow_closure_entry_keys(store, router)
                            .await?
                            .into_iter(),
                    );
                }
            }
        }
        Err(CrabError::NotFound { .. }) => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

async fn list_shallow_closure_entry_keys(
    store: &Store,
    router: &StoreLayout,
) -> Result<Vec<String>> {
    let prefix = router.repo_path("metadata/shallow-closure/entries");
    let mut objects = store.inner().list(Some(&prefix));
    let mut keys = Vec::new();
    while let Some(object) = objects.try_next().await.map_err(CrabError::Storage)? {
        keys.push(object.location.as_ref().to_owned());
    }
    Ok(keys)
}

/// Read the manifest and build the repo-local object set that must survive GC.
#[cfg(test)]
pub async fn reachable_repo_objects_from_manifest(
    store: &Store,
    router: &StoreLayout,
) -> Result<(crate::metadata::manifest::Manifest, HashSet<String>)> {
    let snapshot = reachable_repo_objects_from_manifest_with_concurrency(
        store,
        router,
        DEFAULT_LIST_CONCURRENCY,
    )
    .await?;
    Ok((snapshot.manifest, snapshot.reachable_keys))
}

#[cfg(test)]
struct RepoGcReachability {
    manifest: crate::metadata::manifest::Manifest,
    reachable_keys: HashSet<String>,
    shard_snapshot: ShardListSnapshot,
    current_pack_keys: HashSet<String>,
}

#[derive(Default)]
#[cfg(test)]
struct ReachabilityDigest {
    count: u64,
    xor: [u8; 32],
    sum: [u8; 32],
}

#[cfg(test)]
impl ReachabilityDigest {
    fn add(&mut self, category: &str, value: &str) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(category.as_bytes());
        hasher.update(&[0]);
        hasher.update(value.as_bytes());
        let digest = hasher.finalize();
        for (index, byte) in digest.as_bytes().iter().copied().enumerate() {
            self.xor[index] ^= byte;
            self.sum[index] = self.sum[index].wrapping_add(byte);
        }
        self.count = self.count.saturating_add(1);
    }

    fn finish(self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.count.to_le_bytes());
        hasher.update(&self.xor);
        hasher.update(&self.sum);
        hasher.finalize().to_hex().to_string()
    }
}

/// Streams repository roots into a run-owned mark set while computing the
/// sealed root identity. The optional writer is absent when a deleting run is
/// resumed; in that case the same walk only revalidates the identity.
#[cfg(test)]
struct RepoReachabilitySink<'a> {
    writer: Option<&'a mut marks::DurableMarkWriter>,
    digest: &'a mut ReachabilityDigest,
    cancel: &'a CancellationToken,
}

#[cfg(test)]
impl RepoReachabilitySink<'_> {
    async fn add(&mut self, key: String) -> Result<()> {
        check_cancelled(self.cancel)?;
        self.digest.add("reachable", &key);
        if let Some(writer) = self.writer.as_deref_mut() {
            writer.add(&key).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
struct StreamedRepoRootSnapshot {
    root_identity: String,
}

/// Walks the repository roots without constructing a process-wide reachable
/// key set. Mark chunks are flushed by [`DurableMarkWriter`] as they fill.
#[cfg(test)]
async fn stream_repo_reachability(
    store: &Store,
    router: &StoreLayout,
    concurrency: usize,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    retention_at: SystemTime,
    grace_period: Duration,
    retain_generated_pack_cache: bool,
    mut writer: Option<&mut marks::DurableMarkWriter>,
) -> Result<StreamedRepoRootSnapshot> {
    check_cancelled(cancel)?;
    let snapshot = crate::metadata::manifest::read_repository_snapshot(store, router).await?;
    let manifest = snapshot.manifest;
    let mut digest = ReachabilityDigest::default();
    digest.add("generation", &manifest.generation.to_string());
    digest.add("git-validation", &manifest.git_validation_digest);
    digest.add("shard-index", &manifest.shard_index_hash);
    digest.add("pack-index", &manifest.pack_index_hash);
    let mut sink = RepoReachabilitySink {
        writer: writer.take(),
        digest: &mut digest,
        cancel,
    };

    stream_reachable_bulk_objects(store, router, &manifest, &mut sink).await?;
    if let Some(path) = current_git_visibility_pending_root(router, &manifest) {
        sink.add(path).await?;
    }
    if retain_generated_pack_cache {
        stream_generated_pack_cache_reachable(
            store,
            router,
            retention_at,
            grace_period,
            concurrency,
            &mut sink,
            cancel,
        )
        .await?;
    }
    stream_reachable_workflow_objects(store, router, &mut sink).await?;
    sink.add(router.manifest_path().as_ref().to_owned()).await?;

    for pack in &snapshot.journal.packs {
        for key in pack_object_keys(router, &pack.pack_id) {
            sink.add(key).await?;
        }
    }
    for edit in &snapshot.journal.ordered_edits {
        if let Some(hash) = &edit.visibility_evidence_hash {
            sink.add(router.git_visibility_edit_path(hash).as_ref().to_owned())
                .await?;
        }
    }

    // Journal objects remain recovery roots until the corresponding frontier
    // is compacted. Stream this prefix instead of collecting its listing.
    let journal_prefix = router.repo_path("refs/journal");
    let mut journal_objects = store.inner().list(Some(&journal_prefix));
    while let Some(object) = journal_objects
        .try_next()
        .await
        .map_err(CrabError::Storage)?
    {
        sink.add(object.location.as_ref().to_owned()).await?;
    }

    let storage_router =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    let mut history = crab_metadata::manifest_store::stream_manifest_history(
        store.as_storage(),
        &storage_router,
        concurrency,
    );
    while let Some(entry) = history.try_next().await.map_err(CrabError::from)? {
        sink.add(entry.path).await?;
        stream_reachable_bulk_objects(store, router, &entry.manifest, &mut sink).await?;
    }

    // Artifact validation already owns the registry/pending-promotion
    // contract. Its result is fed into the same durable sink so payloads and
    // manifests cannot be collected just because this path is streaming.
    let workflow_store = crab_workflow::WorkflowStore::from_storage(store.clone().into());
    let mut artifact_visitor = WorkflowArtifactReachabilityVisitor { sink: &mut sink };
    crab_workflow::visit_reachable_remote_artifact_objects(
        &workflow_store,
        router.repo_prefix(),
        &mut artifact_visitor,
    )
    .await?;

    for key in coordinator_protected_keys {
        digest.add("protected", key);
    }
    for hash in &snapshot.journal.shards {
        digest.add(
            "shard-snapshot",
            &format!("shards/{}/{hash}", &hash[..2.min(hash.len())]),
        );
    }
    Ok(StreamedRepoRootSnapshot {
        root_identity: digest.finish(),
    })
}

#[cfg(test)]
fn generated_pack_cache_artifact_key(
    router: &StoreLayout,
    descriptor_key: &str,
    bytes: &[u8],
) -> Result<String> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).map_err(|error| {
        CrabError::CorruptObject {
            path: descriptor_key.to_owned(),
            reason: format!("generated pack descriptor is not valid JSON: {error}"),
        }
    })?;
    let content_hash = value
        .get("content_hash")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| CrabError::CorruptObject {
            path: descriptor_key.to_owned(),
            reason: "generated pack descriptor has no content hash".to_owned(),
        })?;
    if content_hash.len() != 64
        || !content_hash
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
    {
        return Err(CrabError::CorruptObject {
            path: descriptor_key.to_owned(),
            reason: "generated pack descriptor has an invalid content hash".to_owned(),
        });
    }
    Ok(router
        .generated_pack_artifact_path(content_hash)
        .as_ref()
        .to_owned())
}

#[cfg(test)]
async fn extend_generated_pack_cache_reachable(
    store: &Store,
    router: &StoreLayout,
    retention_at: SystemTime,
    grace_period: Duration,
    concurrency: usize,
    reachable: &mut HashSet<String>,
) -> Result<()> {
    let cutoff = retention_at - grace_period.max(MIN_GRACE_PERIOD);
    let prefix = router.repo_path("generated-packs/v1/requests/");
    let mut descriptors = store.inner().list(Some(&prefix));
    let mut pending = FuturesUnordered::new();
    let limit = concurrency.max(1);
    let cancel = CancellationToken::new();
    let mut listing_done = false;

    loop {
        while !listing_done && pending.len() < limit {
            let Some(meta) = (tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                next = descriptors.try_next() => next.map_err(CrabError::Storage)?,
            }) else {
                listing_done = true;
                break;
            };
            let last_modified: SystemTime = meta.last_modified.into();
            if last_modified < cutoff {
                continue;
            }
            pending.push(resolve_generated_pack_cache_descriptor(
                store.clone(),
                router.clone(),
                meta,
                cutoff,
                cancel.clone(),
            ));
        }

        if pending.is_empty() {
            if listing_done {
                return Ok(());
            }
            continue;
        }

        let Some(result) = (tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = pending.next() => result,
        }) else {
            return Ok(());
        };
        let Some((descriptor_key, artifact_key)) = result? else {
            continue;
        };
        reachable.insert(descriptor_key);
        reachable.insert(artifact_key);
    }
}

#[cfg(test)]
async fn stream_generated_pack_cache_reachable(
    store: &Store,
    router: &StoreLayout,
    retention_at: SystemTime,
    grace_period: Duration,
    concurrency: usize,
    sink: &mut RepoReachabilitySink<'_>,
    cancel: &CancellationToken,
) -> Result<()> {
    let cutoff = retention_at - grace_period.max(MIN_GRACE_PERIOD);
    let prefix = router.repo_path("generated-packs/v1/requests/");
    let mut descriptors = store.inner().list(Some(&prefix));
    let mut pending = FuturesUnordered::new();
    let limit = concurrency.max(1);
    let mut listing_done = false;

    loop {
        while !listing_done && pending.len() < limit {
            let Some(meta) = (tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                next = descriptors.try_next() => next.map_err(CrabError::Storage)?,
            }) else {
                listing_done = true;
                break;
            };
            let last_modified: SystemTime = meta.last_modified.into();
            if last_modified < cutoff {
                continue;
            }
            pending.push(resolve_generated_pack_cache_descriptor(
                store.clone(),
                router.clone(),
                meta,
                cutoff,
                cancel.clone(),
            ));
        }

        if pending.is_empty() {
            if listing_done {
                return Ok(());
            }
            continue;
        }

        let Some(result) = (tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CrabError::Cancelled),
            result = pending.next() => result,
        }) else {
            return Ok(());
        };
        let Some((descriptor_key, artifact_key)) = result? else {
            continue;
        };
        sink.add(descriptor_key).await?;
        sink.add(artifact_key).await?;
    }
}

#[cfg(test)]
async fn resolve_generated_pack_cache_descriptor(
    store: Store,
    router: StoreLayout,
    meta: object_store::ObjectMeta,
    cutoff: SystemTime,
    cancel: CancellationToken,
) -> Result<Option<(String, String)>> {
    check_cancelled(&cancel)?;
    let last_modified: SystemTime = meta.last_modified.into();
    if last_modified < cutoff {
        return Ok(None);
    }
    let descriptor_key = meta.location.as_ref().to_owned();
    let (bytes, _) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(CrabError::Cancelled),
        result = store.get_with_etag_bounded(
            &meta.location,
            GENERATED_PACK_DESCRIPTOR_MAX_BYTES,
        ) => match result {
            Ok(value) => value,
            Err(CrabError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error),
        },
    };
    let artifact_key = generated_pack_cache_artifact_key(&router, &descriptor_key, &bytes)?;
    Ok(Some((descriptor_key, artifact_key)))
}

#[cfg(test)]
async fn stream_reachable_bulk_objects(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
    sink: &mut RepoReachabilitySink<'_>,
) -> Result<()> {
    if !manifest.shard_index_hash.is_empty() {
        sink.add(
            router
                .repo_path(&crab_metadata::segmented::index_relative_path(
                    crab_metadata::segmented::SegmentKind::Shard,
                    &manifest.shard_index_hash,
                ))
                .as_ref()
                .to_owned(),
        )
        .await?;
        let index =
            crate::metadata::manifest::read_shard_index(store, router, &manifest.shard_index_hash)
                .await?;
        for segment in index.segments {
            sink.add(router.repo_path(&segment.path).as_ref().to_owned())
                .await?;
        }
    }

    if !manifest.pack_index_hash.is_empty() {
        sink.add(
            router
                .repo_path(&crab_metadata::segmented::index_relative_path(
                    crab_metadata::segmented::SegmentKind::Pack,
                    &manifest.pack_index_hash,
                ))
                .as_ref()
                .to_owned(),
        )
        .await?;
        let index =
            crate::metadata::manifest::read_pack_index(store, router, &manifest.pack_index_hash)
                .await?;
        for segment in index.segments {
            sink.add(router.repo_path(&segment.path).as_ref().to_owned())
                .await?;
        }
        let storage_router = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let mut visitor = PackReachabilityVisitor { router, sink };
        crab_metadata::manifest_store::visit_bulk_pack_list(
            store.as_storage(),
            &storage_router,
            &manifest.pack_index_hash,
            &mut visitor,
        )
        .await
        .map_err(CrabError::from)?;
    }

    if let Some(hash) = &manifest.commit_graph_hash {
        sink.add(
            router
                .bulk_manifest_path("commit-graph", hash)
                .as_ref()
                .to_owned(),
        )
        .await?;
    }
    if let Some(hash) = &manifest.path_state_hash {
        sink.add(
            router
                .bulk_manifest_path("path-state", hash)
                .as_ref()
                .to_owned(),
        )
        .await?;
        let storage_layout = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let descriptor = crab_metadata::path_state::load_path_state_descriptor(
            store.as_storage(),
            &storage_layout,
            hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await?;
        for layer in descriptor.layers {
            sink.add(router.repo_path(&layer.path).as_ref().to_owned())
                .await?;
        }
    } else {
        let storage_layout = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        if let Some(checkpoint) = crab_metadata::path_state::load_path_state_checkpoint_record(
            store.as_storage(),
            &storage_layout,
            &manifest.git_validation_digest,
        )
        .await?
        {
            sink.add(
                router
                    .repo_path(&crab_metadata::path_state::path_state_checkpoint_path(
                        &manifest.git_validation_digest,
                    ))
                    .as_ref()
                    .to_owned(),
            )
            .await?;
            sink.add(
                router
                    .bulk_manifest_path("path-state", &checkpoint.descriptor_hash)
                    .as_ref()
                    .to_owned(),
            )
            .await?;
            let descriptor = crab_metadata::path_state::load_path_state_descriptor(
                store.as_storage(),
                &storage_layout,
                &checkpoint.descriptor_hash,
                crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
            )
            .await?;
            for layer in descriptor.layers {
                sink.add(router.repo_path(&layer.path).as_ref().to_owned())
                    .await?;
            }
        }
    }
    if let Some(hash) = &manifest.ref_registry_hash {
        sink.add(
            router
                .bulk_manifest_path("ref-registry", hash)
                .as_ref()
                .to_owned(),
        )
        .await?;
    }
    if !manifest.refs.is_empty() && !manifest.pack_index_hash.is_empty() {
        sink.add(
            router
                .git_visibility_path(&manifest.git_validation_digest)
                .as_ref()
                .to_owned(),
        )
        .await?;
        sink.add(
            router
                .git_visibility_catalog_path(&manifest.git_validation_digest)
                .as_ref()
                .to_owned(),
        )
        .await?;
        stream_shallow_closure_reachable(store, router, manifest, sink).await?;
    }
    Ok(())
}

#[cfg(test)]
async fn stream_shallow_closure_reachable(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
    sink: &mut RepoReachabilitySink<'_>,
) -> Result<()> {
    let descriptor_path = router.shallow_closure_path(&manifest.git_validation_digest);
    match store.get_with_etag(&descriptor_path).await {
        Ok((bytes, _)) => {
            sink.add(descriptor_path.as_ref().to_owned()).await?;
            match crab_metadata::shallow_closure::decode_shallow_closure_descriptor(
                &bytes,
                descriptor_path.as_ref(),
            ) {
                Ok(descriptor) => {
                    for entry in descriptor.entries {
                        sink.add(router.repo_path(&entry.path).as_ref().to_owned())
                            .await?;
                    }
                }
                Err(error) => {
                    warn!(
                        path = %descriptor_path,
                        error = %error,
                        "retaining all shallow closure entries after descriptor validation failure"
                    );
                    for key in list_shallow_closure_entry_keys(store, router).await? {
                        sink.add(key).await?;
                    }
                }
            }
        }
        Err(CrabError::NotFound { .. }) => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

#[cfg(test)]
fn pack_object_keys(router: &StoreLayout, pack_id: &str) -> [String; 5] {
    [
        router.pack_path(pack_id).as_ref().to_owned(),
        router.pack_index_path(pack_id).as_ref().to_owned(),
        router.pack_reverse_index_path(pack_id).as_ref().to_owned(),
        router.pack_metadata_path(pack_id).as_ref().to_owned(),
        router.pack_kind_metadata_path(pack_id).as_ref().to_owned(),
    ]
}

#[cfg(test)]
struct PackReachabilityVisitor<'router, 'sink, 'roots> {
    router: &'router StoreLayout,
    sink: &'sink mut RepoReachabilitySink<'roots>,
}

#[cfg(test)]
impl
    crab_metadata::segmented_store::AsyncRecordVisitor<
        crate::metadata::manifest::PackManifestEntry,
        CrabError,
    > for PackReachabilityVisitor<'_, '_, '_>
{
    fn visit<'a>(
        &'a mut self,
        pack: crate::metadata::manifest::PackManifestEntry,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            for key in pack_object_keys(self.router, &pack.pack_id) {
                self.sink.add(key).await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
struct WorkflowArtifactReachabilityVisitor<'sink, 'roots> {
    sink: &'sink mut RepoReachabilitySink<'roots>,
}

#[cfg(test)]
impl crab_workflow::RemoteArtifactReachabilityVisitor<CrabError>
    for WorkflowArtifactReachabilityVisitor<'_, '_>
{
    fn visit<'a>(&'a mut self, key: String) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move { self.sink.add(key).await })
    }
}

#[cfg(test)]
const MAX_WORKFLOW_ROOT_BODY_BYTES: usize = 8 * 1024 * 1024;

#[cfg(test)]
async fn stream_reachable_workflow_objects(
    store: &Store,
    router: &StoreLayout,
    sink: &mut RepoReachabilitySink<'_>,
) -> Result<()> {
    let stage_prefix = router.repo_path("refs/crab/stages/");
    let mut stage_refs = store.inner().list(Some(&stage_prefix));
    while let Some(object) = stage_refs.try_next().await.map_err(CrabError::Storage)? {
        let key = object.location.as_ref().to_owned();
        sink.add(key.clone()).await?;
        let relative = key
            .strip_prefix(&format!("{}/", router.repo_prefix()))
            .and_then(|value| value.strip_prefix("refs/crab/stages/"))
            .map(|value| value.trim_end_matches('/'))
            .ok_or_else(|| CrabError::CorruptObject {
                path: key.clone(),
                reason: "workflow stage ref is outside its repository namespace".to_owned(),
            })?;
        let stage_hash = crab_xet::hash::MerkleHash::from_hex(relative).map_err(|error| {
            CrabError::CorruptObject {
                path: key.clone(),
                reason: format!("invalid workflow stage ref hash: {error}"),
            }
        })?;
        let manifest_path =
            stream_workflow_stage_manifest(store, router, &stage_hash, sink).await?;
        let (body, _) = store.get_with_etag(&object.location).await?;
        if body.len() > MAX_WORKFLOW_ROOT_BODY_BYTES {
            return Err(CrabError::Configuration {
                key: "gc.workflow.root_bytes".to_owned(),
                origin: format!("workflow stage ref {} exceeds the bounded body budget", key),
            });
        }
        let target = std::str::from_utf8(&body).map_err(|error| CrabError::CorruptObject {
            path: key.clone(),
            reason: format!("workflow stage ref is not UTF-8: {error}"),
        })?;
        if target != manifest_path {
            return Err(CrabError::CorruptObject {
                path: key,
                reason: format!(
                    "workflow stage ref points to {target:?}, expected {manifest_path:?}"
                ),
            });
        }
    }

    for ref_prefix in ["refs/crab/exp/", "refs/crab/exp-meta/"] {
        let prefix = router.repo_path(ref_prefix);
        let mut refs = store.inner().list(Some(&prefix));
        while let Some(object) = refs.try_next().await.map_err(CrabError::Storage)? {
            let key = object.location.as_ref().to_owned();
            sink.add(key.clone()).await?;
            let raw_id = key
                .strip_prefix(&format!("{}/", router.repo_prefix()))
                .and_then(|value| value.strip_prefix(ref_prefix))
                .map(|value| value.trim_end_matches('/'))
                .ok_or_else(|| CrabError::CorruptObject {
                    path: key.clone(),
                    reason: "workflow experiment ref is outside its repository namespace"
                        .to_owned(),
                })?;
            let id = raw_id
                .parse::<crab_workflow::ExperimentId>()
                .map_err(|error| CrabError::CorruptObject {
                    path: key.clone(),
                    reason: format!("invalid workflow experiment ref: {error}"),
                })?;
            let experiment_prefix = router.repo_path(&format!("workflow/exp/{id}/"));
            let mut objects = store.inner().list(Some(&experiment_prefix));
            while let Some(object) = objects.try_next().await.map_err(CrabError::Storage)? {
                let object_key = object.location.as_ref().to_owned();
                sink.add(object_key.clone()).await?;
                if !object_key.ends_with("/stage-refs.json") {
                    continue;
                }
                let (body, _) = store.get_with_etag(&object.location).await?;
                if body.len() > MAX_WORKFLOW_ROOT_BODY_BYTES {
                    return Err(CrabError::Configuration {
                        key: "gc.workflow.root_bytes".to_owned(),
                        origin: format!(
                            "workflow stage refs {} exceed the bounded body budget",
                            object_key
                        ),
                    });
                }
                let stages: Vec<String> =
                    serde_json::from_slice(&body).map_err(|error| CrabError::CorruptObject {
                        path: object_key.clone(),
                        reason: format!("invalid experiment stage refs: {error}"),
                    })?;
                for stage in stages {
                    let stage_hash =
                        crab_xet::hash::MerkleHash::from_hex(&stage).map_err(|error| {
                            CrabError::CorruptObject {
                                path: object_key.clone(),
                                reason: format!("invalid experiment stage hash: {error}"),
                            }
                        })?;
                    stream_workflow_stage_manifest(store, router, &stage_hash, sink).await?;
                    sink.add(
                        router
                            .repo_path(&format!("refs/crab/stages/{}", stage_hash.hex()))
                            .as_ref()
                            .to_owned(),
                    )
                    .await?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
async fn stream_workflow_stage_manifest(
    store: &Store,
    router: &StoreLayout,
    stage_hash: &crab_xet::hash::MerkleHash,
    sink: &mut RepoReachabilitySink<'_>,
) -> Result<String> {
    let hex = stage_hash.hex();
    let manifest_path = router
        .repo_path(&format!("workflow/stages/{}/{}.json", &hex[..2], hex))
        .as_ref()
        .to_owned();
    sink.add(manifest_path.clone()).await?;
    let (body, _) = store
        .get_with_etag(&ObjectPath::from(manifest_path.as_str()))
        .await?;
    if body.len() > MAX_WORKFLOW_ROOT_BODY_BYTES {
        return Err(CrabError::Configuration {
            key: "gc.workflow.root_bytes".to_owned(),
            origin: format!(
                "workflow stage manifest {} exceeds the bounded body budget",
                manifest_path
            ),
        });
    }
    let entry: crab_workflow::StageCacheEntry =
        serde_json::from_slice(&body).map_err(|error| CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!("invalid workflow stage manifest JSON: {error}"),
        })?;
    crab_workflow::validate_stage_cache_entry(&entry).map_err(|error| {
        CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!("invalid workflow stage manifest: {error}"),
        }
    })?;
    if entry.stage_hash.as_hex() != hex {
        return Err(CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!(
                "workflow stage manifest hash is {}, expected {hex}",
                entry.stage_hash.as_hex()
            ),
        });
    }
    for output in crab_workflow::cached_artifacts(&entry) {
        match output.kind {
            crab_workflow::OutKind::File | crab_workflow::OutKind::Stdout => {
                sink.add(
                    router
                        .repo_path(&format!("workflow/xorbs/{}.xorb", output.file_hash))
                        .as_ref()
                        .to_owned(),
                )
                .await?;
            }
            crab_workflow::OutKind::Directory => {
                let Some(tree) = output.tree_manifest.as_ref() else {
                    return Err(CrabError::CorruptObject {
                        path: manifest_path.clone(),
                        reason: format!("directory output {:?} has no tree manifest", output.path),
                    });
                };
                for entry in tree.iter().filter(|entry| entry.kind == "file") {
                    sink.add(
                        router
                            .repo_path(&format!("workflow/xorbs/{}.xorb", entry.hash))
                            .as_ref()
                            .to_owned(),
                    )
                    .await?;
                }
            }
        }
    }
    Ok(manifest_path)
}

#[cfg(test)]
async fn reachable_repo_objects_from_manifest_with_concurrency(
    store: &Store,
    router: &StoreLayout,
    concurrency: usize,
) -> Result<RepoGcReachability> {
    reachable_repo_objects_from_manifest_with_options(
        store,
        router,
        concurrency,
        true,
        Duration::from_secs(24 * 3600),
    )
    .await
}

#[cfg(test)]
async fn reachable_repo_objects_from_manifest_with_options(
    store: &Store,
    router: &StoreLayout,
    concurrency: usize,
    retain_generated_pack_cache: bool,
    grace_period: Duration,
) -> Result<RepoGcReachability> {
    let snapshot = crate::metadata::manifest::read_repository_snapshot(store, router).await?;
    let manifest = snapshot.manifest;
    let mut reachable = HashSet::new();
    extend_reachable_bulk_objects(store, router, &manifest, &mut reachable).await?;
    if let Some(path) = current_git_visibility_pending_root(router, &manifest) {
        reachable.insert(path);
    }
    if retain_generated_pack_cache {
        extend_generated_pack_cache_reachable(
            store,
            router,
            SystemTime::now(),
            grace_period,
            concurrency,
            &mut reachable,
        )
        .await?;
    }
    extend_reachable_workflow_objects(store, router, &mut reachable).await?;
    reachable.insert(router.manifest_path().as_ref().to_string());

    let mut current_pack_keys = HashSet::new();
    for pack in &snapshot.journal.packs {
        insert_pack_objects(router, &pack.pack_id, &mut reachable);
        insert_pack_objects(router, &pack.pack_id, &mut current_pack_keys);
    }
    for edit in &snapshot.journal.ordered_edits {
        if let Some(hash) = &edit.visibility_evidence_hash {
            reachable.insert(router.git_visibility_edit_path(hash).as_ref().to_owned());
        }
    }
    // Journal metadata is the recovery root when publication succeeded but
    // derived manifest compaction did not. GC may compact it only with the
    // same frontier protocol as writers.
    for object in store.list_prefix(&router.repo_path("refs/journal")).await? {
        reachable.insert(object.location.as_ref().to_owned());
    }

    let storage_router =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_metadata::manifest_store::stream_manifest_history(
        store.as_storage(),
        &storage_router,
        concurrency,
    )
    .map(|entry| async move {
        let entry = entry.map_err(CrabError::from)?;
        let mut keys = HashSet::new();
        keys.insert(entry.path);
        extend_reachable_bulk_objects(store, router, &entry.manifest, &mut keys).await?;
        extend_reachable_pack_objects(store, router, &entry.manifest, &mut keys).await?;
        Ok::<_, CrabError>(keys)
    })
    .buffer_unordered(concurrency.max(1))
    .try_for_each(|keys| {
        reachable.extend(keys);
        futures_util::future::ready(Ok::<_, CrabError>(()))
    })
    .await?;

    let shard_snapshot = ShardListSnapshot {
        generation: manifest.generation,
        shard_keys: snapshot
            .journal
            .shards
            .iter()
            .map(|hash| format!("shards/{}/{hash}", &hash[..2.min(hash.len())]))
            .collect(),
    };
    Ok(RepoGcReachability {
        manifest,
        reachable_keys: reachable,
        shard_snapshot,
        current_pack_keys,
    })
}

#[cfg(test)]
async fn extend_reachable_pack_objects(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
    reachable: &mut HashSet<String>,
) -> Result<()> {
    if !manifest.pack_index_hash.is_empty() {
        let packs = crate::metadata::manifest::read_bulk_pack_list(
            store,
            router,
            &manifest.pack_index_hash,
        )
        .await?;
        for pack in packs {
            insert_pack_objects(router, &pack.pack_id, reachable);
        }
    }

    Ok(())
}

#[cfg(test)]
fn insert_pack_objects(router: &StoreLayout, pack_id: &str, reachable: &mut HashSet<String>) {
    reachable.insert(router.pack_path(pack_id).as_ref().to_owned());
    reachable.insert(router.pack_index_path(pack_id).as_ref().to_owned());
    reachable.insert(router.pack_reverse_index_path(pack_id).as_ref().to_owned());
    reachable.insert(router.pack_metadata_path(pack_id).as_ref().to_owned());
    reachable.insert(router.pack_kind_metadata_path(pack_id).as_ref().to_owned());
}

/// Add live workflow refs and their immutable objects to the repo mark set.
/// Workflow refs are the authoritative roots for stage-cache and experiment
/// namespaces; malformed roots abort the mark phase instead of allowing a
/// partially parsed live set to authorize deletion.
#[cfg(test)]
async fn extend_reachable_workflow_objects(
    store: &Store,
    router: &StoreLayout,
    reachable: &mut HashSet<String>,
) -> Result<()> {
    let mut stage_manifests_seen = HashSet::new();
    let stage_ref_prefix = router.repo_path("refs/crab/stages/");
    for object in store.list_prefix(&stage_ref_prefix).await? {
        let key = object.location.as_ref().to_owned();
        let Some(hash) = key
            .strip_prefix(&format!("{}/", router.repo_prefix()))
            .map(str::to_owned)
        else {
            continue;
        };
        reachable.insert(key);
        let Some(hash) = hash.strip_prefix("refs/crab/stages/") else {
            continue;
        };
        let hash = hash.trim_end_matches('/');
        let parsed = crab_xet::hash::MerkleHash::from_hex(hash).map_err(|error| {
            CrabError::CorruptObject {
                path: object.location.to_string(),
                reason: format!("invalid workflow stage ref hash: {error}"),
            }
        })?;
        let manifest_path = protect_workflow_stage_manifest(
            store,
            router,
            &parsed,
            reachable,
            &mut stage_manifests_seen,
        )
        .await?;
        let (ref_body, _) = store.get_with_etag(&object.location).await?;
        let ref_target =
            std::str::from_utf8(&ref_body).map_err(|error| CrabError::CorruptObject {
                path: object.location.to_string(),
                reason: format!("workflow stage ref is not UTF-8: {error}"),
            })?;
        if ref_target != manifest_path {
            return Err(CrabError::CorruptObject {
                path: object.location.to_string(),
                reason: format!(
                    "workflow stage ref points to {ref_target:?}, expected {manifest_path:?}"
                ),
            });
        }
    }

    let mut experiment_ids = HashSet::new();
    for ref_prefix in ["refs/crab/exp/", "refs/crab/exp-meta/"] {
        let prefix = router.repo_path(ref_prefix);
        for object in store.list_prefix(&prefix).await? {
            let key = object.location.as_ref().to_owned();
            reachable.insert(key.clone());
            let Some(raw_id) = key.strip_prefix(&format!("{}/", router.repo_prefix())) else {
                continue;
            };
            let Some(raw_id) = raw_id.strip_prefix(ref_prefix) else {
                continue;
            };
            let raw_id = raw_id.trim_end_matches('/');
            let id = raw_id
                .parse::<crab_workflow::ExperimentId>()
                .map_err(|error| CrabError::CorruptObject {
                    path: object.location.to_string(),
                    reason: format!("invalid workflow experiment ref: {error}"),
                })?;
            experiment_ids.insert(id.to_string());
        }
    }

    for id in experiment_ids {
        let prefix = router.repo_path(&format!("workflow/exp/{id}/"));
        for object in store.list_prefix(&prefix).await? {
            let key = object.location.as_ref().to_owned();
            reachable.insert(key.clone());
            if !key.ends_with("/stage-refs.json") {
                continue;
            }
            let (body, _) = store.get_with_etag(&object.location).await?;
            let stages: Vec<String> =
                serde_json::from_slice(&body).map_err(|error| CrabError::CorruptObject {
                    path: key.clone(),
                    reason: format!("invalid experiment stage refs: {error}"),
                })?;
            for stage in stages {
                let parsed = crab_xet::hash::MerkleHash::from_hex(&stage).map_err(|error| {
                    CrabError::CorruptObject {
                        path: key.clone(),
                        reason: format!("invalid experiment stage hash: {error}"),
                    }
                })?;
                protect_workflow_stage_manifest(
                    store,
                    router,
                    &parsed,
                    reachable,
                    &mut stage_manifests_seen,
                )
                .await?;
                reachable.insert(
                    router
                        .repo_path(&format!("refs/crab/stages/{}", parsed.hex()))
                        .as_ref()
                        .to_owned(),
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
async fn protect_workflow_stage_manifest(
    store: &Store,
    router: &StoreLayout,
    stage_hash: &crab_xet::hash::MerkleHash,
    reachable: &mut HashSet<String>,
    seen: &mut HashSet<String>,
) -> Result<String> {
    let hex = stage_hash.hex();
    let manifest_path = router
        .repo_path(&format!("workflow/stages/{}/{}.json", &hex[..2], hex))
        .as_ref()
        .to_owned();
    reachable.insert(manifest_path.clone());
    if !seen.insert(manifest_path.clone()) {
        return Ok(manifest_path);
    }

    let (body, _) = store
        .get_with_etag(&ObjectPath::from(manifest_path.as_str()))
        .await?;
    let entry: crab_workflow::StageCacheEntry =
        serde_json::from_slice(&body).map_err(|error| CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!("invalid workflow stage manifest JSON: {error}"),
        })?;
    crab_workflow::validate_stage_cache_entry(&entry).map_err(|error| {
        CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!("invalid workflow stage manifest: {error}"),
        }
    })?;
    if entry.stage_hash.as_hex() != hex {
        return Err(CrabError::CorruptObject {
            path: manifest_path.clone(),
            reason: format!(
                "workflow stage manifest hash is {}, expected {hex}",
                entry.stage_hash.as_hex()
            ),
        });
    }

    for output in crab_workflow::cached_artifacts(&entry) {
        match output.kind {
            crab_workflow::OutKind::File | crab_workflow::OutKind::Stdout => {
                reachable.insert(
                    router
                        .repo_path(&format!("workflow/xorbs/{}.xorb", output.file_hash))
                        .as_ref()
                        .to_owned(),
                );
            }
            crab_workflow::OutKind::Directory => {
                let Some(tree) = output.tree_manifest.as_ref() else {
                    return Err(CrabError::CorruptObject {
                        path: manifest_path.clone(),
                        reason: format!("directory output {:?} has no tree manifest", output.path),
                    });
                };
                for entry in tree {
                    if entry.kind == "file" {
                        reachable.insert(
                            router
                                .repo_path(&format!("workflow/xorbs/{}.xorb", entry.hash))
                                .as_ref()
                                .to_owned(),
                        );
                    }
                }
            }
        }
    }
    Ok(manifest_path)
}

/// Run remote repo-scope GC against the primary/write store.
pub async fn run_repo_remote_gc(
    args: &GcArgs,
    store: &Store,
    router: &StoreLayout,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    grace_period: Duration,
    _jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
) -> Result<GcOutcome> {
    if args.resume_run_id.is_some() {
        return Err(CrabError::Configuration {
            key: "gc.resume".to_owned(),
            origin: "protocol-v2 GC completes under one root fence and has no journal resume mode"
                .to_owned(),
        });
    }
    if args.force && !confirm_force(args)? {
        return Ok(GcOutcome::default());
    }
    check_cancelled(cancel)?;
    // Auth-issued view-local content has one repository owner. Its hint pages
    // need global admission before the repository sweep, matching publisher order.
    // An arbitrary explicit layout does not establish that ownership.
    let global = if !args.dry_run && owns_scoped_hint_pages(store, router) {
        Some(
            crate::maintenance::GcSweepLease::acquire(store, router.global_prefix(), cancel)
                .await?,
        )
    } else {
        None
    };
    let operation = run_capsule_gc(
        args,
        store,
        router,
        coordinator_protected_keys,
        cancel,
        grace_period,
    )
    .await;
    let release = match global {
        Some(lease) => lease.release().await,
        None => Ok(()),
    };
    match (operation, release) {
        (Ok(outcome), Ok(())) => Ok(outcome),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

fn owns_scoped_hint_pages<S>(store: &Store, layout: &crab_storage::StoreLayout<S>) -> bool {
    store.storage_scope().is_some_and(|scope| {
        !scope.repo_prefix.is_empty()
            && scope.repo_prefix == layout.repo_prefix()
            && scope.global_prefix == layout.global_prefix()
            && scope.global_prefix == format!("{}/.crab", scope.repo_prefix)
    })
}

async fn run_capsule_gc(
    args: &GcArgs,
    store: &Store,
    router: &StoreLayout,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    grace_period: Duration,
) -> Result<GcOutcome> {
    const FENCE_TTL: Duration = Duration::from_secs(60 * 60);

    let started = Instant::now();
    let snapshot_at = SystemTime::now();
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let sweep_lease = if args.dry_run {
        None
    } else {
        Some(crate::maintenance::GcSweepLease::acquire(store, router.repo_prefix(), cancel).await?)
    };
    let operation = async {
        let retirement_time = match &sweep_lease {
            Some(lease) => Some(lease.read_retention_time().await?),
            None => None,
        };
        let base = crab_write::capsule_protocol::open_root(&layout).await?;
        let fence_id = blake3::hash(uuid::Uuid::now_v7().as_bytes())
            .to_hex()
            .to_string();
        let expires_at_unix = snapshot_at
            .checked_add(FENCE_TTL)
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .ok_or_else(|| {
                CrabError::Internal("GC fence expiry cannot be represented".to_owned())
            })?;
        let fenced = if args.dry_run {
            base
        } else {
            crab_write::capsule_protocol::begin_gc(
                &layout,
                base,
                crab_metadata::capsule_protocol::GcFence::new(&fence_id, expires_at_unix)?,
            )
            .await?
        };
        // View loading can fail on missing or corrupt dependencies. Keep it
        // inside the cleanup boundary so failed admission cannot fence all
        // later publications indefinitely.
        let sweep = async {
            let view = crab_read::capsule_protocol::open_view_from_root_with_control(
                &layout,
                fenced.clone(),
                crab_read::capsule_protocol::CapsuleReadLimits {
                    max_capsule_bytes: u64::MAX,
                    max_frontier_bytes: u64::MAX,
                },
            )
            .await?;
            let snapshot = view.git_snapshot()?;
            let table_time = retirement_time
                .and_then(|time| u64::try_from(time).ok())
                .and_then(|seconds| {
                    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
                })
                .unwrap_or(snapshot_at);
            let table_objects =
                iceberg::candidates(&layout, &view, table_time, grace_period, cancel).await?;
            if let Some(lease) = &sweep_lease {
                lease.read_retention_time().await?;
            }
            sweep_capsule_objects(
                args,
                store,
                &layout,
                fenced.record().root(),
                view.capsule_run_pointers(),
                &snapshot.manifest,
                coordinator_protected_keys,
                cancel,
                snapshot_at,
                grace_period,
                started,
                retirement_time,
                table_objects,
            )
            .await
        }
        .await;
        if args.dry_run {
            return sweep;
        }
        let release = crab_write::capsule_protocol::end_gc(&layout, fenced, &fence_id).await;
        match (sweep, release) {
            (Ok(outcome), Ok(_)) => Ok(outcome),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error.into()),
        }
    }
    .await;
    let release = match sweep_lease {
        Some(lease) => lease.release().await,
        None => Ok(()),
    };
    match (operation, release) {
        (Ok(outcome), Ok(())) => Ok(outcome),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "GC sweep keeps its safety snapshot and policy explicit"
)]
async fn sweep_capsule_objects(
    args: &GcArgs,
    store: &Store,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &crab_metadata::capsule_protocol::RepositoryRoot,
    capsule_runs: &[crab_metadata::capsule_protocol::CapsulePointer],
    manifest: &crab_metadata::manifests::Manifest,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    snapshot_at: SystemTime,
    grace_period: Duration,
    started: Instant,
    retirement_time: Option<i64>,
    mut table_objects: Vec<object_store::ObjectMeta>,
) -> Result<GcOutcome> {
    let mut reachable = HashSet::new();
    let mut verified_catalogs = HashSet::new();
    if let Some(checkpoint) = root.checkpoint() {
        reachable.insert(
            layout
                .capsule_checkpoint_path(checkpoint.hash())
                .to_string(),
        );
        mark_layered_checkpoint_sources(layout, checkpoint, &mut reachable, &mut verified_catalogs)
            .await?;
    }
    reachable.extend(
        capsule_runs
            .iter()
            .map(|run| layout.capsule_path(run.hash()).to_string()),
    );
    let active_keys = reachable.clone();
    if let Some(history) = root.history() {
        let segments = crab_metadata::capsule_protocol::load_history_chain(
            layout,
            history,
            crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_SEGMENTS,
            crab_metadata::capsule_protocol::MAX_HISTORY_CHAIN_BYTES,
        )
        .await?;
        for segment in segments {
            reachable.insert(
                layout
                    .capsule_history_segment_path(segment.hash())
                    .to_string(),
            );
            reachable.insert(
                layout
                    .capsule_checkpoint_path(segment.checkpoint().hash())
                    .to_string(),
            );
            mark_layered_checkpoint_sources(
                layout,
                segment.checkpoint(),
                &mut reachable,
                &mut verified_catalogs,
            )
            .await?;
            reachable.extend(
                segment
                    .capsule_runs()
                    .iter()
                    .map(|run| layout.capsule_path(run.hash()).to_string()),
            );
        }
    }
    reachable.extend(coordinator_protected_keys.iter().cloned());
    mark_derived_index_objects(
        store.as_storage(),
        layout,
        manifest,
        &mut reachable,
        &mut verified_catalogs,
    )
    .await?;

    let readers = store.list_prefix(&layout.read_retention_prefix()).await?;
    let claims = read_retention::claims(layout, &readers, retirement_time).await?;
    // A reader may have captured a dropped ref before this root was fenced.
    // Until those captures retire, keep their table files even if no live ref names them.
    if !claims.is_empty() {
        table_objects.clear();
    }
    let reader_owners = claims.keys().cloned().collect::<HashSet<_>>();
    let reader_prefix = format!("{}/", layout.read_retention_prefix());
    for (owner, claim) in claims {
        let mut capture = crab_metadata::capsule_protocol::RetainedReadCapture::open(
            layout.clone(),
            &owner,
            root.repository_id(),
            claim.hash(),
            claim.size(),
        )
        .await?;
        if let Some(checkpoint) = capture.checkpoint() {
            reachable.insert(
                layout
                    .capsule_checkpoint_path(checkpoint.hash())
                    .to_string(),
            );
            mark_layered_checkpoint_sources(
                layout,
                checkpoint,
                &mut reachable,
                &mut verified_catalogs,
            )
            .await?;
        }
        while let Some(runs) = capture.next_runs().await? {
            reachable.extend(
                runs.iter()
                    .map(|run| layout.capsule_path(run.hash()).to_string()),
            );
        }
    }
    // A live claim protects its complete private descriptor chain. Unclaimed
    // uploads and terminal claims remain subject to the immutable-object grace.
    reachable.extend(
        readers
            .iter()
            .filter(|object| {
                object
                    .location
                    .as_ref()
                    .strip_prefix(&reader_prefix)
                    .and_then(|path| path.split_once('/'))
                    .is_some_and(|(owner, _)| reader_owners.contains(owner))
            })
            .map(|object| object.location.to_string()),
    );

    let scoped_hints = owns_scoped_hint_pages(store, layout);
    let hint_pages = if scoped_hints {
        // Authenticate the entire current page closure before selecting garbage.
        // Destructive sweeps hold global admission against hint-root publication.
        let (_, live) = crab_metadata::capsule_protocol::CapsuleChunkIndex::new(layout)
            .objects(layout.store(), u64::MAX)
            .await?;
        reachable.extend(live.into_iter().map(|(path, _)| path.to_string()));
        store
            .list_prefix(&layout.capsule_chunk_pages_prefix())
            .await?
    } else {
        Vec::new()
    };
    check_cancelled(cancel)?;

    let capsule_prefix = layout.repo_path("v2/capsules/");
    let checkpoint_prefix = layout.repo_path("v2/checkpoints/");
    let catalog_prefix = layout.capsule_catalog_prefix();
    let pack_layer_prefix = layout.repo_path("v2/pack-layers/");
    let history_prefix = layout.repo_path("v2/history/");
    let metadata_prefix = layout.repo_path("metadata/");
    let index_prefixes = ["path-state", "commit-graph", "git-object-index"]
        .map(|kind| format!("{metadata_prefix}/{kind}/"));
    let browse_root_prefix = layout.repo_path("v2/browse-roots/");
    let manifests_prefix = layout.repo_path("manifests/");
    let path_state_descriptor_prefix = layout.repo_path("manifests/path-state-");
    let commit_graph_descriptor_prefix = layout.repo_path("manifests/commit-graph-");
    let object_index_descriptor_prefix = layout.repo_path("manifests/git-object-index-");
    let first_page_prefix = layout.repo_path("manifests/first-page-");
    let (
        capsules,
        checkpoints,
        catalogs,
        pack_layers,
        history,
        metadata_objects,
        browse_root_objects,
        manifests,
    ) = tokio::try_join!(
        store.list_prefix(&capsule_prefix),
        store.list_prefix(&checkpoint_prefix),
        store.list_prefix(&catalog_prefix),
        store.list_prefix(&pack_layer_prefix),
        store.list_prefix(&history_prefix),
        store.list_prefix(&metadata_prefix),
        store.list_prefix(&browse_root_prefix),
        store.list_prefix(&manifests_prefix),
    )?;
    let source_head_prefix = format!("{}/", layout.capsule_source_heads_prefix());
    let source_heads = history
        .iter()
        .filter(|object| object.location.as_ref().starts_with(&source_head_prefix))
        .map(|object| object.location.clone())
        .collect::<Vec<_>>();
    // Source lifetime is established by publishers, independent of optional
    // browse readiness. Reuse the history enumeration rather than add another LIST.
    let retained =
        crab_metadata::capsule_protocol::load_retained_capsule_sources(layout, &source_heads)
            .await?;
    reachable.extend(retained.paths().iter().map(ToString::to_string));
    // One metadata scan covers derived index bodies. Lifetime roots belong to
    // protocol control; unrelated metadata never becomes a deletion candidate.
    let derived_index_objects = metadata_objects
        .into_iter()
        .filter(|object| {
            index_prefixes
                .iter()
                .any(|prefix| object.location.as_ref().starts_with(prefix))
        })
        .chain(browse_root_objects)
        .chain(hint_pages)
        .chain(manifests.into_iter().filter(|object| {
            let key = object.location.as_ref();
            key.starts_with(path_state_descriptor_prefix.as_ref())
                || key.starts_with(commit_graph_descriptor_prefix.as_ref())
                || key.starts_with(object_index_descriptor_prefix.as_ref())
                || key.starts_with(first_page_prefix.as_ref())
        }))
        .collect::<Vec<_>>();
    let derived_index_keys = derived_index_objects
        .iter()
        .map(|object| object.location.to_string())
        .collect::<HashSet<_>>();
    let cutoff = snapshot_at - grace_period.max(MIN_GRACE_PERIOD);
    // Classify the same unique source objects used by the sweep, not members
    // repeated across checkpoints. Provider sizes avoid extra payload reads.
    let mut accounting = GcOutcome::default();
    for object in capsules.iter().chain(&pack_layers) {
        let bytes = if active_keys.contains(object.location.as_ref()) {
            &mut accounting.active_pack_bytes
        } else if reachable.contains(object.location.as_ref()) {
            &mut accounting.retained_history_pack_bytes
        } else if SystemTime::from(object.last_modified) >= cutoff {
            &mut accounting.grace_period_pack_bytes
        } else {
            &mut accounting.collectible_pack_bytes
        };
        *bytes = bytes.saturating_add(object.size);
    }
    let table_keys = table_objects
        .iter()
        .map(|object| object.location.to_string())
        .collect::<HashSet<_>>();
    let candidates = capsules
        .into_iter()
        .chain(checkpoints)
        .chain(catalogs)
        .chain(pack_layers)
        .chain(history)
        .chain(derived_index_objects)
        .chain(readers)
        .chain(table_objects)
        .filter(|object| !reachable.contains(object.location.as_ref()))
        // Per-ref publications do not register in one shared writer object.
        // Snapshot readers may still hold an older head, so even forced GC
        // retains the immutable-object grace period instead of racing them.
        .filter(|object| SystemTime::from(object.last_modified) < cutoff)
        .collect::<Vec<_>>();
    if args.dry_run {
        accounting.derived_index_objects_deleted = candidates
            .iter()
            .filter(|object| derived_index_keys.contains(object.location.as_ref()))
            .count() as u64;
        accounting.table_objects_deleted = candidates
            .iter()
            .filter(|object| table_keys.contains(object.location.as_ref()))
            .count() as u64;
        accounting.packs_deleted = candidates.len() as u64
            - accounting.derived_index_objects_deleted
            - accounting.table_objects_deleted;
        accounting.bytes_reclaimed = candidates
            .iter()
            .fold(0u64, |bytes, object| bytes.saturating_add(object.size));
    } else {
        let deleter = StoreObjectDeleter::new(store.clone());
        let policy = DeletePolicy {
            snapshot_at,
            grace_period,
            // Keep the v2 reader grace at HEAD too: a same-content rewrite
            // may refresh Last-Modified without changing its ETag or size.
            force: false,
        };
        let concurrency = args.delete_concurrency.max(1);
        let objects = candidates
            .into_iter()
            .map(|object| ObjectMeta {
                key: object.location.to_string(),
                size: object.size,
                last_modified: SystemTime::from(object.last_modified),
                e_tag: object.e_tag,
                version: object.version,
                storage_class: None,
                transitioned_at: None,
            })
            .collect::<Vec<_>>();
        let mut deleted = GcOutcome::default();
        // A sent provider delete can finish after its request future is dropped.
        // Keep admission until the shared executor drains every admitted result,
        // including cancellation and returned errors.
        let result = execute_deletes(
            &objects,
            cancel,
            concurrency,
            &deleter,
            &mut deleted,
            None,
            Some(policy),
        )
        .await;
        check_cancelled(cancel)?;
        if let Some(error) = result.first_error {
            return Err(error);
        }
        accounting.derived_index_objects_deleted = result
            .deleted_keys
            .iter()
            .filter(|key| derived_index_keys.contains(key.as_str()))
            .count() as u64;
        accounting.table_objects_deleted = result
            .deleted_keys
            .iter()
            .filter(|key| table_keys.contains(key.as_str()))
            .count() as u64;
        accounting.packs_deleted = result.deleted_count
            - accounting.derived_index_objects_deleted
            - accounting.table_objects_deleted;
        // HEAD can retain objects whose identity or freshness changed after LIST.
        // Their planned bytes never enter the executor's reclaimed-byte count.
        accounting.bytes_reclaimed = deleted.bytes_reclaimed;
    }
    Ok(GcOutcome {
        list_requests: 9 + u64::from(scoped_hints),
        list_parallelism: 8,
        list_wall_seconds: started.elapsed().as_secs_f64(),
        dry_run: args.dry_run,
        ..accounting
    })
}

async fn mark_derived_index_objects(
    store: &crab_storage::Store,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    manifest: &crab_metadata::manifests::Manifest,
    reachable: &mut HashSet<String>,
    verified_catalogs: &mut HashSet<String>,
) -> Result<()> {
    let current = crab_metadata::capsule_protocol::load_browse_indexes(layout).await?;
    let roots = crab_metadata::capsule_protocol::load_retained_browse_indexes(layout).await?;
    if current
        .as_ref()
        .is_some_and(|current| !roots.iter().any(|root| root.indexes() == current))
    {
        return Err(CrabError::CorruptObject {
            path: layout.capsule_browse_indexes_path().to_string(),
            reason: "published browse indexes have no retained capture; rebuild browse indexes before GC".to_owned(),
        });
    }
    // Captured readers own original source ranges as well as cold index
    // pages. Repacking cannot substitute a new source behind those ranges.
    for root in roots {
        reachable.insert(layout.browse_retained_root_path(root.hash()).to_string());
        if let Some(pointer) = root.checkpoint() {
            mark_layered_checkpoint_sources(layout, pointer, reachable, verified_catalogs).await?;
        }
        reachable.extend(
            root.source_paths(layout)
                .into_iter()
                .map(|path| path.to_string()),
        );
        let indexes = root.indexes();
        let graph_hash = indexes.commit_graph_hash();
        let graph_path = layout.bulk_manifest_path("commit-graph", graph_hash);
        let graph = crab_metadata::split_commit_graph::load_split_commit_graph_descriptor(
            store,
            layout,
            graph_hash,
            crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
        )
        .await?;
        reachable.insert(graph_path.to_string());
        reachable.extend(
            graph
                .layers
                .iter()
                .map(|layer| layout.repo_path(&layer.path).to_string()),
        );

        if let Some(hash) = indexes.object_index_hash() {
            let paths = crab_metadata::git_object_locator::PagedGitObjectIndex::retained_paths(
                store,
                layout,
                hash,
                indexes.state_digest(),
                crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
            )
            .await?;
            reachable.extend(paths.into_iter().map(|path| path.to_string()));
        }

        if let Some(hash) = indexes.first_page_hash() {
            reachable.insert(layout.bulk_manifest_path("first-page", hash).to_string());
        }

        if let Some(path_state_hash) = indexes.path_state_hash() {
            let path_state_path = layout.bulk_manifest_path("path-state", path_state_hash);
            let path_state = crab_metadata::path_state::load_path_state_descriptor(
                store,
                layout,
                path_state_hash,
                crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
            )
            .await?;
            reachable.insert(path_state_path.to_string());
            reachable.extend(
                path_state
                    .layers
                    .iter()
                    .map(|layer| layout.repo_path(&layer.path).to_string()),
            );
        }
    }

    if let Some(checkpoint) = crab_metadata::path_state::load_path_state_checkpoint_record(
        store,
        layout,
        &manifest.git_validation_digest,
    )
    .await?
        && checkpoint.generation == manifest.generation
        && checkpoint.pack_index_hash == manifest.pack_index_hash
        && checkpoint.git_validation_digest == manifest.git_validation_digest
    {
        let descriptor_path = layout.bulk_manifest_path("path-state", &checkpoint.descriptor_hash);
        let descriptor = crab_metadata::path_state::load_path_state_descriptor(
            store,
            layout,
            &checkpoint.descriptor_hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await?;
        if descriptor.generation == manifest.generation
            && descriptor.pack_index_hash == manifest.pack_index_hash
            && descriptor.git_validation_digest == manifest.git_validation_digest
            && descriptor.commit_count == checkpoint.commit_count
        {
            reachable.insert(
                layout
                    .repo_path(&crab_metadata::path_state::path_state_checkpoint_path(
                        &manifest.git_validation_digest,
                    ))
                    .to_string(),
            );
            reachable.insert(descriptor_path.to_string());
            reachable.extend(
                descriptor
                    .layers
                    .iter()
                    .map(|layer| layout.repo_path(&layer.path).to_string()),
            );
        }
    }
    Ok(())
}

async fn mark_layered_checkpoint_sources(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    pointer: &crab_metadata::capsule_protocol::CheckpointPointer,
    reachable: &mut HashSet<String>,
    verified_catalogs: &mut HashSet<String>,
) -> Result<()> {
    let checkpoint =
        crab_metadata::capsule_protocol::load_layered_checkpoint_control(layout, pointer)
            .await
            .map_err(CrabError::from)?;
    if let Some(catalog) = checkpoint.catalog() {
        let path = layout.capsule_catalog_path(catalog.hash()).to_string();
        // Checkpoints and captured readers share immutable catalog subtrees.
        // Authenticate each root's complete closure before sweeping page objects.
        reachable.insert(path.clone());
        // Coordinator protection may have marked only the descriptor key.
        // Reachability alone does not prove its children were traversed.
        if verified_catalogs.insert(path) {
            reachable.extend(
                checkpoint
                    .catalog_objects(layout, u64::MAX)
                    .await?
                    .into_iter()
                    .map(|(path, _)| path.to_string()),
            );
        }
    }
    for source in checkpoint.sources() {
        let path = match source.kind() {
            crab_metadata::capsule_protocol::PackSourceKind::CapsuleRun => {
                layout.capsule_path(source.object_hash())
            }
            crab_metadata::capsule_protocol::PackSourceKind::PackLayer => {
                layout.capsule_pack_layer_path(source.object_hash())
            }
        };
        reachable.insert(path.to_string());
    }
    Ok(())
}

#[cfg(test)]
async fn run_repo_remote_gc_under_maintenance(
    args: &GcArgs,
    store: &Store,
    router: &StoreLayout,
    coordinator_protected_keys: &HashSet<String>,
    cancel: &CancellationToken,
    grace_period: Duration,
    jsonl_stream: Option<&std::sync::Mutex<JsonlStream<Stdout>>>,
    sweep_lease: Option<&crate::maintenance::GcSweepLease>,
) -> Result<GcOutcome> {
    let deleter = StoreObjectDeleter::new(store.clone());
    if !args.dry_run {
        return run_repo_gc_durable_streaming_roots(
            args,
            store,
            router,
            coordinator_protected_keys,
            cancel,
            grace_period,
            &deleter,
            jsonl_stream,
            sweep_lease,
        )
        .await;
    }

    let reachability_started = Instant::now();
    let reachability = reachable_repo_objects_from_manifest_with_options(
        store,
        router,
        args.list_concurrency,
        !args.force,
        grace_period,
    )
    .await?;
    let mut reachable_keys = reachability.reachable_keys;
    let workflow_store = crab_workflow::WorkflowStore::from_storage(store.clone().into());
    reachable_keys.extend(
        crab_workflow::reachable_remote_artifact_objects(&workflow_store, router.repo_prefix())
            .await?
            .into_iter(),
    );
    debug!(
        reachable_objects = reachable_keys.len(),
        wall_seconds = reachability_started.elapsed().as_secs_f64(),
        "repo GC reachability scan complete"
    );

    let (listed_objects, list_outcome) =
        list_repo_gc_candidates_with_concurrency(store, router, args.list_concurrency).await?;
    let pack_classes = classify_pack_storage(
        &listed_objects,
        &reachability.current_pack_keys,
        &reachable_keys,
        coordinator_protected_keys,
        grace_period,
        args.force,
    );

    let mut outcome = run_gc(
        args,
        listed_objects,
        &reachable_keys,
        coordinator_protected_keys,
        &reachability.shard_snapshot,
        cancel,
        args.delete_concurrency,
        grace_period,
        list_outcome,
        &deleter,
        jsonl_stream,
    )
    .await?;
    outcome.active_pack_bytes = pack_classes.active;
    outcome.retained_history_pack_bytes = pack_classes.retained;
    outcome.grace_period_pack_bytes = pack_classes.grace;
    outcome.collectible_pack_bytes = pack_classes.collectible;
    Ok(outcome)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg(test)]
struct PackStorageClasses {
    active: u64,
    retained: u64,
    grace: u64,
    collectible: u64,
}

#[cfg(test)]
fn classify_pack_storage(
    objects: &[ObjectMeta],
    current_pack_keys: &HashSet<String>,
    reachable_keys: &HashSet<String>,
    coordinator_protected_keys: &HashSet<String>,
    grace_period: Duration,
    force: bool,
) -> PackStorageClasses {
    let cutoff = SystemTime::now() - grace_period.max(MIN_GRACE_PERIOD);
    let mut classes = PackStorageClasses::default();
    for object in objects {
        if categorize_key(&object.key) != ObjectCategory::Pack {
            continue;
        }
        if current_pack_keys.contains(&object.key) {
            classes.active = classes.active.saturating_add(object.size);
        } else if reachable_keys.contains(&object.key)
            || coordinator_protected_keys.contains(&object.key)
        {
            classes.retained = classes.retained.saturating_add(object.size);
        } else if !force && object.last_modified >= cutoff {
            classes.grace = classes.grace.saturating_add(object.size);
        } else {
            classes.collectible = classes.collectible.saturating_add(object.size);
        }
    }
    classes
}

/// Build a shard-list snapshot from the manifest for GC T0 safety.
///
/// Reads the manifest's bulk shard-list and constructs a
/// [`ShardListSnapshot`] so that shards added after T0 are excluded
/// from the unreachable set.
pub async fn shard_snapshot_from_manifest(
    store: &Store,
    router: &StoreLayout,
    manifest: &crate::metadata::manifest::Manifest,
) -> Result<ShardListSnapshot> {
    let shard_hashes = if manifest.shard_index_hash.is_empty() {
        Vec::new()
    } else {
        crate::metadata::manifest::read_bulk_shard_list(store, router, &manifest.shard_index_hash)
            .await?
    };

    let shard_keys: HashSet<String> = shard_hashes
        .iter()
        .map(|h| format!("shards/{}/{h}", &h[..2.min(h.len())]))
        .collect();

    Ok(ShardListSnapshot {
        generation: manifest.generation,
        shard_keys,
    })
}

// ---------------------------------------------------------------------------
// GC compaction
// ---------------------------------------------------------------------------

/// Result of a GC compaction operation.
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct CompactionResult {
    /// Number of shard entries removed from the bulk shard-list.
    pub shards_removed: usize,
    /// Number of pack entries removed from the bulk pack-list.
    pub packs_removed: usize,
    /// Whether the manifest was updated (compaction produced smaller lists).
    pub manifest_updated: bool,
}

/// Compact the bulk shard-list and pack-list by removing entries that
/// are no longer reachable.
///
/// Builds new bulk lists excluding unreferenced entries, uploads them,
/// and CAS-updates the manifest pointer. Old bulk objects become
/// GC-eligible after the grace period.
///
/// # Errors
///
/// Returns errors from store operations or CAS conflicts.
#[cfg(test)]
pub async fn compact_bulk_lists(
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    reachable_shard_hashes: &HashSet<String, impl std::hash::BuildHasher>,
    reachable_pack_ids: &HashSet<String, impl std::hash::BuildHasher>,
) -> Result<CompactionResult> {
    let (manifest, etag) = crate::metadata::manifest::read_manifest(store, router).await?;

    // Read current segmented indexes.
    let current_shards = if manifest.shard_index_hash.is_empty() {
        Vec::new()
    } else {
        crate::metadata::manifest::read_bulk_shard_list(store, router, &manifest.shard_index_hash)
            .await?
    };

    let current_packs = if manifest.pack_index_hash.is_empty() {
        Vec::new()
    } else {
        crate::metadata::manifest::read_bulk_pack_list(store, router, &manifest.pack_index_hash)
            .await?
    };

    let orig_shard_count = current_shards.len();
    let orig_pack_count = current_packs.len();

    // Filter to only reachable entries.
    let compacted_shards: Vec<String> = current_shards
        .into_iter()
        .filter(|h| reachable_shard_hashes.contains(h))
        .collect();

    let compacted_packs: Vec<crate::metadata::manifest::PackManifestEntry> = current_packs
        .into_iter()
        .filter(|p| reachable_pack_ids.contains(&p.pack_id))
        .collect();

    let actual_shards_removed = orig_shard_count.saturating_sub(compacted_shards.len());
    let actual_packs_removed = orig_pack_count.saturating_sub(compacted_packs.len());

    if actual_shards_removed == 0 && actual_packs_removed == 0 {
        debug!("compaction: no entries to remove");
        return Ok(CompactionResult {
            shards_removed: 0,
            packs_removed: 0,
            manifest_updated: false,
        });
    }

    let next_generation = manifest.generation.saturating_add(1);
    let (new_shard_hash, _shard_index, shard_write) =
        crate::metadata::manifest::compact_shard_index(next_generation, &compacted_shards)?;
    let (new_pack_hash, _pack_index, pack_write) =
        crate::metadata::manifest::compact_pack_index(next_generation, &compacted_packs)?;
    let bulk = crate::metadata::manifest::BulkData {
        shard_index: shard_write,
        pack_index: pack_write,
    };
    crate::metadata::manifest::upload_segmented_bulk(store, router, &bulk).await?;

    // CAS-update the manifest pointer.
    let mut new_manifest = manifest;
    new_manifest.generation = next_generation;
    new_manifest.shard_index_hash = new_shard_hash;
    new_manifest.pack_index_hash = new_pack_hash;
    // The caller-provided reachable set is the compaction proof. Bind the
    // resulting exact pack inventory before the manifest CAS.
    new_manifest.seal_git_validation();

    crate::metadata::manifest::write_manifest_cas(store, router, &new_manifest, &etag).await?;

    info!(
        shards_removed = actual_shards_removed,
        packs_removed = actual_packs_removed,
        "compaction complete, manifest updated"
    );

    Ok(CompactionResult {
        shards_removed: actual_shards_removed,
        packs_removed: actual_packs_removed,
        manifest_updated: true,
    })
}

// ---------------------------------------------------------------------------
// Orphaned bulk manifest object cleanup
// ---------------------------------------------------------------------------

/// Identify and delete orphaned bulk manifest objects not referenced by
/// the current manifest pointer (`shard-list-{hash}` and
/// `pack-list-{hash}` objects under `{repo}/manifests/`).
///
/// Objects within the grace period are retained. Returns the number of
/// orphaned objects deleted (or would-be-deleted in dry-run).
pub async fn cleanup_orphaned_bulk_objects(
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    reachable_bulk_keys: &HashSet<String, impl std::hash::BuildHasher>,
    grace_period: Duration,
    dry_run: bool,
) -> Result<u64> {
    use futures_util::TryStreamExt;
    use object_store::ObjectStore;

    let manifests_prefix = router.repo_path("manifests/");
    let list_result = store.inner().list(Some(&manifests_prefix));

    let objects: Vec<_> = list_result.try_collect().await.map_err(|e| {
        CrabError::from(crab_storage::map_object_store_error(
            e,
            manifests_prefix.as_ref(),
        ))
    })?;

    let t0 = SystemTime::now();
    let cutoff = t0 - grace_period.max(MIN_GRACE_PERIOD);
    let mut deleted = 0u64;

    for meta in &objects {
        let key = meta.location.as_ref().to_string();

        if reachable_bulk_keys.contains(&key) {
            continue;
        }

        let last_modified: SystemTime = meta.last_modified.into();
        if last_modified >= cutoff {
            debug!(key = %key, "orphaned bulk object within grace period, skipping");
            continue;
        }

        if dry_run {
            info!(key = %key, "would delete orphaned bulk object (dry-run)");
            deleted += 1;
        } else {
            match store.delete(&meta.location).await {
                Ok(()) => {
                    info!(key = %key, "deleted orphaned bulk object");
                    deleted += 1;
                }
                Err(e) => {
                    warn!(key = %key, error = %e, "failed to delete orphaned bulk object");
                }
            }
        }
    }

    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingDeleter {
        fail_delete_for: Option<String>,
        fail_reconcile: bool,
    }

    impl ObjectDeleter for FailingDeleter {
        fn delete(
            &self,
            key: &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
            let should_fail = self.fail_delete_for.as_deref() == Some(key);
            Box::pin(async move {
                if should_fail {
                    return Err(CrabError::Internal("injected delete failure".to_owned()));
                }
                Ok(())
            })
        }

        fn reconcile_manifest(
            &self,
            _deleted_keys: &[String],
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
            let should_fail = self.fail_reconcile;
            Box::pin(async move {
                if should_fail {
                    return Err(CrabError::Internal(
                        "injected reconciliation failure".to_owned(),
                    ));
                }
                Ok(())
            })
        }
    }

    fn make_obj(key: &str, size: u64, age: Duration) -> ObjectMeta {
        ObjectMeta {
            key: key.to_string(),
            size,
            last_modified: SystemTime::now() - age,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }
    }

    #[tokio::test]
    async fn parallel_delete_normalizes_zero_concurrency() {
        use std::sync::Arc;

        let objects = vec![
            make_obj("packs/aa/pack", 10, Duration::from_secs(7200)),
            make_obj("xorbs/bb/xorb", 20, Duration::from_secs(7200)),
            make_obj("shards/cc/shard", 30, Duration::from_secs(7200)),
        ];
        let deleter: Arc<dyn ObjectDeleter> = Arc::new(FailingDeleter {
            fail_delete_for: None,
            fail_reconcile: false,
        });

        let (mut deleted_keys, stats) =
            execute_deletes_parallel(&objects, &CancellationToken::new(), 0, deleter).await;

        deleted_keys.sort_unstable();
        assert_eq!(
            deleted_keys,
            vec![
                "packs/aa/pack".to_owned(),
                "shards/cc/shard".to_owned(),
                "xorbs/bb/xorb".to_owned(),
            ]
        );
        assert_eq!(stats.packs, 1);
        assert_eq!(stats.xorbs, 1);
        assert_eq!(stats.shards, 1);
        assert_eq!(stats.bytes, 60);
    }

    fn make_obj_at(key: &str, size: u64, time: SystemTime) -> ObjectMeta {
        ObjectMeta {
            key: key.to_string(),
            size,
            last_modified: time,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }
    }

    // --- Grace-period filter ---

    #[test]
    fn grace_filter_retains_recent_objects() {
        let t0 = SystemTime::now();
        let grace = Duration::from_secs(24 * 3600);
        let recent = make_obj_at("xorbs/ab/obj1", 100, t0 - Duration::from_secs(3600));
        let result = apply_grace_filter(vec![recent], t0, grace, false);
        assert!(result.is_empty(), "recent object should be retained");
    }

    #[test]
    fn grace_filter_deletes_old_objects() {
        let t0 = SystemTime::now();
        let grace = Duration::from_secs(24 * 3600);
        let old = make_obj_at("xorbs/ab/obj2", 200, t0 - Duration::from_secs(48 * 3600));
        let result = apply_grace_filter(vec![old], t0, grace, false);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].key, "xorbs/ab/obj2");
    }

    #[test]
    fn grace_filter_force_bypasses_grace() {
        let t0 = SystemTime::now();
        let grace = Duration::from_secs(24 * 3600);
        let recent = make_obj_at("xorbs/ab/obj3", 50, t0 - Duration::from_secs(1));
        let result = apply_grace_filter(vec![recent], t0, grace, true);
        assert_eq!(result.len(), 1, "force should bypass grace period");
    }

    #[test]
    fn grace_filter_clamps_to_minimum_one_hour() {
        let t0 = SystemTime::now();
        let grace = Duration::from_secs(10);
        let obj = make_obj_at("xorbs/ab/obj4", 100, t0 - Duration::from_secs(1800));
        let result = apply_grace_filter(vec![obj], t0, grace, false);
        assert!(result.is_empty(), "should be retained by clamped 1h grace");
    }

    #[test]
    fn grace_filter_empty_input() {
        let t0 = SystemTime::now();
        let result = apply_grace_filter(vec![], t0, Duration::from_secs(3600), false);
        assert!(result.is_empty());
    }

    // --- Unreachable set computation ---

    #[test]
    fn unreachable_excludes_reachable_keys() {
        let reachable: HashSet<String> = ["xorbs/ab/obj1", "packs/cd/pack1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: HashSet::new(),
        };
        let protected: HashSet<String> = HashSet::new();
        let listed = vec![
            make_obj("xorbs/ab/obj1", 100, Duration::from_secs(3600)),
            make_obj("xorbs/ef/obj2", 200, Duration::from_secs(3600)),
            make_obj("packs/cd/pack1", 300, Duration::from_secs(3600)),
        ];
        let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
        assert_eq!(unreachable.len(), 1);
        assert_eq!(unreachable[0].key, "xorbs/ef/obj2");
    }

    #[test]
    fn unreachable_excludes_post_t0_shards() {
        let reachable: HashSet<String> = HashSet::new();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: ["shards/ab/shard1"].iter().map(|s| s.to_string()).collect(),
        };
        let protected: HashSet<String> = HashSet::new();
        let listed = vec![
            make_obj("shards/ab/shard1", 100, Duration::from_secs(3600)),
            make_obj("shards/cd/shard2", 200, Duration::from_secs(60)),
        ];
        let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
        assert_eq!(unreachable.len(), 1);
        assert_eq!(unreachable[0].key, "shards/ab/shard1");
    }

    #[test]
    fn unreachable_non_shard_objects_not_filtered_by_snapshot() {
        let reachable: HashSet<String> = HashSet::new();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: HashSet::new(),
        };
        let protected: HashSet<String> = HashSet::new();
        let listed = vec![
            make_obj("xorbs/ab/obj1", 100, Duration::from_secs(60)),
            make_obj("packs/cd/pack1", 200, Duration::from_secs(60)),
        ];
        let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
        assert_eq!(unreachable.len(), 2);
    }

    #[test]
    fn unreachable_excludes_coordinator_protected_keys() {
        let reachable: HashSet<String> = HashSet::new();
        let protected: HashSet<String> = ["xorbs/ab/pending", "packs/cd/committed"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: HashSet::new(),
        };
        let listed = vec![
            make_obj("xorbs/ab/pending", 100, Duration::from_secs(3600)),
            make_obj("packs/cd/committed", 200, Duration::from_secs(3600)),
            make_obj("xorbs/ef/free", 300, Duration::from_secs(3600)),
        ];

        let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);

        assert_eq!(unreachable.len(), 1);
        assert_eq!(unreachable[0].key, "xorbs/ef/free");
    }

    // --- Key categorization ---

    #[test]
    fn categorize_key_identifies_dimensions() {
        assert_eq!(categorize_key("packs/ab/pack1"), ObjectCategory::Pack);
        assert_eq!(categorize_key("xorbs/cd/xorb1"), ObjectCategory::Xorb);
        assert_eq!(categorize_key("shards/ef/shard1"), ObjectCategory::Shard);
        assert_eq!(categorize_key("file-index/gh/fi1"), ObjectCategory::Other);
    }

    #[test]
    fn pack_storage_classes_separate_active_history_grace_and_collectible() {
        let objects = vec![
            make_obj("packs/aa/active.pack", 10, Duration::from_secs(48 * 3600)),
            make_obj("packs/bb/history.pack", 20, Duration::from_secs(48 * 3600)),
            make_obj("packs/cc/grace.pack", 30, Duration::from_secs(30)),
            make_obj("packs/dd/collect.pack", 40, Duration::from_secs(48 * 3600)),
        ];
        let current = HashSet::from(["packs/aa/active.pack".to_owned()]);
        let reachable = HashSet::from([
            "packs/aa/active.pack".to_owned(),
            "packs/bb/history.pack".to_owned(),
        ]);

        let classes = classify_pack_storage(
            &objects,
            &current,
            &reachable,
            &HashSet::new(),
            Duration::from_secs(3600),
            false,
        );

        assert_eq!(
            classes,
            PackStorageClasses {
                active: 10,
                retained: 20,
                grace: 30,
                collectible: 40,
            }
        );
    }

    // --- Dry-run ---

    #[tokio::test]
    async fn dry_run_produces_zero_actual_deletes() {
        let args = GcArgs {
            dry_run: true,
            force: false,
            yes: false,
            ..GcArgs::default()
        };
        let objects = vec![
            make_obj("xorbs/ab/obj1", 100, Duration::from_secs(48 * 3600)),
            make_obj("packs/cd/pack1", 200, Duration::from_secs(48 * 3600)),
            make_obj("shards/ef/shard1", 300, Duration::from_secs(48 * 3600)),
        ];
        let reachable: HashSet<String> = HashSet::new();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: ["shards/ef/shard1"].iter().map(|s| s.to_string()).collect(),
        };
        let protected: HashSet<String> = HashSet::new();
        let cancel = CancellationToken::new();
        let list_outcome = ListOutcome {
            requests: 256,
            parallelism: 32,
            wall_seconds: 1.5,
            failed_prefixes: Vec::new(),
        };
        let deleter = NullDeleter;

        let outcome = run_gc(
            &args,
            objects,
            &reachable,
            &protected,
            &snapshot,
            &cancel,
            64,
            Duration::from_secs(24 * 3600),
            list_outcome,
            &deleter,
            None,
        )
        .await
        .expect("dry-run should succeed");

        assert!(outcome.dry_run);
        assert_eq!(outcome.xorbs_deleted, 1);
        assert_eq!(outcome.packs_deleted, 1);
        assert_eq!(outcome.shards_deleted, 1);
        assert_eq!(outcome.bytes_reclaimed, 600);
    }

    // --- Cancellation ---

    #[tokio::test]
    async fn cancellation_before_delete_returns_cancelled() {
        let args = GcArgs::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let reachable: HashSet<String> = HashSet::new();
        let protected: HashSet<String> = HashSet::new();

        let result = run_gc(
            &args,
            vec![],
            &reachable,
            &protected,
            &ShardListSnapshot {
                generation: 0,
                shard_keys: HashSet::new(),
            },
            &cancel,
            64,
            Duration::from_secs(3600),
            ListOutcome::default(),
            &NullDeleter,
            None,
        )
        .await;

        assert!(matches!(result, Err(CrabError::Cancelled)));
    }

    // --- GcOutcome ---

    #[test]
    fn outcome_default_is_zeroed() {
        let o = GcOutcome::default();
        assert_eq!(o.packs_deleted, 0);
        assert_eq!(o.xorbs_deleted, 0);
        assert_eq!(o.shards_deleted, 0);
        assert_eq!(o.bytes_reclaimed, 0);
        assert!(!o.dry_run);
        assert!(!o.cancelled);
    }

    // --- Force confirmation ---

    #[test]
    fn confirm_force_returns_true_when_not_force() {
        let args = GcArgs::default();
        assert!(confirm_force(&args).expect("should succeed"));
    }

    #[test]
    fn confirm_force_with_yes_flag() {
        let args = GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        };
        assert!(confirm_force(&args).expect("should succeed with --yes"));
    }

    // --- Full GC flow with deletes ---

    #[tokio::test]
    async fn gc_deletes_unreachable_objects() {
        let args = GcArgs::default();
        let objects = vec![
            make_obj("xorbs/ab/obj1", 100, Duration::from_secs(48 * 3600)),
            make_obj("xorbs/ab/obj2", 200, Duration::from_secs(48 * 3600)),
            make_obj("packs/cd/pack1", 300, Duration::from_secs(48 * 3600)),
        ];
        let reachable: HashSet<String> = ["xorbs/ab/obj1"].iter().map(|s| s.to_string()).collect();
        let protected: HashSet<String> = HashSet::new();
        let snapshot = ShardListSnapshot {
            generation: 1,
            shard_keys: HashSet::new(),
        };
        let cancel = CancellationToken::new();
        let deleter = NullDeleter;

        let outcome = run_gc(
            &args,
            objects,
            &reachable,
            &protected,
            &snapshot,
            &cancel,
            64,
            Duration::from_secs(24 * 3600),
            ListOutcome::default(),
            &deleter,
            None,
        )
        .await
        .expect("gc should succeed");

        assert!(!outcome.dry_run);
        assert_eq!(outcome.xorbs_deleted, 1);
        assert_eq!(outcome.packs_deleted, 1);
        assert_eq!(outcome.bytes_reclaimed, 500);
    }

    #[tokio::test]
    async fn gc_returns_error_when_any_delete_fails() {
        let objects = vec![
            make_obj("xorbs/ab/good", 100, Duration::from_secs(48 * 3600)),
            make_obj("xorbs/ab/bad", 200, Duration::from_secs(48 * 3600)),
        ];
        let deleter = FailingDeleter {
            fail_delete_for: Some("xorbs/ab/bad".to_owned()),
            fail_reconcile: false,
        };

        let result = run_gc(
            &GcArgs::default(),
            objects,
            &HashSet::<String>::new(),
            &HashSet::<String>::new(),
            &ShardListSnapshot {
                generation: 0,
                shard_keys: HashSet::new(),
            },
            &CancellationToken::new(),
            2,
            Duration::from_secs(3600),
            ListOutcome::default(),
            &deleter,
            None,
        )
        .await;

        assert!(matches!(
            result,
            Err(CrabError::GcPartialFailure {
                objects_deleted: 1,
                delete_failures: 1,
                reconciliation_failed: false,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn gc_returns_error_when_reconciliation_fails() {
        let deleter = FailingDeleter {
            fail_delete_for: None,
            fail_reconcile: true,
        };

        let result = run_gc(
            &GcArgs::default(),
            vec![make_obj(
                "packs/ab/good",
                100,
                Duration::from_secs(48 * 3600),
            )],
            &HashSet::<String>::new(),
            &HashSet::<String>::new(),
            &ShardListSnapshot {
                generation: 0,
                shard_keys: HashSet::new(),
            },
            &CancellationToken::new(),
            1,
            Duration::from_secs(3600),
            ListOutcome::default(),
            &deleter,
            None,
        )
        .await;

        assert!(matches!(
            result,
            Err(CrabError::GcPartialFailure {
                objects_deleted: 1,
                delete_failures: 0,
                reconciliation_failed: true,
                ..
            })
        ));
    }

    // --- Manifest-aware GC reachability (Task 8.4) ---

    #[tokio::test]
    async fn gc_identifies_unreachable_objects_via_manifest() {
        use crate::metadata::manifest::{
            BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
            create_manifest, read_manifest, upload_segmented_bulk, write_manifest_cas,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use bytes::Bytes;
        use crab_metadata::path_state::{
            PathStateCheckpoint, load_path_state_descriptor, path_state_checkpoint_path,
        };
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());

        // Create a manifest with known shard and pack hashes.
        let shard_hashes = vec!["a".repeat(64), "b".repeat(64)];
        let pack_id = "c".repeat(64);
        let packs = vec![PackManifestEntry {
            pack_id: pack_id.clone(),
            size: 1024,
            content_hash: pack_id.clone(),
            ref_tips: vec!["a".repeat(40)],
            object_count: 1,
        }];
        let (shard_hash, _shard_index, shard_write) =
            compact_shard_index(1, &shard_hashes).unwrap();
        let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
        let bulk = BulkData {
            shard_index: shard_write,
            pack_index: pack_write,
        };
        let shard_segment_path = bulk.shard_index.segments[0].reference.path.clone();
        let pack_segment_path = bulk.pack_index.segments[0].reference.path.clone();

        upload_segmented_bulk(&store, &router, &bulk).await.unwrap();

        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest.shard_index_hash = shard_hash.clone();
        manifest.pack_index_hash = pack_hash.clone();
        manifest.generation = 1;
        manifest
            .refs
            .insert("refs/heads/main".to_owned(), "a".repeat(40));
        manifest.seal_git_validation();
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let (_, descriptor_hash, _, _) = write_browse_indexes(
            store.as_storage(),
            &layout,
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
            [0xaa; 20],
            [0xbb; 20],
        )
        .await;
        let descriptor = load_path_state_descriptor(
            store.as_storage(),
            &layout,
            &descriptor_hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        let path_layer = descriptor.layers[0].path.clone();
        manifest.path_state_hash = Some(descriptor_hash.clone());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();

        // Read reachable bulk objects.
        let (_m, reachable) = reachable_bulk_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        // The reachable set should contain both segmented index objects and
        // the immutable segments they reference.
        assert_eq!(reachable.len(), 9);
        assert!(reachable.contains(&format!(
            "org/repo/metadata/shard/indexes/{shard_hash}.json"
        )));
        assert!(reachable.contains(&format!("org/repo/{shard_segment_path}")));
        assert!(reachable.contains(&format!("org/repo/metadata/pack/indexes/{pack_hash}.json")));
        assert!(reachable.contains(&format!("org/repo/{pack_segment_path}")));
        assert!(reachable.contains(&format!(
            "org/repo/metadata/git-visibility/v1/digest/{}.json",
            manifest.git_validation_digest
        )));
        assert!(reachable.contains(&format!(
            "org/repo/metadata/git-visibility/v1/catalog/{}.json",
            manifest.git_validation_digest
        )));
        assert!(reachable.contains(&format!(
            "org/repo/metadata/git-visibility-pending/v1/{}.json",
            manifest.git_validation_digest
        )));
        assert!(
            reachable.contains(
                router
                    .bulk_manifest_path("path-state", &descriptor_hash)
                    .as_ref()
            )
        );
        assert!(reachable.contains(&format!("org/repo/{path_layer}")));

        let work_path = path_state_checkpoint_path(&manifest.git_validation_digest);
        let checkpoint = PathStateCheckpoint {
            version: 1,
            generation: manifest.generation,
            pack_index_hash: manifest.pack_index_hash.clone(),
            git_validation_digest: manifest.git_validation_digest.clone(),
            commit_ordinal_digest: descriptor.commit_ordinal_digest.clone(),
            commit_count: descriptor.commit_count,
            descriptor_hash: descriptor_hash.clone(),
        };
        store
            .put(
                &router.repo_path(&work_path),
                Bytes::from(serde_json::to_vec(&checkpoint).unwrap()),
            )
            .await
            .unwrap();
        let (mut building, etag) = read_manifest(&store, &router).await.unwrap();
        building.path_state_hash = None;
        write_manifest_cas(&store, &router, &building, &etag)
            .await
            .unwrap();
        let (_, building_reachable) = reachable_bulk_objects_from_manifest(&store, &router)
            .await
            .unwrap();
        assert_eq!(building_reachable.len(), 10);
        assert!(building_reachable.contains(&format!("org/repo/{work_path}")));
        assert!(
            building_reachable.contains(
                router
                    .bulk_manifest_path("path-state", &descriptor_hash)
                    .as_ref()
            )
        );
        assert!(building_reachable.contains(&format!("org/repo/{path_layer}")));

        // An object NOT in the reachable set is unreachable.
        assert!(!reachable.contains("org/repo/metadata/shard/indexes/deadbeef.json"));
    }

    #[tokio::test]
    async fn repo_gc_candidates_include_only_repo_local_immutable_prefixes() {
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use bytes::Bytes;
        use object_store::memory::InMemory;
        use object_store::path::Path as ObjectPath;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());
        for key in [
            "org/repo/packs/pack-old.pack",
            "org/repo/generated-packs/v1/artifacts/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack",
            "org/repo/generated-packs/v1/requests/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.json",
            "org/repo/metadata/pack/indexes/old.json",
            "org/repo/manifests/pack-list-old",
            "org/repo/manifest",
            "org/repo/locks/refs/heads/main/lock",
            "org/repo/locks/internal/repack/lock",
            ".crab/xorbs/abc",
        ] {
            store
                .put(&ObjectPath::from(key), Bytes::from_static(b"data"))
                .await
                .unwrap();
        }

        let (candidates, outcome) = list_repo_gc_candidates(&store, &router).await.unwrap();
        let keys: HashSet<_> = candidates.into_iter().map(|object| object.key).collect();

        assert_eq!(outcome.requests, REPO_GC_PREFIXES.len() as u64);
        assert_eq!(outcome.parallelism, REPO_GC_PREFIXES.len());
        assert!(keys.contains("org/repo/packs/pack-old.pack"));
        assert!(keys.contains(
            "org/repo/generated-packs/v1/artifacts/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack"
        ));
        assert!(keys.contains(
            "org/repo/generated-packs/v1/requests/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.json"
        ));
        assert!(keys.contains("org/repo/metadata/pack/indexes/old.json"));
        assert!(keys.contains("org/repo/manifests/pack-list-old"));
        assert!(!keys.contains("org/repo/manifest"));
        assert!(!keys.contains("org/repo/locks/refs/heads/main/lock"));
        assert!(!keys.contains("org/repo/locks/internal/repack/lock"));
        assert!(!keys.contains(".crab/xorbs/abc"));
    }

    #[tokio::test]
    async fn reachable_repo_objects_retain_recent_generated_pack_pairs() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use bytes::Bytes;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(
            &store,
            &router,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await
        .unwrap();

        let content_hash = "a".repeat(64);
        let request_hash = "b".repeat(64);
        let descriptor = serde_json::json!({
            "version": crab_remote_git::GENERATED_PACK_CACHE_VERSION,
            "request_hash": request_hash,
            "content_hash": content_hash,
            "checksum": "c".repeat(40),
            "size": 64,
            "object_count": 1,
            "selection_object_count": 1,
        });
        store
            .put(
                &router.generated_pack_descriptor_path(&request_hash),
                Bytes::from(serde_json::to_vec(&descriptor).unwrap()),
            )
            .await
            .unwrap();
        store
            .put(
                &router.generated_pack_artifact_path(&content_hash),
                Bytes::from_static(b"generated pack"),
            )
            .await
            .unwrap();

        let (_manifest, reachable) = reachable_repo_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        assert!(
            reachable.contains(
                router
                    .generated_pack_descriptor_path(&request_hash)
                    .as_ref()
            )
        );
        assert!(reachable.contains(router.generated_pack_artifact_path(&content_hash).as_ref()));

        let args = GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        };
        run_repo_remote_gc_under_maintenance(
            &args,
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap();

        assert!(store.head(&router.manifest_path()).await.is_ok());
        assert!(matches!(
            store
                .head(&router.generated_pack_descriptor_path(&request_hash))
                .await,
            Err(CrabError::NotFound { .. })
        ));
        assert!(matches!(
            store
                .head(&router.generated_pack_artifact_path(&content_hash))
                .await,
            Err(CrabError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn repo_gc_candidate_listing_honors_concurrency_limit() {
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());

        let (_, serial) = list_repo_gc_candidates_with_concurrency(&store, &router, 1)
            .await
            .unwrap();
        let (_, bounded) = list_repo_gc_candidates_with_concurrency(&store, &router, 2)
            .await
            .unwrap();

        assert_eq!(serial.parallelism, 1);
        assert_eq!(bounded.parallelism, 2);
    }

    #[tokio::test]
    async fn repo_gc_retains_referenced_artifacts_and_reclaims_orphan_payloads() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use bytes::Bytes;
        use crab_workflow::{
            ArtifactDecl, manifest_from_path, promote_remote_artifact, publish_remote_artifact,
        };
        use object_store::memory::InMemory;
        use object_store::path::Path as ObjectPath;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(
            &store,
            &router,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await
        .unwrap();

        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("model.bin");
        std::fs::write(&source, b"retained-model").unwrap();
        let declaration = ArtifactDecl {
            name: "model".to_owned(),
            path: "model.bin".to_owned(),
            kind: "model".to_owned(),
            description: None,
            labels: Vec::new(),
            metadata: std::collections::BTreeMap::new(),
        };
        let (artifact, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
        let workflow_store = crab_workflow::WorkflowStore::from_storage(store.clone().into());
        publish_remote_artifact(&workflow_store, "org/repo", &artifact, &source_path)
            .await
            .unwrap();
        promote_remote_artifact(
            &workflow_store,
            "org/repo",
            "model",
            &artifact.version_id,
            "production",
            None,
        )
        .await
        .unwrap();

        let orphan = ObjectPath::from("org/repo/workflow/artifacts/payloads/dead/file");
        store
            .put(&orphan, Bytes::from_static(b"orphan"))
            .await
            .unwrap();
        let args = GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        };
        let outcome = run_repo_remote_gc_under_maintenance(
            &args,
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap();

        assert!(outcome.bytes_reclaimed >= b"orphan".len() as u64);
        assert!(store.head(&orphan).await.is_err());
        let live_payload = ObjectPath::from(format!(
            "org/repo/workflow/artifacts/payloads/{}/file",
            artifact.content_hash.trim_start_matches("b3:")
        ));
        assert!(store.head(&live_payload).await.is_ok());
    }

    #[tokio::test]
    async fn reachable_repo_objects_include_live_pack_objects() {
        use crate::metadata::manifest::{
            BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
            create_manifest, upload_segmented_bulk,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());
        let pack_id = "c".repeat(64);
        let packs = vec![PackManifestEntry {
            pack_id: pack_id.clone(),
            size: 1024,
            content_hash: pack_id.clone(),
            ref_tips: vec!["a".repeat(40)],
            object_count: 1,
        }];
        let (shard_hash, _shard_index, shard_write) = compact_shard_index(1, &[]).unwrap();
        let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
        upload_segmented_bulk(
            &store,
            &router,
            &BulkData {
                shard_index: shard_write,
                pack_index: pack_write,
            },
        )
        .await
        .unwrap();

        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest.shard_index_hash = shard_hash;
        manifest.pack_index_hash = pack_hash;
        manifest.generation = 1;
        manifest.seal_git_validation();
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();

        let (_manifest, reachable) = reachable_repo_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        assert!(reachable.contains("org/repo/manifest"));
        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.pack")));
        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.idx")));
        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.rev")));
        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.meta")));
        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.kinds")));
    }

    #[tokio::test]
    async fn reachable_repo_objects_include_uncompacted_journal_pack_objects() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::Arc;

        use object_store::memory::InMemory;

        use crate::metadata::manifest::{
            Manifest, PackManifestEntry, RefJournalEdit, RefJournalTransaction,
            commit_ref_journal_transaction, create_manifest, read_ref_journal_head,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest
            .refs
            .insert("refs/heads/main".to_owned(), "a".repeat(40));
        manifest.seal_git_validation();
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();
        let head = read_ref_journal_head(&store, &router, "refs/heads/side")
            .await
            .unwrap();
        let storage_router = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        let visibility_evidence_hash = crab_metadata::git_visibility::upload_edit(
            store.as_storage(),
            &storage_router,
            &crab_metadata::git_visibility::GitVisibilityEdit::replacement(
                None,
                "b".repeat(40),
                &BTreeSet::from(["b".repeat(40)]),
            ),
        )
        .await
        .unwrap();
        let pack_id = "c".repeat(64);
        let transaction = RefJournalTransaction::new(
            BTreeMap::from([("refs/heads/side".to_owned(), None)]),
            vec![RefJournalEdit {
                ref_name: "refs/heads/side".to_owned(),
                old_oid: None,
                new_oid: Some("b".repeat(40)),
                peeled_oid: None,
                lock_holder: None,
                visibility_evidence_hash: Some(visibility_evidence_hash.clone()),
            }],
            None,
            vec![PackManifestEntry {
                pack_id: pack_id.clone(),
                size: 1024,
                content_hash: pack_id.clone(),
                ref_tips: vec!["b".repeat(40)],
                object_count: 1,
            }],
            Vec::new(),
        )
        .unwrap();
        commit_ref_journal_transaction(&store, &router, &transaction, &[head])
            .await
            .unwrap();

        let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.pack")));
        assert!(
            reachable.contains(
                router
                    .git_visibility_edit_path(&visibility_evidence_hash)
                    .as_ref()
            )
        );
    }

    #[tokio::test]
    async fn repo_gc_retains_plan_recovery_after_compaction_and_restart() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        use object_store::memory::InMemory;

        use crate::metadata::manifest::{
            Manifest, RefJournalEdit, RefJournalTransaction,
            commit_ref_journal_transaction_for_plan, create_manifest, read_ref_journal_head,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;

        const ROOT: &str = "CRAB_TEST_GC_RECEIPT_REOPEN_ROOT";
        let plan_id = "b".repeat(64);
        if let Some(root) = std::env::var_os(ROOT) {
            let store = crab_storage::Store::new(Arc::new(
                object_store::local::LocalFileSystem::new_with_prefix(root).unwrap(),
            ));
            let router = crab_storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
            let receipt = crab_metadata::plan_receipt::read_plan_receipt(&store, &router, &plan_id)
                .await
                .unwrap()
                .unwrap();
            println!("{}", serde_json::to_string(&receipt).unwrap());
            return;
        }
        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(
            &store,
            &router,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await
        .unwrap();
        let ref_name = "refs/heads/main";
        let head = read_ref_journal_head(&store, &router, ref_name)
            .await
            .unwrap();
        let transaction = RefJournalTransaction::new(
            BTreeMap::from([(ref_name.to_owned(), None)]),
            vec![RefJournalEdit {
                ref_name: ref_name.to_owned(),
                old_oid: None,
                new_oid: Some("a".repeat(40)),
                peeled_oid: None,
                lock_holder: None,
                visibility_evidence_hash: None,
            }],
            None,
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        commit_ref_journal_transaction_for_plan(&store, &router, &transaction, &[head], &plan_id)
            .await
            .unwrap();

        let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        assert!(
            [
                router.ref_journal_plan_intent_path(&plan_id, 1),
                router.ref_journal_plan_receipt_path(&plan_id),
            ]
            .iter()
            .all(|path| reachable.contains(path.as_ref()))
        );

        let storage_router = crab_storage::StoreLayout::new(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
        );
        store
            .delete(&router.ref_journal_plan_receipt_path(&plan_id))
            .await
            .unwrap();
        for generation in 1..=2 {
            crab_metadata::manifest_store::compact_ref_journal(
                store.as_storage(),
                &storage_router,
                format!("2026-09-07T00:00:0{generation}Z"),
                Some("test".to_owned()),
                "gc-recovery".to_owned(),
            )
            .await
            .unwrap()
            .unwrap();
            if generation == 1 {
                let head = read_ref_journal_head(&store, &router, ref_name)
                    .await
                    .unwrap();
                let successor = RefJournalTransaction::new(
                    BTreeMap::from([(ref_name.to_owned(), head.visible_transaction.clone())]),
                    vec![RefJournalEdit {
                        old_oid: Some("a".repeat(40)),
                        new_oid: Some("c".repeat(40)),
                        ..transaction.edits[0].clone()
                    }],
                    None,
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap();
                crate::metadata::manifest::commit_ref_journal_transaction(
                    &store,
                    &router,
                    &successor,
                    &[head],
                )
                .await
                .unwrap();
            }
        }
        assert!(
            !crab_metadata::ref_journal::transaction_is_active(
                store.as_storage(),
                &storage_router,
                &transaction.id().unwrap(),
            )
            .await
            .unwrap()
        );
        let (current, _) = crate::metadata::manifest::read_manifest(&store, &router)
            .await
            .unwrap();
        assert_eq!(current.refs[ref_name], "c".repeat(40));
        let garbage = router.repo_path("packs/pack-unreferenced.pack");
        store
            .put(&garbage, bytes::Bytes::from_static(b"unreferenced"))
            .await
            .unwrap();
        let outcome = run_repo_remote_gc_under_maintenance(
            &GcArgs {
                force: true,
                yes: true,
                ..GcArgs::default()
            },
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(outcome.packs_deleted, 1);
        assert!(matches!(
            store.head(&garbage).await,
            Err(CrabError::NotFound { .. })
        ));

        // Export recovery metadata after the conditional-store sweep. Local
        // files cannot represent transient lock keys that are also prefixes;
        // the new process needs neither those keys nor publication CAS support.
        let directory = tempfile::tempdir().unwrap();
        let persisted = crab_storage::Store::new(Arc::new(
            object_store::local::LocalFileSystem::new_with_prefix(directory.path()).unwrap(),
        ));
        for prefix in [
            router.repo_path("refs/journal"),
            router.repo_path("manifests"),
            router.manifest_path(),
        ] {
            for object in store.list_prefix(&prefix).await.unwrap() {
                let (bytes, _) = store.get_with_etag(&object.location).await.unwrap();
                persisted.put_exact(&object.location, bytes).await.unwrap();
            }
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "cmd::gc::tests::repo_gc_retains_plan_recovery_after_compaction_and_restart",
                "--nocapture",
            ])
            .env(ROOT, directory.path());
        let output = tokio::task::spawn_blocking(move || child.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| {
                serde_json::from_str::<crab_metadata::plan_receipt::PlanReceipt>(line).ok()
            })
            .unwrap();
        assert!(matches!(receipt.commit,
            crab_metadata::plan_receipt::PlanCommit::RefJournal { transaction_id, .. }
            if transaction_id == transaction.id().unwrap()
        ));
        assert!(matches!(
            persisted
                .get_with_etag(&router.ref_journal_plan_receipt_path(&plan_id))
                .await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn reachable_repo_objects_include_history_only_pack_objects() {
        use crate::metadata::manifest::{
            BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
            create_manifest, read_manifest, upload_segmented_bulk, write_manifest_cas,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        let old_pack_id = "c".repeat(64);
        let old_packs = vec![PackManifestEntry {
            pack_id: old_pack_id.clone(),
            size: 1024,
            content_hash: old_pack_id.clone(),
            ref_tips: vec!["a".repeat(40)],
            object_count: 1,
        }];
        let (old_shard_hash, _, old_shard_write) = compact_shard_index(1, &[]).unwrap();
        let (old_pack_hash, _, old_pack_write) = compact_pack_index(1, &old_packs).unwrap();
        upload_segmented_bulk(
            &store,
            &router,
            &BulkData {
                shard_index: old_shard_write,
                pack_index: old_pack_write,
            },
        )
        .await
        .unwrap();
        let mut old = Manifest::default_for_repo("refs/heads/main");
        old.generation = 1;
        old.shard_index_hash = old_shard_hash;
        old.pack_index_hash = old_pack_hash;
        old.seal_git_validation();
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &old).await.unwrap();
        let (_, etag) = read_manifest(&store, &router).await.unwrap();

        let (new_shard_hash, _, new_shard_write) = compact_shard_index(2, &[]).unwrap();
        let (new_pack_hash, _, new_pack_write) = compact_pack_index(2, &[]).unwrap();
        upload_segmented_bulk(
            &store,
            &router,
            &BulkData {
                shard_index: new_shard_write,
                pack_index: new_pack_write,
            },
        )
        .await
        .unwrap();
        let mut current = old.clone();
        current.generation = 2;
        current.shard_index_hash = new_shard_hash;
        current.pack_index_hash = new_pack_hash;
        current.seal_git_validation();
        write_manifest_cas(&store, &router, &current, &etag)
            .await
            .unwrap();

        let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
            .await
            .unwrap();

        assert!(reachable.contains(&format!("org/repo/packs/pack-{old_pack_id}.pack")));
        assert!(
            reachable
                .iter()
                .any(|path| path.contains("manifests/history/"))
        );
    }

    #[tokio::test]
    async fn reachable_repo_objects_reject_corrupt_history() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use bytes::Bytes;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(
            &store,
            &router,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await
        .unwrap();
        store
            .put(
                &router.repo_path(&format!(
                    "manifests/history/{:020}-{}.json",
                    0,
                    "0".repeat(64)
                )),
                Bytes::from_static(b"corrupt"),
            )
            .await
            .unwrap();

        assert!(
            reachable_repo_objects_from_manifest(&store, &router)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn repo_remote_gc_retains_coordinator_protected_orphans() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use bytes::Bytes;
        use object_store::memory::InMemory;
        use object_store::path::Path as ObjectPath;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());
        let manifest = Manifest::default_for_repo("refs/heads/main");
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();

        let protected_key = "org/repo/packs/pack-protected.pack";
        let free_key = "org/repo/packs/pack-free.pack";
        store
            .put(
                &ObjectPath::from(protected_key),
                Bytes::from_static(b"protected"),
            )
            .await
            .unwrap();
        store
            .put(&ObjectPath::from(free_key), Bytes::from_static(b"free"))
            .await
            .unwrap();

        let args = GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        };
        let protected: HashSet<String> = [protected_key.to_owned()].into_iter().collect();
        let cancel = CancellationToken::new();

        let outcome = run_repo_remote_gc_under_maintenance(
            &args,
            &store,
            &router,
            &protected,
            &cancel,
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap();

        assert_eq!(outcome.packs_deleted, 1);
        assert!(store.head(&ObjectPath::from(protected_key)).await.is_ok());
        assert!(matches!(
            store.head(&ObjectPath::from(free_key)).await,
            Err(CrabError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn gc_writer_fence_blocks_destructive_repo_gc_but_not_preview() {
        use crate::metadata::manifest::{Manifest, create_manifest};
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use crab_coordination::{DEFAULT_GC_FENCE_TTL, GcFenceLease};
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(
            &store,
            &router,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await
        .unwrap();
        let writer =
            GcFenceLease::acquire_writer(store.inner(), router.repo_prefix(), DEFAULT_GC_FENCE_TTL)
                .await
                .unwrap();

        let error = run_repo_remote_gc_under_maintenance(
            &GcArgs::default(),
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, CrabError::PushLockHeld { .. }));

        let preview = run_repo_remote_gc_under_maintenance(
            &GcArgs {
                dry_run: true,
                ..GcArgs::default()
            },
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(preview.dry_run);
        writer.release().await.unwrap();
    }

    #[tokio::test]
    async fn capsule_protocol_gc_retains_visible_runs_and_fresh_orphans() {
        use bytes::Bytes;
        use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
        use object_store::memory::InMemory;
        use object_store::path::Path as ObjectPath;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/v2-gc".to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let base =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
            .await
            .unwrap();
        let view = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 1024 * 1024,
                max_frontier_bytes: 8 * 1024 * 1024,
            },
        )
        .await
        .unwrap();
        let live = layout.capsule_path(view.capsule_run_pointers()[0].hash());
        let orphan = layout.capsule_path(&"f".repeat(64));
        store
            .put(
                &ObjectPath::from(orphan.to_string()),
                Bytes::from_static(b"orphan"),
            )
            .await
            .unwrap();

        let outcome = run_repo_remote_gc(
            &GcArgs {
                force: true,
                yes: true,
                ..GcArgs::default()
            },
            &store,
            &router,
            &HashSet::new(),
            &CancellationToken::new(),
            Duration::from_secs(3600),
            None,
        )
        .await
        .unwrap();

        assert_eq!(outcome.packs_deleted, 0);
        assert!(store.head(&live).await.is_ok());
        assert!(store.head(&orphan).await.is_ok());
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        assert!(root.record().root().gc_fence().is_none());
        let view = crab_read::capsule_protocol::open_view_from_root(
            &layout,
            root,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 1024 * 1024,
                max_frontier_bytes: 8 * 1024 * 1024,
            },
        )
        .await
        .unwrap();
        assert_eq!(view.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
    }

    #[tokio::test]
    async fn protected_catalog_descriptor_still_requires_verified_page_closure() {
        use bytes::Bytes;
        use crab_metadata::capsule_protocol::{
            CapsuleGitPack, FileCatalogEntry, LayeredCheckpoint, PackLayer, PointerCatalog,
            ShardCatalogEntry,
        };
        let store =
            crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
        let layout = crab_storage::StoreLayout::new(store, "catalog-protection".to_owned());
        let pack = CapsuleGitPack::new(
            Bytes::from_static(b"pack"),
            Bytes::from_static(b"index"),
            Bytes::from_static(b"reverse"),
            Bytes::from_static(b"locator"),
            "1".repeat(40),
            1,
        )
        .unwrap();
        let source = PackLayer::build(&pack)
            .unwrap()
            .source_descriptor()
            .unwrap();
        let mut catalog = PointerCatalog::new();
        catalog
            .insert_shard("a".repeat(64), ShardCatalogEntry::new(1, vec![]))
            .unwrap();
        catalog
            .insert_file("b".repeat(64), FileCatalogEntry::new(1, "a".repeat(64)))
            .unwrap();
        let checkpoint =
            LayeredCheckpoint::build(1, &"c".repeat(64), vec![source], catalog, None).unwrap();
        checkpoint.publish_catalog(&layout).await.unwrap();
        layout
            .store()
            .put_overwrite(
                &layout.capsule_checkpoint_path(checkpoint.hash()),
                checkpoint.bytes().clone(),
            )
            .await
            .unwrap();
        let root = layout
            .capsule_catalog_path(checkpoint.catalog().unwrap().hash())
            .to_string();
        let expected = checkpoint
            .catalog_objects(&layout, 1024 * 1024)
            .await
            .unwrap();
        let mut reachable = HashSet::from([root.clone()]);
        let mut verified = HashSet::new();
        mark_layered_checkpoint_sources(
            &layout,
            &checkpoint.pointer().unwrap(),
            &mut reachable,
            &mut verified,
        )
        .await
        .unwrap();
        assert!(
            expected
                .iter()
                .all(|(path, _)| reachable.contains(&path.to_string()))
        );

        let (child, _) = expected
            .iter()
            .find(|(path, _)| path.to_string() != root)
            .unwrap();
        layout.store().delete(child).await.unwrap();
        assert!(
            mark_layered_checkpoint_sources(
                &layout,
                &checkpoint.pointer().unwrap(),
                &mut reachable,
                &mut HashSet::new()
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn capsule_protocol_gc_retains_layered_checkpoint_history_and_sources() {
        use bytes::Bytes;
        use crab_metadata::capsule_protocol::{
            Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleTransaction, LayeredCheckpoint,
            PackLayer, PointerCatalog,
        };
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "org/v2-layer-gc".to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let base =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        let transaction = CapsuleTransaction::new(
            base.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
        crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
            .await
            .unwrap();
        let captured = crab_read::capsule_protocol::open_view(
            &layout,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 1024 * 1024,
                max_frontier_bytes: 8 * 1024 * 1024,
            },
        )
        .await
        .unwrap();
        let layer = PackLayer::build(
            &CapsuleGitPack::new(
                Bytes::from_static(b"PACK"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "3".repeat(40),
                1,
            )
            .unwrap(),
        )
        .unwrap();
        let source = layer.source_descriptor().unwrap();
        let checkpoint = LayeredCheckpoint::build(
            captured.root().root().generation(),
            captured.root().digest(),
            vec![source],
            PointerCatalog::new(),
            None,
        )
        .unwrap();
        let live_layer = layout.capsule_pack_layer_path(layer.hash());
        store.put(&live_layer, layer.bytes().clone()).await.unwrap();
        let root = crab_write::capsule_protocol::publish_ref_layered_checkpoint(
            &layout,
            captured.root_snapshot().clone(),
            &checkpoint,
            captured.refs().clone(),
            captured.peeled_refs().clone(),
            captured.visible_ref_transactions().clone(),
            captured.capsule_run_pointers().to_vec(),
        )
        .await
        .unwrap();
        let current_view = crab_read::capsule_protocol::open_view_from_root(
            &layout,
            root.clone(),
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: 1024 * 1024,
                max_frontier_bytes: 8 * 1024 * 1024,
            },
        )
        .await
        .unwrap();
        let snapshot = current_view.git_snapshot().unwrap();
        assert_eq!(
            root.record().root().compacted_ref_transactions(),
            captured.visible_ref_transactions()
        );
        let history = root.record().root().history().unwrap();
        let history_path = layout.capsule_history_segment_path(history.hash());
        let run_path = layout.capsule_path(captured.capsule_run_pointers()[0].hash());
        let checkpoint_path = layout.capsule_checkpoint_path(checkpoint.hash());
        let orphans = [
            layout.capsule_pack_layer_path(&"f".repeat(64)),
            layout.capsule_checkpoint_path(&"e".repeat(64)),
            layout.capsule_path(&"a".repeat(64)),
            layout.capsule_history_segment_path(&"c".repeat(64)),
        ];
        for path in &orphans {
            store
                .put(path, Bytes::from_static(b"orphan"))
                .await
                .unwrap();
        }

        let protected_layer = layout.capsule_pack_layer_path(&"b".repeat(64));
        store
            .put(&protected_layer, Bytes::from_static(b"protected"))
            .await
            .unwrap();
        let protected = HashSet::from([protected_layer.to_string()]);
        let active_bytes = layer.bytes().len() as u64;
        let retained_bytes = captured.capsule_run_pointers()[0].size() + 9;
        for force in [false, true] {
            let preview = sweep_capsule_objects(
                &GcArgs {
                    dry_run: true,
                    force,
                    ..GcArgs::default()
                },
                &store,
                &layout,
                root.record().root(),
                &[],
                &snapshot.manifest,
                &protected,
                &CancellationToken::new(),
                SystemTime::now(),
                Duration::from_secs(3600),
                Instant::now(),
                None,
                Vec::new(),
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    preview.active_pack_bytes,
                    preview.retained_history_pack_bytes,
                    preview.grace_period_pack_bytes,
                    preview.collectible_pack_bytes,
                ),
                (active_bytes, retained_bytes, 12, 0),
            );
            assert_eq!(preview.packs_deleted, 0);
        }

        let outcome = sweep_capsule_objects(
            &GcArgs::default(),
            &store,
            &layout,
            root.record().root(),
            &[],
            &snapshot.manifest,
            &protected,
            &CancellationToken::new(),
            SystemTime::now() + Duration::from_secs(2 * 3600),
            Duration::from_secs(3600),
            Instant::now(),
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        assert_eq!(
            (
                outcome.active_pack_bytes,
                outcome.retained_history_pack_bytes,
                outcome.grace_period_pack_bytes,
                outcome.collectible_pack_bytes,
            ),
            (active_bytes, retained_bytes, 0, 12),
        );
        assert_eq!(outcome.packs_deleted, 4);
        for path in [
            live_layer,
            history_path,
            run_path,
            checkpoint_path,
            protected_layer,
        ] {
            assert!(store.head(&path).await.is_ok());
        }
        for path in orphans {
            assert!(matches!(
                store.head(&path).await,
                Err(CrabError::NotFound { .. })
            ));
        }
    }

    async fn write_browse_indexes(
        store: &crab_storage::Store,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        generation: u64,
        pack_index_hash: &str,
        git_validation_digest: &str,
        oid: [u8; 20],
        tree_oid: [u8; 20],
    ) -> (
        String,
        String,
        crab_metadata::split_commit_graph::SplitCommitGraph,
        u32,
    ) {
        use crab_metadata::path_state::{
            PathStateInput, PathStateMutation, append_path_state, upload_path_state,
        };
        use crab_metadata::split_commit_graph::{
            CommitGraphInput, append_split_commit_graph, load_split_commit_graph,
            upload_split_commit_graph,
        };
        let graph_write = append_split_commit_graph(
            None,
            generation,
            pack_index_hash.to_owned(),
            git_validation_digest.to_owned(),
            &[oid],
            vec![CommitGraphInput {
                oid,
                tree_oid,
                commit_time: i64::try_from(generation).unwrap(),
                parents: Vec::new(),
            }],
        )
        .unwrap()
        .unwrap();
        let graph_hash = graph_write.descriptor_hash.clone();
        upload_split_commit_graph(store, layout, &graph_write)
            .await
            .unwrap();
        let graph = load_split_commit_graph(
            store,
            layout,
            &graph_hash,
            crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
        )
        .await
        .unwrap();
        let path_state = append_path_state(
            None,
            &graph,
            vec![PathStateInput {
                oid,
                first_parent: None,
                author: b"author".to_vec(),
                author_seconds: i64::try_from(generation).unwrap(),
                message: b"change".to_vec(),
                mutations: vec![PathStateMutation {
                    path: b"file".to_vec(),
                    present: true,
                    reset: true,
                }],
            }],
        )
        .unwrap();
        let path_state_hash = path_state.descriptor_hash.clone();
        let commit_count = path_state.commit_count();
        upload_path_state(
            store,
            layout,
            &path_state,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        (graph_hash, path_state_hash, graph, commit_count)
    }

    #[tokio::test]
    async fn capsule_protocol_gc_retains_current_indexes_and_collects_stale_index_generations() {
        use crab_metadata::capsule_protocol::BrowseIndexes;
        use crab_metadata::git_object_locator::{
            GitObjectLocation, GitObjectLocator, GitPackInventoryEntry, PagedGitObjectIndex,
            PagedGitObjectIndexWrite,
        };
        use crab_metadata::path_state::publish_path_state_checkpoint;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), "org/gc-derived-indexes".to_owned());
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let root =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        let mut manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
        manifest.generation = root.record().root().generation();
        let pack_id = crab_xet::hash::MerkleHash::from([8; 32]);
        let inventory = GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 42,
        };
        let pack_index_hash = |generation| {
            crab_metadata::manifests::compact_pack_index(
                generation,
                &[crab_metadata::manifests::PackManifestEntry {
                    pack_id: pack_id.to_string(),
                    content_hash: pack_id.to_string(),
                    size: 42,
                    object_count: 1,
                    ref_tips: Vec::new(),
                }],
            )
            .unwrap()
            .0
        };
        manifest.pack_index_hash = pack_index_hash(manifest.generation);
        manifest.seal_git_validation();
        let state_digest = "a".repeat(64);
        let physical_entries = [(
            [7; 20],
            GitObjectLocator {
                ordinal: 0,
                pack_id,
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 10,
                    crc32: 0,
                },
                metadata: Default::default(),
            },
        )];
        let physical = PagedGitObjectIndexWrite::build(
            &state_digest,
            &manifest,
            &[inventory],
            &physical_entries,
        )
        .unwrap();
        let physical_hash = physical.upload(store.as_storage(), &layout).await.unwrap();
        let physical_reader = PagedGitObjectIndex::load(
            store.as_storage(),
            &layout,
            &physical_hash,
            &state_digest,
            &manifest,
            128 * 1024,
        )
        .await
        .unwrap();
        let physical_body = physical_reader.body_path().clone();
        let (current_graph_hash, current_path_state_hash, current_graph, current_count) =
            write_browse_indexes(
                store.as_storage(),
                &layout,
                manifest.generation,
                &manifest.pack_index_hash,
                &manifest.git_validation_digest,
                [3; 20],
                [4; 20],
            )
            .await;
        publish_path_state_checkpoint(
            store.as_storage(),
            &layout,
            &current_graph,
            &current_path_state_hash,
            current_count,
            None,
        )
        .await
        .unwrap();
        let page = |message: &[u8]| {
            crab_metadata::capsule_protocol::FirstPage::new(
                "03".repeat(20),
                vec![crab_metadata::capsule_protocol::FirstPageEntry {
                    path: b"file".to_vec(),
                    oid: "04".repeat(20),
                    mode: 0o100644,
                    commit: 0,
                }],
                vec![crab_metadata::capsule_protocol::FirstPageCommit {
                    oid: "03".repeat(20),
                    author: b"author".to_vec(),
                    author_seconds: 1,
                    message: message.to_vec(),
                }],
            )
            .unwrap()
        };
        let first_page_hash =
            crab_metadata::capsule_protocol::store_first_page(&layout, &page(b"change"))
                .await
                .unwrap();
        // Stored but never named by a record, as after a failed publication.
        let unnamed_page_hash =
            crab_metadata::capsule_protocol::store_first_page(&layout, &page(b"unnamed"))
                .await
                .unwrap();
        let graph_ready =
            BrowseIndexes::new(state_digest.clone(), current_graph_hash.clone(), None)
                .unwrap()
                .with_object_index(physical_hash.clone())
                .unwrap();
        let mut index_etag = None;
        // Production publishes graph readiness, then the early first page, then
        // complete path state, retaining each record before it becomes current.
        for indexes in [
            graph_ready.clone(),
            graph_ready
                .with_first_page(first_page_hash.clone())
                .unwrap(),
            BrowseIndexes::new(
                state_digest.clone(),
                current_graph_hash.clone(),
                Some(current_path_state_hash.clone()),
            )
            .unwrap()
            .with_object_index(physical_hash.clone())
            .unwrap(),
        ] {
            crab_metadata::capsule_protocol::retain_browse_indexes(
                &layout,
                &indexes,
                manifest.generation,
                None,
                &[],
            )
            .await
            .unwrap();
            let index_path = layout.capsule_browse_indexes_path();
            let bytes = indexes.encode().unwrap();
            index_etag = Some(match index_etag {
                Some(etag) => store.update(&index_path, bytes, etag).await.unwrap(),
                None => store
                    .create_strict_with_etag(&index_path, bytes)
                    .await
                    .unwrap(),
            });
            let mut retained = HashSet::new();
            mark_derived_index_objects(
                store.as_storage(),
                &layout,
                &manifest,
                &mut retained,
                &mut HashSet::new(),
            )
            .await
            .unwrap();
            assert!(
                retained.contains(
                    &layout
                        .bulk_manifest_path("commit-graph", &current_graph_hash)
                        .to_string()
                ) && retained.contains(
                    &layout
                        .repo_path(&current_graph.descriptor.layers[0].path)
                        .to_string()
                )
            );
        }

        let stale_git_validation_digest = "f".repeat(64);
        let mut stale_manifest = manifest.clone();
        stale_manifest.generation += 1;
        stale_manifest.pack_index_hash = pack_index_hash(stale_manifest.generation);
        stale_manifest.git_validation_digest = stale_git_validation_digest.clone();
        let stale_physical = PagedGitObjectIndexWrite::build(
            &"f".repeat(64),
            &stale_manifest,
            &[inventory],
            &physical_entries,
        )
        .unwrap();
        let stale_physical_hash = stale_physical
            .upload(store.as_storage(), &layout)
            .await
            .unwrap();
        let stale_physical_reader = PagedGitObjectIndex::load(
            store.as_storage(),
            &layout,
            &stale_physical_hash,
            &"f".repeat(64),
            &stale_manifest,
            128 * 1024,
        )
        .await
        .unwrap();
        // Rebinding unchanged physical entries shares the immutable body; an
        // obsolete descriptor must not make that current body's pages collectible.
        assert_eq!(stale_physical_reader.body_path(), &physical_body);
        let (stale_graph_hash, stale_path_state_hash, stale_graph, stale_count) =
            write_browse_indexes(
                store.as_storage(),
                &layout,
                manifest.generation + 1,
                &"f".repeat(64),
                &stale_git_validation_digest,
                [5; 20],
                [6; 20],
            )
            .await;
        publish_path_state_checkpoint(
            store.as_storage(),
            &layout,
            &stale_graph,
            &stale_path_state_hash,
            stale_count,
            None,
        )
        .await
        .unwrap();

        let current_graph_descriptor =
            layout.bulk_manifest_path("commit-graph", &current_graph_hash);
        let current_graph_layer = layout.repo_path(&current_graph.descriptor.layers[0].path);
        let current_path_state_descriptor =
            layout.bulk_manifest_path("path-state", &current_path_state_hash);
        let current_path_state = crab_metadata::path_state::load_path_state_descriptor(
            store.as_storage(),
            &layout,
            &current_path_state_hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        let current_path_state_layer = layout.repo_path(&current_path_state.layers[0].path);
        let current_checkpoint = layout.repo_path(
            &crab_metadata::path_state::path_state_checkpoint_path(&manifest.git_validation_digest),
        );
        let stale_graph_descriptor = layout.bulk_manifest_path("commit-graph", &stale_graph_hash);
        let stale_graph_layer = layout.repo_path(&stale_graph.descriptor.layers[0].path);
        let stale_path_state_descriptor =
            layout.bulk_manifest_path("path-state", &stale_path_state_hash);
        let stale_path_state = crab_metadata::path_state::load_path_state_descriptor(
            store.as_storage(),
            &layout,
            &stale_path_state_hash,
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        let stale_path_state_layer = layout.repo_path(&stale_path_state.layers[0].path);
        let stale_checkpoint = layout.repo_path(
            &crab_metadata::path_state::path_state_checkpoint_path(&stale_git_validation_digest),
        );
        let current_indexes = [
            layout.bulk_manifest_path("git-object-index", &physical_hash),
            layout.bulk_manifest_path("first-page", &first_page_hash),
            physical_body,
            current_graph_descriptor.clone(),
            current_graph_layer.clone(),
            current_path_state_descriptor.clone(),
            current_path_state_layer.clone(),
            current_checkpoint.clone(),
        ];
        let stale_indexes = [
            layout.bulk_manifest_path("git-object-index", &stale_physical_hash),
            layout.bulk_manifest_path("first-page", &unnamed_page_hash),
            stale_graph_descriptor.clone(),
            stale_graph_layer.clone(),
            stale_path_state_descriptor.clone(),
            stale_path_state_layer.clone(),
            stale_checkpoint.clone(),
        ];
        for path in current_indexes.iter().chain(stale_indexes.iter()) {
            assert!(store.head(path).await.is_ok(), "expected object at {path}");
        }

        let preview = sweep_capsule_objects(
            &GcArgs {
                dry_run: true,
                ..GcArgs::default()
            },
            &store,
            &layout,
            root.record().root(),
            &[],
            &manifest,
            &HashSet::new(),
            &CancellationToken::new(),
            SystemTime::now(),
            Duration::from_secs(3600),
            Instant::now(),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        assert_eq!(preview.derived_index_objects_deleted, 0);

        let outcome = sweep_capsule_objects(
            &GcArgs::default(),
            &store,
            &layout,
            root.record().root(),
            &[],
            &manifest,
            &HashSet::new(),
            &CancellationToken::new(),
            SystemTime::now() + Duration::from_secs(2 * 3600),
            Duration::from_secs(3600),
            Instant::now(),
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        for path in current_indexes {
            assert!(store.head(&path).await.is_ok());
        }
        // Authenticated pages live inside the layer marked by both readiness
        // and construction roots; sweeping other generations must retain them.
        let reader = crab_metadata::path_state::PathStateReader::load(
            store.as_storage(),
            &layout,
            &current_path_state_hash,
            crab_metadata::split_commit_graph::CommitGraphView::Materialized(&current_graph),
            crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
        )
        .await
        .unwrap();
        let attribution = reader
            .latest(
                store.as_storage(),
                crab_metadata::split_commit_graph::CommitGraphView::Materialized(&current_graph),
                &[3; 20],
                &[b"file"],
            )
            .await
            .unwrap();
        assert_eq!(attribution[0].oid, [3; 20]);
        // Open afresh after sweeping: a cached page would conceal accidental deletion.
        let physical_reader = PagedGitObjectIndex::load(
            store.as_storage(),
            &layout,
            &physical_hash,
            &state_digest,
            &manifest,
            128 * 1024,
        )
        .await
        .unwrap();
        let locations = physical_reader
            .lookup(
                store.as_storage(),
                &[[7; 20]],
                &std::collections::HashMap::from([(pack_id, inventory)]),
            )
            .await
            .unwrap();
        assert_eq!(locations, vec![Some(physical_entries[0].1)]);
        for path in stale_indexes {
            let head = store.head(&path).await;
            assert!(
                matches!(head, Err(CrabError::NotFound { .. })),
                "expected stale index object to be deleted at {path}: {head:?}"
            );
        }
        assert_eq!(outcome.packs_deleted, 0);
        assert_eq!(outcome.derived_index_objects_deleted, 7);
    }

    #[tokio::test]
    async fn resumed_delete_retains_recreated_object_inside_grace_period() {
        use std::sync::Arc;

        use bytes::Bytes;
        use object_store::memory::InMemory;

        use crate::storage::store::Store;

        let store = Store::new(Arc::new(InMemory::new()));
        let key = "repo/packs/recreated.pack";
        let path = ObjectPath::from(key);
        store.put(&path, Bytes::from_static(b"old")).await.unwrap();
        let original = store.head(&path).await.unwrap();

        let snapshot_at = SystemTime::now();
        let mut journal = journal::GcRunJournal::start(
            store.clone(),
            "repo",
            "repo",
            "repo",
            snapshot_at,
            Duration::from_secs(3600),
            false,
        )
        .await
        .unwrap();
        journal.set_root_identity("root").await.unwrap();
        journal
            .plan(&[ObjectMeta {
                key: key.to_owned(),
                size: original.size,
                last_modified: snapshot_at - Duration::from_secs(7200),
                e_tag: original.e_tag,
                version: original.version,
                storage_class: None,
                transitioned_at: None,
            }])
            .await
            .unwrap();

        // Model a crash after the provider accepted DELETE but before the
        // journal outcome advanced. A writer may then recreate the same key.
        store.delete(&path).await.unwrap();
        store.put(&path, Bytes::from_static(b"new")).await.unwrap();

        let mut outcome = GcOutcome::default();
        let deleter = StoreObjectDeleter::new(store.clone());
        let seal =
            crate::maintenance::GcSweepLease::acquire(&store, "repo", &CancellationToken::new())
                .await
                .unwrap();
        journal.seal_fence_epoch(seal.epoch()).await.unwrap();
        seal.release().await.unwrap();
        let delete_outcome = execute_journaled_deletes(
            &mut journal,
            &CancellationToken::new(),
            1,
            &deleter,
            &mut outcome,
            None,
            Some((&store, "repo")),
        )
        .await;

        assert!(delete_outcome.first_error.is_none());
        assert!(store.head(&path).await.is_ok());
    }

    // --- GC compaction (Task 8.5) ---

    #[tokio::test]
    async fn gc_compaction_reduces_bulk_list_size() {
        use crate::metadata::manifest::{
            BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
            create_manifest, read_bulk_pack_list, read_bulk_shard_list, read_manifest,
            upload_segmented_bulk,
        };
        use crate::storage::StoreLayout;
        use crate::storage::store::Store;
        use object_store::memory::InMemory;
        use std::sync::Arc;

        let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "org/repo".to_string());

        // Create a manifest with 3 shards and 2 packs.
        let shard_hashes = vec!["a".repeat(64), "b".repeat(64), "c".repeat(64)];
        let pack_1 = "d".repeat(64);
        let pack_2 = "e".repeat(64);
        let packs = vec![
            PackManifestEntry {
                pack_id: pack_1.clone(),
                size: 1024,
                content_hash: pack_1.clone(),
                ref_tips: vec!["a".repeat(40)],
                object_count: 1,
            },
            PackManifestEntry {
                pack_id: pack_2.clone(),
                size: 2048,
                content_hash: pack_2.clone(),
                ref_tips: vec!["b".repeat(40)],
                object_count: 2,
            },
        ];
        let (shard_hash, _shard_index, shard_write) =
            compact_shard_index(1, &shard_hashes).unwrap();
        let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
        let bulk = BulkData {
            shard_index: shard_write,
            pack_index: pack_write,
        };

        upload_segmented_bulk(&store, &router, &bulk).await.unwrap();

        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest.shard_index_hash = shard_hash;
        manifest.pack_index_hash = pack_hash;
        manifest.generation = 1;
        manifest.seal_git_validation();
        crate::core::remote_layout::initialize(&store, &router)
            .await
            .unwrap();
        create_manifest(&store, &router, &manifest).await.unwrap();

        // Compact: only keep shard "a" and pack "pack_1".
        let reachable_shards: HashSet<String> = ["a".repeat(64)].into_iter().collect();
        let reachable_packs: HashSet<String> = [pack_1.clone()].into_iter().collect();

        let result = compact_bulk_lists(&store, &router, &reachable_shards, &reachable_packs)
            .await
            .unwrap();

        assert!(result.manifest_updated);
        assert_eq!(result.shards_removed, 2); // removed "b" and "c"
        assert_eq!(result.packs_removed, 1); // removed "pack_2"

        // Verify the manifest now points to smaller bulk lists.
        let (new_manifest, _etag) = read_manifest(&store, &router).await.unwrap();
        let new_shards = read_bulk_shard_list(&store, &router, &new_manifest.shard_index_hash)
            .await
            .unwrap();
        assert_eq!(new_shards.len(), 1);
        assert_eq!(new_shards[0], "a".repeat(64));

        let new_packs = read_bulk_pack_list(&store, &router, &new_manifest.pack_index_hash)
            .await
            .unwrap();
        assert_eq!(new_packs.len(), 1);
        assert_eq!(new_packs[0].pack_id, pack_1);
    }
}
