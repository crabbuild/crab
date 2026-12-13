use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx_core::{
    from_row::FromRow, query::query, query_as::query_as, query_scalar::query_scalar, row::Row,
};
use sqlx_postgres::PgRow;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Billing, Error, delivery::METER_REVISION, rating::Period, storage_coverage::valid_digest,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    pub(crate) period_start: i64,
    pub(crate) audit_digest: String,
}

#[derive(Serialize)]
pub(crate) struct Coverage {
    pub(crate) period_start: i64,
    pub(crate) period_end: i64,
    pub(crate) active_start: i64,
    pub(crate) active_end: i64,
    pub(crate) audit_digest: String,
    pub(crate) certified: bool,
}

struct Window {
    organization: Uuid,
    start: i64,
    end: i64,
    active_start: i64,
    active_end: i64,
    audit_digest: String,
    frozen: bool,
}

impl FromRow<'_, PgRow> for Window {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            organization: row.try_get("organization")?,
            start: row.try_get("period_start")?,
            end: row.try_get("period_end")?,
            active_start: row.try_get("active_start")?,
            active_end: row.try_get("active_end")?,
            audit_digest: row.try_get("audit_digest")?,
            frozen: row.try_get("frozen")?,
        })
    }
}

impl Billing {
    pub(crate) async fn run_delivery_coverage(&self, cancellation: &CancellationToken) {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            // A large month may take time to read. Keep the payment and
            // webhook worker independent, and let a restart resume the freeze.
            tokio::select! {
                () = cancellation.cancelled() => return,
                result = self.certify_delivery_period() => {
                    if let Err(error) = result {
                        tracing::warn!(%error, "Delivery period certification deferred");
                    }
                }
            }
        }
    }

    pub(crate) async fn approve_delivery_coverage(
        &self,
        organization: Uuid,
        approval: Approval,
    ) -> Result<Coverage, Error> {
        let month = OffsetDateTime::from_unix_timestamp(approval.period_start)
            .map_err(|_| Error::InvalidPeriod)?;
        let period = Period::at(month)?;
        if period.start != approval.period_start || !valid_digest(&approval.audit_digest) {
            return Err(Error::InvalidPeriod);
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await?;
        let surveyed: Option<(i64, i64)> = query_as(
            "SELECT GREATEST(activated_at, $2), LEAST(COALESCE(cancellation_at, $3), $3)
             FROM crab_billing_accounts WHERE organization = $1 AND payment_ready AND activated_at IS NOT NULL
               AND $3 <= EXTRACT(epoch FROM clock_timestamp()) FOR UPDATE",
        ).bind(organization).bind(period.start).bind(period.end).fetch_optional(&mut *tx).await?;
        let Some((active_start, active_end)) = surveyed.filter(|(start, end)| start < end) else {
            return Err(Error::Conflict);
        };
        let saved = query(
            "INSERT INTO crab_billing_delivery_coverage AS review
                 (organization, period_start, period_end, active_start, active_end, meter_revision, audit_digest)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (organization, period_start) DO UPDATE SET audit_digest = EXCLUDED.audit_digest
             WHERE (review.period_end, review.active_start, review.active_end, review.meter_revision, review.audit_digest) =
                   (EXCLUDED.period_end, EXCLUDED.active_start, EXCLUDED.active_end, EXCLUDED.meter_revision, EXCLUDED.audit_digest)",
        ).bind(organization).bind(period.start).bind(period.end).bind(active_start).bind(active_end)
        .bind(METER_REVISION).bind(&approval.audit_digest).execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        tx.commit().await?;
        self.delivery_coverage(organization, period.start)
            .await?
            .ok_or(Error::Reconcile)
    }

    pub(crate) async fn delivery_coverage(
        &self,
        organization: Uuid,
        period: i64,
    ) -> Result<Option<Coverage>, Error> {
        let saved: Option<(i64, i64, i64, String, bool)> = query_as(
            "SELECT r.period_end, r.active_start, r.active_end, r.audit_digest,
                    r.frozen_at IS NOT NULL AND EXISTS (SELECT 1 FROM crab_billing_period_sources s WHERE (s.organization,s.period_start) =
                      (r.organization,r.period_start) AND s.source = 'delivery' AND s.quarantined_at IS NULL)
             FROM crab_billing_delivery_coverage r WHERE r.organization = $1 AND r.period_start = $2",
        ).bind(organization).bind(period).fetch_optional(&self.pool).await?;
        Ok(saved.map(
            |(period_end, active_start, active_end, audit_digest, certified)| Coverage {
                period_start: period,
                period_end,
                active_start,
                active_end,
                audit_digest,
                certified,
            },
        ))
    }

    pub(super) async fn certify_delivery_period(&self) -> Result<(), Error> {
        let Some(window) = self.freeze_delivery_period().await? else {
            return Ok(());
        };
        // Admission has sealed this month and terminal attempts cannot change.
        // Hash the entire ordered input outside the payer lock, in constant memory.
        let mut evidence = blake3::Hasher::new();
        evidence.update(b"crab.billing.delivery.v2\0");
        evidence.update(window.organization.as_bytes());
        for value in [
            window.start,
            window.end,
            window.active_start,
            window.active_end,
            i64::from(METER_REVISION),
        ] {
            evidence.update(&value.to_be_bytes());
        }
        evidence.update(window.audit_digest.as_bytes());
        let mut attempts = query_as::<_, (Uuid, Uuid, i64, i64, i64, String, i64, Option<String>)>(
            "SELECT attempt, repository, ownership_epoch, placement_generation, admitted_at, surface, confirmed_bytes, waiver_digest
             FROM crab_billing_deliveries WHERE organization = $1 AND period_start = $2
               AND admitted_at >= $3 AND admitted_at < $4 AND NOT export ORDER BY attempt",
        ).bind(window.organization).bind(window.start).bind(window.active_start).bind(window.active_end).fetch(&self.pool);
        let mut bytes = 0_i64;
        while let Some((
            attempt,
            repository,
            epoch,
            placement,
            admitted,
            surface,
            confirmed,
            waiver,
        )) = attempts.try_next().await?
        {
            bytes = bytes.checked_add(confirmed).ok_or(Error::InvalidPeriod)?;
            evidence.update(attempt.as_bytes());
            evidence.update(repository.as_bytes());
            for value in [epoch, placement, admitted, confirmed] {
                evidence.update(&value.to_be_bytes());
            }
            evidence.update(surface.as_bytes());
            evidence.update(b"\0");
            if let Some(digest) = waiver {
                evidence.update(digest.as_bytes());
            }
            evidence.update(b"\0");
        }
        drop(attempts);
        let digest = evidence.finalize().to_hex().to_string();
        let written = query(
            "INSERT INTO crab_billing_period_sources AS saved
                 (organization, period_start, source, measured_through, active_start, active_end, quantity, evidence_digest)
             VALUES ($1,$2,'delivery',$3,$4,$5,$6,$7)
             ON CONFLICT (organization, period_start, source) DO UPDATE SET evidence_digest = EXCLUDED.evidence_digest
             WHERE (saved.measured_through, saved.active_start, saved.active_end, saved.quantity, saved.evidence_digest) =
                   (EXCLUDED.measured_through, EXCLUDED.active_start, EXCLUDED.active_end, EXCLUDED.quantity, EXCLUDED.evidence_digest)",
        ).bind(window.organization).bind(window.start).bind(window.end).bind(window.active_start)
        .bind(window.active_end).bind(bytes).bind(digest).execute(&self.pool).await?;
        if written.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        Ok(())
    }

    async fn freeze_delivery_period(&self) -> Result<Option<Window>, Error> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await?;
        let window: Option<Window> = query_as(
            "SELECT r.organization, r.period_start, r.period_end, r.active_start, r.active_end,
                    r.audit_digest, r.frozen_at IS NOT NULL AS frozen
             FROM crab_billing_delivery_coverage r JOIN crab_billing_accounts a USING (organization)
             WHERE r.meter_revision = $1 AND a.payment_ready AND a.activated_at IS NOT NULL
               AND r.active_start = GREATEST(a.activated_at, r.period_start)
               AND r.active_end = LEAST(COALESCE(a.cancellation_at, r.period_end), r.period_end)
               AND r.period_end <= EXTRACT(epoch FROM clock_timestamp())
               AND NOT EXISTS (SELECT 1 FROM crab_billing_period_sources s WHERE (s.organization,s.period_start) =
                   (r.organization,r.period_start) AND s.source = 'delivery')
               AND (r.frozen_at IS NOT NULL OR NOT EXISTS (
                   SELECT 1 FROM crab_billing_deliveries d WHERE d.organization = r.organization AND NOT d.export
                    AND ((d.period_start = r.period_start AND (NOT d.terminal OR d.meter_revision IS DISTINCT FROM $1
                                                               OR d.admitted_at >= r.active_end))
                         OR (d.admitted_at < r.active_start AND (NOT d.terminal OR
                             (d.confirmed_bytes > 0 AND d.checkpointed_at > to_timestamp(r.active_start)))))))
             ORDER BY r.period_start, r.organization LIMIT 1 FOR UPDATE OF a, r SKIP LOCKED",
        ).bind(METER_REVISION).fetch_optional(&mut *tx).await?;
        let Some(window) = window else {
            return Ok(None);
        };
        if !window.frozen {
            // Re-read under the payer lock. An old admission between the
            // candidate snapshot and the lock cannot be missed at freeze.
            let incomplete: bool = query_scalar(
                "SELECT EXISTS (SELECT 1 FROM crab_billing_deliveries d WHERE d.organization = $1 AND NOT d.export
                 AND ((d.period_start = $2 AND (NOT d.terminal OR d.meter_revision IS DISTINCT FROM $5
                                                OR d.admitted_at >= $4))
                      OR (d.admitted_at < $3 AND (NOT d.terminal OR
                          (d.confirmed_bytes > 0 AND d.checkpointed_at > to_timestamp($3))))))",
            ).bind(window.organization).bind(window.start).bind(window.active_start).bind(window.active_end)
            .bind(METER_REVISION).fetch_one(&mut *tx).await?;
            if incomplete {
                return Ok(None);
            }
            query("UPDATE crab_billing_accounts SET delivery_frozen_through = GREATEST(delivery_frozen_through, $2)
                   WHERE organization = $1").bind(window.organization).bind(window.end).execute(&mut *tx).await?;
            query(
                "UPDATE crab_billing_delivery_coverage SET frozen_at = clock_timestamp()
                   WHERE organization = $1 AND period_start = $2",
            )
            .bind(window.organization)
            .bind(window.start)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(Some(window))
    }
}
