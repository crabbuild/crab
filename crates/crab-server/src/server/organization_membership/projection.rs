use super::*;
use crate::{
    catalog::membership_changes::{ManagedProjectionDecision, ProvisioningInitiator},
    cells::organization::teams::sync::{SyncInput, SyncOutcome},
};
use std::collections::BTreeMap;

/// Like the provisioning worker, returns once no request relies on the roster before.
#[cfg(test)]
pub(crate) async fn project<F, Fut>(
    server: &Arc<Server>,
    organization: Uuid,
    input: SyncInput,
    admit: F,
) -> Result<membership::Progress>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send,
{
    let worker = Arc::clone(server);
    let progress = with_policy(server, organization, move |cancel| async move {
        project_locked(&worker, organization, input, admit, &cancel).await
    })
    .await?;
    Authority::settled().await;
    Ok(progress)
}

// Both the worker and an Owner's exact retry enter the same policy owner once.
// Admission follows the captured catalog revision so a delayed CAS stays fenced.
pub(crate) async fn project_locked<F, Fut>(
    server: &Arc<Server>,
    organization: Uuid,
    input: SyncInput,
    admit: F,
    cancel: &CancellationToken,
) -> Result<membership::Progress>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send,
{
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    // Capture before fresh source admission. A terminal no-effect barrier
    // must fence this exact version even if the provider commits after lease loss.
    let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
    admit().await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let decision = match app::query_output(
        cells
            .query::<membership::Check>(target(organization)?, None, input)
            .await,
    )? {
        // Permanent native progress is sufficient after Finish. A later
        // replay must not prepare another ACL edit against newer grants.
        membership::CheckOutcome::Applied(progress) => return Ok(progress),
        membership::CheckOutcome::Ready(decision) => decision,
        membership::CheckOutcome::Stale => {
            return Ok(membership::Progress {
                outcome: SyncOutcome::Stale,
                next: None,
            });
        }
        membership::CheckOutcome::Missing => {
            return Ok(membership::Progress {
                outcome: SyncOutcome::Missing,
                next: None,
            });
        }
    };
    // Discovery is durable before membership becomes authoritative. The
    // Directory candidate grants nothing until the Organization confirms it.
    for person in decision.people.iter().filter(|person| {
        person.after.as_ref().is_some_and(|value| value.active)
            && person.before.as_ref().is_none_or(|value| !value.active)
    }) {
        record_candidate(&cells, organization, person.actor).await?;
    }
    let actors: Vec<_> = decision.departing().map(|person| person.actor).collect();
    let mut identities = BTreeMap::new();
    if !actors.is_empty() {
        let resolved = app::query_output(
            cells
                .query::<LookupIdentities>(Address::Directory, None, actors.clone())
                .await,
        )?;
        if resolved.len() != actors.len() {
            return Err(Error::CellContract(
                "Managed departure identity lookup returned an invalid result count",
            ));
        }
        for (actor, identity) in actors.into_iter().zip(resolved) {
            identities.insert(
                actor,
                identity.ok_or(Error::CellContract(
                    "Managed organization member has no Directory identity",
                ))?,
            );
        }
    }
    let managed = ManagedProjectionDecision {
        initiator: ProvisioningInitiator {
            issuer: decision.input.origin.issuer().into(),
            group: decision.input.binding.group,
            generation: decision.input.binding.generation,
            projection_revision: decision.input.binding.revision,
        },
        decision: *decision,
        identities,
    };
    if cancel.is_cancelled() {
        return Err(Error::MergeBusy);
    }
    catalog
        .prepare_managed_projection(organization, document.version, managed.clone(), cancel)
        .await
        .map_err(app::repository_access_error)?;
    if cancel.is_cancelled() {
        return Err(Error::MergeBusy);
    }
    finish(server, organization, &managed).await
}

pub(super) async fn finish(
    server: &Server,
    organization: Uuid,
    managed: &ManagedProjectionDecision,
) -> Result<membership::Progress> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let progress = app::command_output(
        cells
            .command::<membership::Finalize>(
                target(organization)?,
                app::mutation_identity()?,
                managed.decision.clone(),
            )
            .await,
    )?;
    // The catalog checkpoint already admitted this exact authority decision.
    // Later account fencing cannot strand it or replace its frozen membership.
    server
        .catalog()
        .ok_or(Error::NotFound)?
        .finish_membership_change(
            organization,
            &Pending::ManagedProjection(Box::new(managed.clone())),
            false,
        )
        .await
        .map_err(app::repository_access_error)?;
    Ok(progress)
}

pub(crate) async fn retire_unadmitted<F, Fut>(
    server: &Arc<Server>,
    organization: Uuid,
    prove: F,
) -> Result<u64>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<Option<membership::NoEffect>>> + Send,
{
    let worker = Arc::clone(server);
    with_policy(server, organization, move |cancel| async move {
        retire_unadmitted_locked(&worker, organization, prove, &cancel).await
    })
    .await
}

pub(crate) async fn retire_unadmitted_locked<F, Fut>(
    server: &Arc<Server>,
    organization: Uuid,
    prove: F,
    cancel: &CancellationToken,
) -> Result<u64>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<Option<membership::NoEffect>>> + Send,
{
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
    let no_effect = prove().await?;
    catalog
        .membership_barrier(organization, document.version, cancel)
        .await
        .map_err(app::repository_access_error)?;
    if let Some(no_effect) = no_effect {
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        let outcome = app::command_output(
            cells
                .command::<membership::FinishOwnerNoEffect>(
                    target(organization)?,
                    app::mutation_identity()?,
                    no_effect,
                )
                .await,
        )?;
        if !matches!(outcome, membership::OwnerRequestState::Saved(value) if matches!(value.as_ref(), membership::OwnerOutcome::NoEffect { .. } | membership::OwnerOutcome::NoConsent { .. }))
        {
            return Err(Error::Conflict);
        }
    }
    document.version.checked_add(1).ok_or(Error::Conflict)
}
