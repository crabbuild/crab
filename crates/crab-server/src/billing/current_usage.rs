use serde::Serialize;
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use uuid::Uuid;

use crate::server::Server;

use super::{
    Account, Billing, Error,
    assets::matches_placement,
    delivery::METER_REVISION,
    quantity,
    rating::{self, GIB, Period},
};

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct BillingCurrentUsage {
    period_start: i64,
    period_end: i64,
    observed_through: i64,
    download_observed_at: Option<i64>,
    download_gib: Option<String>,
    remaining_download_gib: Option<String>,
    storage_gib_months: Option<String>,
    remaining_storage_gib_months: Option<String>,
    estimate_cents: Option<i64>,
}

impl Billing {
    pub(super) async fn current_usage(
        &self,
        server: &Server,
        organization: Uuid,
        period: Period,
        timestamp: i64,
        account: Option<&Account>,
    ) -> Result<(Option<BillingCurrentUsage>, Option<String>), Error> {
        let window = account
            .and_then(|account| {
                account
                    .activated_at
                    .map(|start| (start, account.cancellation_at))
            })
            .map(|(start, end)| {
                (
                    period.start.max(start),
                    period.end.min(end.unwrap_or(period.end)),
                )
            });
        let (start, end) = window.unwrap_or((period.end, period.end));
        let (download, export, observed, incomplete): (Option<String>, Option<String>, Option<i64>, bool) = query_as(
            "SELECT (SUM(confirmed_bytes) FILTER (WHERE NOT export AND admitted_at >= $3 AND admitted_at < $4))::text,
                    (SUM(confirmed_bytes) FILTER (WHERE export))::text,
                    floor(EXTRACT(epoch FROM MAX(checkpointed_at) FILTER (WHERE NOT export AND admitted_at >= $3 AND admitted_at < $4)))::bigint,
                    COALESCE(BOOL_OR(
                        CASE WHEN admitted_at < $3 THEN NOT terminal OR
                             (confirmed_bytes > 0 AND checkpointed_at > to_timestamp($3))
                        ELSE incomplete OR meter_revision IS DISTINCT FROM $5 OR admitted_at >= $4 END
                    ) FILTER (WHERE NOT export),false)
             FROM crab_billing_deliveries WHERE organization=$1 AND (period_start=$2 OR
                  (period_start<$2 AND NOT export AND admitted_at<$3 AND checkpointed_at>to_timestamp($3)))",
        ).bind(organization).bind(period.start).bind(start).bind(end).bind(METER_REVISION)
          .fetch_one(&self.pool).await?;
        let export = export
            .as_deref()
            .map(parse_quantity)
            .transpose()?
            .map(|bytes| quantity(bytes, GIB))
            .transpose()?;
        let through = timestamp.min(end);
        if through <= start {
            return Ok((None, export));
        }
        let download = download.as_deref().map(parse_quantity).transpose()?;
        let rated_download = if incomplete {
            None
        } else {
            Some(i64::try_from(download.unwrap_or(0)).map_err(|_| Error::InvalidPeriod)?)
        };
        let stored = self
            .provisional_storage(server, organization, start, through)
            .await?;
        let full = i128::from(period.end) - i128::from(period.start);
        let full_units = GIB * full;
        let (included_storage, included_download) =
            rating::included(i128::from(end) - i128::from(start));
        let estimate = stored
            .zip(rated_download)
            .map(|(stored, download)| rating::rate(period, start, end, stored, download)?.total())
            .transpose()?;
        Ok((
            Some(BillingCurrentUsage {
                period_start: period.start,
                period_end: period.end,
                observed_through: through,
                download_observed_at: observed,
                download_gib: download
                    .or(rated_download.map(i128::from))
                    .map(|bytes| quantity(bytes, GIB))
                    .transpose()?,
                remaining_download_gib: rated_download
                    .map(|bytes| {
                        quantity(
                            (included_download - i128::from(bytes) * full).max(0),
                            full_units,
                        )
                    })
                    .transpose()?,
                storage_gib_months: stored
                    .map(|seconds| quantity(seconds, full_units))
                    .transpose()?,
                remaining_storage_gib_months: stored
                    .map(|seconds| quantity((included_storage - seconds).max(0), full_units))
                    .transpose()?,
                estimate_cents: estimate,
            }),
            export,
        ))
    }

    async fn provisional_storage(
        &self,
        server: &Server,
        organization: Uuid,
        start: i64,
        through: i64,
    ) -> Result<Option<i128>, Error> {
        let Some(catalog) = server.catalog() else {
            return Ok(None);
        };
        let (snapshot, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        let head = serde_json::to_string(&snapshot.organization_audit_start(organization))
            .map_err(Error::LifecycleEncoding)?;
        let mut ids = Vec::new();
        let mut epochs = Vec::new();
        let mut placements = Vec::new();
        let mut prefixes = Vec::new();
        for record in snapshot
            .repositories
            .iter()
            .filter(|record| record.organization_id() == Some(organization))
        {
            let Some(repository) = server.repositories.by_id(record.id) else {
                return Ok(None);
            };
            if record.visibility.value.is_public()
                || !matches_placement(&catalog, record, &repository)
            {
                return Ok(None);
            }
            ids.push(record.id);
            epochs.push(i64::from(record.ownership_epoch));
            placements
                .push(i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?);
            prefixes.push(repository.layout.repo_prefix().to_owned());
        }
        let mut tx = self.pool.begin_with("BEGIN READ ONLY").await?;
        query("SET LOCAL statement_timeout = '2s'")
            .execute(&mut *tx)
            .await?;
        let total = query_scalar::<_, Option<String>>(include_str!("current_storage.sql"))
            .bind(organization)
            .bind(start)
            .bind(through)
            .bind(&catalog.root().provider_namespace)
            .bind(&ids)
            .bind(&epochs)
            .bind(&placements)
            .bind(&prefixes)
            .bind(head)
            .fetch_one(&mut *tx)
            .await;
        match total {
            Ok(total) => {
                tx.commit().await?;
                total.as_deref().map(parse_quantity).transpose()
            }
            // Keep issued invoices available when a large provisional read times out.
            Err(sqlx_core::error::Error::Database(error))
                if error.code().as_deref() == Some("57014") =>
            {
                tx.rollback().await?;
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn parse_quantity(value: &str) -> Result<i128, Error> {
    value.parse().map_err(|_| Error::InvalidPeriod)
}
