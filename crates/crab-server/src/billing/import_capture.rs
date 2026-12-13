use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{
    CapsuleReadLimits, CapsuleRepositoryCapture, open_view_from_committed_frontier,
};
use crab_storage::ETag;
use sqlx_core::{query::query, query_scalar::query_scalar, row::Row};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogRecord, CatalogStore, RepositoryApplicationState},
    cells::repository::git_publication::BillingPosition,
    integrity,
    server::Server,
};

use super::{
    Billing, Error,
    payload_projection::Projection,
    payloads::{PayloadWriter, check_cancel, frontier_digest, history, save_frontier},
    storage_coverage::has_origin_token,
};

impl Billing {
    pub(crate) async fn capture_import(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        repository: Uuid,
    ) -> Result<bool, Error> {
        let record = catalog
            .current_repository(repository)
            .await
            .map_err(Error::AssetCatalog)?;
        let Some(organization) = record
            .organization_id()
            .filter(|_| record.personal_namespace().is_none())
        else {
            return Ok(false);
        };
        let active: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_accounts WHERE organization=$1 AND activated_at IS NOT NULL)",
        ).bind(organization).fetch_one(&self.pool).await?;
        if !active || record.application == RepositoryApplicationState::CellReady {
            return Ok(false);
        }
        if record.application != RepositoryApplicationState::GitImportPending
            || record.ownership_epoch != 0
            || record.placement_generation != 1
            || record.prefix != format!("git-imports/{repository}")
        {
            return Err(Error::Reconcile);
        }
        let provider = &catalog.root().provider_namespace;
        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let existing: Option<bool> = query_scalar(
            "SELECT (p.organization,p.provider_namespace,p.prefix)=($2,$3,$4)
             FROM crab_billing_repository_imports i JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline
             WHERE p.repository=$1 AND p.ownership_epoch=0 AND p.placement_generation=1",
        ).bind(repository).bind(organization).bind(provider).bind(layout.repo_prefix()).fetch_optional(&self.pool).await?;
        if let Some(same) = existing {
            return if same {
                Ok(true)
            } else {
                Err(Error::Reconcile)
            };
        }
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let position = || cells.query::<BillingPosition>(repository, None, ());
        let git = position().await?.output.ok_or(Error::Reconcile)?;
        let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        let tag = root.etag().clone();
        if !has_origin_token(tag.e_tag.as_deref(), tag.version.as_deref()) {
            return Err(Error::Reconcile);
        }
        let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;
        let frontier = frontier_digest(&capture)?;
        let view = capture.metadata_view(read_limits()).await?;
        if view.refs().is_empty() {
            return Err(Error::Reconcile);
        }
        // The import destination is private to the job until CellReady.
        // A fork copies Git data and LFS/Xet objects, with no release or discussion assets.
        super::inception::require_empty_assets(&cells, repository).await?;
        let after = load_root(&layout).await.map_err(Error::PublicationRecord)?;
        if after.record().digest() != view.root().digest()
            || after.etag() != &tag
            || position().await?.output != Some(git)
        {
            return Err(Error::Reconcile);
        }

        let payload = Uuid::now_v7();
        let asset = Uuid::now_v7();
        let mut tx = self.pool.begin().await?;
        super::lifecycle::lock_lifecycle(organization, &mut tx).await?;
        query(
            "WITH payload AS (
                INSERT INTO crab_billing_payload_baselines
                    (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                     root_digest,view_digest,source_sequence,root_record,frontier_digest)
                VALUES ($1,$3,$4,0,1,$5,$6,$7,$8,$9,$10,$11) RETURNING id
             ), asset AS (
                INSERT INTO crab_billing_asset_baselines
                    (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                     head_sequence,completed_at)
                VALUES ($2,$3,$4,0,1,$5,$6,0,statement_timestamp()) RETURNING id
             ), asset_cursor AS (
                INSERT INTO crab_billing_asset_projections (baseline,sequence) SELECT id,0 FROM asset
             ) INSERT INTO crab_billing_repository_imports (payload_baseline,asset_baseline,root_etag,root_version)
               SELECT payload.id,asset.id,$12,$13 FROM payload CROSS JOIN asset",
        ).bind(payload).bind(asset).bind(repository).bind(organization).bind(provider).bind(layout.repo_prefix())
         .bind(view.root().digest()).bind(view.state_digest()).bind(git).bind(view.root().bytes().as_ref()).bind(&frontier)
         .bind(&tag.e_tag).bind(&tag.version).execute(&mut *tx).await?;
        save_frontier(payload, &capture, &mut tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub(super) async fn complete_import(
        &self,
        catalog: &CatalogStore,
        record: &CatalogRecord,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        let Some(published) = record.import_published_at_ms else {
            return Ok(true);
        };
        let prefix = catalog
            .root()
            .repository_prefix(&record.prefix)
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        let pending = query(
            "SELECT p.id,p.source_sequence,p.next_source,p.root_record,p.root_digest,p.view_digest,
                    p.retirement_event,i.root_etag,i.root_version
             FROM crab_billing_repository_imports i JOIN crab_billing_payload_baselines p ON p.id=i.payload_baseline
             WHERE p.repository=$1 AND p.organization=$2 AND p.placement_generation=$3
               AND p.provider_namespace=$4 AND p.prefix=$5 AND p.completed_at IS NULL",
        ).bind(record.id).bind(record.organization_id())
         .bind(i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?)
         .bind(&catalog.root().provider_namespace).bind(&prefix).fetch_optional(&self.pool).await?;
        let Some(row) = pending else {
            return Ok(true);
        };
        let id: Uuid = row.try_get("id")?;
        let position: i64 = row.try_get("source_sequence")?;
        let raw: Vec<u8> = row.try_get("root_record")?;
        let root = RootSnapshot::from_provider_observation(
            raw.into(),
            ETag {
                e_tag: row.try_get("root_etag")?,
                version: row.try_get("root_version")?,
            },
        )
        .map_err(Error::PublicationRecord)?;
        if root.record().digest() != row.try_get::<&str, _>("root_digest")? {
            return Err(Error::Reconcile);
        }
        let layout = catalog.root().repository_layout(prefix);
        let heads: Vec<_> = Projection::heads(self, id).await?.into_values().collect();
        let view = open_view_from_committed_frontier(&layout, root, &heads, read_limits()).await?;
        if view.state_digest() != row.try_get::<&str, _>("view_digest")? {
            return Err(Error::Reconcile);
        }
        let retirement_event: Option<Uuid> = row.try_get("retirement_event")?;
        let sources = history(&layout, &view).await?;
        let mut writer = PayloadWriter::new(
            self,
            &layout,
            cancellation,
            id,
            position,
            None,
            retirement_event,
        );
        let Some(end) = writer
            .scan_baseline(&view, sources, row.try_get("next_source")?)
            .await?
        else {
            return Ok(false);
        };
        check_cancel(cancellation)?;
        // The catalog CAS made the repository available. Inventory from the
        // earlier pin becomes billable only once that cut can be audited.
        let published = i64::try_from(published).map_err(|_| Error::Reconcile)?;
        let updated = query(
            "WITH ready AS (
                UPDATE crab_billing_payload_baselines SET completed_at=statement_timestamp()
                WHERE id=$1 AND completed_at IS NULL AND next_source=$2
                  AND retirement_event IS NOT DISTINCT FROM $3 RETURNING id
             ) UPDATE crab_billing_repository_imports SET published_at_ms=$4
               WHERE payload_baseline IN (SELECT id FROM ready)",
        )
        .bind(id)
        .bind(end)
        .bind(retirement_event)
        .bind(published)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }
}

fn read_limits() -> CapsuleReadLimits {
    CapsuleReadLimits {
        max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
        max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
    }
}
