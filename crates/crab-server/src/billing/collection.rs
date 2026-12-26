use std::collections::BTreeMap;

use sqlx_core::{self as sqlx, from_row::FromRow, row::Row};
use sqlx_postgres::PgRow;
use uuid::Uuid;

use crate::cells::billing::payments::{Journal, Operation, Seal};

use super::{
    Billing, Charges, Error, RECOVERY_SECONDS, UsageRow,
    invoicing::{intent, issued, verify_invoice},
    now, rating,
    stripe::{Id, Invoice, Page, valid_id},
};

struct Close {
    coverage_digest: String,
    organization: Uuid,
    stripe_customer: String,
    stripe_invoice: Option<String>,
    usage: UsageRow,
}

enum StripeReceipt<'a> {
    Draft { id: &'a str, created: i64 },
    Line(&'a str),
}

type RatedLine = (&'static str, &'static str, i64);

struct InvoiceItem<'a> {
    customer: &'a str,
    invoice: &'a str,
    kind: &'static str,
    label: &'static str,
    amount: String,
    start: String,
    end: String,
}

impl InvoiceItem<'_> {
    fn form(&self) -> [(&'static str, &str); 8] {
        [
            ("customer", self.customer),
            ("invoice", self.invoice),
            ("currency", "usd"),
            ("amount", &self.amount),
            ("description", self.label),
            ("metadata[crab_line]", self.kind),
            ("period[start]", &self.start),
            ("period[end]", &self.end),
        ]
    }
}

impl Billing {
    pub(crate) async fn recover_invoice(
        &self,
        organization: Uuid,
        period_start: i64,
        invoice_id: &str,
    ) -> Result<(), Error> {
        if !valid_id(invoice_id, "in_") {
            return Err(Error::StripeMismatch);
        }
        let mut tx = self.pool.begin().await?;
        // Keep collection paused until the verified invoice binding commits.
        let paused: bool = sqlx::query_scalar::query_scalar(
            "SELECT collection_paused FROM crab_billing_merchant FOR SHARE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !paused {
            return Err(Error::Conflict);
        }
        let mut close: Close = sqlx::query_as::query_as(
            "SELECT p.organization, p.coverage_digest, p.period_start, p.period_end, p.active_start, p.active_end,
                    p.stored_byte_seconds::text AS stored_byte_seconds, p.downloaded_bytes,
                    p.measured_through, COALESCE(p.stripe_invoice, op.stripe_draft) AS stripe_invoice,
                    a.stripe_customer
             FROM crab_billing_periods p JOIN crab_billing_accounts a USING (organization)
             LEFT JOIN crab_billing_invoice_operations op ON op.organization=p.organization
                  AND op.period_start=p.period_start AND op.step='draft'
             WHERE p.organization=$1 AND p.period_start=$2 AND p.coverage_digest ~ '^[0-9a-f]{64}$'
               AND p.period_end <= $3 AND a.payment_ready AND a.activated_at <= p.active_start
               AND (p.invoice_status IS NULL OR p.stripe_invoice=$4)
             FOR NO KEY UPDATE OF p",
        )
        .bind(organization)
        .bind(period_start)
        .bind(now())
        .bind(invoice_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Conflict)?;
        if !valid_id(&close.stripe_customer, "cus_")
            || close
                .stripe_invoice
                .as_deref()
                .is_some_and(|id| id != invoice_id)
        {
            return Err(Error::StripeMismatch);
        }
        close.load_seal(self).await?;
        let invoice = self.find_invoice(&close).await?.ok_or(Error::Reconcile)?;
        if invoice.id != invoice_id {
            return Err(Error::StripeMismatch);
        }
        let intent = intent(organization, period_start);
        verify_invoice(&invoice, &close.stripe_customer, &intent)?;
        let charges = close.usage.charges()?;
        let expected = lines(charges);
        let total = charges.total()?;
        let recovered = close.recovered_lines(&mut tx).await?;
        let found = close.matching_lines(&invoice, &expected, &recovered)?;
        if invoice.status == "draft" {
            verify_draft(&invoice, &expected, &found)?;
            close
                .record_operation(
                    self,
                    &mut tx,
                    "draft",
                    "invoices",
                    &close.draft_form(&intent),
                    Some(StripeReceipt::Draft {
                        id: &invoice.id,
                        created: invoice.created,
                    }),
                )
                .await?;
            // Retain the original item IDs across the hold. A line removed
            // or replaced in Stripe cannot be treated as a missing new charge.
            for charge in &expected {
                if let Some(id) = found.get(charge.0) {
                    let item = close.item(&invoice.id, *charge);
                    close
                        .record_operation(
                            self,
                            &mut tx,
                            &format!("line-{}", charge.0),
                            "invoiceitems",
                            &item.form(),
                            Some(StripeReceipt::Line(id)),
                        )
                        .await?;
                }
            }
            tx.commit().await?;
            return Ok(());
        }
        if total == 0
            || invoice.subtotal != total
            || invoice.total != total
            || found.len() != expected.len()
            || !issued(&invoice)
        {
            return Err(Error::StripeMismatch);
        }
        // An existing binding can carry newer webhook evidence. Refresh it
        // using the same ordering rules as normal invoice reconciliation.
        close.bind_issued(self, &mut tx, &invoice).await?;
        tx.commit().await?;
        self.refresh_invoice(invoice_id).await
    }

    pub(super) async fn collect_next(&self) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let paused: bool = sqlx::query_scalar::query_scalar(
            "SELECT collection_paused FROM crab_billing_merchant FOR SHARE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if paused {
            return Ok(());
        }
        // The period lock serializes Stripe workers. Journal inserts use a
        // separate transaction so their clock survives a lost HTTP reply.
        // Its foreign key check can take KEY SHARE alongside this lock.
        let period: Option<Close> = sqlx::query_as::query_as(
            "SELECT p.organization, p.coverage_digest, p.period_start, p.period_end, p.active_start, p.active_end,
                    p.stored_byte_seconds::text AS stored_byte_seconds, p.downloaded_bytes,
                    p.measured_through, COALESCE(p.stripe_invoice, op.stripe_draft) AS stripe_invoice,
                    a.stripe_customer
             FROM crab_billing_periods p JOIN crab_billing_accounts a USING (organization)
             LEFT JOIN crab_billing_invoice_operations op ON op.organization=p.organization
                  AND op.period_start=p.period_start AND op.step='draft'
             WHERE p.invoice_status IS NULL AND p.collection_retry_after <= NOW()
               AND p.coverage_digest ~ '^[0-9a-f]{64}$' AND a.payment_ready
               AND a.activated_at <= p.active_start AND p.period_end <= $1
               AND (a.cancellation_at IS NULL OR p.active_end <= a.cancellation_at)
               AND NOT EXISTS (SELECT 1 FROM crab_billing_deliveries d
                   WHERE d.organization = p.organization AND d.period_start = p.period_start
                   AND NOT d.export AND NOT d.terminal)
             ORDER BY p.collection_retry_after, p.period_start, p.organization
             LIMIT 1 FOR NO KEY UPDATE OF p SKIP LOCKED",
        )
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(mut period) = period else {
            return Ok(());
        };
        period.load_seal(self).await?;
        let organization = period.organization;
        let start = period.usage.period_start;
        if period.usage.charges()?.total()? == 0 {
            sqlx::query::query(
                "UPDATE crab_billing_periods SET invoice_status = 'no_charge', invoice_total_cents = 0
                 WHERE organization = $1 AND period_start = $2",
            ).bind(organization).bind(start).execute(&mut *tx).await?;
            self.save_payment(organization, start, None, None, 0)
                .await?;
            tx.commit().await?;
            return Ok(());
        }
        let result = self.collect(&period).await;
        match &result {
            Ok(invoice) => {
                period.bind_issued(self, &mut tx, invoice).await?;
            }
            Err(_) => {
                sqlx::query::query(
                    "UPDATE crab_billing_periods SET collection_retry_after = NOW() + INTERVAL '1 minute'
                        WHERE organization = $1 AND period_start = $2",
                )
                .bind(organization).bind(start).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        result.map(|_| ())
    }

    async fn collect(&self, close: &Close) -> Result<Invoice, Error> {
        let customer = &close.stripe_customer;
        if !valid_id(customer, "cus_") {
            return Err(Error::StripeMismatch);
        }
        let id = intent(close.organization, close.usage.period_start);
        let draft_form = close.draft_form(&id);
        let charges = close.usage.charges()?;
        let expected = lines(charges);
        if expected.is_empty() {
            return Err(Error::InvalidPeriod);
        }
        let mut invoice = if let Some(invoice) = close.stripe_invoice.as_deref() {
            if !valid_id(invoice, "in_") {
                return Err(Error::StripeMismatch);
            }
            let observed: Invoice = self.stripe.get(&format!("invoices/{invoice}")).await?;
            if observed.id != invoice {
                return Err(Error::StripeMismatch);
            }
            observed
        } else if let Some(invoice) = self.find_invoice(close).await? {
            invoice
        } else {
            self.post_invoice_operation(close, "draft", "invoices", &draft_form)
                .await?
        };
        verify_invoice(&invoice, customer, &id)?;
        // Bind a positively identified draft before line attachment. Keep the
        // issued-invoice field private from webhook reconciliation until close.
        close
            .record_operation(
                self,
                &mut *self.pool.acquire().await?,
                "draft",
                "invoices",
                &draft_form,
                Some(StripeReceipt::Draft {
                    id: &invoice.id,
                    created: invoice.created,
                }),
            )
            .await?;
        let recovered = close
            .recovered_lines(&mut *self.pool.acquire().await?)
            .await?;
        let mut found = close.matching_lines(&invoice, &expected, &recovered)?;
        if invoice.status == "draft" {
            verify_draft(&invoice, &expected, &found)?;
            for charge in expected
                .iter()
                .filter(|(kind, _, _)| !found.contains_key(kind))
            {
                let item = close.item(&invoice.id, *charge);
                let _: Id = self
                    .post_invoice_operation(
                        close,
                        &format!("line-{}", charge.0),
                        "invoiceitems",
                        &item.form(),
                    )
                    .await?;
            }
            invoice = self.stripe.get(&format!("invoices/{}", invoice.id)).await?;
            verify_invoice(&invoice, customer, &id)?;
            found = close.matching_lines(&invoice, &expected, &recovered)?;
            if invoice.status == "draft" {
                verify_draft(&invoice, &expected, &found)?;
            }
        }
        let total = charges.total()?;
        if found.len() != expected.len() || invoice.subtotal != total || invoice.total != total {
            return Err(Error::StripeMismatch);
        }
        if invoice.status == "draft" {
            invoice = self
                .post_invoice_operation(
                    close,
                    "finalize",
                    &format!("invoices/{}/finalize", invoice.id),
                    &[("auto_advance", "true")],
                )
                .await?;
            verify_invoice(&invoice, customer, &id)?;
            if invoice.subtotal != total
                || invoice.total != total
                || close.matching_lines(&invoice, &expected, &recovered)?.len() != expected.len()
            {
                return Err(Error::StripeMismatch);
            }
        }
        if !issued(&invoice) {
            return Err(Error::StripeMismatch);
        }
        Ok(invoice)
    }

    async fn find_invoice(&self, close: &Close) -> Result<Option<Invoice>, Error> {
        let customer = &close.stripe_customer;
        let id = intent(close.organization, close.usage.period_start);
        let existing: Page<Invoice> = self
            .stripe
            .get(&format!(
                "invoices?customer={customer}&created%5Bgte%5D={}&limit=100",
                close.usage.period_end
            ))
            .await?;
        if existing.has_more {
            return Err(Error::Reconcile);
        }
        let mut matches = existing
            .data
            .into_iter()
            .filter(|found| found.metadata.get("crab_intent") == Some(&id));
        let matched = matches.next();
        if matches.next().is_some() {
            return Err(Error::Reconcile);
        }
        Ok(matched)
    }

    async fn post_invoice_operation<T: serde::de::DeserializeOwned>(
        &self,
        close: &Close,
        step: &str,
        path: &str,
        form: &[(&str, &str)],
    ) -> Result<T, Error> {
        if !close
            .record_operation(
                self,
                &mut *self.pool.acquire().await?,
                step,
                path,
                form,
                None,
            )
            .await?
        {
            return Err(Error::Reconcile);
        }
        let intent = intent(close.organization, close.usage.period_start);
        self.stripe
            .post(path, Some(&format!("{intent}-{step}")), form)
            .await
    }
}

impl Close {
    async fn load_seal(&mut self, billing: &Billing) -> Result<(), Error> {
        // Compare the complete immutable evidence before deriving any Stripe
        // request, including during operator recovery of a restored ledger.
        let input = (
            self.organization,
            self.stripe_customer.clone(),
            self.coverage_digest.clone(),
            self.usage.clone(),
        );
        self.usage = super::write::<Seal>(&billing.cells, input)
            .await?
            .output
            .ok_or(Error::Reconcile)?;
        Ok(())
    }

    fn draft_form<'a>(&'a self, intent: &'a str) -> [(&'static str, &'a str); 6] {
        [
            ("customer", &self.stripe_customer),
            ("currency", "usd"),
            ("auto_advance", "false"),
            ("collection_method", "charge_automatically"),
            ("pending_invoice_items_behavior", "exclude"),
            ("metadata[crab_intent]", intent),
        ]
    }

    fn item<'a>(&'a self, invoice: &'a str, (kind, label, amount): RatedLine) -> InvoiceItem<'a> {
        InvoiceItem {
            customer: &self.stripe_customer,
            invoice,
            kind,
            label,
            amount: amount.to_string(),
            start: self.usage.active_start.to_string(),
            end: (self.usage.active_end - 1).to_string(),
        }
    }

    async fn record_operation(
        &self,
        billing: &Billing,
        conn: &mut sqlx_postgres::PgConnection,
        step: &str,
        path: &str,
        form: &[(&str, &str)],
        receipt: Option<StripeReceipt<'_>>,
    ) -> Result<bool, Error> {
        let mut digest = blake3::Hasher::new_derive_key("crab.billing.invoice-request.v1");
        for field in std::iter::once(path).chain(form.iter().flat_map(|&(key, value)| [key, value]))
        {
            digest.update(&(field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        let digest = digest.finalize().to_hex().to_string();
        let (draft_id, item_id, created) = match receipt {
            Some(StripeReceipt::Draft { id, created }) => (Some(id), None, Some(created)),
            Some(StripeReceipt::Line(item)) => (None, Some(item), None),
            None => (None, None, None),
        };
        let recorded: Option<(i64, bool)> = sqlx::query_as::query_as(
            "INSERT INTO crab_billing_invoice_operations AS saved
                (organization,period_start,step,request_digest,started_at,stripe_draft,stripe_invoice_item)
             VALUES ($1,$2,$3,$4,COALESCE(to_timestamp($5::bigint),statement_timestamp()),$6,$7)
             ON CONFLICT (organization,period_start,step) DO UPDATE
             SET stripe_draft=COALESCE(saved.stripe_draft,EXCLUDED.stripe_draft),
                 stripe_invoice_item=COALESCE(saved.stripe_invoice_item,EXCLUDED.stripe_invoice_item)
             WHERE saved.request_digest=EXCLUDED.request_digest
               AND (saved.stripe_draft IS NULL OR EXCLUDED.stripe_draft IS NULL
                    OR saved.stripe_draft=EXCLUDED.stripe_draft)
               AND (saved.stripe_invoice_item IS NULL OR EXCLUDED.stripe_invoice_item IS NULL
                    OR saved.stripe_invoice_item=EXCLUDED.stripe_invoice_item)
             RETURNING floor(EXTRACT(epoch FROM started_at))::bigint, statement_timestamp() < started_at + $8::bigint * interval '1 second'
               AND NOT (stripe_draft IS NOT NULL AND $6::text IS NULL)
               AND NOT (stripe_invoice_item IS NOT NULL AND $7::text IS NULL)",
        )
        .bind(self.organization)
        .bind(self.usage.period_start)
        .bind(step)
        .bind(&digest)
        .bind(created)
        .bind(draft_id)
        .bind(item_id)
        .bind(RECOVERY_SECONDS)
        .fetch_optional(conn)
        .await?;
        let (started, within_window) = recorded.ok_or(Error::Reconcile)?;
        let operation = Operation {
            payer: self.organization,
            period: self.usage.period_start,
            step: step.to_owned(),
            digest,
            started,
            receipt: draft_id.or(item_id).map(str::to_owned),
        };
        let allowed = super::write::<Journal>(&billing.cells, operation)
            .await?
            .output
            .ok_or(Error::Reconcile)?;
        Ok(allowed && within_window)
    }

    async fn recovered_lines(
        &self,
        conn: &mut sqlx_postgres::PgConnection,
    ) -> Result<Vec<(String, String)>, Error> {
        Ok(sqlx::query_as::query_as(
            "SELECT substr(step,6), stripe_invoice_item FROM crab_billing_invoice_operations
             WHERE organization=$1 AND period_start=$2 AND stripe_invoice_item IS NOT NULL",
        )
        .bind(self.organization)
        .bind(self.usage.period_start)
        .fetch_all(conn)
        .await?)
    }

    async fn bind_issued(
        &self,
        billing: &Billing,
        conn: &mut sqlx_postgres::PgConnection,
        invoice: &Invoice,
    ) -> Result<(), Error> {
        let changed = sqlx::query::query(
            "UPDATE crab_billing_periods SET stripe_invoice=$3, invoice_status=$4,
                 invoice_total_cents=$5, next_payment_at=$6
             WHERE organization=$1 AND period_start=$2 AND invoice_status IS NULL",
        )
        .bind(self.organization)
        .bind(self.usage.period_start)
        .bind(&invoice.id)
        .bind(&invoice.status)
        .bind(invoice.total)
        .bind(invoice.next_payment())
        .execute(conn)
        .await?;
        if changed.rows_affected() == 1 {
            billing
                .save_payment(
                    self.organization,
                    self.usage.period_start,
                    Some(invoice),
                    None,
                    0,
                )
                .await?;
        }
        Ok(())
    }

    fn matching_lines(
        &self,
        invoice: &Invoice,
        expected: &[RatedLine],
        recovered: &[(String, String)],
    ) -> Result<BTreeMap<&'static str, String>, Error> {
        if invoice.lines.has_more {
            return Err(Error::StripeMismatch);
        }
        let mut found = BTreeMap::new();
        for line in &invoice.lines.data {
            let Some(&(kind, label, amount)) = expected.iter().find(|(kind, _, _)| {
                line.metadata.get("crab_line").map(String::as_str) == Some(kind)
            }) else {
                return Err(Error::StripeMismatch);
            };
            let item = line
                .parent
                .as_ref()
                .and_then(|parent| parent.invoice_item_details.as_ref())
                .map(|details| &details.invoice_item)
                .filter(|id| valid_id(id, "ii_"))
                .ok_or(Error::StripeMismatch)?;
            if line.amount != amount
                || line.currency != "usd"
                || line.description.as_deref() != Some(label)
                || line.period.start != self.usage.active_start
                || line.period.end != self.usage.active_end - 1
                || found.insert(kind, item.clone()).is_some()
            {
                return Err(Error::StripeMismatch);
            }
        }
        if recovered
            .iter()
            .any(|(kind, id)| found.get(kind.as_str()) != Some(id))
        {
            return Err(Error::StripeMismatch);
        }
        Ok(found)
    }
}

fn lines(charges: Charges) -> Vec<RatedLine> {
    [
        ("team", "Crab Team", charges.team_cents),
        ("storage", "Retained storage overage", charges.storage_cents),
        ("downloads", "Download overage", charges.download_cents),
    ]
    .into_iter()
    .filter(|(_, _, cents)| *cents > 0)
    .collect()
}

fn verify_draft(
    invoice: &Invoice,
    expected: &[RatedLine],
    found: &BTreeMap<&'static str, String>,
) -> Result<(), Error> {
    let subtotal = expected
        .iter()
        .filter(|(kind, _, _)| found.contains_key(kind))
        .try_fold(0_i64, |subtotal, (_, _, cents)| {
            subtotal.checked_add(*cents)
        })
        .ok_or(Error::InvalidPeriod)?;
    if invoice.auto_advance
        || invoice.automatically_finalizes_at.is_some()
        || expected.is_empty()
        || invoice.subtotal != subtotal
        || invoice.total != subtotal
    {
        return Err(Error::StripeMismatch);
    }
    Ok(())
}

impl UsageRow {
    fn charges(&self) -> Result<Charges, Error> {
        let stored = self
            .stored_byte_seconds
            .parse()
            .map_err(|_| Error::InvalidPeriod)?;
        rating::rate(
            rating::Period {
                start: self.period_start,
                end: self.period_end,
            },
            self.active_start,
            self.active_end,
            stored,
            self.downloaded_bytes,
        )
    }
}

impl FromRow<'_, PgRow> for Close {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::error::Error> {
        Ok(Self {
            organization: row.try_get("organization")?,
            coverage_digest: row.try_get("coverage_digest")?,
            stripe_customer: row.try_get("stripe_customer")?,
            stripe_invoice: row.try_get("stripe_invoice")?,
            usage: UsageRow::from_row(row)?,
        })
    }
}
