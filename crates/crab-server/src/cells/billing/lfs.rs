//! Upload grace follows the placement across ownership changes.
use super::*;
use SqlValue::{Integer, Text};
use physical::Target;

pub(crate) const GRACE_SECONDS: i64 = 24 * 60 * 60;

pub(super) fn protect(ctx: &Transaction<'_>, t: Target, objects: SqlValue) -> Result<()> {
    // Never reuse the token that an older collector may still acknowledge.
    ctx.query("INSERT INTO billing_lfs_protection(repository,generation,object_key,protected_us)
        SELECT ?1,?2,value->>0,?3 FROM json_each(?4) WHERE true
        ON CONFLICT DO UPDATE SET protected_us=max(protected_us+1,excluded.protected_us),retry_ms=0",
        &[key(t.repository)?,Integer(t.generation),Integer(ctx.now_ms()*1000),objects])?;
    Ok(())
}

pub(crate) struct Due;

impl Read for Due {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 42;
    type Input = Target;
    type Output = Vec<(String, i64)>;

    fn execute(ctx: &mut Transaction<'_>, t: Target) -> Result<Self::Output> {
        let now = ctx.now_ms();
        ctx.query(
            "SELECT object_key,protected_us FROM billing_lfs_protection
            WHERE repository=? AND generation=? AND protected_us<=? AND retry_ms<=?
            ORDER BY protected_us,object_key LIMIT 64",
            &[
                key(t.repository)?,
                Integer(t.generation),
                Integer((now - GRACE_SECONDS * 1000) * 1000),
                Integer(now),
            ],
        )?
        .rows
        .into_iter()
        .map(|row| match row.as_slice() {
            [Text(k), Integer(n)] => Ok((k.clone(), *n)),
            _ => Err(Error::SchemaUnavailable),
        })
        .collect()
    }
}

pub(crate) struct Protected;

impl Read for Protected {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 43;
    type Input = (Target, Vec<String>);
    type Output = Vec<String>;

    fn execute(ctx: &mut Transaction<'_>, (t, keys): Self::Input) -> Result<Self::Output> {
        ctx.query("SELECT object_key FROM json_each(?4) CROSS JOIN billing_lfs_protection
            WHERE repository=?1 AND generation=?2 AND object_key=value AND protected_us>?3 ORDER BY object_key",
            &[key(t.repository)?,Integer(t.generation),Integer((ctx.now_ms()-GRACE_SECONDS*1000)*1000),Text(serde_json::to_string(&keys)?)])?.rows.into_iter()
            .map(|row|match row.as_slice(){[Text(k)]=>Ok(k.clone()),_=>Err(Error::SchemaUnavailable)}).collect()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Step {
    Defer,
    Linked,
    Removed,
}

pub(crate) struct Expire;

impl Mutation for Expire {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 58;
    type Input = (Target, String, i64, Step);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (t, k, token, step): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let args = [
            key(t.repository)?,
            Integer(t.generation),
            Text(k.clone()),
            Integer(token),
        ];
        if matches!(step, Step::Defer) {
            let mut params = args.to_vec();
            params.push(Integer(ctx.now_ms()));
            let result=ctx.query("UPDATE billing_lfs_protection SET retry_ms=?5+600000 WHERE repository=?1 AND generation=?2
                AND object_key=?3 AND protected_us=?4 AND retry_ms<=?5",&params)?;
            return Ok(MutationResult::Success(result.rows_affected == 1));
        }
        let removed=ctx.query("DELETE FROM billing_lfs_protection WHERE repository=? AND generation=? AND object_key=? AND protected_us=?",&args)?;
        if removed.rows_affected != 1 {
            return Ok(MutationResult::Success(false));
        }
        if matches!(step, Step::Removed)
            && !matches!(
                physical::Apply::execute(ctx, (t, physical::Change::Collect(vec![k])))?,
                MutationResult::Success(physical::Outcome::Applied)
            )
        {
            return Ok(MutationResult::Rejected(false));
        }
        Ok(MutationResult::Success(true))
    }
}

#[cfg(test)]
pub(crate) struct Age;

#[cfg(test)]
impl Mutation for Age {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59;
    type Input = (Target, Option<String>);
    type Output = u64;

    fn execute(ctx: &mut Transaction<'_>, (t, k): Self::Input) -> Result<MutationResult<u64>> {
        let result = ctx.query(
            "UPDATE billing_lfs_protection SET protected_us=?1,retry_ms=0
            WHERE repository=?2 AND generation=?3 AND (?4 IS NULL OR object_key=?4)",
            &[
                Integer((ctx.now_ms() - 2 * GRACE_SECONDS * 1000) * 1000),
                key(t.repository)?,
                Integer(t.generation),
                k.map_or(SqlValue::Null, Text),
            ],
        )?;
        Ok(MutationResult::Success(result.rows_affected))
    }
}

#[cfg(test)]
pub(crate) struct Status;

#[cfg(test)]
impl Read for Status {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 44;
    type Input = (Target, Option<String>);
    type Output = Option<bool>;

    fn execute(ctx: &mut Transaction<'_>, (t, k): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT retry_ms<=?1 FROM billing_lfs_protection WHERE repository=?2 AND generation=?3 AND (?4 IS NULL OR object_key=?4) LIMIT 1",
            &[Integer(ctx.now_ms()),key(t.repository)?,Integer(t.generation),k.map_or(SqlValue::Null,Text)])?;
        Ok(rows
            .rows
            .first()
            .map(|row| matches!(row.as_slice(), [Integer(1)])))
    }
}
