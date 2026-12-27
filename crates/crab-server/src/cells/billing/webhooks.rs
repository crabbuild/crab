//! Durable Stripe deliveries. Only the current claimant may finish a delivery.
use super::*;
use SqlValue::{Integer, Text};

#[derive(Serialize, Deserialize)]
pub(crate) struct Event {
    pub id: String,
    pub kind: String,
    pub object: String,
    pub created: i64,
}

#[derive(Deserialize)]
struct ImportedEvent {
    kind: String,
    stripe_object: String,
    event_created_at: i64,
    processed: bool,
}

fn record(
    ctx: &Transaction<'_>,
    event: Event,
    received: i64,
    retry: i64,
    mut processed: bool,
) -> Result<bool> {
    let key = serde_json::to_string(&[&event.id])?;
    if let Some(old) = ledger::prior::<ImportedEvent>(ctx, "crab_billing_webhooks", key)? {
        if old.kind != event.kind
            || old.stripe_object != event.object
            || old.event_created_at != event.created
        {
            return Ok(false);
        }
        processed |= old.processed;
    }
    // Redelivery never resets a claim, backoff or original receipt time.
    let result = ctx.query(
        "INSERT INTO billing_events(event,kind,stripe_object,created,received_ms,retry_ms,processed)
         VALUES(?,?,?,?,?,?,?) ON CONFLICT(event) DO UPDATE
         SET processed=max(processed,excluded.processed),
             received_ms=min(received_ms,excluded.received_ms),
             retry_ms=CASE WHEN retry_ms=0 THEN excluded.retry_ms ELSE retry_ms END
         WHERE kind=excluded.kind AND stripe_object=excluded.stripe_object
           AND created=excluded.created RETURNING processed",
        &[Text(event.id), Text(event.kind), Text(event.object), Integer(event.created),
          Integer(received), Integer(retry), Integer(i64::from(processed))],
    )?;
    Ok(!result.rows.is_empty())
}

pub(crate) struct RecordEvent;

impl Mutation for RecordEvent {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 13;
    type Input = Event;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, event: Event) -> Result<MutationResult<bool>> {
        Ok(MutationResult::Success(record(
            ctx,
            event,
            ctx.now_ms(),
            ctx.now_ms(),
            false,
        )?))
    }
}

pub(crate) struct Import;

pub(crate) const PAGE: usize = 128;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 19;
    type Input = Vec<(Event, i64, i64, bool)>;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, page: Self::Input) -> Result<MutationResult<()>> {
        let done = page.len() < PAGE;
        for (event, received, retry, processed) in page {
            if !record(ctx, event, received, retry, processed)? {
                return Err(Error::Invalid(
                    "conflicting Stripe delivery during migration",
                ));
            }
        }
        if done {
            ctx.query(
                "UPDATE billing_import SET traffic_ready=1 WHERE singleton=1",
                &[],
            )?;
        }
        Ok(MutationResult::Success(()))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Queue {
    pub imported: bool,
    pub checkout_ready: bool,
    pub service_ready: bool,
    pub meter_ready: bool,
    pub stale_delivery: bool,
    pub stalled_seconds: i64,
    pub checkout_due: bool,
    pub due: bool,
    pub age_seconds: i64,
    pub invoice_age_seconds: i64,
}

pub(crate) struct InspectQueue;

impl Read for InspectQueue {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = ();
    type Output = Queue;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Queue> {
        let result = ctx.query(
            "SELECT EXISTS(SELECT 1 FROM billing_import WHERE traffic_ready=1),
               EXISTS(SELECT 1 FROM billing_import WHERE checkout_ready=1),
               EXISTS(SELECT 1 FROM billing_import WHERE service_ready=1),
               EXISTS(SELECT 1 FROM billing_checkout WHERE ready=0 AND refresh_ms<=?1),
               EXISTS(SELECT 1 FROM billing_events WHERE processed=0 AND retry_ms<=?1),
               coalesce((SELECT min(received_ms) FROM billing_events WHERE processed=0),?1),
               coalesce((SELECT min(started) FROM billing_operations WHERE unresolved=1),?1/1000),
               EXISTS(SELECT 1 FROM billing_import WHERE meter_ready=1),
               EXISTS(SELECT 1 FROM billing_deliveries WHERE terminal=0 AND incomplete=0 AND checkpoint_us<?2),
               coalesce((SELECT (?1*1000-min(checkpoint_us))/1000000 FROM billing_deliveries
                            WHERE terminal=0 AND export=0 AND checkpoint_us<?2),0)",
            &[Integer(ctx.now_ms()),Integer(ctx.now_ms()*1000-crate::billing::delivery::STALE_CHECKPOINT_SECONDS*1_000_000)],
        )?;
        let Some(
            [
                Integer(ready),
                Integer(checkout),
                Integer(service),
                Integer(refresh),
                Integer(due),
                Integer(oldest),
                Integer(invoice),
                Integer(meter),
                Integer(stale),
                Integer(stalled),
            ],
        ) = result.rows.first().map(Vec::as_slice)
        else {
            return Err(Error::SchemaUnavailable);
        };
        Ok(Queue {
            imported: *ready == 1,
            checkout_ready: *checkout == 1,
            service_ready: *service == 1,
            meter_ready: *meter == 1,
            stale_delivery: *stale == 1,
            stalled_seconds: *stalled,
            checkout_due: *refresh == 1,
            due: *due == 1,
            invoice_age_seconds: (ctx.now_ms() / 1000).saturating_sub(*invoice).max(0),
            age_seconds: ctx.now_ms().saturating_sub(*oldest).max(0) / 1000,
        })
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 17;
    type Input = Uuid;
    type Output = Option<Event>;

    fn execute(ctx: &mut Transaction<'_>, claim: Uuid) -> Result<MutationResult<Self::Output>> {
        // A crashed worker loses its lease. Reconciliation fetches current
        // Stripe state and uses the same idempotency keys on every attempt.
        let result = ctx.query(
            "UPDATE billing_events SET claim=?,retry_ms=? WHERE event=(
                SELECT event FROM billing_events WHERE processed=0 AND retry_ms<=?
                ORDER BY retry_ms,event LIMIT 1)
             RETURNING event,kind,stripe_object,created",
            &[
                key(claim)?,
                Integer(ctx.now_ms() + 300_000),
                Integer(ctx.now_ms()),
            ],
        )?;
        let Some(row) = result.rows.into_iter().next() else {
            return Ok(MutationResult::Success(None));
        };
        let [Text(id), Text(kind), Text(object), Integer(created)] =
            <[_; 4]>::try_from(row).map_err(|_| Error::SchemaUnavailable)?
        else {
            return Err(Error::SchemaUnavailable);
        };
        Ok(MutationResult::Success(Some(Event {
            id,
            kind,
            object,
            created,
        })))
    }
}

pub(crate) struct Finish;

impl Mutation for Finish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 18;
    type Input = (String, Uuid, bool);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (event, claim, success): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let result = ctx.query(
            "UPDATE billing_events SET processed=?,claim=NULL,retry_ms=?
             WHERE event=? AND claim=? AND processed=0 RETURNING processed",
            &[
                Integer(i64::from(success)),
                Integer(ctx.now_ms() + 60_000),
                Text(event),
                key(claim)?,
            ],
        )?;
        Ok(MutationResult::Success(!result.rows.is_empty()))
    }
}

#[cfg(test)]
pub(crate) struct Receipts;

#[cfg(test)]
impl Read for Receipts {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 5;
    type Input = (String, String, String);
    type Output = Vec<bool>;

    fn execute(ctx: &mut Transaction<'_>, (id, kind, object): Self::Input) -> Result<Vec<bool>> {
        ctx.query(
            "SELECT processed FROM billing_events WHERE event=? OR (kind=? AND stripe_object=?)",
            &[Text(id), Text(kind), Text(object)],
        )?
        .rows
        .into_iter()
        .map(|row| match row.as_slice() {
            [Integer(value)] => Ok(*value == 1),
            _ => Err(Error::SchemaUnavailable),
        })
        .collect()
    }
}
