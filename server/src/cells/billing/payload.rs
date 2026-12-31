//! Physical Git, Xet and LFS observations. A scan stays provisional until
//! its entire inventory replaces the preceding cut in one transaction.
use super::*;
use SqlValue::{Integer, Null, Text};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Metadata {
    pub family: String,
    pub payload: i64,
    pub encoded: i64,
    pub etag: Option<String>,
    pub version: Option<String>,
    pub modified_ms: i64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Object {
    pub object_key: String,
    pub opened: i64,
    pub closed: Option<i64>,
    #[serde(flatten)]
    pub metadata: Metadata,
}

pub(crate) struct Stage;

impl Mutation for Stage {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 74;
    type Input = (Uuid, i64, Vec<(String, Metadata)>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, step, objects): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let sealed = position(ctx, baseline)?.is_some_and(|s| s >= step);
        for (path, meta) in objects {
            if meta.payload < 0
                || meta.payload > meta.encoded
                || !matches!(meta.family.as_str(), "git" | "xet" | "lfs")
            {
                return Ok(MutationResult::Rejected(false));
            }
            let args = [
                key(baseline)?,
                Text(path),
                Integer(step),
                Text(serde_json::to_string(&meta)?),
            ];
            // The inventory may have committed before the worker lost its
            // acknowledgement. Retry against the frozen opening observation.
            let same = if sealed {
                !ctx.query(
                    "SELECT 1 FROM billing_payload_objects WHERE baseline=?1 AND object_key=?2
                    AND opened<=?3 AND (closed IS NULL OR closed>?3) AND metadata=?4 AND visible=1",
                    &args,
                )?
                .rows
                .is_empty()
            } else {
                ctx.query("INSERT INTO billing_payload_objects(baseline,object_key,opened,metadata) VALUES(?,?,?,?)
                    ON CONFLICT DO UPDATE SET object_key=excluded.object_key WHERE metadata=excluded.metadata",&args)?.rows_affected==1
            };
            if !same {
                return Ok(MutationResult::Rejected(false));
            }
        }
        Ok(MutationResult::Success(true))
    }
}

fn position(ctx: &mut Transaction<'_>, baseline: Uuid) -> Result<Option<i64>> {
    let rows = ctx.query(
        "SELECT step FROM billing_payload_position WHERE baseline=?",
        &[key(baseline)?],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([Integer(s)]) => Ok(Some(*s)),
        _ => Err(Error::SchemaUnavailable),
    }
}

pub(crate) struct Publish;

impl Mutation for Publish {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 75;
    type Input = (Uuid, Option<i64>, i64);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, previous, step): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let current = position(ctx, baseline)?;
        if current == Some(step) {
            return Ok(MutationResult::Success(true));
        }
        if current != previous || previous.is_some_and(|s| s.checked_add(1) != Some(step)) {
            return Ok(MutationResult::Rejected(false));
        }
        let args = [key(baseline)?, Integer(step)];
        if previous.is_some() {
            if ctx
                .query(
                    "SELECT 1 FROM billing_payload_steps WHERE baseline=? AND step=?",
                    &args,
                )?
                .rows
                .is_empty()
            {
                return Ok(MutationResult::Rejected(false));
            }
            let changed=ctx.query("SELECT 1 FROM billing_payload_objects previous JOIN billing_payload_objects next USING(baseline,object_key)
                WHERE previous.baseline=?1 AND previous.visible=1 AND previous.closed IS NULL
                AND next.opened=?2 AND previous.metadata<>next.metadata LIMIT 1",&args)?;
            if !changed.rows.is_empty() {
                return Ok(MutationResult::Rejected(false));
            }
            ctx.query("UPDATE billing_payload_objects AS old SET closed=?2 WHERE old.baseline=?1 AND old.visible=1 AND old.closed IS NULL
                AND NOT EXISTS(SELECT 1 FROM billing_payload_objects n WHERE n.baseline=?1 AND n.opened=?2 AND n.object_key=old.object_key)",&args)?;
            // Keep one opening for continuously retained objects. Two
            // intervals for the same bytes would inflate storage charges.
            ctx.query("DELETE FROM billing_payload_objects AS n WHERE n.baseline=?1 AND n.visible=0 AND n.opened=?2
                AND EXISTS(SELECT 1 FROM billing_payload_objects old WHERE old.baseline=?1 AND old.visible=1 AND old.closed IS NULL AND old.object_key=n.object_key)",&args)?;
        }
        ctx.query("UPDATE billing_payload_objects SET visible=1 WHERE baseline=? AND visible=0 AND opened=?",&args)?;
        ctx.query("INSERT INTO billing_payload_position(baseline,step) VALUES(?,?) ON CONFLICT DO UPDATE SET step=excluded.step",&args)?;
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 76;
    type Input = (Uuid, Option<i64>, Vec<Object>, bool);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, step, rows, last): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if let Some(prior) = position(ctx, baseline)? {
            return Ok(MutationResult::Success(Some(prior) == step));
        }
        for row in rows {
            let visible = step.is_some_and(|s| s >= row.opened);
            let saved=ctx.query("INSERT INTO billing_payload_objects(baseline,object_key,opened,closed,metadata,visible)
                VALUES(?,?,?,?,?,?) ON CONFLICT DO UPDATE SET object_key=excluded.object_key
                WHERE metadata=excluded.metadata AND closed IS excluded.closed AND visible=excluded.visible",
                &[key(baseline)?,Text(row.object_key),Integer(row.opened),row.closed.map_or(Null,Integer),
                  Text(serde_json::to_string(&row.metadata)?),Integer(visible.into())])?;
            if saved.rows_affected != 1 {
                return Ok(MutationResult::Rejected(false));
            }
        }
        if last && let Some(step) = step {
            ctx.query(
                "INSERT INTO billing_payload_position(baseline,step) VALUES(?,?)",
                &[key(baseline)?, Integer(step)],
            )?;
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Fork;

impl Mutation for Fork {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 77;
    type Input = (Uuid, i64, Uuid, i64);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (old, step, incoming, source): Self::Input,
    ) -> Result<MutationResult<bool>> {
        if position(ctx, old)? != Some(step) {
            return Ok(MutationResult::Rejected(false));
        }
        if position(ctx, incoming)?.is_none() {
            ctx.query("INSERT INTO billing_payload_objects(baseline,object_key,opened,metadata,visible)
                SELECT ?1,object_key,?2,metadata,1 FROM billing_payload_objects WHERE baseline=?3 AND visible=1 AND closed IS NULL",
                &[key(incoming)?,Integer(source),key(old)?])?;
            ctx.query(
                "INSERT INTO billing_payload_position(baseline,step) VALUES(?,?)",
                &[key(incoming)?, Integer(source)],
            )?;
        }
        Ok(MutationResult::Success(Equivalent::execute(
            ctx,
            (old, step, incoming, source),
        )?))
    }
}

pub(crate) struct Equivalent;

impl Read for Equivalent {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 67;
    type Input = (Uuid, i64, Uuid, i64);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (old, step, incoming, source): Self::Input,
    ) -> Result<bool> {
        if position(ctx, old)? != Some(step) || position(ctx, incoming)?.is_none_or(|v| v < source)
        {
            return Ok(false);
        }
        let diff=ctx.query("WITH previous AS (SELECT object_key,metadata FROM billing_payload_objects WHERE baseline=?1 AND visible=1 AND closed IS NULL),
            initial AS (SELECT object_key,metadata FROM billing_payload_objects WHERE baseline=?2 AND visible=1 AND opened=?3)
            SELECT 1 WHERE EXISTS (SELECT * FROM previous EXCEPT SELECT * FROM initial) OR EXISTS (SELECT * FROM initial EXCEPT SELECT * FROM previous)",
            &[key(old)?,key(incoming)?,Integer(source)])?;
        if !diff.rows.is_empty() {
            return Ok(false);
        }
        let refs=ctx.query("WITH previous AS (SELECT name,record FROM billing_payload_heads h WHERE baseline=?1 AND
            step=(SELECT max(step) FROM billing_payload_heads WHERE baseline=?1 AND name=h.name AND step<=?3)),
            initial AS (SELECT name,record FROM billing_payload_heads WHERE baseline=?2 AND step=-1)
            SELECT 1 WHERE EXISTS(SELECT * FROM previous EXCEPT SELECT * FROM initial)
                OR EXISTS(SELECT * FROM initial EXCEPT SELECT * FROM previous)",&[key(old)?,key(incoming)?,Integer(step)])?;
        Ok(refs.rows.is_empty())
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) enum View {
    Cut(i64),
    Captured,
    Retired(i64),
}

pub(crate) struct Page;

impl Read for Page {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 68;
    type Input = (Uuid, View, Option<(String, i64)>);
    type Output = Vec<Object>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, view, after): Self::Input,
    ) -> Result<Self::Output> {
        let (path, opening) = after.unwrap_or((String::new(), -1));
        let (mode, step) = match view {
            View::Cut(s) => (0, s),
            View::Captured => (1, i64::MAX),
            View::Retired(s) => (2, s),
        };
        let rows=ctx.query("SELECT object_key,opened,CASE WHEN closed<=?4 THEN closed END,metadata FROM billing_payload_objects
            WHERE baseline=?1 AND (object_key,opened)>(?2,?3) AND opened<=?4
              AND (?5=1 OR (visible=1 AND (?5=0 OR closed=?4))) ORDER BY object_key,opened LIMIT 128",
            &[key(baseline)?,Text(path),Integer(opening),Integer(step),Integer(mode)])?;
        rows.rows
            .into_iter()
            .map(|row| {
                let [Text(path), Integer(opened), closed, Text(body)] = row.as_slice() else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok(Object {
                    object_key: path.clone(),
                    opened: *opened,
                    closed: usage::number(closed)?,
                    metadata: serde_json::from_str(body)?,
                })
            })
            .collect()
    }
}

pub(crate) struct Linked;

impl Read for Linked {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 69;
    type Input = (Vec<(Uuid, i64)>, Vec<String>);
    type Output = Vec<String>;

    fn execute(ctx: &mut Transaction<'_>, (scopes, keys): Self::Input) -> Result<Self::Output> {
        let mut linked = std::collections::BTreeSet::new();
        let names = Text(serde_json::to_string(&keys)?);
        for (baseline, after) in scopes {
            let results=ctx.query("SELECT DISTINCT value FROM json_each(?1) WHERE EXISTS(
                SELECT 1 FROM billing_payload_objects WHERE baseline=?2 AND object_key=value AND visible=1 AND opened>?3)",
                &[names.clone(),key(baseline)?,Integer(after)])?;
            for row in results.rows {
                let [Text(path)] = row.as_slice() else {
                    return Err(Error::SchemaUnavailable);
                };
                linked.insert(path.clone());
            }
        }
        Ok(linked.into_iter().collect())
    }
}

// A baseline can already have a nonzero Git sequence. Keep the original
// frontier separate so restoration can compare it after subsequent writes.
pub(crate) const INITIAL: i64 = -1;

pub(crate) struct SaveHeads;

impl Mutation for SaveHeads {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 79;
    type Input = (Uuid, i64, Vec<(String, Vec<u8>)>);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, step, rows): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let frozen = position(ctx, baseline)?.is_some_and(|n| step <= n);
        for (name, record) in rows {
            let args = [
                key(baseline)?,
                Text(name),
                Integer(step),
                SqlValue::Blob(record),
            ];
            let ok = if frozen {
                !ctx.query("SELECT 1 FROM billing_payload_heads WHERE baseline=? AND name=? AND step=? AND record=?",&args)?.rows.is_empty()
            } else {
                ctx.query(
                    "INSERT INTO billing_payload_heads(baseline,name,step,record) VALUES(?,?,?,?)
                    ON CONFLICT DO UPDATE SET name=excluded.name WHERE record=excluded.record",
                    &args,
                )?
                .rows_affected
                    == 1
            };
            if !ok {
                return Ok(MutationResult::Rejected(false));
            }
        }
        Ok(MutationResult::Success(true))
    }
}

pub(crate) struct Heads;

impl Read for Heads {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 72;
    type Input = (Uuid, i64, Option<String>);
    type Output = Vec<(String, Vec<u8>)>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, through, after): Self::Input,
    ) -> Result<Self::Output> {
        let cut = position(ctx, baseline)?.unwrap_or(INITIAL).min(through);
        // A crash between staging names and publishing the inventory must
        // leave every reader on the preceding ref set.
        let result = ctx.query(
            "SELECT name,record FROM billing_payload_heads h
            WHERE baseline=?1 AND name>?2 AND step=(SELECT max(step) FROM billing_payload_heads
                 WHERE baseline=?1 AND name=h.name AND step<=?3)
            ORDER BY name LIMIT 8",
            &[
                key(baseline)?,
                Text(after.unwrap_or_default()),
                Integer(cut),
            ],
        )?;
        result
            .rows
            .into_iter()
            .map(|row| {
                let [Text(name), SqlValue::Blob(record)] = row.as_slice() else {
                    return Err(Error::SchemaUnavailable);
                };
                Ok((name.clone(), record.clone()))
            })
            .collect()
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub(crate) struct Step {
    pub step: i64,
    pub source: String,
    pub native_sequence: i64,
    pub before_digest: String,
    pub after_digest: String,
    pub evidence_digest: String,
}

pub(crate) struct Begin;

impl Mutation for Begin {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 80;
    type Input = (Uuid, Step);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, s): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let changed=ctx.query("INSERT INTO billing_payload_steps(baseline,step,source,native_sequence,before_digest,after_digest,evidence_digest)
            VALUES(?,?,?,?,?,?,?) ON CONFLICT DO UPDATE SET step=excluded.step
            WHERE (source,native_sequence,before_digest,after_digest,evidence_digest)=
                (excluded.source,excluded.native_sequence,excluded.before_digest,excluded.after_digest,excluded.evidence_digest)",
            &[key(baseline)?,Integer(s.step),Text(s.source),Integer(s.native_sequence),Text(s.before_digest),Text(s.after_digest),Text(s.evidence_digest)])?;
        Ok(MutationResult::Success(changed.rows_affected == 1))
    }
}

pub(crate) struct AppliedRoot;

impl Read for AppliedRoot {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 73;
    type Input = (Uuid, String, i64);
    type Output = Option<i64>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (baseline, digest, through): Self::Input,
    ) -> Result<Self::Output> {
        let rows=ctx.query("SELECT s.step FROM billing_payload_steps s JOIN billing_payload_position p USING(baseline)
             WHERE baseline=? AND s.source='root' AND s.after_digest=? AND s.step<=min(p.step,?) LIMIT 2",
            &[key(baseline)?,Text(digest),Integer(through)])?;
        match rows.rows.as_slice() {
            [] => Ok(None),
            [r] => match r.as_slice() {
                [Integer(v)] => Ok(Some(*v)),
                _ => Err(Error::SchemaUnavailable),
            },
            _ => Err(Error::Invalid("ambiguous retired root")),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Clock {
    pub baseline: Uuid,
    pub step: i64,
    pub digest: String,
    pub observed_at_ms: Option<i64>,
    pub etag: Option<String>,
    pub version: Option<String>,
}

pub(crate) struct Clocks;

impl Read for Clocks {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 74;
    type Input = (physical::Target, Uuid, i64, i64);
    type Output = Vec<Clock>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (scope, baseline, after, through): Self::Input,
    ) -> Result<Self::Output> {
        // Look up the actual provider evidence for each step. A missing or
        // mismatched observation must remain a gap, never a zero-byte step.
        ctx.query("SELECT s.step,s.evidence_digest,
                coalesce(g.observation->>'modified_ms',r.observation->>'observed_at_ms'),
                coalesce(g.observation->>'etag',r.observation->>'provider_etag'),
                coalesce(g.observation->>'version',r.observation->>'provider_version')
            FROM billing_payload_steps s JOIN billing_payload_position p USING(baseline)
            LEFT JOIN billing_git_publications g ON s.source='git' AND (g.repository,g.organization,g.epoch,g.generation,g.sequence,g.activation)
                 =(?1,?2,?3,?4,s.native_sequence,s.evidence_digest)
            LEFT JOIN billing_roots r ON s.source='root' AND s.evidence_digest=s.after_digest AND
                 (r.repository,r.organization,r.epoch,r.generation,r.predecessor,r.successor,r.observation->>'prepared',r.observation->>'observed')
                 =(?1,?2,?3,?4,s.before_digest,s.after_digest,s.native_sequence,s.native_sequence)
            WHERE s.baseline=?5 AND s.step>?6 AND s.step<=min(p.step,?7) ORDER BY s.step LIMIT 128",
            &[key(scope.repository)?,key(scope.organization)?,Integer(scope.epoch),Integer(scope.generation),key(baseline)?,Integer(after),Integer(through)])?
            .rows.into_iter().map(|r|{
                let [Integer(step),Text(digest),time,etag,version]=r.as_slice() else{return Err(Error::SchemaUnavailable)};
                Ok(Clock{baseline,step:*step,digest:digest.clone(),observed_at_ms:usage::number(time)?,etag:usage::text(etag)?,version:usage::text(version)?})
            }).collect()
    }
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 75;
    type Input = (physical::Target, i64, String);
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (s, sequence, root): Self::Input) -> Result<bool> {
        let rows=ctx.query("SELECT 1 WHERE EXISTS(SELECT 1 FROM billing_git_publications WHERE repository=?1 AND organization=?2
            AND epoch=?3 AND generation=?4 AND sequence>?5) OR EXISTS(SELECT 1 FROM billing_roots WHERE repository=?1 AND organization=?2
            AND epoch=?3 AND generation=?4 AND predecessor=?6 AND observation IS NOT NULL)",
            &[key(s.repository)?,key(s.organization)?,Integer(s.epoch),Integer(s.generation),Integer(sequence),Text(root)])?;
        Ok(!rows.rows.is_empty())
    }
}

#[cfg(test)]
pub(crate) struct Steps;

#[cfg(test)]
impl Read for Steps {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 76;
    type Input = Uuid;
    type Output = Vec<(Step, bool)>;

    fn execute(ctx: &mut Transaction<'_>, baseline: Uuid) -> Result<Self::Output> {
        ctx.query("SELECT s.step,source,native_sequence,before_digest,after_digest,evidence_digest,s.step<=coalesce(p.step,-1)
            FROM billing_payload_steps s LEFT JOIN billing_payload_position p USING(baseline)
            WHERE s.baseline=? ORDER BY s.step",&[key(baseline)?])?.rows.into_iter().map(|row|{
                let [Integer(step),Text(source),Integer(n),Text(before),Text(after),Text(digest),Integer(applied)]=row.as_slice() else{return Err(Error::SchemaUnavailable)};
                Ok((Step{step:*step,source:source.clone(),native_sequence:*n,before_digest:before.clone(),after_digest:after.clone(),evidence_digest:digest.clone()},*applied==1))
            }).collect()
    }
}
