use crate::cells::billing::history::{Change, Find, Job, Lookup, Record, Update};
use crab_metadata::capsule_protocol::{
    GcFence, HistorySegment, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, RootRecord,
    RootSnapshot, load_history_chain, load_root,
};
use crab_write::capsule_protocol::{
    begin_gc_observed, end_gc_observed, rebuild_history_chain, replace_history_observed,
};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_as::query_as};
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

impl From<Record> for JobStatus {
    fn from(row: Record) -> Self {
        Self {
            expected_root: row.job.before,
            keep_last: row.job.keep_last,
            state: row.state,
            captures_pruned: row.pruned_ms.is_some(),
            reclaimed: row.reclaimed_ms.is_some(),
        }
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
        Ok(self
            .read::<Lookup>((repository, Find::Busy))
            .await?
            .is_some())
    }

    async fn change_history(&self, repo: Uuid, change: Change) -> Result<bool, Error> {
        Ok(super::write::<Update>(&self.cells, (repo, change))
            .await?
            .output)
    }

    async fn schedule_history(
        &self,
        repository: &Repository,
        digest: &str,
        change: Change,
    ) -> Result<bool, Error> {
        // Hold the active projection steady until Cellar accepts the exact
        // fence. A different ownership epoch must restart admission.
        let mut tx = self.pool.begin().await?;
        let active = query(
            "SELECT id FROM crab_billing_payload_baselines WHERE repository=$1 AND organization=$2
                AND ownership_epoch=$3 AND placement_generation=$4 AND retirement_event IS NULL
                AND completed_at IS NOT NULL AND projected_root_digest=$5 FOR SHARE",
        )
        .bind(repository.id)
        .bind(repository.owning_organization())
        .bind(i64::from(repository.ownership_epoch))
        .bind(super::root_transitions::placement(repository)?)
        .bind(digest)
        .fetch_optional(&mut *tx)
        .await?;
        let accepted = active.is_some() && self.change_history(repository.id, change).await?;
        tx.commit().await?;
        Ok(accepted)
    }

    pub(crate) async fn history_retirement_status(
        &self,
        repository: &Repository,
    ) -> app::Result<Status> {
        let origin = root(repository).await.map_err(application)?;
        let latest = self
            .read::<Lookup>((repository.id, Find::Latest))
            .await
            .map_err(application)?;
        Ok(Status {
            root: origin.record().digest().to_owned(),
            fenced: origin.record().root().gc_fence().is_some(),
            latest: latest.map(Into::into),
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
            let job = Job {
                organization,
                epoch: i64::from(repository.ownership_epoch),
                placement,
                before: request.expected_root.clone(),
                fence: fence_id,
                expires_at,
                keep_last,
                entered: entered.digest().to_owned(),
                retired: retired.digest().to_owned(),
                released: released.digest().to_owned(),
            };
            if !self
                .schedule_history(repository, &request.expected_root, Change::Queue(job))
                .await
                .map_err(application)?
            {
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
        let existing = self
            .read::<Lookup>((repository, Find::Before(before.to_owned())))
            .await
            .map_err(application)?;
        if existing
            .as_ref()
            .is_some_and(|r| r.job.keep_last != keep_last)
        {
            return Err(app::Error::Conflict);
        }
        Ok(existing.map(Into::into))
    }

    async fn pending_history_retirement(&self, repository: Uuid) -> Result<Option<Job>, Error> {
        Ok(self
            .read::<Lookup>((repository, Find::Queued))
            .await?
            .map(|row| row.job))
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
        self.change_history(repository, Change::Supersede(before.to_owned()))
            .await?;
        Ok(())
    }

    pub(super) async fn acknowledge_history_retirement(
        &self,
        repository: Uuid,
    ) -> Result<(), Error> {
        let Some(job) = self.pending_history_retirement(repository).await? else {
            return Ok(());
        };
        let cursor:Option<(Uuid,i64)>=query_as("SELECT id,projected_step FROM crab_billing_payload_baselines
            WHERE repository=$1 AND organization=$2 AND ownership_epoch=$3 AND placement_generation=$4
            AND projected_step IS NOT NULL").bind(repository).bind(job.organization).bind(job.epoch).bind(job.placement)
            .fetch_optional(&self.pool).await?;
        if let Some((baseline, through)) = cursor {
            self.change_history(repository, Change::Apply(job.before, baseline, through))
                .await?;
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
