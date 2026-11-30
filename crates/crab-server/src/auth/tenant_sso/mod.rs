use crate::cells::directory::connections::oidc_applications::Application;
mod approval;
pub(crate) mod dto;
pub(in crate::auth) mod flow;
pub(in crate::auth) mod http;
pub(in crate::auth) mod logout;

use crate::{
    auth::{
        AuthError, AuthState, Authentication, Principal,
        account_credentials::manager,
        connections::provider::{self, ProviderSnapshot},
    },
    cells::{
        Address,
        directory::{
            connections::{GetConnectionOwner, Owner},
            identities::{self, Binding},
        },
        tenant::{
            self,
            connections::runtime,
            sso::{
                self, ParentSession, SsoCandidate,
                authorizations::{self, AuthorizationReference, CurrentAuthorization},
            },
        },
    },
    server::Server,
};
use uuid::Uuid;

fn native_error(error: crate::cells::Error) -> AuthError {
    // A definitive Tenant refusal is not an authority outage. Other failures
    // retain their source and unavailable response instead of suggesting denial.
    match error {
        crate::cells::Error::AccessDenied => AuthError::TenantAccessDenied,
        error => error.into(),
    }
}

pub(in crate::auth) async fn capture(
    server: &Server,
    principal: &Principal,
    tenant: Uuid,
) -> Result<ParentSession, AuthError> {
    let (_, issuer) = manager(server, principal).await?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    crate::auth::state::capture_parent(tenant, session, issuer.revisions())
}

async fn binding(
    state: &AuthState,
    tenant: Uuid,
    account: Uuid,
    id: Uuid,
) -> Result<Binding, AuthError> {
    if tenant.is_nil() || account.is_nil() || id.is_nil() {
        return Err(AuthError::Invalid);
    }
    let binding = state
        .cells
        .query::<identities::GetBinding>(Address::Directory, None, id)
        .await?
        .output
        .ok_or(AuthError::Invalid)?;
    if binding.account != account || !binding.active || binding.owner != (Owner::Tenant { tenant })
    {
        return Err(AuthError::Invalid);
    }
    let (indexed, owner) = tokio::try_join!(
        state.cells.query::<identities::LookupIdentity>(
            Address::Directory,
            None,
            binding.identity.clone(),
        ),
        state.cells.query::<GetConnectionOwner>(
            Address::Directory,
            None,
            binding.identity.connection,
        ),
    )?;
    if indexed.output.as_ref() != Some(&binding) || owner.output != Some(Owner::Tenant { tenant }) {
        return Err(AuthError::AccountChanged);
    }
    Ok(binding)
}

pub(in crate::auth) async fn validate_binding(
    state: &AuthState,
    tenant: Uuid,
    account: Uuid,
    captured: &Binding,
) -> Result<(), AuthError> {
    if binding(state, tenant, account, captured.id).await? != *captured {
        return Err(AuthError::AccountChanged);
    }
    Ok(())
}

pub(in crate::auth) async fn candidate(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    request: Uuid,
    binding_id: Uuid,
) -> Result<SsoCandidate, AuthError> {
    if request.is_nil() {
        return Err(AuthError::Invalid);
    }
    auth.state.verify_tenant_parent(tenant, parent).await?;
    let binding = binding(&auth.state, tenant, parent.account, binding_id).await?;
    let captured = auth
        .state
        .cells
        .query::<sso::GetSsoCandidate>(
            Address::Tenant(tenant),
            None,
            sso::CandidateInput {
                actor: parent.account,
                request,
                authorization: Uuid::now_v7(),
                connection: binding.identity.connection,
                parent: parent.clone(),
                binding,
            },
        )
        .await
        .map_err(native_error)?
        .output
        .ok_or(AuthError::Disabled)?;
    // The independent owners are not one transaction. Recheck their exact
    // captures after the native selection; never rebase a pending candidate.
    validate_candidate(&auth.state, &captured).await?;
    Ok(captured)
}

pub(in crate::auth) async fn validate_candidate(
    state: &AuthState,
    candidate: &SsoCandidate,
) -> Result<(), AuthError> {
    candidate.validate_shape()?;
    let application = Application::from_client(&candidate.runtime.evidence.client)?
        .ok_or(AuthError::Invalid)?
        .key()?;
    tokio::try_join!(
        state.verify_oidc_application(
            application,
            candidate.runtime.connection,
            Owner::Tenant {
                tenant: candidate.tenant
            }
        ),
        state.verify_tenant_parent(candidate.tenant, &candidate.parent),
        validate_binding(
            state,
            candidate.tenant,
            candidate.parent.account,
            &candidate.binding
        ),
    )?;
    if !state
        .cells
        .query::<sso::ValidateCandidate>(
            Address::Tenant(candidate.tenant),
            None,
            sso::CandidateCheck {
                actor: candidate.parent.account,
                candidate: candidate.clone(),
            },
        )
        .await
        .map_err(native_error)?
        .output
    {
        return Err(AuthError::AccountChanged);
    }
    Ok(())
}

pub(in crate::auth) async fn validate_context(
    state: &AuthState,
    candidate: &SsoCandidate,
    selected: &ProviderSnapshot,
) -> Result<(), AuthError> {
    provider::validate_tenant_sso_snapshot(candidate, selected)?;
    validate_candidate(state, candidate).await
}

pub(in crate::auth) async fn choices(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    after: Option<Uuid>,
) -> Result<dto::ConnectionChoices, AuthError> {
    if after.is_some_and(|id| id.is_nil()) {
        return Err(AuthError::Invalid);
    }
    auth.state.verify_tenant_parent(tenant, parent).await?;
    let allowed = auth
        .state
        .cells
        .query::<sso::ListSsoConnections>(
            Address::Tenant(tenant),
            None,
            tenant::Caller {
                actor: parent.account,
            },
        )
        .await
        .map_err(native_error)?
        .output;
    let page = auth
        .state
        .cells
        .query::<identities::ListAccountBindings>(
            Address::Directory,
            None,
            identities::AccountQuery {
                account: parent.account,
                after,
            },
        )
        .await?
        .output;
    let mut items = Vec::new();
    for binding in page.items {
        if !binding.active || binding.owner != (Owner::Tenant { tenant }) {
            continue;
        }
        let Some(choice) = allowed
            .iter()
            .find(|choice| choice.connection == binding.identity.connection)
        else {
            continue;
        };
        let runtime = auth
            .state
            .cells
            .query::<runtime::GetRuntime>(Address::Tenant(tenant), None, choice.connection)
            .await
            .map_err(native_error)?
            .output;
        let Some(runtime) = runtime else { continue };
        if runtime.owner != (Owner::Tenant { tenant })
            || runtime.evidence.client.issuer() != binding.identity.identity.issuer
        {
            continue;
        }
        validate_binding(&auth.state, tenant, parent.account, &binding).await?;
        let application = Application::from_client(&runtime.evidence.client)?
            .ok_or(AuthError::Invalid)?
            .key()?;
        match auth
            .state
            .verify_oidc_application(application, runtime.connection, Owner::Tenant { tenant })
            .await
        {
            Ok(()) => {}
            Err(AuthError::Disabled) => continue,
            Err(error) => return Err(error),
        }
        items.push(dto::ConnectionChoice {
            id: binding.id,
            connection: choice.connection,
            name: choice.name.clone(),
            protocol: choice.protocol,
        });
    }
    // Cursor belongs to scanned bindings, not the filtered choices: an empty
    // page must still reach a usable Tenant binding on the next page.
    Ok(dto::ConnectionChoices {
        items,
        next: page.next,
    })
}

pub(in crate::auth) async fn current_authorization(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
) -> Result<Option<CurrentAuthorization>, AuthError> {
    auth.state.verify_tenant_parent(tenant, parent).await?;
    let selected = auth
        .state
        .cells
        .query::<authorizations::GetSessionAuthorization>(
            Address::Tenant(tenant),
            None,
            authorizations::SessionKey {
                actor: parent.account,
                parent: parent.clone(),
            },
        )
        .await
        .map_err(native_error)?
        .output;
    if let Some(current) = &selected {
        let reference = &current.authorization;
        validate_binding(&auth.state, tenant, parent.account, &reference.binding).await?;
        match auth
            .state
            .verify_oidc_application(
                reference.application,
                reference.binding.identity.connection,
                Owner::Tenant { tenant },
            )
            .await
        {
            Ok(()) => {}
            Err(AuthError::Disabled) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(selected)
}

pub(in crate::auth) async fn check_authorization(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    reference: &AuthorizationReference,
) -> Result<bool, AuthError> {
    auth.state.verify_tenant_parent(tenant, parent).await?;
    validate_binding(&auth.state, tenant, parent.account, &reference.binding).await?;
    match auth
        .state
        .verify_oidc_application(
            reference.application,
            reference.binding.identity.connection,
            Owner::Tenant { tenant },
        )
        .await
    {
        Ok(()) => {}
        Err(AuthError::Disabled) => return Ok(false),
        Err(error) => return Err(error),
    }
    let result = auth
        .state
        .cells
        .query::<authorizations::CheckSessionAuthorization>(
            Address::Tenant(tenant),
            None,
            authorizations::SessionAuthorization {
                actor: parent.account,
                parent: parent.clone(),
                authorization: reference.authorization,
            },
        )
        .await
        .map_err(native_error)?
        .output;
    // An admitted operation cannot replace this reference with Read19's newer
    // selection. Exact issuance revision and expiry are immutable facts.
    Ok(result
        == authorizations::Decision::Authorized {
            authorization: reference.authorization,
            revision: reference.revision,
            expires_at: reference.expires_at,
            application: reference.application,
        })
}

pub(in crate::auth) async fn revoke(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    request: Uuid,
    authorization: Uuid,
    expected_version: u64,
    reason: String,
) -> Result<authorizations::Revocation, AuthError> {
    if request.is_nil()
        || authorization.is_nil()
        || !crate::catalog::identity::valid_reason(&reason)
    {
        return Err(AuthError::Invalid);
    }
    auth.state.verify_tenant_parent(tenant, parent).await?;
    let own = auth
        .state
        .cells
        .query::<authorizations::GetAuthorizationResult>(
            Address::Tenant(tenant),
            None,
            authorizations::ResultQuery {
                actor: parent.account,
                account: parent.account,
                request,
            },
        )
        .await
        .map_err(native_error)?
        .output
        .ok_or(AuthError::Invalid)?;
    // Native private administrators may remove others' proofs. This public
    // helper first proves the immutable request belongs to this exact account.
    if own.id != authorization {
        return Err(AuthError::Invalid);
    }
    let outcome = auth
        .state
        .cells
        .command::<authorizations::RevokeAuthorization>(
            Address::Tenant(tenant),
            crate::app::mutation_identity()
                .map_err(|error| AuthError::Authority(Box::new(error)))?,
            authorizations::RevokeAuthorizationInput {
                actor: parent.account,
                authorization,
                expected_version,
                reason,
            },
        )
        .await
        .map_err(native_error)?
        .output;
    match outcome {
        tenant::Change::Applied(value) => Ok(value),
        _ => Err(AuthError::AccountChanged),
    }
}

#[cfg(test)]
mod tests;
