use std::time::{Duration, Instant};

use sqlx_core::{query_as::query_as, query_scalar::query_scalar};
use uuid::Uuid;

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn egress_limit(&self, payer: Uuid) -> Result<Option<i64>, Error> {
        let rate =
            query_scalar("SELECT bytes_per_second FROM crab_billing_egress WHERE organization=$1")
                .bind(payer)
                .fetch_optional(&self.pool)
                .await?;
        Ok(rate)
    }

    pub(crate) async fn set_egress_limit(&self, payer: Uuid, rate: i64) -> Result<(), Error> {
        let saved = sqlx_core::query::query(
            "INSERT INTO crab_billing_egress (organization,bytes_per_second)
             SELECT organization,$2 FROM crab_billing_accounts WHERE organization=$1
             ON CONFLICT (organization) DO UPDATE SET bytes_per_second=EXCLUDED.bytes_per_second",
        )
        .bind(payer)
        .bind(rate)
        .execute(&self.pool)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tracing::info!(organization=%payer, bytes_per_second=rate, "Updated managed egress limit");
        Ok(())
    }
}

pub(super) struct Grant {
    pub(super) remaining: usize,
    expires: Instant,
}

impl Grant {
    pub(super) fn available(&self) -> bool {
        self.remaining > 0 && Instant::now() < self.expires
    }

    pub(super) async fn reserve(
        billing: &Billing,
        payer: Uuid,
        requested: usize,
        segment_end: i64,
    ) -> Result<Option<Self>, Error> {
        // Start the deadline before dispatch. A delayed response may waste
        // capacity but must never spend a previous second's reservation.
        let mut connection = billing.pool.acquire().await?;
        let started = Instant::now();
        let grant = query_as::<_, (Option<i32>, i64)>(
            "SELECT granted, valid_micros FROM crab_billing_reserve_egress($1,$2,$3)",
        )
        .bind(payer)
        .bind(i32::try_from(requested).map_err(|_| Error::Reconcile)?)
        .bind(segment_end)
        .fetch_optional(&mut *connection)
        .await?;
        drop(connection);
        let Some((bytes, micros)) = grant else {
            return Ok(None);
        };
        let lifetime = Duration::from_micros(u64::try_from(micros).map_err(|_| Error::Reconcile)?);
        let remaining = match bytes {
            None => super::delivery::CHECKPOINT_BYTES,
            Some(0) => {
                tokio::time::sleep(lifetime).await;
                0
            }
            Some(bytes) => usize::try_from(bytes).map_err(|_| Error::Reconcile)?,
        };
        Ok(Some(Self {
            remaining,
            expires: started + lifetime,
        }))
    }
}
