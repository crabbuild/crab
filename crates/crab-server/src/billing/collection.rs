use std::collections::BTreeMap;

use crate::cells::billing::collection::{self, Action, Job, PeriodKey};
use uuid::Uuid;

use crate::cells::{
    Address, CellClient,
    billing::payments::{Attempts, Journal, Operation, Seal},
};

use super::{
    Billing, Charges, Error, UsageRow,
    invoicing::{intent, issued, verify_invoice},
    now, rating,
    stripe::{Id, Invoice, Page, Stripe, valid_id},
};

pub(super) struct Issuer<'a> {
    pub cells: &'a CellClient,
    pub stripe: &'a Stripe,
}

pub(super) struct Close {
    pub coverage_digest: String,
    pub organization: Uuid,
    pub stripe_customer: String,
    pub stripe_invoice: Option<String>,
    pub usage: UsageRow,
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
    fn issuer(&self) -> Issuer<'_> {
        Issuer {
            cells: &self.cells,
            stripe: &self.stripe,
        }
    }

    pub(crate) async fn recover_invoice(
        &self,
        organization: Uuid,
        period_start: i64,
        invoice_id: &str,
    ) -> Result<(), Error> {
        if !valid_id(invoice_id, "in_") {
            return Err(Error::StripeMismatch);
        }
        let key = (organization, period_start);
        self.with_claim(Job::Recover(key), self.recover(key, invoice_id))
            .await?
            .ok_or(Error::Conflict)
    }

    async fn period(&self, key: PeriodKey) -> Result<Close, Error> {
        let row = self
            .read::<collection::Lookup>(key)
            .await?
            .ok_or(Error::Conflict)?;
        Ok(Close {
            coverage_digest: row.evidence,
            organization: key.0,
            stripe_customer: row.customer,
            stripe_invoice: row.invoice,
            usage: row.usage,
        })
    }

    async fn recover(
        &self,
        (organization, period_start): PeriodKey,
        invoice_id: &str,
    ) -> Result<(), Error> {
        let mut close = self.period((organization, period_start)).await?;
        let account = self.account(organization).await?.ok_or(Error::Conflict)?;
        if !account.payment_ready
            || account
                .activated_at
                .is_none_or(|t| t > close.usage.active_start)
            || close.usage.period_end > now()
            || close
                .stripe_invoice
                .as_deref()
                .is_some_and(|id| id != invoice_id)
        {
            return Err(Error::Conflict);
        }
        let attempts = close.load_seal(&self.cells).await?;
        if !valid_id(&close.stripe_customer, "cus_")
            || close
                .stripe_invoice
                .as_deref()
                .is_some_and(|id| id != invoice_id)
        {
            return Err(Error::StripeMismatch);
        }
        let invoice = self
            .issuer()
            .find_invoice(&close)
            .await?
            .ok_or(Error::Reconcile)?;
        if invoice.id != invoice_id {
            return Err(Error::StripeMismatch);
        }
        let intent = intent(organization, period_start);
        verify_invoice(&invoice, &close.stripe_customer, &intent)?;
        let charges = close.usage.charges()?;
        let expected = lines(charges);
        let total = charges.total()?;
        let recovered = recovered_lines(attempts);
        let found = close.matching_lines(&invoice, &expected, &recovered)?;
        if invoice.status == "draft" {
            verify_draft(&invoice, &expected, &found)?;
            close
                .record_operation(
                    &self.cells,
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
                            &self.cells,
                            &format!("line-{}", charge.0),
                            "invoiceitems",
                            &item.form(),
                            Some(StripeReceipt::Line(id)),
                        )
                        .await?;
                }
            }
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
        self.save_payment(organization, period_start, Some(&invoice), None, 0)
            .await?;
        self.refresh_invoice(invoice_id).await
    }

    pub(super) async fn collect_next(&self) -> Result<(), Error> {
        let Some(key) = self.read::<collection::Due>(()).await? else {
            return Ok(());
        };
        self.with_claim(Job::Collect(key), self.issue(key)).await?;
        Ok(())
    }

    async fn issue(&self, key: PeriodKey) -> Result<(), Error> {
        let mut close = self.period(key).await?;
        let attempts = close.load_seal(&self.cells).await?;
        let invoice = if close.usage.charges()?.total()? == 0 {
            None
        } else {
            Some(self.issuer().collect(&close, attempts).await?)
        };
        self.save_payment(key.0, key.1, invoice.as_ref(), None, 0)
            .await
    }

    // Keep ownership across provider calls. Stop polling the operation well
    // before expiry on renewal failure. Cancellation leaves a bounded claim.
    pub(super) async fn with_claim<T>(
        &self,
        job: Job,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<Option<T>, Error> {
        use tokio::time::{Duration, Instant, sleep_until, timeout_at};
        let step = Duration::from_millis((collection::LEASE_MS / 3) as u64);
        let mut issued = Instant::now();
        let id = Uuid::now_v7();
        if !super::write::<collection::Claim>(&self.cells, (job, id))
            .await?
            .output
        {
            return Ok(None);
        }
        tokio::pin!(work);
        let result = loop {
            tokio::select! {
                biased;
                ()=sleep_until(issued+step)=>{
                    let deadline=issued+step*2;
                    issued=Instant::now();
                    let update=super::write::<collection::Update>(&self.cells,(id,Action::Renew));
                    if issued>=deadline || !timeout_at(deadline,update).await.map_err(|_|Error::Conflict)??.output{
                        return Err(Error::Conflict);
                    }
                }
                result=&mut work=>break result
            }
        };
        let action = match job {
            Job::Collect(key) if result.is_err() => Action::Retry(key),
            Job::Recover(key) if result.is_ok() => Action::Recovered(key),
            _ => Action::Release,
        };
        if !super::write::<collection::Update>(&self.cells, (id, action))
            .await?
            .output
        {
            return Err(Error::Conflict);
        }
        result.map(Some)
    }
}

fn recovered_lines(attempts: Vec<Operation>) -> Vec<(String, String)> {
    attempts
        .into_iter()
        .filter_map(|op| Some((op.step.strip_prefix("line-")?.to_owned(), op.receipt?)))
        .collect()
}

impl Issuer<'_> {
    pub(super) async fn collect(
        &self,
        close: &Close,
        attempts: Vec<Operation>,
    ) -> Result<Invoice, Error> {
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
                self.cells,
                "draft",
                "invoices",
                &draft_form,
                Some(StripeReceipt::Draft {
                    id: &invoice.id,
                    created: invoice.created,
                }),
            )
            .await?;
        let recovered = recovered_lines(attempts);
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
            .record_operation(self.cells, step, path, form, None)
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
    pub(super) async fn load_seal(&mut self, cells: &CellClient) -> Result<Vec<Operation>, Error> {
        // Compare the complete immutable evidence before deriving any Stripe
        // request, including during operator recovery of a restored ledger.
        let input = (
            self.organization,
            self.stripe_customer.clone(),
            self.coverage_digest.clone(),
            self.usage.clone(),
        );
        self.usage = super::write::<Seal>(cells, input)
            .await?
            .output
            .ok_or(Error::Reconcile)?;
        let attempts = cells
            .query::<Attempts>(
                Address::Billing,
                None,
                (self.organization, self.usage.period_start),
            )
            .await?
            .output;
        if let Some(id) = attempts
            .iter()
            .find(|op| op.step == "draft")
            .and_then(|op| op.receipt.as_ref())
        {
            if self.stripe_invoice.as_ref().is_some_and(|seen| seen != id) {
                return Err(Error::StripeMismatch);
            }
            self.stripe_invoice = Some(id.clone());
        }
        Ok(attempts)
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
        cells: &CellClient,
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
        let operation = Operation {
            payer: self.organization,
            period: self.usage.period_start,
            step: step.to_owned(),
            digest,
            started: created.unwrap_or_else(now),
            receipt: draft_id.or(item_id).map(str::to_owned),
        };
        super::write::<Journal>(cells, operation)
            .await?
            .output
            .ok_or(Error::Reconcile)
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
