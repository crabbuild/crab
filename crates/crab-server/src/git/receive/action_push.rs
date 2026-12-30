//! Derive private capture edits from an authenticated public branch update.
use super::{ReceiveError, Result, publish::Publication};
use crate::{
    auth::Principal,
    cells::repository::git_publication::Events,
    cells::{
        Error as CellError,
        application::Read,
        directory::IdentityKey,
        repository::{
            actions::{
                Binding, GetState,
                lines::Root,
                publication::Continuity,
                push::{self, Comparison, Origin, Push, QueueFull},
                refresh::Changes,
            },
            collaboration::lifecycle::LifecycleStatus,
        },
    },
    git::{ACTIONS_PREVIOUS, actions_root},
    repository::Repository,
    server::Server,
};
use crab_git::receive_plan::{RefUpdate, ValidatedRefUpdates};
use crab_metadata::capsule_protocol::CapsuleRefEdit;
use crab_read::capsule_protocol::CapsuleRepositoryView;
use std::collections::BTreeMap;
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
    events: &mut Events,
) -> Result<()> {
    let Some(policy) = server.actions_policy(repo.id) else {
        return Ok(());
    };
    if repo.ownership_epoch != policy.epoch || principal.import_grant().is_some() {
        return Ok(());
    }
    let now = crate::cells::unix_now_ms().map_err(crate::Error::from)?;
    let changed = updates.iter().filter(|u| u.old != u.new && u.new.is_some());
    // GitHub suppresses tag events for a bulk push. The branch event of
    // the same publication is independent of this limit.
    let tags = matches!(
        publication,
        Publication::NativePush | Publication::ReleaseTag(_)
    ) && changed
        .clone()
        .filter(|u| u.name.starts_with("refs/tags/"))
        .take(4)
        .count()
        <= 3;
    for update in changed {
        let workflows = if update.name == policy.reference {
            policy.select(now, |workflow| workflow.on_push)
        } else if tags && let Some(tag) = update.name.strip_prefix("refs/tags/") {
            policy.select(now, |w| w.tags.iter().any(|p| p.matches(tag)))
        } else {
            continue;
        };
        let Some(target) = update.new.filter(|_| !workflows.is_empty()) else {
            continue;
        };
        // One readiness check covers all events of this publication.
        if events.push.is_none()
            && events.observed.tags.is_empty()
            && ask::<GetState>(server, repo, ()).await? != LifecycleStatus::Ready
        {
            tracing::warn!(repository = %repo.id, reference = %update.name, "Push starts no workflow run until an operator prepares the Actions state");
            return Ok(());
        }
        let actor = principal.identity().ok_or(ReceiveError::Forbidden)?;
        let push = Push {
            binding: Binding {
                repository: repo.id,
                owner_epoch: repo.ownership_epoch,
                actor: IdentityKey {
                    issuer: actor.issuer,
                    subject: actor.subject,
                },
                submission: event(repo.id, plan, &update.name),
                fingerprint: push::digest(&workflows),
            },
            origin: Origin {
                plan: plan.into(),
                previous: update.old.map(|oid| oid.to_string()),
                comparison: None,
            },
            reference: update.name.clone(),
            commit: target.to_string(),
            tag_oid: None,
            workflows,
            // These two report a refusal to the author of the change. A merge or
            // another command would stay unfinished if its runs could refuse it.
            refusable: matches!(
                publication,
                Publication::NativePush | Publication::ReleaseTag(_) | Publication::FileCommand(_)
            ),
        };
        if update.name == policy.reference {
            events.push = Some(Box::new(push));
        } else {
            events.observed.tags.push(push);
        }
    }
    Ok(())
}

async fn ask<R: Read>(server: &Server, repo: &Repository, input: R::Input) -> Result<R::Output> {
    let cells = server.cells().ok_or(CellError::Unavailable);
    let answer = cells
        .map_err(super::fence::authority)?
        .query::<R>(repo.id, None, input)
        .await
        .map_err(super::fence::authority)?;
    Ok(answer.output)
}

// The publication decision checks the queue again, but only this refusal can
// name the reason. It also comes before the upload.
pub(super) async fn check_queue(server: &Server, repo: &Repository, events: &Events) -> Result<()> {
    let events = events
        .push
        .as_deref()
        .into_iter()
        .chain(&events.observed.tags);
    let count = events
        .filter(|p| p.refusable)
        .map(|p| p.workflows.len())
        .sum();
    if count > 0 && ask::<QueueFull>(server, repo, count).await? {
        return Err(ReceiveError::ActionsQueueFull);
    }
    Ok(())
}

/// States that these updates keep the workflow files of the default branch.
///
/// Without this, the completion reads the published commit itself.
pub(super) fn continuity(
    repo: &Repository,
    view: &CapsuleRepositoryView,
    updates: &[RefUpdate],
    plan: &ValidatedRefUpdates,
) -> Option<Continuity> {
    let head = view.head();
    let (before, after) = match updates.iter().find(|u| u.name == head && u.old != u.new) {
        Some(update) if plan.keeps_watched_directory() => {
            (update.old?.to_string(), update.new?.to_string())
        }
        Some(_) => return None,
        None => {
            let tip = view.refs().get(head)?;
            (tip.clone(), tip.clone())
        }
    };
    Some(Continuity {
        epoch: repo.ownership_epoch,
        reference: head.to_owned(),
        before,
        after,
    })
}

/// Finds the updates that the open pull requests of the trusted branch must test.
pub(super) fn changes(
    server: &Server,
    repo: &Repository,
    view: &CapsuleRepositoryView,
    updates: &[RefUpdate],
) -> Option<Changes> {
    let branch = server.actions_policy(repo.id).filter(|policy| {
        policy.epoch == repo.ownership_epoch
            && policy.reference == view.head()
            && policy.workflows.iter().any(|w| w.include_updates)
    })?;
    let mut heads = BTreeMap::new();
    for update in updates
        .iter()
        .filter(|u| u.old != u.new && u.name.starts_with("refs/heads/"))
    {
        // A single sweep observes every simultaneous head edit. Deleting
        // the approved base leaves no comparison eligible for execution.
        if update.name == branch.reference {
            return Some(Changes {
                reference: update.name.clone(),
                base: update.new?.to_string(),
                heads: Default::default(),
            });
        }
        if let Some(oid) = update.new {
            heads.insert(update.name.clone(), oid.to_string());
        }
    }
    let base = view.refs().get(&branch.reference)?.clone();
    let reference = branch.reference.clone();
    (!heads.is_empty()).then_some(Changes {
        reference,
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
/// The Cell named `held` before this publication took its leases. A trusted
/// branch or tag can have gained a holder while waiting for those leases.
pub(super) fn relied_on<'a>(
    server: &Server,
    repo: &Repository,
    held: &[String],
    updates: &'a [RefUpdate],
) -> Vec<&'a RefUpdate> {
    let trusted = server.actions_policy(repo.id);
    let protected = |name: &str| {
        trusted.as_ref().is_some_and(|policy| {
            if name == policy.reference {
                return policy.workflows.iter().any(|w| w.on_push);
            }
            name.strip_prefix("refs/tags/").is_some_and(|tag| {
                policy
                    .workflows
                    .iter()
                    .any(|w| w.tags.iter().any(|p| p.matches(tag)))
            })
        })
    };
    updates
        .iter()
        .filter(|update| {
            update.old.is_some()
                && update.old != update.new
                && (held.contains(&update.name) || protected(&update.name))
        })
        .collect()
}

/// Names a private root for the tip that each of these updates replaces. The
/// planner creates it only if the branch no longer reaches that tip.
pub(super) fn previous_tips(
    repo: &Repository,
    plan: &str,
    updates: &[&RefUpdate],
) -> BTreeMap<String, Root> {
    updates
        .iter()
        .filter_map(|update| {
            let root = Root {
                repository: repo.id,
                name: previous_root(repo.id, plan, &update.name),
                commit: update.old?.to_string(),
            };
            Some((update.name.clone(), root))
        })
        .collect()
}

// A created ref stores the object list of its whole history. Never add one
// for a commit that another ref keeps for as long.
fn previous_root(repository: Uuid, plan: &str, reference: &str) -> String {
    actions_root(event(repository, plan, reference), ACTIONS_PREVIOUS)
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
            && edit.new_oid() == Some(push.tag_oid.as_deref().unwrap_or(&push.commit))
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
            edit.expected_old().is_some()
                && edit.new_oid() != edit.expected_old()
                && private.ref_name() == previous_root(repository, plan, edit.ref_name())
                && private.expected_old().is_none()
                && private.new_oid() == edit.expected_old()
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
        let name = previous_root(repository, &plan, reference);
        CapsuleRefEdit::new(name, None, Some(oid(tip)), None)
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
        let name = actions_root(event(repository, &plan, main), kind);
        CapsuleRefEdit::new(name, old.map(oid), new.map(oid), None)
    };
    for private in [
        kept(main, 'a'),
        kept(topic, 'd'),
        named(crate::git::ACTIONS_SOURCE, None, Some('d')),
        named(ACTIONS_PREVIOUS, Some('c'), Some('d')),
        named(ACTIONS_PREVIOUS, Some('d'), None),
    ] {
        assert!(!requested(repository, &plan, &[rewrite(), private]));
    }
    // A new branch replaces no tip, and neither does an unchanged one.
    for old in [None, Some('a')] {
        let edits = [update(main, old, Some('a')), kept(main, 'a')];
        assert!(!requested(repository, &plan, &edits));
    }
}
