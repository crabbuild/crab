//! Background refresh loop for branch tracking.
//!
//! Polls for remote ref changes and local `.git/HEAD` changes at a
//! configurable interval. When the tracked branch advances:
//!
//! 1. Build a new snapshot generation from the new HEAD tree.
//! 2. Diff old vs new tree to find changed paths.
//! 3. Detect conflicts (paths changed in both base and overlay).
//! 4. Reconcile the overlay (discard stale entries).
//! 5. Atomically swap the generation in the resolver.
//!
//! Inspired by artifact-fs's `watcher.Poller` for local HEAD polling
//! and extended with remote ref polling.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::core::error::{CrabError, Result};
use crate::overlay::OverlayStore;
use crate::pipeline::{PipelineConfig, PipelineOutput};
#[cfg(test)]
use crate::repository::{
    GitRemoteRefFetcher, NoopRemoteRefFetcher, commit_time_from_oid, redact_url,
};
use crate::repository::{RemoteRefFetcher, normalized_fetch_ref, reconcile_fetched_ref};
use crate::resolver::OverlayLookup;
use crate::snapshot::{BaseNode, SnapshotStore};

// ---------------------------------------------------------------------------
// Backoff state
// ---------------------------------------------------------------------------

/// Per-repo exponential backoff state for fetch failures.
///
/// Doubles the polling interval on each consecutive failure up to
/// `max_interval`, and resets to `base_interval` on success.
pub struct BackoffState {
    /// Current polling interval (may be elevated after failures).
    pub current_interval: Duration,
    /// Configured base interval to reset to on success.
    pub base_interval: Duration,
    /// Upper bound for the backoff interval.
    pub max_interval: Duration,
    /// Last fetch result description ("ok" or error message).
    pub last_fetch_result: Option<String>,
}

impl BackoffState {
    /// Create a new backoff state with the given base and max intervals.
    pub fn new(base_interval: Duration, max_interval: Duration) -> Self {
        Self {
            current_interval: base_interval,
            base_interval,
            max_interval,
            last_fetch_result: None,
        }
    }

    /// Record a fetch failure: double the interval (capped at max) and
    /// store the error description.
    pub fn on_failure(&mut self, error: &str) {
        self.current_interval = (self.current_interval * 2).min(self.max_interval);
        self.last_fetch_result = Some(error.to_owned());
    }

    /// Record a fetch success: reset to base interval.
    pub fn on_success(&mut self) {
        self.current_interval = self.base_interval;
        self.last_fetch_result = Some("ok".to_owned());
    }
}

// ---------------------------------------------------------------------------
// Credential redaction
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for the refresh loop.
#[derive(Debug, Clone)]
pub struct RefreshConfig {
    /// Interval between remote ref polls (default 30s).
    pub remote_poll_interval: Duration,
    /// Interval between local `.git/HEAD` polls (default 500ms).
    pub local_poll_interval: Duration,
    /// Path to the `.git` directory of the repository.
    pub git_dir: PathBuf,
}

impl Default for RefreshConfig {
    fn default() -> Self {
        Self {
            remote_poll_interval: Duration::from_secs(30),
            local_poll_interval: Duration::from_millis(500),
            git_dir: PathBuf::from(".git"),
        }
    }
}

// ---------------------------------------------------------------------------
// Remote ref fetcher trait
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Local HEAD watcher
// ---------------------------------------------------------------------------

/// Tracks the selected local ref through the shared Git ref resolver.
struct LocalHeadWatcher {
    git_dir: PathBuf,
    tracked_ref: Option<String>,
    last_selection: Option<(String, String)>,
}

impl LocalHeadWatcher {
    fn new(git_dir: PathBuf, tracked_ref: Option<String>) -> Self {
        Self {
            git_dir,
            tracked_ref,
            last_selection: None,
        }
    }

    fn poll(&mut self) -> bool {
        let selection = self.read_selection();
        let selection = match selection {
            Ok(selection) => selection,
            Err(error) => {
                debug!(%error, "cannot resolve tracked local ref");
                return false;
            }
        };
        let changed = self
            .last_selection
            .as_ref()
            .is_some_and(|last| last != &selection);
        self.last_selection = Some(selection);
        changed
    }

    fn read_selection(&self) -> Result<(String, String)> {
        let ref_name = match self.tracked_ref.as_deref().filter(|name| *name != "HEAD") {
            Some(name) => normalized_fetch_ref(name)?,
            None => crab_git::ref_resolve::resolve_head_symref_at(&self.git_dir)?
                .unwrap_or_else(|| "HEAD".to_owned()),
        };
        let oid = crab_git::ref_resolve::resolve_ref_at(&self.git_dir, &ref_name)?;
        Ok((oid, ref_name))
    }

    fn current_ref_name(&self) -> Option<String> {
        let (_, ref_name) = self.last_selection.as_ref()?;
        (ref_name != "HEAD").then(|| ref_name.clone())
    }

    fn current_ref_oid(&self) -> Option<String> {
        self.last_selection.as_ref().map(|(oid, _)| oid.clone())
    }
}

/// Detect paths that changed in both the base snapshot and the overlay.
///
/// For each changed path in the diff, checks if the overlay has a
/// non-delete entry for that path. Logs a warning for each conflict
/// but does not auto-resolve — the overlay entry is preserved.
fn detect_conflicts(changed_paths: &HashSet<String>, overlay: &Arc<OverlayStore>) -> Vec<String> {
    let mut conflicts = Vec::new();

    for path in changed_paths {
        if let Some(entry) = OverlayLookup::get(overlay.as_ref(), path)
            && !entry.is_deleted()
        {
            warn!(
                path = %path,
                overlay_kind = ?entry.kind,
                "conflict: file changed in both base and overlay, preserving overlay"
            );
            conflicts.push(path.clone());
        }
    }

    if !conflicts.is_empty() {
        warn!(
            count = conflicts.len(),
            "refresh detected conflicts — overlay entries preserved"
        );
    }

    conflicts
}

// ---------------------------------------------------------------------------
// Tree diff
// ---------------------------------------------------------------------------

/// Compute the set of paths that differ between two snapshot generations.
///
/// Collects all paths from both generations and returns those that exist
/// in only one generation or have different content (different OID, size,
/// or pointer).
fn diff_generations(
    snapshot: &SnapshotStore,
    old_gen: i64,
    new_gen: i64,
) -> Result<HashSet<String>> {
    let old_nodes = collect_all_nodes(snapshot, old_gen)?;
    let new_nodes = collect_all_nodes(snapshot, new_gen)?;

    let mut changed = HashSet::new();

    // Paths in old but not in new, or different content.
    for (path, old_node) in &old_nodes {
        match new_nodes.get(path) {
            Some(new_node) => {
                if nodes_differ(old_node, new_node) {
                    changed.insert(path.clone());
                }
            }
            None => {
                changed.insert(path.clone());
            }
        }
    }

    // Paths in new but not in old.
    for path in new_nodes.keys() {
        if !old_nodes.contains_key(path) {
            changed.insert(path.clone());
        }
    }

    debug!(
        changed_count = changed.len(),
        old_gen, new_gen, "tree diff complete"
    );
    Ok(changed)
}

/// Collect all nodes from a generation into a map keyed by path.
fn collect_all_nodes(
    snapshot: &SnapshotStore,
    generation: i64,
) -> Result<std::collections::HashMap<String, BaseNode>> {
    // Walk the tree recursively starting from root.
    let mut all_nodes = std::collections::HashMap::new();
    collect_children_recursive(snapshot, generation, "", &mut all_nodes)?;
    Ok(all_nodes)
}

/// Recursively collect all nodes under a parent path.
fn collect_children_recursive(
    snapshot: &SnapshotStore,
    generation: i64,
    parent: &str,
    out: &mut std::collections::HashMap<String, BaseNode>,
) -> Result<()> {
    let children = snapshot.list_children(generation, parent)?;
    for child in children {
        let path = child.path.clone();
        let is_dir = child.node_type == crate::snapshot::NodeType::Dir;
        out.insert(path.clone(), child);
        if is_dir {
            collect_children_recursive(snapshot, generation, &path, out)?;
        }
    }
    Ok(())
}

/// Check if two nodes differ in content-relevant fields.
fn nodes_differ(a: &BaseNode, b: &BaseNode) -> bool {
    a.object_oid != b.object_oid
        || a.pointer != b.pointer
        || a.size != b.size
        || a.mode != b.mode
        || a.node_type != b.node_type
}

use std::sync::Mutex as StdMutex;

// ---------------------------------------------------------------------------
// Refresh service
// ---------------------------------------------------------------------------

/// Background service that polls for branch changes and updates the
/// mounted filesystem's snapshot.
pub struct RefreshService {
    output: PipelineOutput,
    mountpoint: PathBuf,
    selection: PipelineConfig,
    overlay: Arc<OverlayStore>,
    remote_fetcher: Arc<dyn RemoteRefFetcher>,
    config: RefreshConfig,
    cancel: CancellationToken,
    /// Per-service backoff state for remote fetch failures.
    backoff: StdMutex<BackoffState>,
}

impl RefreshService {
    /// Create a new refresh service.
    pub fn new(
        output: &PipelineOutput,
        mountpoint: &Path,
        overlay: Arc<OverlayStore>,
        remote_fetcher: Arc<dyn RemoteRefFetcher>,
        config: RefreshConfig,
        selection: PipelineConfig,
        cancel: CancellationToken,
    ) -> Self {
        let backoff = BackoffState::new(config.remote_poll_interval, Duration::from_mins(10));
        Self {
            output: output.clone(),
            mountpoint: mountpoint.to_owned(),
            selection,
            overlay,
            remote_fetcher,
            config,
            cancel,
            backoff: StdMutex::new(backoff),
        }
    }

    /// Run the refresh loop until cancellation.
    ///
    /// Polls two timers in one task:
    /// - Remote ref polling at `remote_poll_interval` (with backoff on failure)
    /// - Local `.git/HEAD` polling at `local_poll_interval`
    ///
    /// Either trigger rebuilds the snapshot and swaps the generation.
    pub async fn run(&self) {
        let mut local_watcher = LocalHeadWatcher::new(
            self.config.git_dir.clone(),
            self.output.resolver.capture_view().tracked_ref.clone(),
        );
        let mut remote_ticker = tokio::time::interval(self.config.remote_poll_interval);
        let mut local_ticker = tokio::time::interval(self.config.local_poll_interval);

        // Capture before reading Git; queued work cannot overwrite a later
        // switch or adoption even when both transitions select the same ref.
        let expected = self.output.resolver.capture_view();
        local_watcher.poll();
        self.handle_local_change(&local_watcher, expected).await;

        // Skip the first immediate tick.
        remote_ticker.tick().await;
        local_ticker.tick().await;

        info!(
            remote_interval = ?self.config.remote_poll_interval,
            local_interval = ?self.config.local_poll_interval,
            tracked_ref = ?local_watcher.tracked_ref,
            "refresh loop started"
        );

        loop {
            tokio::select! {
                () = self.cancel.cancelled() => {
                    info!("refresh loop cancelled");
                    break;
                }
                _ = remote_ticker.tick() => {
                    self.poll_remote(&local_watcher).await;
                    // Adjust the remote ticker period based on backoff state.
                    let interval = self.backoff.lock()
                        .map_or(self.config.remote_poll_interval, |b| b.current_interval);
                    remote_ticker = tokio::time::interval(interval);
                    remote_ticker.tick().await; // consume the immediate first tick
                }
                _ = local_ticker.tick() => {
                    let expected = self.output.resolver.capture_view();
                    local_watcher.tracked_ref = expected.tracked_ref.clone();
                    if local_watcher.poll() {
                        info!("local HEAD change detected");
                        self.handle_local_change(&local_watcher, expected).await;
                    }
                }
            }
        }
    }

    /// Poll the remote for ref changes and refresh if needed.
    async fn poll_remote(&self, local_watcher: &LocalHeadWatcher) {
        let expected = self.output.resolver.capture_view();
        let ref_name = self.effective_ref_name(local_watcher);
        let Some(ref_name) = ref_name else {
            debug!("no ref to track for remote polling");
            return;
        };

        let fetcher = Arc::clone(&self.remote_fetcher);
        let ref_name_for_fetch = ref_name.clone();
        let fetch_result =
            tokio::task::spawn_blocking(move || fetcher.fetch_ref(&ref_name_for_fetch)).await;

        let remote_oid = match fetch_result {
            Ok(Ok(Some(oid))) => oid,
            Ok(Ok(None)) => {
                debug!(ref_name = %ref_name, "remote ref not found");
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_success();
                }
                return;
            }
            Ok(Err(e)) => {
                warn!(ref_name = %ref_name, error = %e, "remote ref fetch failed");
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_failure(&e.to_string());
                }
                return;
            }
            Err(e) => {
                warn!(ref_name = %ref_name, error = %e, "remote ref fetch task failed");
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_failure(&e.to_string());
                }
                return;
            }
        };

        let selected_oid = match reconcile_fetched_ref(&self.config.git_dir, &ref_name, &remote_oid)
        {
            Ok(oid) => oid,
            Err(error) => {
                warn!(ref_name = %ref_name, error = %error, "failed to reconcile local and remote commits");
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_failure(&error.to_string());
                }
                return;
            }
        };

        // Compare with current snapshot HEAD after preserving any local commit.
        let current_oid = self.output.resolver.head().map(|head| head.0);
        if current_oid.as_deref() == Some(selected_oid.as_str())
            && self.output.snapshot.current_generation().ok().flatten()
                == Some(self.output.resolver.generation())
        {
            debug!(ref_name = %ref_name, "remote ref unchanged");
            if let Ok(mut backoff) = self.backoff.lock() {
                backoff.on_success();
            }
            return;
        }

        info!(
            ref_name = %ref_name,
            old_oid = ?current_oid,
            new_oid = %selected_oid,
            "tracked branch advanced"
        );

        match self
            .refresh_to_oid(&selected_oid, &ref_name, expected)
            .await
        {
            Ok(()) => {
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_success();
                }
            }
            Err(e) => {
                warn!(error = %e, "refresh to remote OID failed");
                if let Ok(mut backoff) = self.backoff.lock() {
                    backoff.on_failure(&e.to_string());
                }
            }
        }
    }

    /// Handle a local HEAD change (branch switch or advance).
    async fn handle_local_change(
        &self,
        local_watcher: &LocalHeadWatcher,
        expected: Arc<crate::resolver::SnapshotView>,
    ) {
        let ref_name = self.effective_ref_name(local_watcher);
        let new_oid = local_watcher.current_ref_oid();

        let Some(new_oid) = new_oid else {
            debug!("no OID available after local HEAD change");
            return;
        };

        let current_oid = self.output.resolver.head().map(|head| head.0);
        if current_oid.as_deref() == Some(new_oid.as_str()) {
            debug!("local HEAD change but OID unchanged");
            return;
        }

        let ref_name = ref_name.unwrap_or_else(|| "HEAD".to_owned());
        info!(
            ref_name = %ref_name,
            old_oid = ?current_oid,
            new_oid = %new_oid,
            "local branch change"
        );

        if let Err(e) = self.refresh_to_oid(&new_oid, &ref_name, expected).await {
            warn!(error = %e, "refresh to local OID failed");
        }
    }

    /// Determine the effective ref name to track.
    ///
    /// If `--ref=<branch>` was specified, use that. Otherwise, use
    /// whatever HEAD currently points to.
    fn effective_ref_name(&self, local_watcher: &LocalHeadWatcher) -> Option<String> {
        if let Some(tracked) = self.output.resolver.capture_view().tracked_ref.clone() {
            return Some(tracked);
        }
        local_watcher.current_ref_name()
    }

    /// Refresh the snapshot to a new OID.
    ///
    /// 1. Build new snapshot from the new HEAD tree.
    /// 2. Diff old vs new generation.
    /// 3. Detect conflicts with overlay.
    /// 4. Reconcile overlay.
    /// 5. Atomically swap generation in resolver.
    async fn refresh_to_oid(
        &self,
        new_oid: &str,
        ref_name: &str,
        expected: Arc<crate::resolver::SnapshotView>,
    ) -> Result<()> {
        let engine = Arc::clone(&self.output.engine);
        let owner = Arc::clone(&engine);
        let mut output = self.output.clone();
        let mut selection = self.selection.clone();
        let oid = new_oid.to_owned();
        let selected_ref = ref_name.to_owned();
        let overlay = Arc::clone(&self.overlay);
        let mountpoint = self.mountpoint.clone();
        engine
            .run_control(async move {
                let _reset = crate::mount_runtime::begin_mount_update(&owner, &mountpoint).await?;
                let old_view = output.resolver.capture_view();
                if !Arc::ptr_eq(&old_view, &expected) {
                    return Ok(());
                }
                selection.ref_name = old_view.tracked_ref.clone();
                let update = crate::mount_runtime::publish_runtime_snapshot(
                    &mut output,
                    &selection,
                    &oid,
                    &selected_ref,
                )
                .await?;
                let snapshot = Arc::clone(&output.snapshot);
                tokio::task::spawn_blocking(move || {
                    let changed =
                        diff_generations(&snapshot, old_view.generation, update.generation)?;
                    detect_conflicts(&changed, &overlay);
                    Ok::<_, CrabError>(())
                })
                .await
                .map_err(CrabError::ReadTask)??;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[path = "refresh_tests.rs"]
mod tests;
