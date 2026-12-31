//! Physical capacity and custody fences are serialized with payer limits.
use super::*;
use SqlValue::{Integer, Null, Text};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Target {
    pub organization: Uuid,
    pub repository: Uuid,
    pub generation: i64,
    pub epoch: i64,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Change {
    Reserve(Vec<(String, i64)>),
    Protect(Vec<(String, i64)>),
    Stage {
        batch: Uuid,
        part: i64,
        objects: Vec<(String, i64)>,
    },
    Admit {
        batch: Uuid,
        parts: i64,
        protect: bool,
    },
    Collect(Vec<String>),
    Mark(Vec<String>, String),
    Resolve {
        digest: String,
        removed: Vec<String>,
        inspected: Vec<String>,
    },
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
pub(crate) enum Outcome {
    Applied,
    Conflict,
    Limit,
    Inconsistent,
}

pub(crate) struct Balance;

impl Read for Balance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 38;
    type Input = Uuid;
    type Output = Option<(Option<i64>, i64)>;

    fn execute(ctx: &mut Transaction<'_>, payer: Uuid) -> Result<Self::Output> {
        let rows=ctx.query("SELECT storage_max_bytes,storage_reserved_bytes FROM billing_checkout WHERE organization=?", &[key(payer)?])?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([limit, Integer(used)]) => Ok(Some((usage::number(limit)?, *used))),
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct SetLimit;

impl Mutation for SetLimit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 53;
    type Input = (Uuid, i64);
    type Output = Option<i64>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (payer, limit): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        ctx.query(
            "UPDATE billing_checkout SET storage_max_bytes=? WHERE organization=?",
            &[Integer(limit), key(payer)?],
        )?;
        Ok(MutationResult::Success(
            Balance::execute(ctx, payer)?.map(|(_, used)| used),
        ))
    }
}

fn check_growth(
    ctx: &mut Transaction<'_>,
    payer: Uuid,
    before: i64,
) -> Result<MutationResult<Outcome>> {
    let (limit, used) = Balance::execute(ctx, payer)?.ok_or(Error::SchemaUnavailable)?;
    // Lowering the ceiling must not prevent reuse. Rejection rolls back
    // the entire batch including trigger updates and any transfer pin.
    if used > before && limit.is_some_and(|limit| used > limit) {
        return Ok(MutationResult::Rejected(Outcome::Limit));
    }
    Ok(MutationResult::Success(Outcome::Applied))
}

pub(crate) struct Apply;

impl Mutation for Apply {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 54;
    type Input = (Target, Change);
    type Output = Outcome;

    fn execute(
        ctx: &mut Transaction<'_>,
        (t, change): Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        let Some((_, used)) = Balance::execute(ctx, t.organization)? else {
            return Ok(MutationResult::Success(Outcome::Applied));
        };
        let payer = key(t.organization)?;
        let repo = key(t.repository)?;
        let generation = Integer(t.generation);
        if !ctx.query("SELECT 1 FROM billing_storage_transfers WHERE repository=? AND source=? AND epoch>=? AND state<>'discarded' LIMIT 1",
            &[repo.clone(),payer.clone(),Integer(t.epoch)])?.rows.is_empty(){
            return Ok(MutationResult::Rejected(Outcome::Conflict))
        }
        let protect = matches!(change, Change::Protect(_));
        match change {
            Change::Reserve(objects) | Change::Protect(objects) => {
                let input = Text(serde_json::to_string(&objects)?);
                if !reserve(ctx, t, input, protect)? {
                    return Ok(MutationResult::Rejected(Outcome::Inconsistent));
                }
                return check_growth(ctx, t.organization, used);
            }
            Change::Stage {
                batch,
                part,
                objects,
            } => {
                let body = serde_json::to_string(&objects)?;
                ctx.query("INSERT INTO billing_claim_pages(batch,part,organization,repository,generation,epoch,objects,expires_ms)
                    VALUES(?,?,?,?,?,?,?,?)",&[key(batch)?,Integer(part),payer,repo,generation,Integer(t.epoch),Text(body),Integer(ctx.now_ms()+3_600_000)])?;
            }
            Change::Admit {
                batch,
                parts,
                protect,
            } => {
                // Recheck custody at publication. A missing page, size conflict or
                // quota rejection rolls back every claim and LFS grace update.
                if parts <= 0 {
                    return Ok(MutationResult::Rejected(Outcome::Conflict));
                }
                let result = ctx.apply(|tx| {
                    for part in 0..parts {
                        let page = tx.query(
                            "SELECT objects FROM billing_claim_pages WHERE batch=? AND part=?
                             AND organization=? AND repository=? AND generation=? AND epoch=? AND expires_ms>?",
                            &[
                                key(batch)?, Integer(part), payer.clone(), repo.clone(),
                                generation.clone(), Integer(t.epoch), Integer(tx.now_ms()),
                            ],
                        )?;
                        let Some(body) = page.rows.into_iter().next().and_then(|mut row| row.pop()) else {
                            return Ok(MutationResult::Rejected(Outcome::Conflict));
                        };
                        if !reserve(tx, t, body, protect)? {
                            return Ok(MutationResult::Rejected(Outcome::Inconsistent));
                        }
                    }
                    check_growth(tx, t.organization, used)
                })?;
                // A denied publication must release its temporary pages too.
                // Only the claim writes above belong to the rollback scope.
                let removed=ctx.query("DELETE FROM billing_claim_pages WHERE batch=? AND organization=? AND repository=? AND generation=? AND epoch=?",
                    &[key(batch)?,payer,repo,generation,Integer(t.epoch)])?;
                if matches!(result, MutationResult::Success(_))
                    && removed.rows_affected != parts as u64
                {
                    return Ok(MutationResult::Rejected(Outcome::Conflict));
                }
                let outcome = match result {
                    MutationResult::Success(v) | MutationResult::Rejected(v) => v,
                };
                return Ok(MutationResult::Success(outcome));
            }
            Change::Collect(keys) => {
                ctx.query("DELETE FROM billing_storage_claims WHERE organization=? AND repository=? AND generation=?
                    AND object_key IN (SELECT value FROM json_each(?))",&[payer,repo,generation,Text(serde_json::to_string(&keys)?)])?;
            }
            Change::Mark(keys, digest) => {
                ctx.query("UPDATE billing_storage_claims SET sweep_digest=? WHERE organization=? AND repository=? AND generation=?
                    AND object_key IN (SELECT value FROM json_each(?))",&[Text(digest),payer,repo,generation,Text(serde_json::to_string(&keys)?)])?;
            }
            Change::Resolve {
                digest,
                removed,
                inspected,
            } => {
                // Re-admission clears the mark. A late collector can only release
                // the exact reservations that it marked before deleting bytes.
                let mut args = [
                    payer,
                    repo,
                    generation,
                    Text(digest),
                    Text(serde_json::to_string(&removed)?),
                ];
                ctx.query("DELETE FROM billing_storage_claims WHERE organization=? AND repository=? AND generation=?
                    AND sweep_digest=? AND object_key IN (SELECT value FROM json_each(?))",&args)?;
                if !inspected.is_empty() {
                    args[4] = Text(serde_json::to_string(&inspected)?);
                    ctx.query("UPDATE billing_storage_claims SET sweep_digest=NULL WHERE organization=? AND repository=? AND generation=?
                        AND sweep_digest=? AND object_key IN (SELECT value FROM json_each(?))",&args)?;
                }
            }
        }
        Ok(MutationResult::Success(Outcome::Applied))
    }
}

fn reserve(ctx: &Transaction<'_>, t: Target, input: SqlValue, protect: bool) -> Result<bool> {
    let payer = key(t.organization)?;
    let repo = key(t.repository)?;
    let generation = Integer(t.generation);
    // Drive the join from this batch. SQLite can otherwise scan
    // every existing claim for the payer for each JSON entry.
    let conflict = ctx.query(
        "WITH incoming AS (SELECT value->>0 AS k,value->>1 AS n FROM json_each(?2))
         SELECT 1 FROM incoming i CROSS JOIN billing_storage_claims c ON c.organization=?1 AND c.object_key=i.k
         WHERE c.encoded_bytes<>i.n UNION ALL SELECT 1 FROM incoming GROUP BY k HAVING min(n)<>max(n) LIMIT 1",
        &[payer.clone(), input.clone()],
    )?;
    if !conflict.rows.is_empty() {
        return Ok(false);
    }
    if protect {
        lfs::protect(ctx, t, input.clone())?;
    }
    ctx.query(
        "INSERT INTO billing_storage_claims(organization,repository,generation,object_key,encoded_bytes)
         SELECT ?1,?2,?3,value->>0,value->>1 FROM json_each(?4) WHERE true
         ON CONFLICT DO UPDATE SET sweep_digest=NULL WHERE sweep_digest IS NOT NULL",
        &[payer, repo, generation, input],
    )?;
    Ok(true)
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 39;
    type Input = (Target, String);
    type Output = Vec<String>;

    fn execute(ctx: &mut Transaction<'_>, (t, digest): Self::Input) -> Result<Self::Output> {
        ctx.query("SELECT object_key FROM billing_storage_claims WHERE organization=? AND repository=? AND generation=?
            AND sweep_digest=? ORDER BY object_key LIMIT 64",&[key(t.organization)?,key(t.repository)?,Integer(t.generation),Text(digest)])?.rows.into_iter()
            .map(|row|match row.as_slice(){[Text(k)]=>Ok(k.clone()),_=>Err(Error::SchemaUnavailable)}).collect()
    }
}

pub(crate) struct Held;

impl Read for Held {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 40;
    type Input = (Target, Vec<String>);
    type Output = Vec<(String, i64)>;

    fn execute(ctx: &mut Transaction<'_>, (t, keys): Self::Input) -> Result<Self::Output> {
        ctx.query("SELECT object_key,encoded_bytes FROM billing_storage_claims WHERE organization=? AND repository=? AND generation=?
            AND object_key IN (SELECT value FROM json_each(?)) ORDER BY object_key",
            &[key(t.organization)?,key(t.repository)?,Integer(t.generation),Text(serde_json::to_string(&keys)?)])?.rows.into_iter()
            .map(|row|match row.as_slice(){[Text(k),Integer(n)]=>Ok((k.clone(),*n)),_=>Err(Error::SchemaUnavailable)}).collect()
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) enum Phase {
    Prepare,
    Complete,
    Discard,
}

pub(crate) struct Completed;

impl Read for Completed {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 45;
    type Input = Uuid;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, event: Uuid) -> Result<bool> {
        Ok(!ctx
            .query(
                "SELECT 1 FROM billing_storage_transfers WHERE event=? AND state='completed'",
                &[key(event)?],
            )?
            .rows
            .is_empty())
    }
}

pub(crate) struct Transfer;

impl Mutation for Transfer {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 55;
    type Input = (Uuid, Target, Uuid, Phase);
    type Output = Outcome;

    fn execute(
        ctx: &mut Transaction<'_>,
        (event, t, destination, phase): Self::Input,
    ) -> Result<MutationResult<Outcome>> {
        let args = [
            key(event)?,
            key(t.repository)?,
            Integer(t.generation),
            key(t.organization)?,
            key(destination)?,
            Integer(t.epoch),
        ];
        let state = match phase {
            Phase::Prepare => "prepared",
            Phase::Complete => "completed",
            Phase::Discard => "discarded",
        };
        let prior=ctx.query("SELECT state FROM billing_storage_transfers WHERE event=? AND repository=? AND generation=? AND source=? AND destination=? AND epoch=?",&args)?;
        match prior.rows.first().map(Vec::as_slice) {
            Some([Text(s)]) if s == state => return Ok(MutationResult::Success(Outcome::Applied)),
            Some([Text(s)]) if s == "prepared" => {
                let payer = if matches!(phase, Phase::Complete) {
                    t.organization
                } else {
                    destination
                };
                ctx.query("DELETE FROM billing_storage_claims INDEXED BY billing_placement WHERE organization=? AND repository=? AND generation=?",
                    &[key(payer)?,key(t.repository)?,Integer(t.generation)])?;
                ctx.query(
                    "UPDATE billing_storage_transfers SET state=? WHERE event=?",
                    &[Text(state.into()), key(event)?],
                )?;
            }
            None if !matches!(phase, Phase::Complete) => {
                // A recovery can race a delayed preparation. Remember discarded
                // event identities even if preparation never reached this cell.
                let mut params = args.to_vec();
                params.push(Text(state.into()));
                if ctx.query("INSERT INTO billing_storage_transfers(event,repository,generation,source,destination,epoch,state)
                    VALUES(?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",&params)?.rows_affected!=1{
                    return Ok(MutationResult::Rejected(Outcome::Conflict))
                }
                if matches!(phase, Phase::Prepare) {
                    let eligible=ctx.query("SELECT count(*) FROM billing_checkout WHERE organization IN (?,?) AND ready=1
                        AND activated<=?3 AND (cancellation IS NULL OR cancellation>?3)",&[key(t.organization)?,key(destination)?,Integer(ctx.now_ms()/1000)])?;
                    if !matches!(eligible.rows.first().map(Vec::as_slice), Some([Integer(2)])) {
                        return Ok(MutationResult::Rejected(Outcome::Conflict));
                    }
                    let (_, used) =
                        Balance::execute(ctx, destination)?.ok_or(Error::SchemaUnavailable)?;
                    ctx.query("INSERT INTO billing_storage_claims(organization,repository,generation,object_key,encoded_bytes)
                        SELECT ?1,repository,generation,object_key,encoded_bytes FROM billing_storage_claims INDEXED BY billing_placement
                        WHERE organization=?2 AND repository=?3 AND generation=?4
                        ON CONFLICT DO UPDATE SET sweep_digest=NULL",
                        &[key(destination)?,key(t.organization)?,key(t.repository)?,Integer(t.generation)])?;
                    return check_growth(ctx, destination, used);
                }
            }
            _ => return Ok(MutationResult::Rejected(Outcome::Conflict)),
        }
        Ok(MutationResult::Success(Outcome::Applied))
    }
}

pub(crate) type Claim = (Uuid, String, Uuid, i64, i64, Option<String>);

pub(super) fn import(
    ctx: &Transaction<'_>,
    (payer, k, repo, generation, size, digest): Claim,
) -> Result<()> {
    ctx.query("INSERT INTO billing_storage_claims(organization,object_key,repository,generation,encoded_bytes,sweep_digest)
        VALUES(?,?,?,?,?,?) ON CONFLICT DO NOTHING",&[key(payer)?,Text(k),key(repo)?,Integer(generation),Integer(size),digest.map_or(Null,Text)])?;
    Ok(())
}

#[cfg(test)]
pub(crate) struct BlockRelease;

#[cfg(test)]
impl Mutation for BlockRelease {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 57;
    type Input = (Target, String, bool);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (t, k, block): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if !block {
            ctx.install_schema("DROP TABLE block_capacity_release;")?;
            return Ok(MutationResult::Success(true));
        }
        ctx.install_schema("CREATE TABLE block_capacity_release (
            organization BLOB,object_key TEXT,repository BLOB,generation INTEGER,
            FOREIGN KEY (organization,object_key,repository,generation) REFERENCES billing_storage_claims);")?;
        let n=ctx.query("INSERT INTO block_capacity_release SELECT organization,object_key,repository,generation
            FROM billing_storage_claims WHERE organization=? AND object_key=? AND repository=? AND generation=?",
            &[key(t.organization)?,Text(k),key(t.repository)?,Integer(t.generation)])?;
        Ok(MutationResult::Success(n.rows_affected == 1))
    }
}
