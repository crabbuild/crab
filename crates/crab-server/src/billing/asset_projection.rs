use object_store::ObjectMeta;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use uuid::Uuid;

use crate::{
    catalog::CatalogStore,
    cells::repository::asset_retention::{PAGE_SIZE, Receipt},
    repository::Repository,
};

use super::{
    Billing, Error,
    assets::{AssetTarget, asset_target, matches_placement, verify_asset_size},
    retirement_capture::RetirementCut,
};

struct Transition {
    target: AssetTarget,
    sequence: i64,
    sha256: String,
    size: i64,
    origin: Option<ObjectMeta>,
}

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
        self.seed_asset_projection(baseline, retirement_event)
            .await?;
        for _ in 0..16 {
            let (previous, anchor): (i64, Option<String>) = query_as(
                "SELECT sequence, digest FROM crab_billing_asset_projections WHERE baseline = $1",
            )
            .bind(baseline)
            .fetch_one(&self.pool)
            .await?;
            let receipts: Vec<(i64, String, String)> = query_as(
                "SELECT sequence, digest, receipt::text FROM crab_billing_asset_receipts
                 WHERE repository = $1 AND sequence > $2 AND ($4::bigint IS NULL OR sequence <= $4)
                 ORDER BY sequence LIMIT $3",
            )
            .bind(repository.id)
            .bind(previous)
            .bind(PAGE_SIZE as i64)
            .bind(retired.map(|cut| cut.assets))
            .fetch_all(&self.pool)
            .await?;
            if receipts.is_empty() {
                return Ok(());
            }
            let mut transitions = Vec::with_capacity(receipts.len());
            let mut sequence = previous;
            let mut digest = anchor.clone();
            for (position, expected, body) in receipts {
                let receipt: Receipt =
                    serde_json::from_str(&body).map_err(Error::AssetReceiptEncoding)?;
                sequence = sequence.checked_add(1).ok_or(Error::Reconcile)?;
                if position != sequence
                    || receipt.sequence != sequence
                    || receipt.previous != digest
                    || receipt.digest()? != expected
                {
                    return Err(Error::Reconcile);
                }
                let target = asset_target(repository, &receipt.asset, &receipt.sha256)?;
                let origin = if target.retained {
                    Some(verify_asset_size(repository, &target.key, receipt.size).await?)
                } else {
                    None
                };
                transitions.push(Transition {
                    target,
                    sequence,
                    sha256: receipt.sha256,
                    size: i64::try_from(receipt.size).map_err(|_| Error::Reconcile)?,
                    origin,
                });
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
            // Advance the cursor and apply the reference changes in one
            // transaction. A second replica can never apply the same suffix.
            let advanced = query(
                "UPDATE crab_billing_asset_projections SET sequence = $2, digest = $3
                 WHERE baseline = $1 AND sequence = $4 AND digest IS NOT DISTINCT FROM $5",
            )
            .bind(baseline)
            .bind(sequence)
            .bind(digest)
            .bind(previous)
            .bind(anchor)
            .execute(&mut *tx)
            .await?;
            if advanced.rows_affected() != 1 {
                continue;
            }
            for transition in transitions {
                transition.apply(baseline, &mut tx).await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    async fn seed_asset_projection(
        &self,
        baseline: Uuid,
        retirement_event: Option<Uuid>,
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let seed = query(
            "INSERT INTO crab_billing_asset_projections (baseline, sequence, digest)
             SELECT id, head_sequence, head_digest FROM crab_billing_asset_baselines
             WHERE id = $1 AND completed_at IS NOT NULL AND retirement_event IS NOT DISTINCT FROM $2
             FOR SHARE ON CONFLICT (baseline) DO NOTHING",
        )
        .bind(baseline)
        .bind(retirement_event)
        .execute(&mut *tx)
        .await?;
        if seed.rows_affected() == 1 {
            query(
                "INSERT INTO crab_billing_asset_projected_objects
                    (baseline, object_key, sha256, encoded_bytes, provider_etag,
                     provider_version, provider_last_modified_ms)
                 SELECT baseline, object_key, sha256, encoded_bytes, provider_etag,
                        provider_version, provider_last_modified_ms
                 FROM crab_billing_asset_baseline_objects WHERE baseline = $1",
            )
            .bind(baseline)
            .execute(&mut *tx)
            .await?;
            query(
                "INSERT INTO crab_billing_asset_intervals (baseline, reference, object_key, opened_sequence)
                 SELECT refs.baseline, refs.reference, refs.object_key, projection.sequence
                 FROM crab_billing_asset_baseline_references refs
                 JOIN crab_billing_asset_projections projection USING (baseline)
                 WHERE refs.baseline = $1",
            )
            .bind(baseline)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

impl Transition {
    async fn apply(
        self,
        baseline: Uuid,
        tx: &mut sqlx_postgres::PgConnection,
    ) -> Result<(), Error> {
        let key = self.target.key.as_ref();
        let reference = &self.target.reference;
        if let Some(origin) = self.origin {
            let object = query(
                "INSERT INTO crab_billing_asset_projected_objects AS observed
                     (baseline, object_key, sha256, encoded_bytes, provider_etag,
                      provider_version, provider_last_modified_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (baseline, object_key) DO UPDATE SET object_key = EXCLUDED.object_key
                 WHERE (observed.sha256, observed.encoded_bytes, observed.provider_etag,
                        observed.provider_version, observed.provider_last_modified_ms)
                     IS NOT DISTINCT FROM
                       (EXCLUDED.sha256, EXCLUDED.encoded_bytes, EXCLUDED.provider_etag,
                        EXCLUDED.provider_version, EXCLUDED.provider_last_modified_ms)",
            )
            .bind(baseline)
            .bind(key)
            .bind(&self.sha256)
            .bind(self.size)
            .bind(origin.e_tag)
            .bind(origin.version)
            .bind(origin.last_modified.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            if object.rows_affected() != 1 {
                return Err(Error::Reconcile);
            }
            query(
                "INSERT INTO crab_billing_asset_intervals (baseline, reference, object_key, opened_sequence)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(baseline).bind(reference).bind(key).bind(self.sequence).execute(tx).await?;
            return Ok(());
        }
        let retired = query(
            "UPDATE crab_billing_asset_intervals AS lifetime SET closed_sequence = $4
             FROM crab_billing_asset_projected_objects AS object
             WHERE lifetime.baseline = $1 AND lifetime.reference = $2 AND lifetime.object_key = $3
               AND lifetime.closed_sequence IS NULL
               AND object.baseline = lifetime.baseline AND object.object_key = lifetime.object_key
               AND object.sha256 = $5 AND object.encoded_bytes = $6",
        )
        .bind(baseline)
        .bind(reference)
        .bind(key)
        .bind(self.sequence)
        .bind(self.sha256)
        .bind(self.size)
        .execute(tx)
        .await?;
        if retired.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}
