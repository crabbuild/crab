use super::{
    context::{self, LinkContext, ParentCapture, Progress},
    dto::{LinkFailure, LinkRequest, LinkStarted, LinkStatus},
    storage, validation,
};
use crate::{
    auth::{
        AuthError, Authentication, ConnectionContext, FLOW_LIFETIME, Flow, FlowPhase, FlowPurpose,
        IdentitySource, OAuthState, Principal, Session, StoredFlow,
        account_credentials::manager,
        connections::{ClientConfig, provider},
        now_epoch,
    },
    cells::{
        Address,
        directory::{
            connections::{Owner, platform::lifecycle::GetRuntime},
            identities::{GetBinding, linking, preparation::Status},
        },
    },
    server::Server,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use openidconnect::{Nonce, PkceCodeChallenge, PkceCodeVerifier};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(super) fn account_url(request: Uuid) -> String {
    format!("/-/settings/account?identity_link={request}")
}
fn no_request() -> Response {
    (StatusCode::NOT_FOUND,Json(serde_json::json!({"error":{"code":"link_request_not_found","message":"This linking request is unavailable."}}))).into_response()
}
fn oidc_required() -> Response {
    (StatusCode::FORBIDDEN,Json(serde_json::json!({"error":{"code":"oidc_authentication_required","message":"Linking identities requires recent authentication with an existing OIDC sign-in method. Contact your server administrator for audited account recovery."}}))).into_response()
}

async fn capture(
    auth: &Authentication,
    session: &Session,
    parent: ParentCapture,
    request: LinkRequest,
) -> Result<Option<(LinkContext, provider::ProviderSnapshot)>, AuthError> {
    let source = auth
        .state
        .cells
        .query::<GetBinding>(Address::Directory, None, request.source_binding)
        .await?
        .output
        .ok_or(AuthError::Invalid)?;
    if source.account != parent.account || !source.active || source.owner != Owner::Platform {
        return Err(AuthError::Invalid);
    }
    let (source_runtime, target_runtime, initiator, progress) = tokio::try_join!(
        auth.state
            .cells
            .query::<GetRuntime>(Address::Directory, None, source.identity.connection),
        auth.state
            .cells
            .query::<GetRuntime>(Address::Directory, None, request.target_connection),
        auth.state.cells.query::<GetBinding>(
            Address::Directory,
            None,
            session.context.identity.binding.id
        ),
        auth.state
            .cells
            .query::<Status>(Address::Directory, None, ())
    )?;
    let source_runtime = source_runtime.output.ok_or(AuthError::Disabled)?;
    if !matches!(source_runtime.evidence.client, ClientConfig::Oidc { .. }) {
        return Ok(None);
    }
    if source.identity.identity.issuer != source_runtime.evidence.client.issuer() {
        return Err(AuthError::Invalid);
    }
    let target_runtime = target_runtime.output.ok_or(AuthError::Disabled)?;
    if source_runtime.owner != Owner::Platform || target_runtime.owner != Owner::Platform {
        return Err(AuthError::Invalid);
    }
    let progress = progress.output.ok_or(AuthError::PreparationRequired)?;
    if !progress.complete {
        return Err(AuthError::PreparationRequired);
    }
    auth.state.original_namespace(&progress).await?;
    let source_kind = IdentitySource::for_connection(&source_runtime, &progress)?;
    let target_kind = IdentitySource::for_connection(&target_runtime, &progress)?;
    let revision = context::provisioning(&auth.state, &source_kind, &source.identity).await?;
    let state_key = auth.cursor_key();
    let (source_provider, target_provider) = tokio::try_join!(
        provider::resolve_runtime(&source_runtime, &auth.config.public_url, &state_key),
        provider::resolve_runtime(&target_runtime, &auth.config.public_url, &state_key)
    )?;
    let source_fence = auth.state.begin_link_proof(&source).await?;
    Ok(Some((
        LinkContext {
            request,
            parent,
            initiator: linking::ExistingIdentity {
                binding: initiator.output.ok_or(AuthError::Invalid)?,
                connection: session.context.identity.connection.snapshot_digest,
            },
            source: linking::ExistingIdentity {
                binding: source,
                connection: source_runtime.digest()?,
            },
            source_fence,
            source_connection: ConnectionContext::new(&source_runtime)?,
            source_kind,
            source_provisioning_revision: revision,
            target_connection: ConnectionContext::new(&target_runtime)?,
            target_kind,
            preparation: progress.completed_digest()?,
            requested_at: now_epoch()?,
            progress: Progress::Source {
                target_provider: Box::new(target_provider.snapshot().clone()),
            },
        },
        source_provider.snapshot().clone(),
    )))
}

pub(super) async fn begin(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<LinkRequest>,
) -> Result<Response, AuthError> {
    if request.request_id.is_nil()
        || request.source_binding.is_nil()
        || request.target_connection.is_nil()
    {
        return Err(AuthError::Invalid);
    }
    let (auth, issuer) = manager(&server, &principal).await?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    let parent = ParentCapture::new(session, issuer.revisions())?;
    let state = OAuthState::for_locator(storage::locator(
        auth,
        issuer.account(),
        request.request_id,
    )?);
    if let Some((record, _)) = storage::read(auth, state.key()).await? {
        return started(auth, record, &request, &parent).await;
    }
    if storage::result(auth, issuer.account(), request.request_id)
        .await?
        .is_some()
    {
        return Ok((StatusCode::CONFLICT, Json(serde_json::json!({"error":{"code":"link_request_in_progress","message":"Inspect the original linking result before retrying."},"request_id":request.request_id}))).into_response());
    }
    let Some((link, source_provider)) =
        capture(auth, session, parent.clone(), request.clone()).await?
    else {
        return Ok(oidc_required());
    };
    let (_, verifier) = PkceCodeChallenge::new_random_sha256();
    let flow = Flow {
        provider: source_provider,
        purpose: FlowPurpose::LinkIdentity(Box::new(link)),
        nonce: Nonce::new_random(),
        verifier,
        expires_at: now_epoch()?
            .saturating_add(FLOW_LIFETIME.as_secs())
            .min(session.expires_at),
    };
    match auth.store_flow(&state, flow).await {
        Ok(()) => {}
        Err(AuthError::Storage(crab_storage::StorageError::StateConflict { .. })) => {}
        Err(error) => return Err(error),
    }
    let (record, _) = storage::read(auth, state.key())
        .await?
        .ok_or(AuthError::Invalid)?;
    started(auth, record, &request, &parent).await
}

async fn started(
    auth: &Authentication,
    record: StoredFlow,
    request: &LinkRequest,
    parent: &ParentCapture,
) -> Result<Response, AuthError> {
    let link = storage::link(&record)?;
    if link.request != *request || link.parent != *parent {
        return Err(AuthError::AccountChanged);
    }
    if record.phase != FlowPhase::AwaitingProvider {
        return Ok((StatusCode::CONFLICT,Json(serde_json::json!({"error":{"code":"link_request_in_progress","message":"Inspect the original linking request before retrying."},"request_id":request.request_id}))).into_response());
    }
    if record.expires_at <= now_epoch()? {
        return Err(AuthError::Invalid);
    }
    validation::validate_context(&auth.state, link, &record.provider).await?;
    let selected = provider::resume_test(
        &record.provider,
        &auth.config.public_url,
        &auth.cursor_key(),
    )
    .await?;
    let verifier = PkceCodeVerifier::new(record.verifier.clone());
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&verifier);
    let nonce = Nonce::new(record.nonce.clone());
    let destination = match &link.progress {
        Progress::Source { .. } => {
            selected.begin_account_proof(&record.state.csrf_token(), &nonce, &challenge)?
        }
        Progress::Target { .. } => {
            selected.begin_identity_proof(&record.state.csrf_token(), &nonce, &challenge)?
        }
        _ => return Err(AuthError::Invalid),
    };
    let remaining = record
        .expires_at
        .checked_sub(now_epoch()?)
        .filter(|value| *value > 0)
        .ok_or(AuthError::Invalid)?;
    Ok((
        [(
            header::SET_COOKIE,
            auth.cookie(true, record.state.secret(), Duration::from_secs(remaining))?,
        )],
        Json(LinkStarted {
            request_id: request.request_id,
            authorization_url: destination.to_string(),
            expires_at: record.expires_at,
        }),
    )
        .into_response())
}

pub(super) async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(request): Path<Uuid>,
) -> Result<Response, AuthError> {
    if request.is_nil() {
        return Err(AuthError::Invalid);
    }
    let (auth, issuer) = manager(&server, &principal).await?;
    if let Some(result) = storage::result(auth, issuer.account(), request).await? {
        return Ok(Json(result).into_response());
    }
    let state = OAuthState::for_locator(storage::locator(auth, issuer.account(), request)?);
    let Some((record, _)) = storage::read(auth, state.key()).await? else {
        return Ok(no_request());
    };
    let link = storage::link(&record)?;
    if link.parent.account != issuer.account() || link.request.request_id != request {
        return Err(AuthError::Invalid);
    }
    if record.expires_at <= now_epoch()? {
        return Ok(Json(LinkStatus::Expired).into_response());
    }
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    if ParentCapture::new(session, issuer.revisions())? != link.parent {
        return Err(AuthError::AccountChanged);
    }
    if !matches!(&link.progress, Progress::Failed { .. }) {
        match validation::validate_context(&auth.state, link, &record.provider).await {
            Ok(()) => {}
            Err(
                AuthError::Invalid
                | AuthError::Disabled
                | AuthError::Suspended
                | AuthError::AccountChanged,
            ) => {
                return Ok(Json(LinkStatus::Failed {
                    reason: LinkFailure::AccountChanged,
                })
                .into_response());
            }
            Err(error) => return Err(error),
        }
    }
    let result = match (&record.phase, &link.progress) {
        (_, Progress::Failed { reason }) => LinkStatus::Failed {
            reason: reason.clone(),
        },
        (FlowPhase::AwaitingProvider, Progress::Source { .. }) => LinkStatus::AwaitingSource {
            expires_at: record.expires_at,
        },
        (FlowPhase::AwaitingProvider, Progress::Target { .. }) => LinkStatus::AwaitingTarget {
            expires_at: record.expires_at,
        },
        (FlowPhase::Consumed, _) => LinkStatus::Verifying {
            expires_at: record.expires_at,
        },
        (FlowPhase::LinkCommitting, Progress::Committing { .. }) => LinkStatus::Committing {
            expires_at: record.expires_at,
        },
        _ => return Err(AuthError::Invalid),
    };
    Ok(Json(result).into_response())
}

pub(super) async fn resume(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(request): Path<Uuid>,
) -> Result<Response, AuthError> {
    if request.is_nil() {
        return Err(AuthError::Invalid);
    }
    let (auth, issuer) = manager(&server, &principal).await?;
    let state = OAuthState::for_locator(storage::locator(auth, issuer.account(), request)?);
    let Some((record, etag)) = storage::read(auth, state.key()).await? else {
        return Ok(no_request());
    };
    let link = storage::link(&record)?.clone();
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    if ParentCapture::new(session, issuer.revisions())? != link.parent
        || link.request.request_id != request
    {
        return Err(AuthError::AccountChanged);
    }
    if record.expires_at <= now_epoch()? {
        return Ok(Json(LinkStatus::Expired).into_response());
    }
    if record.phase != FlowPhase::LinkCommitting {
        return Err(AuthError::Invalid);
    }
    commit(auth, record, etag).await?;
    Ok(Json(
        storage::result(auth, issuer.account(), request)
            .await?
            .ok_or(AuthError::Invalid)?,
    )
    .into_response())
}

pub(super) async fn commit(
    auth: &Authentication,
    mut record: StoredFlow,
    etag: crab_storage::ETag,
) -> Result<(), AuthError> {
    let link = storage::link(&record)?.clone();
    validation::validate_context(&auth.state, &link, &record.provider).await?;
    let Progress::Committing {
        mutation, input, ..
    } = &link.progress
    else {
        return Err(AuthError::Invalid);
    };
    #[cfg(test)]
    let fault = auth
        .link_commit_fault
        .swap(0, std::sync::atomic::Ordering::SeqCst);
    #[cfg(test)]
    if fault == 1 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    auth.state
        .cells
        .command::<linking::LinkVerified>(Address::Directory, *mutation, input.as_ref().clone())
        .await?;
    #[cfg(test)]
    if fault == 2 {
        return Err(crate::cells::Error::Unavailable.into());
    }
    let state = record.state.clone();
    let mut complete = link;
    complete.progress = Progress::Completed;
    record.purpose = FlowPurpose::LinkIdentity(Box::new(complete));
    record.phase = FlowPhase::LinkCompleted;
    storage::replace(auth, &state, record, etag).await
}
