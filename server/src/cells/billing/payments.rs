//! Native sealed usage and outbound idempotency records.
use super::*;
use crate::billing::{RECOVERY_SECONDS, UsageRow};
use SqlValue::{Integer, Null, Text};

#[derive(Serialize, Deserialize)]
pub(crate) struct Merchant {
    pub account: String,
    pub ready: bool,
}

pub(crate) struct Startup;

impl Read for Startup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 63;
    type Input = ();
    type Output = Option<Merchant>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let rows=ctx.query("SELECT merchant,checkout_ready AND service_ready AND meter_ready AND inventory_ready AND headers_ready AND history_ready AND traffic_ready
            FROM billing_import WHERE singleton=1",&[])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(account), Integer(ready)]) => Ok(Some(Merchant {
                account: account.clone(),
                ready: *ready == 1,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Provision;

impl Mutation for Provision {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 86;
    type Input = String;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, account: String) -> Result<MutationResult<()>> {
        ctx.query("INSERT INTO billing_import(singleton,merchant,checkout_ready,service_ready,meter_ready,inventory_ready,headers_ready,history_ready,traffic_ready)
            VALUES(1,?,1,1,1,1,1,1,1) ON CONFLICT(singleton) DO NOTHING",&[Text(account.clone())])?;
        if !Startup::execute(ctx, ())?.is_some_and(|m| m.ready && m.account == account) {
            return Err(Error::Invalid(
                "billing merchant is unready or belongs to another account",
            ));
        }
        Ok(MutationResult::Success(()))
    }
}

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

#[derive(Deserialize)]
struct ImportedPeriod {
    period_end: i64,
    active_start: i64,
    active_end: i64,
    // Deserialize the PostgreSQL numeric token directly. Going through a
    // JSON Value would round large byte-second counts to floating point.
    stored_byte_seconds: i128,
    downloaded_bytes: i64,
    measured_through: i64,
    coverage_digest: Option<String>,
}

#[derive(Deserialize)]
struct ImportedAccount {
    stripe_customer: Option<String>,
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
        let period = format!(r#"["{payer}", {}]"#, usage.period_start);
        if let Some(old) = ledger::prior::<ImportedPeriod>(ctx, "crab_billing_periods", period)?
            && let Some(digest) = old.coverage_digest
            && (digest != evidence
                || old.period_end != usage.period_end
                || old.active_start != usage.active_start
                || old.active_end != usage.active_end
                || old.stored_byte_seconds.to_string() != usage.stored_byte_seconds
                || old.downloaded_bytes != usage.downloaded_bytes
                || old.measured_through != usage.measured_through)
        {
            return Ok(MutationResult::Success(None));
        }
        let account = format!(r#"["{payer}"]"#);
        if let Some(old) = ledger::prior::<ImportedAccount>(ctx, "crab_billing_accounts", account)?
            && old.stripe_customer.is_some_and(|id| id != customer)
        {
            return Ok(MutationResult::Success(None));
        }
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
        let prefix = match input.step.as_str() {
            "draft" => "in_",
            "line-team" | "line-storage" | "line-downloads" => "ii_",
            "finalize" if dispatch => "",
            _ => return Err(Error::Invalid("invalid invoice step")),
        };
        if input
            .receipt
            .as_ref()
            .is_some_and(|id| !crate::billing::stripe::valid_id(id, prefix))
        {
            return Err(Error::Invalid("invalid invoice receipt"));
        }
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
            "INSERT INTO billing_operations(organization,period,step,digest,started,receipt,unresolved)
             VALUES(?1,?2,?3,?4,?5,?6,NOT EXISTS(
                SELECT 1 FROM billing_invoices WHERE organization=?1 AND period=?2)) ON CONFLICT(organization,period,step) DO UPDATE SET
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
                          WHEN excluded.issue_at=0 THEN coalesce(excluded.issue,issue)
                          WHEN excluded.issue_at>issue_at OR (excluded.issue_at=issue_at AND excluded.issue='action_required')
                          THEN excluded.issue ELSE issue END,
               issue_at=max(issue_at,excluded.issue_at)
             WHERE invoice IS excluded.invoice AND total=excluded.total AND
               (status='open' OR status=excluded.status OR
                (status='uncollectible' AND excluded.status IN ('paid','void')))
             RETURNING status",
            &[key(p.payer)?,Integer(p.period),p.invoice.map_or(Null, Text),Integer(p.total),
              Text(p.status),p.next.map_or(Null,Integer),p.issue.map_or(Null,Text),Integer(p.issue_at)],
        )?;
        if !result.rows.is_empty() {
            ctx.query(
                "UPDATE billing_seals SET collect_ms=NULL WHERE organization=? AND period=?",
                &[key(p.payer)?, Integer(p.period)],
            )?;
            resolve(ctx, p.payer, p.period)?;
        }
        Ok(MutationResult::Success(!result.rows.is_empty()))
    }
}

fn resolve(ctx: &Transaction<'_>, payer: Uuid, period: i64) -> Result<()> {
    ctx.query("UPDATE billing_operations SET unresolved=0 WHERE organization=? AND period=? AND unresolved=1",
        &[key(payer)?,Integer(period)])?;
    Ok(())
}

pub(crate) struct Attempts;

impl Read for Attempts {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 16;
    type Input = (Uuid, i64);
    type Output = Vec<Operation>;

    fn execute(ctx: &mut Transaction<'_>, (payer, period): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT step,digest,started,receipt FROM billing_operations WHERE organization=? AND period=?",
            &[key(payer)?,Integer(period)])?;
        rows.rows
            .into_iter()
            .map(|row| {
                let [Text(step), Text(digest), Integer(started), receipt] = row.as_slice() else {
                    return Err(Error::SchemaUnavailable);
                };
                let receipt = match receipt {
                    Text(id) => Some(id.clone()),
                    Null => None,
                    _ => return Err(Error::SchemaUnavailable),
                };
                Ok(Operation {
                    payer,
                    period,
                    step: step.clone(),
                    digest: digest.clone(),
                    started: *started,
                    receipt,
                })
            })
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Imported {
    pub customer: String,
    pub evidence: String,
    pub usage: UsageRow,
    pub operation: Operation,
    pub issued: bool,
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 34;
    type Input = Vec<Imported>;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, rows: Self::Input) -> Result<MutationResult<()>> {
        if ctx
            .query("SELECT 1 FROM billing_import WHERE service_ready=0", &[])?
            .rows
            .is_empty()
        {
            return Ok(MutationResult::Success(()));
        }
        for row in rows {
            let payer = row.operation.payer;
            let period = row.operation.period;
            // No imported attempt may be replayed against different quantities.
            let seal = (payer, row.customer, row.evidence, row.usage);
            if !matches!(Seal::execute(ctx, seal)?, MutationResult::Success(Some(_)))
                || !matches!(
                    Journal::execute(ctx, row.operation)?,
                    MutationResult::Success(Some(_))
                )
            {
                return Err(Error::Invalid(
                    "conflicting Stripe operation during migration",
                ));
            }
            if row.issued {
                resolve(ctx, payer, period)?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}
