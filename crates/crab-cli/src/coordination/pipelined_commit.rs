//! Pipelined CAS commit for the push pipeline's final phase.
//!
//! For single-ref pushes, the shard-list CAS, pack-list CAS, and ref CAS
//! are issued concurrently via `tokio::join!`. For multi-ref pushes, the
//! v1 serial ordering is preserved: manifests first, then refs one by one.
//!
//! The data→manifest ordering invariant is upheld by the caller: all
//! immutable data (xorbs, shards, packs) must be durable before
//! `commit_push` is called. This module only parallelizes the
//! manifest→ref handoff.
//!
//! # Status: unintegrated
//!
//! This module is **not currently called** from the production push
//! pipeline — `git::push::execute_inner` uses
//! [`crate::coordination::cas::cas_update`] directly for manifests and
//! a separate ref CAS. Before integrating this module, three known bugs
//! must be fixed:
//!
//! - **S1-P1-9** — [`cas_manifest_with_retry`] retries conflicts with
//!   the same stale ETag. Must be redesigned to take a mutation closure
//!   and re-read state on each attempt (see `cas::cas_update` for the
//!   correct pattern). Currently this module's retry returns `Ok(false)`
//!   after the first conflict so callers are not silently retried into
//!   a guaranteed failure.
//! - **S2-11** — the parallel path issues manifest and ref CASes
//!   concurrently. If the ref CAS succeeds but a manifest CAS fails,
//!   the ref points to unreachable data. A two-phase parallel design
//!   (manifests first, ref only on success) is required.
//! - **CR1-F18** — manifest mutations must bump the `generation`
//!   counter for readers using it to detect stale cached copies.

use std::future::Future;

use tracing::debug;

use crate::core::error::Result;
use crate::core::metrics::Metrics;

/// Abstraction over compare-and-swap writes for manifests and refs.
///
/// Implementations wrap the real [`crate::storage::Store`] or provide
/// test doubles. Each method performs a single conditional write and
/// returns `Ok(true)` on success, `Ok(false)` on CAS conflict, or
/// `Err` on non-conflict failures.
pub trait CasStore: Send + Sync {
    /// Conditional write for a manifest (shard-list or pack-list).
    ///
    /// On `CasConflict`, returns `Ok(false)` so the caller can retry.
    fn cas_manifest(
        &self,
        path: &str,
        expected_etag: Option<&str>,
        new_value: &[u8],
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Conditional write for a ref.
    ///
    /// On `CasConflict`, returns `Ok(false)`. Other errors propagate.
    fn cas_ref(
        &self,
        ref_name: &str,
        expected_etag: Option<&str>,
        new_sha: &str,
    ) -> impl Future<Output = Result<bool>> + Send;
}

/// A single manifest CAS operation (shard-list or pack-list).
#[derive(Debug, Clone)]
pub struct CasOp {
    /// Object store path for the manifest.
    pub path: String,
    /// ETag for conditional write; `None` for first creation.
    pub expected_etag: Option<String>,
    /// New manifest content.
    pub new_value: Vec<u8>,
}

pub use crab_workflow::RefCasOp;

/// The full commit plan for a push: two manifest CASes plus per-ref CASes.
#[derive(Debug, Clone)]
pub struct CommitPlan {
    /// Shard-list manifest CAS operation.
    pub shard_list_cas: CasOp,
    /// Pack-list manifest CAS operation.
    pub pack_list_cas: CasOp,
    /// Per-ref CAS operations.
    pub ref_cas: Vec<RefCasOp>,
}

/// Outcome of the pipelined commit.
#[derive(Debug, Clone)]
pub struct CommitResult {
    /// Whether the shard-list CAS succeeded.
    pub shard_list_ok: bool,
    /// Whether the pack-list CAS succeeded.
    pub pack_list_ok: bool,
    /// Per-ref success/failure: `(ref_name, succeeded)`.
    pub ref_results: Vec<(String, bool)>,
}

/// Maximum retries for a manifest CAS conflict before giving up.
///
/// Currently `1` — without a mutation closure, retrying with the same
/// stale ETag is guaranteed to fail. The caller must re-read state and
/// rebuild the `CasOp` on conflict. See the module-level "Status:
/// unintegrated" note.
#[cfg(test)]
const MANIFEST_CAS_MAX_RETRIES: u32 = 1;

/// Execute a single manifest CAS.
///
/// Returns `Ok(true)` on success, `Ok(false)` on CAS conflict (caller
/// must re-read and retry), or `Err` on non-conflict failures.
///
/// **Note:** this function does NOT retry on conflict. The previous
/// implementation retried up to 5 times with the same stale ETag, which
/// always failed — burning the retry budget without a chance of
/// success. See finding S1-P1-9.
async fn cas_manifest_with_retry(store: &(impl CasStore + ?Sized), op: &CasOp) -> Result<bool> {
    let attempt = 0;
    match store
        .cas_manifest(&op.path, op.expected_etag.as_deref(), &op.new_value)
        .await
    {
        Ok(true) => {
            debug!(path = %op.path, attempt, "manifest CAS succeeded");
            Ok(true)
        }
        Ok(false) => {
            debug!(
                path = %op.path,
                attempt,
                "manifest CAS conflict — caller must re-read and retry with fresh etag"
            );
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Execute a single ref CAS. Ref failures are propagated as errors.
async fn cas_ref_once(store: &(impl CasStore + ?Sized), op: &RefCasOp) -> Result<bool> {
    store
        .cas_ref(&op.ref_name, op.expected_etag.as_deref(), &op.new_sha)
        .await
}

/// Commit a push plan by issuing manifest and ref CAS operations.
///
/// For single-ref pushes, all three CAS operations (shard-list, pack-list,
/// ref) run concurrently via `tokio::join!`. For multi-ref pushes, the v1
/// serial ordering is preserved: manifests first, then refs one by one.
///
/// # Precondition
///
/// All immutable data (xorbs, shards, file-index, packs) must be durable
/// on the object store before calling this function. This module only
/// parallelizes the manifest→ref handoff.
///
/// # Error handling
///
/// - Manifest CAS conflict: returned to the caller for fresh-state retry.
/// - Ref CAS failure: propagated as an error in the result.
/// - Non-conflict storage errors: propagated immediately.
pub async fn commit_push(
    plan: &CommitPlan,
    store: &(impl CasStore + ?Sized),
    metrics: Option<&Metrics>,
) -> Result<CommitResult> {
    if plan.ref_cas.len() == 1 {
        commit_push_parallel(plan, store, metrics).await
    } else {
        commit_push_serial(plan, store).await
    }
}

/// Single-ref path: parallel manifests, then ref CAS only if both succeed.
///
/// The prior implementation used `tokio::join!` on all three CAS ops,
/// which could leave the ref updated while a manifest CAS failed —
/// pointing a ref at a commit whose shard/pack is not in the manifest.
/// The two-phase pattern preserves the data→manifest→ref invariant
/// while retaining the parallelism benefit for the two manifest CASes.
/// See finding CR1-F19.
async fn commit_push_parallel(
    plan: &CommitPlan,
    store: &(impl CasStore + ?Sized),
    metrics: Option<&Metrics>,
) -> Result<CommitResult> {
    debug!("pipelined commit: single-ref parallel path");

    if let Some(m) = metrics {
        m.inc_cas_pipelined_commits();
    }

    let ref_op = &plan.ref_cas[0];

    // Phase 1: issue both manifest CASes in parallel.
    let (shard_result, pack_result) = tokio::join!(
        cas_manifest_with_retry(store, &plan.shard_list_cas),
        cas_manifest_with_retry(store, &plan.pack_list_cas),
    );
    let shard_list_ok = shard_result?;
    let pack_list_ok = pack_result?;

    // Phase 2: only update the ref if both manifests succeeded. If
    // either manifest conflicts or errors, we skip the ref update so
    // the ref never points to a commit the manifests don't describe.
    let ref_ok = if shard_list_ok && pack_list_ok {
        cas_ref_once(store, ref_op).await?
    } else {
        debug!(
            shard_list_ok,
            pack_list_ok, "skipping ref CAS — manifest CAS did not succeed"
        );
        false
    };

    Ok(CommitResult {
        shard_list_ok,
        pack_list_ok,
        ref_results: vec![(ref_op.ref_name.clone(), ref_ok)],
    })
}

/// Multi-ref path: serial execution matching v1 behavior.
///
/// Manifests are committed first (shard-list, then pack-list), then
/// refs are committed one by one. This preserves the ordering invariant
/// required for multi-ref atomicity.
async fn commit_push_serial(
    plan: &CommitPlan,
    store: &(impl CasStore + ?Sized),
) -> Result<CommitResult> {
    debug!(
        ref_count = plan.ref_cas.len(),
        "pipelined commit: multi-ref serial path"
    );

    let shard_list_ok = cas_manifest_with_retry(store, &plan.shard_list_cas).await?;
    let pack_list_ok = cas_manifest_with_retry(store, &plan.pack_list_cas).await?;

    let mut ref_results = Vec::with_capacity(plan.ref_cas.len());
    for ref_op in &plan.ref_cas {
        let ok = cas_ref_once(store, ref_op).await?;
        ref_results.push((ref_op.ref_name.clone(), ok));
    }

    Ok(CommitResult {
        shard_list_ok,
        pack_list_ok,
        ref_results,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "pipelined_commit_tests.rs"]
mod tests;
