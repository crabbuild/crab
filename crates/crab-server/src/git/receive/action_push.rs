//! Derive private capture edits from an authenticated public push.
use super::{Result, publish::Publication};
use crate::{
    auth::Principal,
    cells::{
        directory::IdentityKey,
        repository::actions::{
            Binding,
            push::{Comparison, Origin, Policy, Push},
        },
    },
    repository::Repository,
    server::Server,
};
use crab_git::receive_plan::RefUpdate;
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

pub(super) fn capture(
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
        || !matches!(
            publication,
            Publication::NativePush | Publication::FileCommand(_)
        )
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
    let actor = principal.identity().ok_or(super::ReceiveError::Forbidden)?;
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
    })))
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
pub(super) fn record_base(push: &mut Push, plan: &crab_git::receive_plan::ValidatedRefUpdates) {
    use crab_git::receive_plan::BranchBase;
    if push.origin.previous.is_none() {
        push.origin.comparison = plan.creation_base(&push.reference).map(|base| match base {
            BranchBase::Empty => Comparison::Empty,
            BranchBase::Commit(oid) => Comparison::Ancestor(oid.to_string()),
        });
    }
}

pub(super) fn roots(
    id: Uuid,
    target: gix_hash::ObjectId,
    previous: Option<gix_hash::ObjectId>,
) -> Vec<RefUpdate> {
    let prefix = format!("{}/{id}", crate::git::ACTIONS_EVENTS);
    [("source", target), ("definition", target)]
        .into_iter()
        .chain(previous.map(|oid| ("before", oid)))
        .map(|(kind, oid)| RefUpdate {
            name: format!("{prefix}/{kind}"),
            old: None,
            new: Some(oid),
        })
        .collect()
}

// User commands still require an exact receipt. Only the complete set
// derived from a branch in this same plan can accompany them.
pub(super) fn has_capture(
    repository: Uuid,
    plan: &str,
    updates: &[RefUpdate],
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
) -> bool {
    if !(2..=3).contains(&edits.len().saturating_sub(updates.len()))
        || updates
            .iter()
            .any(|u| crate::git::actions_event_ref(&u.name))
    {
        return false;
    }
    let hidden: Vec<_> = edits
        .iter()
        .filter(|e| crate::git::actions_event_ref(e.ref_name()))
        .collect();
    hidden.len() + updates.len() == edits.len()
        && updates.iter().any(|u| {
            let Some(target) = u
                .new
                .filter(|_| u.name.starts_with("refs/heads/") && u.old != u.new)
            else {
                return false;
            };
            let id = event(repository, plan, &u.name);
            let expected = roots(id, target, u.old);
            expected.len() == hidden.len()
                && expected.iter().all(|root| {
                    let oid = root.new.map(|id| id.to_string());
                    hidden.iter().any(|e| {
                        e.ref_name() == root.name
                            && e.expected_old().is_none()
                            && e.new_oid() == oid.as_deref()
                    })
                })
        })
}

#[test]
fn only_the_matching_new_immutable_roots_can_accompany_a_public_receipt() {
    use crab_metadata::capsule_protocol::CapsuleRefEdit;
    let repository = Uuid::now_v7();
    let plan = "1".repeat(64);
    let reference = "refs/heads/main";
    let after = "a".repeat(40);
    let update = RefUpdate {
        name: reference.into(),
        old: None,
        new: Some(gix_hash::ObjectId::from_hex(after.as_bytes()).unwrap()),
    };
    let id = event(repository, &plan, reference);
    let root = |kind: &str, target: &str, old: Option<String>| {
        CapsuleRefEdit::new(
            format!("{}/{id}/{kind}", crate::git::ACTIONS_EVENTS),
            old,
            Some(target.into()),
            None,
        )
    };
    let branch = CapsuleRefEdit::new(reference, None, Some(after.clone()), None);
    let mut edits = vec![
        branch,
        root("source", &after, None),
        root("definition", &after, None),
    ];
    let mut updates = [update];
    assert!(has_capture(repository, &plan, &updates, &edits));
    assert!(!has_capture(Uuid::now_v7(), &plan, &updates, &edits));
    assert!(!has_capture(repository, &"2".repeat(64), &updates, &edits));
    assert!(!has_capture(repository, &plan, &updates, &edits[..2]));
    let before = "d".repeat(40);
    updates[0].old = Some(gix_hash::ObjectId::from_hex(before.as_bytes()).unwrap());
    edits[0] = CapsuleRefEdit::new(reference, Some(before.clone()), Some(after.clone()), None);
    assert!(!has_capture(repository, &plan, &updates, &edits));
    edits.push(root("before", &after, None));
    assert!(!has_capture(repository, &plan, &updates, &edits));
    edits[3] = root("before", &before, None);
    assert!(has_capture(repository, &plan, &updates, &edits));
    for other in [
        root("other", &after, None),
        root("definition", &"b".repeat(40), None),
        root("definition", &after, Some("c".repeat(40))),
    ] {
        edits[2] = other;
        assert!(!has_capture(repository, &plan, &updates, &edits));
    }
}
