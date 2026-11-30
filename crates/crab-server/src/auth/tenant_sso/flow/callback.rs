use super::{Context, Progress, commit, storage, validate_context};
use crate::{
    app,
    auth::{
        AuthError, Authentication, Flow, FlowPhase, FlowPurpose, OAuthState, connections::provider,
        now_epoch,
    },
    cells::tenant::sso::authorizations::AuthorizeSessionInput,
    server::Server,
};
use axum::{
    http::header,
    response::{IntoResponse, Redirect, Response},
};
use std::time::Duration;

fn destination(auth: &Authentication, context: &Context) -> Result<Response, AuthError> {
    // Returning to account settings never replaces the Platform session or
    // claims usable SSO authority. The request endpoint reports the native fact.
    Ok((
        [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
        Redirect::to(&format!(
            "/-/settings/account?tenant={}&tenant_sso={}",
            context.candidate.tenant, context.candidate.request
        )),
    )
        .into_response())
}

async fn failed(
    auth: &Authentication,
    state: &OAuthState,
    expected: &Context,
) -> Result<Response, AuthError> {
    let (mut record, etag) = current(auth, state, expected).await?;
    let context = Context {
        candidate: expected.candidate.clone(),
        progress: Progress::Failed,
    };
    record.purpose = FlowPurpose::TenantSso(Box::new(context.clone()));
    record.phase = FlowPhase::SsoFailed;
    storage::replace(auth, &record, etag).await?;
    destination(auth, &context)
}

async fn current(
    auth: &Authentication,
    state: &OAuthState,
    expected: &Context,
) -> Result<(crate::auth::StoredFlow, crab_storage::ETag), AuthError> {
    let (record, etag) = storage::read(auth, state.key())
        .await?
        .ok_or(AuthError::Invalid)?;
    if record.state != *state
        || record.phase != FlowPhase::Consumed
        || storage::context(&record)? != expected
    {
        return Err(AuthError::AccountChanged);
    }
    Ok((record, etag))
}

pub(in crate::auth) async fn finish_callback(
    server: &Server,
    state: &OAuthState,
    flow: Flow,
    code: Option<&str>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let FlowPurpose::TenantSso(context) = flow.purpose else {
        return Err(AuthError::Invalid);
    };
    if context.progress != Progress::Provider {
        return Err(AuthError::Invalid);
    }
    let Some(code) = code else {
        return failed(auth, state, &context).await;
    };
    // take_flow checked the actual parent cookie before consuming state. These
    // fresh owner reads run before IO and again after the one-use code exchange.
    validate_context(&auth.state, &context.candidate, &flow.provider).await?;
    let selected = provider::resume_tenant_sso(
        &flow.provider,
        &context.candidate,
        &auth.config.public_url,
        &auth.cursor_key(),
    )
    .await?;
    let accepted = match selected.finish(code, &flow.nonce, flow.verifier).await {
        Ok(value) => value,
        Err(AuthError::Invalid | AuthError::Verification(_)) => {
            return failed(auth, state, &context).await;
        }
        Err(error) => return Err(error),
    };
    validate_context(&auth.state, &context.candidate, &flow.provider).await?;
    let input = AuthorizeSessionInput {
        actor: context.candidate.parent.account,
        candidate: context.candidate.clone(),
        evidence: accepted.evidence().clone(),
        proof: accepted.commitment(),
    };
    let mutation = app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
    let (mut record, etag) = current(auth, state, &context).await?;
    let age_expiry = input
        .evidence
        .auth_time
        .checked_add(input.candidate.policy.max_auth_age_secs)
        .ok_or(AuthError::Invalid)?;
    record.expires_at = record
        .expires_at
        .min(input.evidence.expires_at)
        .min(input.candidate.parent.expires_at)
        .min(age_expiry);
    if record.expires_at <= now_epoch()? {
        return Err(AuthError::Invalid);
    }
    record.purpose = FlowPurpose::TenantSso(Box::new(Context {
        candidate: context.candidate.clone(),
        progress: Progress::Committing {
            mutation,
            input: Box::new(input),
        },
    }));
    record.phase = FlowPhase::SsoCommitting;
    // Persist the accepted proof and complete native intent before its first
    // side effect. Recovery never releases this code/nonce for another exchange.
    storage::replace(auth, &record, etag).await?;
    let (saved, etag) = storage::read(auth, state.key())
        .await?
        .ok_or(AuthError::Invalid)?;
    match commit(auth, saved, etag).await {
        Ok(()) => {}
        Err(
            AuthError::NativeAuthority(
                crate::cells::Error::Pending { .. } | crate::cells::Error::Unavailable,
            )
            | AuthError::Storage(_),
        ) => {}
        Err(error) => return Err(error),
    }
    destination(auth, &context)
}
