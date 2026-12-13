use super::delivery::Delivery;
use super::{Billing, Error, rating::Period};

/// Payload footprint of one authenticated native repository view at an instant.
/// Only a native integrity proof may construct this observation. Retention
/// history, assets and shared placements require separate evidence for rating.
pub(crate) struct NativeStorage {
    pub(crate) state_digest: String,
    pub(crate) observed_at: i64,
    pub(crate) git_bytes: u64,
    pub(crate) xet_bytes: u64,
    pub(crate) lfs_bytes: u64,
}

impl Billing {
    pub(crate) async fn observe_native_storage(
        &self,
        repository: &Delivery,
        placement_generation: u64,
        sample: &NativeStorage,
    ) -> Result<(), Error> {
        let integer = |value| i64::try_from(value).map_err(|_| Error::InvalidPeriod);
        let observed = time::OffsetDateTime::from_unix_timestamp(sample.observed_at)
            .map_err(|_| Error::InvalidPeriod)?;
        let period = Period::at(observed)?;
        sqlx_core::query::query(
            "INSERT INTO crab_billing_native_storage
                (organization, repository, repository_name, period_start, ownership_epoch, placement_generation, state_digest,
                 observed_at, git_bytes, xet_bytes, lfs_bytes)
             SELECT a.organization, $2, $10, $11, $3, $4, $5, $6, $7, $8, $9
             FROM crab_billing_accounts a WHERE a.organization = $1
             ON CONFLICT (organization, period_start, repository, ownership_epoch, placement_generation)
             DO UPDATE SET state_digest = EXCLUDED.state_digest, observed_at = EXCLUDED.observed_at,
                 repository_name = EXCLUDED.repository_name,
                 git_bytes = EXCLUDED.git_bytes, xet_bytes = EXCLUDED.xet_bytes,
                 lfs_bytes = EXCLUDED.lfs_bytes
             WHERE crab_billing_native_storage.observed_at < EXCLUDED.observed_at",
        )
        .bind(repository.organization)
        .bind(repository.repository)
        .bind(i64::from(repository.ownership_epoch))
        .bind(integer(placement_generation)?)
        .bind(&sample.state_digest)
        .bind(sample.observed_at)
        .bind(integer(sample.git_bytes)?)
        .bind(integer(sample.xet_bytes)?)
        .bind(integer(sample.lfs_bytes)?)
        .bind(&repository.repository_name)
        .bind(period.start)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
