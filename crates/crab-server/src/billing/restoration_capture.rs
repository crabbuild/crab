use crab_metadata::capsule_protocol::{RootSnapshot, load_root};
use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryCapture};
use crab_storage::{ETag, Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::PgConnection;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    catalog::{CatalogDocument, CatalogStore, RepositoryApplicationState, deletion::Restore},
    cells::repository::{asset_retention, git_publication::BillingPosition},
    integrity,
    repository::catalog::materialize_record,
    server::Server,
};

use super::{
    Billing, Error,
    lifecycle::lock_lifecycle,
    payloads::{frontier_digest, save_frontier},
    retirement_capture::RetirementCut,
    storage_coverage::has_origin_token,
};

impl Billing {
    pub(crate) async fn capture_restoration(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        restore: &Restore,
    ) -> Result<(), Error> {
        let Some(tombstone) = snapshot.deleted_repository(restore.repository) else {
            return Ok(());
        };
        if tombstone.repository.organization_id() != Some(restore.organization)
            || tombstone.operation != restore.operation
            || !tombstone.restorable(restore.now)
        {
            return Ok(());
        }
        let enrolled: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_accounts
                            WHERE organization=$1 AND activated_at IS NOT NULL)",
        )
        .bind(restore.organization)
        .fetch_one(&self.pool)
        .await?;
        if !enrolled {
            return Ok(());
        }
        // The current deletion can be present even when earlier audit
        // pages are still loading. Each anchor binds its exact deletion.
        self.replay_repository_lifecycle(catalog, snapshot, restore.organization)
            .await?;
        for entry in &snapshot.deleted_repositories {
            let record = &entry.repository;
            if entry.root != restore.repository
                || entry.operation != restore.operation
                || record.organization_id() != Some(restore.organization)
                || record.personal_namespace().is_some()
                || record.application != RepositoryApplicationState::CellReady
            {
                continue;
            }
            let repository = record.id;
            let epoch = i64::from(record.ownership_epoch);
            let generation =
                i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
            let organization = restore.organization;
            let provider = &catalog.root().provider_namespace;
            let layout = catalog.root().repository_layout(
                catalog
                    .root()
                    .repository_prefix(&record.prefix)
                    .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
            );
            let prefix = layout.repo_prefix();
            let mut tx = self.pool.begin().await?;
            lock_lifecycle(organization, &mut tx).await?;
            let deleted: Option<Uuid> = query_scalar(
                "SELECT event FROM crab_billing_repository_lifecycle
                 WHERE organization=$1 AND repository=$2 AND ownership_epoch < $3 AND action='deleted'
                   AND recorded_at_ms=$4
                 ORDER BY catalog_revision DESC LIMIT 1",
            )
            .bind(organization)
            .bind(repository)
            .bind(epoch)
            .bind(i64::try_from(entry.deleted_at_ms / 1000 * 1000).map_err(|_| Error::Reconcile)?)
            .fetch_optional(&mut *tx)
            .await?;
            let event = deleted.ok_or(Error::Reconcile)?;
            let existing: bool = query_scalar(
                "SELECT EXISTS (SELECT 1 FROM crab_billing_restoration_captures r
                    JOIN crab_billing_payload_baselines p ON p.id=r.payload_baseline
                    WHERE (p.organization,p.repository,p.ownership_epoch,p.placement_generation,
                           p.provider_namespace,p.prefix,r.deletion_event)=($1,$2,$3,$4,$5,$6,$7))",
            )
            .bind(organization)
            .bind(repository)
            .bind(epoch)
            .bind(generation)
            .bind(provider)
            .bind(prefix)
            .bind(event)
            .fetch_one(&mut *tx)
            .await?;
            if existing {
                continue;
            }
            let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
            let position = || cells.query::<BillingPosition>(repository, None, ());
            let git = position().await?.output.ok_or(Error::Reconcile)?;
            let assets = cells
                .query::<asset_retention::List>(repository, None, 0)
                .await?
                .output
                .head;
            let root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
            let root_digest = root.record().digest().to_owned();
            let token = root.etag().clone();
            if !has_origin_token(token.e_tag.as_deref(), token.version.as_deref()) {
                return Err(Error::Reconcile);
            }
            let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;
            let frontier = frontier_digest(&capture)?;
            let view = capture
                .metadata_view(CapsuleReadLimits {
                    max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                    max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
                })
                .await?;
            let current = cells
                .query::<asset_retention::List>(repository, None, assets)
                .await?
                .output;
            let asset_digest = current.anchor;
            let final_root = load_root(&layout).await.map_err(Error::PublicationRecord)?;
            if current.head != assets
                || (assets == 0) != asset_digest.is_none()
                || !current.receipts.is_empty()
                || final_root.record().digest() != root_digest
                || final_root.etag() != &token
                || position().await?.output != Some(git)
            {
                return Err(Error::Reconcile);
            }

            // Pin the native cut before any replica can admit the new epoch.
            // Completing the inventory belongs to the retention worker.
            let payload = Uuid::now_v7();
            let asset = Uuid::now_v7();
            query(
                "WITH payload AS (
                    INSERT INTO crab_billing_payload_baselines
                        (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                         root_digest,view_digest,source_sequence,root_record,frontier_digest)
                    VALUES ($1,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING id
                 ), asset AS (
                    INSERT INTO crab_billing_asset_baselines
                        (id,repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix,
                         head_sequence,head_digest,cursor)
                    VALUES ($2,$3,$4,$5,$6,$7,$8,$14,$15,'restoration') RETURNING id
                 ) INSERT INTO crab_billing_restoration_captures
                    (payload_baseline,asset_baseline,deletion_event,root_etag,root_version)
                   SELECT payload.id,asset.id,$16,$17,$18 FROM payload CROSS JOIN asset",
            )
            .bind(payload).bind(asset).bind(repository).bind(organization).bind(epoch).bind(generation)
            .bind(provider).bind(prefix).bind(&root_digest).bind(view.state_digest()).bind(git)
            .bind(view.root().bytes().as_ref()).bind(&frontier).bind(assets).bind(&asset_digest)
            .bind(event).bind(&token.e_tag).bind(&token.version).execute(&mut *tx).await?;
            save_frontier(payload, &capture, &mut tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    pub(super) async fn complete_restoration(
        &self,
        server: &Server,
        catalog: &CatalogStore,
        record: &crate::catalog::CatalogRecord,
        through_epoch: i64,
        cancellation: &CancellationToken,
    ) -> Result<bool, Error> {
        let organization = record.organization_id().ok_or(Error::Reconcile)?;
        let layout = catalog.root().repository_layout(
            catalog
                .root()
                .repository_prefix(&record.prefix)
                .map_err(|error| Error::InceptionPlacement(Box::new(error)))?,
        );
        let generation =
            i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
        type PendingRestoration = (
            Uuid,
            Uuid,
            i64,
            Uuid,
            i64,
            Vec<u8>,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
        );
        let pending: Option<PendingRestoration> = query_as(
            "SELECT p.id,a.id,p.ownership_epoch,c.deletion_event,p.source_sequence,p.root_record,
                        c.root_etag,c.root_version,a.head_sequence,a.head_digest
                 FROM crab_billing_restoration_captures c
                 JOIN crab_billing_payload_baselines p ON p.id=c.payload_baseline
                 JOIN crab_billing_asset_baselines a ON a.id=c.asset_baseline
                 WHERE p.repository=$1 AND p.organization=$2 AND p.ownership_epoch<=$3
                   AND p.placement_generation=$4 AND p.provider_namespace=$5 AND p.prefix=$6
                   AND p.completed_at IS NULL AND a.completed_at IS NULL
                 ORDER BY p.ownership_epoch LIMIT 1",
        )
        .bind(record.id)
        .bind(organization)
        .bind(through_epoch)
        .bind(generation)
        .bind(&catalog.root().provider_namespace)
        .bind(layout.repo_prefix())
        .fetch_optional(&self.pool)
        .await?;
        let Some((payload, asset, epoch, event, git, root, tag, version, assets, asset_digest)) =
            pending
        else {
            return Ok(true);
        };
        let old: Option<(i64, Uuid, Uuid)> = query_as(
            "SELECT deleted.ownership_epoch,p.id,a.id FROM crab_billing_repository_lifecycle deleted
             JOIN crab_billing_repository_lifecycle restored USING (organization,repository)
             JOIN crab_billing_payload_baselines p ON
               (p.repository,p.organization,p.ownership_epoch,p.retirement_event)=
               (deleted.repository,deleted.organization,deleted.ownership_epoch,deleted.event)
             JOIN crab_billing_asset_baselines a ON
               (a.repository,a.organization,a.ownership_epoch,a.placement_generation,a.provider_namespace,a.prefix,a.retirement_event)=
               (p.repository,p.organization,p.ownership_epoch,p.placement_generation,p.provider_namespace,p.prefix,p.retirement_event)
             WHERE deleted.repository=$1 AND deleted.organization=$2 AND deleted.event=$3
               AND deleted.action='deleted' AND restored.action='restored' AND restored.ownership_epoch=$4
               AND p.placement_generation=$5 AND p.provider_namespace=$6 AND p.prefix=$7
               AND p.completed_at IS NOT NULL AND a.completed_at IS NOT NULL
               AND deleted.catalog_revision<restored.catalog_revision
               AND NOT EXISTS (SELECT 1 FROM crab_billing_repository_lifecycle other
                   WHERE other.organization=$2 AND other.repository=$1
                     AND other.catalog_revision>deleted.catalog_revision
                     AND other.catalog_revision<restored.catalog_revision)",
        ).bind(record.id).bind(organization).bind(event).bind(epoch).bind(generation)
         .bind(&catalog.root().provider_namespace).bind(layout.repo_prefix()).fetch_optional(&self.pool).await?;
        let Some((outgoing_epoch, old_payload, old_asset)) = old else {
            return Ok(false);
        };
        let root = RootSnapshot::from_provider_observation(
            root.into(),
            ETag {
                e_tag: tag,
                version,
            },
        )
        .map_err(Error::PublicationRecord)?;
        let cut = RetirementCut {
            event,
            git,
            root,
            assets,
            asset_digest,
        };
        let mut outgoing = record.clone();
        outgoing.ownership_epoch = u32::try_from(outgoing_epoch).map_err(|_| Error::Reconcile)?;
        let repository = materialize_record(catalog, &outgoing)
            .await
            .map_err(|error| Error::InceptionPlacement(Box::new(error)))?;
        self.replay_retired_cut(server, catalog, &repository, &cut, cancellation)
            .await?;
        super::payloads::check_cancel(cancellation)?;

        let mut tx = self.pool.begin().await?;
        lock_lifecycle(organization, &mut tx).await?;
        let unfinished: Option<Uuid> = query_scalar(
            "SELECT id FROM crab_billing_payload_baselines WHERE id=$1 AND completed_at IS NULL FOR UPDATE",
        ).bind(payload).fetch_optional(&mut *tx).await?;
        if unfinished.is_none() {
            return Ok(true);
        }
        if !cut.record_verified(&mut tx, old_payload, old_asset).await? {
            return Ok(false);
        }
        let old_step: i64 =
            query_scalar("SELECT projected_step FROM crab_billing_payload_baselines WHERE id=$1")
                .bind(old_payload)
                .fetch_one(&mut *tx)
                .await?;
        query(include_str!("restoration_capture.sql"))
            .bind(old_payload)
            .bind(old_asset)
            .bind(payload)
            .bind(asset)
            .execute(&mut *tx)
            .await?;
        let identical: bool = query_scalar(include_str!("storage_coverage/restored_inventory.sql"))
            .bind(old_payload)
            .bind(old_asset)
            .bind(payload)
            .bind(asset)
            .bind(old_step)
            .bind(assets)
            .bind(Option::<i64>::None)
            .bind(event)
            .fetch_one(&mut *tx)
            .await?;
        if !identical {
            return Err(Error::Reconcile);
        }
        verify_custody(&mut tx, &layout, payload, asset, git).await?;
        query(
            "WITH ready AS (
                UPDATE crab_billing_payload_baselines SET completed_at=statement_timestamp(),
                    projected_sequence=source_sequence,projected_step=source_sequence,projected_root_digest=root_digest
                WHERE id=$1 RETURNING id
             ) UPDATE crab_billing_asset_baselines SET completed_at=statement_timestamp(),cursor=NULL
               WHERE id=$2 AND EXISTS (SELECT 1 FROM ready)",
        ).bind(payload).bind(asset).execute(&mut *tx).await?;
        tx.commit().await?;
        if epoch == i64::from(record.ownership_epoch)
            && let Some(live) = server.repositories.by_id(record.id)
            && super::assets::matches_placement(catalog, record, &live)
        {
            self.project_asset_retention(catalog, &live, None).await?;
        }
        Ok(true)
    }
}

// A native head alone cannot distinguish a retained object from a provider
// rewrite at the same key. Verify the frozen inventory's physical identities
// before exposing either baseline to certification.
pub(super) async fn verify_custody(
    tx: &mut PgConnection,
    layout: &StoreLayout<Store>,
    payload: Uuid,
    asset: Uuid,
    git: i64,
) -> Result<(), Error> {
    let mut after = (String::new(), 0_i32);
    loop {
        type CustodyObject = (String, i32, i64, Option<String>, Option<String>, i64);
        let page: Vec<CustodyObject> = query_as(
            "SELECT object_key,1 AS source,encoded_bytes,provider_etag,provider_version,provider_last_modified_ms
             FROM crab_billing_payload_objects
             WHERE baseline=$1 AND capture_sequence=$3 AND (object_key,1)>($4,$5)
             UNION ALL
             SELECT object_key,2 AS source,encoded_bytes,provider_etag,provider_version,provider_last_modified_ms
             FROM crab_billing_asset_baseline_objects WHERE baseline=$2 AND (object_key,2)>($4,$5)
             ORDER BY object_key,source LIMIT 64",
        )
        .bind(payload).bind(asset).bind(git).bind(&after.0).bind(after.1).fetch_all(&mut *tx).await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        after = (last.0.clone(), last.1);
        stream::iter(page)
            .map(|(key, _, size, tag, version, modified)| async move {
                let key = Path::parse(key).map_err(|_| Error::Reconcile)?;
                let current = layout
                    .store()
                    .head(&key)
                    .await
                    .map_err(Error::AssetStorage)?;
                if !has_origin_token(tag.as_deref(), version.as_deref())
                    || i64::try_from(current.size).ok() != Some(size)
                    || current.e_tag != tag
                    || current.version != version
                    || current.last_modified.timestamp_millis() != modified
                {
                    return Err(Error::Reconcile);
                }
                Ok(())
            })
            .buffer_unordered(8)
            .try_for_each(|()| async { Ok(()) })
            .await?;
    }
}
