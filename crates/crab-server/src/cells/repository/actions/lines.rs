//! Keep the commits of push events while a run can still read them.
//!
//! An event needs no private ref as long as its branch reaches its commit. All
//! events of a branch therefore share one line. A server publication that
//! rewrites or deletes the branch creates one root for the previous tip in its
//! own transaction. That closes the line, and the root goes with its last event.
//! A direct storage writer bypasses this, so a run can then lose its commit.
use super::*;

const OPEN: &str = "actions/v1/open-lines/";
const WAKE: &str = "actions/v1/line-wake/";

/// The previous tip of a branch that a publication rewrites or deletes.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tip {
    pub repository: Uuid,
    pub reference: String,
    pub commit: String,
    /// Names the private root. The plan and the branch determine it.
    pub event: Uuid,
}

#[derive(Deserialize, Serialize)]
struct Line {
    reference: String,
    // Pending events and runs that need a commit of this line.
    holders: u32,
    root: Option<Root>,
}

#[derive(Deserialize, Serialize)]
struct Root {
    tip: Tip,
    transaction: String,
    // Set once the last holder has left.
    at: Option<i64>,
}

fn key(id: Uuid) -> String {
    format!("actions/v1/lines/{id}")
}

// A ref name can be longer than a document key.
fn open(reference: &str) -> String {
    format!("{OPEN}{}", blake3::hash(reference.as_bytes()))
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

fn load(ctx: &Transaction<'_>, id: Uuid) -> Result<Line> {
    ctx.document(&key(id))?
        .ok_or(Error::Invalid("Missing Actions branch line"))
}

/// The branches that events still rely on.
pub(in crate::cells::repository) fn held(ctx: &Transaction<'_>) -> Result<Vec<String>> {
    let mut held = Vec::new();
    let mut last = None;
    loop {
        let page = ctx.documents_after::<(String, Uuid)>(OPEN, last.as_deref(), 50)?;
        let Some((key, _)) = page.last() else {
            return Ok(held);
        };
        last = Some(key.clone());
        held.extend(page.into_iter().map(|(_, (reference, _))| reference));
    }
}

/// Adds a holder to the line that ends at the current tip of this branch.
pub(super) fn enter(ctx: &Transaction<'_>, reference: &str) -> Result<Uuid> {
    if let Some((_, id)) = ctx.document::<(String, Uuid)>(&open(reference))? {
        hold(ctx, id)?;
        return Ok(id);
    }
    let id = Uuid::now_v7();
    let line = Line {
        reference: reference.to_owned(),
        holders: 1,
        root: None,
    };
    ctx.put_document(&open(reference), &(reference, id))?;
    ctx.put_document(&key(id), &line)?;
    Ok(id)
}

pub(super) fn hold(ctx: &Transaction<'_>, id: Uuid) -> Result<()> {
    let mut line = load(ctx, id)?;
    line.holders += 1;
    ctx.put_document(&key(id), &line)
}

/// Removes a holder. Without any, the line ends and its root can go.
pub(in crate::cells::repository) fn leave(ctx: &Transaction<'_>, id: Uuid) -> Result<()> {
    let mut line = load(ctx, id)?;
    line.holders = line
        .holders
        .checked_sub(1)
        .ok_or(Error::Invalid("Actions branch line underflow"))?;
    if line.holders == 0 {
        let Some(root) = &mut line.root else {
            ctx.delete_document(&open(&line.reference))?;
            ctx.delete_document(&key(id))?;
            return Ok(());
        };
        let now = ctx.now_ms();
        root.at = Some(now);
        ctx.put_document(&wake(now, id), &(now, id))?;
    }
    ctx.put_document(&key(id), &line)?;
    schedule(ctx)
}

/// Moves the events of these branches to the roots that `transaction` created.
///
/// The caller holds each returned line and must leave it. A line whose events
/// have all ended since the publisher asked for them ends with that.
pub(in crate::cells::repository) fn close(
    ctx: &Transaction<'_>,
    transaction: &str,
    tips: Vec<Tip>,
) -> Result<BTreeMap<String, Uuid>> {
    let mut closed = BTreeMap::new();
    for tip in tips {
        let reference = tip.reference.clone();
        let id = enter(ctx, &reference)?;
        ctx.delete_document(&open(&reference))?;
        let mut line = load(ctx, id)?;
        line.root = Some(Root {
            tip,
            transaction: transaction.to_owned(),
            at: None,
        });
        ctx.put_document(&key(id), &line)?;
        closed.insert(reference, id);
    }
    Ok(closed)
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

/// A root that no event needs any more.
pub(crate) struct Unused {
    pub line: Uuid,
    pub tip: Tip,
    pub transaction: String,
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut line = load(ctx, id)?;
    let root = line
        .root
        .as_mut()
        .filter(|root| root.at == Some(at))
        .ok_or(Error::RequestConflict)?;
    // An unused root does no harm, so a lasting failure must not cost more.
    let retry = ctx.now_ms().saturating_add(retention::RETRY_MS);
    root.at = Some(retry);
    let unused = Unused {
        line: id,
        tip: root.tip.clone(),
        transaction: root.transaction.clone(),
    };
    ctx.delete_document(&wake(at, id))?;
    ctx.put_document(&wake(retry, id), &(retry, id))?;
    ctx.put_document(&key(id), &line)?;
    schedule(ctx)?;
    Ok(Some(push::Work::RemoveRoot(Box::new(unused))))
}

/// Forgets a line once Git no longer has its root.
pub(crate) struct Removed;

impl Mutation for Removed {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6128;
    type Input = Uuid;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, id: Uuid) -> Result<MutationResult<()>> {
        // A lost reply repeats the command.
        if let Some(line) = ctx.document::<Line>(&key(id))? {
            let at = line
                .root
                .and_then(|root| root.at)
                .ok_or(Error::RequestConflict)?;
            ctx.delete_document(&wake(at, id))?;
            ctx.delete_document(&key(id))?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}
