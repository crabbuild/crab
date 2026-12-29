//! Optional physical maintenance must fit without borrowing foreground scratch.
use super::*;
use merge_plan::{COMPRESSED_COPIES, FIXED_SCRATCH_BYTES};

/// Whether bounded physical maintenance would merge packs of this checkpoint.
///
/// Callers use this to skip GC admission and metadata reads when nothing is due.
pub fn maintenance_is_due(
    checkpoint: &LayeredCheckpoint,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
) -> Result<bool, CheckpointError> {
    let limit = merge_limit(maximum_bytes, maximum_scratch_bytes, COMPRESSED_COPIES);
    Ok(maintenance_merge(checkpoint.sources(), limit)?.is_some())
}

/// Repack a captured checkpoint using a conservative compressed-copy budget.
///
/// The budget covers source fetch/install, replacement body/sidecars and fixed
/// workspace overhead. It bounds which packs the pass may select. Native
/// rewrites and footer fallback are left to foreground admission, which has its
/// own budget.
pub async fn repack_capsule_checkpoint_from_root_with_scratch_limit(
    layout: &StoreLayout<Store>,
    root: crab_metadata::capsule_protocol::RootSnapshot,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    if root.record().root().checkpoint().is_none() || maximum_scratch_bytes <= FIXED_SCRATCH_BYTES {
        return Ok(CheckpointOutcome::default());
    }
    let view = crab_read::capsule_protocol::open_compacted_view_from_root(
        layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: maximum_bytes,
            max_frontier_bytes: maximum_bytes,
        },
    )
    .await?;
    repack_compacted_view_with_scratch_limit(
        layout,
        &view,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
    )
    .await
}

/// Reuse a committed complete checkpoint without fetching or decoding it again.
///
/// Metadata is authenticated against every field of the root pointer. Newer ref
/// heads remain excluded and publication still uses that exact root CAS.
pub async fn repack_capsule_checkpoint_from_receipt_with_scratch_limit(
    layout: &StoreLayout<Store>,
    root: crab_metadata::capsule_protocol::RootSnapshot,
    checkpoint: LayeredCheckpoint,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    check_cancelled(cancel)?;
    let view = crab_read::capsule_protocol::compacted_view_from_checkpoint(
        layout,
        root,
        checkpoint,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: maximum_bytes,
            max_frontier_bytes: maximum_bytes,
        },
    )?;
    repack_compacted_view_with_scratch_limit(
        layout,
        &view,
        maximum_bytes,
        maximum_scratch_bytes,
        cancel,
    )
    .await
}

async fn repack_compacted_view_with_scratch_limit(
    layout: &StoreLayout<Store>,
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    maximum_bytes: u64,
    maximum_scratch_bytes: u64,
    cancel: &CancellationToken,
) -> Result<CheckpointOutcome, CheckpointError> {
    let checkpoint = view.layered_checkpoint().ok_or_else(|| {
        layered_admission_error("bounded physical maintenance requires a checkpoint")
    })?;
    let limit = merge_limit(maximum_bytes, maximum_scratch_bytes, COMPRESSED_COPIES);
    let Some(merge) = maintenance_merge(checkpoint.sources(), limit)? else {
        return Ok(CheckpointOutcome::default());
    };
    let merged = match merge_sources(
        layout,
        view,
        checkpoint.sources().to_vec(),
        vec![merge],
        MergePolicy {
            maximum_bytes,
            cancel,
            compressed_only: true,
        },
    )
    .await
    {
        Ok(merged) => merged,
        Err(CheckpointError::MaintenanceRequiresRewrite) => return Ok(CheckpointOutcome::default()),
        Err(error) => return Err(error),
    };
    let publication = publish_layered_sources(
        layout,
        view,
        merged.sources,
        merged.member_oids,
        CatalogInput::Durable(checkpoint.catalog().cloned().map(Box::new)),
        PublicationPolicy {
            maximum_bytes,
            cancel,
            allow_footer_consolidation: false,
            upgrade_epoch: None,
            publisher: Publisher::default(),
        },
    )
    .await?;
    merged.work.combine(publication.work)
}
