use crab_metadata::capsule_protocol::{
    CapsuleTransactionRecord, CapsuleTransactionStatus, MAX_CAPSULE_TRANSACTION_RECORD_BYTES,
};
use crab_storage::{Store, StoreLayout};
use crab_write::capsule_protocol::ActivationFrontier;
use futures_util::TryStreamExt;
use object_store::{ObjectMeta, path::Path};
use sqlx_core::{query::query, query_scalar::query_scalar};
use uuid::Uuid;

use crate::cells::repository::git_publication::{BillingCommit, BillingOwner};

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn record_git_frontier(
        &self,
        repository: Uuid,
        owner: BillingOwner,
        placement: u64,
        frontier: ActivationFrontier<'_>,
    ) -> Result<(), Error> {
        let mut heads = frontier.heads();
        let ref_count = i32::try_from(heads.len()).map_err(|_| Error::Reconcile)?;
        let mut transaction = self.pool.begin().await?;
        let persisted = query(
            "INSERT INTO crab_billing_git_frontiers AS saved
               (repository, activation, organization, ownership_epoch, placement_generation,
                transaction_id, root_digest, root_record, ref_count)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (repository, activation) DO UPDATE SET activation = EXCLUDED.activation
             WHERE (saved.organization, saved.ownership_epoch, saved.placement_generation,
                saved.transaction_id, saved.root_digest, saved.root_record, saved.ref_count)
                = (EXCLUDED.organization, EXCLUDED.ownership_epoch, EXCLUDED.placement_generation,
                EXCLUDED.transaction_id, EXCLUDED.root_digest, EXCLUDED.root_record, EXCLUDED.ref_count)",
        )
        .bind(repository)
        .bind(frontier.activation)
        .bind(owner.organization)
        .bind(i64::from(owner.ownership_epoch))
        .bind(i64::try_from(placement).map_err(|_| Error::Reconcile)?)
        .bind(frontier.transaction)
        .bind(frontier.base.digest())
        .bind(frontier.base.bytes().as_ref())
        .bind(ref_count)
        .execute(&mut *transaction)
        .await?;
        if persisted.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }

        // Keep the checkpoint and all prepared heads atomic. A crash during
        // capture must leave no partial frontier for a later activation to adopt.
        loop {
            let (names, records) = heads
                .by_ref()
                .take(8)
                .map(|head| {
                    head.encode()
                        .map(|body| (head.ref_name(), body.to_vec()))
                        .map_err(Error::PublicationRecord)
                })
                .collect::<Result<(Vec<_>, Vec<_>), _>>()?;
            if names.is_empty() {
                break;
            }
            let persisted = query(
                "INSERT INTO crab_billing_git_frontier_heads AS saved
                   (repository, activation, ref_name, head_record)
                 SELECT $1, $2, item.ref_name, item.head_record
                 FROM UNNEST($3::text[], $4::bytea[]) AS item(ref_name, head_record)
                 ON CONFLICT (repository, activation, ref_name) DO UPDATE SET ref_name = EXCLUDED.ref_name
                 WHERE saved.head_record = EXCLUDED.head_record",
            )
            .bind(repository)
            .bind(frontier.activation)
            .bind(&names)
            .bind(&records)
            .execute(&mut *transaction)
            .await?;
            if persisted.rows_affected() != names.len() as u64 {
                return Err(Error::Reconcile);
            }
        }
        let saved_count = query_scalar::<_, i64>(
            "SELECT count(*) FROM crab_billing_git_frontier_heads
             WHERE repository = $1 AND activation = $2",
        )
        .bind(repository)
        .bind(frontier.activation)
        .fetch_one(&mut *transaction)
        .await?;
        if saved_count != i64::from(ref_count) {
            return Err(Error::Reconcile);
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn record_git_publication(
        &self,
        repository: Uuid,
        layout: &StoreLayout<Store>,
        receipt: &BillingCommit,
    ) -> Result<(), Error> {
        let capsule = &receipt.capsule;
        // Match the full original record on replay. A reused sequence with a
        // different receipt keeps the repository publication pin in recovery.
        let persisted = query(
            "INSERT INTO crab_billing_git_publications AS saved
               (organization, repository, ownership_epoch, placement_generation,
                sequence, acknowledged_at_ms, base_root, transaction_id, run_hash, run_size)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (repository, sequence) DO UPDATE SET sequence = EXCLUDED.sequence
             WHERE (saved.organization, saved.ownership_epoch, saved.placement_generation,
                saved.acknowledged_at_ms, saved.base_root, saved.transaction_id, saved.run_hash, saved.run_size)
                = (EXCLUDED.organization, EXCLUDED.ownership_epoch, EXCLUDED.placement_generation,
                EXCLUDED.acknowledged_at_ms, EXCLUDED.base_root, EXCLUDED.transaction_id,
                EXCLUDED.run_hash, EXCLUDED.run_size)",
        )
        .bind(receipt.owner.organization)
        .bind(repository)
        .bind(i64::from(receipt.owner.ownership_epoch))
        .bind(i64::try_from(receipt.placement).map_err(|_| Error::InvalidPeriod)?)
        .bind(receipt.sequence)
        .bind(receipt.acknowledged_at_ms)
        .bind(&capsule.base_root_digest)
        .bind(&capsule.transaction_id)
        .bind(&capsule.run_hash)
        .bind(i64::try_from(capsule.run_size).map_err(|_| Error::InvalidPeriod)?)
        .execute(&self.pool)
        .await?;
        if persisted.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }

        let recorded = query_scalar::<_, String>(
            "SELECT activation FROM crab_billing_git_activations
             WHERE repository = $1 AND sequence = $2",
        )
        .bind(repository)
        .bind(receipt.sequence)
        .fetch_optional(&self.pool)
        .await?;
        // A pin cleanup can replay after the provider versions it protected
        // were reclaimed. Use the first durable observation in that case.
        let activation = match (recorded.as_deref(), receipt.activation.as_deref()) {
            (None, Some(activation)) => activation,
            (saved, expected) if saved == expected => return Ok(()),
            _ => return Err(Error::Reconcile),
        };
        let (record, observed) =
            read_transaction(layout.store(), &layout.capsule_transaction_path(activation)).await?;
        let decoded =
            CapsuleTransactionRecord::decode(&record).map_err(Error::PublicationRecord)?;
        if decoded.status() != CapsuleTransactionStatus::Committed
            || decoded.activation_id() != activation
            || decoded.transaction_id() != capsule.transaction_id
        {
            return Err(Error::Reconcile);
        }
        let (marker, marker_meta) = read_transaction(
            layout.store(),
            &layout.capsule_committed_transaction_path(activation),
        )
        .await?;
        if marker != record {
            return Err(Error::Reconcile);
        }
        // Both bodies were verified before pin retirement. These clocks and
        // versions remain observations until the deployment qualifies them.
        let persisted = query(
            "INSERT INTO crab_billing_git_activations AS saved
               (repository, sequence, activation, record, provider_version, provider_etag,
                provider_last_modified_ms, marker_last_modified_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (repository, sequence) DO UPDATE SET sequence = EXCLUDED.sequence
             WHERE (saved.activation, saved.record, saved.provider_version, saved.provider_etag,
                saved.provider_last_modified_ms, saved.marker_last_modified_ms)
               IS NOT DISTINCT FROM
               (EXCLUDED.activation, EXCLUDED.record, EXCLUDED.provider_version, EXCLUDED.provider_etag,
                EXCLUDED.provider_last_modified_ms, EXCLUDED.marker_last_modified_ms)",
        )
        .bind(repository)
        .bind(receipt.sequence)
        .bind(activation)
        .bind(record)
        .bind(observed.version)
        .bind(observed.e_tag)
        .bind(observed.last_modified.timestamp_millis())
        .bind(marker_meta.last_modified.timestamp_millis())
        .execute(&self.pool)
        .await?;
        if persisted.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}

async fn read_transaction(store: &Store, path: &Path) -> Result<(Vec<u8>, ObjectMeta), Error> {
    // A separate stat could observe another version from the body we verify.
    let (meta, _, stream) = store
        .get_stream(path, None)
        .await
        .map_err(Error::PublicationStorage)?;
    if meta.size > MAX_CAPSULE_TRANSACTION_RECORD_BYTES {
        return Err(Error::Reconcile);
    }
    let body = stream
        .try_fold(Vec::new(), |mut body, chunk| async move {
            body.extend_from_slice(&chunk);
            Ok(body)
        })
        .await
        .map_err(Error::PublicationStorage)?;
    Ok((body, meta))
}
