//! Capture same-repository PR openings in the transaction that creates the pull.
use super::*;
use crate::cells::repository::{PullRecord, PullState, pulls::storage::load_pull};

const WAKE: &str = "actions/v1/pull-wake/";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Origin {
    pub number: u64,
    pub version: u64,
    pub base_ref: String,
    pub base_oid: String,
    pub head_ref: String,
    pub head_oid: String,
}

impl Origin {
    pub(crate) fn reference(&self) -> String {
        format!("refs/pull/{}/merge", self.number)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Pending {
    // A lost worker hint must not carry its interruption into durable retries.
    #[cfg(test)]
    #[serde(skip)]
    pub interrupt_after_capture: bool,
    pub binding: Binding,
    pub origin: Origin,
    pub path: String,
    pub commit: Option<String>,
    pub deleting: Option<String>,
    at: i64,
}

pub(super) fn key(id: Uuid) -> String {
    format!("actions/v1/pull/{id}")
}

fn wake(at: i64, id: Uuid) -> String {
    format!("{WAKE}{at:016x}/{id}")
}

pub(in crate::cells::repository) fn opened(
    ctx: &mut Transaction<'_>,
    pull: &PullRecord,
) -> Result<()> {
    let Some(policy) = ctx.executor.and_then(|h| h.automatic_policy()).filter(|p| {
        p.on_pull_request
            && p.expires_ms > ctx.now_ms()
            && p.reference == pull.base_ref
            && pull.head_repository.is_none()
    }) else {
        return Ok(());
    };
    if ctx
        .query(
            "SELECT repository_uuid FROM repository_identity WHERE singleton=1",
            &[],
        )?
        .rows
        != [vec![SqlValue::Blob(policy.repository.as_bytes().to_vec())]]
    {
        return Ok(());
    }
    let Some(mut ledger) = state(ctx)? else {
        return Ok(());
    };
    // Advisory admission must never make an overloaded runner block PR creation.
    if ledger.queued >= 100 {
        return Ok(());
    }
    let id = Uuid::now_v7();
    let binding = Binding {
        repository: policy.repository,
        owner_epoch: policy.epoch,
        actor: IdentityKey {
            issuer: pull.author.issuer.clone(),
            subject: pull.author.subject.clone(),
        },
        submission: id,
        fingerprint: policy.enrollment,
    };
    let at = ctx.now_ms();
    let pending = Pending {
        #[cfg(test)]
        interrupt_after_capture: false,
        binding,
        origin: Origin {
            number: pull.number,
            version: pull.version,
            base_ref: pull.base_ref.clone(),
            base_oid: pull.base_oid.clone(),
            head_ref: pull.head_ref.clone(),
            head_oid: pull.head_oid.clone(),
        },
        path: policy.path,
        commit: None,
        deleting: None,
        at,
    };
    // The private merge publication will observe the default branch even
    // for repositories with no previous dispatch or workflow registry.
    ledger.registry.get_or_insert_with(|| Registry {
        epoch: policy.epoch,
        generation: 0,
        head: None,
        workflows: BTreeMap::new(),
    });
    ledger.queued += 1;
    ctx.put_document(STATE, &ledger)?;
    ctx.put_document(&key(id), &pending)?;
    ctx.put_document(&wake(at, id), &(at, id))?;
    schedule(ctx)
}

pub(super) fn next(ctx: &Transaction<'_>) -> Result<Option<(i64, Uuid)>> {
    Ok(ctx
        .documents_after(WAKE, None, 1)?
        .into_iter()
        .next()
        .map(|(_, value)| value))
}

pub(in crate::cells) fn due(ctx: &mut Transaction<'_>) -> Result<Option<push::Work>> {
    let Some((at, id)) = next(ctx)?.filter(|(at, _)| *at <= ctx.now_ms()) else {
        return Ok(None);
    };
    let mut pending = ctx
        .document::<Pending>(&key(id))?
        .filter(|p| p.at == at && p.binding.submission == id)
        .ok_or(Error::RequestConflict)?;
    ctx.delete_document(&wake(at, id))?;
    pending.at = ctx.now_ms().saturating_add(30_000);
    ctx.put_document(&wake(pending.at, id), &(pending.at, id))?;
    ctx.put_document(&key(id), &pending)?;
    schedule(ctx)?;
    Ok(Some(push::Work::Pull(Box::new(pending))))
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Step {
    Prepare(String),
    Absent(Option<String>),
    Published {
        commit: String,
        transaction: String,
        plan: Option<Box<crate::actions::plan::Plan>>,
    },
    Removed {
        transaction: String,
        removal: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Resolve {
    pub event: Uuid,
    pub step: Step,
}

impl Pending {
    fn current(&self, ctx: &Transaction<'_>) -> Result<bool> {
        let origin = &self.origin;
        Ok(ctx
            .executor
            .and_then(|h| h.automatic_policy())
            .is_some_and(|p| {
                p.on_pull_request
                    && p.enrollment == self.binding.fingerprint
                    && p.expires_ms > ctx.now_ms()
            })
            && !super::super::settings::archived(ctx)?
            && load_pull(ctx, origin.number)?.is_some_and(|p| {
                p.state == PullState::Open
                    && p.version == origin.version
                    && p.merge_pending.is_none()
                    && p.head_repository.is_none()
                    && p.base_ref == origin.base_ref
                    && p.head_ref == origin.head_ref
                    && p.base_oid == origin.base_oid
                    && p.head_oid == origin.head_oid
            }))
    }
}

impl Mutation for Resolve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6113;
    type Input = Self;
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<bool>> {
        let id = input.event;
        let Some(mut pending) = ctx.document::<Pending>(&key(id))? else {
            return Ok(MutationResult::Success(false));
        };
        let mut accepted = false;
        match input.step {
            Step::Prepare(commit) => {
                if pending.deleting.is_some()
                    || pending.commit.as_ref().is_some_and(|c| *c != commit)
                {
                    return Ok(MutationResult::Success(false));
                }
                // Freeze the exact generated SHA before Git can write anything.
                // Recovery can find its receipt even after both branches move.
                pending.commit = Some(commit);
                ctx.put_document(&key(id), &pending)?;
                return Ok(MutationResult::Success(pending.current(ctx)?));
            }
            Step::Absent(expected) => {
                // An unprepared worker may lose a race to the plan lease holder.
                if pending.deleting.is_some() || pending.commit != expected {
                    return Ok(MutationResult::Success(false));
                }
            }
            Step::Published {
                commit,
                transaction,
                plan,
            } => {
                if pending.commit.as_ref() != Some(&commit)
                    || blake3::Hash::from_hex(&transaction).is_err()
                {
                    return Err(Error::RequestConflict);
                }
                if let Some(deleting) = pending.deleting {
                    return Ok(MutationResult::Success(deleting == transaction));
                }
                let origin = &pending.origin;
                if let Some(plan) = plan
                    && !plan.jobs.is_empty()
                    && plan.matches_catalog()
                    && pending.current(ctx)?
                    && let Some(workflow) = state(ctx)?
                        .and_then(|s| s.registry)
                        .filter(|r| {
                            r.epoch == pending.binding.owner_epoch
                                && r.head.as_ref().is_some_and(|(name, oid)| {
                                    name == &origin.base_ref && oid == &origin.base_oid
                                })
                        })
                        .and_then(|r| r.workflows.get(&pending.path).copied())
                {
                    let proof = Admit {
                        binding: pending.binding.clone(),
                        commit,
                        transaction: transaction.clone(),
                    };
                    let decision = proof.enqueue(
                        ctx,
                        workflow,
                        origin.reference(),
                        pending.path.clone(),
                        *plan,
                        Trigger::Pull(origin.clone()),
                    )?;
                    accepted = matches!(decision, MutationResult::Success(Decision::Accepted(_)));
                }
                if !accepted {
                    pending.deleting = Some(transaction);
                    ctx.put_document(&key(id), &pending)?;
                    return Ok(MutationResult::Success(true));
                }
            }
            Step::Removed {
                transaction,
                removal,
            } => {
                if pending.deleting.as_ref() != Some(&transaction)
                    || blake3::Hash::from_hex(&removal).is_err()
                {
                    return Err(Error::RequestConflict);
                }
            }
        }
        if !accepted {
            let mut ledger = state(ctx)?.ok_or(Error::SchemaUnavailable)?;
            ledger.queued = ledger.queued.checked_sub(1).ok_or(Error::RequestConflict)?;
            ctx.put_document(STATE, &ledger)?;
        }
        ctx.delete_document(&wake(pending.at, id))?;
        ctx.delete_document(&key(id))?;
        schedule(ctx)?;
        Ok(MutationResult::Success(false))
    }
}
