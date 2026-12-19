//! Derive private capture edits from an authenticated public push.
use super::{Result, publish::Publication};
use crate::{
    auth::Principal,
    cells::{
        directory::IdentityKey,
        repository::actions::{
            Binding,
            push::{Origin, Push},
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
    let Some(policy) = &server.actions_push else {
        return Ok(None);
    };
    if repo.id != policy.repository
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
        },
        reference: update.name.clone(),
        commit: target.to_string(),
        path: policy.path.clone(),
    })))
}

// User commands still require an exact receipt. Only a complete, newly
// created pair derived from a branch in this same plan can accompany them.
pub(super) fn has_pair(
    repository: Uuid,
    plan: &str,
    updates: &[RefUpdate],
    edits: &[crab_metadata::capsule_protocol::CapsuleRefEdit],
) -> bool {
    if edits.len() != updates.len() + 2
        || updates
            .iter()
            .any(|u| crate::git::actions_event_ref(&u.name))
    {
        return false;
    }
    let roots: Vec<_> = edits
        .iter()
        .filter(|e| crate::git::actions_event_ref(e.ref_name()))
        .collect();
    roots.len() == 2
        && updates.iter().any(|u| {
            let Some(target) = u
                .new
                .filter(|_| u.name.starts_with("refs/heads/") && u.old != u.new)
            else {
                return false;
            };
            let id = event(repository, plan, &u.name);
            let oid = target.to_string();
            ["source", "definition"].iter().all(|kind| {
                let name = format!("{}/{id}/{kind}", crate::git::ACTIONS_EVENTS);
                roots.iter().any(|e| {
                    e.ref_name() == name
                        && e.expected_old().is_none()
                        && e.new_oid() == Some(oid.as_str())
                })
            })
        })
}

#[test]
fn only_the_matching_new_immutable_pair_can_accompany_a_public_receipt() {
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
    let updates = [update];
    assert!(has_pair(repository, &plan, &updates, &edits));
    assert!(!has_pair(Uuid::now_v7(), &plan, &updates, &edits));
    assert!(!has_pair(repository, &"2".repeat(64), &updates, &edits));
    assert!(!has_pair(repository, &plan, &updates, &edits[..2]));
    for other in [
        root("other", &after, None),
        root("definition", &"b".repeat(40), None),
        root("definition", &after, Some("c".repeat(40))),
    ] {
        edits[2] = other;
        assert!(!has_pair(repository, &plan, &updates, &edits));
    }
}
