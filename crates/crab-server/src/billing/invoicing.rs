use std::{sync::Arc, time::Duration};

use crate::cells::billing::collection::{Hold, SetHold};
use uuid::Uuid;

use crate::cells::{
    Address,
    billing::{checkout, payments, settlement, webhooks},
};
use crate::server::Server;

use super::{
    Billing, Error,
    adjustments::Kind,
    stripe::{Event, Invoice, InvoiceSnapshot, valid_id},
};

impl Billing {
    pub(crate) async fn run(&self, server: &Arc<Server>) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            if let Err(error) = self.consume_event(server).await {
                tracing::warn!(%error, "Stripe event processing deferred");
            }
            if let Err(error) = self.reconcile_setup(server).await {
                tracing::warn!(%error, "Stripe payment setup reconciliation deferred");
            }
            if let Err(error) = self.fence_stale_deliveries().await {
                tracing::warn!(%error, "Stale billing delivery reconciliation deferred");
            }
            if let Err(error) = self.seal_ready_period().await {
                tracing::warn!(%error, "Billing period sealing deferred");
            }
            if let Err(error) = self.collect_next().await {
                if matches!(error, Error::StripeMismatch) {
                    server.metrics.billing().invoice_mismatch();
                }
                tracing::warn!(%error, "Billing draft reconciliation deferred");
            }
            if let Err(error) = self.reconcile_issued_invoice().await {
                if matches!(error, Error::StripeMismatch) {
                    server.metrics.billing().invoice_mismatch();
                }
                tracing::warn!(%error, "Billing payment reconciliation deferred");
            }
        }
    }

    async fn reconcile_setup(&self, server: &Server) -> Result<(), Error> {
        if !self
            .cells
            .query::<webhooks::InspectQueue>(Address::Billing, None, ())
            .await?
            .output
            .checkout_due
        {
            return Ok(());
        }
        let session = super::write::<checkout::Claim>(&self.cells, ())
            .await?
            .output;
        if let Some(session) = session {
            self.complete_setup(server, &session).await?;
        }
        Ok(())
    }

    async fn reconcile_issued_invoice(&self) -> Result<(), Error> {
        if let Some(invoice) = self.read::<settlement::Due>(()).await?
            && super::write::<settlement::Claim>(&self.cells, invoice.clone())
                .await?
                .output
        {
            self.refresh_invoice(&invoice).await?;
        }
        Ok(())
    }

    pub(super) async fn enqueue(&self, header: &str, body: &[u8]) -> Result<(), Error> {
        let event: Event = self.stripe.event(header, body)?;
        let expected = match event.kind.as_str() {
            "checkout.session.completed" => "cs_test_",
            "credit_note.created" | "credit_note.updated" | "credit_note.voided" => "cn_",
            "invoice.paid"
            | "invoice.payment_failed"
            | "invoice.payment_action_required"
            | "invoice.voided"
            | "invoice.marked_uncollectible"
            | "invoice.finalized" => "in_",
            _ => match Kind::from_event(&event.kind) {
                Some(kind) => kind.prefix(),
                None => return Ok(()),
            },
        };
        if !valid_id(&event.data.object.id, expected) {
            return Err(Error::StripeMismatch);
        }
        let input = webhooks::Event {
            id: event.id,
            kind: event.kind,
            object: event.data.object.id,
            created: event.created,
        };
        if !super::write::<webhooks::RecordEvent>(&self.cells, input)
            .await?
            .output
        {
            return Err(Error::StripeMismatch);
        }
        Ok(())
    }

    pub(super) async fn consume_event(&self, server: &Server) -> Result<(), Error> {
        // Idle ticks must not append durable command receipts. The mutation
        // rechecks eligibility if several workers observe the same head.
        if !self
            .cells
            .query::<webhooks::InspectQueue>(Address::Billing, None, ())
            .await?
            .output
            .due
        {
            return Ok(());
        }
        let claim = Uuid::now_v7();
        let Some(webhooks::Event {
            id,
            kind,
            object,
            created,
        }) = super::write::<webhooks::Claim>(&self.cells, claim)
            .await?
            .output
        else {
            return Ok(());
        };
        let result = match kind.as_str() {
            "checkout.session.completed" => self.complete_setup(server, &object).await,
            "credit_note.created" | "credit_note.updated" | "credit_note.voided" => {
                self.refresh_credit_note(&object).await
            }
            kind => {
                if let Some(adjustment) = Kind::from_event(kind) {
                    self.refresh_adjustment(adjustment, &object, None).await
                } else {
                    let issue = match kind {
                        "invoice.payment_failed" => Some(("failed", created)),
                        "invoice.payment_action_required" => Some(("action_required", created)),
                        _ => None,
                    };
                    self.refresh_invoice_status(&object, issue).await
                }
            }
        };
        if kind != "checkout.session.completed" && matches!(result, Err(Error::StripeMismatch)) {
            server.metrics.billing().invoice_mismatch();
        }
        if !super::write::<webhooks::Finish>(&self.cells, (id, claim, result.is_ok()))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        result
    }

    async fn complete_setup(&self, server: &Server, session_id: &str) -> Result<(), Error> {
        if let Some(organization) = self.checkout().complete(server, session_id).await? {
            self.project_checkout(organization, session_id).await?;
        }
        Ok(())
    }

    pub(super) async fn refresh_invoice(&self, id: &str) -> Result<(), Error> {
        self.refresh_invoice_status(id, None).await
    }

    async fn refresh_invoice_status(
        &self,
        id: &str,
        issue: Option<(&str, i64)>,
    ) -> Result<(), Error> {
        let binding = self.read::<settlement::Binding>(id.into()).await?;
        let Some((organization, start, customer, total)) = binding else {
            return Ok(());
        };
        self.sync_payment(id, organization, start, &customer, total, issue)
            .await?;
        self.reconcile_invoice_credits(id).await?;
        self.reconcile_invoice_adjustments(id).await
    }

    pub(super) async fn invoice_payment_url(
        &self,
        organization: Uuid,
        start: i64,
    ) -> Result<String, Error> {
        let (id, customer, total) = self
            .read::<settlement::Open>((organization, start))
            .await?
            .ok_or(Error::Conflict)?;
        // Retrieve hosted links on demand. They expire and must stay out of
        // the ledger and browser overview.
        self.sync_payment(&id, organization, start, &customer, total, None)
            .await?
            .ok_or(Error::Conflict)
    }

    pub(super) async fn save_payment(
        &self,
        payer: Uuid,
        period: i64,
        invoice: Option<&Invoice>,
        issue: Option<String>,
        issue_at: i64,
    ) -> Result<(), Error> {
        let payment = payments::Payment {
            payer,
            period,
            invoice: invoice.map(|i| i.id.clone()),
            total: invoice.map_or(0, |i| i.total),
            status: invoice.map_or_else(|| "no_charge".into(), |i| i.status.clone()),
            next: invoice.and_then(Invoice::next_payment),
            issue,
            issue_at,
        };
        if !super::write::<payments::Reconcile>(&self.cells, payment)
            .await?
            .output
        {
            return Err(Error::StripeMismatch);
        }
        Ok(())
    }

    async fn sync_payment(
        &self,
        id: &str,
        organization: Uuid,
        start: i64,
        customer: &str,
        total: i64,
        issue: Option<(&str, i64)>,
    ) -> Result<Option<String>, Error> {
        if !valid_id(id, "in_") {
            return Err(Error::StripeMismatch);
        }
        let snapshot: InvoiceSnapshot = self
            .stripe
            .get(&format!(
                "invoices/{id}?expand%5B%5D=payments.data.payment.payment_intent"
            ))
            .await?;
        let invoice = &snapshot.invoice;
        verify_invoice(invoice, customer, &intent(organization, start))?;
        if invoice.id != id || invoice.total != total || !issued(invoice) {
            return Err(Error::StripeMismatch);
        }
        // Stripe can send both failed and action-required for one attempt.
        // Prefer the current intent and keep event ordering for signed hints.
        let problem = snapshot
            .payment_issue()?
            .or_else(|| issue.map(|(kind, _)| kind));
        // A concurrent payment webhook can settle the invoice during the GET.
        // A rejected stale update must not return an obsolete hosted URL.
        let payment = payments::Payment {
            payer: organization,
            period: start,
            invoice: Some(id.to_owned()),
            total,
            status: invoice.status.clone(),
            next: invoice.next_payment(),
            issue: problem.map(str::to_owned),
            issue_at: issue.map_or(0, |(_, created)| created),
        };
        if !super::write::<payments::Reconcile>(&self.cells, payment)
            .await?
            .output
        {
            return Ok(None);
        }
        if invoice.status != "open" {
            return Ok(None);
        }
        snapshot
            .hosted_invoice_url
            .map(Some)
            .ok_or(Error::StripeMismatch)
    }

    pub(crate) async fn collection_paused(&self) -> Result<bool, Error> {
        Ok(self.read::<Hold>(()).await?.0)
    }

    pub(crate) async fn set_collection_paused(&self, paused: bool) -> Result<(), Error> {
        super::write::<SetHold>(&self.cells, paused).await?;
        loop {
            let (current, drained) = self.read::<Hold>(()).await?;
            if current != paused {
                return Err(Error::Conflict);
            }
            if drained {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

pub(super) fn intent(organization: Uuid, start: i64) -> String {
    format!("crab-billing-test-{organization}-{start}")
}

pub(super) fn verify_invoice(invoice: &Invoice, customer: &str, intent: &str) -> Result<(), Error> {
    if !valid_id(&invoice.id, "in_")
        || invoice.customer != customer
        || invoice.livemode
        || invoice.currency != "usd"
        || invoice.created <= 0
        || invoice.collection_method != "charge_automatically"
        || invoice.metadata.get("crab_intent").map(String::as_str) != Some(intent)
    {
        return Err(Error::StripeMismatch);
    }
    Ok(())
}

pub(super) fn issued(invoice: &Invoice) -> bool {
    matches!(
        invoice.status.as_str(),
        "open" | "paid" | "void" | "uncollectible"
    )
}
