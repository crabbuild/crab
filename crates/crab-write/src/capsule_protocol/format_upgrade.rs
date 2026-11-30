//! Explicit epoch-fenced upgrades through the canonical root publisher.

use super::*;

/// Upgrade a drained v1 repository through the ordinary captured checkpoint CAS.
///
/// The caller holds exclusive repository writer admission through completion.
/// The new epoch fences late v1 ref-head writes; old immutable data and history
/// remain readable by this writer and are not rewritten in place.
#[expect(
    clippy::too_many_arguments,
    reason = "upgrade binds the captured checkpoint and exact ref frontier"
)]
pub async fn publish_format_upgrade_checkpoint(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    checkpoint: &LayeredCheckpoint,
    refs: std::collections::BTreeMap<String, String>,
    peeled_refs: std::collections::BTreeMap<String, String>,
    compacted_ref_transactions: std::collections::BTreeMap<String, String>,
    capsule_runs: Vec<CapsulePointer>,
    ref_epoch: String,
) -> Result<RootSnapshot> {
    publish_checkpoint_inner(
        router,
        base,
        checkpoint,
        Some(CheckpointRefState {
            refs,
            peeled_refs,
            compacted_ref_transactions,
            capsule_runs,
            upgrade_epoch: Some(ref_epoch),
        }),
    )
    .await
}

/// Upgrade an unborn v1 repository under exclusive repository writer admission.
pub async fn upgrade_unborn(
    router: &StoreLayout<Store>,
    base: RootSnapshot,
    ref_epoch: String,
) -> Result<RootSnapshot> {
    let next = base
        .record()
        .root()
        .upgrade_unborn(base.record().digest(), ref_epoch.clone())?;
    let candidate = RootRecord::encode(next)?;
    match router
        .store()
        .update(
            &router.capsule_root_path(),
            candidate.bytes().clone(),
            base.etag().clone(),
        )
        .await
    {
        Ok(etag) => Ok(base.committed_format_upgrade(candidate, etag)?),
        Err(StorageError::StateConflict { .. }) => Err(WriteError::CapsuleRootChanged {
            path: router.capsule_root_path().to_string(),
        }),
        Err(source) => match open_root(router).await {
            Ok(snapshot) if snapshot.record().digest() == candidate.digest() => Ok(snapshot),
            Ok(snapshot) if snapshot.record().digest() == base.record().digest() => {
                Err(source.into())
            }
            Ok(_) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                fence_id: ref_epoch,
                source: Box::new(source),
                verification: None,
            }),
            Err(verification) => Err(WriteError::CapsuleMaintenanceCommitUncertain {
                fence_id: ref_epoch,
                source: Box::new(source),
                verification: Some(Box::new(verification)),
            }),
        },
    }
}
