//! Publish stage for `crab import`.
//!
//! Once [`run_assemble`](crate::import::assemble::run_assemble) has landed
//! the commit history locally, publish sends it through the canonical capsule
//! transaction path and translates the per-ref outcomes into [`PublishStats`].
//!
//! # What this stage does
//!
//! 1. Build one [`PushSpec`] targeting `refs/heads/<branch>` at
//!    `head_commit_oid`. The Capsule graph walk picks up all
//!    ancestors automatically, so we never enumerate intermediate
//!    commits.
//! 2. Initialize one unborn protocol-v2 root at the empty target prefix.
//! 3. Drive the canonical capsule publisher so Git packs, xorbs, shards,
//!    recipes, and the destination ref share one visibility boundary.
//! 4. Snapshot [`Metrics`] before and after the push so
//!    [`PublishStats::bytes_uploaded`] reflects bytes produced by
//!    *this* publish, not a lifetime counter.
//! 5. Fold the per-ref outcomes into [`PublishStats`]. Any non-ok
//!    outcome surfaces as a [`CrabError::Internal`] with the
//!    combined error messages so callers can treat publish failure
//!    the same as any other stage failure.
//!
//! # What this stage does *not* do
//!
//! - Resolve credentials or build the target [`Store`]. That belongs
//!   to the import coordinator — publish takes an already-
//!   resolved target.
//! - Re-run the commit walk or enumerate pointers. The current Capsule
//!   publisher discovers the selected Git dependency closure.
//! - Touch the source bucket. Even on same-bucket imports the source
//!   objects sit untouched; the push pipeline only writes xorbs,
//!   shards, and refs to the `StoreLayout`-rooted prefix.
//!
//! `caching_store` and progress rendering are intentionally not wired yet;
//! neither changes the publication or reconstruction contract.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::metrics::Metrics;
use crate::git::push::{PushConfig, RefPushOutcome};
use crate::git::remote_helper::PushSpec;
use crate::import::ingest::ResolvedStore;
use crate::storage::StoreLayout;
use crab_staging::StagingAreaReadOnly;

/// Inputs for [`run_publish`].
///
/// Grouped into a struct both to keep the entry-point signature
/// readable and because later plumbing (structured output, progress)
/// will add fields without rippling through every call site.
pub struct PublishInputs {
    /// Target-side [`ResolvedStore`] — where xorbs, shards, and refs
    /// land. Built by the coordinator from the user's `--to` URL.
    pub target: ResolvedStore,
    /// Per-repo object prefix (e.g. `"repos/v2"`). Passed verbatim to
    /// [`StoreLayout::new`] so refs and capsules route under
    /// `<repo_prefix>/…` while content-addressed objects stay global.
    pub repo_prefix: String,
    /// Open read-only view of the staging area populated by ingest.
    /// The push pipeline reads chunk bytes here; mutating it during
    /// publish is a bug.
    pub staging: Arc<StagingAreaReadOnly>,
    /// Branch name the import is landing on (e.g. `"main"`).
    pub branch: String,
    /// Commit OID of the final commit produced by assemble. The push
    /// pipeline walks from here through all ancestors on its own.
    pub head_commit_oid: String,
    /// Absolute path to the git directory we're publishing (`<into>/.git`).
    /// The push pipeline honors `GIT_DIR`, so the coordinator is
    /// responsible for threading this value through the env before
    /// calling [`run_publish`].
    pub git_dir: PathBuf,
    /// Optional [`Metrics`] handle. When present, publish captures a
    /// before/after snapshot so [`PublishStats::bytes_uploaded`]
    /// reflects this publish only.
    pub metrics: Option<Arc<Metrics>>,
    /// Cancellation token, honored until publication begins; a known commit
    /// remains successful if cancellation arrives during outcome resolution.
    pub cancel: CancellationToken,
}

/// Counters the publish stage folds into the final `ImportSummary`.
///
/// `bytes_uploaded` is sourced from the [`Metrics`] snapshot delta
/// across the push. Xorb and shard counts come from the push pipeline's
/// origin-verified transfer summary and count only newly written payloads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PublishStats {
    /// Count of `ok` ref outcomes returned by the capsule publisher.
    pub refs_pushed: u64,
    /// Count of rejected ref outcomes returned by the capsule publisher.
    /// Always zero on the happy path; non-zero values accompany a
    /// [`CrabError::Internal`] carrying the combined messages.
    pub refs_failed: u64,
    /// Bytes uploaded to the target bucket during this publish,
    /// measured as the delta between a `before` and `after`
    /// [`Metrics::snapshot`]. `0` when no metrics handle is provided.
    pub bytes_uploaded: u64,
    /// Xorbs uploaded this publish, excluding origin-reused payloads.
    pub xorbs_uploaded: u64,
    /// Shards uploaded this publish, excluding origin-reused payloads.
    pub shards_uploaded: u64,
    /// Commit OID of the HEAD this publish pushed; mirrors
    /// [`PublishInputs::head_commit_oid`].
    pub head_commit_oid: String,
    /// Branch the refs were written under.
    pub branch: String,
}

/// Publish the assembled commit history to the target bucket.
///
/// Wraps the capsule publisher with a single [`PushSpec`] for
/// `refs/heads/<branch>` pointing at `head_commit_oid`. The push
/// pipeline handles the commit walk, pointer enumeration, xorb
/// packing, shard CAS, and ref CAS on its own.
///
/// # Errors
///
/// - [`CrabError::Cancelled`] if cancellation stops the push before commitment.
/// - [`CrabError::Internal`] carrying the combined per-ref error
///   messages when any ref outcome is not `Ok`. The stage treats
///   this as a hard failure — the import command should not proceed
///   past publish without every planned ref landing.
pub async fn run_publish(inputs: PublishInputs) -> Result<PublishStats> {
    let PublishInputs {
        target,
        repo_prefix,
        staging,
        branch,
        head_commit_oid,
        git_dir,
        metrics,
        cancel,
    } = inputs;

    check_cancelled(&cancel)?;

    info!(
        branch = %branch,
        head = %head_commit_oid,
        repo_prefix = %repo_prefix,
        git_dir = %git_dir.display(),
        "publish: starting"
    );

    let ref_name = format!("refs/heads/{branch}");
    let spec = PushSpec {
        force: false,
        // The push pipeline uses `src` for local rev resolution, so
        // pointing it at the destination ref matches what the normal
        // `crab push` path does when pushing a branch without an
        // explicit refspec.
        src: ref_name.clone(),
        dst: ref_name.clone(),
    };

    let router = StoreLayout::new(target.store.clone(), repo_prefix.clone());
    let push_config = PushConfig {
        git_dir: Some(git_dir.clone()),
        ..PushConfig::default()
    };
    crate::cmd::init::initialize_remote_repository_store(&target.store, &router, &ref_name).await?;
    let capsule_layout = crab_storage::StoreLayout::with_global_prefix(
        target.store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root = crab_write::capsule_protocol::open_root(&capsule_layout).await?;
    let requested_refs = BTreeSet::from([ref_name.clone()]);
    let view = crab_read::capsule_protocol::open_ref_view_from_root_for_refs(
        &capsule_layout,
        root,
        &requested_refs,
    )
    .await?;

    // Capture a metrics baseline so `bytes_uploaded` reflects this
    // publish, not a lifetime total. Default push config mirrors what
    // `crab push` uses on the non-native fallback path.
    let bytes_before = metrics.as_deref().map(|m| m.snapshot().bytes_uploaded);

    debug!(
        ref_name = %ref_name,
        "publish: invoking capsule publisher"
    );

    let (result, _) = crate::git::capsule_push::run(
        &push_config,
        &[spec],
        &target.store,
        &router,
        Some(view),
        &[],
        Some(&staging),
        None,
        metrics.as_deref(),
        &cancel,
    )
    .await?;

    // The publisher resolved the ref outcome and drained its leases. Preserve
    // that result even if cancellation arrived after visibility.
    let (refs_pushed, refs_failed, failure_messages) = summarize_outcomes(&result);

    // Translate metrics deltas and the push transfer summary into
    // `PublishStats`. The latter is origin-verified and excludes reuse.
    let bytes_uploaded = match (bytes_before, metrics.as_deref()) {
        (Some(before), Some(m)) => m.snapshot().bytes_uploaded.saturating_sub(before),
        _ => 0,
    };
    let transfer_stats = result.transfer_stats.unwrap_or_default();

    let stats = PublishStats {
        refs_pushed,
        refs_failed,
        bytes_uploaded,
        xorbs_uploaded: transfer_stats.xorbs_uploaded,
        shards_uploaded: transfer_stats.shards_uploaded,
        head_commit_oid: head_commit_oid.clone(),
        branch: branch.clone(),
    };

    if refs_failed > 0 {
        return Err(CrabError::Internal(format!(
            "publish: {refs_failed} ref(s) failed to push: {failure_messages}"
        )));
    }

    info!(
        refs_pushed = stats.refs_pushed,
        bytes_uploaded = stats.bytes_uploaded,
        head = %stats.head_commit_oid,
        branch = %stats.branch,
        "publish: complete"
    );

    Ok(stats)
}

/// Fold a [`PushResult`](crate::git::push::PushResult) into
/// `(ok_count, err_count, joined_error_messages)`.
///
/// The joined messages are intentionally separated by `"; "` and
/// prefixed with the ref name so a multi-ref failure stays
/// intelligible in an error log without needing structured output.
fn summarize_outcomes(result: &crate::git::push::PushResult) -> (u64, u64, String) {
    let mut ok: u64 = 0;
    let mut failed: u64 = 0;
    let mut failures: Vec<String> = Vec::new();
    for (ref_name, outcome) in &result.outcomes {
        match outcome {
            RefPushOutcome::Ok => ok += 1,
            RefPushOutcome::Rejected(reason) => {
                failed += 1;
                failures.push(format!("{ref_name}: {reason}"));
            }
        }
    }
    // Sort for determinism — HashMap iteration order is otherwise
    // unstable across runs, which hurts both logs and tests.
    failures.sort();
    (ok, failed, failures.join("; "))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "publish_tests.rs"]
mod tests;
