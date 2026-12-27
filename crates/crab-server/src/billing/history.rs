use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use sqlx_core::{from_row::FromRow, row::Row};
use sqlx_postgres::PgRow;
use uuid::Uuid;

use super::{Billing, BillingInvoice, Error, GIB, quantity, rating::Period};

pub(super) const PAGE: usize = 50;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub(crate) enum BillingCloseStatus {
    VerifyingUsage,
    UsageReview,
    AwaitingInvoice,
    ReconcilingInvoice,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingPendingPeriod {
    period_start: i64,
    period_end: i64,
    status: BillingCloseStatus,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingRepositoryUsage {
    pub(super) repository: Uuid,
    name: Option<String>,
    pub(super) downloaded_gib: Option<String>,
    export_download_gib: Option<String>,
    native_git_gib: Option<String>,
    native_xet_gib: Option<String>,
    pub(super) native_lfs_gib: Option<String>,
    storage_observed_at: Option<i64>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingRepositoryUsagePage {
    pub period_start: i64,
    pub period_end: i64,
    pub items: Vec<BillingRepositoryUsage>,
    pub next: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingInvoicePage {
    pub items: Vec<BillingInvoice>,
    pub next: Option<String>,
}

impl Billing {
    pub(super) async fn pending_period(
        &self,
        organization: Uuid,
        current_start: i64,
    ) -> Result<Option<BillingPendingPeriod>, Error> {
        // An unsealed month may have no ledger row at all. Start with the
        // payer's UTC service calendar so a later invoice cannot hide a gap.
        let row: Option<(i64, i64, bool, bool, bool)> = sqlx_core::query_as::query_as(
            "WITH months AS (
                SELECT a.organization,
                       extract(epoch FROM m.start_at)::bigint AS period_start,
                       extract(epoch FROM m.start_at + interval '1 month')::bigint AS period_end
                FROM crab_billing_accounts a
                CROSS JOIN LATERAL generate_series(
                    date_trunc('month', to_timestamp(a.activated_at) AT TIME ZONE 'UTC'),
                    to_timestamp(LEAST(a.cancellation_at, $2::bigint) - 1) AT TIME ZONE 'UTC',
                    interval '1 month'
                ) m(start_at)
                WHERE a.organization=$1 AND a.payment_ready
                  AND a.activated_at < LEAST(a.cancellation_at, $2::bigint)
            )
            SELECT m.period_start, m.period_end, p.coverage_digest IS NOT NULL,
                   EXISTS (SELECT 1 FROM crab_billing_period_sources s
                           WHERE (s.organization,s.period_start)=(m.organization,m.period_start)
                             AND s.quarantined_at IS NOT NULL),
                   p.stripe_invoice IS NOT NULL
            FROM months m LEFT JOIN crab_billing_periods p USING (organization,period_start)
            WHERE p.invoice_status IS NULL ORDER BY m.period_start LIMIT 1",
        )
        .bind(organization)
        .bind(current_start)
        .fetch_optional(&self.pool)
        .await?;
        let Some((period_start, period_end, sealed, quarantined, issued)) = row else {
            return Ok(None);
        };
        let started = issued
            || (sealed
                && !quarantined
                && !self
                    .cells
                    .query::<crate::cells::billing::payments::Attempts>(
                        crate::cells::Address::Billing,
                        None,
                        (organization, period_start),
                    )
                    .await?
                    .output
                    .is_empty());
        let status = match (sealed, quarantined, started) {
            (_, true, _) => BillingCloseStatus::UsageReview,
            (false, _, _) => BillingCloseStatus::VerifyingUsage,
            (true, _, false) => BillingCloseStatus::AwaitingInvoice,
            (true, _, true) => BillingCloseStatus::ReconcilingInvoice,
        };
        Ok(Some(BillingPendingPeriod {
            period_start,
            period_end,
            status,
        }))
    }

    pub(super) async fn invoice_history(
        &self,
        organization: Uuid,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<BillingInvoice>, Error> {
        Ok(sqlx_core::query_as::query_as(
            "SELECT p.period_start, p.period_end, p.invoice_status AS status,
                    p.invoice_total_cents AS total_cents, p.next_payment_at, p.payment_issue,
                    COALESCE((SELECT SUM(n.amount_cents) FROM crab_billing_credit_notes n
                              WHERE n.stripe_invoice = p.stripe_invoice AND NOT n.voided), 0)::bigint
                    AS credited_cents,
                    COALESCE((SELECT SUM(GREATEST(r.amount_cents - COALESCE((
                          SELECT SUM(l.amount_cents) FROM crab_billing_credit_note_refunds l
                          JOIN crab_billing_credit_notes n USING (stripe_credit_note)
                          WHERE l.stripe_refund = r.stripe_adjustment
                            AND n.stripe_invoice = p.stripe_invoice AND NOT n.voided
                        ), 0), 0)) FROM crab_billing_payment_adjustments r
                        WHERE r.stripe_invoice = p.stripe_invoice AND r.kind = 'refund'
                          AND r.status = 'succeeded'), 0)::bigint AS standalone_refund_cents,
                    dispute.status AS dispute_status, dispute.amount_cents AS disputed_cents
             FROM crab_billing_periods p
             LEFT JOIN LATERAL (
                 SELECT d.status, d.amount_cents FROM crab_billing_payment_adjustments d
                 WHERE d.stripe_invoice = p.stripe_invoice AND d.kind = 'dispute'
                 ORDER BY (d.status IN ('won', 'lost', 'warning_closed', 'prevented')),
                          d.created_at DESC, d.stripe_adjustment DESC LIMIT 1
             ) dispute ON true
             WHERE p.organization = $1
                AND p.invoice_status IN ('open', 'paid', 'void', 'uncollectible')
                AND ($2::bigint IS NULL OR p.period_start < $2)
             ORDER BY p.period_start DESC LIMIT $3",
        )
        .bind(organization)
        .bind(before)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?)
    }

    pub(super) async fn repository_usage(
        &self,
        organization: Uuid,
        period: Period,
        after: Option<Uuid>,
    ) -> Result<Vec<BillingRepositoryUsage>, Error> {
        // Select the bounded repository page before aggregating attempts. The
        // latest retained footprint remains a timestamped shadow sample.
        let rows = sqlx_core::query_as::query_as::<_, RepositoryUsageRow>(
            "WITH selected AS (
                SELECT repository FROM crab_billing_deliveries
                  WHERE organization = $1 AND period_start = $2
                    AND ($3::uuid IS NULL OR repository > $3)
                UNION
                SELECT repository FROM crab_billing_native_storage
                  WHERE organization = $1 AND period_start = $2
                    AND ($3::uuid IS NULL OR repository > $3)
                ORDER BY repository LIMIT $4
             ) SELECT selected.repository, COALESCE(sample.repository_name, latest.repository_name) AS name,
                 downloads.bytes, downloads.export_bytes,
                 sample.git_bytes, sample.xet_bytes, sample.lfs_bytes,
                 sample.observed_at FROM selected
             LEFT JOIN LATERAL (
                SELECT (SUM(confirmed_bytes) FILTER (WHERE NOT export))::text AS bytes,
                       (SUM(confirmed_bytes) FILTER (WHERE export))::text AS export_bytes
                FROM crab_billing_deliveries WHERE organization = $1 AND period_start = $2
                  AND repository = selected.repository
             ) downloads ON true
             LEFT JOIN LATERAL (
                SELECT repository_name FROM crab_billing_deliveries
                WHERE organization = $1 AND period_start = $2
                  AND repository = selected.repository AND repository_name IS NOT NULL
                ORDER BY attempt DESC LIMIT 1
             ) latest ON true
             LEFT JOIN LATERAL (
                SELECT repository_name, git_bytes, xet_bytes, lfs_bytes, observed_at
                FROM crab_billing_native_storage WHERE organization = $1
                  AND repository = selected.repository AND period_start = $2
                ORDER BY ownership_epoch DESC, placement_generation DESC, observed_at DESC LIMIT 1
             ) sample ON true
             ORDER BY selected.repository",
        )
        .bind(organization)
        .bind(period.start)
        .bind(after)
        .bind((PAGE + 1) as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(RepositoryUsageRow::summarize)
            .collect()
    }
}

pub(super) struct Cursor(blake3::Hasher);

impl Cursor {
    pub(super) fn new(key: &[u8; 32], organization: Uuid, period: Option<i64>) -> Self {
        let mut mac = blake3::Hasher::new_keyed(key);
        mac.update(b"crab.billing.history.v1\0");
        mac.update(organization.as_bytes());
        if let Some(period) = period {
            mac.update(&period.to_be_bytes());
        }
        Self(mac)
    }

    pub(super) fn encode(&self, position: &[u8]) -> String {
        let mut mac = self.0.clone();
        mac.update(position);
        URL_SAFE_NO_PAD.encode([position, mac.finalize().as_bytes()].concat())
    }

    pub(super) fn decode<const N: usize>(&self, value: &str) -> Option<[u8; N]> {
        if value.len() > 80 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
        let (position, signature) = bytes.split_at_checked(N)?;
        let mut mac = self.0.clone();
        mac.update(position);
        if mac.finalize() != *signature {
            return None;
        }
        position.try_into().ok()
    }
}

#[cfg(test)]
#[test]
fn usage_cursor_is_bound_to_organization_and_period() {
    let key = [51; 32];
    let organization = Uuid::now_v7();
    let repository = *Uuid::now_v7().as_bytes();
    let cursor = Cursor::new(&key, organization, Some(10));
    let token = cursor.encode(&repository);
    assert_eq!(cursor.decode(&token), Some(repository));
    assert_eq!(
        Cursor::new(&key, organization, Some(11)).decode::<16>(&token),
        None
    );
    assert_eq!(
        Cursor::new(&key, Uuid::now_v7(), Some(10)).decode::<16>(&token),
        None
    );
}

struct RepositoryUsageRow {
    repository: Uuid,
    name: Option<String>,
    bytes: Option<String>,
    export_bytes: Option<String>,
    git_bytes: Option<i64>,
    xet_bytes: Option<i64>,
    lfs_bytes: Option<i64>,
    observed_at: Option<i64>,
}

impl RepositoryUsageRow {
    fn summarize(self) -> Result<BillingRepositoryUsage, Error> {
        let gib = |value: Option<i64>| {
            value
                .map(|value| quantity(i128::from(value), GIB))
                .transpose()
        };
        let downloads = |bytes: Option<String>| {
            bytes
                .map(|bytes| quantity(bytes.parse().map_err(|_| Error::InvalidPeriod)?, GIB))
                .transpose()
        };
        Ok(BillingRepositoryUsage {
            repository: self.repository,
            name: self.name,
            downloaded_gib: downloads(self.bytes)?,
            export_download_gib: downloads(self.export_bytes)?,
            native_git_gib: gib(self.git_bytes)?,
            native_xet_gib: gib(self.xet_bytes)?,
            native_lfs_gib: gib(self.lfs_bytes)?,
            storage_observed_at: self.observed_at,
        })
    }
}

impl FromRow<'_, PgRow> for RepositoryUsageRow {
    fn from_row(row: &PgRow) -> Result<Self, sqlx_core::error::Error> {
        Ok(Self {
            repository: row.try_get("repository")?,
            name: row.try_get("name")?,
            bytes: row.try_get("bytes")?,
            export_bytes: row.try_get("export_bytes")?,
            git_bytes: row.try_get("git_bytes")?,
            xet_bytes: row.try_get("xet_bytes")?,
            lfs_bytes: row.try_get("lfs_bytes")?,
            observed_at: row.try_get("observed_at")?,
        })
    }
}
