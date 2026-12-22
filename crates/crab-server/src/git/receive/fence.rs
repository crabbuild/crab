use crab_coordination::PublicationPin;
use crab_metadata::capsule_protocol::{prepare_capsule_plan, publish_capsule_plan_repair_receipt};
use crab_remote::publication::GcWriters;
use crab_write::capsule_protocol::{
    ActivationObserver, PublicationAuthority, PublicationDecision, RootSnapshot,
    coordinated_transaction, materialize_coordinated_repair, open_root, retarget_head,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ReceiveError, Result, publish::TTL};
use crate::{
    auth::Principal,
    cells::{Error as CellError, repository::git_publication},
    repository::Repository,
    server::Server,
};

pub(crate) enum Proposal {
    Capsule(Box<crab_write::capsule_protocol::PublicationCandidate>),
    Head(git_publication::Head),
}

pub(crate) struct Fence {
    pub(super) pulls: Option<crate::cells::repository::actions::refresh::Changes>,
    pub(super) push: Option<Box<crate::cells::repository::actions::push::Push>>,
    epoch: u64,
    attempt: Uuid,
}

impl Fence {
    pub(crate) async fn start(
        server: &Server,
        principal: Option<&Principal>,
        repo: &Repository,
        cancel: &CancellationToken,
    ) -> Result<Option<Self>> {
        #[cfg(test)]
        if server.actions_policy.is_none()
            && server.billing.is_none()
            && server.catalog().is_none_or(|catalog| catalog.is_fixture())
        {
            return Ok(None);
        }
        let client = server.cells().ok_or_else(unavailable)?;
        let epoch = match principal
            .and_then(Principal::repository_owner)
            .and_then(|proof| proof.epoch_for(repo.id))
        {
            Some(epoch) => epoch,
            None => {
                let proof = client.repository_owner(repo.id).await.map_err(authority)?;
                if !server.owns_repository(&proof) {
                    return Err(unavailable());
                }
                proof.epoch
            }
        };
        // Both Git and Actions run recovery before acquiring their plan
        // and ref leases. Wait for any local publisher to finish first.
        let _turn = super::publish::publication_turn(repo, cancel).await?;
        recover_and_reap(server, repo, epoch, cancel).await?;
        Ok(Some(Self {
            pulls: None,
            push: None,
            epoch,
            attempt: Uuid::now_v7(),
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
    /// Renewal after each pin proves that admission was still live, so no sweep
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
        let identity = crate::app::mutation_identity().map_err(authority)?;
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
        let update = match proposal {
            Proposal::Capsule(candidate) => git_publication::Update::Capsule(candidate.descriptor),
            Proposal::Head(head) => git_publication::Update::Head(head),
        };
        if let Err(error) = writers.pin_publication(pin).await {
            retire_fenced_pin(repo, pin).await;
            return Err(authority(error));
        }
        let result = client
            .command::<git_publication::Decide>(
                repo.id,
                identity,
                (
                    git_publication::Decision {
                        attempt: self.attempt,
                        epoch: self.epoch,
                        placement: repo.identity.placement_generation(),
                        update,
                        materialized: false,
                        push: self.push.clone(),
                        billing_owner,
                        billing_acknowledged_at_ms: None,
                        billing_sequence: None,
                        billing_activation: None,
                    },
                    self.pulls.clone(),
                ),
            )
            .await
            .map_err(authority)?;
        if !result.output {
            retire_fenced_pin(repo, pin).await;
        }
        Ok(result.output)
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

pub(crate) async fn recover_on_owner(
    server: &Server,
    repo: &Repository,
    cancel: &CancellationToken,
) -> Result<()> {
    let client = server.cells().ok_or_else(unavailable)?;
    let proof = client.repository_owner(repo.id).await.map_err(authority)?;
    if server.owns_repository(&proof) {
        recover_and_reap(server, repo, proof.epoch, cancel).await?;
    }
    Ok(())
}

async fn recover_and_reap(
    server: &Server,
    repo: &Repository,
    epoch: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    recover(server, repo, cancel).await?;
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
    Ok(())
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
        pulls: None,
        push: None,
        epoch: parent.epoch,
        attempt: Uuid::now_v7(),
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

pub(crate) async fn recover(
    server: &Server,
    repo: &Repository,
    cancel: &CancellationToken,
) -> Result<()> {
    let client = server.cells().ok_or_else(unavailable)?;
    if let Some(billing) = &server.billing
        && repo.owning_organization().is_some()
    {
        billing
            .recover_root_transition(server, repo)
            .await
            .map_err(authority)?;
    }
    let Some(pending) = client
        .query::<git_publication::Get>(repo.id, None, ())
        .await
        .map_err(authority)?
        .output
    else {
        return Ok(());
    };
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
    // Share the plan lease with the original writer even when the existing
    // intent makes that plan ineligible for fresh execution.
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
    let options = RepositoryOptions::default().without_ref_namespace(crate::git::ACTIONS_EVENTS);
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
    use crate::cells::repository::actions::publication::{Published, Tracking};
    if let Some(previous) = client
        .query::<Tracking>(repo.id, None, pin.attempt)
        .await
        .map_err(authority)?
        .output
    {
        let snapshot = match workflow_snapshot(server, repo, previous).await {
            Ok(None) => None,
            Ok(Some(value)) => Some(Some(value)),
            Err(error) => {
                tracing::warn!(repository=%repo.id,%error,"Workflow continuity could not be confirmed");
                Some(None)
            }
        };
        if let Some(snapshot) = snapshot {
            client
                .command::<Published>(
                    repo.id,
                    crate::app::mutation_identity()?,
                    Published {
                        attempt: pin.attempt,
                        epoch: repo.ownership_epoch,
                        snapshot,
                    },
                )
                .await
                .map_err(authority)?;
        }
    }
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
                .query::<git_publication::Get>(repository, None, ())
                .await
                .map_err(authority)?
                .output
                .filter(|pending| {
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

async fn retire_fenced_pin(repo: &Repository, pin: PublicationPin) {
    if let Err(error) = retire_pin(repo, pin).await {
        tracing::warn!(repository = %repo.id, %error, "Git publication pin release will retry after takeover");
    }
}

async fn retire_pin(repo: &Repository, pin: PublicationPin) -> crab_coordination::Result<()> {
    // Keep the discovery copy until the repository-local pin is gone so an
    // interrupted cleanup stays visible to the recovery worker.
    for domain in [repo.layout.repo_prefix(), repo.layout.global_prefix()] {
        pin.retire(repo.store.inner(), domain).await?;
    }
    Ok(())
}

fn unavailable() -> ReceiveError {
    authority(CellError::Unavailable).into()
}

fn authority(error: impl std::error::Error + Send + Sync + 'static) -> crab_write::WriteError {
    crab_write::WriteError::PublicationAuthority(Box::new(error))
}
