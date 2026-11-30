use crate::cells::directory::connections::Owner;
use crate::{
    auth::{AuthError, Authentication, Principal, tenant_sso},
    cells::{
        Address,
        tenant::credentials::{
            self, CredentialCandidate,
            personal::{self, Reference},
        },
    },
};
use uuid::Uuid;

async fn registered(
    auth: &Authentication,
    tenant: Uuid,
    reference: &Reference,
) -> Result<bool, AuthError> {
    match auth
        .state
        .verify_oidc_application(
            reference.application,
            reference.binding.identity.connection,
            Owner::Tenant { tenant },
        )
        .await
    {
        Ok(()) => Ok(true),
        Err(AuthError::Disabled) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(in crate::auth) async fn current(
    auth: &Authentication,
    tenant: Uuid,
    principal: &Principal,
) -> Result<Option<Reference>, AuthError> {
    let capture = match auth.verified_credential_capture(principal).await {
        Ok(capture) => capture,
        Err(AuthError::Invalid | AuthError::AccountChanged) => return Ok(None),
        Err(error) => return Err(error),
    };
    let reference = auth
        .state
        .cells
        .query::<personal::GetCredentialAuthorization>(
            Address::Tenant(tenant),
            None,
            personal::UseInput {
                actor: capture.account,
                credential: capture.clone(),
            },
        )
        .await?
        .output;
    if let Some(reference) = &reference {
        match tenant_sso::validate_binding(&auth.state, tenant, capture.account, &reference.binding)
            .await
        {
            Ok(()) => {}
            Err(AuthError::Invalid | AuthError::AccountChanged) => return Ok(None),
            Err(error) => return Err(error),
        }
        if !registered(auth, tenant, reference).await? {
            return Ok(None);
        }
    }
    Ok(reference)
}

pub(in crate::auth) async fn check(
    auth: &Authentication,
    tenant: Uuid,
    principal: &Principal,
    admitted: &Reference,
) -> Result<bool, AuthError> {
    let capture = match auth.verified_credential_capture(principal).await {
        Ok(capture) => capture,
        Err(AuthError::Invalid | AuthError::AccountChanged) => return Ok(false),
        Err(error) => return Err(error),
    };
    let current = auth
        .state
        .cells
        .query::<personal::CheckCredentialAuthorization>(
            Address::Tenant(tenant),
            None,
            personal::ExactCheck {
                actor: capture.account,
                credential: capture.clone(),
                authorization: admitted.authorization,
            },
        )
        .await?
        .output;
    if current.as_ref() != Some(admitted) {
        return Ok(false);
    }
    match tenant_sso::validate_binding(&auth.state, tenant, capture.account, &admitted.binding)
        .await
    {
        Ok(()) => registered(auth, tenant, admitted).await,
        Err(AuthError::Invalid | AuthError::AccountChanged) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(in crate::auth) async fn validate_creation(
    auth: &Authentication,
    candidate: &CredentialCandidate,
) -> Result<(), AuthError> {
    candidate.validate_shape()?;
    tokio::try_join!(
        auth.state
            .verify_tenant_parent(candidate.tenant, &candidate.parent),
        auth.refresh_credential_capture(&candidate.credential),
    )?;
    if !tenant_sso::check_authorization(auth, candidate.tenant, &candidate.parent, &candidate.sso)
        .await?
    {
        return Err(AuthError::AccountChanged);
    }
    // This read keeps the original clock and owner pins. Querying a new
    // candidate here would silently reapprove a stale pending command.
    if !auth
        .state
        .cells
        .query::<credentials::ValidateCredentialCandidate>(
            Address::Tenant(candidate.tenant),
            None,
            credentials::CandidateCheck {
                actor: candidate.credential.account,
                candidate: candidate.clone(),
            },
        )
        .await?
        .output
    {
        return Err(AuthError::AccountChanged);
    }
    Ok(())
}
