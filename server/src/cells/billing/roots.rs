//! Checkpoint and GC-fence proposals must survive a lost provider response.
use super::*;
use SqlValue::{Blob, Integer, Null, Text};

use super::physical::Target;

impl Target {
    fn root_args(self) -> Result<Vec<SqlValue>> {
        Ok(vec![
            key(self.repository)?,
            key(self.organization)?,
            Integer(self.epoch),
            Integer(self.generation),
        ])
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Proposal {
    pub scope: Target,
    pub before: String,
    pub after: String,
    pub before_size: i64,
    pub after_size: i64,
    pub etag: Option<String>,
    pub version: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Observation {
    pub prepared: Option<i64>,
    pub observed: Option<i64>,
    pub provider_etag: Option<String>,
    pub provider_version: Option<String>,
    pub observed_at_ms: i64,
    pub recovered: bool,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub proposal: Proposal,
    pub observation: Option<Observation>,
    pub superseded: bool,
}

pub(crate) struct Stage;

impl Mutation for Stage {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 71;
    type Input = (Uuid, String, i64, Vec<u8>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, digest, part, bytes): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if bytes.is_empty() || bytes.len() > publication::PART_BYTES {
            return Err(Error::Invalid("invalid root part"));
        }
        let saved = ctx.query(
            "INSERT INTO billing_root_parts(repository,digest,part,bytes) VALUES(?,?,?,?)
            ON CONFLICT DO UPDATE SET part=excluded.part WHERE bytes=excluded.bytes",
            &[key(repo)?, Text(digest), Integer(part), Blob(bytes)],
        )?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Part;

impl Read for Part {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 64;
    type Input = (Uuid, String, i64);
    type Output = Vec<u8>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, digest, part): Self::Input,
    ) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT bytes FROM billing_root_parts WHERE repository=? AND digest=? AND part=?",
            &[key(repo)?, Text(digest), Integer(part)],
        )?;
        match rows.rows.into_iter().next().and_then(|mut r| r.pop()) {
            Some(Blob(b)) => Ok(b),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Prepare;

impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 72;
    type Input = Receipt;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, receipt: Receipt) -> Result<MutationResult<bool>> {
        let p = receipt.proposal;
        for (digest, size) in [(&p.before, p.before_size), (&p.after, p.after_size)] {
            if !(1..=8388608).contains(&size) {
                return Err(Error::Invalid("invalid root length"));
            }
            let rows=ctx.query("SELECT sum(length(bytes)),count(*),max(part) FROM billing_root_parts WHERE repository=? AND digest=?",
                &[key(p.scope.repository)?,Text(digest.clone())])?;
            if !matches!(rows.rows.first().map(Vec::as_slice),Some([Integer(n),Integer(count),Integer(last)]) if *n==size && *count-1==*last)
            {
                return Ok(MutationResult::Rejected(false));
            }
        }
        let mut args = p.scope.root_args()?;
        args.extend([
            Text(p.before.clone()),
            Text(p.after.clone()),
            Text(serde_json::to_string(&p)?),
            receipt
                .observation
                .map(|o| serde_json::to_string(&o))
                .transpose()?
                .map_or(Null, Text),
            Integer(receipt.superseded.into()),
        ]);
        let saved=ctx.query("INSERT INTO billing_roots(repository,organization,epoch,generation,predecessor,successor,proposal,observation,superseded)
            VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT DO UPDATE SET successor=excluded.successor
            WHERE proposal=excluded.proposal AND observation IS excluded.observation AND superseded=excluded.superseded",&args)?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Resolve;

impl Mutation for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 73;
    type Input = (Target, String, String, Option<Observation>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (scope, before, after, observation): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let mut args = scope.root_args()?;
        args.extend([
            Text(before),
            Text(after),
            observation
                .map(|o| serde_json::to_string(&o))
                .transpose()?
                .map_or(Null, Text),
        ]);
        let changed=ctx.query("UPDATE billing_roots SET observation=?7,superseded=(?7 IS NULL)
            WHERE repository=?1 AND organization=?2 AND epoch=?3 AND generation=?4 AND predecessor=?5 AND successor=?6
            AND superseded=0 AND observation IS NULL",&args)?;
        Ok(MutationResult::Success(changed.rows_affected == 1))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Find {
    After(String),
    Successor(String),
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65;
    type Input = (Target, Find);
    type Output = Option<Receipt>;

    fn execute(ctx: &mut Transaction<'_>, (scope, find): Self::Input) -> Result<Self::Output> {
        let mut args = scope.root_args()?;
        let (digest,sql)=match find{
            Find::After(d)=>(d,"SELECT proposal,observation,superseded FROM billing_roots
                WHERE repository=? AND organization=? AND epoch=? AND generation=? AND successor=?"),
            Find::Successor(d)=>(d,"SELECT proposal,observation,superseded FROM billing_roots
                WHERE repository=? AND organization=? AND epoch=? AND generation=? AND predecessor=? AND observation IS NOT NULL LIMIT 2"),
        };
        args.push(Text(digest));
        let rows = ctx.query(sql, &args)?;
        if rows.rows.len() > 1 {
            return Err(Error::Invalid("ambiguous confirmed root successor"));
        }
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(body), observed, Integer(s)]) => Ok(Some(Receipt {
                proposal: serde_json::from_str(body)?,
                observation: usage::text(observed)?
                    .map(|o| serde_json::from_str(&o))
                    .transpose()?,
                superseded: *s == 1,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}
