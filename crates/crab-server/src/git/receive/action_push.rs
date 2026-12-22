//! Derive private capture edits from an authenticated public branch update.
use super::{ReceiveError, Result, publish::Publication};
use crate::{
    auth::Principal,
    cells::{
        Error as CellError,
        application::Read,
        directory::IdentityKey,
        repository::{
            actions::{
                Binding, GetState,
                push::{Comparison, Origin, Policy, Push, QueueFull},
            },
            collaboration::lifecycle::LifecycleStatus,
        },
    },
    repository::Repository,
    server::Server,
};
use crab_git::receive_plan::RefUpdate;
use crab_metadata::capsule_protocol::CapsuleRefEdit;
use crab_remote::prepare::Prepared;
use uuid::Uuid;

// A plan contains at most one update per full ref. Use the name rather
// than wire ordering so a replay of the same ref set finds the same roots.
fn event(repository: Uuid, plan: &str, reference: &str) -> Uuid {
    let digest =
        blake3::hash(format!("crab.actions.push.v1:{repository}:{plan}:{reference}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

pub(super) async fn capture(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    publication: &Publication,
    updates: &[RefUpdate],
    plan: &str,
) -> Result<Option<Box<Push>>> {
    let Some(policy) = &server.actions_policy else {
        return Ok(None);
    };
    if !policy.on_push
        || repo.id != policy.repository
        || repo.ownership_epoch != policy.epoch
        || principal.import_grant().is_some()
        || crate::cells::unix_now_ms().map_err(crate::Error::from)? >= policy.expires_ms
    {
        return Ok(None);
    }
    let Some(update) = updates
        .iter()
        .find(|u| u.name == policy.reference && u.old != u.new)
    else {
        return Ok(None);
    };
    let Some(target) = update.new else {
        return Ok(None);
    };
    let actor = principal.identity().ok_or(ReceiveError::Forbidden)?;
    // Pull request events also need this state and start no run without it.
    // Refusing here would stop every update of the branch, merges included,
    // until an operator prepares the repository.
    if ask::<GetState>(server, repo).await? != LifecycleStatus::Ready {
        tracing::warn!(repository = %repo.id, reference = %update.name, "Branch update starts no workflow run until an operator prepares the Actions state");
        return Ok(None);
    }
    Ok(Some(Box::new(Push {
        binding: Binding {
            repository: repo.id,
            owner_epoch: repo.ownership_epoch,
            actor: IdentityKey {
                issuer: actor.issuer,
                subject: actor.subject,
            },
            submission: event(repo.id, plan, &update.name),
            fingerprint: policy.enrollment.clone(),
        },
        origin: Origin {
            plan: plan.into(),
            previous: update.old.map(|oid| oid.to_string()),
            comparison: update.old.map(|_| Comparison::Previous),
        },
        reference: update.name.clone(),
        commit: target.to_string(),
        path: policy.path.clone(),
        // These two report a refusal to the author of the change. A merge or
        // another command would stay unfinished if its run could refuse it.
        refusable: matches!(
            publication,
            Publication::NativePush | Publication::FileCommand(_)
        ),
    })))
}

async fn ask<R: Read<Input = ()>>(server: &Server, repo: &Repository) -> Result<R::Output> {
    let cells = server.cells().ok_or(CellError::Unavailable);
    let answer = cells
        .map_err(super::fence::authority)?
        .query::<R>(repo.id, None, ())
        .await
        .map_err(super::fence::authority)?;
    Ok(answer.output)
}

// The publication decision checks the queue again, but only this refusal can
// name the reason. It also comes before the upload.
pub(super) async fn check_queue(server: &Server, repo: &Repository, push: &Push) -> Result<()> {
    if push.refusable && ask::<QueueFull>(server, repo).await? {
        return Err(ReceiveError::ActionsQueueFull);
    }
    Ok(())
}

// Group commits and pull request capture must agree on this policy. A push
// batched while it applies would leave its open pull requests stale.
pub(super) fn refresh_policy<'a>(server: &'a Server, repo: &Repository) -> Option<&'a Policy> {
    server.actions_policy.as_ref().filter(|policy| {
        policy.on_pull_request
            && policy.include_updates
            && policy.repository == repo.id
            && policy.epoch == repo.ownership_epoch
    })
}

pub(super) fn changes(
    branch: &Policy,
    current: Option<&String>,
    updates: &[RefUpdate],
) -> Option<crate::cells::repository::actions::refresh::Changes> {
    use crate::cells::repository::actions::refresh::Changes;
    let mut heads = std::collections::BTreeMap::new();
    for update in updates
        .iter()
        .filter(|u| u.old != u.new && u.name.starts_with("refs/heads/"))
    {
        // A single sweep observes every simultaneous head edit. Deleting
        // the approved base leaves no comparison eligible for execution.
        if update.name == branch.reference {
            return Some(Changes {
                enrollment: branch.enrollment.clone(),
                base: update.new?.to_string(),
                heads: Default::default(),
            });
        }
        if let Some(oid) = update.new {
            heads.insert(update.name.clone(), oid.to_string());
        }
    }
    let base = current?.clone();
    (!heads.is_empty()).then(|| Changes {
        enrollment: branch.enrollment.clone(),
        base,
        heads,
    })
}

// A new branch has no prior ref. Capture the boundary from the original
// receive before its commits become visible to subsequent pushes. The new
// commit of a fast-forward still reaches the previous tip, so only a rewrite
// needs a root for it.
pub(super) fn record_base(push: &mut Push, prepared: Prepared) -> Prepared {
    use crab_git::receive_plan::BranchBase;
    let plan = prepared.plan();
    push.origin.comparison = match &push.origin.previous {
        None => plan.creation_base(&push.reference).map(|base| match base {
            BranchBase::Empty => Comparison::Empty,
            BranchBase::Commit(oid) => Comparison::Ancestor(oid.to_string()),
        }),
        Some(_) if plan.rewritten_refs().contains(&push.reference) => return prepared,
        Some(previous) => Some(Comparison::Ancestor(previous.clone())),
    };
    prepared.without_created_ref(&root(push.binding.submission, "before"))
}

fn root(event: Uuid, kind: &str) -> String {
    format!("{}/{event}/{kind}", crate::git::ACTIONS_EVENTS)
}

// Each root stores the object list of its whole history. Never add one for a
// commit that another root of the event reaches.
pub(super) fn roots(
    id: Uuid,
    target: gix_hash::ObjectId,
    previous: Option<gix_hash::ObjectId>,
) -> Vec<RefUpdate> {
    std::iter::once(("source", target))
        .chain(previous.map(|oid| ("before", oid)))
        .map(|(kind, oid)| RefUpdate {
            name: root(id, kind),
            old: None,
            new: Some(oid),
        })
        .collect()
}

/// Returns the edits that a command asked for. A trusted branch update also
/// creates the private roots of its push event. Private refs that this plan
/// does not derive from its own branch stay, so no command matches them.
pub(crate) fn requested_edits<'a>(
    repository: Uuid,
    plan: &str,
    edits: &'a [CapsuleRefEdit],
) -> Vec<&'a CapsuleRefEdit> {
    let (private, public): (Vec<_>, Vec<_>) = edits
        .iter()
        .partition(|edit| crate::git::actions_event_ref(edit.ref_name()));
    let parse = |oid: &str| gix_hash::ObjectId::from_hex(oid.as_bytes()).ok();
    let captured = public.iter().any(|edit| {
        let name = edit.ref_name();
        let Some(target) = edit
            .new_oid()
            .filter(|new| name.starts_with("refs/heads/") && edit.expected_old() != Some(*new))
            .and_then(parse)
        else {
            return false;
        };
        // Only a rewrite keeps the previous tip.
        let previous = edit
            .expected_old()
            .filter(|_| private.len() > 1)
            .and_then(parse);
        let expected = roots(event(repository, plan, name), target, previous);
        expected.len() == private.len()
            && expected.iter().all(|root| {
                let oid = root.new.map(|id| id.to_string());
                private.iter().any(|e| {
                    e.ref_name() == root.name
                        && e.expected_old().is_none()
                        && e.new_oid() == oid.as_deref()
                })
            })
    });
    if captured {
        public
    } else {
        edits.iter().collect()
    }
}

#[test]
fn only_the_matching_new_immutable_roots_can_accompany_a_public_receipt() {
    let repository = Uuid::now_v7();
    let plan = "1".repeat(64);
    let reference = "refs/heads/main";
    let after = "a".repeat(40);
    let id = event(repository, &plan, reference);
    let root = |kind: &str, target: &str, old: Option<String>| {
        CapsuleRefEdit::new(
            format!("{}/{id}/{kind}", crate::git::ACTIONS_EVENTS),
            old,
            Some(target.into()),
            None,
        )
    };
    let branch = |old| CapsuleRefEdit::new(reference, old, Some(after.clone()), None);
    let only_branch = |repository, plan: &str, edits: &[CapsuleRefEdit]| {
        let requested = requested_edits(repository, plan, edits);
        // Anything else keeps every edit, so that no command matches.
        assert!(requested.len() == 1 || requested.len() == edits.len());
        requested.len() == 1 && requested[0].ref_name() == reference
    };
    let before = "d".repeat(40);
    let source = || root("source", &after, None);
    let dropped = || root("before", &before, None);
    for edits in [
        vec![branch(None), source()],
        vec![branch(Some(before.clone())), source()],
        vec![branch(Some(before.clone())), source(), dropped()],
    ] {
        assert!(only_branch(repository, &plan, &edits));
        assert!(!only_branch(Uuid::now_v7(), &plan, &edits));
        assert!(!only_branch(repository, &"2".repeat(64), &edits));
    }
    for roots in [
        vec![dropped()],
        vec![source(), source()],
        vec![source(), root("before", &after, None)],
        vec![source(), root("other", &before, None)],
        vec![source(), root("before", &before, Some("c".repeat(40)))],
        vec![root("source", &"b".repeat(40), None)],
        vec![root("source", &after, Some("c".repeat(40)))],
        vec![source(), dropped(), root("other", &after, None)],
    ] {
        let edits = [vec![branch(Some(before.clone()))], roots].concat();
        assert!(!only_branch(repository, &plan, &edits));
    }
    // A new branch has no previous tip that a root could keep.
    assert!(!only_branch(
        repository,
        &plan,
        &[branch(None), source(), dropped()]
    ));
}
