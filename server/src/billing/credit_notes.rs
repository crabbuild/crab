use crate::cells::billing::settlement;
use serde::Deserialize;

use super::{
    Billing, Error,
    stripe::{Page, valid_id},
};

#[derive(Deserialize)]
pub(super) struct CreditNote {
    pub(super) id: String,
    pub(super) invoice: String,
    customer: String,
    amount: i64,
    created: i64,
    currency: String,
    livemode: bool,
    status: String,
    refunds: Vec<CreditNoteRefund>,
}

#[derive(Deserialize)]
struct CreditNoteRefund {
    refund: String,
    amount_refunded: i64,
}

impl Billing {
    pub(super) async fn refresh_credit_note(&self, id: &str) -> Result<(), Error> {
        let note: CreditNote = self.stripe.get(&format!("credit_notes/{id}")).await?;
        if note.id != id {
            return Err(Error::StripeMismatch);
        }
        self.record_credit_note(&note).await
    }

    pub(super) async fn reconcile_invoice_credits(&self, invoice: &str) -> Result<(), Error> {
        let mut next = format!("credit_notes?invoice={invoice}&limit=50");
        loop {
            let page: Page<CreditNote> = self.stripe.get(&next).await?;
            for note in &page.data {
                if note.invoice != invoice {
                    return Err(Error::StripeMismatch);
                }
                self.record_credit_note(note).await?;
            }
            if !page.has_more {
                return Ok(());
            }
            let last = page.data.last().ok_or(Error::StripeMismatch)?;
            let following = format!(
                "credit_notes?invoice={invoice}&limit=50&starting_after={}",
                last.id
            );
            if next == following {
                return Err(Error::StripeMismatch);
            }
            next = following;
        }
    }

    async fn record_credit_note(&self, note: &CreditNote) -> Result<(), Error> {
        if !valid_id(&note.id, "cn_") || !valid_id(&note.invoice, "in_") {
            return Err(Error::StripeMismatch);
        }
        let Some((_, _, customer, _)) = self
            .read::<settlement::Binding>(note.invoice.clone())
            .await?
        else {
            return Ok(());
        };
        if note.livemode
            || note.customer != customer
            || note.currency != "usd"
            || note.amount <= 0
            || note.created <= 0
            || !matches!(note.status.as_str(), "issued" | "void")
        {
            return Err(Error::StripeMismatch);
        }
        let mut links = Vec::with_capacity(note.refunds.len());
        for refund in &note.refunds {
            if !valid_id(&refund.refund, "re_") || refund.amount_refunded <= 0 {
                return Err(Error::StripeMismatch);
            }
            links.push((refund.refund.clone(), refund.amount_refunded));
        }
        let credit = settlement::Credit {
            note: note.id.clone(),
            invoice: note.invoice.clone(),
            amount: note.amount,
            created: note.created,
            voided: note.status == "void",
            links,
        };
        super::write::<settlement::Note>(&self.cells, credit).await?;
        Ok(())
    }
}
