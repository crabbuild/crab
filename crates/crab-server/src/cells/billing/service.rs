//! Paid-service boundaries and their immutable deployment and ownership evidence.
use super::*;
use SqlValue::{Blob, Integer, Null, Text};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Account {
    pub observed_at: i64,
    pub stripe_customer: Option<String>,
    pub payment_ready: bool,
    pub activated_at: Option<i64>,
    pub cancellation_at: Option<i64>,
    pub export_ends_at: Option<i64>,
}

fn number(value: &SqlValue) -> Result<Option<i64>> {
    match value {
        Integer(n) => Ok(Some(*n)),
        Null => Ok(None),
        _ => Err(Error::SchemaUnavailable),
    }
}

pub(crate) struct Status;

impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 11;
    type Input = Uuid;
    type Output = Option<Account>;

    fn execute(ctx: &mut Transaction<'_>, payer: Uuid) -> Result<Self::Output> {
        let rows=ctx.query(
            "SELECT customer,ready,activated,cancellation,expires FROM billing_checkout WHERE organization=?",
            &[key(payer)?],
        )?;
        let Some(row) = rows.rows.first() else {
            return Ok(None);
        };
        let [customer, Integer(ready), activated, cancel, end] = row.as_slice() else {
            return Err(Error::SchemaUnavailable);
        };
        Ok(Some(Account {
            observed_at: ctx.now_ms() / 1000,
            stripe_customer: match customer {
                Text(v) => Some(v.clone()),
                Null => None,
                _ => return Err(Error::SchemaUnavailable),
            },
            payment_ready: *ready == 1,
            activated_at: number(activated)?,
            cancellation_at: number(cancel)?,
            export_ends_at: number(end)?,
        }))
    }
}

pub(crate) struct Expired;

impl Read for Expired {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 12;
    type Input = Vec<Uuid>;
    type Output = Vec<Uuid>;

    fn execute(ctx: &mut Transaction<'_>, payers: Vec<Uuid>) -> Result<Self::Output> {
        if payers.is_empty() {
            return Ok(Vec::new());
        }
        if payers.len() > 256 {
            return Err(Error::Invalid("too many billing payers"));
        }
        let placeholders = std::iter::repeat_n("?", payers.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT organization FROM billing_checkout WHERE organization IN ({placeholders}) AND expires<=?"
        );
        let mut args = payers.into_iter().map(key).collect::<Result<Vec<_>>>()?;
        args.push(Integer(ctx.now_ms() / 1000));
        ctx.query(&sql, &args)?
            .rows
            .iter()
            .map(|row| match row.as_slice() {
                [Blob(bytes)] => Uuid::from_slice(bytes).map_err(|_| Error::SchemaUnavailable),
                _ => Err(Error::SchemaUnavailable),
            })
            .collect()
    }
}

pub(crate) struct Qualification;

impl Read for Qualification {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 13;
    type Input = String;
    type Output = Option<String>;

    fn execute(ctx: &mut Transaction<'_>, fingerprint: String) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT digest FROM billing_deployment WHERE fingerprint=?",
            &[Text(fingerprint)],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(digest)]) => Ok(Some(digest.clone())),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

fn approve(
    ctx: &Transaction<'_>,
    fingerprint: String,
    digest: String,
    approved: i64,
) -> Result<bool> {
    let rows = ctx.query(
        "INSERT INTO billing_deployment(fingerprint,digest,approved_ms) VALUES(?,?,?)
         ON CONFLICT(fingerprint) DO UPDATE SET digest=excluded.digest
         WHERE digest=excluded.digest RETURNING approved_ms",
        &[Text(fingerprint), Text(digest), Integer(approved)],
    )?;
    Ok(!rows.rows.is_empty())
}

pub(crate) struct Approve;

impl Mutation for Approve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 27;
    type Input = (String, String);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (fingerprint, digest): Self::Input,
    ) -> Result<MutationResult<bool>> {
        Ok(MutationResult::Success(approve(
            ctx,
            fingerprint,
            digest,
            ctx.now_ms(),
        )?))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Evidence {
    pub organization: Uuid,
    pub actor: Uuid,
    pub attempt: Uuid,
    pub deployment: String,
    pub activated: i64,
    pub scopes: String,
}

fn record(ctx: &Transaction<'_>, e: Evidence) -> Result<()> {
    ctx.query(
        "INSERT INTO billing_activation(organization,attempt,actor,deployment,activated,scopes)
         VALUES(?,?,?,?,?,?)",
        &[
            key(e.organization)?,
            key(e.attempt)?,
            key(e.actor)?,
            Text(e.deployment),
            Integer(e.activated),
            Text(e.scopes),
        ],
    )?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Work {
    Activate(Uuid),
    Project(Uuid),
}

pub(crate) struct Next;

impl Read for Next {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 14;
    type Input = ();
    type Output = Option<Work>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let pending=ctx.query("SELECT organization FROM billing_checkout WHERE pending=1 ORDER BY organization LIMIT 1",&[])?;
        let id = |b: &[u8]| Uuid::from_slice(b).map_err(|_| Error::SchemaUnavailable);
        if let Some([Blob(payer)]) = pending.rows.first().map(Vec::as_slice) {
            return Ok(Some(Work::Project(id(payer)?)));
        }
        let due=ctx.query(
            "SELECT organization FROM billing_checkout WHERE activated IS NULL AND paid_ms IS NOT NULL
             AND activate_ms<=? AND refresh_ms IS NULL ORDER BY activate_ms,organization LIMIT 1",
            &[Integer(ctx.now_ms())],
        )?;
        match due.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Blob(payer)]) => Ok(Some(Work::Activate(id(payer)?))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Claim;

impl Mutation for Claim {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 28;
    type Input = Uuid;
    type Output = Option<(Uuid, Uuid)>;

    fn execute(ctx: &mut Transaction<'_>, payer: Uuid) -> Result<MutationResult<Self::Output>> {
        let now = ctx.now_ms();
        let rows=ctx.query(
            "UPDATE billing_checkout SET activate_ms=? WHERE organization=? AND activated IS NULL
             AND ready=1 AND paid_ms IS NOT NULL AND activate_ms<=? AND refresh_ms IS NULL RETURNING attempt,actor",
            &[Integer(now+10_000),key(payer)?,Integer(now)],
        )?;
        Ok(MutationResult::Success(
            match rows.rows.first().map(Vec::as_slice) {
                Some([Blob(attempt), Blob(actor)]) => Some((
                    Uuid::from_slice(attempt).map_err(|_| Error::SchemaUnavailable)?,
                    Uuid::from_slice(actor).map_err(|_| Error::SchemaUnavailable)?,
                )),
                None => None,
                _ => return Err(Error::SchemaUnavailable),
            },
        ))
    }
}

pub(crate) struct Activate;

impl Mutation for Activate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 29;
    type Input = Evidence;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, e: Evidence) -> Result<MutationResult<bool>> {
        if e.activated <= 0 || e.activated > ctx.now_ms() / 1000 {
            return Ok(MutationResult::Success(false));
        }
        // Admission runs on this same Cell. An earlier shadow transfer must
        // be terminal and quiet before its bytes can be excluded from rating.
        let applied = ctx.query(
            "UPDATE billing_checkout SET activated=?1,pending=1,activate_ms=NULL
             WHERE organization=?2 AND attempt=?3 AND actor=?4 AND ready=1 AND activated IS NULL
             AND paid_ms<=?1*1000 AND refresh_ms IS NULL
             AND NOT EXISTS(SELECT 1 FROM billing_deliveries WHERE organization=?2 AND export=0
                  AND (terminal=0 OR admitted_at>=?1 OR (confirmed_bytes>0 AND checkpoint_us>?1*1000000)))
             AND EXISTS(
                 SELECT 1 FROM billing_deployment WHERE fingerprint=?5 AND approved_ms<=?1*1000)",
            &[
                Integer(e.activated),
                key(e.organization)?,
                key(e.attempt)?,
                key(e.actor)?,
                Text(e.deployment.clone()),
            ],
        )?;
        if applied.rows_affected == 0 {
            return Ok(MutationResult::Success(false));
        }
        record(ctx, e)?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Cancel;

impl Mutation for Cancel {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 30;
    type Input = Uuid;
    type Output = Option<(i64, i64)>;

    fn execute(ctx: &mut Transaction<'_>, payer: Uuid) -> Result<MutationResult<Self::Output>> {
        let now = ctx.now_ms() / 1000;
        let (cutoff, expires) =
            crate::billing::service_deadlines(now).ok_or(Error::Invalid("invalid billing date"))?;
        let rows=ctx.query(
            "UPDATE billing_checkout SET cancellation=coalesce(cancellation,?),expires=coalesce(expires,?),pending=1
             WHERE organization=? AND activated<=? RETURNING cancellation,expires",
            &[Integer(cutoff),Integer(expires),key(payer)?,Integer(now)],
        )?;
        Ok(MutationResult::Success(
            match rows.rows.first().map(Vec::as_slice) {
                Some([Integer(start), Integer(end)]) => Some((*start, *end)),
                None => None,
                _ => return Err(Error::SchemaUnavailable),
            },
        ))
    }
}

pub(crate) struct Projected;

impl Mutation for Projected {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 31;
    type Input = (Uuid, i64, Option<i64>);
    type Output = ();

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, start, cancel): Self::Input,
    ) -> Result<MutationResult<()>> {
        // An activation acknowledgement can arrive after cancellation.
        ctx.query(
            "UPDATE billing_checkout SET pending=0 WHERE organization=? AND activated=? AND cancellation IS ?",
            &[key(payer)?,Integer(start),cancel.map_or(Null,Integer)],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Legacy {
    pub payer: Uuid,
    pub paid_ms: Option<i64>,
    pub retry_ms: i64,
    pub activated: Option<i64>,
    pub cancel: Option<i64>,
    pub end: Option<i64>,
}

fn install(ctx: &Transaction<'_>, row: Legacy) -> Result<()> {
    let changed = ctx.query(
        "UPDATE billing_checkout SET paid_ms=?,activate_ms=?,activated=?,cancellation=?,expires=?
         WHERE organization=?",
        &[
            row.paid_ms.map_or(Null, Integer),
            Integer(row.retry_ms),
            row.activated.map_or(Null, Integer),
            row.cancel.map_or(Null, Integer),
            row.end.map_or(Null, Integer),
            key(row.payer)?,
        ],
    )?;
    if changed.rows_affected != 1 {
        return Err(Error::Invalid("missing checkout during service import"));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Page {
    Deployments(Vec<(String, String, i64)>),
    Terms(Vec<Legacy>),
    Receipt(Evidence),
    Finish,
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 32;
    type Input = Page;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, page: Page) -> Result<MutationResult<()>> {
        if ctx
            .query(
                "SELECT 1 FROM billing_import WHERE service_ready=0 AND checkout_ready=1",
                &[],
            )?
            .rows
            .is_empty()
        {
            return Ok(MutationResult::Success(()));
        }
        match page {
            Page::Deployments(items) => {
                for (fp, digest, at) in items {
                    if !approve(ctx, fp, digest, at)? {
                        return Err(Error::Invalid("conflicting billing deployment"));
                    }
                }
            }
            Page::Terms(items) => {
                for item in items {
                    install(ctx, item)?;
                }
            }
            Page::Receipt(e) => {
                let saved = ctx.query(
                    "SELECT 1 FROM billing_activation WHERE organization=?",
                    &[key(e.organization)?],
                )?;
                if saved.rows.is_empty() {
                    record(ctx, e)?;
                }
            }
            Page::Finish => {
                ctx.query(
                    "UPDATE billing_import SET service_ready=1 WHERE singleton=1",
                    &[],
                )?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
pub(crate) struct Fixture;

#[cfg(test)]
impl Mutation for Fixture {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 33;
    type Input = (checkout::Setup, Legacy);
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, (setup, row): Self::Input) -> Result<MutationResult<()>> {
        let ready = setup.ready;
        checkout::insert(ctx, setup, None)?;
        ctx.query(
            "UPDATE billing_checkout SET ready=?,refresh_ms=NULL WHERE organization=?",
            &[Integer(i64::from(ready)), key(row.payer)?],
        )?;
        install(ctx, row)?;
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
pub(crate) struct Inspect;

#[cfg(test)]
impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 15;
    type Input = (Uuid, Uuid, i64);
    type Output = Option<String>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, actor, start): Self::Input,
    ) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT r.scopes FROM billing_activation r JOIN billing_checkout a USING(organization)
             JOIN billing_deployment d ON d.fingerprint=r.deployment
             WHERE r.organization=? AND r.actor=? AND r.activated=? AND r.activated=a.activated
               AND a.paid_ms<=r.activated*1000 AND d.approved_ms<=r.activated*1000",
            &[key(payer)?, key(actor)?, Integer(start)],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(s)]) => Ok(Some(s.clone())),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Payers;

impl Read for Payers {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 49;
    type Input = Option<Uuid>;
    type Output = Vec<Uuid>;

    fn execute(ctx: &mut Transaction<'_>, after: Self::Input) -> Result<Self::Output> {
        let lower = after
            .map(key)
            .transpose()?
            .unwrap_or_else(|| Blob(Vec::new()));
        ctx.query("SELECT organization FROM billing_checkout WHERE organization>? ORDER BY organization LIMIT ?",
            &[lower,Integer(webhooks::PAGE as i64)])?.rows.into_iter().map(|row|match row.as_slice(){
            [Blob(bytes)]=>Uuid::from_slice(bytes).map_err(|_|Error::SchemaUnavailable),
            _=>Err(Error::SchemaUnavailable),
        }).collect()
    }
}
