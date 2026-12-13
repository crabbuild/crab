use serde::Deserialize;
use sqlx_core::query::query;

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
        let customer: Option<String> = sqlx_core::query_scalar::query_scalar(
            "SELECT a.stripe_customer FROM crab_billing_periods p
             JOIN crab_billing_accounts a USING (organization) WHERE p.stripe_invoice = $1",
        )
        .bind(&note.invoice)
        .fetch_optional(&self.pool)
        .await?;
        let Some(customer) = customer else {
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
        let mut transaction = self.pool.begin().await?;
        let saved = query(
            "INSERT INTO crab_billing_credit_notes AS stored
               (stripe_credit_note, stripe_invoice, amount_cents, created_at, voided)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (stripe_credit_note) DO UPDATE SET voided = stored.voided OR EXCLUDED.voided
             WHERE (stored.stripe_invoice, stored.amount_cents, stored.created_at)
                 = (EXCLUDED.stripe_invoice, EXCLUDED.amount_cents, EXCLUDED.created_at)",
        )
        .bind(&note.id)
        .bind(&note.invoice)
        .bind(note.amount)
        .bind(note.created)
        .bind(note.status == "void")
        .execute(&mut *transaction)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        let mut linked = 0i64;
        for refund in &note.refunds {
            if !valid_id(&refund.refund, "re_") || refund.amount_refunded <= 0 {
                return Err(Error::StripeMismatch);
            }
            linked = linked
                .checked_add(refund.amount_refunded)
                .ok_or(Error::StripeMismatch)?;
            let saved = query(
                "INSERT INTO crab_billing_credit_note_refunds AS saved
                   (stripe_credit_note, stripe_refund, amount_cents)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (stripe_credit_note, stripe_refund)
                 DO UPDATE SET amount_cents = EXCLUDED.amount_cents
                 WHERE saved.amount_cents = EXCLUDED.amount_cents",
            )
            .bind(&note.id)
            .bind(&refund.refund)
            .bind(refund.amount_refunded)
            .execute(&mut *transaction)
            .await?;
            if saved.rows_affected() != 1 {
                return Err(Error::Reconcile);
            }
        }
        let saved_count: i64 = sqlx_core::query_scalar::query_scalar(
            "SELECT count(*) FROM crab_billing_credit_note_refunds WHERE stripe_credit_note = $1",
        )
        .bind(&note.id)
        .fetch_one(&mut *transaction)
        .await?;
        if linked > note.amount || saved_count != note.refunds.len() as i64 {
            return Err(Error::Reconcile);
        }
        transaction.commit().await?;
        Ok(())
    }
}
