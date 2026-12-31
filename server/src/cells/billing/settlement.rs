//! Reconciliation of issued invoices and their Stripe corrections.
use super::*;
use crate::billing::BillingInvoice;
use SqlValue::{Blob, Integer, Text};

pub(crate) struct Binding;

impl Read for Binding {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 27;
    type Input = String;
    type Output = Option<(Uuid, i64, String, i64)>;

    fn execute(ctx: &mut Transaction<'_>, id: String) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT i.organization,i.period,a.customer,i.total FROM billing_invoices i
            JOIN billing_checkout a USING(organization) WHERE i.invoice=?",
            &[Text(id)],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Blob(p), Integer(start), Text(customer), Integer(total)]) => Ok(Some((
                Uuid::from_slice(p).map_err(|_| Error::SchemaUnavailable)?,
                *start,
                customer.clone(),
                *total,
            ))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Credit {
    pub note: String,
    pub invoice: String,
    pub amount: i64,
    pub created: i64,
    pub voided: bool,
    pub links: Vec<(String, i64)>,
}

pub(crate) struct Note;

impl Mutation for Note {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 46;
    type Input = Credit;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, v: Credit) -> Result<MutationResult<()>> {
        let note = Text(v.note);
        let saved = ctx.query(
            "INSERT INTO billing_credits(note,invoice,amount,created,voided) VALUES(?,?,?,?,?)
            ON CONFLICT(note) DO UPDATE SET voided=voided OR excluded.voided
            WHERE (invoice,amount,created)=(excluded.invoice,excluded.amount,excluded.created)",
            &[
                note.clone(),
                Text(v.invoice),
                Integer(v.amount),
                Integer(v.created),
                Integer(v.voided.into()),
            ],
        )?;
        if saved.rows_affected != 1 {
            return Err(Error::Invalid("conflicting credit note"));
        }
        let expected = v.links.len() as i64;
        let mut left = v.amount;
        for (id, amount) in v.links {
            let linked=ctx.query("INSERT INTO billing_refunds(note,refund,amount) VALUES(?,?,?)
                ON CONFLICT(note,refund) DO UPDATE SET amount=excluded.amount WHERE amount=excluded.amount",
                &[note.clone(),Text(id),Integer(amount)])?;
            if linked.rows_affected != 1 || amount > left {
                return Err(Error::Invalid("conflicting credit refund"));
            }
            left -= amount;
        }
        let count = ctx.query("SELECT count(*) FROM billing_refunds WHERE note=?", &[note])?;
        if count.rows != [vec![Integer(expected)]] {
            return Err(Error::Invalid("incomplete credit refunds"));
        }
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Adjustment {
    pub id: String,
    pub invoice: String,
    pub payment: String,
    pub charge: String,
    pub kind: String,
    pub amount: i64,
    pub created: i64,
    pub status: String,
    pub balances: Vec<Balance>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Balance {
    pub id: String,
    pub currency: String,
    pub amount: i64,
    pub fee: i64,
    pub net: i64,
}

pub(crate) struct Revision;

impl Read for Revision {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 28;
    type Input = String;
    type Output = i64;

    fn execute(ctx: &mut Transaction<'_>, id: String) -> Result<i64> {
        let rows = ctx.query(
            "SELECT revision FROM billing_adjustments WHERE adjustment=?",
            &[Text(id)],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(0),
            Some([Integer(n)]) => Ok(*n),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 47;
    type Input = (i64, Adjustment);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (revision, v): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let id = Text(v.id);
        let changed=ctx.query("INSERT INTO billing_adjustments(adjustment,invoice,payment,charge,kind,amount,created,status)
            VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(adjustment) DO UPDATE SET status=excluded.status,revision=revision+1
            WHERE revision=? AND (invoice,payment,charge,kind,amount,created)=
                (excluded.invoice,excluded.payment,excluded.charge,excluded.kind,excluded.amount,excluded.created)",
            &[id.clone(),Text(v.invoice),Text(v.payment),Text(v.charge),Text(v.kind),Integer(v.amount),Integer(v.created),Text(v.status),Integer(revision)])?;
        if changed.rows_affected != 1 {
            return Ok(MutationResult::Success(false));
        }
        for b in v.balances {
            let saved=ctx.query("INSERT INTO billing_dispute_balances(id,dispute,currency,amount,fee,net) VALUES(?,?,?,?,?,?)
                ON CONFLICT(id) DO UPDATE SET net=excluded.net
                WHERE (dispute,currency,amount,fee,net)=(excluded.dispute,excluded.currency,excluded.amount,excluded.fee,excluded.net)",
                &[Text(b.id),id.clone(),Text(b.currency),Integer(b.amount),Integer(b.fee),Integer(b.net)])?;
            if saved.rows_affected != 1 {
                return Err(Error::Invalid("conflicting dispute balance"));
            }
        }
        Ok(MutationResult::Success(true))
    }
}

#[cfg(test)]
pub(crate) struct HasBalance;

#[cfg(test)]
impl Read for HasBalance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 29;
    type Input = String;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, id: String) -> Result<bool> {
        Ok(!ctx
            .query(
                "SELECT 1 FROM billing_dispute_balances WHERE dispute=? LIMIT 1",
                &[Text(id)],
            )?
            .rows
            .is_empty())
    }
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 30;
    type Input = (Uuid, Option<i64>, i64);
    type Output = Vec<BillingInvoice>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, before, limit): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT i.period,i.status,i.total,i.next_payment,i.issue,
             coalesce((SELECT sum(amount) FROM billing_credits n WHERE n.invoice=i.invoice AND NOT n.voided),0),
             coalesce((SELECT sum(max(r.amount-coalesce((SELECT sum(l.amount) FROM billing_refunds l
                 JOIN billing_credits n USING(note) WHERE l.refund=r.adjustment AND n.invoice=i.invoice AND NOT n.voided),0),0))
                 FROM billing_adjustments r WHERE r.invoice=i.invoice AND r.kind='refund' AND r.status='succeeded'),0),
             d.status,d.amount
             FROM billing_invoices i LEFT JOIN billing_adjustments d ON d.adjustment=(
                SELECT adjustment FROM billing_adjustments a WHERE a.invoice=i.invoice AND a.kind='dispute'
                ORDER BY (a.status IN ('won','lost','warning_closed','prevented')),created DESC,adjustment DESC LIMIT 1)
             WHERE i.organization=? AND i.period<? AND i.status IN ('open','paid','void','uncollectible')
             ORDER BY i.period DESC LIMIT ?",&[key(payer)?,Integer(before.unwrap_or(i64::MAX)),Integer(limit)])?;
        rows.rows
            .iter()
            .map(|row| {
                let [
                    Integer(start),
                    Text(status),
                    Integer(total),
                    next,
                    issue,
                    Integer(credit),
                    Integer(refund),
                    dispute,
                    amount,
                ] = row.as_slice()
                else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok(BillingInvoice {
                    period_start: *start,
                    period_end: meter::month(*start)?.end,
                    status: status.clone(),
                    total_cents: *total,
                    credited_cents: *credit,
                    standalone_refund_cents: *refund,
                    dispute_status: usage::text(dispute)?,
                    disputed_cents: usage::number(amount)?,
                    next_payment_at: usage::number(next)?,
                    payment_issue: usage::text(issue)?,
                })
            })
            .collect()
    }
}

pub(crate) struct Open;

impl Read for Open {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 31;
    type Input = (Uuid, i64);
    type Output = Option<(String, String, i64)>;

    fn execute(ctx: &mut Transaction<'_>, (payer, start): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT i.invoice,a.customer,i.total FROM billing_invoices i
            JOIN billing_checkout a USING(organization) WHERE i.organization=? AND i.period=? AND i.status='open'",
            &[key(payer)?,Integer(start)])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(id), Text(customer), Integer(total)]) => {
                Ok(Some((id.clone(), customer.clone(), *total)))
            }
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 32;
    type Input = ();
    type Output = Option<String>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT invoice FROM billing_invoices WHERE invoice IS NOT NULL AND refresh_ms<=?
            ORDER BY refresh_ms,invoice LIMIT 1",
            &[Integer(ctx.now_ms())],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(id)]) => Ok(Some(id.clone())),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 48;
    type Input = String;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, id: String) -> Result<MutationResult<bool>> {
        let changed = ctx.query(
            "UPDATE billing_invoices SET refresh_ms=?1+CASE WHEN status IN ('open','uncollectible')
            THEN 300000 ELSE 86400000 END WHERE invoice=?2 AND refresh_ms<=?1",
            &[Integer(ctx.now_ms()), Text(id)],
        )?;
        Ok(MutationResult::Success(changed.rows_affected == 1))
    }
}
