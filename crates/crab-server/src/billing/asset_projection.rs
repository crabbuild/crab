use crate::cells::billing::assets::{Change, Cursor, Interval, Metadata};
use sqlx_core::query_scalar::query_scalar;
use uuid::Uuid;

use crate::{
    catalog::CatalogStore,
    cells::{billing::assets as native, repository::asset_retention::Receipt},
    repository::Repository,
};

use super::{
    Billing, Error,
    assets::{asset_target, matches_placement, verify_asset_size},
    retirement_capture::RetirementCut,
};

impl Billing {
    pub(super) async fn project_asset_retention(
        &self,
        catalog: &CatalogStore,
        repository: &Repository,
        retired: Option<&RetirementCut>,
    ) -> Result<(), Error> {
        let retirement_event = retired.map(|cut| cut.event);
        let baseline: Option<Uuid> = query_scalar(
            "SELECT id FROM crab_billing_asset_baselines
             WHERE repository = $1 AND completed_at IS NOT NULL AND retirement_event IS NOT DISTINCT FROM $2
               AND organization = $3 AND ownership_epoch = $4 AND placement_generation = $5
               AND provider_namespace = $6 AND prefix = $7",
        )
        .bind(repository.id)
        .bind(retirement_event)
        .bind(repository.owning_organization().ok_or(Error::Reconcile)?)
        .bind(i64::from(repository.ownership_epoch))
        .bind(i64::try_from(repository.identity.placement_generation()).map_err(|_| Error::Reconcile)?)
        .bind(&catalog.root().provider_namespace)
        .bind(repository.layout.repo_prefix())
        .fetch_optional(&self.pool)
        .await?;
        let Some(baseline) = baseline else {
            return Ok(());
        };
        for _ in 0..16 {
            let (previous, anchor) = self
                .read::<native::Position>(baseline)
                .await?
                .ok_or(Error::Reconcile)?;
            let receipts = self
                .read::<native::Receipts>((repository.id, previous, retired.map(|cut| cut.assets)))
                .await?;
            if receipts.is_empty() {
                return Ok(());
            }
            let mut transitions = Vec::with_capacity(receipts.len());
            let mut sequence = previous;
            let mut digest = anchor.clone();
            for native::Evidence {
                sequence: position,
                digest: expected,
                receipt: body,
                ..
            } in receipts
            {
                let receipt: Receipt =
                    serde_json::from_value(body).map_err(Error::AssetReceiptEncoding)?;
                sequence = sequence.checked_add(1).ok_or(Error::Reconcile)?;
                if position != sequence
                    || receipt.sequence != sequence
                    || receipt.previous != digest
                    || receipt.digest()? != expected
                {
                    return Err(Error::Reconcile);
                }
                let target = asset_target(repository, &receipt.asset, &receipt.sha256)?;
                let reference = target.reference;
                let object_key = target.key.to_string();
                let encoded_bytes = i64::try_from(receipt.size).map_err(|_| Error::Reconcile)?;
                let sha256 = receipt.sha256;
                let change = if target.retained {
                    let meta = verify_asset_size(repository, &target.key, receipt.size).await?;
                    let metadata = Metadata {
                        sha256,
                        encoded_bytes,
                        provider_etag: meta.e_tag,
                        provider_version: meta.version,
                        provider_last_modified_ms: meta.last_modified.timestamp_millis(),
                    };
                    Change::Retain(Interval {
                        reference,
                        object_key,
                        opened_sequence: sequence,
                        closed_sequence: None,
                        metadata,
                    })
                } else {
                    Change::Release {
                        reference,
                        object_key,
                        sha256,
                        encoded_bytes,
                    }
                };
                transitions.push((expected.clone(), change));
                digest = Some(expected);
            }
            if retired.is_none() {
                let record = catalog
                    .current_repository(repository.id)
                    .await
                    .map_err(Error::AssetCatalog)?;
                if !matches_placement(catalog, &record, repository) {
                    return Err(Error::Reconcile);
                }
            }
            let mut tx = self.pool.begin().await?;
            let active: Option<Uuid> = query_scalar(
                "SELECT id FROM crab_billing_asset_baselines
                 WHERE id = $1 AND retirement_event IS NOT DISTINCT FROM $2 FOR SHARE",
            )
            .bind(baseline)
            .bind(retirement_event)
            .fetch_optional(&mut *tx)
            .await?;
            if active.is_none() {
                return Ok(());
            }
            // Keep the placement pinned until the Cell has atomically
            // advanced both the reference intervals and their cursor.
            let input = (repository.id, baseline, (previous, anchor), transitions);
            let applied = super::write::<native::Apply>(&self.cells, input)
                .await?
                .output;
            tx.commit().await?;
            if applied == Some(false) {
                return Err(Error::Reconcile);
            }
        }
        Ok(())
    }

    pub(super) async fn save_assets(
        &self,
        baseline: Uuid,
        page: Vec<Interval>,
        head: Option<Cursor>,
    ) -> Result<(), Error> {
        if !super::write::<native::Seed>(&self.cells, (baseline, page, head))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}
