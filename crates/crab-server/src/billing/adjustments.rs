use serde::Deserialize;
use sqlx_core::{query::query, query_as::query_as};
use sqlx_postgres::PgConnection;
use uuid::Uuid;

use super::{
    Billing, Error,
    invoicing::{intent, verify_invoice},
    stripe::{Id, Invoice, Page, valid_id},
};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Refund,
    Dispute,
}

impl Kind {
    pub(super) fn from_event(event: &str) -> Option<Self> {
        match event {
            "refund.created" | "refund.updated" | "refund.failed" | "charge.refund.updated" => {
                Some(Self::Refund)
            }
            "charge.dispute.created"
            | "charge.dispute.updated"
            | "charge.dispute.closed"
            | "charge.dispute.funds_withdrawn"
            | "charge.dispute.funds_reinstated" => Some(Self::Dispute),
            _ => None,
        }
    }

    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Refund => "re_",
            Self::Dispute => "du_",
        }
    }

    fn object(self) -> &'static str {
        match self {
            Self::Refund => "refund",
            Self::Dispute => "dispute",
        }
    }

    fn resource(self) -> &'static str {
        match self {
            Self::Refund => "refunds",
            Self::Dispute => "disputes",
        }
    }

    fn accepts_status(self, status: &str) -> bool {
        match self {
            Self::Refund => matches!(
                status,
                "pending" | "requires_action" | "succeeded" | "failed" | "canceled"
            ),
            Self::Dispute => matches!(
                status,
                "warning_needs_response"
                    | "warning_under_review"
                    | "warning_closed"
                    | "needs_response"
                    | "under_review"
                    | "won"
                    | "lost"
                    | "prevented"
                    | "appeal_needs_response"
                    | "appeal_under_review"
            ),
        }
    }
}

#[derive(Deserialize)]
struct Adjustment {
    id: String,
    object: String,
    charge: Option<String>,
    payment_intent: Option<String>,
    amount: i64,
    currency: String,
    created: i64,
    livemode: Option<bool>,
    status: String,
    #[serde(default)]
    balance_transactions: Vec<BalanceTransaction>,
}

#[derive(Deserialize)]
struct BalanceTransaction {
    id: String,
    currency: String,
    amount: i64,
    fee: i64,
    net: i64,
}

#[derive(Deserialize)]
struct Charge {
    id: String,
    customer: Option<String>,
    payment_intent: Option<String>,
    amount_captured: i64,
    currency: String,
    livemode: bool,
    paid: bool,
}

#[derive(Deserialize)]
struct InvoicePayment {
    id: String,
    invoice: String,
    amount_paid: i64,
    currency: String,
    livemode: bool,
    status: String,
    payment: Payment,
}

#[derive(Deserialize)]
struct Payment {
    #[serde(rename = "type")]
    kind: String,
    payment_intent: Option<String>,
}

impl InvoicePayment {
    fn intent(&self) -> Result<Option<&str>, Error> {
        if !valid_id(&self.id, "inpay_")
            || !valid_id(&self.invoice, "in_")
            || self.amount_paid < 0
            || self.currency != "usd"
            || self.livemode
            || self.status != "paid"
        {
            return Err(Error::StripeMismatch);
        }
        if self.payment.kind != "payment_intent" || self.amount_paid == 0 {
            return Ok(None);
        }
        self.payment
            .payment_intent
            .as_deref()
            .filter(|id| valid_id(id, "pi_"))
            .map(Some)
            .ok_or(Error::StripeMismatch)
    }
}

impl Billing {
    pub(super) async fn refresh_adjustment(
        &self,
        kind: Kind,
        id: &str,
        expected_invoice: Option<&str>,
    ) -> Result<(), Error> {
        if !valid_id(id, kind.prefix()) {
            return Err(Error::StripeMismatch);
        }
        let mut tx = self.pool.begin().await?;
        // Webhooks and polling can observe the same update concurrently. Read
        // Stripe only after taking the lock so an older snapshot cannot win.
        query("SELECT pg_advisory_xact_lock(hashtextextended('crab-billing-adjustment:' || $1::text, 0))")
            .bind(id).execute(&mut *tx).await?;
        let adjustment: Adjustment = self
            .stripe
            .get(&format!("{}/{id}", kind.resource()))
            .await?;
        if adjustment.id != id
            || adjustment.object != kind.object()
            || adjustment.livemode == Some(true)
        {
            return Err(Error::StripeMismatch);
        }
        let Some(payment) = self
            .adjustment_invoice(&mut tx, &adjustment, expected_invoice)
            .await?
        else {
            return Ok(());
        };
        if adjustment.amount <= 0
            || adjustment.amount > payment.amount_paid
            || adjustment.created <= 0
            || adjustment.currency != "usd"
            || !kind.accepts_status(&adjustment.status)
        {
            return Err(Error::StripeMismatch);
        }
        if matches!(kind, Kind::Refund) {
            // Load any credit note links before publishing a standalone refund.
            self.reconcile_invoice_credits(&payment.invoice).await?;
        }
        let saved = query(
            "INSERT INTO crab_billing_payment_adjustments AS saved
                (stripe_adjustment, stripe_invoice, stripe_invoice_payment, stripe_charge,
                 kind, amount_cents, created_at, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (stripe_adjustment) DO UPDATE SET status = EXCLUDED.status
             WHERE (saved.stripe_invoice, saved.stripe_invoice_payment, saved.stripe_charge,
                    saved.kind, saved.amount_cents, saved.created_at)
                 = (EXCLUDED.stripe_invoice, EXCLUDED.stripe_invoice_payment, EXCLUDED.stripe_charge,
                    EXCLUDED.kind, EXCLUDED.amount_cents, EXCLUDED.created_at)",
        )
        .bind(id).bind(&payment.invoice).bind(&payment.id).bind(&adjustment.charge)
        .bind(kind.object()).bind(adjustment.amount).bind(adjustment.created).bind(&adjustment.status)
        .execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        if matches!(kind, Kind::Dispute) {
            record_balance_transactions(&mut tx, id, &adjustment.balance_transactions).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn adjustment_invoice(
        &self,
        tx: &mut PgConnection,
        adjustment: &Adjustment,
        expected_invoice: Option<&str>,
    ) -> Result<Option<InvoicePayment>, Error> {
        let charge = match adjustment.charge.as_deref() {
            Some(id) if valid_id(id, "ch_") || valid_id(id, "py_") => {
                let charge: Charge = self.stripe.get(&format!("charges/{id}")).await?;
                if charge.id != id || charge.livemode {
                    return Err(Error::StripeMismatch);
                }
                Some(charge)
            }
            Some(_) => return Err(Error::StripeMismatch),
            None => None,
        };
        let Some(payment_intent) = charge
            .as_ref()
            .and_then(|charge| charge.payment_intent.as_deref())
            .or(adjustment.payment_intent.as_deref())
        else {
            return if expected_invoice.is_none() {
                Ok(None)
            } else {
                Err(Error::Reconcile)
            };
        };
        if !valid_id(payment_intent, "pi_")
            || adjustment
                .payment_intent
                .as_deref()
                .is_some_and(|id| id != payment_intent)
        {
            return Err(Error::StripeMismatch);
        }
        let page: Page<InvoicePayment> = self.stripe.get(&format!(
            "invoice_payments?payment[type]=payment_intent&payment[payment_intent]={payment_intent}&status=paid&limit=2"
        )).await?;
        let [payment] = page.data.as_slice() else {
            // Unrelated merchant activity need not enter the Crab ledger.
            if page.data.is_empty() && !page.has_more && expected_invoice.is_none() {
                return Ok(None);
            }
            return Err(Error::Reconcile);
        };
        if page.has_more
            || payment.intent()? != Some(payment_intent)
            || expected_invoice.is_some_and(|expected| expected != payment.invoice)
        {
            return Err(Error::Reconcile);
        }
        let binding: Option<(Uuid, i64, String, i64)> = query_as(
            "SELECT p.organization, p.period_start, a.stripe_customer, p.invoice_total_cents
             FROM crab_billing_periods p JOIN crab_billing_accounts a USING (organization)
             WHERE p.stripe_invoice = $1",
        )
        .bind(&payment.invoice)
        .fetch_optional(tx)
        .await?;
        let Some((organization, start, customer, total)) = binding else {
            return Ok(None);
        };
        let Some(charge) = charge.as_ref() else {
            return Err(Error::Reconcile);
        };
        if !charge.paid
            || charge.currency != "usd"
            || charge.customer.as_deref() != Some(&customer)
            || charge.payment_intent.as_deref() != Some(payment_intent)
            || charge.amount_captured < payment.amount_paid
            || payment.amount_paid > total
        {
            return Err(Error::Reconcile);
        }
        let invoice: Invoice = self
            .stripe
            .get(&format!("invoices/{}", payment.invoice))
            .await?;
        verify_invoice(&invoice, &customer, &intent(organization, start))?;
        if invoice.id != payment.invoice || invoice.total != total {
            return Err(Error::StripeMismatch);
        }
        Ok(page.data.into_iter().next())
    }

    pub(super) async fn reconcile_invoice_adjustments(&self, invoice: &str) -> Result<(), Error> {
        let base = format!("invoice_payments?invoice={invoice}&status=paid&limit=50");
        let mut next = base.clone();
        loop {
            let page: Page<InvoicePayment> = self.stripe.get(&next).await?;
            for payment in &page.data {
                if payment.invoice != invoice {
                    return Err(Error::StripeMismatch);
                }
                if let Some(intent) = payment.intent()? {
                    self.reconcile_payment_adjustments(invoice, intent, Kind::Refund)
                        .await?;
                    self.reconcile_payment_adjustments(invoice, intent, Kind::Dispute)
                        .await?;
                }
            }
            let Some(cursor) = page_cursor(&page, "inpay_", |payment| &payment.id, &base, &next)?
            else {
                return Ok(());
            };
            next = cursor;
        }
    }

    async fn reconcile_payment_adjustments(
        &self,
        invoice: &str,
        intent: &str,
        kind: Kind,
    ) -> Result<(), Error> {
        let base = format!("{}?payment_intent={intent}&limit=20", kind.resource());
        let mut next = base.clone();
        loop {
            let page: Page<Id> = self.stripe.get(&next).await?;
            for adjustment in &page.data {
                self.refresh_adjustment(kind, &adjustment.id, Some(invoice))
                    .await?;
            }
            let Some(cursor) = page_cursor(&page, kind.prefix(), |item| &item.id, &base, &next)?
            else {
                return Ok(());
            };
            next = cursor;
        }
    }
}

fn page_cursor<T>(
    page: &Page<T>,
    prefix: &str,
    id: impl Fn(&T) -> &str,
    base: &str,
    current: &str,
) -> Result<Option<String>, Error> {
    if !page.has_more {
        return Ok(None);
    }
    let last = page
        .data
        .last()
        .map(id)
        .filter(|last| valid_id(last, prefix))
        .ok_or(Error::StripeMismatch)?;
    let next = format!("{base}&starting_after={last}");
    if next == current {
        return Err(Error::StripeMismatch);
    }
    Ok(Some(next))
}

async fn record_balance_transactions(
    connection: &mut PgConnection,
    dispute: &str,
    transactions: &[BalanceTransaction],
) -> Result<(), Error> {
    for transaction in transactions {
        if !valid_id(&transaction.id, "txn_")
            || transaction.currency.len() != 3
            || !transaction
                .currency
                .bytes()
                .all(|byte| byte.is_ascii_lowercase())
            || transaction.amount.checked_sub(transaction.fee) != Some(transaction.net)
        {
            return Err(Error::StripeMismatch);
        }
        let saved = query(
            "INSERT INTO crab_billing_dispute_balance_transactions AS saved
               (stripe_balance_transaction, stripe_dispute, currency, amount, fee, net)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (stripe_balance_transaction) DO UPDATE SET net = EXCLUDED.net
             WHERE (saved.stripe_dispute, saved.currency, saved.amount, saved.fee, saved.net)
                 = (EXCLUDED.stripe_dispute, EXCLUDED.currency, EXCLUDED.amount, EXCLUDED.fee, EXCLUDED.net)",
        )
        .bind(&transaction.id).bind(dispute).bind(&transaction.currency)
        .bind(transaction.amount).bind(transaction.fee).bind(transaction.net)
        .execute(&mut *connection).await?;
        if saved.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
    }
    Ok(())
}
