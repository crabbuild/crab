use crab_metadata::capsule_protocol::{
    GcFence, HistorySegment, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, RootRecord,
    RootSnapshot, load_history_chain, load_root,
};
use crab_write::capsule_protocol::{
    begin_gc_observed, end_gc_observed, rebuild_history_chain, replace_history_observed,
};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx_core::{
    from_row::FromRow, query::query, query_as::query_as, query_scalar::query_scalar, row::Row,
};
use sqlx_postgres::PgRow;
use uuid::Uuid;

use crate::{
    app,
    repository::{Repository, settings},
    server::Server,
};

use super::{Billing, Error, assets::matches_placement, root_transitions::observer};

mod cleanup;
mod retired;
mod sweep;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) expected_root: String,
    pub(crate) keep_last: usize,
}

#[derive(Serialize)]
pub(crate) struct Status {
    root: String,
    fenced: bool,
    latest: Option<JobStatus>,
}

#[derive(Serialize)]
pub(crate) struct JobStatus {
    expected_root: String,
    keep_last: i32,
    state: String,
    captures_pruned: bool,
    reclaimed: bool,
}

struct Job {
    organization: Uuid,
    epoch: i64,
    placement: i64,
    before: String,
    fence: String,
    expires_at: i64,
    keep_last: i32,
    entered: String,
    retired: String,
    released: String,
}

impl FromRow<'_, PgRow> for Job {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            organization: row.try_get("organization")?,
            epoch: row.try_get("ownership_epoch")?,
            placement: row.try_get("placement_generation")?,
            before: row.try_get("before_digest")?,
            fence: row.try_get("fence_id")?,
            expires_at: row.try_get("expires_at")?,
            keep_last: row.try_get("keep_last")?,
            entered: row.try_get("entered_digest")?,
            retired: row.try_get("retired_digest")?,
            released: row.try_get("released_digest")?,
        })
    }
}

fn application(error: Error) -> app::Error {
    app::Error::RepositoryBilling(Box::new(error))
}

pub(crate) async fn require_idle(server: &Server, repository: Uuid) -> app::Result<()> {
    if let Some(billing) = &server.billing
        && billing
            .mutating_history(repository)
            .await
            .map_err(application)?
    {
        return Err(app::Error::Conflict);
    }
    Ok(())
}

impl Billing {
    async fn mutating_history(&self, repository: Uuid) -> Result<bool, Error> {
        Ok(query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_history_retirements
            WHERE repository=$1 AND (state='queued' OR reclamation IS NOT NULL))",
        )
        .bind(repository)
        .fetch_one(&self.pool)
        .await?)
    }

    pub(crate) async fn history_retirement_status(
        &self,
        repository: &Repository,
    ) -> app::Result<Status> {
        let origin = root(repository).await.map_err(application)?;
        let latest: Option<(String, i32, String, bool, bool)> = query_as(
            "SELECT before_digest, keep_last, state, captures_pruned_at IS NOT NULL, reclaimed_at IS NOT NULL
             FROM crab_billing_history_retirements
             WHERE repository = $1 ORDER BY created_at DESC, before_digest LIMIT 1",
        )
        .bind(repository.id)
        .fetch_optional(&self.pool)
        .await
        .map_err(Error::from)
        .map_err(application)?;
        Ok(Status {
            root: origin.record().digest().to_owned(),
            fenced: origin.record().root().gc_fence().is_some(),
            latest: latest.map(
                |(expected_root, keep_last, state, captures_pruned, reclaimed)| JobStatus {
                    expected_root,
                    keep_last,
                    state,
                    captures_pruned,
                    reclaimed,
                },
            ),
        })
    }

    pub(crate) async fn queue_history_retirement(
        &self,
        server: &Server,
        repository: &Repository,
        request: Request,
    ) -> app::Result<JobStatus> {
        if request.expected_root.len() != 64
            || !request
                .expected_root
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(app::Error::Invalid("A repository root digest is required"));
        }
        let keep_last = i32::try_from(request.keep_last)
            .ok()
            .filter(|keep| *keep > 0 && request.keep_last <= MAX_HISTORY_CHAIN_SEGMENTS)
            .ok_or(app::Error::Invalid(
                "The retained checkpoint count is out of range",
            ))?;
        let organization = repository
            .owning_organization()
            .ok_or(app::Error::NotFound)?;
        if let Some(saved) = self
            .history_job_status(repository.id, &request.expected_root, keep_last)
            .await?
        {
            return Ok(saved);
        }
        let base = root(repository).await.map_err(application)?;
        if base.record().digest() != request.expected_root
            || base.record().root().gc_fence().is_some()
        {
            return Err(app::Error::Conflict);
        }
        let retained = rebuild_prefix(repository, &base, request.keep_last)
            .await
            .map_err(|error| {
                if matches!(error, Error::Conflict) {
                    app::Error::Conflict
                } else {
                    application(error)
                }
            })?;
        let fence_id = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
        let expires_at = super::now()
            .checked_add(3600)
            .ok_or_else(|| application(Error::Reconcile))?;
        let expiry = u64::try_from(expires_at).map_err(|_| application(Error::Reconcile))?;
        let fence = GcFence::new(&fence_id, expiry)
            .map_err(Error::PublicationRecord)
            .map_err(application)?;
        let entered = base
            .record()
            .root()
            .begin_gc(base.record().digest(), fence)
            .and_then(RootRecord::encode)
            .map_err(Error::PublicationRecord)
            .map_err(application)?;
        let retired = retained
            .first()
            .ok_or_else(|| application(Error::Reconcile))?
            .pointer()
            .and_then(|pointer| entered.root().replace_history(entered.digest(), pointer))
            .and_then(RootRecord::encode)
            .map_err(Error::PublicationRecord)
            .map_err(application)?;
        let released = retired
            .root()
            .end_gc(retired.digest(), &fence_id)
            .and_then(RootRecord::encode)
            .map_err(Error::PublicationRecord)
            .map_err(application)?;

        settings::with_ownership_lease(server, repository, |cancel| async move {
            verify_placement(server, repository)
                .await
                .map_err(application)?;
            if let Some(saved) = self
                .history_job_status(repository.id, &request.expected_root, keep_last)
                .await?
            {
                return Ok(saved);
            }
            if self
                .mutating_history(repository.id)
                .await
                .map_err(application)?
            {
                return Err(app::Error::Conflict);
            }
            if !self
                .require_writable(organization)
                .await
                .map_err(application)?
            {
                return Err(app::Error::NotFound);
            }
            let placement = super::root_transitions::placement(repository).map_err(application)?;
            let current = root(repository).await.map_err(application)?;
            if cancel.is_cancelled() || current.record().digest() != request.expected_root {
                return Err(app::Error::Conflict);
            }
            let saved = query(
                "INSERT INTO crab_billing_history_retirements
                  (repository, organization, ownership_epoch, placement_generation, before_digest,
                   fence_id, expires_at, keep_last, entered_digest, retired_digest, released_digest)
                 SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11
                 WHERE EXISTS (SELECT 1 FROM crab_billing_payload_baselines
                   WHERE repository = $1 AND organization = $2 AND ownership_epoch = $3
                     AND placement_generation = $4 AND retirement_event IS NULL
                     AND completed_at IS NOT NULL AND projected_root_digest = $5)
                 ON CONFLICT DO NOTHING",
            )
            .bind(repository.id)
            .bind(organization)
            .bind(i64::from(repository.ownership_epoch))
            .bind(placement)
            .bind(&request.expected_root)
            .bind(fence_id)
            .bind(expires_at)
            .bind(keep_last)
            .bind(entered.digest())
            .bind(retired.digest())
            .bind(released.digest())
            .execute(&self.pool)
            .await
            .map_err(Error::from)
            .map_err(application)?;
            if saved.rows_affected() != 1 {
                return Err(app::Error::Conflict);
            }
            Ok(JobStatus {
                expected_root: request.expected_root,
                keep_last,
                state: "queued".into(),
                captures_pruned: false,
                reclaimed: false,
            })
        })
        .await
    }

    async fn history_job_status(
        &self,
        repository: Uuid,
        before: &str,
        keep_last: i32,
    ) -> app::Result<Option<JobStatus>> {
        let existing: Option<(i32, String, bool, bool)> = query_as(
            "SELECT keep_last, state, captures_pruned_at IS NOT NULL, reclaimed_at IS NOT NULL
             FROM crab_billing_history_retirements
             WHERE repository = $1 AND before_digest = $2",
        )
        .bind(repository)
        .bind(before)
        .fetch_optional(&self.pool)
        .await
        .map_err(Error::from)
        .map_err(application)?;
        existing
            .map(|(selected, state, captures_pruned, reclaimed)| {
                if selected != keep_last {
                    return Err(app::Error::Conflict);
                }
                Ok(JobStatus {
                    expected_root: before.to_owned(),
                    keep_last,
                    state,
                    captures_pruned,
                    reclaimed,
                })
            })
            .transpose()
    }

    async fn pending_history_retirement(&self, repository: Uuid) -> Result<Option<Job>, Error> {
        Ok(query_as(
            "SELECT organization, ownership_epoch, placement_generation, before_digest, fence_id,
                    expires_at, keep_last, entered_digest, retired_digest, released_digest
               FROM crab_billing_history_retirements WHERE repository = $1 AND state = 'queued'",
        )
        .bind(repository)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub(super) fn advance_history_retirement<'a>(
        &'a self,
        server: &'a Server,
        repository: &'a Repository,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            if self
                .pending_history_retirement(repository.id)
                .await?
                .is_none()
            {
                return Ok(());
            }
            settings::with_ownership_lease(
                server,
                repository,
                |cancel| -> BoxFuture<'a, app::Result<()>> {
                    Box::pin(async move {
                        verify_placement(server, repository)
                            .await
                            .map_err(application)?;
                        let Some(job) = self
                            .pending_history_retirement(repository.id)
                            .await
                            .map_err(application)?
                        else {
                            return Ok(());
                        };
                        if cancel.is_cancelled() {
                            return Err(app::Error::Conflict);
                        }
                        self.publish_history_retirement(server, repository, job, &cancel)
                            .await
                            .map_err(application)
                    })
                },
            )
            .await
            .map_err(|error| Error::RootMutation(Box::new(error)))
        })
    }

    async fn publish_history_retirement(
        &self,
        server: &Server,
        repository: &Repository,
        job: Job,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), Error> {
        let layout = &repository.layout;
        let current_placement = super::root_transitions::placement(repository)?;
        if current_placement != job.placement
            || repository.owning_organization() != Some(job.organization)
        {
            return Err(Error::Reconcile);
        }
        let observer = observer(server, repository)
            .map_err(|error| Error::HistoryConfiguration(Box::new(error)))?
            .ok_or(Error::Reconcile)?;
        let observer = Some(observer.as_ref());
        let mut live = root(repository).await?;
        if job.epoch != i64::from(repository.ownership_epoch) {
            // A restored fork can inherit the physical fence from its former
            // epoch. Clear only this operation's proved fence under the new scope.
            if [job.entered.as_str(), job.retired.as_str()].contains(&live.record().digest()) {
                end_gc_observed(layout, live, &job.fence, observer)
                    .await
                    .map_err(Error::HistoryWrite)?;
            } else if live
                .record()
                .root()
                .gc_fence()
                .is_some_and(|fence| fence.id() == job.fence)
            {
                return Err(Error::Reconcile);
            }
            return self.supersede_history_job(repository.id, &job.before).await;
        }
        if self
            .history_root_confirmed(repository.id, &job, &job.released)
            .await?
        {
            return Ok(());
        }
        if live.record().digest() == job.before && !cancel.is_cancelled() {
            let fence = GcFence::new(
                &job.fence,
                u64::try_from(job.expires_at).map_err(|_| Error::Reconcile)?,
            )
            .map_err(Error::PublicationRecord)?;
            verify_digest(
                live.record()
                    .root()
                    .begin_gc(live.record().digest(), fence.clone()),
                &job.entered,
            )?;
            live = begin_gc_observed(layout, live, fence, observer)
                .await
                .map_err(Error::HistoryWrite)?;
        }
        if live.record().digest() == job.entered && !cancel.is_cancelled() {
            let kept = usize::try_from(job.keep_last).map_err(|_| Error::Reconcile)?;
            let retained = rebuild_prefix(repository, &live, kept).await?;
            let pointer = retained
                .first()
                .ok_or(Error::Reconcile)?
                .pointer()
                .map_err(Error::PublicationRecord)?;
            verify_digest(
                live.record()
                    .root()
                    .replace_history(live.record().digest(), pointer),
                &job.retired,
            )?;
            if !cancel.is_cancelled() {
                live = replace_history_observed(layout, live, &retained, observer)
                    .await
                    .map_err(Error::HistoryWrite)?;
            }
        }
        if live.record().digest() == job.retired && !cancel.is_cancelled() {
            verify_digest(
                live.record()
                    .root()
                    .end_gc(live.record().digest(), &job.fence),
                &job.released,
            )?;
            live = end_gc_observed(layout, live, &job.fence, observer)
                .await
                .map_err(Error::HistoryWrite)?;
        }
        if [
            job.before.as_str(),
            job.entered.as_str(),
            job.retired.as_str(),
            job.released.as_str(),
        ]
        .contains(&live.record().digest())
        {
            return Ok(());
        }
        if self
            .history_root_confirmed(repository.id, &job, &job.entered)
            .await?
        {
            return Err(Error::Reconcile);
        }
        self.supersede_history_job(repository.id, &job.before).await
    }

    async fn history_root_confirmed(
        &self,
        repository: Uuid,
        job: &Job,
        after: &str,
    ) -> Result<bool, Error> {
        let scope = crate::cells::billing::physical::Target {
            repository,
            organization: job.organization,
            epoch: job.epoch,
            generation: job.placement,
        };
        Ok(self.confirmed_root(scope, after).await?.is_some())
    }

    async fn supersede_history_job(&self, repository: Uuid, before: &str) -> Result<(), Error> {
        query(
            "UPDATE crab_billing_history_retirements SET state = 'superseded'
               WHERE repository = $1 AND before_digest = $2 AND state = 'queued'",
        )
        .bind(repository)
        .bind(before)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(super) async fn acknowledge_history_retirement(
        &self,
        repository: Uuid,
    ) -> Result<(), Error> {
        let queued: Vec<(Uuid, i64, String)> = query_as(
            "SELECT b.id,b.projected_step,j.released_digest
            FROM crab_billing_history_retirements j JOIN crab_billing_payload_baselines b
                USING(repository,organization,ownership_epoch,placement_generation)
            WHERE j.repository=$1 AND j.state='queued' AND b.projected_step IS NOT NULL",
        )
        .bind(repository)
        .fetch_all(&self.pool)
        .await?;
        for (baseline, through, digest) in queued {
            if self
                .read::<crate::cells::billing::payload::AppliedRoot>((
                    baseline,
                    digest.clone(),
                    through,
                ))
                .await?
                .is_some()
            {
                query("UPDATE crab_billing_history_retirements SET state='applied' WHERE repository=$1 AND released_digest=$2 AND state='queued'")
                    .bind(repository).bind(digest).execute(&self.pool).await?;
            }
        }
        Ok(())
    }
}

async fn root(repository: &Repository) -> Result<RootSnapshot, Error> {
    load_root(&repository.layout)
        .await
        .map_err(Error::PublicationRecord)
}

async fn verify_placement(server: &Server, repository: &Repository) -> Result<(), Error> {
    let catalog = server.catalog().ok_or(Error::Reconcile)?;
    let current = catalog
        .current_repository(repository.id)
        .await
        .map_err(Error::AssetCatalog)?;
    if !matches_placement(&catalog, &current, repository) {
        return Err(Error::Reconcile);
    }
    Ok(())
}

fn verify_digest(
    candidate: crab_metadata::error::Result<crab_metadata::capsule_protocol::RepositoryRoot>,
    expected: &str,
) -> Result<(), Error> {
    let record = candidate
        .and_then(RootRecord::encode)
        .map_err(Error::PublicationRecord)?;
    if record.digest() != expected {
        return Err(Error::Reconcile);
    }
    Ok(())
}

async fn rebuild_prefix(
    repository: &Repository,
    base: &RootSnapshot,
    keep_last: usize,
) -> Result<Vec<HistorySegment>, Error> {
    let pointer = base.record().root().history().ok_or(Error::Conflict)?;
    let chain = load_history_chain(
        &repository.layout,
        pointer,
        MAX_HISTORY_CHAIN_SEGMENTS,
        MAX_HISTORY_CHAIN_BYTES,
    )
    .await
    .map_err(Error::PublicationRecord)?;
    if keep_last == 0 || chain.len() <= keep_last {
        return Err(Error::Conflict);
    }
    rebuild_history_chain(&chain[..keep_last]).map_err(Error::HistoryWrite)
}
