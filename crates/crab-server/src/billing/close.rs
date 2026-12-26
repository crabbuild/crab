use sqlx_core::row::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Billing, Error, UsageRow, rating::Period};

impl Billing {
    pub(super) async fn seal_ready_period(&self) -> Result<(), Error> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await?;
        // Only certified, independently sourced totals enter rating. Ingress
        // checkpoints and integrity snapshots are deliberately different tables.
        let candidate = sqlx_core::query::query(
            "SELECT r.organization, r.period_start, r.active_start, r.active_end,
                r.quantity::text AS storage, e.quantity::text AS downloads,
                r.evidence_digest AS retention_proof, e.evidence_digest AS delivery_proof,
                r.measured_through AS period_end, a.stripe_customer
             FROM crab_billing_period_sources r JOIN crab_billing_period_sources e
               ON e.organization = r.organization AND e.period_start = r.period_start
             JOIN crab_billing_accounts a ON a.organization = r.organization
             JOIN crab_billing_delivery_coverage d ON (d.organization, d.period_start, d.period_end,
                 d.active_start, d.active_end) = (e.organization, e.period_start, e.measured_through,
                 e.active_start, e.active_end)
             JOIN crab_billing_storage_coverage c ON (c.organization, c.period_start, c.period_end,
                 c.active_start, c.active_end) = (r.organization, r.period_start, r.measured_through,
                 r.active_start, r.active_end)
             WHERE r.source = 'retention' AND e.source = 'delivery'
               AND d.frozen_at IS NOT NULL AND c.certified_at IS NOT NULL
               AND r.quarantined_at IS NULL AND e.quarantined_at IS NULL
               AND r.measured_through = e.measured_through
               AND r.measured_through <= EXTRACT(epoch FROM statement_timestamp())
               AND r.active_start = e.active_start AND r.active_end = e.active_end
               AND a.activated_at IS NOT NULL AND a.payment_ready
               AND r.active_start = GREATEST(r.period_start, a.activated_at)
               AND r.active_end = LEAST(r.measured_through, COALESCE(a.cancellation_at, r.measured_through))
               AND NOT EXISTS (SELECT 1 FROM crab_billing_periods p
                   WHERE p.organization = r.organization AND p.period_start = r.period_start
                   AND p.coverage_digest IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM crab_billing_deliveries d
                   WHERE d.organization = r.organization AND d.period_start = r.period_start
                   AND NOT d.export AND NOT d.terminal)
             ORDER BY r.period_start, r.organization
             LIMIT 1 FOR UPDATE OF a, r, e SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = candidate else {
            return Ok(());
        };
        let organization = row.try_get::<Uuid, _>("organization")?;
        let start = row.try_get::<i64, _>("period_start")?;
        let end = row.try_get::<i64, _>("period_end")?;
        let active_start = row.try_get::<i64, _>("active_start")?;
        let active_end = row.try_get::<i64, _>("active_end")?;
        let timestamp =
            OffsetDateTime::from_unix_timestamp(start).map_err(|_| Error::InvalidPeriod)?;
        let period = Period::at(timestamp)?;
        if (period.start, period.end) != (start, end) {
            return Err(Error::InvalidPeriod);
        }
        let storage = row.try_get::<String, _>("storage")?;
        let stored_bytes: i128 = storage.parse().map_err(|_| Error::InvalidPeriod)?;
        let downloads = row
            .try_get::<String, _>("downloads")?
            .parse::<i64>()
            .map_err(|_| Error::InvalidPeriod)?;
        super::rating::rate(period, active_start, active_end, stored_bytes, downloads)?;

        // Read again after locking the payer. An admission that committed
        // during candidate selection may be absent from the first snapshot.
        let (measured_downloads, deliveries_terminal): (String, bool) =
            sqlx_core::query_as::query_as(
                "SELECT COALESCE(SUM(confirmed_bytes) FILTER (
                       WHERE terminal AND admitted_at >= $3 AND admitted_at < $4), 0)::text,
                    COALESCE(BOOL_AND(terminal), true)
               FROM crab_billing_deliveries
              WHERE organization = $1 AND period_start = $2 AND NOT export",
            )
            .bind(organization)
            .bind(start)
            .bind(active_start)
            .bind(active_end)
            .fetch_one(&mut *tx)
            .await?;
        if !deliveries_terminal {
            return Ok(());
        }

        // The retention certificate is checked against the union of physical
        // lifetimes. A shared object counts once within its actual placement.
        let (measured_storage, sizes_match) =
            retained_total(&mut tx, organization, active_start, active_end).await?;
        if !sizes_match
            || measured_storage.parse::<i128>() != Ok(stored_bytes)
            || measured_downloads.parse::<i64>() != Ok(downloads)
        {
            sqlx_core::query::query(
                "UPDATE crab_billing_period_sources SET quarantined_at = NOW()
                  WHERE organization = $1 AND period_start = $2",
            )
            .bind(organization)
            .bind(start)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Err(Error::Reconcile);
        }
        let retention_proof = row.try_get::<String, _>("retention_proof")?;
        let delivery_proof = row.try_get::<String, _>("delivery_proof")?;
        let mut evidence = blake3::Hasher::new();
        evidence.update(b"crab.billing.period.v1\0");
        evidence.update(organization.as_bytes());
        for field in [start, end, active_start, active_end, downloads] {
            evidence.update(&field.to_be_bytes());
        }
        evidence.update(&stored_bytes.to_be_bytes());
        evidence.update(retention_proof.as_bytes());
        evidence.update(delivery_proof.as_bytes());
        let digest = evidence.finalize().to_hex().to_string();
        let updated = sqlx_core::query::query(
            "INSERT INTO crab_billing_periods
              (organization, period_start, period_end, active_start, active_end, stored_byte_seconds,
               downloaded_bytes, measured_through, coverage_digest)
             VALUES ($1, $2, $3, $4, $5, $6::text::numeric, $7, $3, $8)
             ON CONFLICT (organization, period_start) DO UPDATE SET
               period_end = EXCLUDED.period_end, active_start = EXCLUDED.active_start,
               active_end = EXCLUDED.active_end, stored_byte_seconds = EXCLUDED.stored_byte_seconds,
               downloaded_bytes = EXCLUDED.downloaded_bytes, measured_through = EXCLUDED.measured_through,
               coverage_digest = EXCLUDED.coverage_digest WHERE crab_billing_periods.coverage_digest IS NULL",
        )
        .bind(organization).bind(start).bind(end).bind(active_start).bind(active_end)
        .bind(&storage).bind(downloads).bind(&digest).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        // Publish only after Cellar accepts the certified evidence. If the
        // SQL commit is lost, the next close must reproduce the same seal.
        let usage = UsageRow {
            period_start: start,
            period_end: end,
            active_start,
            active_end,
            stored_byte_seconds: storage,
            downloaded_bytes: downloads,
            measured_through: end,
        };
        let customer = row.try_get::<String, _>("stripe_customer")?;
        super::write::<crate::cells::billing::payments::Seal>(
            &self.cells,
            (organization, customer, digest, usage),
        )
        .await?
        .output
        .ok_or(Error::Reconcile)?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) async fn retained_total(
    tx: &mut sqlx_postgres::PgConnection,
    organization: Uuid,
    start: i64,
    end: i64,
) -> Result<(String, bool), Error> {
    Ok(sqlx_core::query_as::query_as(
        "WITH objects AS (
            SELECT range_agg(int8range(GREATEST(retained_from, $2),
                       LEAST(COALESCE(retained_until, $3), $3), '[)')) AS lifetime,
                   MIN(encoded_bytes) AS bytes,
                   MIN(encoded_bytes) = MAX(encoded_bytes) AND MIN(source_digest) = MAX(source_digest) AS consistent
            FROM crab_billing_retained_objects
            WHERE organization = $1 AND retained_from < $3
              AND (retained_until IS NULL OR retained_until > $2)
            GROUP BY placement, object_digest
         ) SELECT COALESCE(SUM((upper(segment) - lower(segment))::numeric * bytes), 0)::text,
             COALESCE(BOOL_AND(consistent), true)
           FROM objects CROSS JOIN LATERAL unnest(lifetime) AS segment",
    ).bind(organization).bind(start).bind(end).fetch_one(tx).await?)
}
