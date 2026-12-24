//! Bind PR updates to the public Git decision. Only its retirement may
//! wake workers, including when another process recovers the publication.
use super::pull::{Activity, Origin};
use super::*;
use crate::cells::repository::{
    PullRecord, integer, pulls::storage::head_repository, result_text, result_u64_from_row,
};

const INDEXES: &str = "actions/v1/pull-indexes";
const SWEEP: &str = "actions/v1/pull-refresh";
// The approval of the last refresh that covered every open pull request.
const APPROVAL: &str = "actions/v1/pull-approval";

pub(super) fn install(ctx: &Transaction<'_>) -> Result<()> {
    ctx.install_schema("CREATE INDEX IF NOT EXISTS actions_pull_head ON repository_pulls(base_ref,head_ref,number) WHERE state=0;
        CREATE INDEX IF NOT EXISTS actions_pull_base ON repository_pulls(base_ref,number) WHERE state=0;")?;
    ctx.put_document(INDEXES, &true)
}

pub(super) fn installed(ctx: &Transaction<'_>) -> Result<bool> {
    Ok(ctx.document(INDEXES)?.unwrap_or(false))
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Changes {
    /// Names the approvals that the publisher knew, as `Policy::updates` does.
    pub enrollment: String,
    pub base: String,
    // Empty when the approved base moved, including atomic multi-ref updates.
    pub heads: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Candidate {
    number: u64,
    head: String,
    oid: String,
}

#[derive(Serialize, Deserialize)]
struct Captured {
    enrollment: String,
    base: String,
    targets: Targets,
}

#[derive(Serialize, Deserialize)]
enum Targets {
    Heads(Vec<Candidate>),
    Base(u64),
}

// Every publication of a group has its own changes and its own transaction.
fn captured(attempt: Uuid) -> String {
    format!("actions/v1/pull-changes/{attempt}")
}

// The approvals under this name, unless none of them can start a run now.
fn policy(ctx: &Transaction<'_>, enrollment: &str) -> Result<Option<push::Policy>> {
    Ok(pull::policy(ctx)?.filter(|p| {
        p.updates().as_deref() == Some(enrollment)
            && !p.select(ctx.now_ms(), |w| w.include_updates).is_empty()
    }))
}

fn high_water(ctx: &Transaction<'_>, reference: SqlValue) -> Result<u64> {
    let rows = ctx.query(
            "SELECT number FROM repository_pulls WHERE state=0 AND base_ref=? ORDER BY number DESC LIMIT 1",
            &[reference],
        )?.rows;
    Ok(rows
        .first()
        .map(|row| result_u64_from_row(row, 0))
        .transpose()?
        .unwrap_or(0))
}

pub(in crate::cells::repository) fn capture(
    ctx: &Transaction<'_>,
    attempt: Uuid,
    changes: Changes,
) -> Result<()> {
    let Some(branch) = policy(ctx, &changes.enrollment)? else {
        return Ok(());
    };
    if !installed(ctx)? {
        return Ok(());
    }
    let reference = SqlValue::Text(branch.reference);
    let targets = if changes.heads.is_empty() {
        Targets::Base(high_water(ctx, reference)?)
    } else {
        // The publication receipt has a fixed byte budget. Only keep matching
        // local PR numbers up to the repository's advisory queue limit.
        let mut hits = Vec::new();
        for (name, oid) in changes.heads {
            let rows = ctx.query(
            "SELECT number FROM repository_pulls WHERE state=0 AND base_ref=? AND head_ref=? ORDER BY number LIMIT 100",
                &[reference.clone(), SqlValue::Text(name.clone())],
            )?.rows;
            for row in rows {
                let number = result_u64_from_row(&row, 0)?;
                if head_repository(ctx, number)?.is_none() {
                    hits.push(Candidate {
                        number,
                        head: name.clone(),
                        oid: oid.clone(),
                    });
                    if hits.len() == 100 {
                        break;
                    }
                }
            }
            if hits.len() == 100 {
                break;
            }
        }
        if hits.is_empty() {
            return Ok(());
        }
        Targets::Heads(hits)
    };
    ctx.put_document(
        &captured(attempt),
        &Captured {
            enrollment: changes.enrollment,
            base: changes.base,
            targets,
        },
    )
}

pub(in crate::cells::repository) fn published(
    ctx: &Transaction<'_>,
    attempt: Uuid,
    transaction: &str,
) -> Result<()> {
    let key = captured(attempt);
    let Some(saved) = ctx.document::<Captured>(&key)? else {
        return Ok(());
    };
    ctx.delete_document(&key)?;
    let Some(branch) = policy(ctx, &saved.enrollment)? else {
        return Ok(());
    };
    match saved.targets {
        Targets::Heads(hits) => {
            for hit in hits {
                reserve(
                    ctx,
                    &branch,
                    hit,
                    Activity::Synchronize,
                    &saved.base,
                    Some(transaction),
                )?;
            }
        }
        Targets::Base(through) => start(
            ctx,
            Sweep {
                id: attempt,
                repository: branch.repository,
                epoch: branch.epoch,
                enrollment: saved.enrollment,
                reference: branch.reference,
                base: saved.base,
                transaction: Some(transaction.to_owned()),
                cursor: 0,
                through,
                at: ctx.now_ms(),
            },
        )?,
    }
    schedule(ctx)
}

pub(in crate::cells::repository) fn requirements_changed(ctx: &Transaction<'_>) -> Result<()> {
    let id = Uuid::now_v7();
    ctx.put_document(gate::REVISION, &id)?;
    sweep(ctx, id)
}

/// Tests the open pull requests again under the approvals of a started server.
///
/// A result counts only under the approval of its run, and no other event asks
/// for a new one. Answers whether the server that owns this Cell uses the same
/// approvals. Until then, it could not start these runs.
pub(crate) struct Approved;

impl Mutation for Approved {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6129;
    type Input = String;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, enrollment: String) -> Result<MutationResult<bool>> {
        let host = ctx.executor.and_then(|h| h.automatic_policy());
        let same = host.and_then(|p| p.updates()).as_ref() == Some(&enrollment);
        if same && ctx.document::<String>(APPROVAL)?.as_ref() != Some(&enrollment) {
            sweep(ctx, Uuid::now_v7())?;
        }
        Ok(MutationResult::Success(same))
    }
}

fn sweep(ctx: &Transaction<'_>, id: Uuid) -> Result<()> {
    let updates = pull::policy(ctx)?.and_then(|p| p.updates());
    let Some(enrollment) = updates else {
        return Ok(());
    };
    let Some(branch) = policy(ctx, &enrollment)? else {
        return Ok(());
    };
    let Some(registry) = state(ctx)?
        .and_then(|s| s.registry)
        .filter(|r| r.epoch == branch.epoch)
    else {
        return Ok(());
    };
    let Some((reference, base)) = registry.head.filter(|(name, _)| *name == branch.reference)
    else {
        return Ok(());
    };
    if !installed(ctx)? {
        return Ok(());
    }
    let sweep = Sweep {
        id,
        repository: branch.repository,
        epoch: branch.epoch,
        enrollment,
        through: high_water(ctx, SqlValue::Text(reference.clone()))?,
        reference,
        base,
        transaction: None,
        cursor: 0,
        at: ctx.now_ms(),
    };
    start(ctx, sweep)?;
    schedule(ctx)
}

fn start(ctx: &Transaction<'_>, sweep: Sweep) -> Result<()> {
    ctx.put_document(APPROVAL, &sweep.enrollment)?;
    if sweep.through == 0 {
        ctx.delete_document(SWEEP)?;
        return Ok(());
    }
    // A newer base or policy supersedes every unplanned comparison.
    ctx.put_document(SWEEP, &sweep)
}

fn reserve(
    ctx: &Transaction<'_>,
    branch: &push::Policy,
    hit: Candidate,
    activity: Activity,
    base: &str,
    transaction: Option<&str>,
) -> Result<()> {
    // Recheck the current route without loading titles, bodies or reviews.
    // Editing those advances the version but reserves no event, so requiring
    // the captured version would lose this update.
    let rows = ctx.query(
            "SELECT author_issuer,author_subject,version,pending_merge IS NULL FROM repository_pulls WHERE number=? AND base_ref=? AND head_ref=? AND state=0",
        &[integer(hit.number)?, SqlValue::Text(branch.reference.clone()), SqlValue::Text(hit.head.clone())],
    )?.rows;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    if result_u64_from_row(row, 3)? == 0 {
        // The merge usually closes this pull request. Drop its old event, so
        // that `resume` can tell it missed a refresh if the merge is abandoned.
        ctx.delete_document(&pull::latest(hit.number))?;
        return Ok(());
    }
    let actor = IdentityKey {
        issuer: result_text(row, 0)?,
        subject: result_text(row, 1)?,
    };
    let origin = Origin {
        activity,
        number: hit.number,
        version: result_u64_from_row(row, 2)?,
        transaction: transaction.map(str::to_owned),
        policy_revision: gate::revision(ctx)?,
        parents: None,
        head_ref: hit.head,
        head_oid: hit.oid,
        base_ref: branch.reference.clone(),
        base_oid: base.into(),
    };
    let workflows = branch.select(ctx.now_ms(), |w| w.include_updates);
    pull::reserve(ctx, branch, workflows, actor, origin)
}

/// Tests a pull request that missed a refresh while its merge was pending.
/// The worker replaces these tips if a push has moved them since.
pub(in crate::cells::repository) fn resume(
    ctx: &Transaction<'_>,
    pull: &PullRecord,
    base: &str,
    head: &str,
) -> Result<()> {
    if ctx
        .document::<(Uuid, Option<Uuid>)>(&pull::latest(pull.number))?
        .is_some()
    {
        return Ok(());
    }
    pull::changed(ctx, pull, Activity::Synchronize, base, head)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Sweep {
    pub id: Uuid,
    pub repository: Uuid,
    pub epoch: u32,
    pub reference: String,
    pub base: String,
    pub transaction: Option<String>,
    pub cursor: u64,
    enrollment: String,
    through: u64,
    at: i64,
}

pub(super) fn discard(ctx: &Transaction<'_>) -> Result<()> {
    ctx.delete_document(SWEEP)?;
    Ok(())
}

pub(super) fn active(ctx: &Transaction<'_>) -> Result<Option<Uuid>> {
    Ok(ctx.document::<Sweep>(SWEEP)?.map(|s| s.id))
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx.document::<Sweep>(SWEEP)?.map(|s| (s.at, s.id)))
}

pub(crate) struct Page {
    pub sweep: Sweep,
    pub heads: Vec<(u64, String)>,
    pub last: u64,
}

fn covered(ctx: &Transaction<'_>, id: Uuid, number: u64) -> Result<bool> {
    Ok(ctx
        .document::<(Uuid, Option<Uuid>)>(&pull::latest(number))?
        .is_some_and(|(_, mark)| mark == Some(id)))
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some(mut sweep) = ctx
        .document::<Sweep>(SWEEP)?
        .filter(|s| s.at <= ctx.now_ms())
    else {
        return Ok(None);
    };
    let rows = ctx.query(
            "SELECT number,head_ref FROM repository_pulls WHERE state=0 AND base_ref=? AND number>? AND number<=? ORDER BY number LIMIT 16",
        &[SqlValue::Text(sweep.reference.clone()), integer(sweep.cursor)?, integer(sweep.through)?],
    )?.rows;
    let mut heads = Vec::new();
    let mut last = sweep.cursor;
    for row in rows {
        last = result_u64_from_row(&row, 0)?;
        if !covered(ctx, sweep.id, last)? && head_repository(ctx, last)?.is_none() {
            heads.push((last, result_text(&row, 1)?));
        }
    }
    if heads.is_empty() {
        if last == sweep.cursor || last == sweep.through {
            ctx.delete_document(SWEEP)?;
        } else {
            sweep.cursor = last;
            ctx.put_document(SWEEP, &sweep)?;
        }
        schedule(ctx)?;
        return Ok(None);
    }
    sweep.at = ctx.now_ms().saturating_add(30_000);
    ctx.put_document(SWEEP, &sweep)?;
    schedule(ctx)?;
    Ok(Some(push::Work::Refresh(Box::new(Page {
        sweep,
        heads,
        last,
    }))))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Advance {
    id: Uuid,
    cursor: u64,
    last: u64,
    hits: Option<Vec<Candidate>>,
}

impl Page {
    pub(crate) fn resolve(self, refs: Option<&BTreeMap<String, String>>) -> Advance {
        let hits = refs.map(|refs| {
            self.heads
                .into_iter()
                .filter_map(|(number, head)| {
                    let oid = refs.get(&head)?.clone();
                    Some(Candidate { number, head, oid })
                })
                .collect()
        });
        Advance {
            id: self.sweep.id,
            cursor: self.sweep.cursor,
            last: self.last,
            hits,
        }
    }
}

impl Mutation for Advance {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6114;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        let Some(mut sweep) = ctx
            .document::<Sweep>(SWEEP)?
            .filter(|s| s.id == input.id && s.cursor == input.cursor)
        else {
            return Ok(MutationResult::Success(()));
        };
        if let Some(hits) = input.hits
            && let Some(branch) = policy(ctx, &sweep.enrollment)?
        {
            let runs = branch.select(ctx.now_ms(), |w| w.include_updates).len();
            for hit in hits {
                if covered(ctx, sweep.id, hit.number)? {
                    continue;
                }
                if state(ctx)?.is_some_and(|s| s.full(runs)) {
                    // Retry this page. Already reserved heads carry its sweep ID.
                    sweep.at = ctx.now_ms().saturating_add(30_000);
                    ctx.put_document(SWEEP, &sweep)?;
                    schedule(ctx)?;
                    return Ok(MutationResult::Success(()));
                }
                reserve(
                    ctx,
                    &branch,
                    hit,
                    Activity::BaseRefresh,
                    &sweep.base,
                    sweep.transaction.as_deref(),
                )?;
            }
            sweep.cursor = input.last;
            sweep.at = ctx.now_ms();
        } else {
            sweep.cursor = sweep.through;
        }
        if sweep.cursor >= sweep.through {
            ctx.delete_document(SWEEP)?;
        } else {
            ctx.put_document(SWEEP, &sweep)?;
        }
        schedule(ctx)?;
        Ok(MutationResult::Success(()))
    }
}

#[cfg(test)]
#[path = "refresh_tests.rs"]
mod tests;

#[cfg(test)]
pub(in crate::cells::repository) use tests::Exercise;
#[cfg(test)]
pub(crate) use tests::ForgetApproval;
