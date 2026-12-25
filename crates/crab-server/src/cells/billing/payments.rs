//! Native Stripe event receipts, sealed usage and outbound idempotency records.
use super::*;
use crate::billing::{RECOVERY_SECONDS, UsageRow};
use SqlValue::{Integer, Null, Text};

pub(crate) struct BindMerchant;

impl Mutation for BindMerchant {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 12;
    type Input = String;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, merchant: String) -> Result<MutationResult<()>> {
        ctx.query(
            "INSERT INTO billing_import(singleton,merchant) VALUES(1,?) ON CONFLICT DO NOTHING",
            &[Text(merchant.clone())],
        )?;
        if ctx
            .query(
                "SELECT 1 FROM billing_import WHERE merchant=?",
                &[Text(merchant)],
            )?
            .rows
            .is_empty()
        {
            return Err(Error::Invalid(
                "billing Cell belongs to another Stripe account",
            ));
        }
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Event {
    pub id: String,
    pub kind: String,
    pub object: String,
    pub created: i64,
    pub processed: bool,
}

#[derive(Deserialize)]
struct ImportedEvent {
    kind: String,
    stripe_object: String,
    event_created_at: i64,
    processed: bool,
}

pub(crate) struct RecordEvent;

impl Mutation for RecordEvent {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 13;
    type Input = Event;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, mut input: Event) -> Result<MutationResult<bool>> {
        let key = serde_json::to_string(&[&input.id])?;
        if let Some(old) = ledger::prior::<ImportedEvent>(ctx, "crab_billing_webhooks", key)? {
            if old.kind != input.kind
                || old.stripe_object != input.object
                || old.event_created_at != input.created
            {
                return Ok(MutationResult::Success(false));
            }
            input.processed |= old.processed;
        }
        // Event IDs outlive the Cell request replay window. A second delivery
        // must never clear completion or change the object being reconciled.
        let result = ctx.query(
            "INSERT INTO billing_events(event,kind,stripe_object,created,received_ms,processed)
             VALUES(?,?,?,?,?,?) ON CONFLICT(event) DO UPDATE
             SET processed=max(processed,excluded.processed)
             WHERE kind=excluded.kind AND stripe_object=excluded.stripe_object
               AND created=excluded.created RETURNING processed",
            &[
                Text(input.id),
                Text(input.kind),
                Text(input.object),
                Integer(input.created),
                Integer(ctx.now_ms()),
                Integer(i64::from(input.processed)),
            ],
        )?;
        Ok(MutationResult::Success(!result.rows.is_empty()))
    }
}

pub(crate) struct Seal;

impl Mutation for Seal {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 14;
    type Input = (Uuid, String, String, UsageRow);
    type Output = Option<UsageRow>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, customer, evidence, usage): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let identity = [
            key(payer)?,
            Integer(usage.period_start),
            Text(customer),
            Text(evidence),
        ];
        let mut params = identity.to_vec();
        params.push(Text(serde_json::to_string(&usage)?));
        ctx.query(
            "INSERT INTO billing_seals(organization,period,customer,evidence,usage)
             VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
            &params,
        )?;
        let result = ctx.query(
            "SELECT usage FROM billing_seals WHERE organization=? AND period=? AND customer=? AND evidence=?",
            &identity,
        )?;
        let saved = match result.rows.first().map(Vec::as_slice) {
            Some([Text(saved)]) => Some(serde_json::from_str::<UsageRow>(saved)?),
            None => None,
            _ => return Err(Error::SchemaUnavailable),
        };
        Ok(MutationResult::Success(
            saved.filter(|saved| saved == &usage),
        ))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Operation {
    pub payer: Uuid,
    pub period: i64,
    pub step: String,
    pub digest: String,
    pub started: i64,
    pub receipt: Option<String>,
}

#[derive(Deserialize)]
struct ImportedOperation {
    request_digest: String,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    stripe_draft: Option<String>,
    stripe_invoice_item: Option<String>,
}

pub(crate) struct Journal;

impl Mutation for Journal {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 15;
    type Input = Operation;
    type Output = Option<bool>;

    fn execute(
        ctx: &mut Transaction<'_>,
        mut input: Operation,
    ) -> Result<MutationResult<Self::Output>> {
        // A restored database may have lost its first attempt. Never restart
        // Stripe's idempotency window or forget a previously identified item.
        let now = ctx.now_ms() / 1000;
        let dispatch = input.receipt.is_none();
        // jsonb_build_array formats this UUID, integer and constrained step
        // with one space after each comma. Keep the lookup on the primary key.
        let row = format!(r#"["{}", {}, "{}"]"#, input.payer, input.period, input.step);
        if let Some(old) =
            ledger::prior::<ImportedOperation>(ctx, "crab_billing_invoice_operations", row)?
        {
            if old.request_digest != input.digest {
                return Ok(MutationResult::Success(None));
            }
            input.started = input.started.min(old.started_at.unix_timestamp());
            if let Some(id) = old.stripe_draft.or(old.stripe_invoice_item) {
                if input.receipt.as_ref().is_some_and(|seen| seen != &id) {
                    return Ok(MutationResult::Success(None));
                }
                input.receipt = Some(id);
            }
        }
        let result = ctx.query(
            "INSERT INTO billing_operations(organization,period,step,digest,started,receipt)
             VALUES(?,?,?,?,?,?) ON CONFLICT(organization,period,step) DO UPDATE SET
               started=min(started,excluded.started),receipt=coalesce(receipt,excluded.receipt)
             WHERE digest=excluded.digest AND (receipt IS NULL OR excluded.receipt IS NULL
               OR receipt=excluded.receipt) RETURNING started,receipt",
            &[
                key(input.payer)?,
                Integer(input.period),
                Text(input.step),
                Text(input.digest),
                Integer(now.min(input.started)),
                input.receipt.map_or(Null, Text),
            ],
        )?;
        let decision = match result.rows.first().map(Vec::as_slice) {
            None => None,
            Some([Integer(started), receipt]) => Some(
                now.saturating_sub(*started) < RECOVERY_SECONDS
                    && (!dispatch || matches!(receipt, Null)),
            ),
            _ => return Err(Error::SchemaUnavailable),
        };
        Ok(MutationResult::Success(decision))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Payment {
    pub payer: Uuid,
    pub period: i64,
    pub invoice: Option<String>,
    pub total: i64,
    pub status: String,
    pub next: Option<i64>,
    pub issue: Option<String>,
    pub issue_at: i64,
}

pub(crate) struct Reconcile;

impl Mutation for Reconcile {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 16;
    type Input = Payment;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, p: Payment) -> Result<MutationResult<bool>> {
        // Reconciliation also runs for invoices issued before migration.
        // A stale GET or a restored ledger must never reopen a settled invoice.
        let result = ctx.query(
            "INSERT INTO billing_invoices(organization,period,invoice,total,status,next_payment,issue,issue_at)
             VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(organization,period) DO UPDATE SET
               status=excluded.status,next_payment=excluded.next_payment,
               issue=CASE WHEN excluded.status<>'open' THEN NULL
                          WHEN excluded.issue_at>=issue_at THEN excluded.issue ELSE issue END,
               issue_at=max(issue_at,excluded.issue_at)
             WHERE invoice IS excluded.invoice AND total=excluded.total AND
               (status='open' OR status=excluded.status OR
                (status='uncollectible' AND excluded.status IN ('paid','void')))
             RETURNING status",
            &[key(p.payer)?,Integer(p.period),p.invoice.map_or(Null, Text),Integer(p.total),
              Text(p.status),p.next.map_or(Null,Integer),p.issue.map_or(Null,Text),Integer(p.issue_at)],
        )?;
        Ok(MutationResult::Success(!result.rows.is_empty()))
    }
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = (i64, String, i64);
    type Output = Vec<(i64, Event)>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (after, event, until): Self::Input,
    ) -> Result<Self::Output> {
        let rows = ctx
            .query(
                "SELECT received_ms,event,kind,stripe_object,created FROM billing_events
             WHERE processed=0 AND (received_ms,event)>(?,?) AND received_ms<=?
             ORDER BY received_ms,event LIMIT 128",
                &[Integer(after), Text(event), Integer(until)],
            )?
            .rows;
        rows.into_iter()
            .map(|row| {
                let [
                    Integer(received),
                    Text(id),
                    Text(kind),
                    Text(object),
                    Integer(created),
                ] = <[_; 5]>::try_from(row).map_err(|_| Error::SchemaUnavailable)?
                else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok((
                    received,
                    Event {
                        id,
                        kind,
                        object,
                        created,
                        processed: false,
                    },
                ))
            })
            .collect()
    }
}
