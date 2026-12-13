use crab_metadata::capsule_protocol::{RepositoryRoot, RootRecord, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use sqlx_core::{query::query, query_scalar::query_scalar};
use uuid::Uuid;

use crate::{
    catalog::CatalogStore,
    cells::repository::{asset_retention, git_publication::BillingPosition},
    integrity,
    server::Server,
};

use super::{Billing, Error, payloads::frontier_digest};

impl Billing {
    pub(crate) async fn record_repository_inception(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: Uuid,
    ) -> Result<(), Error> {
        let record = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        let Some(organization) = record.organization_id() else {
            return Ok(());
        };
        // Only the fresh browser allocation can prove its prefix had no
        // earlier retained contents. Imports and restored epochs use replay.
        if !record.is_fresh_browser_reservation() {
            return Ok(());
        }
        let active: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_accounts
                             WHERE organization=$1 AND activated_at IS NOT NULL)",
        )
        .bind(organization)
        .fetch_one(&self.pool)
        .await?;
        if !active {
            return Ok(());
        }

        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let mut tx = self.pool.begin().await?;
        // Retry only this pending repository under the same lock. Holding it
        // through the native reads leaves existing payer downloads admitting.
        query("SELECT pg_advisory_xact_lock(hashtextextended('crab-billing-inception:' || $1::uuid::text, 0))")
            .bind(repository).execute(&mut *tx).await?;
        let existing: Option<bool> = query_scalar(
            "SELECT i.organization=$2 AND p.provider_namespace=$3 AND p.prefix=$4
             FROM crab_billing_repository_inceptions i
             JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline WHERE i.repository=$1",
        ).bind(repository).bind(organization).bind(&catalog.root().provider_namespace).bind(layout.repo_prefix())
            .fetch_optional(&mut *tx).await?;
        if let Some(same) = existing {
            return if same { Ok(()) } else { Err(Error::Reconcile) };
        }
        let current = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        if !current.is_fresh_browser_reservation()
            || current.organization_id() != Some(organization)
        {
            return Err(Error::Conflict);
        }
        let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        let initial = RepositoryRoot::initial(
            blake3::hash(repository.as_bytes()).to_hex().as_str(),
            root.record().root().head(),
        )
        .and_then(RootRecord::encode)
        .map_err(Error::PublicationRecord)?;
        if root.record().digest() != initial.digest() {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout, root).await?;
        if capture.committed_ref_heads().len() != 0 {
            return Err(Error::Reconcile);
        }
        let view = capture
            .metadata_view(CapsuleReadLimits {
                max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
            })
            .await?;
        let frontier = frontier_digest(&capture)?;
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        if cells
            .query::<BillingPosition>(repository, None, ())
            .await?
            .output
            != Some(0)
        {
            return Err(Error::Reconcile);
        }
        require_empty_assets(&cells, repository).await?;

        let payload = Uuid::now_v7();
        let asset = Uuid::now_v7();
        query(
            "WITH payload AS (
                 INSERT INTO crab_billing_payload_baselines
                     (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                      root_digest,view_digest,next_source,completed_at,source_sequence,root_record,frontier_digest,
                      projected_sequence,projected_step,projected_root_digest)
                 VALUES ($1,$3,$4,0,1,$5,$6,$7,$8,1,statement_timestamp(),0,$9,$10,0,0,$7) RETURNING id
             ), asset AS (
                 INSERT INTO crab_billing_asset_baselines
                     (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                      head_sequence,completed_at)
                 VALUES ($2,$3,$4,0,1,$5,$6,0,statement_timestamp()) RETURNING id
             ), asset_cursor AS (
                 INSERT INTO crab_billing_asset_projections (baseline, sequence) SELECT id,0 FROM asset
             ) INSERT INTO crab_billing_repository_inceptions (repository,organization,payload_baseline,asset_baseline)
                SELECT $3,$4,payload.id,asset.id FROM payload CROSS JOIN asset",
        ).bind(payload).bind(asset).bind(repository).bind(organization)
            .bind(&catalog.root().provider_namespace).bind(capture.layout().repo_prefix())
            .bind(view.root().digest()).bind(view.state_digest()).bind(view.root().bytes().as_ref())
            .bind(frontier).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) async fn require_empty_assets(
    cells: &crate::cells::CellClient,
    repository: Uuid,
) -> Result<(), Error> {
    let releases = cells
        .query::<asset_retention::Baseline>(repository, None, None)
        .await?
        .output
        .ok_or(Error::Reconcile)?;
    if releases.head.is_some() || !releases.references.is_empty() {
        return Err(Error::Reconcile);
    }
    let cursor = releases.next.ok_or(Error::Reconcile)?;
    let attachments = cells
        .query::<asset_retention::Baseline>(
            repository,
            None,
            Some(asset_retention::Continuation { head: None, cursor }),
        )
        .await?
        .output
        .ok_or(Error::Reconcile)?;
    if attachments.head.is_some()
        || !attachments.references.is_empty()
        || attachments.next.is_some()
    {
        return Err(Error::Reconcile);
    }
    Ok(())
}
