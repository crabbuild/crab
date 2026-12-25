//! Build a complete generation before replacing the last verified ledger.
use super::*;
use SqlValue::{Integer, Text};

pub(crate) const PAGE: usize = 128;
pub(crate) const BYTES: usize = 512 * 1024;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub generation: i64,
    pub tables: usize,
    pub rows: i64,
    pub parts: i64,
    pub bytes: i64,
    pub digest: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Part {
    pub relation: String,
    pub key: String,
    pub part: i64,
    pub payload: String,
}

impl Part {
    pub(crate) fn size(&self) -> usize {
        self.relation.len() + self.key.len() + self.payload.len() + 8
    }

    pub(crate) fn hash(&self, hash: &mut blake3::Hasher) {
        hash.update(&self.part.to_be_bytes());
        for field in [&self.relation, &self.key, &self.payload] {
            hash.update(&(field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
    }
}

pub(crate) struct Begin;

impl Mutation for Begin {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 8;
    type Input = String;
    type Output = i64;

    fn execute(ctx: &mut Transaction<'_>, merchant: String) -> Result<MutationResult<i64>> {
        // A retired writer can never write to a subsequent import, even after
        // its request receipts expire. The Cell revision never decreases.
        let result = ctx.query(
            "INSERT INTO billing_import(singleton, merchant, pending)
             VALUES(1, ?, (SELECT app_revision + 1 FROM billing_identity))
             ON CONFLICT(singleton) DO UPDATE SET pending=excluded.pending, written=0
             WHERE merchant=excluded.merchant RETURNING pending",
            &[Text(merchant)],
        )?;
        let Some([Integer(generation)]) = result.rows.first().map(Vec::as_slice) else {
            return Err(Error::Invalid("billing merchant does not match Cell"));
        };
        Ok(MutationResult::Success(*generation))
    }
}

pub(crate) struct Append;

impl Mutation for Append {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 9;
    type Input = (i64, i64, Vec<Part>);
    type Output = ();

    fn execute(
        ctx: &mut Transaction<'_>,
        (generation, offset, parts): Self::Input,
    ) -> Result<MutationResult<()>> {
        if parts.is_empty()
            || parts.len() > PAGE
            || parts.iter().map(Part::size).sum::<usize>() > BYTES
        {
            return Err(Error::Invalid("invalid billing ledger page"));
        }
        let updated = ctx.query(
            "UPDATE billing_import SET written=written+? WHERE pending=? AND written=? RETURNING written",
            &[Integer(parts.len() as i64), Integer(generation), Integer(offset)],
        )?;
        if updated.rows.is_empty() {
            return Err(Error::Invalid("billing import cursor changed"));
        }
        for (index, part) in parts.into_iter().enumerate() {
            ctx.query(
                "INSERT INTO billing_ledger(generation,ordinal,relation,row_key,part,payload)
                 VALUES(?,?,?,?,?,?)",
                &[
                    Integer(generation),
                    Integer(offset + index as i64),
                    Text(part.relation),
                    Text(part.key),
                    Integer(part.part),
                    Text(part.payload),
                ],
            )?;
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Verify;

impl Read for Verify {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = (i64, i64, usize);
    type Output = String;

    fn execute(
        ctx: &mut Transaction<'_>,
        (generation, offset, count): Self::Input,
    ) -> Result<String> {
        if count == 0 || count > PAGE {
            return Err(Error::Invalid("invalid billing verification range"));
        }
        let rows = ctx
            .query(
                "SELECT relation,row_key,part,payload FROM billing_ledger
             WHERE generation=? AND ordinal>=? ORDER BY ordinal LIMIT ?",
                &[Integer(generation), Integer(offset), Integer(count as i64)],
            )?
            .rows;
        if rows.len() != count {
            return Err(Error::Invalid("incomplete billing ledger page"));
        }
        let mut hash = blake3::Hasher::new();
        for row in rows {
            let [Text(relation), Text(key), Integer(part), Text(payload)] =
                <[_; 4]>::try_from(row).map_err(|_| Error::SchemaUnavailable)?
            else {
                return Err(Error::SchemaUnavailable);
            };
            Part {
                relation,
                key,
                part,
                payload,
            }
            .hash(&mut hash);
        }
        Ok(hash.finalize().to_hex().to_string())
    }
}

pub(crate) struct Publish;

impl Mutation for Publish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 10;
    type Input = Manifest;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, manifest: Manifest) -> Result<MutationResult<()>> {
        let result = ctx.query(
            "UPDATE billing_import SET active=pending, pending=NULL, manifest=?
             WHERE pending=? AND written=? RETURNING active",
            &[
                Text(serde_json::to_string(&manifest)?),
                Integer(manifest.generation),
                Integer(manifest.parts),
            ],
        )?;
        if result.rows.is_empty() {
            return Err(Error::Invalid("billing import changed before publication"));
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct Current;

impl Read for Current {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = ();
    type Output = Option<Manifest>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let result = ctx.query(
            "SELECT manifest FROM billing_import WHERE active IS NOT NULL",
            &[],
        )?;
        match result.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(json)]) => Ok(Some(serde_json::from_str(json)?)),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Prune;

impl Mutation for Prune {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 11;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<bool>> {
        let result = ctx.query(
            "DELETE FROM billing_ledger WHERE (generation,ordinal) IN (
               SELECT generation,ordinal FROM billing_ledger
               WHERE generation < (SELECT coalesce(active,pending) FROM billing_import)
               LIMIT 128
             ) RETURNING ordinal",
            &[],
        )?;
        Ok(MutationResult::Success(!result.rows.is_empty()))
    }
}

// Stripe events and operation records are small. Only consult the published
// generation, so a failed or concurrent copy cannot authorize a payment.
pub(super) fn prior<T: serde::de::DeserializeOwned>(
    ctx: &Transaction<'_>,
    relation: &str,
    key: String,
) -> Result<Option<T>> {
    let result = ctx.query(
        "SELECT payload FROM billing_ledger
         WHERE generation=(SELECT active FROM billing_import)
           AND relation=? AND row_key=? ORDER BY part LIMIT 2",
        &[Text(relation.into()), Text(key)],
    )?;
    match result.rows.as_slice() {
        [] => Ok(None),
        [row] => match row.as_slice() {
            [Text(json)] => Ok(Some(serde_json::from_str(json)?)),
            _ => Err(Error::SchemaUnavailable),
        },
        _ => Err(Error::SchemaUnavailable),
    }
}
