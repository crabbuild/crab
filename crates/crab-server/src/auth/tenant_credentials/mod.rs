use crate::{
    app,
    auth::{AuthError, Authentication, now_epoch, tenant_sso},
    cells::{
        Address,
        tenant::{
            self,
            credentials::{self, personal},
            sso::ParentSession,
        },
    },
};
use dto::{ApprovalRequest, Status};
use uuid::Uuid;

pub(in crate::auth) mod admission;
pub(crate) mod dto;
pub(in crate::auth) mod http;
mod storage;

fn native(error: crate::cells::Error) -> AuthError {
    match error {
        crate::cells::Error::AccessDenied => AuthError::TenantAccessDenied,
        error => error.into(),
    }
}
async fn result(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<Option<personal::Summary>, AuthError> {
    if account.is_nil() || tenant.is_nil() || request.is_nil() {
        return Err(AuthError::Invalid);
    }
    Ok(auth
        .state
        .cells
        .query::<personal::GetCredentialAuthorizationResult>(
            Address::Tenant(tenant),
            None,
            personal::ResultQuery {
                actor: account,
                account,
                request,
            },
        )
        .await
        .map_err(native)?
        .output)
}
async fn commit(
    auth: &Authentication,
    mut saved: storage::Pending,
    etag: crab_storage::ETag,
) -> Result<Status, AuthError> {
    if saved.expires_at() <= now_epoch()? {
        return Err(AuthError::AccountChanged);
    }
    admission::validate_creation(auth, &saved.input.candidate).await?;
    if saved.mutation.expires_at_ms <= crate::cells::unix_now_ms()? {
        // Only the transport lease changes. All source, record, SSO, native
        // request and policy pins remain the original persisted approval intent.
        saved.mutation = app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
        storage::renew(auth, &saved, etag).await?;
        admission::validate_creation(auth, &saved.input.candidate).await?;
    }
    #[cfg(test)]
    let fault = auth
        .tenant_credential_commit_fault
        .swap(0, std::sync::atomic::Ordering::SeqCst);
    #[cfg(test)]
    if fault == 1 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    let outcome = auth
        .state
        .cells
        .command::<personal::AuthorizeCredential>(
            Address::Tenant(saved.input.candidate.tenant),
            saved.mutation,
            saved.input.as_ref().clone(),
        )
        .await
        .map_err(native)?
        .output;
    let personal::Outcome::Applied(summary) = outcome else {
        return Err(AuthError::AccountChanged);
    };
    let c = &saved.input.candidate;
    if summary.id != c.authorization
        || summary.request != c.request
        || summary.account != c.parent.account
        || summary.tenant != c.tenant
        || summary.credential != c.credential.credential
        || summary.ceiling != c.ceiling
        || summary.expires_at != c.expires_at
    {
        return Err(AuthError::Invalid);
    }
    #[cfg(test)]
    if fault == 2 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    Ok(Status::Recorded {
        authorization: summary,
    })
}

async fn begin(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    input: ApprovalRequest,
) -> Result<Status, AuthError> {
    if input.request_id.is_nil() || !crate::catalog::identity::valid_reason(&input.reason) {
        return Err(AuthError::Invalid);
    }
    auth.state.verify_tenant_parent(tenant, parent).await?;
    if let Some((saved, etag)) =
        storage::read(auth, parent.account, tenant, input.request_id).await?
    {
        if saved.input.candidate.parent != *parent || saved.request() != input {
            return Err(AuthError::AccountChanged);
        }
        return commit(auth, saved, etag).await;
    }
    if result(auth, parent.account, tenant, input.request_id)
        .await?
        .is_some()
    {
        return Err(AuthError::AccountChanged);
    }
    let capture = auth
        .credential_capture(parent.account, input.credential)
        .await?
        .ok_or(AuthError::Invalid)?;
    let sso = tenant_sso::current_authorization(auth, tenant, parent)
        .await?
        .ok_or(AuthError::AccountChanged)?
        .authorization;
    if !tenant_sso::check_authorization(auth, tenant, parent, &sso).await? {
        return Err(AuthError::AccountChanged);
    }
    let candidate = auth
        .state
        .cells
        .query::<credentials::GetCredentialCandidate>(
            Address::Tenant(tenant),
            None,
            credentials::CandidateInput {
                actor: parent.account,
                request: input.request_id,
                authorization: Uuid::now_v7(),
                parent: parent.clone(),
                sso,
                credential: capture,
                ceiling: input.ceiling,
                expires_at: input.expires_at,
            },
        )
        .await
        .map_err(native)?
        .output
        .ok_or(AuthError::AccountChanged)?;
    admission::validate_creation(auth, &candidate).await?;
    let saved = storage::Pending {
        format: 1,
        input: Box::new(personal::AuthorizeInput {
            actor: parent.account,
            candidate,
            reason: input.reason.clone(),
        }),
        mutation: app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?,
    };
    match storage::create(auth, &saved).await {
        Ok(()) => {}
        Err(AuthError::Storage(crab_storage::StorageError::StateConflict { .. })) => {}
        Err(error) => return Err(error),
    }
    // A concurrent retry may have reserved the locator first. Read that exact
    // winner and compare semantics; never publish a newly captured alternative.
    let (saved, etag) = storage::read(auth, parent.account, tenant, input.request_id)
        .await?
        .ok_or(AuthError::Invalid)?;
    if saved.input.candidate.parent != *parent || saved.request() != input {
        return Err(AuthError::AccountChanged);
    }
    commit(auth, saved, etag).await
}
async fn status(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<Status, AuthError> {
    // Historical own-account results survive the issuing parent. They never
    // grant use, renew an envelope or adopt the caller's current SSO proof.
    if let Some(authorization) = result(auth, account, tenant, request).await? {
        return Ok(Status::Recorded { authorization });
    }
    let Some((saved, _)) = storage::read(auth, account, tenant, request).await? else {
        return Ok(Status::NotFound);
    };
    Ok(if saved.expires_at() <= now_epoch()? {
        Status::Expired
    } else {
        Status::Committing {
            expires_at: saved.expires_at(),
        }
    })
}
async fn resume(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    request: Uuid,
) -> Result<Status, AuthError> {
    let Some((saved, etag)) = storage::read(auth, parent.account, tenant, request).await? else {
        return status(auth, parent.account, tenant, request).await;
    };
    if saved.input.candidate.parent != *parent {
        return Err(AuthError::AccountChanged);
    }
    commit(auth, saved, etag).await
}
async fn revoke(
    auth: &Authentication,
    tenant: Uuid,
    parent: &ParentSession,
    authorization: Uuid,
    input: dto::RevokeRequest,
) -> Result<dto::Revoked, AuthError> {
    if !crate::catalog::identity::valid_reason(&input.reason) || authorization.is_nil() {
        return Err(AuthError::Invalid);
    }
    auth.state.verify_tenant_parent(tenant, parent).await?;
    let owned = result(auth, parent.account, tenant, input.request_id)
        .await?
        .ok_or(AuthError::Invalid)?;
    if owned.id != authorization {
        return Err(AuthError::Invalid);
    }
    // The native private endpoint also permits admins. Own immutable request
    // lookup above prevents that power from broadening public self-removal.
    let output = auth
        .state
        .cells
        .command::<personal::RevokeCredentialAuthorization>(
            Address::Tenant(tenant),
            app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?,
            personal::RevokeInput {
                actor: parent.account,
                authorization,
                expected_version: input.revocation_revision,
                reason: input.reason,
            },
        )
        .await
        .map_err(native)?
        .output;
    let tenant::Change::Applied(value) = output else {
        return Err(AuthError::AccountChanged);
    };
    if value.authorization != authorization {
        return Err(AuthError::Invalid);
    }
    Ok(dto::Revoked {
        authorization,
        revocation_revision: value.revision,
        revoked: value.revoked,
    })
}
#[cfg(test)]
mod tests;
