use crate::cells::billing::{meter::Waive, usage};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Billing, Error, rating::Period, storage_coverage::valid_digest};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    attempt: Uuid,
    confirmed_bytes: i64,
    audit_digest: String,
}

#[derive(Serialize)]
pub(crate) struct Pending {
    attempt: Uuid,
    repository: Uuid,
    surface: String,
    admitted_at: i64,
    checkpointed_at: i64,
    confirmed_bytes: i64,
}

fn validate_month(start: i64) -> Result<(), Error> {
    let month = OffsetDateTime::from_unix_timestamp(start).map_err(|_| Error::InvalidPeriod)?;
    if Period::at(month)?.start != start {
        return Err(Error::InvalidPeriod);
    }
    Ok(())
}

impl Billing {
    pub(crate) async fn pending_delivery(
        &self,
        organization: Uuid,
        start: i64,
    ) -> Result<Option<Pending>, Error> {
        validate_month(start)?;
        let row = self.read::<usage::Pending>((organization, start)).await?;
        Ok(row.map(
            |(attempt, repository, surface, admitted_at, checkpointed_at, confirmed_bytes)| {
                Pending {
                    attempt,
                    repository,
                    surface,
                    admitted_at,
                    checkpointed_at,
                    confirmed_bytes,
                }
            },
        ))
    }

    pub(crate) async fn waive_delivery_tail(
        &self,
        organization: Uuid,
        start: i64,
        review: Review,
    ) -> Result<Review, Error> {
        validate_month(start)?;
        if !valid_digest(&review.audit_digest) {
            return Err(Error::InvalidPeriod);
        }
        // Never take a byte count from management. Compare it with the fenced
        // checkpoint and let only an identical replay see the existing receipt.
        let attempt = review.attempt;
        let input = (
            organization,
            start,
            attempt,
            review.confirmed_bytes,
            review.audit_digest.clone(),
        );
        if !super::write::<Waive>(&self.cells, input).await?.output {
            return Err(Error::Conflict);
        }
        tracing::info!(%organization, %attempt, period_start=start, "Accepted last confirmed delivery checkpoint under private review");
        Ok(review)
    }
}
