use super::{Billing, Error, UsageRow, collection::Close, rating::Period};
use crate::cells::{
    Address, CellClient,
    billing::{
        payments,
        sources::{self, State},
        usage::Measure,
    },
};
use uuid::Uuid;

impl Billing {
    pub(super) async fn seal_ready_period(&self) -> Result<(), Error> {
        let Some(close) = seal(&self.cells).await? else {
            return Ok(());
        };
        super::write::<sources::Finish>(
            &self.cells,
            (
                close.organization,
                close.usage.period_start,
                State::Projected,
            ),
        )
        .await?;
        Ok(())
    }
}

pub(super) async fn seal(cells: &CellClient) -> Result<Option<Close>, Error> {
    let Some(pair) = cells
        .query::<sources::Ready>(Address::Billing, None, ())
        .await?
        .output
    else {
        return Ok(None);
    };
    let sources::Certificate {
        organization,
        period_start: start,
        measured_through: end,
        active_start,
        active_end,
        quantity: storage,
        evidence_digest: retention_proof,
    } = pair.retention;
    let downloads = pair.downloads;
    let delivery_proof = pair.delivery_proof;
    let stored_bytes = storage.parse::<i128>().map_err(|_| Error::InvalidPeriod)?;
    super::rating::rate(
        Period { start, end },
        active_start,
        active_end,
        stored_bytes,
        downloads,
    )?;
    let input = (organization, start, active_start, active_end);
    let measured = cells
        .query::<Measure>(Address::Billing, None, input)
        .await?
        .output;
    let (measured_storage, sizes_match) =
        retained_total(cells, organization, active_start, active_end, None).await?;
    if !sizes_match
        || measured.open
        || measured.incomplete
        || measured_storage.parse::<i128>() != Ok(stored_bytes)
        || measured.download.as_deref().unwrap_or("0").parse::<i64>() != Ok(downloads)
    {
        super::write::<sources::Finish>(cells, (organization, start, State::Quarantine)).await?;
        return Err(Error::Reconcile);
    }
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
    let usage = UsageRow {
        period_start: start,
        period_end: end,
        active_start,
        active_end,
        stored_byte_seconds: storage,
        downloaded_bytes: downloads,
        measured_through: end,
    };
    let input = (organization, pair.customer.clone(), digest.clone(), usage);
    let usage = super::write::<payments::Seal>(cells, input)
        .await?
        .output
        .ok_or(Error::Reconcile)?;
    Ok(Some(Close {
        organization,
        stripe_customer: pair.customer,
        stripe_invoice: None,
        coverage_digest: digest,
        usage,
    }))
}

// Read in physical object order. Carry the union frontier across pages so
// overlapping references, even in different repositories, count only once.
pub(super) async fn retained_total(
    cells: &crate::cells::CellClient,
    organization: Uuid,
    start: i64,
    end: i64,
    writer: Option<Uuid>,
) -> Result<(String, bool), Error> {
    use crate::cells::{
        Address,
        billing::{
            retention::{Cursor, Intervals},
            webhooks::PAGE,
        },
    };
    let mut cursor = Cursor::default();
    let mut through = start;
    let mut identity = None;
    let mut total = 0_i128;
    loop {
        let input = (organization, start, end, writer, cursor.clone());
        let rows = cells
            .query::<Intervals>(Address::Billing, None, input)
            .await?
            .output;
        let last = rows.len() < PAGE;
        for row in rows {
            if row.cursor.placement != cursor.placement || row.cursor.object != cursor.object {
                through = start;
                identity = Some((row.bytes, row.source));
            } else if identity
                .as_ref()
                .is_none_or(|(bytes, source)| *bytes != row.bytes || *source != row.source)
            {
                return Ok((total.to_string(), false));
            }
            let since = through.max(row.cursor.start);
            if row.end > since {
                let seconds = i128::from(row.end) - i128::from(since);
                total = total
                    .checked_add(seconds * i128::from(row.bytes))
                    .ok_or(Error::InvalidPeriod)?;
                through = row.end;
            }
            cursor = row.cursor;
        }
        if last {
            return Ok((total.to_string(), true));
        }
    }
}
