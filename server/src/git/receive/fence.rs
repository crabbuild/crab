use crab_coordination::PublicationPin;
use crab_metadata::capsule_protocol::{prepare_capsule_plan, publish_capsule_plan_repair_receipt};
use crab_remote::publication::GcWriters;
use crab_write::capsule_protocol::{
    ActivationObserver, PublicationAuthority, PublicationDecision, RootSnapshot,
    coordinated_transaction, materialize_coordinated_repair, open_root, retarget_head,
};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    ReceiveError, Result,
    publish::{TTL, readmit, writer},
    push_log::Direct,
};
use crate::{
    auth::Principal,
    cells::{
        Error as CellError,
        repository::{git_log::Authority, git_publication},
    },
    repository::Repository,
    server::Server,
};

/// How often a publication asks for a decision before its access was too old for each one.
pub(super) const DECISION_ATTEMPTS: usize = 5;

pub(crate) enum Proposal {
    Capsule(Box<crab_write::capsule_protocol::PublicationCandidate>),
    Head(git_publication::Head),
    Group(
        Box<(
            crab_write::capsule_protocol::PreparedCapsulePublication,
            git_publication::Hints,
        )>,
    ),
}

pub(crate) struct Fence {
    pub(super) epoch: u64,
    pub(super) preflight: Option<Box<crate::repository::settings::RefPolicy>>,
    pub(super) policy: Option<git_publication::PolicyVersion>,
    pub(super) events: git_publication::Events,
    pub(super) interest: git_publication::Interest,
    /// Previous tips that this publication keeps under a private root.
    pub(super) kept: BTreeMap<String, crate::cells::repository::actions::lines::Root>,
    _publishing: Option<crate::cells::loaded::Publishing>,
    /// Whose access has to be current when the Cell decides. Only a push has one.
    pub(super) pusher: Option<Principal>,
    attempt: Uuid,
    pub(super) ticket: Option<super::batch::Ticket>,
    /// Keeps pushes off the log until this publication has ended.
    _direct: Option<Direct>,
}

/// Epoch in which this server owns the repository. Most test fixtures have no owner.
async fn owner_epoch(
    server: &Server,
    principal: Option<&Principal>,
    repo: &Repository,
) -> Result<Option<u64>> {
    #[cfg(test)]
    if !server.routes_test_repository_owners()
        && server.billing.is_none()
        && server.catalog().is_none_or(|catalog| catalog.is_fixture())
    {
        return Ok(None);
    }
    if let Some(epoch) = principal
        .and_then(Principal::repository_owner)
        .and_then(|proof| proof.epoch_for(repo.id))
    {
        return Ok(Some(epoch));
    }
    let client = server.cells().ok_or_else(unavailable)?;
    let proof = client.repository_owner(repo.id).await.map_err(authority)?;
    if !server.owns_repository(&proof) {
        return Err(unavailable());
    }
    Ok(Some(proof.epoch))
}

/// Prove that this server owned the repository when it refused a push.
///
/// A server that lost it can show outdated refs, and its refusal would be wrong. An
/// accepted push needs no such check, because its commit proves the owner.
pub(super) async fn confirm_owner(server: &Server, principal: &Principal) -> Result<()> {
    match principal.repository_owner() {
        Some(owner) => Ok(owner.confirm(server).await.map_err(authority)?),
        None => Ok(()),
    }
}

/// Read the access of a push again, and until when its decision may rely on it.
///
/// Storing a capsule can take minutes. No push may commit after the end of its access
/// was reported.
pub(super) async fn admit(
    server: &Server,
    repo: &Repository,
    pusher: Option<&Principal>,
) -> Result<Option<Authority>> {
    let Some(pusher) = pusher else {
        return Ok(None);
    };
    readmit(server, pusher).await?;
    let (_, granted) = writer(server, pusher, repo).await?;
    Ok(Some(granted))
}

/// Keep logged pushes off the branches that the caller is about to lease.
///
/// They hold no ref lease. Take this first and keep it as long as the leases.
/// Forks never log a push, so only their upstream needs this.
pub(crate) async fn hold_refs(server: &Server, repo: &Repository) -> Result<Option<Direct>> {
    match owner_epoch(server, None, repo).await? {
        Some(epoch) => repo.push_log.settle(server, repo, epoch).await.map(Some),
        None => Ok(None),
    }
}

impl Fence {
    pub(crate) async fn start(
        server: &Server,
        principal: Option<&Principal>,
        repo: &Repository,
        cancel: &CancellationToken,
    ) -> Result<Option<Self>> {
        Self::start_for(server, principal, repo, cancel, false).await
    }

    pub(super) async fn start_for(
        server: &Server,
        principal: Option<&Principal>,
        repo: &Repository,
        cancel: &CancellationToken,
        native: bool,
    ) -> Result<Option<Self>> {
        let publishing = server.cells().and_then(|client| client.publishing(repo.id));
        let Some(epoch) = owner_epoch(server, principal, repo).await? else {
            return Ok(None);
        };
        let client = server.cells().ok_or_else(unavailable)?;
        // Everything below reads and writes the origin, so it needs every
        // accepted push there first.
        let direct = repo.push_log.settle(server, repo, epoch).await?;
        let (preflight, interest) = if native {
            let admission = client
                .query::<git_publication::Admit>(repo.id, None, ())
                .await
                .map_err(authority)?
                .output;
            if admission.epoch != epoch {
                return Err(unavailable());
            }
            if let Some(cleanup) = admission.cleanup {
                retire_completed(repo, cleanup).await?;
            }
            // The owner sweep reaps displaced pins independently of traffic.
            // Pending decisions still block new publication until recovered.
            let mut interest = admission.actions;
            if admission.pending {
                // A local leader may still be publishing. Recovery rereads
                // the decision after that leader has released its turn.
                let _turn = super::publish::publication_turn(repo, cancel).await?;
                interest = recover(server, repo, cancel).await?;
            }
            repo.git_activations.select(&repo.layout, admission.recent);
            let policy = crate::repository::settings::assemble_ref_policy(
                repo,
                admission.protections,
                admission.rulesets,
                Default::default(),
            )?;
            (Some(Box::new(policy)), interest)
        } else {
            // Both Git and Actions run recovery before acquiring their plan
            // and ref leases. Wait for any local publisher to finish first.
            let _turn = super::publish::publication_turn(repo, cancel).await?;
            (None, recover_and_reap(server, repo, epoch, cancel).await?)
        };
        Ok(Some(Self {
            epoch,
            preflight,
            policy: None,
            events: Default::default(),
            interest,
            kept: BTreeMap::new(),
            attempt: Uuid::now_v7(),
            ticket: None,
            _publishing: publishing,
            pusher: None,
            _direct: Some(direct),
        }))
    }

    pub(crate) fn authorizer<'a>(
        &'a self,
        server: &'a Server,
        repo: &'a Repository,
        writers: &'a GcWriters,
    ) -> Box<PublicationDecision<'a>> {
        Box::new(move |capsule| {
            Box::pin(self.decide(server, repo, writers, Proposal::Capsule(Box::new(capsule))))
        })
    }

    pub(crate) fn publication_authority<'a>(
        &'a self,
        server: &'a Server,
        repo: &'a Repository,
        writers: &'a GcWriters,
    ) -> PublicationAuthority<'a> {
        PublicationAuthority {
            decide: self.authorizer(server, repo, writers),
            observe_activation: activation_observer(server, repo, self.attempt),
        }
    }

    /// Pin this attempt, then ask the Repository Cell to decide it.
    ///
    /// `writers` must be the admission of the lease scope publishing to `repo`.
    /// Validation after each pin proves that admission was still live, so no sweep
    /// can pass the scope without seeing the pin.
    pub(crate) async fn decide(
        &self,
        server: &Server,
        repo: &Repository,
        writers: &GcWriters,
        proposal: Proposal,
    ) -> crab_write::Result<bool> {
        let client = server
            .cells()
            .ok_or_else(|| authority(CellError::Unavailable))?;
        let pin = self.pin(repo);
        let billing_owner = match (&server.billing, repo.owning_organization()) {
            (Some(billing), Some(organization)) => {
                let enrolled = billing
                    .require_writable(organization)
                    .await
                    .map_err(authority)?;
                if enrolled && let Proposal::Capsule(capsule) = &proposal {
                    // Reserve before pinning. A committed decision must remain
                    // repairable even if the operator later lowers the limit.
                    billing
                        .reserve_publication(repo, capsule)
                        .await
                        .map_err(authority)?;
                    Some(git_publication::BillingOwner {
                        organization,
                        ownership_epoch: repo.ownership_epoch,
                    })
                } else {
                    None
                }
            }
            _ => None,
        };
        let (update, group) = match (proposal, &self.ticket) {
            (Proposal::Capsule(candidate), None) => {
                (git_publication::Update::Capsule(candidate.descriptor), None)
            }
            (Proposal::Head(head), None) => (git_publication::Update::Head(head), None),
            (Proposal::Group(group), Some(ticket)) if repo.owning_organization().is_none() => {
                let (prepared, hints) = *group;
                prepared.group_branch()?;
                (
                    git_publication::Update::Capsule(prepared.coordinated_publication()?),
                    Some((ticket, prepared, hints)),
                )
            }
            _ => return Err(crab_write::WriteError::Cancelled),
        };
        // A batch verifies the union of its live GC claims after the last
        // pin write. Other publishers have no coordinator waiting for them.
        if group.is_none()
            && let Err(error) = writers.pin_publication(pin).await
        {
            retire_fenced_pin(repo, pin).await;
            return Err(authority(error));
        }
        let decision = git_publication::Decision {
            attempt: self.attempt,
            epoch: self.epoch,
            placement: repo.identity.placement_generation(),
            update,
            materialized: false,
            policy: self.policy,
            push: self.events.push.clone(),
            kept: self.kept.clone(),
            billing_owner,
            billing_acknowledged_at_ms: None,
            billing_sequence: None,
            billing_activation: None,
        };
        if let Some((ticket, prepared, hints)) = group {
            let member = git_publication::Member {
                hints,
                transaction: prepared.transaction().clone(),
                decision,
                observed: self.events.observed.clone(),
            };
            let pusher = self.pusher.clone();
            return ticket
                .submit(member, prepared, writers.clone(), pusher)
                .await;
        }
        let mut accepted = false;
        for _ in 0..DECISION_ATTEMPTS {
            let granted = match admit(server, repo, self.pusher.as_ref()).await {
                Ok(granted) => granted,
                Err(error) => {
                    retire_fenced_pin(repo, pin).await;
                    return Err(authority(error));
                }
            };
            let identity = crate::app::mutation_identity().map_err(authority)?;
            let input = (granted, decision.clone(), self.events.observed.clone());
            accepted = client
                .command::<git_publication::Decide>(repo.id, identity, input)
                .await
                .map_err(authority)?
                .output;
            // A refusal may only mean that the Cell was too busy to decide in time.
            if accepted || granted.is_none_or(Authority::is_current) {
                break;
            }
        }
        if !accepted {
            retire_fenced_pin(repo, pin).await;
        }
        Ok(accepted)
    }

    pub(crate) async fn finished(&self, server: &Server, repo: &Repository) {
        if let Err(error) = finish(server, repo, self.pin(repo), None).await {
            tracing::warn!(repository = %repo.id, %error, "Git publication acknowledgement will be recovered");
        }
    }

    fn pin(&self, repo: &Repository) -> PublicationPin {
        PublicationPin {
            repository: repo.id,
            epoch: self.epoch,
            attempt: self.attempt,
        }
    }
}

/// Finish what an interrupted publication left, if this server owns the repository.
///
/// Returns whether it does.
pub(crate) async fn recover_on_owner(
    server: &Server,
    repo: &Repository,
    cancel: &CancellationToken,
) -> Result<bool> {
    let client = server.cells().ok_or_else(unavailable)?;
    let proof = client.repository_owner(repo.id).await.map_err(authority)?;
    let is_owner = server.owns_repository(&proof);
    if is_owner {
        // The pins of an earlier owner protect what its accepted pushes name.
        repo.push_log.observe(server, repo, proof.epoch).await?;
        recover_and_reap(server, repo, proof.epoch, cancel).await?;
    }
    Ok(is_owner)
}

async fn recover_and_reap(
    server: &Server,
    repo: &Repository,
    epoch: u64,
    cancel: &CancellationToken,
) -> Result<git_publication::Interest> {
    let interest = recover(server, repo, cancel).await?;
    match PublicationPin::displaced(
        repo.store.inner(),
        repo.layout.global_prefix(),
        repo.id,
        epoch,
    )
    .await
    {
        Ok(pins) => {
            for pin in pins {
                retire_fenced_pin(repo, pin).await;
            }
        }
        Err(error) => {
            tracing::warn!(repository = %repo.id, %error, "Could not list displaced Git publication pins")
        }
    }
    Ok(interest)
}

pub(crate) async fn retarget(
    server: &Server,
    repo: &Repository,
    fence: Option<&Fence>,
    writers: &GcWriters,
    base: RootSnapshot,
    change: git_publication::Head,
) -> crab_write::Result<()> {
    let fence = fence.map(|parent| Fence {
        epoch: parent.epoch,
        preflight: None,
        policy: None,
        events: Default::default(),
        interest: Default::default(),
        kept: BTreeMap::new(),
        attempt: Uuid::now_v7(),
        ticket: None,
        // The parent keeps the Cell loaded.
        _publishing: None,
        pusher: None,
        _direct: None,
    });
    if let Some(fence) = &fence
        && !fence
            .decide(server, repo, writers, Proposal::Head(change.clone()))
            .await?
    {
        return Err(crab_write::WriteError::Cancelled);
    }
    let applied = retarget_head(&repo.layout, base, &change.expected, &change.branch).await;
    if let Some(fence) = &fence {
        applied.map_err(authority)?;
        fence.finished(server, repo).await;
    } else {
        applied?;
    }
    Ok(())
}

/// Finishes the pending publication. The returned branches include the one of
/// the event that it finished.
pub(crate) async fn recover(
    server: &Server,
    repo: &Repository,
    cancel: &CancellationToken,
) -> Result<git_publication::Interest> {
    let client = server.cells().ok_or_else(unavailable)?;
    if let Some(billing) = &server.billing
        && repo.owning_organization().is_some()
    {
        billing
            .recover_root_transition(server, repo)
            .await
            .map_err(authority)?;
    }
    let recovery = client
        .query::<git_publication::GetPending>(repo.id, None, ())
        .await
        .map_err(authority)?
        .output;
    // One Cell snapshot covers the cleanup token and any pending decision.
    // The owner sweep needs neither a policy read nor the activation cache.
    if let Some(cleanup) = recovery.cleanup {
        retire_completed(repo, cleanup).await?;
    }
    match recovery.pending.as_slice() {
        [] => {}
        [one] => recover_one(server, repo, one.clone(), cancel).await?,
        group => Box::pin(recover_group(server, repo, group, cancel)).await?,
    }
    Ok(recovery.actions)
}

async fn recover_group(
    server: &Server,
    repo: &Repository,
    group: &[git_publication::Decision],
    cancel: &CancellationToken,
) -> Result<()> {
    if group.iter().any(|item| {
        item.placement != repo.identity.placement_generation()
            || item.billing_owner.is_some()
            || item.materialized != group[0].materialized
    }) {
        return Err(unavailable());
    }
    if group[0].materialized {
        return finish_group(server, repo, group).await;
    }
    let client = server.cells().ok_or_else(unavailable)?;
    let mut plans = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    let mut descriptors = Vec::new();
    for member in group {
        let git_publication::Update::Capsule(descriptor) = &member.update else {
            return Err(unavailable());
        };
        let transaction = coordinated_transaction(&repo.layout, descriptor).await?;
        let [edit] = transaction.edits() else {
            return Err(unavailable());
        };
        if !plans.insert(transaction.plan_id().ok_or_else(unavailable)?.to_owned())
            || !names.insert(edit.ref_name().to_owned())
        {
            return Err(unavailable());
        }
        descriptors.push(descriptor.clone());
    }
    // Match normal plan-before-ref ordering. An attempted plan is precisely
    // what recovery needs, so acquire its lock without checking for reuse.
    let scope = cancel.child_token();
    let mut leases = Vec::new();
    let result = async {
        for plan in plans {
            if scope.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            let lock = crab_coordination::PushLock::acquire_internal(
                repo.store.inner(),
                repo.layout.repo_prefix(),
                &format!("publication-plan-{plan}"),
                TTL,
            )
            .await
            .map_err(crab_remote::publication::Error::from)?;
            leases.push(crab_coordination::RenewingPushLock::start(lock, &scope));
        }
        crab_remote::publication::with_leases(
            &repo.store,
            &repo.layout,
            names,
            TTL,
            &scope,
            |_, scoped| async move {
                if client
                    .query::<git_publication::GetPending>(repo.id, None, ())
                    .await
                    .map_err(authority)?
                    .output
                    .pending
                    != group
                {
                    return Ok(());
                }
                if scoped.is_cancelled() {
                    return Err(ReceiveError::Cancelled);
                }
                crab_write::capsule_protocol::repair_authorized_group(&repo.layout, &descriptors)
                    .await?;
                finish_group(server, repo, group).await
            },
        )
        .await
    }
    .await;
    for lease in leases.into_iter().rev() {
        lease.release().await;
    }
    result
}

/// Called only after the original activation, marker and ref epoch are proven.
/// Repair and billing keep their explicit multi-step acknowledgement.
pub(super) async fn finish_published(
    server: &Server,
    repo: &Repository,
    members: &[git_publication::Decision],
) -> Result<()> {
    let first = members.first().ok_or_else(unavailable)?;
    // This completion also releases the decision, so observe the final tree now.
    track_workflows(server, repo, first.attempt).await?;
    let completion = git_publication::Completion::Published {
        attempts: members.iter().map(|member| member.attempt).collect(),
        retired: *repo.retired_git_pin.borrow(),
    };
    server
        .cells()
        .ok_or_else(unavailable)?
        .command::<git_publication::Finish>(repo.id, crate::app::mutation_identity()?, completion)
        .await
        .map_err(authority)?;
    retire_completed(
        repo,
        git_publication::Cleanup {
            attempt: first.attempt,
            epoch: first.epoch,
        },
    )
    .await
}

pub(super) async fn retire_completed(
    repo: &Repository,
    cleanup: git_publication::Cleanup,
) -> Result<()> {
    let observed = *repo.retired_git_pin.borrow();
    if observed == Some(cleanup.attempt) {
        return Ok(());
    }
    let pin = PublicationPin {
        repository: repo.id,
        epoch: cleanup.epoch,
        attempt: cleanup.attempt,
    };
    retire_pin(repo, pin).await.map_err(authority)?;
    // A delayed sweep must not replace a more recent successful cleanup.
    repo.retired_git_pin.send_if_modified(|prior| {
        if *prior != observed {
            return false;
        }
        *prior = Some(cleanup.attempt);
        true
    });
    Ok(())
}

async fn finish_group(
    server: &Server,
    repo: &Repository,
    members: &[git_publication::Decision],
) -> Result<()> {
    use git_publication::{Completion, Finish};
    let pin = |member: &git_publication::Decision| PublicationPin {
        repository: repo.id,
        epoch: member.epoch,
        attempt: member.attempt,
    };
    if let [only] = members {
        return finish(server, repo, pin(only), None).await;
    }
    let client = server.cells().ok_or_else(unavailable)?;
    let ids = members
        .iter()
        .map(|member| member.attempt)
        .collect::<Vec<_>>();
    client
        .command::<Finish>(
            repo.id,
            crate::app::mutation_identity()?,
            Completion::GroupMaterialized(ids.clone()),
        )
        .await
        .map_err(authority)?;
    // The ordered decision owns one domain-wide pair until all members
    // are durably materialized, including after owner replacement.
    let first = members.first().ok_or_else(unavailable)?;
    track_workflows(server, repo, first.attempt).await?;
    retire_pin(repo, pin(first)).await.map_err(authority)?;
    client
        .command::<Finish>(
            repo.id,
            crate::app::mutation_identity()?,
            Completion::GroupPinsRetired(ids),
        )
        .await
        .map_err(authority)?;
    Ok(())
}

async fn recover_one(
    server: &Server,
    repo: &Repository,
    pending: git_publication::Decision,
    cancel: &CancellationToken,
) -> Result<()> {
    let client = server.cells().ok_or_else(unavailable)?;
    if repo.identity.placement_generation() != pending.placement {
        return Err(unavailable());
    }
    if pending.materialized {
        return finish(
            server,
            repo,
            PublicationPin {
                repository: repo.id,
                epoch: pending.epoch,
                attempt: pending.attempt,
            },
            None,
        )
        .await;
    }
    let capsule = match &pending.update {
        git_publication::Update::Capsule(capsule) => capsule,
        git_publication::Update::Head(change) => {
            return recover_head(server, repo, &pending, change, cancel).await;
        }
    };
    let transaction = coordinated_transaction(&repo.layout, capsule).await?;
    let names = transaction
        .edits()
        .iter()
        .map(|edit| edit.ref_name().to_owned())
        .collect::<Vec<_>>();
    let changes_namespace = transaction
        .edits()
        .iter()
        .any(|edit| edit.expected_old().is_none() || edit.new_oid().is_none());
    let recovery = |cancel: CancellationToken| {
        let names = &names;
        let pending = &pending;
        let transaction = &transaction;
        async move {
            crab_remote::publication::with_leases(
                &repo.store,
                &repo.layout,
                names.iter().cloned(),
                TTL,
                &cancel,
                |_, scoped| async move {
                    if client
                        .query::<git_publication::Get>(repo.id, None, ())
                        .await
                        .map_err(authority)?
                        .output
                        .as_ref()
                        != Some(pending)
                    {
                        return Ok(());
                    }
                    // The original publisher drains under the same leases. Once
                    // acquired, repair either the exact committed result or its
                    // still-invisible preparation before admitting another write.
                    let repair = |cancel: CancellationToken| async move {
                        if cancel.is_cancelled() {
                            return Err(crab_write::WriteError::Cancelled);
                        }
                        let base = open_root(&repo.layout).await?;
                        if changes_namespace {
                            crab_write::capsule_protocol::validate_ref_namespace(
                                &repo.layout,
                                base.record().root(),
                                transaction.edits(),
                            )
                            .await?;
                        }
                        let intent = if transaction.plan_id().is_some() {
                            Some(
                                prepare_capsule_plan(
                                    &repo.store,
                                    &repo.layout,
                                    transaction,
                                    &capsule.activation_id,
                                )
                                .await?,
                            )
                        } else {
                            None
                        };
                        let observer = activation_observer(server, repo, pending.attempt);
                        let outcome = materialize_coordinated_repair(
                            &repo.layout,
                            base,
                            capsule,
                            observer.as_deref(),
                        )
                        .await?;
                        if let Some(intent) = intent {
                            publish_capsule_plan_repair_receipt(
                                &repo.store,
                                &repo.layout,
                                &intent,
                                outcome.activation_id(),
                            )
                            .await?;
                        }
                        Ok(outcome)
                    };
                    let outcome = if changes_namespace {
                        crab_write::with_ref_namespaces(
                            &repo.store,
                            &repo.layout,
                            names,
                            TTL,
                            &scoped,
                            repair,
                        )
                        .await?
                    } else {
                        repair(scoped).await?
                    };
                    finish(
                        server,
                        repo,
                        PublicationPin {
                            repository: repo.id,
                            epoch: pending.epoch,
                            attempt: pending.attempt,
                        },
                        Some(outcome.activation_id()),
                    )
                    .await
                },
            )
            .await
        }
    };
    // Serialize with explicit plan holders even for an existing intent.
    // Native branch-bound writers contend on the ref inside recovery.
    if let Some(plan) = transaction.plan_id() {
        crab_remote::publication::with_internal_lease(
            &repo.store,
            &repo.layout,
            &format!("publication-plan-{plan}"),
            TTL,
            cancel,
            recovery,
        )
        .await
    } else {
        recovery(cancel.child_token()).await
    }
}

async fn recover_head(
    server: &Server,
    repo: &Repository,
    pending: &git_publication::Decision,
    change: &git_publication::Head,
    cancel: &CancellationToken,
) -> Result<()> {
    let client = server.cells().ok_or_else(unavailable)?;
    crab_remote::publication::with_leases(
        &repo.store,
        &repo.layout,
        [change.branch.clone()],
        TTL,
        cancel,
        |_, scoped| async move {
            if client
                .query::<git_publication::Get>(repo.id, None, ())
                .await
                .map_err(authority)?
                .output
                .as_ref()
                != Some(pending)
            {
                return Ok(());
            }
            if scoped.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            let view = repo.open_ref_view().await.map_err(authority)?;
            if view.refs().get(&change.branch) != Some(&change.oid) {
                return Err(ReceiveError::BranchChanged);
            }
            if view.head() != change.branch {
                retarget_head(
                    &repo.layout,
                    view.root_snapshot().clone(),
                    &change.expected,
                    &change.branch,
                )
                .await?;
            }
            finish(
                server,
                repo,
                PublicationPin {
                    repository: repo.id,
                    epoch: pending.epoch,
                    attempt: pending.attempt,
                },
                None,
            )
            .await
        },
    )
    .await
}

// The pending decision still excludes another visible publication. Check
// just the old default ref before opening any Git packs or reading a tree.
async fn workflow_snapshot(
    server: &Server,
    repo: &Repository,
    previous: (String, String),
) -> Result<Option<crate::cells::repository::actions::publication::Snapshot>> {
    use crate::cells::repository::actions::publication::Snapshot;
    use crab_remote_git::{OperationKind, RepositoryOptions, Revision};
    if !previous.0.is_empty() {
        let refs = repo.ref_view_for_refs(&[previous.0.clone()].into()).await?;
        if refs.head() == previous.0 && refs.refs().get(&previous.0) == Some(&previous.1) {
            return Ok(None);
        }
    }
    let options = RepositoryOptions::default().without_ref_namespaces(crate::git::PRIVATE_ROOTS);
    let (_, git) = repo
        .open_capsule_repository(server, options, &server.cancellation)
        .await?;
    let generation = git.generation();
    let Some(head) = git.refs().head.as_ref() else {
        return Ok(Some(Snapshot {
            generation,
            head: Default::default(),
            paths: Default::default(),
        }));
    };
    let operation = git
        .operation(OperationKind::Tree, &server.cancellation)
        .await?;
    let outcome = async {
        let snapshot = git
            .snapshot(&Revision::Reference(head.name.clone()), &operation)
            .await?;
        crate::actions::published_paths(&snapshot, &operation).await
    }
    .await;
    let paths = operation
        .finish(outcome)
        .await?
        .ok_or(ReceiveError::Request("Incomplete workflow directory"))?;
    Ok(Some(Snapshot {
        generation,
        head: (head.name.clone(), head.target.to_string()),
        paths,
    }))
}

// Call after provider publication, while this attempt still fences the
// Repository. Releasing the decision first could miss a deleted workflow.
async fn track_workflows(server: &Server, repo: &Repository, attempt: Uuid) -> Result<()> {
    use crate::cells::repository::actions::publication::{Published, Tracking};
    let client = server.cells().ok_or_else(unavailable)?;
    let Some(previous) = client
        .query::<Tracking>(repo.id, None, (attempt, repo.ownership_epoch))
        .await
        .map_err(authority)?
        .output
    else {
        return Ok(());
    };
    // Reading a tree needs far more stack than the leases nested around it.
    let snapshot = match Box::pin(workflow_snapshot(server, repo, previous)).await {
        Ok(None) => return Ok(()),
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(repository=%repo.id,%error,"Workflow continuity could not be confirmed");
            None
        }
    };
    client
        .command::<Published>(
            repo.id,
            crate::app::mutation_identity()?,
            Published {
                attempt,
                epoch: repo.ownership_epoch,
                snapshot,
            },
        )
        .await
        .map_err(authority)?;
    Ok(())
}

async fn finish(
    server: &Server,
    repo: &Repository,
    pin: PublicationPin,
    repaired_activation: Option<&str>,
) -> Result<()> {
    let client = server.cells().ok_or_else(unavailable)?;
    let completion = match repaired_activation {
        Some(activation) => git_publication::Completion::Repaired {
            attempt: pin.attempt,
            activation: activation.to_owned(),
        },
        None => git_publication::Completion::Materialized(pin.attempt),
    };
    let committed = client
        .command::<git_publication::Finish>(repo.id, crate::app::mutation_identity()?, completion)
        .await
        .map_err(authority)?
        .output;
    if let Some(committed) = committed {
        // Keep native recovery authority until the payer-bound receipt is
        // durable. A retry against the same pending attempt is idempotent.
        let billing = server.billing.as_ref().ok_or_else(unavailable)?;
        billing
            .record_git_publication(repo.id, &repo.layout, &committed)
            .await
            .map_err(authority)?;
    }
    track_workflows(server, repo, pin.attempt).await?;
    retire_pin(repo, pin).await.map_err(authority)?;
    client
        .command::<git_publication::Finish>(
            repo.id,
            crate::app::mutation_identity()?,
            git_publication::Completion::PinsRetired(pin.attempt),
        )
        .await
        .map_err(authority)?;
    Ok(())
}

fn activation_observer(
    server: &Server,
    repo: &Repository,
    attempt: Uuid,
) -> Option<Box<ActivationObserver<'static>>> {
    let billing = server.billing.as_ref()?.clone();
    let client = server.cells()?;
    let repository = repo.id;
    let placement = repo.identity.placement_generation();
    Some(Box::new(move |frontier| {
        let billing = billing.clone();
        let client = client.clone();
        Box::pin(async move {
            // The pending Cell decision supplies the original payer even if
            // enrollment changes while the provider write is being recovered.
            let pending = client
                .query::<git_publication::GetPending>(repository, None, ())
                .await
                .map_err(authority)?
                .output
                .pending
                .into_iter()
                .find(|pending| {
                    pending.attempt == attempt
                        && pending.placement == placement
                        && !pending.materialized
                        && matches!(
                            &pending.update,
                            git_publication::Update::Capsule(capsule)
                                if capsule.transaction_id == frontier.transaction
                        )
                })
                .ok_or(crab_write::WriteError::Cancelled)?;
            if let Some(owner) = pending.billing_owner {
                billing
                    .record_git_frontier(repository, owner, placement, frontier)
                    .await
                    .map_err(authority)?;
            }
            Ok(())
        })
    }))
}

pub(super) async fn retire_fenced_pin(repo: &Repository, pin: PublicationPin) {
    if let Err(error) = retire_pin(repo, pin).await {
        tracing::warn!(repository = %repo.id, %error, "Git publication pin release will retry after takeover");
    }
}

async fn retire_pin(repo: &Repository, pin: PublicationPin) -> crab_coordination::Result<()> {
    // Keep the discovery copy until the repository-local pin is gone so an
    // interrupted cleanup stays visible to the recovery worker.
    pin.retire_pair(
        repo.store.inner(),
        repo.layout.global_prefix(),
        repo.layout.repo_prefix(),
    )
    .await
}

pub(super) fn unavailable() -> ReceiveError {
    authority(CellError::Unavailable).into()
}

pub(super) fn authority(
    error: impl std::error::Error + Send + Sync + 'static,
) -> crab_write::WriteError {
    crab_write::WriteError::PublicationAuthority(Box::new(error))
}
