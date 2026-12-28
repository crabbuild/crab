//! Small inventory headers and custody pins. Root bytes, ref heads and object
//! observations are staged independently and become reachable at publication.
use super::*;
use MutationResult::{Rejected, Success};
use SqlValue::{Blob, Integer, Null, Text};
use physical::{Outcome, Phase, Target};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Position {
    pub sequence: i64,
    pub step: i64,
    pub digest: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Git {
    pub id: Uuid,
    pub sequence: i64,
    pub root: String,
    pub size: i64,
    pub view: String,
    pub frontier: String,
    pub etag: Option<String>,
    pub version: Option<String>,
    pub next: i32,
    pub completed: Option<i64>,
    pub projected: Option<Position>,
}

impl Git {
    pub(crate) fn initial(&self) -> Position {
        Position {
            sequence: self.sequence,
            step: self.sequence,
            digest: self.root.clone(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Asset {
    pub id: Uuid,
    pub head: assets::Cursor,
    pub cursor: Option<String>,
    pub completed: Option<i64>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Origin {
    Scan,
    Empty(i64),
    Imported(Option<i64>),
    Restored(Uuid),
    Transferred(Uuid),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Header {
    pub scope: Target,
    pub provider: String,
    pub prefix: String,
    pub git: Option<Git>,
    pub asset: Option<Asset>,
    pub origin: Origin,
    pub retired: Option<Uuid>,
    pub sealed: bool,
}

impl Header {
    pub(crate) fn pair(&self) -> Option<(&Git, &Asset)> {
        Some((self.git.as_ref()?, self.asset.as_ref()?))
    }

    pub(crate) fn complete(&self) -> Option<(&Git, &Asset)> {
        let (g, a) = self.pair()?;
        g.completed?;
        a.completed?;
        Some((g, a))
    }

    pub(crate) fn matches(&self, t: Target, provider: &str, prefix: &str) -> bool {
        self.scope == t && self.provider == provider && self.prefix == prefix
    }

    fn save(&self, ctx: &Transaction<'_>) -> Result<()> {
        let t = self.scope;
        let restoring = matches!(self.origin, Origin::Restored(_)) && self.complete().is_none();
        let args = [
            key(t.repository)?,
            Integer(t.epoch),
            Integer(t.generation),
            key(t.organization)?,
            self.git
                .as_ref()
                .map(|g| key(g.id))
                .transpose()?
                .unwrap_or(Null),
            self.asset
                .as_ref()
                .map(|a| key(a.id))
                .transpose()?
                .unwrap_or(Null),
            self.retired.map(key).transpose()?.unwrap_or(Null),
            Integer(restoring.into()),
            Text(serde_json::to_string(self)?),
        ];
        let changed=ctx.query("INSERT INTO billing_inventory(repository,epoch,generation,organization,payload,asset,retired,restoring,header)
            VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(repository,epoch,generation) DO UPDATE SET
            payload=excluded.payload,asset=excluded.asset,retired=excluded.retired,restoring=excluded.restoring,header=excluded.header
            WHERE organization=excluded.organization AND retired IS excluded.retired",&args)?;
        if changed.rows_affected != 1 {
            return Err(Error::Invalid("inventory changed ownership"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Find {
    Epoch(Uuid, i64, i64),
    Live(Uuid),
    Payload(Uuid),
    Asset(Uuid),
    Restoring(Uuid, Uuid, i64, i64),
}

fn decode(row: &[SqlValue]) -> Result<Header> {
    let [Text(data), retired] = row else {
        return Err(Error::SchemaUnavailable);
    };
    let mut h: Header = serde_json::from_str(data)?;
    h.retired = match retired {
        Null => None,
        Blob(id) => Some(Uuid::from_slice(id).map_err(|_| Error::SchemaUnavailable)?),
        _ => return Err(Error::SchemaUnavailable),
    };
    Ok(h)
}

pub(crate) struct Lookup;

impl Read for Lookup {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 83;
    type Input = Find;
    type Output = Option<Header>;

    fn execute(ctx: &mut Transaction<'_>, find: Find) -> Result<Self::Output> {
        let r=match find {
            Find::Epoch(repo,epoch,generation)=>ctx.query("SELECT header,retired FROM billing_inventory WHERE repository=? AND epoch=? AND generation=?",&[key(repo)?,Integer(epoch),Integer(generation)])?,
            Find::Live(repo)=>ctx.query("SELECT header,retired FROM billing_inventory WHERE repository=? AND retired IS NULL",&[key(repo)?])?,
            Find::Payload(id)=>ctx.query("SELECT header,retired FROM billing_inventory WHERE payload=?",&[key(id)?])?,
            Find::Asset(id)=>ctx.query("SELECT header,retired FROM billing_inventory WHERE asset=?",&[key(id)?])?,
            Find::Restoring(repo,org,through,generation)=>ctx.query("SELECT header,retired FROM billing_inventory WHERE repository=? AND organization=? AND epoch<=? AND generation=? AND restoring=1 ORDER BY epoch LIMIT 1",&[key(repo)?,key(org)?,Integer(through),Integer(generation)])?,
        };
        r.rows.first().map(|r| decode(r)).transpose()
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Range {
    Payer(Uuid),
    Repository(Uuid),
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 84;
    type Input = (Range, Option<(Uuid, i64, i64)>);
    type Output = Vec<Header>;

    fn execute(ctx: &mut Transaction<'_>, (scope, after): Self::Input) -> Result<Self::Output> {
        let (repo, e, g) = after.unwrap_or((Uuid::nil(), -1, 0));
        let mut args = vec![Blob(repo.as_bytes().to_vec()), Integer(e), Integer(g)];
        let rows = match scope {
            Range::Payer(org) => {
                args.push(key(org)?);
                ctx.query("SELECT header,retired FROM billing_inventory WHERE (repository,epoch,generation)>(?,?,?) AND organization=? ORDER BY repository,epoch,generation LIMIT 64",&args)?
            }
            Range::Repository(id) => {
                args.push(key(id)?);
                ctx.query("SELECT header,retired FROM billing_inventory WHERE (repository,epoch,generation)>(?,?,?) AND repository=? ORDER BY repository,epoch,generation LIMIT 64",&args)?
            }
        };
        rows.rows.iter().map(|r| decode(r)).collect()
    }
}

fn retirement(ctx: &Transaction<'_>, t: Target) -> Result<Option<Uuid>> {
    let rows = ctx.query(
        "SELECT event FROM billing_lifecycle WHERE organization=? AND repository=? AND epoch=?
        AND action IN ('deleted','transferred_out') ORDER BY revision LIMIT 1",
        &[key(t.organization)?, key(t.repository)?, Integer(t.epoch)],
    )?;
    match rows.rows.first().map(Vec::as_slice) {
        None => Ok(None),
        Some([Blob(bytes)]) => Ok(Some(
            Uuid::from_slice(bytes).map_err(|_| Error::SchemaUnavailable)?,
        )),
        _ => Err(Error::SchemaUnavailable),
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Change {
    #[cfg(test)]
    Fixture(Box<Header>),
    Open(Box<Header>, Option<String>, Vec<assets::Interval>),

    Apply(Option<Uuid>, <assets::Apply as Mutation>::Input),
    Stage(
        Option<Uuid>,
        Option<i64>,
        <payload::Stage as Mutation>::Input,
    ),
    Begin(Option<Uuid>, Position, <payload::Begin as Mutation>::Input),
    History(Target, String, history::Change),
    ResetAsset(Uuid, String),
    ResetGit(Uuid),
    Progress(Uuid, i32, Option<Uuid>, bool),
    Publish(Uuid, Option<Uuid>, Option<i64>, Position),
    Imported(Uuid, i32, Option<Uuid>, i64),
    Retire(Uuid, Uuid, Uuid, i64, String, assets::Cursor),
    Finish(Uuid, Uuid),
}

pub(crate) struct Update;

impl Mutation for Update {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 83;
    type Input = Change;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, change: Change) -> Result<MutationResult<bool>> {
        use Change::*;
        let now = ctx.now_ms();
        let header = match change {
            #[cfg(test)]
            Fixture(h) => *h,
            Open(input, previous, rows) => {
                let mut h = *input;
                let t = h.scope;
                if h.retired.is_some() || h.sealed {
                    return Ok(Rejected(false));
                }
                let existing = Lookup::execute(ctx, Find::Live(t.repository))?;
                if let Some(ref old) = existing
                    && (!old.matches(t, &h.provider, &h.prefix)
                        || old.origin != Origin::Scan
                        || h.origin != Origin::Scan)
                {
                    return Ok(Rejected(false));
                }
                if retirement(ctx,t)?.is_some() || !ctx.query("SELECT 1 FROM billing_lifecycle WHERE organization=? AND repository=? AND epoch=? AND action='transferred_in'",
                    &[key(t.organization)?,key(t.repository)?,Integer(t.epoch)])?.rows.is_empty(){return Ok(Rejected(false))}
                if let Some(a) = h.asset.as_mut()
                    && h.origin == Origin::Scan
                {
                    let old = existing.as_ref().and_then(|h| h.asset.as_ref());
                    if old.map(|a| (a.id, a.cursor.as_ref(), &a.head))
                        != previous.as_ref().map(|c| (a.id, Some(c), &a.head))
                    {
                        return Ok(Rejected(false));
                    }
                    a.completed = a.cursor.is_none().then_some(now);
                    if !matches!(
                        assets::Seed::execute(
                            ctx,
                            (a.id, rows, a.completed.map(|_| a.head.clone()))
                        )?,
                        Success(true)
                    ) {
                        return Ok(Rejected(false));
                    }
                    h.git = existing.and_then(|old| old.git);
                } else {
                    if existing.as_ref().is_some_and(|old| old.git.is_some()) {
                        return Ok(Rejected(false));
                    }
                    match h.origin {
                        Origin::Scan => h.asset = existing.and_then(|old| old.asset),
                        Origin::Empty(ms) => {
                            let (g, a) = h.complete().ok_or(Error::SchemaUnavailable)?;
                            if g.completed != Some(ms)
                                || a.completed != Some(ms)
                                || g.sequence != 0
                                || a.head != (0, None)
                                || !matches!(
                                    payload::Publish::execute(ctx, (g.id, None, 0))?,
                                    Success(true)
                                )
                                || !matches!(
                                    assets::Seed::execute(
                                        ctx,
                                        (a.id, Vec::new(), Some(a.head.clone()))
                                    )?,
                                    Success(true)
                                )
                            {
                                return Ok(Rejected(false));
                            }
                        }
                        Origin::Imported(None) => {
                            let a = h.asset.as_mut().ok_or(Error::SchemaUnavailable)?;
                            a.completed = Some(now);
                            if !matches!(
                                assets::Seed::execute(
                                    ctx,
                                    (a.id, Vec::new(), Some(a.head.clone()))
                                )?,
                                Success(true)
                            ) {
                                return Ok(Rejected(false));
                            }
                        }
                        Origin::Restored(_) => {}
                        _ => return Ok(Rejected(false)),
                    }
                }
                h
            }
            Apply(exit, input) => {
                let Some(h) = Lookup::execute(ctx, Find::Asset(input.1))? else {
                    return Ok(Rejected(false));
                };
                if h.retired != exit || h.sealed || h.scope.repository != input.0 {
                    return Ok(Rejected(false));
                }
                return match assets::Apply::execute(ctx, input)? {
                    Success(None | Some(true)) => Ok(Success(true)),
                    _ => Ok(Rejected(false)),
                };
            }
            Stage(exit, previous, input) => {
                let Some(h) = Lookup::execute(ctx, Find::Payload(input.0))? else {
                    return Ok(Rejected(false));
                };
                let g = h.git.ok_or(Error::SchemaUnavailable)?;
                let valid = match previous {
                    None => g.completed.is_none() && g.sequence == input.1,
                    Some(step) => {
                        g.projected.is_some_and(|p| p.step == step)
                            && step.checked_add(1) == Some(input.1)
                    }
                };
                if !valid || h.retired != exit || h.sealed {
                    return Ok(Rejected(false));
                }
                return payload::Stage::execute(ctx, input);
            }
            Begin(exit, pos, input) => {
                let Some(h) = Lookup::execute(ctx, Find::Payload(input.0))? else {
                    return Ok(Rejected(false));
                };
                if h.retired != exit || h.sealed || h.git.and_then(|g| g.projected) != Some(pos) {
                    return Ok(Rejected(false));
                }
                return payload::Begin::execute(ctx, input);
            }
            History(t, digest, op) => {
                let Some(h) = Lookup::execute(ctx, Find::Live(t.repository))? else {
                    return Ok(Rejected(false));
                };
                if h.scope != t
                    || h.git
                        .and_then(|g| g.projected)
                        .is_none_or(|p| p.digest != digest)
                {
                    return Ok(Rejected(false));
                }
                return history::Update::execute(ctx, (t.repository, op));
            }
            ResetAsset(id, cursor) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Asset(id))? else {
                    return Ok(Rejected(false));
                };
                if h.origin != Origin::Scan
                    || h.retired.is_some()
                    || h.asset.take().and_then(|a| a.cursor) != Some(cursor)
                {
                    return Ok(Rejected(false));
                }
                h
            }
            ResetGit(id) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                if h.origin != Origin::Scan
                    || h.retired.is_some()
                    || h.git.take().is_none_or(|g| g.completed.is_some())
                {
                    return Ok(Rejected(false));
                }
                h
            }
            Progress(id, cursor, exit, finish) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                let g = h.git.as_mut().ok_or(Error::SchemaUnavailable)?;
                if g.next != cursor || g.completed.is_some() || h.retired != exit {
                    return Ok(Rejected(false));
                }
                if finish {
                    g.completed = Some(now)
                } else {
                    g.next = g.next.checked_add(1).ok_or(Error::SchemaUnavailable)?
                }
                h
            }
            Publish(id, exit, previous, position) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                let g = h.git.as_mut().ok_or(Error::SchemaUnavailable)?;
                if h.retired != exit
                    || h.sealed
                    || g.completed.is_none()
                    || g.projected.as_ref().map(|p| p.step) != previous
                    || (previous.is_none() && position != g.initial())
                    || !matches!(
                        payload::Publish::execute(ctx, (id, previous, position.step))?,
                        Success(true)
                    )
                {
                    return Ok(Rejected(false));
                }
                g.projected = Some(position);
                h
            }
            Imported(id, end, exit, ms) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                if !matches!(h.origin, Origin::Imported(None))
                    || ms <= 0
                    || h.retired != exit
                    || h.git
                        .as_ref()
                        .is_none_or(|g| g.next != end || g.completed.is_some())
                {
                    return Ok(Rejected(false));
                }
                h.origin = Origin::Imported(Some(ms));
                h.git.as_mut().ok_or(Error::SchemaUnavailable)?.completed = Some(now);
                h
            }
            Retire(id, asset, event, sequence, root, head) => {
                let Some(mut h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                let Some((g, a)) = h.complete() else {
                    return Ok(Rejected(false));
                };
                if h.retired != Some(event)
                    || a.id != asset
                    || g.projected
                        .as_ref()
                        .is_none_or(|p| p.sequence != sequence || p.digest != root)
                    || assets::Position::execute(ctx, asset)? != Some(head)
                {
                    return Ok(Rejected(false));
                }
                h.sealed = true;
                h
            }
            Finish(id, old) => {
                let Some(h) = Lookup::execute(ctx, Find::Payload(id))? else {
                    return Ok(Rejected(false));
                };
                if h.complete().is_some() {
                    return Ok(Success(true));
                }
                let Origin::Restored(event) = h.origin else {
                    return Ok(Rejected(false));
                };
                return finish(ctx, h, old, event);
            }
        };
        header.save(ctx)?;
        Ok(Success(true))
    }
}

// The outgoing seal freezes both projections while provider custody is
// checked. Only publish the new owner if the copied intervals still match.
fn finish(
    ctx: &mut Transaction<'_>,
    mut h: Header,
    old: Uuid,
    event: Uuid,
) -> Result<MutationResult<bool>> {
    let Some(previous) = Lookup::execute(ctx, Find::Payload(old))? else {
        return Ok(Rejected(false));
    };
    let Some((g, a)) = previous.complete() else {
        return Ok(Rejected(false));
    };
    let Some(pos) = &g.projected else {
        return Ok(Rejected(false));
    };
    let Some((next, b)) = h.pair() else {
        return Ok(Rejected(false));
    };
    if previous.scope.repository != h.scope.repository
        || previous.scope.epoch >= h.scope.epoch
        || previous.provider != h.provider
        || previous.prefix != h.prefix
        || !previous.sealed
        || previous.retired != Some(event)
        || next.sequence != pos.sequence
        || next.root != pos.digest
        || !payload::Equivalent::execute(ctx, (old, pos.step, next.id, next.sequence))?
        || !assets::Equivalent::execute(ctx, (a.id, b.id, b.head.clone()))?
    {
        return Ok(Rejected(false));
    }
    let now = ctx.now_ms();
    let git = h.git.as_mut().ok_or(Error::SchemaUnavailable)?;
    git.completed = Some(now);
    git.projected = Some(git.initial());
    h.asset.as_mut().ok_or(Error::SchemaUnavailable)?.completed = Some(now);
    h.retired = retirement(ctx, h.scope)?;
    h.save(ctx)?;
    Ok(Success(true))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Pin {
    pub event: Uuid,
    pub revision: i64,
    pub source: Target,
    pub payload: Uuid,
    pub asset: Uuid,
    pub incoming: Header,
    pub completed: bool,
}

pub(crate) struct Handoff;

impl Read for Handoff {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 85;
    type Input = Uuid;
    type Output = Option<Pin>;

    fn execute(ctx: &mut Transaction<'_>, event: Uuid) -> Result<Self::Output> {
        let rows = ctx.query(
            "SELECT pin,completed FROM billing_handoffs WHERE event=?",
            &[key(event)?],
        )?;
        match rows.rows.first().map(Vec::as_slice) {
            None => Ok(None),
            Some([Text(data), Integer(completed)]) => {
                let mut pin: Pin = serde_json::from_str(data)?;
                pin.completed = *completed == 1;
                Ok(Some(pin))
            }
            _ => Err(Error::SchemaUnavailable),
        }
    }
}

pub(crate) struct Pending;

impl Read for Pending {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 86;
    type Input = (i64, Option<(i64, Uuid)>);
    type Output = Vec<(Uuid, Uuid, i64, Uuid, i64)>;

    fn execute(ctx: &mut Transaction<'_>, (through, after): Self::Input) -> Result<Self::Output> {
        let (rev, event) = after.unwrap_or((0, Uuid::nil()));
        let rows=ctx.query("SELECT pin FROM billing_handoffs WHERE completed=0 AND revision<=? AND (revision,event)>(?,?) ORDER BY revision,event LIMIT 64",
            &[Integer(through),Integer(rev),Blob(event.as_bytes().to_vec())])?;
        rows.rows
            .into_iter()
            .map(|r| {
                let [Text(s)] = r.as_slice() else {
                    return Err(Error::SchemaUnavailable);
                };
                let pin: Pin = serde_json::from_str(s)?;
                Ok((
                    pin.event,
                    pin.source.repository,
                    pin.revision,
                    pin.source.organization,
                    pin.source.epoch,
                ))
            })
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Move {
    Prepare(Box<Pin>),
    Complete(Uuid),
    Discard(Uuid),
}

pub(crate) struct Transfer;

impl Mutation for Transfer {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 84;
    type Input = Move;
    type Output = Outcome;

    fn execute(ctx: &mut Transaction<'_>, op: Move) -> Result<MutationResult<Outcome>> {
        let (pin, phase) = match op {
            Move::Prepare(pin) => {
                let t = pin.source;
                let to = pin.incoming.scope;
                let Some(old) = Lookup::execute(ctx, Find::Live(t.repository))? else {
                    return Ok(Rejected(Outcome::Conflict));
                };
                if !old.matches(t,&pin.incoming.provider,&pin.incoming.prefix) ||
                    old.complete().map(|(g,a)|(g.id,a.id))!=Some((pin.payload,pin.asset)) ||
                    to.repository!=t.repository || to.generation!=t.generation || to.epoch<=t.epoch ||
                    to.organization==t.organization || pin.incoming.origin!=Origin::Transferred(pin.event) ||
                    ctx.query("INSERT INTO billing_handoffs(event,repository,epoch,revision,completed,pin)
                    VALUES(?,?,?,?,0,?) ON CONFLICT DO NOTHING",&[key(pin.event)?,key(t.repository)?,Integer(to.epoch),
                        Integer(pin.revision),Text(serde_json::to_string(&pin)?)])?.rows_affected!=1{
                    return Ok(Rejected(Outcome::Conflict))
                }
                (*pin, Phase::Prepare)
            }
            Move::Complete(event) | Move::Discard(event) => {
                let Some(pin) = Handoff::execute(ctx, event)? else {
                    return Ok(Rejected(Outcome::Conflict));
                };
                let to = pin.incoming.scope;
                let t = pin.source;
                if matches!(op, Move::Complete(_)) {
                    if pin.completed {
                        return Ok(Success(Outcome::Applied));
                    }
                    let proof=ctx.query("SELECT 1 FROM billing_lifecycle s JOIN billing_lifecycle d USING(repository,event,revision,recorded_ms)
                        WHERE s.repository=? AND s.event=? AND s.revision=? AND s.action='transferred_out'
                        AND d.action='transferred_in' AND s.organization=? AND s.epoch=? AND d.organization=? AND d.epoch=?",
                        &[key(t.repository)?,key(event)?,Integer(pin.revision.checked_add(1).ok_or(Error::SchemaUnavailable)?),
                          key(t.organization)?,Integer(t.epoch),key(to.organization)?,Integer(to.epoch)])?;
                    if proof.rows.is_empty()
                        || !matches!(
                            finish(ctx, pin.incoming.clone(), pin.payload, event)?,
                            Success(true)
                        )
                    {
                        return Ok(Rejected(Outcome::Inconsistent));
                    }
                    ctx.query(
                        "UPDATE billing_handoffs SET completed=1 WHERE event=?",
                        &[key(event)?],
                    )?;
                    (pin, Phase::Complete)
                } else {
                    if pin.completed || retirement(ctx, t)?.is_some() {
                        return Ok(Rejected(Outcome::Conflict));
                    }
                    ctx.query("DELETE FROM billing_handoffs WHERE event=?", &[key(event)?])?;
                    (pin, Phase::Discard)
                }
            }
        };
        // A rejected quota decision must roll back the pin as well as the
        // claims. Never release the sender separately from receiver publication.
        physical::Transfer::execute(
            ctx,
            (
                pin.event,
                pin.source,
                pin.incoming.scope.organization,
                phase,
            ),
        )
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Legacy {
    Baseline(Header),
    Transfer(Pin),
    Finish,
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 85;
    type Input = Legacy;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, item: Legacy) -> Result<MutationResult<()>> {
        if ctx.query("SELECT 1 FROM billing_import WHERE headers_ready=0 AND inventory_ready=1 AND history_ready=1 AND traffic_ready=1",&[])?.rows.is_empty(){
            return Err(Error::Invalid("inventory import closed"))
        }
        match item {
            Legacy::Baseline(mut h) => {
                let exit = retirement(ctx, h.scope)?;
                if h.retired.is_some() && h.retired != exit {
                    return Err(Error::Invalid("inventory retirement mismatch"));
                }
                h.retired = exit;
                h.save(ctx)?;
            }
            Legacy::Transfer(pin) => {
                let t = pin.incoming.scope;
                if ctx.query("INSERT INTO billing_handoffs(event,repository,epoch,revision,completed,pin) VALUES(?,?,?,?,?,?)
                    ON CONFLICT(event) DO UPDATE SET pin=excluded.pin WHERE pin=excluded.pin",
                    &[key(pin.event)?,key(t.repository)?,Integer(t.epoch),Integer(pin.revision),
                    Integer(pin.completed.into()),Text(serde_json::to_string(&pin)?)])?.rows_affected!=1 {
                    return Err(Error::Invalid("conflicting transfer pin"))
                }
            }
            Legacy::Finish => {
                ctx.query("UPDATE billing_import SET headers_ready=1", &[])?;
            }
        }
        Ok(Success(()))
    }
}
