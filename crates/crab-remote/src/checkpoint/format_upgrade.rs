//! Operator-only format transition under the existing exclusive writer fence.

use super::*;
use crab_coordination::{GcFenceHeartbeat, GcFenceLease, gc_fence::DEFAULT_GC_FENCE_TTL};

/// Upgrade one tagged v1 repository without resetting its Git or content state.
///
/// Operators stop all serving/direct/coordinated writers first. The exclusive
/// GC admission drains compliant writers; the root CAS rotates its ref epoch so
/// a paused older writer cannot later expose an old ref head. Current format is
/// an idempotent no-op. Cancellation before CAS leaves the old authority intact.
pub async fn upgrade_repository_format(
    layout: &StoreLayout<Store>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<crab_metadata::capsule_protocol::RootSnapshot, CheckpointError> {
    upgrade(layout, maximum_bytes, cancel, 2).await
}

/// Enable bounded ref heads on a drained format-2 standalone repository.
/// Requires the same offline writer barrier as the tagged format upgrade.
pub async fn upgrade_linked_refs(
    layout: &StoreLayout<Store>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
) -> Result<crab_metadata::capsule_protocol::RootSnapshot, CheckpointError> {
    upgrade(layout, maximum_bytes, cancel, 3).await
}

async fn upgrade(
    layout: &StoreLayout<Store>,
    maximum_bytes: u64,
    cancel: &CancellationToken,
    target: u32,
) -> Result<crab_metadata::capsule_protocol::RootSnapshot, CheckpointError> {
    check_cancelled(cancel)?;
    let initial = crab_write::capsule_protocol::open_root(layout).await?;
    if initial.record().root().format() >= target {
        return Ok(initial);
    }
    let operation_cancel = cancel.child_token();
    let _cancel_on_drop = operation_cancel.clone().drop_guard();
    let ttl = DEFAULT_GC_FENCE_TTL;
    let fence =
        GcFenceLease::acquire_sweep(layout.store().inner(), layout.repo_prefix(), ttl).await?;
    let heartbeat = GcFenceHeartbeat::spawn(&fence, operation_cancel.clone(), ttl / 3);
    let outcome = async {
        check_cancelled(&operation_cancel)?;
        let base = crab_write::capsule_protocol::open_root(layout).await?;
        if base.record().root().format() >= target {
            return Ok(base);
        }
        if base.record().root().format() + 1 != target {
            base.record().root().require_current_format()?;
        }
        let mut identity =
            blake3::Hasher::new_derive_key("crab repository format upgrade epoch v2");
        identity.update(base.record().digest().as_bytes());
        identity.update(fence.holder().as_bytes());
        let epoch = identity.finalize().to_hex().to_string();
        let view = crab_read::capsule_protocol::open_view_from_root(
            layout,
            base,
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: maximum_bytes,
                max_frontier_bytes: maximum_bytes,
            },
        )
        .await?;
        let sources = checkpoint_sources(&view);
        if sources.is_empty() {
            if !view.refs().is_empty() {
                return Err(CheckpointError::Write(
                    crab_write::WriteError::CorruptObject {
                        path: layout.capsule_root_path().to_string(),
                        reason: "visible refs have no authenticated Git sources".into(),
                    },
                ));
            }
            check_cancelled(&operation_cancel)?;
            return Ok(crab_write::capsule_protocol::upgrade_unborn(
                layout,
                view.root_snapshot().clone(),
                epoch,
            )
            .await?);
        }
        let catalog = prepare_catalog_from_view(layout, &view, maximum_bytes).await?;
        let result = publish_layered_sources_with_policy(
            layout,
            &view,
            sources,
            view.capsule_run_member_oids().clone(),
            CatalogInput::Durable(catalog.map(Box::new)),
            PublicationPolicy {
                maximum_bytes,
                cancel: &operation_cancel,
                allow_footer_consolidation: true,
                upgrade_epoch: Some(&epoch),
                observer: None,
            },
        )
        .await?;
        result.committed.map(|(root, _)| root).ok_or_else(|| {
            CheckpointError::Write(crab_write::WriteError::CapsuleRootChanged {
                path: layout.capsule_root_path().to_string(),
            })
        })
    }
    .await;
    heartbeat.stop().await;
    let released = fence.release().await;
    if let Err(error) = &released {
        tracing::warn!(%error, "repository format upgrade fence cleanup failed");
    }
    // A provider cleanup error cannot turn a proved root CAS into rejection.
    // Failed attempts keep their original source error after cleanup is drained.
    outcome
}
