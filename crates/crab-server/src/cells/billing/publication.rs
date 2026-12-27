//! Immutable Git publication receipts and the exact pre-activation frontier.
use super::*;
use SqlValue::{Blob, Integer, Text};

pub(crate) const PART_BYTES: usize = 384 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Identity {
    pub organization: Uuid,
    pub repository: Uuid,
    pub epoch: i64,
    pub generation: i64,
    pub transaction: String,
    pub root: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Receipt {
    pub identity: Identity,
    pub sequence: i64,
    pub acknowledged_ms: i64,
    pub run_hash: String,
    pub run_size: i64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Observation {
    pub activation: String,
    pub record: Vec<u8>,
    pub version: Option<String>,
    pub etag: Option<String>,
    pub modified_ms: i64,
    pub marker_ms: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Frontier {
    pub identity: Identity,
    pub activation: String,
    pub refs: i64,
    pub parts: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Part {
    pub repository: Uuid,
    pub activation: String,
    pub index: i64,
    pub contents: Vec<u8>,
}

pub(crate) struct Stage;

impl Mutation for Stage {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 63;
    type Input = Part;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, p: Part) -> Result<MutationResult<bool>> {
        if p.contents.is_empty() || p.contents.len() > PART_BYTES || p.index < 0 {
            return Err(Error::Invalid("invalid Git frontier part"));
        }
        let args = [
            key(p.repository)?,
            Text(p.activation),
            Integer(p.index),
            Blob(p.contents),
        ];
        let saved = ctx.query(
            "INSERT INTO billing_git_parts(repository,activation,part,contents)
           SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(SELECT 1 FROM billing_git_frontiers
           WHERE repository=?1 AND activation=?2 AND parts<=?3)
           ON CONFLICT DO UPDATE SET part=excluded.part WHERE contents=excluded.contents",
            &args,
        )?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Seal;

impl Mutation for Seal {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 64;
    type Input = Frontier;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, f: Frontier) -> Result<MutationResult<bool>> {
        // Staging never exposes half of an activation. Check both cardinality
        // and the high-water mark to exclude gaps and alternate suffixes.
        let saved = ctx.query(
            "INSERT INTO billing_git_frontiers(repository,activation,identity,parts,refs)
            SELECT ?1,?2,?3,?4,?5 FROM billing_git_parts WHERE repository=?1 AND activation=?2
            GROUP BY repository,activation HAVING count(*)=?4 AND max(part)=?4-1
            ON CONFLICT DO UPDATE SET refs=excluded.refs WHERE
            (identity,parts,refs)=(excluded.identity,excluded.parts,excluded.refs)",
            &[
                key(f.identity.repository)?,
                Text(f.activation),
                Text(serde_json::to_string(&f.identity)?),
                Integer(f.parts),
                Integer(f.refs),
            ],
        )?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Manifest;

impl Read for Manifest {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 52;
    type Input = (Uuid, String);
    type Output = Option<Frontier>;

    fn execute(ctx: &mut Transaction<'_>, (repo, activation): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT identity,refs,parts FROM billing_git_frontiers WHERE repository=? AND activation=?",
            &[key(repo)?,Text(activation.clone())])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(identity), Integer(refs), Integer(parts)]) => Ok(Some(Frontier {
                identity: serde_json::from_str(identity)?,
                activation,
                refs: *refs,
                parts: *parts,
            })),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Contents;

impl Read for Contents {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 53;
    type Input = (Uuid, String, i64);
    type Output = Vec<u8>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, activation, index): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT contents FROM billing_git_parts JOIN billing_git_frontiers USING(repository,activation)
            WHERE repository=? AND activation=? AND part=?",&[key(repo)?,Text(activation),Integer(index)])?;
        match rows.rows.into_iter().next().and_then(|mut r| r.pop()) {
            Some(Blob(body)) => Ok(body),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 54;
    type Input = (Uuid, i64);
    type Output = Option<(Receipt, Option<Observation>)>;

    fn execute(ctx: &mut Transaction<'_>, (repo, sequence): Self::Input) -> Result<Self::Output> {
        let rows=ctx.query("SELECT receipt,observation FROM billing_git_publications WHERE repository=? AND sequence=?",
            &[key(repo)?,Integer(sequence)])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(receipt), v]) => Ok(Some((
                serde_json::from_str(receipt)?,
                match v {
                    Text(body) => Some(serde_json::from_str(body)?),
                    SqlValue::Null => None,
                    _ => return Err(Error::SchemaUnavailable),
                },
            ))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Record;

impl Mutation for Record {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65;
    type Input = (Receipt, Option<Observation>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (r, observation): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let id = &r.identity;
        if r.run_size <= 0
            || r.acknowledged_ms <= 0
            || [&id.transaction, &id.root, &r.run_hash]
                .iter()
                .any(|v| v.len() != 64 || !v.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')))
        {
            return Err(Error::Invalid("invalid Git receipt"));
        }
        let (activation, body) = match observation {
            Some(o) => (Text(o.activation.clone()), Text(serde_json::to_string(&o)?)),
            None => (SqlValue::Null, SqlValue::Null),
        };
        // Only a missing observation can be filled on a later recovery. Once
        // observed, both the receipt and the two provider versions are fixed.
        let saved=ctx.query("INSERT INTO billing_git_publications(repository,sequence,organization,epoch,generation,receipt,activation,observation)
            VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(repository,sequence) DO UPDATE SET
            activation=excluded.activation,observation=excluded.observation WHERE receipt=excluded.receipt
            AND (observation IS NULL OR observation=excluded.observation)",
            &[key(id.repository)?,Integer(r.sequence),key(id.organization)?,Integer(id.epoch),Integer(id.generation),Text(serde_json::to_string(&r)?),activation,body])?;
        Ok(MutationResult::Success(saved.rows_affected == 1))
    }
}

pub(crate) struct Position;

impl Read for Position {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 55;
    type Input = Uuid;
    type Output = (i64, bool);

    fn execute(ctx: &mut Transaction<'_>, repository: Uuid) -> Result<Self::Output> {
        let rows=ctx.query("SELECT sequence,observation IS NOT NULL FROM billing_git_publications WHERE repository=? ORDER BY sequence DESC LIMIT 1",&[key(repository)?])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok((0, true)),
            Some([Integer(sequence), Integer(observed)]) => Ok((*sequence, *observed == 1)),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

#[cfg(test)]
pub(crate) struct Backdate;

#[cfg(test)]
impl Mutation for Backdate {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 66;
    type Input = (Uuid, i64, i64);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, sequence, ms): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let changed=ctx.query("UPDATE billing_git_publications SET observation=json_set(observation,
            '$.modified_ms',?1,'$.marker_ms',?1) WHERE repository=?2 AND sequence=?3 AND observation IS NOT NULL",
            &[Integer(ms),key(repo)?,Integer(sequence)])?;
        Ok(MutationResult::Success(changed.rows_affected == 1))
    }
}

pub(crate) struct Imported;

impl Read for Imported {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 57;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<bool> {
        Ok(!ctx
            .query("SELECT 1 FROM billing_import WHERE inventory_ready=1", &[])?
            .rows
            .is_empty())
    }
}

pub(crate) struct FinishImport;

impl Mutation for FinishImport {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 67;
    type Input = ();
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<()>> {
        if ctx
            .query(
                "UPDATE billing_import SET inventory_ready=1, history_ready=1",
                &[],
            )?
            .rows_affected
            != 1
        {
            return Err(Error::SchemaUnavailable);
        }
        Ok(MutationResult::Success(()))
    }
}
