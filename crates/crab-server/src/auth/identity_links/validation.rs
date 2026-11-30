use super::context::{LinkContext, Progress, provisioning};
use crate::{
    auth::{
        AuthError, AuthState, ConnectionContext, IdentitySource,
        connections::{ClientConfig, RuntimeSnapshot, provider::ProviderSnapshot},
        now_epoch,
    },
    cells::{
        Address,
        directory::{
            connections::{Owner, platform::lifecycle::GetRuntime},
            identities::{LookupIdentity, linking::MAX_AUTH_AGE, preparation::Status},
        },
    },
};

fn provider_matches(selected: &ProviderSnapshot, runtime: &RuntimeSnapshot) -> bool {
    selected.connection == runtime.connection
        && selected.owner == runtime.owner
        && selected.client == runtime.evidence.client
        && selected.callback == runtime.evidence.callback
        && selected.secret_version == runtime.evidence.secret_version
        && selected.endpoints == runtime.evidence.endpoints
        && selected.capabilities == runtime.evidence.capabilities
}

pub(in crate::auth) async fn validate_context(
    state: &AuthState,
    link: &LinkContext,
    selected: &ProviderSnapshot,
) -> Result<(), AuthError> {
    state
        .verify_link_parent(&link.parent, &link.initiator)
        .await?;
    state.validate_link_proof(&link.source_fence).await?;
    let (source, target, binding, progress) = tokio::try_join!(
        state.cells.query::<GetRuntime>(
            Address::Directory,
            None,
            link.source_connection.connection
        ),
        state.cells.query::<GetRuntime>(
            Address::Directory,
            None,
            link.target_connection.connection
        ),
        state.cells.query::<LookupIdentity>(
            Address::Directory,
            None,
            link.source.binding.identity.clone()
        ),
        state.cells.query::<Status>(Address::Directory, None, ())
    )?;
    let source = source.output.ok_or(AuthError::Invalid)?;
    let target = target.output.ok_or(AuthError::Invalid)?;
    if ConnectionContext::new(&source)? != link.source_connection
        || ConnectionContext::new(&target)? != link.target_connection
        || binding.output.as_ref() != Some(&link.source.binding)
        || !link.source.binding.active
        || link.source.binding.owner != Owner::Platform
        || link.source.binding.account != link.parent.account
        || source.owner != Owner::Platform
        || target.owner != Owner::Platform
        || !matches!(source.evidence.client, ClientConfig::Oidc { .. })
        || link.source.binding.identity.connection != source.connection
        || link.source.binding.identity.identity.issuer != source.evidence.client.issuer()
        || link.request.source_binding != link.source.binding.id
        || link.request.target_connection != target.connection
        || link.source_fence.account != link.parent.account
        || link.source_fence.connection != source.connection
        || link.source_fence.binding != link.source.binding.id
        || link.source.connection != link.source_connection.snapshot_digest
    {
        return Err(AuthError::Invalid);
    }
    if link.initiator.binding.identity != link.source.binding.identity
        && state
            .cells
            .query::<LookupIdentity>(
                Address::Directory,
                None,
                link.initiator.binding.identity.clone(),
            )
            .await?
            .output
            .as_ref()
            != Some(&link.initiator.binding)
    {
        return Err(AuthError::Invalid);
    }
    let progress = progress.output.ok_or(AuthError::PreparationRequired)?;
    if !progress.complete {
        return Err(AuthError::PreparationRequired);
    }
    state.original_namespace(&progress).await?;
    if progress.completed_digest()? != link.preparation
        || IdentitySource::for_connection(&source, &progress)? != link.source_kind
        || IdentitySource::for_connection(&target, &progress)? != link.target_kind
    {
        return Err(AuthError::Invalid);
    }
    if provisioning(state, &link.source_kind, &link.source.binding.identity).await?
        != link.source_provisioning_revision
    {
        return Err(AuthError::Invalid);
    }
    for runtime in [&source, &target] {
        let callback = state
            .public_url
            .join(&format!(
                "/auth/connections/{}/callback",
                runtime.connection
            ))
            .map_err(AuthError::provider)?;
        if runtime.evidence.callback != callback.as_str() {
            return Err(AuthError::Invalid);
        }
    }
    let now = now_epoch()?;
    if link.requested_at == 0
        || link.requested_at > now.saturating_add(60)
        || now.saturating_sub(link.requested_at) > 600
    {
        return Err(AuthError::Invalid);
    }
    let expected = match &link.progress {
        Progress::Source { target_provider } => {
            if !provider_matches(target_provider, &target) {
                return Err(AuthError::Invalid);
            }
            &source
        }
        Progress::Target {
            auth_time,
            verified_at,
            source_proof,
        } => {
            validate_auth_time(*auth_time, *verified_at, link.requested_at, now)?;
            if *source_proof == [0; 32] {
                return Err(AuthError::Invalid);
            }
            &target
        }
        Progress::Committing {
            input,
            target_provisioning_revision,
            ..
        } => {
            validate_auth_time(
                input.auth_time,
                input.source_verified_at,
                link.requested_at,
                now,
            )?;
            if input.request != link.request.request_id
                || input.initiator != link.initiator
                || input.step_up != link.source
                || input.source_fence != link.source_fence
                || input.target.connection != target.connection
                || input.target_connection != link.target_connection.snapshot_digest
                || input.preparation != link.preparation
                || input.source_requested_at != link.requested_at
                || provisioning(state, &link.target_kind, &input.target).await?
                    != *target_provisioning_revision
            {
                return Err(AuthError::Invalid);
            }
            &target
        }
        Progress::Completed | Progress::Failed { .. } => return Err(AuthError::Invalid),
    };
    if !provider_matches(selected, expected) {
        return Err(AuthError::Invalid);
    }
    Ok(())
}

pub(super) fn validate_auth_time(
    auth_time: u64,
    verified_at: u64,
    requested_at: u64,
    now: u64,
) -> Result<(), AuthError> {
    if auth_time == 0
        || auth_time < requested_at.saturating_sub(60)
        || auth_time > verified_at.saturating_add(60)
        || auth_time > now.saturating_add(60)
        || now.saturating_sub(auth_time) > MAX_AUTH_AGE
        || verified_at == 0
        || verified_at < requested_at.saturating_sub(60)
        || verified_at > now.saturating_add(60)
        || now.saturating_sub(verified_at) > 600
    {
        return Err(AuthError::Invalid);
    }
    Ok(())
}
