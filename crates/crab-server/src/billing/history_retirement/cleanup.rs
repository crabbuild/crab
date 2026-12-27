use crate::cells::billing::history;
use crab_coordination::{CoordinationError, DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
use crab_metadata::capsule_protocol::{
    HistorySegmentPointer, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, RootRecord,
    load_history_chain, prune_retained_browse_indexes, prune_retained_capsule_sources,
};
use sqlx_core::query_scalar::query_scalar;
use tokio_util::sync::CancellationToken;

use super::{Billing, Error, Repository, Server, application, root, settings, verify_placement};

impl Billing {
    pub(in crate::billing) async fn prune_applied_history_captures(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let placement = crate::billing::root_transitions::placement(repository)?;
        if self
            .read::<history::Lookup>((repository.id, history::Find::Prune(placement)))
            .await?
            .is_none()
        {
            return Ok(());
        }
        let layout = &repository.layout;
        // Publishers take GC admission before the policy lease. Preserve that
        // order while draining any writers that could publish older captures.
        let lease = match GcFenceLease::acquire_sweep(
            layout.store().inner(),
            layout.repo_prefix(),
            DEFAULT_GC_FENCE_TTL,
        )
        .await
        {
            Ok(lease) => lease,
            Err(CoordinationError::GcFenceHeld { .. }) => return Ok(()),
            Err(error) => return Err(Error::HistoryCleanupLease(error)),
        };
        let cleanup = cancel.child_token();
        let heartbeat = GcFenceHeartbeat::spawn(&lease, cleanup.clone(), DEFAULT_GC_FENCE_TTL / 3);
        let admission = &lease;
        let result = settings::with_ownership_lease(server, repository, |ownership| async move {
            let admitted = || async {
                admission
                    .read_retention_time()
                    .await
                    .map_err(Error::HistoryCleanupLease)?;
                if cleanup.is_cancelled() || ownership.is_cancelled() {
                    return Err(Error::PayloadRead(crab_read::ReadError::Cancelled));
                }
                Ok::<(), Error>(())
            };
            async {
                verify_placement(server, repository).await?;
                let live = root(repository).await?;
                let Some(record) = self
                    .read::<history::Lookup>((repository.id, history::Find::Prune(placement)))
                    .await?
                else {
                    return Ok(());
                };
                let active: bool = query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM crab_billing_payload_baselines b
                           WHERE b.repository=$1 AND b.placement_generation=$2 AND b.organization=$3
                             AND b.ownership_epoch=$4 AND b.retirement_event IS NULL
                             AND b.completed_at IS NOT NULL AND b.projected_root_digest=$5)",
                )
                .bind(repository.id)
                .bind(placement)
                .bind(repository.owning_organization())
                .bind(i64::from(repository.ownership_epoch))
                .bind(live.record().digest())
                .fetch_one(&self.pool)
                .await?;
                if !active {
                    return Ok(());
                }
                let super::Job {
                    before,
                    retired: retired_digest,
                    organization,
                    epoch,
                    ..
                } = record.job;
                let scope = crate::cells::billing::physical::Target {
                    repository: repository.id,
                    organization,
                    epoch,
                    generation: placement,
                };
                use crate::cells::billing::roots::{Find, Lookup};
                let Some(receipt) = self
                    .read::<Lookup>((scope, Find::After(retired_digest.clone())))
                    .await?
                    .filter(|r| r.observation.is_some())
                else {
                    return Ok(());
                };
                let retired_record = self
                    .root_bytes(repository.id, &retired_digest, receipt.proposal.after_size)
                    .await?;
                let retired =
                    RootRecord::decode(retired_record.into()).map_err(Error::PublicationRecord)?;
                if retired.digest() != retired_digest
                    || retired.root().repository_id() != live.record().root().repository_id()
                {
                    return Err(Error::Reconcile);
                }
                let retired = retired.root().history().ok_or(Error::Reconcile)?;
                let current = live.record().root().history().ok_or(Error::Reconcile)?;
                let floor = oldest_generation(repository, retired).await?;
                if current != retired && oldest_generation(repository, current).await? < floor {
                    return Err(Error::Reconcile);
                }
                if root(repository).await?.record().digest() != live.record().digest() {
                    return Ok(());
                }
                admitted().await?;
                prune_retained_browse_indexes(layout, floor)
                    .await
                    .map_err(Error::PublicationRecord)?;
                admitted().await?;
                prune_retained_capsule_sources(layout, floor)
                    .await
                    .map_err(Error::PublicationRecord)?;
                admitted().await?;
                self.change_history(repository.id, history::Change::Prune(before))
                    .await?;
                Ok(())
            }
            .await
            .map_err(application)
        })
        .await;
        heartbeat.stop().await;
        let released = lease.release().await;
        result.map_err(|error| Error::RootMutation(Box::new(error)))?;
        released.map_err(Error::HistoryCleanupLease)
    }
}

async fn oldest_generation(
    repository: &Repository,
    history: &HistorySegmentPointer,
) -> Result<u64, Error> {
    load_history_chain(
        &repository.layout,
        history,
        MAX_HISTORY_CHAIN_SEGMENTS,
        MAX_HISTORY_CHAIN_BYTES,
    )
    .await
    .map_err(Error::PublicationRecord)?
    .last()
    .map(|segment| segment.checkpoint().covered_generation())
    .ok_or(Error::Reconcile)
}
