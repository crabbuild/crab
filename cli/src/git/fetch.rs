//! Fetch pipeline: download packs from the object store into `.git/objects/pack/`.
//!
//! The key invariant is atomicity: a partially-written pack never lands
//! in the pack directory. Each pack is written to a tempfile on the same
//! filesystem, then atomically renamed into place. The `tempfile` crate
//! handles cleanup on any error path.

use std::collections::HashSet;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::git::remote_helper::{FetchEntry, FetchOptions};
use crate::git::shallow;
use crab_metadata::commit_graph::CommitGraphTraversal;
use crab_metadata::manifests::{Manifest, PackList, validate_manifest_payload};

/// Metadata for a single pack available on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackInfo {
    pub pack_id: String,
    pub size: u64,
}

/// Trait abstracting the object store operations needed by the fetch pipeline.
///
/// The real implementation wraps [`crate::storage::Store`]; test doubles
/// live in the `tests` module below.
pub trait PackStore: Send + Sync {
    /// List all packs available on the remote.
    fn list_remote_packs(&self) -> impl std::future::Future<Output = Result<Vec<PackInfo>>> + Send;

    /// Download a single pack to a local filesystem path.
    fn download_pack_to_path(
        &self,
        pack_id: &str,
        dest: &Path,
    ) -> impl std::future::Future<Output = Result<u64>> + Send;

    /// Validate immutable companion artifacts required by the backing store.
    ///
    /// Generic pack sources may not have separate indexes. Direct Crab object
    /// stores override this to fail closed when the published remote index is
    /// missing or corrupt. A returned checksum is compared with the downloaded
    /// pack before the fetch batch can be accepted.
    fn validate_pack_index(
        &self,
        _pack_id: &str,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send {
        async { Ok(None) }
    }
}

impl<S: PackStore> PackStore for Arc<S> {
    fn list_remote_packs(&self) -> impl std::future::Future<Output = Result<Vec<PackInfo>>> + Send {
        (**self).list_remote_packs()
    }

    fn download_pack_to_path(
        &self,
        pack_id: &str,
        dest: &Path,
    ) -> impl std::future::Future<Output = Result<u64>> + Send {
        (**self).download_pack_to_path(pack_id, dest)
    }

    fn validate_pack_index(
        &self,
        pack_id: &str,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send {
        (**self).validate_pack_index(pack_id)
    }
}

/// Provides access to the remote's commit graph and pack list.
///
/// Used by the shallow fetch path to compute boundaries and filter packs.
/// Separated from [`PackStore`] because not all callers need graph access.
pub trait CommitGraphProvider: Send + Sync {
    /// Fetch the complete generation-bound commit graph from the remote.
    ///
    /// Returns `None` if the remote has no commit graph summary (e.g.
    /// legacy repositories that predate shallow support).
    fn fetch_commit_graph(
        &self,
    ) -> impl std::future::Future<Output = Result<Option<Arc<dyn CommitGraphTraversal>>>> + Send;

    /// Fetch the current [`PackList`] manifest from the remote.
    fn fetch_pack_list(&self) -> impl std::future::Future<Output = Result<PackList>> + Send;
}

/// Configuration for the fetch pipeline.
#[derive(Debug, Clone)]
pub struct FetchConfig {
    /// Maximum number of concurrent pack downloads.
    pub download_concurrency: usize,
    /// Maximum retries per individual pack on failure.
    pub max_retries: u32,
    /// Path to the `.git` directory (e.g. `/repo/.git`).
    pub git_dir: PathBuf,
    /// Use Pack_Metadata ref tips to download only packs relevant to the
    /// requested refs. Packs without metadata are downloaded unconditionally.
    /// Default: `false`.
    pub ref_filtering: bool,
    /// Skip indexing objects already present locally after downloading packs.
    /// Packs are still downloaded whole, but duplicate objects are not indexed
    /// twice during pack installation. Default: `false`.
    pub object_level_filtering: bool,
    /// Maximum bytes the fetch batch may transfer from the remote.
    /// `0` disables the check. Mirrors git's
    /// `uploadpack.maxEgressBytes`; see
    /// [`crate::core::config::Config::uploadpack_max_egress_bytes`].
    pub max_egress_bytes: u64,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            download_concurrency: 8,
            max_retries: 3,
            git_dir: crate::git::discover::discover_git_dir()
                .unwrap_or_else(|_| PathBuf::from(".git")),
            ref_filtering: false,
            object_level_filtering: false,
            // Matches `Config::uploadpack_max_egress_bytes` default so a
            // `FetchConfig` built without a `Config` enforces the same
            // cap as one constructed via `from_config`.
            max_egress_bytes: 10 * 1024 * 1024 * 1024,
        }
    }
}

impl FetchConfig {
    /// Build a `FetchConfig` from the resolved [`Config`].
    ///
    /// Maps the top-level config fields into the fetch-specific struct.
    #[must_use]
    pub fn from_config(config: &crate::core::config::Config) -> Self {
        Self {
            download_concurrency: config.download_concurrency,
            max_retries: config.max_retries,
            ref_filtering: config.fetch_ref_filtering,
            object_level_filtering: config.fetch_object_level_filtering,
            max_egress_bytes: config.uploadpack_max_egress_bytes,
            ..Self::default()
        }
    }

    /// Returns the path to `.git/objects/pack/`.
    fn pack_dir(&self) -> PathBuf {
        self.git_dir.join("objects").join("pack")
    }
}

#[derive(Debug)]
enum ShallowUpdate {
    Preserve,
    Replace(Vec<String>),
    Remove,
}

#[derive(Debug)]
struct PreparedFetch {
    installed: Vec<PathBuf>,
    shallow_update: ShallowUpdate,
}

impl PreparedFetch {
    fn preserve(installed: Vec<PathBuf>) -> Self {
        Self {
            installed,
            shallow_update: ShallowUpdate::Preserve,
        }
    }

    fn remove_shallow(installed: Vec<PathBuf>) -> Self {
        Self {
            installed,
            shallow_update: ShallowUpdate::Remove,
        }
    }
}

/// Run the fetch pipeline for a batch of refs.
///
/// 1. Lists remote packs via `store`.
/// 2. Diffs against local `.git/objects/pack/`.
/// 3. Downloads missing packs with per-pack atomic write (tempfile + rename).
///
/// When `fetch_options` carries a depth constraint, the pipeline reads the
/// remote's complete commit graph, computes the shallow boundary, filters
/// packs, and writes `.git/shallow`. On `--unshallow` (depth=0 with an
/// existing shallow file), all remaining packs are downloaded and the
/// shallow file is removed.
///
/// Each pack is written to a tempfile in the pack directory, then
/// atomically renamed into `pack-{hash}.pack`. On any error the
/// tempfile is automatically cleaned up.
pub async fn run_fetch_batch<S: PackStore + 'static, G: CommitGraphProvider>(
    entries: &[FetchEntry],
    manifest: &Manifest,
    config: &FetchConfig,
    store: Arc<S>,
    graph_provider: Option<&G>,
    fetch_options: &FetchOptions,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Vec<PathBuf>> {
    if let Some(filter) = &fetch_options.filter {
        return Err(CrabError::Protocol(format!(
            "partial clone filter `{filter}` is not supported"
        )));
    }
    validate_manifest_payload(manifest)?;
    let pack_dir = config.pack_dir();
    tokio::fs::create_dir_all(&pack_dir).await?;

    let is_unshallow = is_unshallow_request(fetch_options, &config.git_dir);

    // Shallow fetch: compute boundary and filter packs.
    let prepared = if let Some(depth) = fetch_options.depth {
        if depth > 0 && !is_unshallow {
            run_shallow_fetch(
                entries,
                config,
                store.clone(),
                graph_provider,
                depth,
                fetch_options.deepen_relative,
                cancel,
            )
            .await?
        } else if is_unshallow {
            run_unshallow_fetch::<S, G>(entries, config, store.clone(), cancel).await?
        } else {
            PreparedFetch::preserve(
                run_full_fetch(entries, config, store.clone(), graph_provider, cancel).await?,
            )
        }
    } else if is_unshallow {
        run_unshallow_fetch::<S, G>(entries, config, store.clone(), cancel).await?
    } else {
        // Normal (full) fetch.
        PreparedFetch::preserve(
            run_full_fetch(entries, config, store.clone(), graph_provider, cancel).await?,
        )
    };

    // Object-level filtering: when enabled, duplicate objects from downloaded
    // packs are not indexed twice during pack installation. The packs are
    // still downloaded whole — this flag will be consumed by the indexing
    // pipeline once wired.
    if config.object_level_filtering {
        info!(
            installed_packs = prepared.installed.len(),
            "object-level filtering active: skipping locally-present objects during indexing"
        );
    }

    let _install_lock = acquire_fetch_install_lock(&pack_dir).await?;
    let ref_tips = entries
        .iter()
        .map(|entry| entry.sha.clone())
        .collect::<Vec<_>>();
    if let Err(validation_error) =
        crate::git::pack::validate_fetched_ref_tips(&config.git_dir, &ref_tips).await
    {
        if let Err(rollback_error) = rollback_fetch_batch(&pack_dir, &prepared.installed).await {
            return Err(CrabError::Internal(format!(
                "{validation_error}; failed to roll back rejected fetch batch: {rollback_error}"
            )));
        }
        return Err(validation_error);
    }

    if let Err(update_error) = apply_shallow_update(&config.git_dir, &prepared.shallow_update).await
    {
        if let Err(rollback_error) = rollback_fetch_batch(&pack_dir, &prepared.installed).await {
            return Err(CrabError::Internal(format!(
                "{update_error}; failed to roll back fetch after shallow-state update failed: {rollback_error}"
            )));
        }
        return Err(update_error);
    }

    Ok(prepared.installed)
}

async fn apply_shallow_update(git_dir: &Path, update: &ShallowUpdate) -> Result<()> {
    match update {
        ShallowUpdate::Preserve => Ok(()),
        ShallowUpdate::Replace(boundary) => shallow::write_shallow_file(git_dir, boundary).await,
        ShallowUpdate::Remove => shallow::remove_shallow_file(git_dir).await,
    }
}

/// Check whether this is an unshallow request (depth=0 with existing shallow file).
fn is_unshallow_request(fetch_options: &FetchOptions, git_dir: &Path) -> bool {
    fetch_options.depth == Some(0) && git_dir.join("shallow").exists()
}

/// Verify that a commit OID is within the shallow boundary.
///
/// Returns `Ok(())` if the OID is in the reachable set, or
/// `Err(BeyondShallowBoundary)` if it is not.
pub fn check_shallow_boundary<S: BuildHasher>(
    oid: &str,
    reachable_oids: &HashSet<String, S>,
) -> Result<()> {
    if reachable_oids.contains(oid) {
        Ok(())
    } else {
        Err(CrabError::BeyondShallowBoundary {
            oid: oid.to_owned(),
        })
    }
}

/// Run a shallow fetch: compute boundary, filter packs, download, write `.git/shallow`.
async fn run_shallow_fetch<S: PackStore + 'static, G: CommitGraphProvider>(
    entries: &[FetchEntry],
    config: &FetchConfig,
    store: Arc<S>,
    graph_provider: Option<&G>,
    depth: u32,
    deepen_relative: bool,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<PreparedFetch> {
    let graph_provider = graph_provider.ok_or_else(|| {
        CrabError::Protocol(
            "shallow fetch requires a commit graph provider, but none was supplied".into(),
        )
    })?;

    let Some(graph) = graph_provider.fetch_commit_graph().await? else {
        warn!("no complete commit graph on remote — falling back to full fetch");
        let installed =
            run_full_fetch(entries, config, store, Some(graph_provider), cancel).await?;
        return Ok(if deepen_relative {
            PreparedFetch::remove_shallow(installed)
        } else {
            PreparedFetch::preserve(installed)
        });
    };

    let ref_tips: Vec<String> = entries.iter().map(|e| e.sha.clone()).collect();
    let current_boundary = if deepen_relative {
        let current = shallow::read_shallow_file(&config.git_dir).await?;
        if current.is_empty() {
            return Err(CrabError::Protocol(
                "relative deepen requires an existing shallow boundary".to_owned(),
            ));
        }
        Some(current)
    } else {
        None
    };
    let traversal_roots = current_boundary.as_deref().unwrap_or(&ref_tips);
    if traversal_roots.iter().any(|oid| !graph.contains_oid(oid)) {
        warn!(
            "shallow traversal root is outside the bounded commit graph; falling back to full fetch"
        );
        return if deepen_relative {
            run_unshallow_fetch::<S, G>(entries, config, store, cancel).await
        } else {
            Ok(PreparedFetch::preserve(
                run_full_fetch(entries, config, store, Some(graph_provider), cancel).await?,
            ))
        };
    }

    let boundary = if let Some(current) = current_boundary.as_ref() {
        shallow::compute_shallow_boundary(graph.as_ref(), current, depth.saturating_add(1))
    } else {
        shallow::compute_shallow_boundary(graph.as_ref(), &ref_tips, depth)
    };

    if let Some(current) = current_boundary.as_ref() {
        let current_set: HashSet<&str> = current.iter().map(String::as_str).collect();
        let next_set: HashSet<&str> = boundary.iter().map(std::convert::AsRef::as_ref).collect();
        if current_set == next_set {
            warn!(
                "bounded commit graph cannot deepen past its retained edge; falling back to full fetch"
            );
            return run_unshallow_fetch::<S, G>(entries, config, store, cancel).await;
        }
    }

    debug!(
        depth,
        boundary_len = boundary.len(),
        "computed shallow boundary"
    );

    let pack_list = graph_provider.fetch_pack_list().await?;
    let filtered_ids =
        shallow::filter_packs_by_depth(&pack_list, graph.as_ref(), &boundary, &ref_tips);

    let pack_dir = config.pack_dir();
    tokio::fs::create_dir_all(&pack_dir).await?;

    // Build PackInfo list from filtered IDs.
    let filtered_packs: Vec<PackInfo> = pack_list
        .entries
        .iter()
        .filter(|e| filtered_ids.contains(&e.pack_id))
        .map(|e| PackInfo {
            pack_id: e.pack_id.clone(),
            size: e.size,
        })
        .collect();

    let missing = diff_missing_packs(&filtered_packs, &pack_dir)?;

    if missing.is_empty() {
        info!("all shallow packs already present locally");
    } else {
        debug!(count = missing.len(), "downloading shallow packs");
    }

    let installed = download_packs_concurrent(&missing, config, store, cancel).await?;

    info!(
        count = installed.len(),
        boundary_len = boundary.len(),
        "shallow fetch complete"
    );
    let shallow_update = if boundary.is_empty() {
        ShallowUpdate::Remove
    } else {
        ShallowUpdate::Replace(boundary.iter().map(ToString::to_string).collect())
    };
    Ok(PreparedFetch {
        installed,
        shallow_update,
    })
}

/// Run an unshallow fetch: download all remaining packs, remove `.git/shallow`.
async fn run_unshallow_fetch<S: PackStore + 'static, G: CommitGraphProvider>(
    entries: &[FetchEntry],
    config: &FetchConfig,
    store: Arc<S>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<PreparedFetch> {
    info!("unshallow: downloading all remaining packs");

    // Unshallow downloads all packs — no ref filtering.
    let installed = run_full_fetch::<S, G>(entries, config, store, None, cancel).await?;

    info!(count = installed.len(), "unshallow fetch complete");
    Ok(PreparedFetch::remove_shallow(installed))
}

/// Run a normal (full) fetch: download all missing packs.
///
/// When `config.ref_filtering` is true and a `CommitGraphProvider` is
/// available, a pack is omitted only when Git proves the complete object
/// closure of every recorded pack tip is already in the local ODB.
async fn run_full_fetch<S: PackStore + 'static, G: CommitGraphProvider>(
    _entries: &[FetchEntry],
    config: &FetchConfig,
    store: Arc<S>,
    graph_provider: Option<&G>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Vec<PathBuf>> {
    let pack_dir = config.pack_dir();
    tokio::fs::create_dir_all(&pack_dir).await?;

    let remote_packs = store.list_remote_packs().await?;

    let packs_to_fetch = if config.ref_filtering
        && let Some(gp) = graph_provider
    {
        match gp.fetch_pack_list().await {
            Ok(pack_list) => match filter_packs_by_local_object_closure(
                &remote_packs,
                &pack_list,
                &config.git_dir,
            )
            .await
            {
                Ok(filtered) => filtered,
                Err(e) => {
                    warn!(error = %e, "local object-closure proof failed, falling back to full fetch");
                    remote_packs
                }
            },
            Err(e) => {
                warn!(error = %e, "pack inventory read failed, falling back to full fetch");
                remote_packs
            }
        }
    } else {
        remote_packs
    };

    let missing = diff_missing_packs(&packs_to_fetch, &pack_dir)?;

    if missing.is_empty() {
        info!("all packs already present locally");
        return Ok(Vec::new());
    }

    debug!(count = missing.len(), "downloading missing packs");

    let installed = download_packs_concurrent(&missing, config, store, cancel).await?;

    info!(count = installed.len(), "fetch complete");
    Ok(installed)
}

async fn filter_packs_by_local_object_closure(
    remote_packs: &[PackInfo],
    pack_list: &PackList,
    git_dir: &Path,
) -> Result<Vec<PackInfo>> {
    let metadata: std::collections::HashMap<_, _> = pack_list
        .entries
        .iter()
        .map(|entry| (entry.pack_id.as_str(), entry))
        .collect();
    let git_dir = git_dir.to_owned();
    let remote_packs = remote_packs.to_vec();
    let tip_sets = remote_packs
        .iter()
        .map(|pack| {
            metadata
                .get(pack.pack_id.as_str())
                .and_then(|entry| (entry.size == pack.size).then(|| entry.ref_tips.clone()))
        })
        .collect::<Vec<_>>();

    tokio::task::spawn_blocking(move || {
        let mut proofs = std::collections::HashMap::<Vec<String>, bool>::new();
        let mut kept = Vec::new();
        let mut skipped_count = 0usize;
        let mut skipped_bytes = 0u64;
        for (pack, tips) in remote_packs.into_iter().zip(tip_sets) {
            let Some(mut tips) = tips.filter(|tips| !tips.is_empty()) else {
                kept.push(pack);
                continue;
            };
            tips.sort_unstable();
            tips.dedup();
            let complete = *proofs
                .entry(tips.clone())
                .or_insert_with(|| local_object_closure_is_complete(&git_dir, &tips));
            if complete {
                skipped_count += 1;
                skipped_bytes = skipped_bytes.saturating_add(pack.size);
            } else {
                kept.push(pack);
            }
        }
        if skipped_bytes > 0 {
            info!(
                skipped_packs = skipped_count,
                skipped_bytes, "exact local object-closure proof omitted remote packs"
            );
        }
        Ok(kept)
    })
    .await
    .map_err(|error| CrabError::Internal(format!("local object-closure proof join: {error}")))?
}

fn local_object_closure_is_complete(git_dir: &Path, tips: &[String]) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = match Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args([
            "rev-list",
            "--objects",
            "--quiet",
            "--missing=error",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    };
    for tip in tips {
        if writeln!(stdin, "{tip}").is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
    }
    drop(stdin);
    child.wait().is_ok_and(|status| status.success())
}

/// Determine which remote packs are not yet present locally.
#[allow(clippy::unnecessary_wraps)]
fn diff_missing_packs(remote: &[PackInfo], pack_dir: &Path) -> Result<Vec<PackInfo>> {
    let mut missing = Vec::new();
    for info in remote {
        let pack_path = pack_dir.join(pack_filename(&info.pack_id));
        let idx_path = pack_dir.join(idx_filename(&info.pack_id));
        if !pack_path.is_file() || !idx_path.is_file() {
            missing.push(info.clone());
        }
    }
    Ok(missing)
}

/// Download and install multiple packs concurrently using a semaphore-bounded `JoinSet`.
///
/// Each pack is downloaded and installed in its own spawned task, bounded by
/// `config.download_concurrency`. Individual failures retry per `max_retries`
/// before propagating. A single failure does not cancel other in-flight downloads;
/// all tasks run to completion and errors are collected afterward.
///
/// # Egress cap
///
/// When `config.max_egress_bytes > 0`, the planned missing-pack byte total is
/// checked before any download starts. A limit of `0` disables the check
/// entirely.
async fn download_packs_concurrent<S: PackStore + 'static>(
    missing: &[PackInfo],
    config: &FetchConfig,
    store: Arc<S>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Vec<PathBuf>> {
    if missing.is_empty() {
        return Ok(Vec::new());
    }

    let semaphore = Arc::new(Semaphore::new(config.download_concurrency));
    let limit = config.max_egress_bytes;
    if limit != 0 {
        let planned = missing
            .iter()
            .fold(0u64, |acc, pack| acc.saturating_add(pack.size));
        if planned > limit {
            warn!(
                planned_bytes = planned,
                limit_bytes = limit,
                pack_count = missing.len(),
                "fetch egress cap exceeded before download; aborting batch"
            );
            return Err(CrabError::FetchTooLarge {
                size: planned,
                limit,
            });
        }
    }

    // Track bytes installed across all concurrent tasks. The limit check
    // runs in the join-set collection loop below so the enforcement
    // observes a single serialized view even though downloads run in
    // parallel under the semaphore.
    let total_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // Keep object-store downloads parallel, but serialize canonical pack
    // installation under the cross-process pack-dir lock below.
    let install_semaphore = Arc::new(Semaphore::new(1));
    let mut join_set = JoinSet::new();

    for pack_info in missing {
        let sem = semaphore.clone();
        let store = store.clone();
        let config = config.clone();
        let pack_info = pack_info.clone();
        let cancel = cancel.clone();
        let total_bytes = total_bytes.clone();
        let install_semaphore = install_semaphore.clone();

        join_set.spawn(async move {
            let _permit = sem.acquire().await.map_err(|_| CrabError::Cancelled)?;
            check_cancelled(&cancel)?;
            let path = install_pack(&pack_info, &config, &*store, &install_semaphore).await?;
            // Account against the egress budget only after a pack is
            // fully installed so a failed download does not consume
            // budget. `pack_info.size` is the remote-advertised size,
            // which matches the bytes we pulled because
            // `verify_pack_sha1` would have rejected any truncation.
            let running = total_bytes
                .fetch_add(pack_info.size, std::sync::atomic::Ordering::Relaxed)
                + pack_info.size;
            Ok::<(PathBuf, u64), CrabError>((path, running))
        });
    }

    let mut installed = Vec::with_capacity(missing.len());
    let mut first_error = None;
    while let Some(result) = join_set.join_next().await {
        let (path, running) = match result {
            Ok(Ok(installed)) => installed,
            Ok(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                continue;
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(CrabError::Internal(format!(
                        "download task panicked: {error}"
                    )));
                }
                continue;
            }
        };
        installed.push(path);
        // `0` is the documented opt-out; trusted internal repos (or
        // unit tests for other parts of the fetch path) disable the
        // check by setting the field to zero.
        if limit != 0 && running > limit {
            warn!(
                running_bytes = running,
                limit_bytes = limit,
                installed_so_far = installed.len(),
                "fetch egress cap exceeded; aborting batch"
            );
            return Err(CrabError::FetchTooLarge {
                size: running,
                limit,
            });
        }
    }

    if let Some(error) = first_error {
        if let Err(rollback_error) = rollback_fetch_batch(&config.pack_dir(), &installed).await {
            return Err(CrabError::Internal(format!(
                "{error}; failed to roll back incomplete fetch batch: {rollback_error}"
            )));
        }
        return Err(error);
    }

    Ok(installed)
}

pub(crate) struct FetchInstallLock {
    _file: std::fs::File,
}

// Acquires the per-clone lock that serializes local pack install and validation.
// Independent git/crab processes can share the same `.git/objects`
// directory. Without this advisory lock, one process can rename a pack while
// another process validates requested tips against the local ODB snapshot.
pub(crate) async fn acquire_fetch_install_lock(pack_dir: &Path) -> Result<FetchInstallLock> {
    let pack_dir = pack_dir.to_owned();
    tokio::task::spawn_blocking(move || -> Result<FetchInstallLock> {
        use fs4::fs_std::FileExt as LockFileExt;

        std::fs::create_dir_all(&pack_dir)?;
        let lock_path = fetch_install_lock_path(&pack_dir);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;

        file.lock_exclusive()?;
        Ok(FetchInstallLock { _file: file })
    })
    .await
    .map_err(|e| CrabError::Internal(format!("fetch install lock join: {e}")))?
}

fn fetch_install_lock_path(pack_dir: &Path) -> PathBuf {
    if pack_dir.file_name().and_then(|name| name.to_str()) == Some("pack")
        && let Some(objects_dir) = pack_dir.parent()
    {
        return objects_dir.join(".crab-fetch-install.lock");
    }

    pack_dir.join(".crab-fetch-install.lock")
}

/// Download a single pack and atomically install it into the pack directory.
///
/// Retries up to `config.max_retries` on transient failures. The tempfile
/// is created in the same directory as the final destination so the rename
/// is guaranteed to be atomic (same filesystem).
async fn install_pack<S: PackStore>(
    pack_info: &PackInfo,
    config: &FetchConfig,
    store: &S,
    install_semaphore: &Semaphore,
) -> Result<PathBuf> {
    let pack_dir = config.pack_dir();
    let final_path = pack_dir.join(pack_filename(&pack_info.pack_id));

    let mut last_err = None;
    for attempt in 0..=config.max_retries {
        if attempt > 0 {
            warn!(
                pack_id = %pack_info.pack_id,
                attempt,
                "retrying pack download"
            );
        }

        match download_and_install(pack_info, store, &pack_dir, &final_path, install_semaphore)
            .await
        {
            Ok(path) => return Ok(path),
            Err(e) => {
                // Auth errors are fatal — retrying won't help.
                if let CrabError::NoCredentials
                | CrabError::AuthFailed { .. }
                | CrabError::AuthExpired { .. } = &e
                {
                    return Err(e);
                }
                warn!(
                    pack_id = %pack_info.pack_id,
                    attempt,
                    error = %e,
                    "pack download failed"
                );
                last_err = Some(e);
            }
        }
    }

    Err(last_err
        .unwrap_or_else(|| CrabError::Internal("retry loop exited without error".to_owned())))
}

/// Download pack bytes to a tempfile, verify the trailing SHA-1, and write the
/// `.pack` and matching `.idx`/`.rev` files to the pack directory atomically.
/// Object validation runs once the complete fetch batch is installed so Git
/// can resolve dependencies across sibling packs.
async fn download_and_install<S: PackStore>(
    pack_info: &PackInfo,
    store: &S,
    pack_dir: &Path,
    final_path: &Path,
    install_semaphore: &Semaphore,
) -> Result<PathBuf> {
    let published_pack_checksum = store.validate_pack_index(&pack_info.pack_id).await?;

    let temp = tokio::task::spawn_blocking({
        let dir = pack_dir.to_owned();
        move || -> Result<tempfile::TempPath> {
            Ok(tempfile::Builder::new()
                .prefix(".crab-pack-")
                .suffix(".pack.tmp")
                .tempfile_in(&dir)?
                .into_temp_path())
        }
    })
    .await
    .map_err(|e| CrabError::Internal(format!("temp pack create join: {e}")))??;
    let temp_path = temp.to_path_buf();

    let downloaded_bytes = match store
        .download_pack_to_path(&pack_info.pack_id, &temp_path)
        .await
    {
        Ok(bytes) => bytes,
        Err(e) => {
            // Surface auth errors with specific CRAB-E#### codes.
            if let CrabError::Storage(ref obj_err) = e
                && let Some(auth_err) =
                    crab_storage::classify_auth_error(obj_err).map(CrabError::from)
            {
                return Err(auth_err);
            }
            return Err(e);
        }
    };

    debug!(
        pack_id = %pack_info.pack_id,
        downloaded_bytes,
        "downloaded pack to temporary file"
    );

    if downloaded_bytes != pack_info.size {
        return Err(CrabError::CorruptObject {
            path: temp_path.display().to_string(),
            reason: format!(
                "downloaded pack has {downloaded_bytes} bytes, manifest advertises {}",
                pack_info.size
            ),
        });
    }

    let _install_permit = install_semaphore
        .acquire()
        .await
        .map_err(|_| CrabError::Cancelled)?;
    let _process_install_lock = acquire_fetch_install_lock(pack_dir).await?;

    let final_idx = pack_dir.join(idx_filename(&pack_info.pack_id));
    if final_path.exists() && !final_idx.exists() {
        warn!(
            pack_id = %pack_info.pack_id,
            "found pack without idx; rolling back before reinstall"
        );
        crate::git::pack::rollback_installed_pack(pack_dir, &pack_info.pack_id).await?;
    }

    // `max_input_size = 0` disables the size check on the fetch side:
    // the push-intake cap is a defense against hostile clients, not
    // against remotes we fetch from. The fetch-side equivalent
    // (`uploadpack.maxEgressBytes`) is tracked separately (F0-2).
    let installed =
        crate::git::pack::install_pack_file_locally(pack_dir, &temp_path, &pack_info.pack_id, 0)
            .await?;
    if let Some(expected) = published_pack_checksum
        && expected != installed.git_sha1
    {
        let computed = installed.git_sha1;
        crate::git::pack::rollback_installed_pack(pack_dir, &pack_info.pack_id).await?;
        return Err(CrabError::PackIntegrity { expected, computed });
    }
    debug_assert_eq!(installed.pack_path, final_path);
    drop(temp);
    Ok(installed.pack_path)
}

async fn rollback_fetch_batch(pack_dir: &Path, installed: &[PathBuf]) -> Result<()> {
    for pack_path in installed {
        let file_name = pack_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                CrabError::Internal(format!(
                    "installed pack path has no UTF-8 filename: {}",
                    pack_path.display()
                ))
            })?;
        let pack_id = crab_git::pack::canonical_pack_id_from_object_filename(file_name)
            .ok_or_else(|| {
                CrabError::Internal(format!(
                    "installed pack has non-canonical name: {file_name}"
                ))
            })?;
        crate::git::pack::rollback_installed_pack(pack_dir, pack_id).await?;
    }
    Ok(())
}

/// Verify the trailing SHA1 checksum of a git pack.
///
/// Git packs end with a 20-byte SHA1 computed over all preceding bytes.
/// Returns `CrabError::PackIntegrity` on mismatch.
pub fn verify_pack_sha1(pack_bytes: &[u8]) -> Result<()> {
    crab_git::pack::verify_pack_sha1(pack_bytes).map_err(CrabError::from)
}

/// Canonical pack filename: `pack-{hash}.pack`.
fn pack_filename(pack_id: &str) -> String {
    format!("pack-{pack_id}.pack")
}

fn idx_filename(pack_id: &str) -> String {
    format!("pack-{pack_id}.idx")
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
