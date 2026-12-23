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
                lines::Tip,
                push::{Comparison, Origin, Policy, Push, QueueFull},
            },
            collaboration::lifecycle::LifecycleStatus,
        },
    },
    repository::Repository,
    server::Server,
};
use crab_git::receive_plan::{RefUpdate, ValidatedRefUpdates};
use crab_metadata::capsule_protocol::CapsuleRefEdit;
use uuid::Uuid;

// A plan contains at most one update per full ref. Use the name rather
// than wire ordering so a replay of the same ref set finds the same event.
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
            comparison: None,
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
// receive before its commits become visible to subsequent pushes.
pub(super) fn record_base(push: &mut Push, plan: &ValidatedRefUpdates) {
    use crab_git::receive_plan::BranchBase;
    push.origin.comparison = match &push.origin.previous {
        None => plan.creation_base(&push.reference).map(|base| match base {
            BranchBase::Empty => Comparison::Empty,
            BranchBase::Commit(oid) => Comparison::Ancestor(oid.to_string()),
        }),
        Some(_) if plan.rewritten_refs().contains(&push.reference) => Some(Comparison::Previous),
        Some(previous) => Some(Comparison::Ancestor(previous.clone())),
    };
}

/// Returns the updates of branches that keep the commits of push events.
///
/// The Cell named `held` before this publication took its leases. Only this
/// process publishes while it owns the Cell, so no other branch than the
/// trusted one can have joined since.
pub(super) fn relied_on<'a>(
    server: &Server,
    repo: &Repository,
    held: &[String],
    updates: &'a [RefUpdate],
) -> Vec<&'a RefUpdate> {
    let trusted = server.actions_policy.as_ref();
    let trusted = trusted.filter(|policy| policy.on_push && policy.repository == repo.id);
    updates
        .iter()
        .filter(|update| {
            update.old.is_some()
                && update.old != update.new
                && (held.contains(&update.name)
                    || trusted.is_some_and(|policy| policy.reference == update.name))
        })
        .collect()
}

/// Names a private root for the tip that each of these updates replaces. The
/// planner creates it only if the branch no longer reaches that tip.
pub(super) fn previous_tips(
    repo: &Repository,
    plan: &str,
    updates: &[&RefUpdate],
) -> Vec<(String, Tip)> {
    updates
        .iter()
        .filter_map(|update| {
            let commit = update.old?;
            let event = event(repo.id, plan, &update.name);
            let tip = Tip {
                repository: repo.id,
                reference: update.name.clone(),
                commit: commit.to_string(),
                event,
            };
            Some((root(event, PREVIOUS, commit).name, tip))
        })
        .collect()
}

pub(super) const SOURCE: &str = "source";
pub(super) const PREVIOUS: &str = "before";

// A created ref stores the object list of its whole history. Never add one
// for a commit that another ref keeps for as long.
pub(super) fn root(event: Uuid, kind: &str, commit: gix_hash::ObjectId) -> RefUpdate {
    RefUpdate {
        name: format!("{}/{event}/{kind}", crate::git::ACTIONS_EVENTS),
        old: None,
        new: Some(commit),
    }
}

/// Checks that `transaction` moved the branch of this event.
pub(crate) async fn confirm_push(repo: &Repository, push: &Push, transaction: &str) -> Result<()> {
    let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        &repo.store,
        &repo.layout,
        &push.origin.plan,
    )
    .await?
    .ok_or(ReceiveError::BranchChanged)?;
    let moved = receipt.transaction().edits().iter().any(|edit| {
        edit.ref_name() == push.reference
            && edit.expected_old() == push.origin.previous.as_deref()
            && edit.new_oid() == Some(push.commit.as_str())
    });
    if !moved || receipt.transaction().id()? != transaction {
        return Err(ReceiveError::BranchChanged);
    }
    Ok(())
}

/// Returns the edits that a command asked for.
///
/// Its transaction can also create private roots for the previous tips of the
/// branches that it rewrites or deletes. Other private refs stay, so no command
/// matches them.
pub(crate) fn requested_edits<'a>(
    repository: Uuid,
    plan: &str,
    edits: &'a [CapsuleRefEdit],
) -> Vec<&'a CapsuleRefEdit> {
    let (private, public): (Vec<_>, Vec<_>) = edits
        .iter()
        .partition(|edit| crate::git::actions_event_ref(edit.ref_name()));
    let keeps_previous_tip = |private: &CapsuleRefEdit| {
        public.iter().any(|edit| {
            let tip = edit
                .expected_old()
                .filter(|old| edit.new_oid() != Some(old))
                .and_then(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).ok());
            tip.is_some_and(|tip| {
                let expected = root(event(repository, plan, edit.ref_name()), PREVIOUS, tip);
                private.ref_name() == expected.name
                    && private.expected_old().is_none()
                    && private.new_oid() == edit.expected_old()
            })
        })
    };
    if private.iter().copied().all(keeps_previous_tip) {
        public
    } else {
        edits.iter().collect()
    }
}

#[test]
fn only_the_previous_tips_of_its_own_branches_can_accompany_a_public_receipt() {
    let repository = Uuid::now_v7();
    let plan = "1".repeat(64);
    let [main, topic] = ["refs/heads/main", "refs/heads/topic"];
    let oid = |digit: char| digit.to_string().repeat(40);
    let kept = |reference: &str, tip: char| {
        let tip = gix_hash::ObjectId::from_hex(oid(tip).as_bytes()).unwrap();
        let update = root(event(repository, &plan, reference), PREVIOUS, tip);
        let new = update.new.map(|tip| tip.to_string());
        CapsuleRefEdit::new(update.name, None, new, None)
    };
    let update = |reference: &str, old: Option<char>, new: Option<char>| {
        CapsuleRefEdit::new(reference, old.map(oid), new.map(oid), None)
    };
    let requested = |repository, plan: &str, edits: &[CapsuleRefEdit]| {
        let requested = requested_edits(repository, plan, edits);
        let public = requested
            .iter()
            .all(|e| e.ref_name().starts_with("refs/heads/"));
        // Anything else keeps every edit, so that no command matches.
        assert!(public || requested.len() == edits.len());
        public
    };
    let rewrite = || update(main, Some('d'), Some('a'));
    let deletion = || update(topic, Some('e'), None);
    assert!(requested(repository, &plan, &[rewrite(), deletion()]));
    for edits in [
        vec![rewrite(), kept(main, 'd')],
        vec![deletion(), kept(topic, 'e')],
        vec![rewrite(), deletion(), kept(topic, 'e')],
        vec![rewrite(), deletion(), kept(main, 'd'), kept(topic, 'e')],
    ] {
        assert!(requested(repository, &plan, &edits));
        assert!(!requested(Uuid::now_v7(), &plan, &edits));
        assert!(!requested(repository, &"2".repeat(64), &edits));
    }
    let named = |kind: &str, old: Option<char>, new: Option<char>| {
        let name = kept(main, 'd').ref_name().replace(PREVIOUS, kind);
        CapsuleRefEdit::new(name, old.map(oid), new.map(oid), None)
    };
    for private in [
        kept(main, 'a'),
        kept(topic, 'd'),
        named(SOURCE, None, Some('d')),
        named(PREVIOUS, Some('c'), Some('d')),
        named(PREVIOUS, Some('d'), None),
    ] {
        assert!(!requested(repository, &plan, &[rewrite(), private]));
    }
    // A new branch replaces no tip, and neither does an unchanged one.
    for old in [None, Some('a')] {
        let edits = [update(main, old, Some('a')), kept(main, 'a')];
        assert!(!requested(repository, &plan, &edits));
    }
}
