use std::{collections::HashSet, time::Duration};

use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::CapsuleRepositoryCapture;
use futures_util::{StreamExt, stream};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::PgConnection;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogDocument, CatalogStore, deletion::DeletedRepository},
    cells::repository::{asset_retention, git_publication::BillingPosition},
    repository::{Repository, catalog::materialize_record},
    server::Server,
};

use super::{Billing, Error, payload_projection::Projection, storage_coverage::native_heads_match};

const CAPTURE_BUDGET: Duration = Duration::from_secs(12 * 60);

pub(super) struct RetirementCut {
    pub(super) event: Uuid,
    pub(super) git: i64,
    pub(super) root: RootSnapshot,
    pub(super) assets: i64,
    pub(super) asset_digest: Option<String>,
}

impl Billing {
    pub(super) async fn capture_retired_repositories(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        accounts: &HashSet<Uuid>,
    ) {
        let candidates = snapshot.deleted_repositories.iter().filter(|entry| {
            !entry.retired_for_removal
                && entry.repository.personal_namespace().is_none()
                && entry
                    .repository
                    .organization_id()
                    .is_some_and(|id| accounts.contains(&id))
        });
        stream::iter(candidates)
            .for_each_concurrent(2, |entry| async move {
                let cancel = server.cancellation.child_token();
                let work = self.capture_retired_repository(server, catalog, entry, &cancel);
                tokio::pin!(work);
                tokio::select! {
                    result = &mut work => {
                        if let Err(error) = result && !cancel.is_cancelled() {
                            tracing::warn!(repository_id = %entry.repository.id, %error, "Retired storage projection deferred");
                        }
                    }
                    () = tokio::time::sleep(CAPTURE_BUDGET) => {
                        cancel.cancel();
                        let _ = work.await;
                    }
                }
            })
            .await;
    }

    async fn capture_retired_repository(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        deleted: &DeletedRepository,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let record = &deleted.repository;
        let organization = record.organization_id().ok_or(Error::Reconcile)?;
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        let prefix = catalog
            .root()
            .repository_prefix(&record.prefix)
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let _permit = tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            permit = server.maintenance_admission.acquire() => permit.map_err(|_| crab_read::ReadError::Cancelled)?,
        };
        if !self.complete_import(catalog, record, cancel).await? {
            return Ok(());
        }
        if !self
            .complete_transfer(
                server,
                catalog,
                record,
                i64::from(record.ownership_epoch) - 1,
                cancel,
            )
            .await?
        {
            return Ok(());
        }
        // The tombstone reserves the next epoch. A restore attempt that
        // pinned it but failed its catalog CAS never became visible.
        if !self
            .complete_restoration(
                server,
                catalog,
                record,
                i64::from(record.ownership_epoch) - 1,
                cancel,
            )
            .await?
        {
            return Ok(());
        }
        let saved: Option<(Uuid, i64, Uuid, Uuid)> = query_as(
            "WITH latest AS MATERIALIZED (
                 SELECT event,organization,repository,ownership_epoch
                 FROM crab_billing_repository_lifecycle
                 WHERE organization=$1 AND repository=$2 AND ownership_epoch<$3
                   AND action='deleted' AND recorded_at_ms=$4
                 ORDER BY catalog_revision DESC LIMIT 1
             )
             SELECT l.event,l.ownership_epoch,p.id,a.id
             FROM latest l JOIN crab_billing_accounts account ON account.organization=l.organization
             JOIN crab_billing_payload_baselines p ON
               (p.organization,p.repository,p.ownership_epoch,p.retirement_event)=
               (l.organization,l.repository,l.ownership_epoch,l.event)
             JOIN crab_billing_asset_baselines a ON
               (a.organization,a.repository,a.ownership_epoch,a.placement_generation,
                a.provider_namespace,a.prefix,a.retirement_event)=
               (p.organization,p.repository,p.ownership_epoch,p.placement_generation,
                p.provider_namespace,p.prefix,l.event)
             WHERE p.placement_generation=$5 AND p.provider_namespace=$6 AND p.prefix=$7
               AND p.completed_at IS NOT NULL AND p.source_sequence IS NOT NULL AND a.completed_at IS NOT NULL
               AND account.activated_at IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM crab_billing_repository_retirements r WHERE r.payload_baseline=p.id)",
        )
        .bind(organization).bind(record.id).bind(i64::from(record.ownership_epoch))
        .bind(i64::try_from(deleted.deleted_at_ms / 1000 * 1000).map_err(|_| Error::Reconcile)?)
        .bind(generation).bind(&catalog.root().provider_namespace).bind(&prefix)
        .fetch_optional(&self.pool).await?;
        let Some((event, epoch, payload, asset)) = saved else {
            return Ok(());
        };
        if !still_deleted(catalog, deleted).await? {
            return Ok(());
        }
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(epoch).map_err(|_| Error::Reconcile)?;
        let repository = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let Some(git) = cells
            .query::<BillingPosition>(repository.id, None, ())
            .await?
            .output
        else {
            return Ok(());
        };
        let root = load_root(&repository.layout)
            .await
            .map_err(Error::PublicationRecord)?;
        let assets = cells
            .query::<asset_retention::List>(repository.id, None, 0)
            .await?
            .output
            .head;
        let head = cells
            .query::<asset_retention::List>(repository.id, None, assets)
            .await?
            .output;
        if head.head != assets
            || !head.receipts.is_empty()
            || (assets == 0) != head.anchor.is_none()
        {
            return Ok(());
        }
        let cut = RetirementCut {
            event,
            git,
            root: root.clone(),
            assets,
            asset_digest: head.anchor,
        };
        if !still_deleted(catalog, deleted).await? {
            return Ok(());
        }
        let captured = CapsuleRepositoryCapture::from_root(repository.layout.clone(), root).await?;
        if !native_heads_match(
            &cells,
            &repository,
            cut.git,
            cut.root.record().digest(),
            cut.assets,
            cut.asset_digest.as_deref(),
        )
        .await?
        {
            return Ok(());
        }

        self.replay_retired_cut(server, catalog, &repository, &cut, cancel)
            .await?;
        if cancel.is_cancelled()
            || !native_heads_match(
                &cells,
                &repository,
                cut.git,
                cut.root.record().digest(),
                cut.assets,
                cut.asset_digest.as_deref(),
            )
            .await?
            || !still_deleted(catalog, deleted).await?
        {
            return Ok(());
        }
        let caught_up: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_payload_baselines
             WHERE id=$1 AND projected_sequence=$2 AND projected_root_digest=$3)",
        )
        .bind(payload)
        .bind(cut.git)
        .bind(cut.root.record().digest())
        .fetch_one(&self.pool)
        .await?;
        if !caught_up {
            return Ok(());
        }
        let mut projected = Projection::heads(self, payload).await?;
        for head in captured.committed_ref_heads() {
            let head = head?;
            if projected.remove(head.ref_name()).as_ref() != Some(&head) {
                return Err(Error::Reconcile);
            }
        }
        if !projected.is_empty() {
            return Err(Error::Reconcile);
        }
        let mut connection = self.pool.acquire().await?;
        cut.record_verified(&mut connection, payload, asset).await?;
        Ok(())
    }

    pub(super) async fn replay_retired_cut(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: &Repository,
        cut: &RetirementCut,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let organization = repository.owning_organization().ok_or(Error::Reconcile)?;
        // The old scope can only reach its captured positions, even if a
        // restored epoch has already accepted more Git and asset writes.
        self.observe_asset_retention(&cells, repository.id).await?;
        self.project_asset_retention(catalog, repository, Some(cut))
            .await?;
        if let Some(projection) =
            Projection::load(self, catalog, repository, organization, Some(cut.event)).await?
        {
            projection
                .replay(self, catalog, repository, cancel, Some(cut))
                .await?;
        }
        Ok(())
    }
}

impl RetirementCut {
    pub(super) async fn record_verified(
        &self,
        connection: &mut PgConnection,
        payload: Uuid,
        asset: Uuid,
    ) -> Result<bool, Error> {
        // Persist the exact terminal cut after both projections reach it.
        // The independent audit still supplies the billing clock.
        let saved = query(
            "INSERT INTO crab_billing_repository_retirements AS saved
                (payload_baseline,asset_baseline,event,git_sequence,root_digest,asset_sequence,asset_digest)
             SELECT p.id,a.id,$3,$4,$5,$6,$7 FROM crab_billing_payload_baselines p
             CROSS JOIN crab_billing_asset_baselines a
             JOIN crab_billing_asset_projections ap ON ap.baseline=a.id
             WHERE p.id=$1 AND a.id=$2 AND p.retirement_event=$3 AND a.retirement_event=$3
               AND p.projected_sequence=$4 AND p.projected_root_digest=$5
               AND ap.sequence=$6 AND ap.digest IS NOT DISTINCT FROM $7
             ON CONFLICT (payload_baseline) DO UPDATE SET event=EXCLUDED.event
             WHERE (saved.asset_baseline,saved.event,saved.git_sequence,saved.root_digest,
                    saved.asset_sequence,saved.asset_digest) IS NOT DISTINCT FROM
                   (EXCLUDED.asset_baseline,EXCLUDED.event,EXCLUDED.git_sequence,EXCLUDED.root_digest,
                    EXCLUDED.asset_sequence,EXCLUDED.asset_digest)",
        ).bind(payload).bind(asset).bind(self.event).bind(self.git).bind(self.root.record().digest())
         .bind(self.assets).bind(&self.asset_digest).execute(connection).await?;
        Ok(saved.rows_affected() == 1)
    }
}

async fn still_deleted(
    catalog: &CatalogStore,
    expected: &DeletedRepository,
) -> Result<bool, Error> {
    let (current, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
    Ok(current.deleted_repository(expected.repository.id) == Some(expected))
}
