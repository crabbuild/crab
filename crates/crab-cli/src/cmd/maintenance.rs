//! One-shot, reader-aware maintenance for standalone linked repositories.

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use crab_metadata::capsule_protocol::{CheckpointPointer, RootSnapshot};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::gc::{GcArgs, run_repo_remote_gc};
use crate::core::config::Config;
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::emit_json;
use crate::storage::StoreLayout;

#[derive(Debug, Clone, Copy, clap::ValueEnum, PartialEq, Eq)]
enum Action {
    Plan,
    Run,
}

/// One explicitly scheduled pass. GC and repack never trigger one another.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Preview without writes, or apply one eligible operation.
    #[arg(value_enum)]
    action: Action,
    /// Expected independent readers of the pending updates before the next pass.
    #[arg(long, default_value = "1")]
    expected_readers: NonZeroU32,
    /// Limit compressed Git member bytes selected for consolidation.
    #[arg(long, default_value = "536870912")]
    max_repack_bytes: NonZeroU64,
    /// Instead consider repo GC only when a fresh preview finds this many eligible bytes.
    #[arg(long, conflicts_with_all = ["expected_readers", "max_repack_bytes"])]
    gc_min_bytes: Option<NonZeroU64>,
    #[arg(long, hide = true, conflicts_with = "gc_min_bytes")]
    after_push: Option<blake3::Hash>,
    /// Emit a structured decision and actual publication result.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct Decision {
    dry_run: bool,
    reason: &'static str,
    pending_upper_bound: u64,
    pending: Option<u64>,
    selected_pack_bytes: u64,
    published: bool,
    eligible_bytes: Option<u64>,
    reclaimed_bytes: u64,
}

// Conservative estimates from the direct CLI replay: allow for root and
// checkpoint work, plus several ranges for each surviving pack. A single
// reader seldom pays for a rewrite, but keep headroom below the leaf limit.
fn due(leaves: u64, packs: u32, readers: u32) -> bool {
    const MAX_BACKLOG: u64 = 1024;
    const FIXED_COST: u64 = 32;
    let after = 16 + 8 * u64::from(packs);
    let saved = leaves
        .saturating_sub(after)
        .saturating_mul(u64::from(readers));
    leaves >= MAX_BACKLOG || saved > leaves.saturating_add(FIXED_COST)
}

/// Execute one explicit maintenance decision against the authenticated primary.
pub async fn run(args: &Args, cancel: &CancellationToken) -> Result<()> {
    let _worker = if args.after_push.is_some() {
        let Some(guard) = super::post_push::quiet_checkout(cancel).await? else {
            return Ok(());
        };
        Some(guard)
    } else {
        None
    };
    let config = Config::resolve_local()?;
    if args.after_push.is_some()
        && config.auth.provider == crate::core::config::AuthProvider::CrabAuth
    {
        return Ok(());
    }
    if config.replication.is_some() {
        return Err(CrabError::Protocol(
            "adaptive maintenance requires a standalone repository".into(),
        ));
    }
    let url = config
        .remote_url
        .as_deref()
        .ok_or_else(|| CrabError::Configuration {
            key: "remote.url".into(),
            origin: "crab.toml is missing [remote].url".into(),
        })?;
    let parsed = crate::git::url::CrabUrl::parse(url)?;
    let prefix = parsed.repo_path.clone();
    let operation = if args.gc_min_bytes.is_some() {
        "gc"
    } else {
        "repack"
    };
    let (store, root) =
        crate::auth::build_repository_url_store_with_root(&config, parsed, operation, cancel)
            .await?;
    let router = StoreLayout::new(store, prefix);
    if let Some(expected) = args.after_push
        && super::post_push::binding(
            router.store().as_storage(),
            router.repo_prefix(),
            root.record().digest(),
        ) != Some(expected)
    {
        return Ok(());
    }
    let decision = Box::pin(decide(args, &config, &router, root, cancel)).await?;
    if args.json {
        emit_json("maintenance", "1.0", &decision)?;
    } else {
        println!(
            "{} (up to {} pending leaves, {} selected pack bytes, {} bytes reclaimed)",
            decision.reason,
            decision.pending_upper_bound,
            decision.selected_pack_bytes,
            decision.reclaimed_bytes
        );
    }
    Ok(())
}

async fn decide(
    args: &Args,
    config: &Config,
    router: &StoreLayout,
    root: RootSnapshot,
    cancel: &CancellationToken,
) -> Result<Decision> {
    check_cancelled(cancel)?;
    let base = root.record().root();
    if !base.linked_refs() {
        return Err(CrabError::Protocol(
            "adaptive maintenance requires Format 3".into(),
        ));
    }
    let packs = base.checkpoint().map_or(0, CheckpointPointer::pack_count);
    let dry_run = args.action == Action::Plan;
    let mut origin = router.store().as_storage().clone();
    if !dry_run && args.gc_min_bytes.is_none() {
        origin = origin.with_capsule_read_ahead();
    }
    // Rechecking activity can reuse immutable reads and listed bodies only
    // after fresh identity checks. Keep this cache private to the pass.
    let layout = crab_storage::StoreLayout::with_global_prefix(
        origin.with_verified_read_cache(crab_storage::VerifiedReadCache::new(8 * 1024 * 1024)),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let limits = CapsuleReadLimits {
        max_capsule_bytes: super::repack::MAX_CHECKPOINT_BYTES,
        max_frontier_bytes: super::repack::MAX_CHECKPOINT_BYTES,
    };
    let (hint, transactions, capture) =
        CapsuleRepositoryCapture::inspect_repack(layout.clone(), root.clone(), limits).await?;
    let mut decision = Decision {
        dry_run,
        reason: if hint == 0 { "current" } else { "defer" },
        pending_upper_bound: hint,
        pending: None,
        selected_pack_bytes: 0,
        published: false,
        eligible_bytes: None,
        reclaimed_bytes: 0,
    };
    if let Some(minimum) = args.gc_min_bytes {
        return consider_gc(
            decision,
            minimum.get(),
            config,
            router,
            &layout,
            (&root, &transactions),
            cancel,
        )
        .await;
    }
    let readers = args.expected_readers.get();
    if !due(hint, packs, readers) {
        return Ok(decision);
    }
    // Do not hold maintenance ownership while a slow reader drains. At most
    // two bounded scans per eligible worker, with no extra work for readers.
    if args.after_push.is_some() {
        let busy = || {
            crab_coordination::ReadAdmissionTicket::readers_active(
                router.store().as_storage().inner(),
                router.repo_prefix(),
            )
        };
        if busy().await? {
            tokio::select! {
                () = cancel.cancelled() => return Err(CrabError::Cancelled),
                () = tokio::time::sleep(Duration::from_secs(8)) => {}
            }
            if busy().await? {
                decision.reason = "readers_busy";
                return Ok(decision);
            }
        }
    }
    decision.reason = "owner_busy";
    let operation = Box::pin(async {
        check_cancelled(cancel)?;
        let view = Box::pin(capture).await?;
        let pending = view.capsule_count()?;
        decision.pending = Some(pending);
        if !due(pending, packs, readers) || view.refs().is_empty() {
            decision.reason = "defer";
            return Ok::<_, CrabError>(());
        }
        decision.selected_pack_bytes = crab_remote::checkpoint::repack_input_bytes(&view)?;
        if decision.selected_pack_bytes > args.max_repack_bytes.get() {
            decision.reason = "over_budget";
        } else if dry_run {
            decision.reason = "would_repack";
        } else {
            // A busy writer can make the captured checkpoint obsolete while we
            // inspect packs. Yield before rewriting. The root CAS remains mandatory.
            if !unchanged(&layout, &root, &transactions).await? {
                decision.reason = "changed";
                return Ok(());
            }
            let result = Box::pin(
                crab_remote::checkpoint::repack_capsule_repository_from_view(
                    &layout,
                    &view,
                    super::repack::MAX_CHECKPOINT_BYTES,
                    cancel,
                ),
            )
            .await?;
            decision.published = result.work.published;
            decision.reason = if decision.published {
                "published"
            } else {
                "superseded"
            };
        }
        Ok(())
    });
    if dry_run {
        operation.await?;
    } else {
        crab_write::generation::with_generation_owner::<_, CrabError>(
            layout.store(),
            &layout,
            Duration::from_secs(config.push_lock_ttl_secs),
            cancel,
            operation,
        )
        .await?;
    }
    Ok(decision)
}

async fn unchanged(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    root: &RootSnapshot,
    transactions: &BTreeMap<String, String>,
) -> Result<bool> {
    let fresh = crab_write::capsule_protocol::open_root(layout).await?;
    if fresh.etag() != root.etag() || fresh.record().digest() != root.record().digest() {
        return Ok(false);
    }
    let tips =
        crab_metadata::capsule_protocol::capture_ref_tips(layout, root.record().root()).await?;
    Ok(&tips.transactions == transactions)
}

async fn consider_gc(
    mut decision: Decision,
    minimum: u64,
    config: &Config,
    router: &StoreLayout,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    (root, transactions): (&RootSnapshot, &BTreeMap<String, String>),
    cancel: &CancellationToken,
) -> Result<Decision> {
    // Avoid revoking writer grants on a live frontier or a low-yield sweep.
    // A preview is never deletion authority. GC recaptures under its own fences.
    let base = root.record().root();
    if decision.pending_upper_bound != 0 || base.checkpoint().is_none() {
        decision.reason = "checkpoint_required";
        return Ok(decision);
    }
    let protected =
        crate::replication::active_active_gc_protected_keys(config, router.repo_prefix()).await?;
    let sweep = async |dry_run| {
        let gc = GcArgs {
            dry_run,
            delete_concurrency: config.gc_delete_concurrency,
            list_concurrency: config.gc_list_concurrency,
            ..GcArgs::default()
        };
        Box::pin(run_repo_remote_gc(
            &gc,
            router.store(),
            router,
            &protected,
            cancel,
            config.gc_grace_period,
            None,
        ))
        .await
    };
    // A new epoch can retain compacted transactions without corresponding
    // physical heads. Compare observations of the same visible heads.
    let preview = sweep(true).await?;
    decision.eligible_bytes = Some(preview.bytes_reclaimed);
    if preview.bytes_reclaimed < minimum {
        decision.reason = "below_gc_minimum";
    } else if decision.dry_run {
        decision.reason = "would_sweep";
    } else if !unchanged(layout, root, transactions).await? {
        decision.reason = "changed";
    } else {
        decision.reclaimed_bytes = sweep(false).await?.bytes_reclaimed;
        decision.reason = "swept";
    }
    Ok(decision)
}

#[cfg(test)]
#[path = "maintenance_tests.rs"]
mod tests;
