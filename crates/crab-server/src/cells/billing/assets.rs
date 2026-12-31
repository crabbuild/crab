//! Ordered repository asset evidence, independent of changes of ownership.
use super::*;
use SqlValue::{Integer, Null, Text};

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(crate) struct Evidence {
    pub sequence: i64,
    pub digest: String,
    pub receipt: serde_json::Value,
    pub observed_ms: Option<i64>,
}

pub(crate) struct Capture;

impl Mutation for Capture {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 68;
    type Input = (Uuid, Option<String>, Vec<Evidence>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repository, anchor, receipts): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let Some(first) = receipts.first() else {
            return Err(Error::Invalid("empty asset page"));
        };
        let mut position = first
            .sequence
            .checked_sub(1)
            .ok_or(Error::Invalid("asset sequence"))?;
        if position != 0 {
            let row = ctx.query(
                "SELECT digest FROM billing_asset_receipts WHERE repository=? AND sequence=?",
                &[key(repository)?, Integer(position)],
            )?;
            if !matches!(row.rows.first().map(Vec::as_slice),Some([Text(s)]) if Some(s)==anchor.as_ref())
            {
                return Ok(MutationResult::Rejected(false));
            }
        } else if anchor.is_some() {
            return Ok(MutationResult::Rejected(false));
        }
        let mut previous = anchor;
        for e in receipts {
            if position.checked_add(1) != Some(e.sequence)
                || e.receipt["sequence"].as_i64() != Some(e.sequence)
                || e.receipt["previous"].as_str() != previous.as_deref()
                || e.receipt["recorded_at_ms"].as_i64().is_none()
                || !e
                    .digest
                    .bytes()
                    .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
            {
                return Ok(MutationResult::Rejected(false));
            }
            // Overlapping retries compare the entire receipt and preserve
            // the first observation as the upper bound for audit clocks.
            let observed = e.observed_ms.unwrap_or_else(|| ctx.now_ms());
            let saved = ctx.query(
                "INSERT INTO billing_asset_receipts(repository,sequence,digest,receipt,observed_ms)
                VALUES(?,?,?,?,?) ON CONFLICT DO UPDATE SET digest=excluded.digest
                WHERE digest=excluded.digest AND receipt=excluded.receipt",
                &[
                    key(repository)?,
                    Integer(e.sequence),
                    Text(e.digest.clone()),
                    Text(serde_json::to_string(&e.receipt)?),
                    Integer(observed),
                ],
            )?;
            if saved.rows_affected != 1 {
                return Ok(MutationResult::Rejected(false));
            }
            position = e.sequence;
            previous = Some(e.digest);
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Tail;

impl Read for Tail {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 58;
    type Input = Uuid;
    type Output = (i64, Option<String>);

    fn execute(ctx: &mut Transaction<'_>, repo: Uuid) -> Result<Self::Output> {
        let row=ctx.query("SELECT sequence,digest FROM billing_asset_receipts WHERE repository=? ORDER BY sequence DESC LIMIT 1",&[key(repo)?])?;
        match row.rows.first().map(Vec::as_slice) {
            None => Ok((0, None)),
            Some([Integer(n), Text(s)]) => Ok((*n, Some(s.clone()))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Receipts;

impl Read for Receipts {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 59;
    type Input = (Uuid, i64, Option<i64>);
    type Output = Vec<Evidence>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, after, through): Self::Input,
    ) -> Result<Self::Output> {
        ctx.query("SELECT sequence,digest,receipt,observed_ms FROM billing_asset_receipts
          WHERE repository=?1 AND sequence>?2 AND (?3 IS NULL OR sequence<=?3) ORDER BY sequence LIMIT 50",
          &[key(repo)?,Integer(after),through.map_or(Null,Integer)])?.rows.into_iter().map(|row|{
            let [Integer(n),Text(digest),Text(body),Integer(ms)]=row.as_slice() else{return Err(Error::SchemaUnavailable)};
            Ok(Evidence{sequence:*n,digest:digest.clone(),receipt:serde_json::from_str(body)?,observed_ms:Some(*ms)})
          }).collect()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Clock {
    pub repository: Uuid,
    pub sequence: i64,
    pub digest: String,
    pub recorded_at_ms: i64,
    pub observed_by_ms: i64,
}

pub(crate) struct Clocks;

impl Read for Clocks {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 60;
    type Input = (Uuid, i64, i64);
    type Output = Vec<Clock>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repository, after, through): Self::Input,
    ) -> Result<Self::Output> {
        ctx.query("SELECT sequence,digest,json_extract(receipt,'$.recorded_at_ms'),observed_ms
            FROM billing_asset_receipts WHERE repository=? AND sequence>? AND sequence<=? ORDER BY sequence LIMIT 256",
            &[key(repository)?,Integer(after),Integer(through)])?.rows.into_iter().map(|row|{
            let [Integer(n),Text(digest),Integer(recorded),Integer(ms)]=row.as_slice() else{return Err(Error::SchemaUnavailable)};
            Ok(Clock{repository,sequence:*n,digest:digest.clone(),recorded_at_ms:*recorded,observed_by_ms:*ms})
        }).collect()
    }
}

pub(crate) type Cursor = (i64, Option<String>);

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone)]
pub(crate) struct Metadata {
    pub sha256: String,
    pub encoded_bytes: i64,
    pub provider_etag: Option<String>,
    pub provider_version: Option<String>,
    pub provider_last_modified_ms: i64,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone)]
pub(crate) struct Interval {
    pub reference: String,
    pub object_key: String,
    pub opened_sequence: i64,
    pub closed_sequence: Option<i64>,
    #[serde(flatten)]
    pub metadata: Metadata,
}

impl Interval {
    fn save(&self, ctx: &mut Transaction<'_>, baseline: Uuid) -> Result<bool> {
        let args = [
            key(baseline)?,
            Text(self.object_key.clone()),
            Text(serde_json::to_string(&self.metadata)?),
        ];
        if ctx.query("INSERT INTO billing_asset_objects(baseline,object_key,metadata) VALUES(?,?,?)
          ON CONFLICT DO UPDATE SET object_key=excluded.object_key WHERE metadata=excluded.metadata",&args)?.rows_affected!=1{
            return Ok(false);
        }
        let changed=ctx.query("INSERT INTO billing_asset_intervals(baseline,reference,object_key,opened_sequence,closed_sequence)
          VALUES(?,?,?,?,?) ON CONFLICT(baseline,reference,opened_sequence) DO UPDATE SET reference=excluded.reference
          WHERE object_key=excluded.object_key AND closed_sequence IS excluded.closed_sequence",
          &[key(baseline)?,Text(self.reference.clone()),Text(self.object_key.clone()),Integer(self.opened_sequence),self.closed_sequence.map_or(Null,Integer)])?;
        Ok(changed.rows_affected == 1)
    }
}

pub(crate) struct Position;

impl Read for Position {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 61;
    type Input = Uuid;
    type Output = Option<Cursor>;

    fn execute(ctx: &mut Transaction<'_>, baseline: Uuid) -> Result<Self::Output> {
        let r = ctx.query(
            "SELECT sequence,digest FROM billing_asset_positions WHERE baseline=?",
            &[key(baseline)?],
        )?;
        match r.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Integer(n), digest]) => Ok(Some((*n, usage::text(digest)?))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Seed;

impl Mutation for Seed {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 69;
    type Input = (Uuid, Vec<Interval>, Option<Cursor>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, rows, seal): Self::Input,
    ) -> Result<MutationResult<bool>> {
        // The source baseline is immutable. A slower seeder must never
        // reopen references already closed by the winning projector.
        if Position::execute(ctx, baseline)?.is_some() {
            return Ok(MutationResult::Success(true));
        }
        for row in rows {
            if !row.save(ctx, baseline)? {
                return Ok(MutationResult::Rejected(false));
            }
        }
        if let Some((sequence, digest)) = seal {
            ctx.query(
                "INSERT INTO billing_asset_positions(baseline,sequence,digest) VALUES(?,?,?)",
                &[key(baseline)?, Integer(sequence), digest.map_or(Null, Text)],
            )?;
        }
        Ok(MutationResult::Success(true))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Change {
    Retain(Interval),
    Release {
        reference: String,
        object_key: String,
        sha256: String,
        encoded_bytes: i64,
    },
}

pub(crate) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 70;
    type Input = (Uuid, Uuid, Cursor, Vec<(String, Change)>);
    type Output = Option<bool>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (repo, baseline, previous, changes): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if Position::execute(ctx, baseline)?.as_ref() != Some(&previous) {
            return Ok(MutationResult::Success(None));
        }
        let (mut sequence, mut digest) = previous;
        for (next, change) in changes {
            sequence = sequence
                .checked_add(1)
                .ok_or(Error::Invalid("asset sequence overflow"))?;
            let found=ctx.query("SELECT 1 FROM billing_asset_receipts WHERE repository=? AND sequence=? AND digest=? AND json_extract(receipt,'$.previous') IS ?",
                &[key(repo)?,Integer(sequence),Text(next.clone()),digest.map_or(Null,Text)])?;
            if found.rows.is_empty() {
                return Ok(MutationResult::Rejected(Some(false)));
            }
            let applied=match change{
                Change::Retain(row)=>row.opened_sequence==sequence && row.closed_sequence.is_none() && row.save(ctx,baseline)?,
                Change::Release{reference,object_key,sha256,encoded_bytes}=>{
                    ctx.query("UPDATE billing_asset_intervals SET closed_sequence=?1
                      WHERE baseline=?2 AND reference=?3 AND object_key=?4 AND closed_sequence IS NULL AND EXISTS(
                        SELECT 1 FROM billing_asset_objects WHERE baseline=?2 AND object_key=?4
                        AND json_extract(metadata,'$.sha256')=?5 AND json_extract(metadata,'$.encoded_bytes')=?6)",
                      &[Integer(sequence),key(baseline)?,Text(reference),Text(object_key),Text(sha256),Integer(encoded_bytes)])?.rows_affected==1
                }
            };
            if !applied {
                return Ok(MutationResult::Rejected(Some(false)));
            }
            digest = Some(next);
        }
        ctx.query(
            "UPDATE billing_asset_positions SET sequence=?,digest=? WHERE baseline=?",
            &[Integer(sequence), digest.map_or(Null, Text), key(baseline)?],
        )?;
        Ok(MutationResult::Success(Some(true)))
    }
}

pub(crate) struct Intervals;

impl Read for Intervals {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 62;
    type Input = (Uuid, i64, Option<(String, i64)>, bool);
    type Output = Vec<Interval>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, through, cursor, live): Self::Input,
    ) -> Result<Self::Output> {
        let (reference, opened) = cursor.unwrap_or((String::new(), -1));
        let rows=ctx.query("SELECT i.reference,i.object_key,i.opened_sequence,i.closed_sequence,o.metadata
            FROM billing_asset_intervals i JOIN billing_asset_objects o USING(baseline,object_key)
            JOIN billing_asset_positions p USING(baseline)
            WHERE i.baseline=?1 AND i.opened_sequence<=min(?2,p.sequence) AND (i.reference,i.opened_sequence)>(?3,?4)
              AND (?5=0 OR i.closed_sequence IS NULL OR i.closed_sequence>?2)
            ORDER BY i.reference,i.opened_sequence LIMIT 128",
            &[key(baseline)?,Integer(through),Text(reference),Integer(opened),Integer(live.into())])?;
        rows.rows
            .into_iter()
            .map(|row| {
                let [
                    Text(reference),
                    Text(object_key),
                    Integer(opened_sequence),
                    closed,
                    Text(metadata),
                ] = row.as_slice()
                else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok(Interval {
                    reference: reference.clone(),
                    object_key: object_key.clone(),
                    opened_sequence: *opened_sequence,
                    closed_sequence: usage::number(closed)?.filter(|v| *v <= through),
                    metadata: serde_json::from_str(metadata)?,
                })
            })
            .collect()
    }
}

pub(crate) struct Fork;

impl Mutation for Fork {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 78;
    type Input = (Uuid, Uuid, Cursor);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (old, incoming, head): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if Position::execute(ctx, old)?.as_ref() != Some(&head) {
            return Ok(MutationResult::Rejected(false));
        }
        if Position::execute(ctx, incoming)?.is_none() {
            let args = [key(incoming)?, key(old)?];
            ctx.query("INSERT INTO billing_asset_objects(baseline,object_key,metadata)
                SELECT ?1,o.object_key,o.metadata FROM billing_asset_objects o WHERE baseline=?2 AND EXISTS(
                    SELECT 1 FROM billing_asset_intervals i WHERE i.baseline=?2 AND i.object_key=o.object_key AND i.closed_sequence IS NULL)",&args)?;
            ctx.query(
                "INSERT INTO billing_asset_positions(baseline,sequence,digest)
                SELECT ?1,sequence,digest FROM billing_asset_positions WHERE baseline=?2",
                &args,
            )?;
            ctx.query("INSERT INTO billing_asset_intervals(baseline,reference,object_key,opened_sequence)
                SELECT ?1,i.reference,i.object_key,p.sequence FROM billing_asset_intervals i JOIN billing_asset_positions p USING(baseline)
                WHERE i.baseline=?2 AND i.closed_sequence IS NULL",&args)?;
        }
        if !Equivalent::execute(ctx, (old, incoming, head))? {
            return Ok(MutationResult::Rejected(false));
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Equivalent;

impl Read for Equivalent {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 70;
    type Input = (Uuid, Uuid, Cursor);
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (old, incoming, head): Self::Input) -> Result<bool> {
        if Position::execute(ctx, old)?.as_ref() != Some(&head)
            || Position::execute(ctx, incoming)?.is_none_or(|p| p.0 < head.0)
        {
            return Ok(false);
        }
        let different=ctx.query("WITH previous AS (
            SELECT reference,object_key,metadata FROM billing_asset_intervals JOIN billing_asset_objects USING(baseline,object_key)
            WHERE baseline=?1 AND closed_sequence IS NULL), initial AS (
            SELECT reference,object_key,metadata FROM billing_asset_intervals JOIN billing_asset_objects USING(baseline,object_key)
            WHERE baseline=?2 AND opened_sequence=?3)
            SELECT 1 WHERE EXISTS(SELECT * FROM previous EXCEPT SELECT * FROM initial)
                OR EXISTS(SELECT * FROM initial EXCEPT SELECT * FROM previous)",&[key(old)?,key(incoming)?,Integer(head.0)])?;
        Ok(different.rows.is_empty())
    }
}

pub(crate) struct Objects;

impl Read for Objects {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 71;
    type Input = (Uuid, Option<String>);
    type Output = Vec<(String, Metadata)>;

    fn execute(ctx: &mut Transaction<'_>, (baseline, after): Self::Input) -> Result<Self::Output> {
        ctx.query("SELECT object_key,metadata FROM billing_asset_objects WHERE baseline=? AND object_key>? ORDER BY object_key LIMIT 64",
            &[key(baseline)?,Text(after.unwrap_or_default())])?.rows.into_iter().map(|row|{
            let [Text(name),Text(body)]=row.as_slice() else{return Err(Error::SchemaUnavailable)};
            Ok((name.clone(),serde_json::from_str(body)?))
        }).collect()
    }
}
