use std::{sync::Arc, time::Duration};

use sqlx_core as sqlx;
use uuid::Uuid;

use crate::cells::billing::payments::{self, RecordEvent};
use crate::server::Server;

use super::{
    Billing, Error,
    adjustments::Kind,
    stripe::{Event, Id, Invoice, InvoiceSnapshot, Session, SetupIntent, valid_id},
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
        let session = sqlx::query_scalar::query_scalar::<_, String>(
            "UPDATE crab_billing_accounts SET setup_refresh_after = NOW() + INTERVAL '1 minute'
             WHERE organization = (
                SELECT organization FROM crab_billing_accounts WHERE NOT payment_ready
                  AND checkout_session IS NOT NULL AND setup_refresh_after <= NOW()
                ORDER BY setup_refresh_after, organization LIMIT 1 FOR UPDATE SKIP LOCKED
             ) RETURNING checkout_session",
        )
        .fetch_optional(&self.pool)
        .await?;
        if let Some(session) = session {
            self.complete_setup(server, &session).await?;
        }
        Ok(())
    }

    async fn reconcile_issued_invoice(&self) -> Result<(), Error> {
        let invoice = sqlx::query_scalar::query_scalar::<_, String>(
            "UPDATE crab_billing_periods SET invoice_refresh_after = NOW() + CASE
                WHEN invoice_status IN ('open', 'uncollectible') THEN INTERVAL '5 minutes'
                ELSE INTERVAL '1 day' END
             WHERE stripe_invoice = (
                SELECT stripe_invoice FROM crab_billing_periods
                WHERE stripe_invoice IS NOT NULL AND invoice_refresh_after <= NOW()
                ORDER BY invoice_refresh_after, stripe_invoice
                LIMIT 1 FOR UPDATE SKIP LOCKED
             ) RETURNING stripe_invoice",
        )
        .fetch_optional(&self.pool)
        .await?;
        if let Some(invoice) = invoice {
            self.refresh_invoice(&invoice).await?;
        }
        Ok(())
    }

    // Cellar may have persisted the signed event before a worker lost its
    // PostgreSQL transaction. Rebuild only missing work at startup. Existing
    // rows retain their backoff and another worker's completion.
    pub(super) async fn restore_pending(
        &self,
        mut receipt: crate::cells::Receipt,
    ) -> Result<(), Error> {
        let until = crate::cells::unix_now_ms()?;
        let mut cursor = (0, String::new(), until);
        loop {
            let page = self
                .cells
                .query::<payments::Pending>(crate::cells::Address::Billing, Some(receipt), cursor)
                .await?;
            let Some((time, last)) = page.output.last() else {
                return Ok(());
            };
            cursor = (*time, last.id.clone(), until);
            receipt = page.receipt;
            let events = serde_json::to_string(&page.output).map_err(Error::StripeResponse)?;
            sqlx::query::query(
                "INSERT INTO crab_billing_webhooks(event,kind,stripe_object,event_created_at,received_at)
                 SELECT e->1->>'id',e->1->>'kind',e->1->>'object',(e->1->>'created')::bigint,
                        to_timestamp((e->>0)::bigint / 1000.0)
                 FROM jsonb_array_elements($1::text::jsonb) AS e
                 ON CONFLICT(event) DO NOTHING",
            ).bind(events).execute(&self.pool).await?;
            if page.output.len() < 128 {
                return Ok(());
            }
        }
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
        let mut tx = self.pool.begin().await?;
        let saved: Option<bool> = sqlx::query_scalar::query_scalar(
            "INSERT INTO crab_billing_webhooks AS saved (event, kind, stripe_object, event_created_at)
             VALUES ($1, $2, $3, $4) ON CONFLICT (event) DO UPDATE SET event=EXCLUDED.event
             WHERE saved.kind=EXCLUDED.kind AND saved.stripe_object=EXCLUDED.stripe_object
               AND saved.event_created_at=EXCLUDED.event_created_at RETURNING processed",
        )
        .bind(&event.id)
        .bind(&event.kind)
        .bind(&event.data.object.id)
        .bind(event.created)
        .fetch_optional(&mut *tx)
        .await?;
        // Acknowledge only after Cellar has the signed event's identity and
        // the existing consumer can see its work. Both writes are replayable.
        let input = payments::Event {
            id: event.id,
            kind: event.kind,
            object: event.data.object.id,
            created: event.created,
            processed: saved.ok_or(Error::StripeMismatch)?,
        };
        if !super::write::<RecordEvent>(&self.cells, input)
            .await?
            .output
        {
            return Err(Error::StripeMismatch);
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn consume_event(&self, server: &Server) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let event: Option<(String, String, String, i64)> = sqlx::query_as::query_as(
            "SELECT event, kind, stripe_object, event_created_at FROM crab_billing_webhooks
                WHERE NOT processed AND retry_after <= NOW()
                ORDER BY retry_after, event LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((event, kind, object, created)) = event else {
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
        if result.is_ok() {
            let input = payments::Event {
                id: event.clone(),
                kind,
                object,
                created,
                processed: true,
            };
            if !super::write::<RecordEvent>(&self.cells, input)
                .await?
                .output
            {
                return Err(Error::StripeMismatch);
            }
            sqlx::query::query(
                "UPDATE crab_billing_webhooks SET processed = true WHERE event = $1",
            )
            .bind(&event)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query::query(
                "UPDATE crab_billing_webhooks SET retry_after = NOW() + INTERVAL '1 minute' WHERE event = $1",
            )
            .bind(&event)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        result
    }

    async fn complete_setup(&self, server: &Server, session_id: &str) -> Result<(), Error> {
        let Some(organization) = sqlx::query_scalar::query_scalar::<_, Uuid>(
            "SELECT organization FROM crab_billing_accounts WHERE checkout_session = $1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?
        else {
            // The same Stripe account can have unrelated test activity.
            return Ok(());
        };
        let account = self.account(organization).await?.ok_or(Error::Conflict)?;
        if account.payment_ready {
            return Ok(());
        }
        let customer = account.stripe_customer.ok_or(Error::StripeMismatch)?;
        let session: Session = self
            .stripe
            .get(&format!("checkout/sessions/{session_id}"))
            .await?;
        if session.id != session_id
            || session.livemode
            || session.mode != "setup"
            || session.customer != customer
        {
            return Err(Error::StripeMismatch);
        }
        match session.status.as_str() {
            "open" => return Ok(()),
            "expired" => {
                sqlx::query::query(
                    "UPDATE crab_billing_accounts SET setup_refresh_after = 'infinity'
                     WHERE organization = $1 AND checkout_session = $2 AND NOT payment_ready",
                )
                .bind(organization)
                .bind(session_id)
                .execute(&self.pool)
                .await?;
                return Ok(());
            }
            "complete" => {}
            _ => return Err(Error::StripeMismatch),
        }
        let setup = session
            .setup_intent
            .filter(|id| valid_id(id, "seti_"))
            .ok_or(Error::StripeMismatch)?;
        let intent: SetupIntent = self.stripe.get(&format!("setup_intents/{setup}")).await?;
        if intent.livemode
            || intent.status != "succeeded"
            || intent.customer != customer
            || !valid_id(&intent.payment_method, "pm_")
        {
            return Err(Error::StripeMismatch);
        }
        if !super::activation::setup_owner(server, organization, account.authorizing_actor).await? {
            return Err(Error::Conflict);
        }
        let updated: Id = self
            .stripe
            .post(
                &format!("customers/{customer}"),
                Some(&format!("crab-payment-method-{}", account.setup_attempt)),
                &[(
                    "invoice_settings[default_payment_method]",
                    &intent.payment_method,
                )],
            )
            .await?;
        if updated.id != customer {
            return Err(Error::StripeMismatch);
        }
        sqlx::query::query(
            "UPDATE crab_billing_accounts SET payment_ready = true, payment_ready_at = clock_timestamp()
             WHERE organization = $1 AND checkout_session = $2 AND stripe_customer = $3 AND NOT payment_ready",
        )
        .bind(organization)
        .bind(session_id)
        .bind(customer)
        .execute(&self.pool)
        .await?;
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
        let binding: Option<(Uuid, i64, String, i64)> = sqlx::query_as::query_as(
            "SELECT p.organization, p.period_start, a.stripe_customer, p.invoice_total_cents FROM crab_billing_periods p
             JOIN crab_billing_accounts a USING (organization) WHERE stripe_invoice = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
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
        let (id, customer, total): (String, String, i64) = sqlx::query_as::query_as(
            "SELECT p.stripe_invoice, a.stripe_customer, p.invoice_total_cents
             FROM crab_billing_periods p JOIN crab_billing_accounts a USING (organization)
             WHERE p.organization=$1 AND p.period_start=$2 AND p.invoice_status='open'",
        )
        .bind(organization)
        .bind(start)
        .fetch_optional(&self.pool)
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
        let mut tx = self.pool.begin().await?;
        let updated: Option<(Option<String>,i64)> = sqlx::query_as::query_as(
            "UPDATE crab_billing_periods SET invoice_status = $2,
                next_payment_at = $3, payment_issue = CASE WHEN $2 <> 'open' THEN NULL
                    WHEN $5 = 0 THEN COALESCE($4, payment_issue)
                    WHEN $5 > payment_issue_at OR ($5 = payment_issue_at AND $4 = 'action_required')
                    THEN $4 ELSE payment_issue END,
                payment_issue_at = GREATEST(payment_issue_at, $5)
             WHERE stripe_invoice = $1 AND organization=$6 AND period_start=$7 AND
             (invoice_status IS NULL OR invoice_status IN ('draft', 'open') OR invoice_status = $2
                OR (invoice_status = 'uncollectible' AND $2 IN ('paid', 'void'))) RETURNING payment_issue, payment_issue_at",
        )
        .bind(id)
        .bind(&invoice.status)
        .bind(invoice.next_payment())
        .bind(problem)
        .bind(issue.map_or(0, |(_, created)| created))
        .bind(organization)
        .bind(start)
        .fetch_optional(&mut *tx)
        .await?;
        // A concurrent payment webhook can settle the invoice during the GET.
        let Some((issue, issue_at)) = updated else {
            return Ok(None);
        };
        self.save_payment(organization, start, Some(invoice), issue, issue_at)
            .await?;
        tx.commit().await?;
        if invoice.status != "open" {
            return Ok(None);
        }
        snapshot
            .hosted_invoice_url
            .map(Some)
            .ok_or(Error::StripeMismatch)
    }

    pub(crate) async fn collection_paused(&self) -> Result<bool, Error> {
        Ok(
            sqlx::query_scalar::query_scalar("SELECT collection_paused FROM crab_billing_merchant")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub(crate) async fn set_collection_paused(&self, paused: bool) -> Result<(), Error> {
        // The merchant row's shared collection lock drains any Stripe draft
        // mutation already in progress before acknowledging a pause.
        sqlx::query::query("UPDATE crab_billing_merchant SET collection_paused = $1")
            .bind(paused)
            .execute(&self.pool)
            .await?;
        Ok(())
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
