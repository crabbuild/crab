use super::{
    context::{self, LinkContext, Progress},
    dto::LinkFailure,
    requests, storage, validation,
};
use crate::{
    app,
    auth::{
        AuthError, Authentication, Flow, FlowPhase, FlowPurpose, OAuthState, StoredFlow,
        connections::provider, now_epoch,
    },
    cells::directory::identities::{self, linking},
    server::Server,
};
use axum::{
    http::header,
    response::{IntoResponse, Redirect, Response},
};
use openidconnect::{Nonce, PkceCodeChallenge};
use std::time::Duration;

fn return_to_account(auth: &Authentication, request: uuid::Uuid) -> Result<Response, AuthError> {
    Ok((
        [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
        Redirect::to(&requests::account_url(request)),
    )
        .into_response())
}
async fn current(
    auth: &Authentication,
    state: &OAuthState,
    expected: &LinkContext,
) -> Result<(StoredFlow, crab_storage::ETag), AuthError> {
    let (record, etag) = storage::read(auth, state.key())
        .await?
        .ok_or(AuthError::Invalid)?;
    if record.state != *state
        || record.phase != FlowPhase::Consumed
        || storage::link(&record)? != expected
    {
        return Err(AuthError::Invalid);
    }
    Ok((record, etag))
}
async fn failed(
    auth: &Authentication,
    state: &OAuthState,
    expected: &LinkContext,
    reason: LinkFailure,
) -> Result<Response, AuthError> {
    let (mut record, etag) = current(auth, state, expected).await?;
    let mut link = expected.clone();
    link.progress = Progress::Failed { reason };
    record.purpose = FlowPurpose::LinkIdentity(Box::new(link));
    record.phase = FlowPhase::LinkFailed;
    storage::replace(auth, state, record, etag).await?;
    return_to_account(auth, expected.request.request_id)
}

pub(in crate::auth) async fn finish_callback(
    server: &Server,
    state: &OAuthState,
    flow: Flow,
    code: Option<&str>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let FlowPurpose::LinkIdentity(link) = flow.purpose else {
        return Err(AuthError::Invalid);
    };
    let link = *link;
    let Some(code) = code else {
        return failed(auth, state, &link, LinkFailure::VerificationFailed).await;
    };
    let selected =
        match provider::resume_test(&flow.provider, &auth.config.public_url, &auth.cursor_key())
            .await
        {
            Ok(selected) => selected,
            Err(AuthError::Invalid | AuthError::Disabled) => {
                return failed(auth, state, &link, LinkFailure::AccountChanged).await;
            }
            Err(error) => return Err(error),
        };
    let verified = match selected
        .finish_identity_proof(code, &flow.nonce, flow.verifier)
        .await
    {
        Ok(verified) => verified,
        Err(AuthError::Invalid | AuthError::Verification(_)) => {
            return failed(auth, state, &link, LinkFailure::VerificationFailed).await;
        }
        Err(error) => return Err(error),
    };
    match validation::validate_context(&auth.state, &link, &flow.provider).await {
        Ok(()) => {}
        Err(
            AuthError::Invalid
            | AuthError::Disabled
            | AuthError::Suspended
            | AuthError::AccountChanged,
        ) => return failed(auth, state, &link, LinkFailure::AccountChanged).await,
        Err(error) => return Err(error),
    }
    match &link.progress {
        Progress::Source { target_provider } => {
            let Some(auth_time) = verified.auth_time else {
                return failed(auth, state, &link, LinkFailure::OidcAuthenticationRequired).await;
            };
            if verified.identity.issuer != link.source.binding.identity.identity.issuer
                || verified.identity.subject != link.source.binding.identity.identity.subject
                || validation::validate_auth_time(
                    auth_time,
                    verified.verified_at,
                    link.requested_at,
                    now_epoch()?,
                )
                .is_err()
            {
                return failed(auth, state, &link, LinkFailure::VerificationFailed).await;
            }
            let target = match provider::resume_test(
                target_provider,
                &auth.config.public_url,
                &auth.cursor_key(),
            )
            .await
            {
                Ok(target) => target,
                Err(AuthError::Invalid | AuthError::Disabled) => {
                    return failed(auth, state, &link, LinkFailure::AccountChanged).await;
                }
                Err(error) => return Err(error),
            };
            let next_state = state.renew();
            let nonce = Nonce::new_random();
            let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
            let destination =
                target.begin_identity_proof(&next_state.csrf_token(), &nonce, &challenge)?;
            let (mut record, etag) = current(auth, state, &link).await?;
            let mut target_link = link.clone();
            let source_proof = blake3::derive_key(
                "crab active oidc account proof v1",
                &serde_json::to_vec(&(
                    &link.parent,
                    &link.source,
                    &link.source_connection,
                    &link.source_fence,
                    selected.snapshot(),
                    auth_time,
                    verified.verified_at,
                    &verified.identity,
                ))?,
            );
            target_link.progress = Progress::Target {
                auth_time,
                verified_at: verified.verified_at,
                source_proof,
            };
            validation::validate_context(&auth.state, &target_link, target_provider).await?;
            record.state = next_state.clone();
            record.provider = target_provider.as_ref().clone();
            record.purpose = FlowPurpose::LinkIdentity(Box::new(target_link));
            record.phase = FlowPhase::AwaitingProvider;
            record.nonce = nonce.secret().clone();
            record.verifier = verifier.secret().clone();
            record.expires_at = record
                .expires_at
                .min(auth_time.saturating_add(linking::MAX_AUTH_AGE));
            let remaining = record
                .expires_at
                .checked_sub(now_epoch()?)
                .filter(|value| *value > 0)
                .ok_or(AuthError::Invalid)?;
            storage::replace(auth, state, record, etag).await?;
            Ok((
                [(
                    header::SET_COOKIE,
                    auth.cookie(true, next_state.secret(), Duration::from_secs(remaining))?,
                )],
                Redirect::to(destination.as_str()),
            )
                .into_response())
        }
        Progress::Target {
            auth_time,
            verified_at,
            source_proof,
        } => {
            let target = identities::Identity {
                connection: link.target_connection.connection,
                identity: crate::cells::directory::IdentityKey {
                    issuer: verified.identity.issuer.clone(),
                    subject: verified.identity.subject.clone(),
                },
            };
            let target_revision =
                match context::provisioning(&auth.state, &link.target_kind, &target).await {
                    Ok(revision) => revision,
                    Err(AuthError::Suspended | AuthError::Invalid) => {
                        return failed(auth, state, &link, LinkFailure::VerificationFailed).await;
                    }
                    Err(error) => return Err(error),
                };
            let proof = blake3::derive_key(
                "crab verified public identity link proof v1",
                &serde_json::to_vec(&(
                    &link.request,
                    &link.parent,
                    &link.source,
                    source_proof,
                    &link.source_fence,
                    auth_time,
                    verified_at,
                    &verified.identity,
                    verified.verified_at,
                ))?,
            );
            let input = linking::Input {
                request: link.request.request_id,
                initiator: link.initiator.clone(),
                step_up: link.source.clone(),
                target,
                target_connection: link.target_connection.snapshot_digest,
                preparation: link.preparation,
                auth_time: *auth_time,
                source_requested_at: link.requested_at,
                source_fence: link.source_fence.clone(),
                source_verified_at: *verified_at,
                target_verified_at: verified.verified_at,
                proof,
            };
            let mutation =
                app::mutation_identity().map_err(|error| AuthError::Authority(Box::new(error)))?;
            let (mut record, etag) = current(auth, state, &link).await?;
            let mut committing = link.clone();
            committing.progress = Progress::Committing {
                mutation,
                input: Box::new(input),
                target_provisioning_revision: target_revision,
            };
            validation::validate_context(&auth.state, &committing, &record.provider).await?;
            record.purpose = FlowPurpose::LinkIdentity(Box::new(committing));
            record.phase = FlowPhase::LinkCommitting;
            // Recovery keeps this exact native transport identity. Its retry
            // lease can expire before the provider proof; never offer fresh pins.
            record.expires_at = record
                .expires_at
                .min(u64::try_from(mutation.expires_at_ms).map_err(|_| AuthError::Invalid)? / 1000);
            // Durable exact input precedes the native side effect. Recovery may
            // repeat this intent, never the consumed provider code or newer pins.
            storage::replace(auth, state, record, etag).await?;
            let (record, etag) = storage::read(auth, state.key())
                .await?
                .ok_or(AuthError::Invalid)?;
            match requests::commit(auth, record, etag).await {
                Ok(()) => {}
                // The request remains visibly committing; the account page reads
                // the actual receipt or retries the exact durable native intent.
                Err(
                    AuthError::NativeAuthority(
                        crate::cells::Error::Pending { .. } | crate::cells::Error::Unavailable,
                    )
                    | AuthError::Storage(_),
                ) => {}
                Err(error) => return Err(error),
            }
            return_to_account(auth, link.request.request_id)
        }
        _ => Err(AuthError::Invalid),
    }
}
