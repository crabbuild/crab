use crate::cells::billing::{delivery_review as review, usage, webhooks};
use crate::cells::{Address, CellClient, billing::sources};
use serde::{Deserialize, Serialize};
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
        let input = (organization, period.start, approval.audit_digest);
        if !super::write::<review::Approve>(&self.cells, input)
            .await?
            .output
        {
            return Err(Error::Conflict);
        }
        self.delivery_coverage(organization, period.start)
            .await?
            .ok_or(Error::Reconcile)
    }

    pub(crate) async fn delivery_coverage(
        &self,
        organization: Uuid,
        period: i64,
    ) -> Result<Option<Coverage>, Error> {
        let Some(window) = self.read::<review::Lookup>((organization, period)).await? else {
            return Ok(None);
        };
        let certified = window.certified
            && self
                .read::<sources::Lookup>((organization, period, "delivery".into()))
                .await?
                .is_some_and(|(_, _, held)| !held);
        Ok(Some(Coverage {
            period_start: period,
            period_end: window.period_end,
            active_start: window.active_start,
            active_end: window.active_end,
            audit_digest: window.audit_digest,
            certified,
        }))
    }

    pub(super) async fn certify_delivery_period(&self) -> Result<(), Error> {
        certify(&self.cells).await
    }
}

pub(super) async fn certify(cells: &CellClient) -> Result<(), Error> {
    let Some(id) = cells
        .query::<review::Ready>(Address::Billing, None, ())
        .await?
        .output
    else {
        return Ok(());
    };
    let Some(window) = super::write::<review::Freeze>(cells, id).await?.output else {
        return Ok(());
    };
    // Admission has sealed this month and terminal attempts cannot change.
    // Hash the entire ordered input outside the payer lock, in constant memory.
    let mut evidence = blake3::Hasher::new();
    evidence.update(b"crab.billing.delivery.v2\0");
    evidence.update(window.organization.as_bytes());
    for value in [
        window.period_start,
        window.period_end,
        window.active_start,
        window.active_end,
        i64::from(METER_REVISION),
    ] {
        evidence.update(&value.to_be_bytes());
    }
    evidence.update(window.audit_digest.as_bytes());
    let mut bytes = 0_i64;
    let mut cursor = None;
    loop {
        let rows = cells
            .query::<usage::Attempts>(Address::Billing, None, (id.0, id.1, cursor))
            .await?
            .output;
        let last = rows.len() < webhooks::PAGE;
        for row in rows {
            cursor = Some(row.attempt);
            if row.export || row.admitted_at < window.active_start {
                continue;
            }
            if !row.terminal
                || row.meter_revision != Some(METER_REVISION)
                || row.admitted_at >= window.active_end
            {
                return Err(Error::Reconcile);
            }
            let placement = row.source.placement_generation.ok_or(Error::Reconcile)?;
            let surface = row.surface.ok_or(Error::Reconcile)?;
            bytes = bytes
                .checked_add(row.confirmed_bytes)
                .ok_or(Error::InvalidPeriod)?;
            evidence.update(row.attempt.as_bytes());
            evidence.update(row.source.repository.as_bytes());
            for value in [
                row.source.ownership_epoch,
                placement,
                row.admitted_at,
                row.confirmed_bytes,
            ] {
                evidence.update(&value.to_be_bytes());
            }
            evidence.update(surface.as_bytes());
            evidence.update(b"\0");
            if let Some(digest) = row.waiver_digest {
                evidence.update(digest.as_bytes());
            }
            evidence.update(b"\0");
        }
        if last {
            break;
        }
    }
    let digest = evidence.finalize().to_hex().to_string();
    let certificate = sources::Certificate {
        organization: window.organization,
        period_start: window.period_start,
        measured_through: window.period_end,
        active_start: window.active_start,
        active_end: window.active_end,
        quantity: bytes.to_string(),
        evidence_digest: digest,
    };
    super::write::<review::Published>(cells, certificate).await?;
    Ok(())
}
