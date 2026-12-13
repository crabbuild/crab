use std::{
    collections::HashSet,
    time::{Duration, SystemTime},
};

use crab_coordination::{CoordinationError, DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
use crab_metadata::capsule_protocol::{GcFence, RootRecord, RootSnapshot};
use crab_read::capsule_protocol::{CapsuleReadLimits, open_view_from_root_with_control};
use crab_remote::repository_gc::{self, Snapshot};
use crab_storage::StorageError;
use crab_write::capsule_protocol::{begin_gc_observed, end_gc_observed};
use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{cells::repository::git_publication::BillingPosition, integrity::MAX_CONTROL_BYTES};

use super::{
    Billing, Error, Repository, Server, application, observer, root, settings, verify_digest,
    verify_placement,
};
use crate::billing::{
    capacity::{self, Release},
    payloads::check_cancel,
    root_transitions::placement,
};

const GRACE_SECONDS: u64 = 24 * 60 * 60;
const DELETE_CONCURRENCY: usize = 16;

#[derive(Deserialize, Serialize)]
struct Sweep {
    organization: Uuid,
    epoch: u32,
    fence: GcFence,
    before: String,
    entered: String,
    released: String,
}

impl Billing {
    pub(in crate::billing) async fn queue_history_sweep(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<bool, Error> {
        let layout = &repository.layout;
        // Managed origins are workload-owned. Scoped hint pages require a
        // separate global sweep lease and are outside managed reclamation.
        if cancel.is_cancelled() || repository_gc::owns_scoped_hint_pages(layout.store(), layout) {
            return Ok(false);
        }
        let generation = placement(repository)?;
        let candidate: Option<String> = query_scalar(
            "SELECT j.before_digest FROM crab_billing_history_retirements j
             WHERE j.repository=$1 AND j.placement_generation=$2 AND j.reclaimed_at IS NULL
               AND j.reclaim_retry_at <= clock_timestamp()
               AND j.captures_pruned_at <= clock_timestamp() - $3::bigint * interval '1 second'
               AND NOT EXISTS (SELECT 1 FROM crab_billing_history_retirements active
                   WHERE active.repository=$1 AND (active.state='queued' OR active.reclamation IS NOT NULL
                       OR (active.placement_generation=$2 AND active.state='applied'
                           AND (active.captures_pruned_at IS NULL OR
                                active.captures_pruned_at > clock_timestamp() - $3::bigint * interval '1 second'))))
             ORDER BY j.captures_pruned_at,j.before_digest LIMIT 1",
        ).bind(repository.id).bind(generation).bind(GRACE_SECONDS as i64)
            .fetch_optional(&self.pool).await?;
        let Some(job) = candidate else {
            return Ok(false);
        };
        settings::with_ownership_lease(server, repository, |ownership| async move {
            async {
                verify_placement(server, repository).await?;
                let live = root(repository).await?;
                if cancel.is_cancelled() || ownership.is_cancelled() || live.record().root().gc_fence().is_some() {
                    return Ok(false);
                }
                let organization = repository.owning_organization().ok_or(Error::Reconcile)?;
                let fence_id = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
                let expires = u64::try_from(crate::billing::now()).map_err(|_| Error::Reconcile)? + 3600;
                let fence = GcFence::new(fence_id, expires).map_err(Error::PublicationRecord)?;
                let before = live.record().digest();
                let entered = live.record().root().begin_gc(before, fence.clone())
                    .and_then(RootRecord::encode).map_err(Error::PublicationRecord)?;
                let released = entered.root().end_gc(entered.digest(), fence.id())
                    .and_then(RootRecord::encode).map_err(Error::PublicationRecord)?;
                let plan = Sweep {
                    organization, epoch: repository.ownership_epoch, fence, before: before.to_owned(),
                    entered: entered.digest().to_owned(), released: released.digest().to_owned(),
                };
                let encoded = serde_json::to_string(&plan).map_err(Error::HistorySweepPlan)?;
                // Stage the exact native fence before updating the provider
                // root. Recovery can distinguish its fence from another sweep.
                let saved = query(
                    "UPDATE crab_billing_history_retirements SET reclamation=$4::text::jsonb
                     WHERE repository=$1 AND placement_generation=$2 AND before_digest=$3
                       AND reclaimed_at IS NULL AND captures_pruned_at IS NOT NULL
                       AND reclaim_retry_at <= clock_timestamp()
                       AND NOT EXISTS (SELECT 1 FROM crab_billing_history_retirements active
                           WHERE active.repository=$1 AND (active.state='queued' OR active.reclamation IS NOT NULL
                               OR (active.placement_generation=$2 AND active.state='applied'
                                   AND (active.captures_pruned_at IS NULL OR
                                        active.captures_pruned_at > clock_timestamp() - $8::bigint * interval '1 second'))))
                       AND EXISTS (SELECT 1 FROM crab_billing_payload_baselines b
                           WHERE b.repository=$1 AND b.placement_generation=$2 AND b.organization=$5
                             AND b.ownership_epoch=$6 AND b.retirement_event IS NULL
                             AND b.completed_at IS NOT NULL AND b.projected_root_digest=$7)",
                ).bind(repository.id).bind(generation).bind(&job).bind(encoded).bind(organization)
                    .bind(i64::from(plan.epoch)).bind(before).bind(GRACE_SECONDS as i64)
                    .execute(&self.pool).await?;
                Ok(saved.rows_affected() == 1)
            }.await.map_err(application)
        }).await.map_err(|error| Error::RootMutation(Box::new(error)))
    }

    pub(in crate::billing) async fn resume_history_sweep(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        self.resume_history_sweep_with_age(server, repository, cancel, Duration::ZERO)
            .await
    }

    #[cfg(test)]
    pub(in crate::billing) async fn resume_aged_history_sweep_fixture(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        self.resume_history_sweep_with_age(
            server,
            repository,
            cancel,
            Duration::from_secs(2 * GRACE_SECONDS),
        )
        .await
    }

    async fn resume_history_sweep_with_age(
        &self,
        server: &Server,
        repository: &Repository,
        cancel: &CancellationToken,
        age_advance: Duration,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let Some((job, encoded, done)) = self.pending_sweep(repository).await? else {
            return Ok(());
        };
        let sweep: Sweep = serde_json::from_str(&encoded).map_err(Error::HistorySweepPlan)?;
        let layout = &repository.layout;
        if repository_gc::owns_scoped_hint_pages(layout.store(), layout) {
            return Err(Error::Reconcile);
        }
        // Reacquire normal exclusive admission. A replacement must respect
        // the provider lease's quarantine for deletes dispatched before a crash.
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
        let operation = cancel.child_token();
        let heartbeat =
            GcFenceHeartbeat::spawn(&lease, operation.clone(), DEFAULT_GC_FENCE_TTL / 3);
        let admission = &lease;
        let result = settings::with_ownership_lease(server, repository, |ownership| async move {
            let work = async {
                verify_placement(server, repository).await?;
                if !self
                    .pending_sweep(repository)
                    .await?
                    .is_some_and(|pending| {
                        pending.0 == job && pending.1 == encoded && pending.2 == done
                    })
                {
                    return Ok(());
                }
                if repository.owning_organization() != Some(sweep.organization)
                    || repository.ownership_epoch != sweep.epoch
                {
                    return Err(Error::Reconcile);
                }
                self.recover_root_transition(server, repository).await?;
                self.run_history_sweep(
                    server,
                    repository,
                    &job,
                    &sweep,
                    done,
                    admission,
                    &operation,
                    &ownership,
                    age_advance,
                )
                .await
            };
            tokio::pin!(work);
            tokio::select! {
                result = &mut work => result,
                () = ownership.cancelled() => {
                    operation.cancel();
                    work.await
                }
            }
            .map_err(application)
        })
        .await;
        heartbeat.stop().await;
        let released = lease.release().await;
        result.map_err(|error| Error::RootMutation(Box::new(error)))?;
        released.map_err(Error::HistoryCleanupLease)
    }

    async fn pending_sweep(
        &self,
        repository: &Repository,
    ) -> Result<Option<(String, String, bool)>, Error> {
        Ok(query_as(
            "SELECT before_digest,reclamation::text,sweep_finished_at IS NOT NULL
            FROM crab_billing_history_retirements WHERE repository=$1 AND placement_generation=$2
              AND reclamation IS NOT NULL",
        )
        .bind(repository.id)
        .bind(placement(repository)?)
        .fetch_optional(&self.pool)
        .await?)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Sweep recovery checks both renewable admission boundaries"
    )]
    async fn run_history_sweep(
        &self,
        server: &Server,
        repository: &Repository,
        job: &str,
        sweep: &Sweep,
        done: bool,
        lease: &GcFenceLease,
        cancel: &CancellationToken,
        ownership: &CancellationToken,
        age_advance: Duration,
    ) -> Result<(), Error> {
        // A failed release may outlive the native fence. Resolve the previous
        // dispatch before accepting a release receipt or enumerating a new plan.
        self.recover_sweep_claims(repository, &sweep.entered, lease, cancel)
            .await?;
        let mut live = root(repository).await?;
        if self
            .sweep_root_confirmed(repository, sweep, &sweep.released)
            .await?
        {
            return self.finish_history_sweep(repository, job).await;
        }
        if done && live.record().digest() != sweep.entered {
            return Err(Error::Reconcile);
        }
        let layout = &repository.layout;
        let observer = observer(server, repository)
            .map_err(|error| Error::HistoryConfiguration(Box::new(error)))?
            .ok_or(Error::Reconcile)?;
        let provider_seconds = lease
            .read_retention_time()
            .await
            .map_err(Error::HistoryCleanupLease)?;
        let provider_seconds = u64::try_from(provider_seconds).map_err(|_| Error::Reconcile)?;
        let snapshot_at = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(provider_seconds) + age_advance)
            .ok_or(Error::Reconcile)?;
        if live.record().digest() == sweep.before {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if provider_seconds >= sweep.fence.expires_at_unix()
                || !self.sweep_anchor_current(server, repository, sweep).await?
            {
                return self.finish_history_sweep(repository, job).await;
            }
            verify_digest(
                live.record()
                    .root()
                    .begin_gc(live.record().digest(), sweep.fence.clone()),
                &sweep.entered,
            )?;
            live = begin_gc_observed(layout, live, sweep.fence.clone(), Some(observer.as_ref()))
                .await
                .map_err(Error::HistoryWrite)?;
        }
        if live.record().digest() != sweep.entered {
            if live
                .record()
                .root()
                .gc_fence()
                .is_some_and(|fence| fence.id() == sweep.fence.id())
                || self
                    .sweep_root_confirmed(repository, sweep, &sweep.entered)
                    .await?
            {
                return Err(Error::Reconcile);
            }
            return self.finish_history_sweep(repository, job).await;
        }
        let result = async {
            if !done && !cancel.is_cancelled() && provider_seconds < sweep.fence.expires_at_unix() {
                self.recover_root_transition(server, repository).await?;
                if !self.sweep_anchor_current(server, repository, sweep).await? {
                    return Ok(());
                }
                self.delete_retired_history(
                    repository,
                    job,
                    live.clone(),
                    lease,
                    cancel,
                    snapshot_at,
                )
                .await?;
            }
            Ok::<(), Error>(())
        }
        .await;
        // Drain the collector before releasing the native fence. After losing
        // either lease, a replacement must regain admission before release.
        lease
            .read_retention_time()
            .await
            .map_err(Error::HistoryCleanupLease)?;
        if ownership.is_cancelled() {
            return Err(Error::Conflict);
        }
        verify_digest(
            live.record()
                .root()
                .end_gc(live.record().digest(), sweep.fence.id()),
            &sweep.released,
        )?;
        end_gc_observed(layout, live, sweep.fence.id(), Some(observer.as_ref()))
            .await
            .map_err(Error::HistoryWrite)?;
        self.recover_root_transition(server, repository).await?;
        if !self
            .sweep_root_confirmed(repository, sweep, &sweep.released)
            .await?
        {
            return Err(Error::Reconcile);
        }
        self.finish_history_sweep(repository, job).await?;
        result
    }

    async fn sweep_anchor_current(
        &self,
        server: &Server,
        repository: &Repository,
        sweep: &Sweep,
    ) -> Result<bool, Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let Some(sequence) = cells
            .query::<BillingPosition>(repository.id, None, ())
            .await?
            .output
        else {
            return Ok(false);
        };
        Ok(query_scalar("SELECT EXISTS (SELECT 1 FROM crab_billing_payload_baselines
            WHERE repository=$1 AND organization=$2 AND ownership_epoch=$3 AND placement_generation=$4
              AND completed_at IS NOT NULL AND retirement_event IS NULL
              AND projected_sequence=$5 AND projected_root_digest IN ($6,$7))")
            .bind(repository.id).bind(sweep.organization).bind(i64::from(sweep.epoch)).bind(placement(repository)?)
            .bind(sequence).bind(&sweep.before).bind(&sweep.entered).fetch_one(&self.pool).await?)
    }

    async fn sweep_root_confirmed(
        &self,
        repository: &Repository,
        sweep: &Sweep,
        digest: &str,
    ) -> Result<bool, Error> {
        Ok(query_scalar("SELECT EXISTS (SELECT 1 FROM crab_billing_root_transitions
            WHERE repository=$1 AND organization=$2 AND ownership_epoch=$3 AND placement_generation=$4
              AND after_digest=$5 AND provider_last_modified_ms IS NOT NULL)")
            .bind(repository.id).bind(sweep.organization).bind(i64::from(sweep.epoch)).bind(placement(repository)?)
            .bind(digest).fetch_one(&self.pool).await?)
    }

    async fn delete_retired_history(
        &self,
        repository: &Repository,
        job: &str,
        live: RootSnapshot,
        lease: &GcFenceLease,
        cancel: &CancellationToken,
        snapshot_at: SystemTime,
    ) -> Result<(), Error> {
        let grace = Duration::from_secs(GRACE_SECONDS);
        let cutoff = snapshot_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| Error::Reconcile)?
            .checked_sub(grace)
            .ok_or(Error::Reconcile)?;
        let cutoff_ms = i64::try_from(cutoff.as_millis()).map_err(|_| Error::Reconcile)?;
        let aged: bool = query_scalar("SELECT NOT EXISTS (SELECT 1 FROM crab_billing_history_retirements j
            LEFT JOIN crab_billing_root_transitions r ON (r.repository,r.organization,r.ownership_epoch,r.placement_generation,r.after_digest)
                = (j.repository,j.organization,j.ownership_epoch,j.placement_generation,j.retired_digest)
            WHERE j.repository=$1 AND j.placement_generation=$2 AND j.state='applied'
              AND (r.provider_last_modified_ms IS NULL OR r.provider_last_modified_ms > $3))")
            .bind(repository.id).bind(placement(repository)?).bind(cutoff_ms).fetch_one(&self.pool).await?;
        if !aged {
            return Ok(());
        }
        let digest = live.record().digest().to_owned();
        let layout = &repository.layout;
        let view = open_view_from_root_with_control(
            layout,
            live,
            CapsuleReadLimits {
                max_capsule_bytes: MAX_CONTROL_BYTES,
                max_frontier_bytes: MAX_CONTROL_BYTES,
            },
        )
        .await?;
        let manifest = view.git_snapshot()?.manifest;
        let retired = self
            .retired_candidates(repository, job, cutoff_ms, cancel)
            .await?;
        let plan = repository_gc::plan(
            layout,
            Snapshot {
                root: view.root().root(),
                capsule_runs: view.capsule_run_pointers(),
                manifest: &manifest,
                protected_keys: &HashSet::new(),
                snapshot_at,
                grace_period: grace,
                reader_retirement_time: Some(
                    lease
                        .read_retention_time()
                        .await
                        .map_err(Error::HistoryCleanupLease)?,
                ),
                additional_objects: retired.lfs,
            },
            cancel,
        )
        .await?;
        let live_readers = plan.has_live_readers();
        let expected = plan.preview();
        let keys = plan
            .candidate_paths()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        // Deleted objects disappear from later listings. Persist exactly the
        // matching capacity claims while the native fence still excludes reuse.
        if !keys.is_empty() {
            let active: bool = query_scalar(
                "WITH active AS (
                     SELECT repository FROM crab_billing_history_retirements
                     WHERE repository=$2 AND placement_generation=$3 AND before_digest=$6
                       AND reclamation->>'entered'=$4 FOR UPDATE
                 ), marked AS (
                     UPDATE crab_billing_storage_claims SET sweep_digest=$4
                     WHERE organization=$1 AND repository=$2 AND placement_generation=$3
                       AND object_key=ANY($5) AND EXISTS (SELECT 1 FROM active)
                 ) SELECT EXISTS (SELECT 1 FROM active)",
            )
            .bind(repository.owning_organization().ok_or(Error::Reconcile)?)
            .bind(repository.id)
            .bind(placement(repository)?)
            .bind(&digest)
            .bind(&keys)
            .bind(job)
            .fetch_one(&self.pool)
            .await?;
            if !active {
                return Err(Error::Reconcile);
            }
        }
        if plan
            .reclaim_under(DELETE_CONCURRENCY, cancel, lease)
            .await?
            != expected
        {
            return Err(Error::Reconcile);
        }
        let detach = !live_readers && !retired.xet_claims.is_empty();
        if !keys.is_empty() || detach {
            let mut tx = self.pool.begin().await?;
            if !keys.is_empty() {
                capacity::release(&mut tx, repository, Release::Swept(&keys, &digest)).await?;
            }
            if detach {
                capacity::release(&mut tx, repository, Release::Collected(&retired.xet_claims))
                    .await?;
            }
            // Recheck after taking the payer lock. Losing exclusive admission
            // while queued must roll back removal of potentially reused claims.
            check_cancel(cancel)?;
            lease
                .read_retention_time()
                .await
                .map_err(Error::HistoryCleanupLease)?;
            tx.commit().await?;
        }
        if live_readers || retired.deferred {
            return Ok(());
        }
        query(
            "UPDATE crab_billing_history_retirements SET sweep_finished_at=clock_timestamp()
               WHERE repository=$1 AND before_digest=$2 AND reclamation IS NOT NULL",
        )
        .bind(repository.id)
        .bind(job)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn recover_sweep_claims(
        &self,
        repository: &Repository,
        digest: &str,
        lease: &GcFenceLease,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let payer = repository.owning_organization().ok_or(Error::Reconcile)?;
        let generation = placement(repository)?;
        loop {
            check_cancel(cancel)?;
            let keys: Vec<String> = query_scalar(
                "SELECT object_key FROM crab_billing_storage_claims
                 WHERE repository=$1 AND placement_generation=$2 AND organization=$3 AND sweep_digest=$4
                 ORDER BY object_key LIMIT 64",
            ).bind(repository.id).bind(generation).bind(payer).bind(digest)
             .fetch_all(&self.pool).await?;
            if keys.is_empty() {
                return Ok(());
            }

            // An interrupted batch can include untouched or replaced objects.
            // Keep those reservations and let a new GC plan prove eligibility.
            let missing = stream::iter(keys.clone())
                .map(|key| async move {
                    check_cancel(cancel)?;
                    let path = Path::parse(&key).map_err(|_| Error::Reconcile)?;
                    match repository.layout.store().head(&path).await {
                        Ok(_) => Ok(None),
                        Err(StorageError::NotFound { .. }) => Ok(Some(key)),
                        Err(error) => Err(Error::AssetStorage(error)),
                    }
                })
                .buffer_unordered(DELETE_CONCURRENCY)
                .try_filter_map(|key| async { Ok(key) })
                .try_collect::<Vec<_>>()
                .await?;
            check_cancel(cancel)?;
            lease
                .read_retention_time()
                .await
                .map_err(Error::HistoryCleanupLease)?;
            let mut tx = self.pool.begin().await?;
            if !missing.is_empty() {
                capacity::release(&mut tx, repository, Release::Swept(&missing, digest)).await?;
            }
            query(
                "UPDATE crab_billing_storage_claims SET sweep_digest=NULL
                   WHERE repository=$1 AND placement_generation=$2 AND organization=$3
                     AND sweep_digest=$4 AND object_key=ANY($5)",
            )
            .bind(repository.id)
            .bind(generation)
            .bind(payer)
            .bind(digest)
            .bind(&keys)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
    }

    async fn finish_history_sweep(&self, repository: &Repository, job: &str) -> Result<(), Error> {
        query(
            "UPDATE crab_billing_history_retirements AS job SET reclaimed_at=sweep_finished_at,
                   reclaim_retry_at=clock_timestamp()+interval '10 minutes',
                   sweep_finished_at=NULL,reclamation=NULL WHERE repository=$1 AND before_digest=$2
                   AND reclamation IS NOT NULL AND NOT EXISTS (
                       SELECT 1 FROM crab_billing_storage_claims c
                       WHERE c.repository=job.repository AND c.placement_generation=job.placement_generation
                         AND c.sweep_digest=job.reclamation->>'entered')",
        )
        .bind(repository.id)
        .bind(job)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
