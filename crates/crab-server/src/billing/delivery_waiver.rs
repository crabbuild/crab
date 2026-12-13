use serde::{Deserialize, Serialize};
use sqlx_core::{query_as::query_as, query_scalar::query_scalar};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    Billing, Error, delivery::METER_REVISION, rating::Period, storage_coverage::valid_digest,
};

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
        let row = query_as::<_, (Uuid, Uuid, String, i64, i64, i64)>(
            "SELECT attempt, repository, surface, admitted_at,
                    floor(EXTRACT(epoch FROM checkpointed_at))::bigint, confirmed_bytes
             FROM crab_billing_deliveries
             WHERE organization=$1 AND period_start=$2 AND meter_revision=$3
               AND incomplete AND NOT export ORDER BY checkpointed_at, attempt LIMIT 1",
        )
        .bind(organization)
        .bind(start)
        .bind(METER_REVISION)
        .fetch_optional(&self.pool)
        .await?;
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
        let receipt: Option<Uuid> = query_scalar(
            "UPDATE crab_billing_deliveries
             SET terminal=true, incomplete=false, waiver_digest=$5,
                 waived_at=COALESCE(waived_at,clock_timestamp())
             WHERE organization=$1 AND period_start=$2 AND attempt=$3 AND confirmed_bytes=$4
               AND meter_revision=$6 AND NOT export AND (incomplete OR waiver_digest=$5)
             RETURNING attempt",
        )
        .bind(organization)
        .bind(start)
        .bind(review.attempt)
        .bind(review.confirmed_bytes)
        .bind(&review.audit_digest)
        .bind(METER_REVISION)
        .fetch_optional(&self.pool)
        .await?;
        let attempt = receipt.ok_or(Error::Conflict)?;
        tracing::info!(%organization, %attempt, period_start=start, "Accepted last confirmed delivery checkpoint under private review");
        Ok(review)
    }
}
