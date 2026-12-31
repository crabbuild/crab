use crate::cells::billing::usage::{History, RepositoryUsageRow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use uuid::Uuid;

use super::{Billing, BillingInvoice, Error, GIB, quantity, rating::Period};

pub(crate) const PAGE: usize = 50;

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
        let Some((period_start, period_end, sealed, quarantined, started)) = self
            .read::<crate::cells::billing::collection::Pending>((organization, current_start))
            .await?
        else {
            return Ok(None);
        };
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
        self.read::<crate::cells::billing::settlement::History>((
            organization,
            before,
            limit as i64,
        ))
        .await
    }

    pub(super) async fn repository_usage(
        &self,
        organization: Uuid,
        period: Period,
        after: Option<Uuid>,
    ) -> Result<Vec<BillingRepositoryUsage>, Error> {
        // Select the bounded repository page before aggregating attempts. The
        // latest retained footprint remains a timestamped shadow sample.
        let rows = self
            .read::<History>((organization, period.start, after))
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
