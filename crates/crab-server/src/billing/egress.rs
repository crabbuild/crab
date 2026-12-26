use std::time::{Duration, Instant};

use crate::cells::{
    Address,
    billing::{ReserveEgress, SetEgress, Window},
};
use uuid::Uuid;

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn egress_limit(&self, payer: Uuid) -> Result<Option<i64>, Error> {
        let window = self
            .cells
            .query::<Window>(Address::Billing, None, payer)
            .await?
            .output;
        Ok(window.map(|(rate, _, _)| rate))
    }

    pub(crate) async fn set_egress_limit(&self, payer: Uuid, rate: i64) -> Result<(), Error> {
        if rate <= 0 || self.account(payer).await?.is_none() {
            return Err(Error::Conflict);
        }
        super::write::<SetEgress>(&self.cells, (payer, rate)).await?;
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
        let requested = i32::try_from(requested).map_err(|_| Error::Reconcile)?;
        let started = Instant::now();
        let Some(grant) =
            super::write::<ReserveEgress>(&billing.cells, (payer, requested, segment_end))
                .await?
                .output
        else {
            return Ok(None);
        };
        let micros = grant.valid_micros;
        let bytes = grant.bytes;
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
