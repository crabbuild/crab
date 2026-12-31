//! Keep the commits of events and requests while a run can still read them.
//!
//! A push event needs no private ref as long as its branch reaches its commit.
//! All such events of a branch share one open line. A server publication that
//! rewrites or deletes the branch creates one private root for the previous tip
//! in its own transaction, and that closes the line. The merge of a pull request
//! event and the commit of a manual request have a root of their own from the
//! start. A root goes with the last holder of its line.
//! A direct storage writer bypasses this, so a run can then lose its commit.
use super::*;

const OPEN: &str = "actions/v1/open-lines/";
const WAKE: &str = "actions/v1/line-wake/";
#[cfg(not(test))]
pub(super) const RETRY_MS: i64 = 3_600_000;
#[cfg(test)]
pub(super) const RETRY_MS: i64 = 5_000;

/// A commit that a private ref keeps.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Root {
    pub repository: Uuid,
    pub name: String,
    pub commit: String,
}

impl Root {
    /// The commit that an event or a request published under its own ID.
    pub(super) fn source(binding: &Binding, commit: &str) -> Self {
        Self {
            repository: binding.repository,
            name: crate::git::actions_root(binding.submission, crate::git::ACTIONS_SOURCE),
            commit: commit.to_owned(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Line {
    // Pending events and runs that need a commit of this line.
    holders: u32,
    end: End,
}

#[derive(Deserialize, Serialize)]
enum End {
    Branch(String),
    Root {
        root: Root,
        transaction: String,
        // Set once the last holder has left.
        at: Option<i64>,
    },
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
        .ok_or(Error::Invalid("Missing Actions line"))
}

pub(in crate::cells::repository) fn has_open(ctx: &Transaction<'_>) -> Result<bool> {
    Ok(!ctx
        .documents_after::<(String, Uuid)>(OPEN, None, 1)?
        .is_empty())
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
        holders: 1,
        end: End::Branch(reference.to_owned()),
    };
    ctx.put_document(&open(reference), &(reference, id))?;
    ctx.put_document(&key(id), &line)?;
    Ok(id)
}

/// Starts a line at the root that `transaction` created, with one holder.
pub(super) fn keep(ctx: &Transaction<'_>, root: Root, transaction: &str) -> Result<Uuid> {
    let id = Uuid::now_v7();
    let line = Line {
        holders: 1,
        end: End::Root {
            root,
            transaction: transaction.to_owned(),
            at: None,
        },
    };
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
        .ok_or(Error::Invalid("Actions line underflow"))?;
    if line.holders == 0 {
        match &mut line.end {
            End::Branch(reference) => {
                ctx.delete_document(&open(reference))?;
                ctx.delete_document(&key(id))?;
                return Ok(());
            }
            End::Root { at, .. } => {
                let now = ctx.now_ms();
                *at = Some(now);
                ctx.put_document(&wake(now, id), &(now, id))?;
            }
        }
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
    tips: BTreeMap<String, Root>,
) -> Result<BTreeMap<String, Uuid>> {
    let mut closed = BTreeMap::new();
    for (reference, root) in tips {
        let id = enter(ctx, &reference)?;
        ctx.delete_document(&open(&reference))?;
        let mut line = load(ctx, id)?;
        line.end = End::Root {
            root,
            transaction: transaction.to_owned(),
            at: None,
        };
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

/// A root that nothing needs any more.
pub(crate) struct Unused {
    pub line: Uuid,
    pub root: Root,
    pub transaction: String,
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some((time, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut line = load(ctx, id)?;
    let End::Root {
        root,
        transaction,
        at,
    } = &mut line.end
    else {
        return Err(Error::RequestConflict);
    };
    // An unused root does no harm, so a lasting failure must not cost more.
    let retry = ctx.now_ms().saturating_add(RETRY_MS);
    if at.replace(retry) != Some(time) {
        return Err(Error::RequestConflict);
    }
    let unused = Unused {
        line: id,
        root: root.clone(),
        transaction: transaction.clone(),
    };
    ctx.delete_document(&wake(time, id))?;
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
            let End::Root { at: Some(at), .. } = line.end else {
                return Err(Error::RequestConflict);
            };
            ctx.delete_document(&wake(at, id))?;
            ctx.delete_document(&key(id))?;
            schedule(ctx)?;
        }
        Ok(MutationResult::Success(()))
    }
}
