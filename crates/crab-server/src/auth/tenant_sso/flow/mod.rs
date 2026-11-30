use super::{
    dto::{FlowStarted, FlowStatus},
    validate_context,
};
use crate::{
    app,
    auth::{
        AuthError, Authentication, FLOW_LIFETIME, Flow, FlowPhase, FlowPurpose, StoredFlow,
        connections::provider, now_epoch,
    },
    cells::{
        Address, MutationIdentity,
        tenant::sso::{
            ParentSession, SsoCandidate,
            authorizations::{self, AuthorizeSessionInput},
        },
    },
};
use axum::http::HeaderValue;
use openidconnect::{Nonce, PkceCodeChallenge, PkceCodeVerifier};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod callback;
mod storage;
pub(in crate::auth) use callback::finish_callback;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::auth) enum Progress {
    Provider,
    Committing {
        mutation: MutationIdentity,
        input: Box<AuthorizeSessionInput>,
    },
    Completed,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Context {
    pub(in crate::auth) candidate: SsoCandidate,
    pub(in crate::auth) progress: Progress,
}

fn recorded(value: authorizations::AuthorizationSummary) -> FlowStatus {
    FlowStatus::Recorded {
        authorization: value.id,
        revision: value.revision,
        revocation_revision: value.revocation_revision,
        expires_at: value.expires_at,
        revoked: value.revoked,
        current: value.current,
    }
}

async fn result(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<Option<FlowStatus>, AuthError> {
    if account.is_nil() || tenant.is_nil() || request.is_nil() {
        return Err(AuthError::Invalid);
    }
    Ok(auth
        .state
        .cells
        .query::<authorizations::GetAuthorizationResult>(
            Address::Tenant(tenant),
            None,
            authorizations::ResultQuery {
                actor: account,
                account,
                request,
            },
        )
        .await?
        .output
        .map(recorded))
}

pub(super) async fn begin(
    auth: &Authentication,
    candidate: SsoCandidate,
) -> Result<(FlowStarted, HeaderValue), AuthError> {
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let state = storage::state(
        auth,
        candidate.parent.account,
        candidate.tenant,
        candidate.request,
    )?;
    let key = state.key();
    if let Some((saved, _)) = storage::read(auth, key).await? {
        let original = storage::context(&saved)?;
        if saved.phase != FlowPhase::AwaitingProvider
            || original.progress != Progress::Provider
            || saved.expires_at <= now_epoch()?
            || original.candidate.parent != candidate.parent
            || original.candidate.binding.id != candidate.binding.id
        {
            return Err(AuthError::AccountChanged);
        }
        // Retry the original browser handoff, never its newly captured clock,
        // authorization UUID or policy pins. Callback consumption stays one-use.
        validate_context(&auth.state, &original.candidate, &saved.provider).await?;
        let selected = provider::resume_tenant_sso(
            &saved.provider,
            &original.candidate,
            &auth.config.public_url,
            &auth.cursor_key(),
        )
        .await?;
        let verifier = PkceCodeVerifier::new(saved.verifier.clone());
        let challenge = PkceCodeChallenge::from_code_verifier_sha256(&verifier);
        let destination = selected.begin(
            &saved.state.csrf_token(),
            &Nonce::new(saved.nonce.clone()),
            &challenge,
        )?;
        validate_context(&auth.state, &original.candidate, &saved.provider).await?;
        let remaining = saved
            .expires_at
            .checked_sub(now_epoch()?)
            .filter(|v| *v > 0)
            .ok_or(AuthError::Invalid)?;
        let cookie = auth.cookie(
            true,
            saved.state.secret(),
            std::time::Duration::from_secs(remaining),
        )?;
        return Ok((
            FlowStarted {
                request_id: candidate.request,
                authorization_url: destination.to_string(),
                expires_at: saved.expires_at,
            },
            cookie,
        ));
    }
    if result(
        auth,
        candidate.parent.account,
        candidate.tenant,
        candidate.request,
    )
    .await?
    .is_some()
    {
        return Err(AuthError::AccountChanged);
    }
    let selected =
        provider::resolve_tenant_sso(&candidate, &auth.config.public_url, &auth.cursor_key())
            .await?;
    let nonce = Nonce::new_random();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let destination = selected.begin(&state.csrf_token(), &nonce, &challenge)?;
    let expires_at = now_epoch()?
        .checked_add(FLOW_LIFETIME.as_secs())
        .ok_or(AuthError::Invalid)?
        .min(candidate.parent.expires_at);
    let request_id = candidate.request;
    let flow = Flow {
        provider: selected.snapshot().clone(),
        purpose: FlowPurpose::TenantSso(Box::new(Context {
            candidate,
            progress: Progress::Provider,
        })),
        nonce,
        verifier,
        expires_at,
    };
    // Fresh owner checks occur again in store_flow after provider IO. A raced
    // disable, binding change or parent logout cannot publish an admitted flow.
    auth.store_flow(&state, flow).await?;
    let cookie = auth.cookie(true, state.secret(), FLOW_LIFETIME)?;
    Ok((
        FlowStarted {
            request_id,
            authorization_url: destination.to_string(),
            expires_at,
        },
        cookie,
    ))
}

pub(super) async fn status(
    auth: &Authentication,
    account: Uuid,
    tenant: Uuid,
    request: Uuid,
) -> Result<FlowStatus, AuthError> {
    // The native own-account receipt is historical fact, independent of the
    // old parent/proof lifetime. Reading it never resumes a mutation.
    if let Some(value) = result(auth, account, tenant, request).await? {
        return Ok(value);
    }
    let key = storage::state(auth, account, tenant, request)?.key();
    let Some((record, _)) = storage::read(auth, key).await? else {
        return Ok(FlowStatus::NotFound);
    };
    if record.expires_at <= now_epoch()? {
        return Ok(FlowStatus::Expired);
    }
    Ok(
        match (&record.phase, &storage::context(&record)?.progress) {
            (FlowPhase::AwaitingProvider, Progress::Provider) => FlowStatus::AwaitingProvider {
                expires_at: record.expires_at,
            },
            (FlowPhase::Consumed, Progress::Provider) => FlowStatus::Verifying {
                expires_at: record.expires_at,
            },
            (FlowPhase::SsoCommitting, Progress::Committing { .. }) => FlowStatus::Committing {
                expires_at: record.expires_at,
            },
            (FlowPhase::SsoFailed, Progress::Failed) => FlowStatus::Failed,
            _ => return Err(AuthError::Invalid),
        },
    )
}

pub(super) async fn resume(
    auth: &Authentication,
    parent: &ParentSession,
    tenant: Uuid,
    request: Uuid,
) -> Result<FlowStatus, AuthError> {
    let key = storage::state(auth, parent.account, tenant, request)?.key();
    let Some((record, etag)) = storage::read(auth, key).await? else {
        return Ok(FlowStatus::NotFound);
    };
    if &storage::context(&record)?.candidate.parent != parent {
        return Err(AuthError::AccountChanged);
    }
    if record.expires_at <= now_epoch()? {
        return status(auth, parent.account, tenant, request).await;
    }
    if record.phase == FlowPhase::SsoCompleted {
        return status(auth, parent.account, tenant, request).await;
    }
    commit(auth, record, etag).await?;
    status(auth, parent.account, tenant, request).await
}

async fn commit(
    auth: &Authentication,
    mut record: StoredFlow,
    mut etag: crab_storage::ETag,
) -> Result<(), AuthError> {
    if record.phase != FlowPhase::SsoCommitting || record.expires_at <= now_epoch()? {
        return Err(AuthError::Invalid);
    }
    let context = storage::context(&record)?.clone();
    validate_context(&auth.state, &context.candidate, &record.provider).await?;
    let Progress::Committing {
        mut mutation,
        input,
    } = context.progress
    else {
        return Err(AuthError::Invalid);
    };
    if input.candidate != context.candidate || input.actor != context.candidate.parent.account {
        return Err(AuthError::Invalid);
    }
    provider::validate_accepted_proof(
        &input.candidate,
        &record.provider,
        &input.evidence,
        &input.proof,
        &auth.cursor_key(),
    )?;
    let now_ms = crate::cells::unix_now_ms()?;
    if mutation.expires_at_ms <= now_ms {
        // Only the transport lease renews. Native request, proof and all owner
        // pins stay immutable; its domain receipt converges uncertain retries.
        mutation = app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
        record.purpose = FlowPurpose::TenantSso(Box::new(Context {
            candidate: context.candidate.clone(),
            progress: Progress::Committing {
                mutation,
                input: input.clone(),
            },
        }));
        storage::replace(auth, &record, etag).await?;
        let (saved, current_etag) = storage::read(auth, record.state.key())
            .await?
            .ok_or(AuthError::Invalid)?;
        if saved.state != record.state
            || saved.purpose != record.purpose
            || saved.phase != record.phase
        {
            return Err(AuthError::AccountChanged);
        }
        record = saved;
        etag = current_etag;
        validate_context(&auth.state, &context.candidate, &record.provider).await?;
        provider::validate_accepted_proof(
            &input.candidate,
            &record.provider,
            &input.evidence,
            &input.proof,
            &auth.cursor_key(),
        )?;
    }
    #[cfg(test)]
    let fault = auth
        .tenant_sso_commit_fault
        .swap(0, std::sync::atomic::Ordering::SeqCst);
    #[cfg(test)]
    if fault == 1 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    let outcome = auth
        .state
        .cells
        .command::<authorizations::AuthorizeSession>(
            Address::Tenant(context.candidate.tenant),
            mutation,
            input.as_ref().clone(),
        )
        .await
        .map_err(super::native_error)?
        .output;
    let authorizations::Outcome::Applied(summary) = outcome else {
        return Err(AuthError::AccountChanged);
    };
    if summary.id != context.candidate.authorization
        || summary.request != context.candidate.request
        || summary.account != context.candidate.parent.account
        || summary.tenant != context.candidate.tenant
    {
        return Err(AuthError::Invalid);
    }
    #[cfg(test)]
    if fault == 2 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    record.purpose = FlowPurpose::TenantSso(Box::new(Context {
        candidate: context.candidate,
        progress: Progress::Completed,
    }));
    record.phase = FlowPhase::SsoCompleted;
    storage::replace(auth, &record, etag).await
}
