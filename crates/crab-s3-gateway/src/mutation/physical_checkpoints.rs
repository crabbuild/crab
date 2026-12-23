//! Bounded checkpoint ownership for published checkpoints during sustained writes.
use super::*;

pub(super) struct RetainedPhysicalCheckpoint {
    checkpoint: crab_metadata::capsule_protocol::LayeredCheckpoint,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Scratch that background merges may use while leaving room for writes.
pub(crate) fn background_scratch(
    metrics: &Metrics,
) -> std::result::Result<u64, crate::metrics::ScratchCapacityError> {
    metrics.background_scratch_budget(MAX_WARM_BRANCH_STATE_BYTES as u64)
}

impl CheckpointScheduler {
    /// Whether a job for this checkpoint has packs to merge and room to do it.
    pub(super) fn physical_is_due(
        &self,
        checkpoint: &crab_metadata::capsule_protocol::LayeredCheckpoint,
    ) -> bool {
        let Ok(scratch) = background_scratch(&self.metrics) else {
            return false;
        };
        matches!(
            crab_remote::checkpoint::maintenance_is_due(
                checkpoint,
                MAX_CAPSULE_READ_BYTES,
                scratch
            ),
            Ok(true)
        )
    }

    pub(super) fn retain_checkpoint(
        &self,
        checkpoint: crab_metadata::capsule_protocol::LayeredCheckpoint,
    ) -> Option<RetainedPhysicalCheckpoint> {
        let bytes = u32::try_from(checkpoint.retained_metadata_bytes()?).ok()?;
        let available_bytes = self.manifest_bytes.available_permits();
        let permit = Arc::clone(&self.manifest_bytes)
            .try_acquire_many_owned(bytes)
            .ok();
        tracing::info!(
            phase = "metadata_retention",
            elapsed_ms = 0_u64,
            required_bytes = u64::from(bytes),
            available_bytes,
            retained = u64::from(permit.is_some()),
            "S3 physical checkpoint metadata retention"
        );
        permit.map(|permit| RetainedPhysicalCheckpoint {
            checkpoint,
            _permit: permit,
        })
    }

    pub(super) fn schedule_physical(
        self: &Arc<Self>,
        repository: &Repository,
        retained: Option<RetainedPhysicalCheckpoint>,
    ) {
        let key = repository.config.name.clone();
        {
            let mut running = self
                .physical_repositories
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.cancellation.is_cancelled()
                || running.len() >= MAX_TRACKED_REFS
                || !running.insert(key.clone())
            {
                return;
            }
            self.active.fetch_add(1, Ordering::AcqRel);
        }
        let scheduler = Arc::clone(self);
        let repository = repository.clone();
        tokio::spawn(async move {
            let permit = tokio::select! {
                permit = Arc::clone(&scheduler.physical_permits).acquire_owned() => permit.ok(),
                () = scheduler.cancellation.cancelled() => None,
            };
            if let Some(_permit) = permit {
                let cancellation = scheduler.cancellation.child_token();
                let handle = tokio::runtime::Handle::current();
                // Checkpoint decoding, visibility folding and serialization can
                // take seconds. Keep that CPU work off request runtime workers,
                // and await its owner even when shutdown cancels publication.
                let started = Instant::now();
                let metrics = scheduler.metrics.clone();
                let result = tokio::task::spawn_blocking(move || {
                    handle.block_on(async {
                        let maximum_scratch_bytes = background_scratch(&metrics)?;
                        // Writes may have published newer checkpoints while this job
                        // waited. A merge of the older one could not be published.
                        let root = crab_metadata::capsule_protocol::load_root(&repository.layout).await?;
                        let fences = GcWriterFences::acquire(&repository, &cancellation).await?;
                        let retained = retained.filter(|retained| {
                            root.record().root().checkpoint().is_some_and(|pointer| {
                                retained.checkpoint.matches_pointer(pointer).is_ok_and(|matches| matches)
                            })
                        });
                        let result = if let Some(retained) = retained {
                            let RetainedPhysicalCheckpoint { checkpoint, _permit } = retained;
                            tracing::info!(phase = "metadata_reuse", elapsed_ms = 0_u64, "S3 physical checkpoint reuses committed metadata");
                            crab_remote::checkpoint::repack_capsule_checkpoint_from_receipt_with_scratch_limit(
                                &repository.layout, root, checkpoint, MAX_CAPSULE_READ_BYTES,
                                maximum_scratch_bytes, &cancellation,
                            ).await.map_err(Error::from)
                        } else {
                            crab_remote::checkpoint::repack_capsule_checkpoint_from_root_with_scratch_limit(
                                &repository.layout, root, MAX_CAPSULE_READ_BYTES,
                                maximum_scratch_bytes, &cancellation,
                            ).await.map_err(Error::from)
                        };
                        fences.release().await;
                        if result.as_ref().is_ok_and(|work| work.published) {
                            repository.read_views.invalidate().await;
                        }
                        result
                    })
                })
                .await;
                match result {
                    Ok(Ok(work)) => tracing::info!(
                        published = work.published,
                        pack_bytes_read = work.pack_bytes_read,
                        pack_bytes_written = work.pack_bytes_written,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "S3 physical checkpoint maintenance finished"
                    ),
                    result if scheduler.cancellation.is_cancelled() => drop(result),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "S3 physical checkpoint maintenance failed")
                    }
                    Err(error) => {
                        tracing::warn!(%error, "S3 physical checkpoint maintenance worker failed")
                    }
                }
            } else {
                // Release queued metadata before announcing drained shutdown.
                drop(retained);
            }
            scheduler
                .physical_repositories
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
            scheduler.active.fetch_sub(1, Ordering::AcqRel);
            scheduler.idle.notify_waiters();
        });
    }
}

pub(super) async fn revalidate_cached_branch(
    repository: &Repository,
    branch: &str,
    base: &crab_metadata::capsule_protocol::RootSnapshot,
    cached: Option<CachedBranchState>,
    published_checkpoint: Option<&crab_metadata::capsule_protocol::RootSnapshot>,
) -> Result<Option<CachedBranchState>> {
    let Some(mut cached) = cached else {
        return Ok(None);
    };
    if published_checkpoint
        .is_some_and(|published| published.record().digest() == base.record().digest())
        && base.record().root().refs().get(branch) == cached.tip.map(|tip| tip.to_string()).as_ref()
        && let Some(frontier) = CapsuleFrontier::from_checkpoint(base.record())
    {
        // Our successful logical checkpoint already verified these bytes. A
        // different root or branch tip must use the complete read path below.
        // Later ref-head writes remain subject to the existing parent/transaction
        // validation under the publication lease, including no-op mutations.
        cached.transaction = base
            .record()
            .root()
            .compacted_ref_transactions()
            .get(branch)
            .cloned();
        cached.capsule_frontier = Some(frontier);
        cached.tree.forget_pack_provenance();
        return Ok(Some(cached));
    }
    let view = crab_read::capsule_protocol::open_view_from_root_with_layered_control(
        &repository.layout,
        base.clone(),
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await?;
    if view.refs().get(branch) != cached.tip.map(|tip| tip.to_string()).as_ref() {
        return Ok(None);
    }
    cached.transaction = view.visible_ref_transactions().get(branch).cloned();
    cached.capsule_frontier = Some(CapsuleFrontier::from_view(&view, branch));
    // A physical checkpoint may replace pack sources. Logical tree entries
    // remain valid, but old physical delta anchors need fresh admission.
    cached.tree.forget_pack_provenance();
    Ok(Some(cached))
}

#[cfg(test)]
#[path = "physical_checkpoints_tests.rs"]
mod tests;
