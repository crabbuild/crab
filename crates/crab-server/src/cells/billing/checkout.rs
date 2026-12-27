//! One consent attempt per payer. Persist Stripe idempotency keys before I/O.
use super::*;
use SqlValue::{Blob, Integer, Null, Text};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Setup {
    pub organization: Uuid,
    pub actor: Uuid,
    pub attempt: Uuid,
    pub created: i64,
    pub customer: Option<String>,
    pub session: Option<String>,
    pub ready: bool,
}

pub(super) fn insert(ctx: &Transaction<'_>, setup: Setup, refresh: Option<i64>) -> Result<()> {
    ctx.query(
        "INSERT INTO billing_checkout(organization,actor,attempt,created,customer,session,ready,refresh_ms)
         VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(organization) DO NOTHING",
        &[key(setup.organization)?, key(setup.actor)?, key(setup.attempt)?,Integer(setup.created),
          setup.customer.map_or(Null,Text),setup.session.map_or(Null,Text),
          Integer(i64::from(setup.ready)),refresh.map_or(Null,Integer)],
    )?;
    Ok(())
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 24;
    type Input = Vec<(Setup, Option<i64>)>;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, page: Self::Input) -> Result<MutationResult<()>> {
        if !ctx
            .query("SELECT 1 FROM billing_import WHERE checkout_ready=0", &[])?
            .rows
            .is_empty()
        {
            let last = page.len() < webhooks::PAGE;
            for (setup, refresh) in page {
                insert(ctx, setup, refresh)?;
            }
            if last {
                ctx.query(
                    "UPDATE billing_import SET checkout_ready=1 WHERE singleton=1",
                    &[],
                )?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct ByPayer;

impl Read for ByPayer {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 10;
    type Input = Uuid;
    type Output = Option<Setup>;

    fn execute(ctx: &mut Transaction<'_>, organization: Uuid) -> Result<Self::Output> {
        load(ctx, organization)
    }
}

pub(crate) struct BySession;

impl Read for BySession {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 9;
    type Input = String;
    type Output = Option<Setup>;

    fn execute(ctx: &mut Transaction<'_>, session: String) -> Result<Self::Output> {
        let row = ctx.query(
            "SELECT organization FROM billing_checkout WHERE session=?",
            &[Text(session)],
        )?;
        match row.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Blob(payer)]) => load(
                ctx,
                Uuid::from_slice(payer).map_err(|_| Error::SchemaUnavailable)?,
            ),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

fn load(ctx: &Transaction<'_>, organization: Uuid) -> Result<Option<Setup>> {
    let result=ctx.query("SELECT actor,attempt,created,customer,session,ready FROM billing_checkout WHERE organization=?",&[key(organization)?])?;
    let Some(row) = result.rows.first() else {
        return Ok(None);
    };
    let [
        Blob(actor),
        Blob(attempt),
        Integer(created),
        customer,
        session,
        Integer(ready),
    ] = row.as_slice()
    else {
        return Err(Error::SchemaUnavailable);
    };
    let text = |value: &SqlValue| match value {
        Null => Ok(None),
        Text(s) => Ok(Some(s.clone())),
        _ => Err(Error::SchemaUnavailable),
    };
    Ok(Some(Setup {
        organization,
        actor: Uuid::from_slice(actor).map_err(|_| Error::SchemaUnavailable)?,
        attempt: Uuid::from_slice(attempt).map_err(|_| Error::SchemaUnavailable)?,
        created: *created,
        customer: text(customer)?,
        session: text(session)?,
        ready: *ready == 1,
    }))
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Change {
    Begin { actor: Uuid },
    Replace { expired: String, next: Uuid },
    Customer(String),
    Session { customer: String, session: String },
    Expired(String),
    Confirm { customer: String, session: String },
    Projected(String),
}

pub(crate) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 25;
    type Input = (Uuid, Uuid, Change);
    type Output = Option<Setup>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (organization, attempt, change): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        let payer = key(organization)?;
        let id = key(attempt)?;
        let now = ctx.now_ms();
        let changed=match change {
            Change::Begin{actor}=>{
                insert(ctx,Setup{organization,actor,attempt,created:now/1000,customer:None,session:None,ready:false},None)?;
                let setup=load(ctx,organization)?.filter(|s|s.actor==actor&&!s.ready);
                return Ok(MutationResult::Success(setup));
            }
            Change::Replace{expired,next}=>ctx.query(
                "UPDATE billing_checkout SET attempt=?,created=?,session=NULL,refresh_ms=NULL
                 WHERE organization=? AND attempt=? AND session=? AND ready=0",
                &[key(next)?,Integer(now/1000),payer,id,Text(expired)],
            )?,
            Change::Customer(customer)=>ctx.query(
                "UPDATE billing_checkout SET customer=?1 WHERE organization=?2 AND attempt=?3
                 AND (customer IS NULL OR customer=?1) AND ready=0",
                &[Text(customer),payer,id],
            )?,
            Change::Session{customer,session}=>ctx.query(
                "UPDATE billing_checkout SET session=?1,refresh_ms=?2 WHERE organization=?3
                 AND attempt=?4 AND customer=?5 AND (session IS NULL OR session=?1) AND ready=0",
                &[Text(session),Integer(now),payer,id,Text(customer)],
            )?,
            Change::Expired(session)=>ctx.query(
                "UPDATE billing_checkout SET refresh_ms=NULL WHERE organization=? AND attempt=? AND session=? AND ready=0",
                &[payer,id,Text(session)],
            )?,
            // Leave confirmed consent on the queue until activation can see it.
            // A crash between stores must never repeat the Stripe mutation.
            Change::Confirm{customer,session}=>ctx.query(
                "UPDATE billing_checkout SET ready=1,paid_ms=coalesce(paid_ms,?1),activate_ms=coalesce(activate_ms,?1)
                 WHERE organization=?2 AND attempt=?3 AND customer=?4 AND session=?5",
                &[Integer(now),payer,id,Text(customer),Text(session)],
            )?,
            Change::Projected(session)=>ctx.query(
                "UPDATE billing_checkout SET refresh_ms=NULL,paid_ms=coalesce(paid_ms,?1),
                     activate_ms=coalesce(activate_ms,?1)
                 WHERE organization=?2 AND attempt=?3 AND session=?4 AND ready=1",
                &[Integer(now),payer,id,Text(session)],
            )?,
        };
        let setup = if changed.rows_affected == 1 {
            load(ctx, organization)?
        } else {
            None
        };
        Ok(MutationResult::Success(setup))
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 26;
    type Input = ();
    type Output = Option<String>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<Self::Output>> {
        let rows = ctx.query(
            "UPDATE billing_checkout SET refresh_ms=? WHERE organization=(
               SELECT organization FROM billing_checkout WHERE refresh_ms<=?
               ORDER BY refresh_ms,organization LIMIT 1) RETURNING session",
            &[Integer(ctx.now_ms() + 60_000), Integer(ctx.now_ms())],
        )?;
        Ok(MutationResult::Success(
            match rows.rows.first().map(Vec::as_slice) {
                Some([Text(session)]) => Some(session.clone()),
                None => None,
                _ => return Err(Error::SchemaUnavailable),
            },
        ))
    }
}
