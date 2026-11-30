use super::{
    AuthError, Authentication, AuthenticationEvidence, FLOW_LIFETIME, Flow, FlowPurpose,
    IdentitySource, OAuthState, Principal, Session, SessionContext, SignInContext,
    connections::{
        RuntimeSnapshot,
        provider::{self, BeginOptions, VerifiedIdentity},
    },
    cookie_value, key, now_epoch,
};
use crate::{
    app,
    cells::{
        Address,
        directory::{
            IdentityKey,
            connections::platform::lifecycle,
            identities::{self, preparation::Status},
        },
    },
    server::Server,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use openidconnect::{CsrfToken, Nonce, PkceCodeChallenge};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(crate) mod choices;
mod connection_routes;
mod email;
pub(crate) use connection_routes::choices as connection_choices;
use email::bind_email;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoginQuery {
    return_to: Option<String>,
    #[serde(default)]
    sign_up: bool,
}

fn validate_return_to(auth: &Authentication, return_to: &str) -> Result<(), AuthError> {
    if !return_to.starts_with('/')
        || return_to.starts_with("//")
        || return_to.contains('\\')
        || return_to.chars().any(char::is_control)
    {
        return Err(AuthError::Invalid);
    }
    let destination = auth
        .config
        .public_url
        .join(return_to)
        .map_err(AuthError::provider)?;
    if destination.origin() != auth.config.public_url.origin()
        || destination.path().starts_with("/auth/")
    {
        return Err(AuthError::Invalid);
    }
    Ok(())
}

fn callback_url(auth: &Authentication, connection: Uuid) -> Result<String, AuthError> {
    if connection.is_nil() {
        return Err(AuthError::Invalid);
    }
    Ok(auth
        .config
        .public_url
        .join(&format!("auth/connections/{connection}/callback"))
        .map_err(AuthError::provider)?
        .to_string())
}

async fn runtime(auth: &Authentication, connection: Uuid) -> Result<RuntimeSnapshot, AuthError> {
    if connection.is_nil() {
        return Err(AuthError::Invalid);
    }
    auth.state
        .cells
        .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
        .await?
        .output
        .ok_or(AuthError::Disabled)
}

fn browser_failure(error: AuthError) -> Response {
    let code = match error {
        AuthError::Disabled => "connection_unavailable",
        AuthError::Suspended | AuthError::Invalid | AuthError::Verification(_) => "sign_in_failed",
        error => return error.into_response(),
    };
    Redirect::to(&format!("/-/sign-in?auth_error={code}")).into_response()
}

pub(crate) async fn login(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Query(query): Query<LoginQuery>,
) -> Response {
    match start_login(State(server), Path(connection), Query(query)).await {
        Ok(response) => response,
        Err(error) => browser_failure(error),
    }
}

async fn start_login(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Query(query): Query<LoginQuery>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let return_to = query.return_to.unwrap_or_else(|| "/".into());
    validate_return_to(auth, &return_to)?;
    let snapshot = runtime(auth, connection).await?;
    let progress = auth
        .state
        .cells
        .query::<Status>(Address::Directory, None, ())
        .await?
        .output
        .ok_or(AuthError::PreparationRequired)?;
    auth.state.original_namespace(&progress).await?;
    let selected =
        provider::resolve_runtime(&snapshot, &auth.config.public_url, &auth.cursor_key()).await?;
    let state = OAuthState::new();
    let nonce = Nonce::new_random();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let destination = selected.begin(
        &state.csrf_token(),
        &nonce,
        &challenge,
        BeginOptions {
            notification_email: server.email.is_some(),
            sign_up: query.sign_up,
        },
    )?;
    let flow = Flow {
        provider: selected.snapshot().clone(),
        purpose: FlowPurpose::SignIn(SignInContext::new(&snapshot, &progress, return_to)?),
        nonce,
        verifier,
        expires_at: now_epoch()?
            .checked_add(FLOW_LIFETIME.as_secs())
            .ok_or(AuthError::Invalid)?,
    };
    // store_flow repeats native revision/source checks after provider IO. An
    // earlier snapshot cannot authorize a flow for a replaced connection.
    auth.store_flow(&state, flow).await?;
    Ok((
        [(
            header::SET_COOKIE,
            auth.cookie(true, state.secret(), FLOW_LIFETIME)?,
        )],
        Redirect::to(destination.as_str()),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestQuery {
    state: String,
}

pub(crate) async fn begin_test(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Query(query): Query<TestQuery>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    if query.state.is_empty() || query.state.len() > 128 {
        return Err(AuthError::Invalid);
    }
    let state = OAuthState::parse(&query.state)?;
    let callback = callback_url(auth, connection)?;
    let flow = auth.begin_test_flow(&state, connection, &callback).await?;
    let selected =
        provider::resume_test(&flow.provider, &auth.config.public_url, &auth.cursor_key()).await?;
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&flow.verifier);
    let destination = selected.begin(
        &state.csrf_token(),
        &flow.nonce,
        &challenge,
        BeginOptions::default(),
    )?;
    let remaining = flow
        .expires_at
        .checked_sub(now_epoch()?)
        .filter(|s| *s > 0)
        .ok_or(AuthError::Invalid)?;
    // The public origin binds the operator's one-use test flow to this browser;
    // the private management hostname cannot set its __Host cookie.
    Ok((
        [(
            header::SET_COOKIE,
            auth.cookie(true, state.secret(), Duration::from_secs(remaining))?,
        )],
        Redirect::to(destination.as_str()),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(crate) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

pub(crate) async fn callback(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    match finish_callback(State(server), Path(connection), headers, Query(query)).await {
        Ok(response) => response,
        Err(error) => browser_failure(error),
    }
}

async fn finish_callback(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let state = query.state.ok_or(AuthError::Invalid)?;
    let cookie = cookie_value(&headers, auth.cookie_name(true)).ok_or(AuthError::Invalid)?;
    if blake3::hash(state.as_bytes()) != blake3::hash(cookie.as_bytes()) {
        return Err(AuthError::Invalid);
    }
    let state = OAuthState::parse(&state)?;
    let callback = callback_url(auth, connection)?;
    let flow = auth
        .take_flow(
            &state,
            connection,
            &callback,
            query.iss.as_deref(),
            cookie_value(&headers, auth.cookie_name(false)).map(key),
        )
        .await?;
    if matches!(&flow.purpose, FlowPurpose::LinkIdentity(_)) {
        let link_code = if query.error.is_some() {
            None
        } else {
            query.code.as_deref()
        };
        return super::identity_links::finish_callback(&server, &state, flow, link_code).await;
    }
    if query.error.is_some() {
        return Err(AuthError::Invalid);
    }
    let code = query.code.ok_or(AuthError::Invalid)?;
    let selected =
        provider::resume_test(&flow.provider, &auth.config.public_url, &auth.cursor_key()).await?;
    // Protocol tests request authentication only. Fetching GitHub email here
    // would require a user:email scope that this test flow never requested.
    let notification_email =
        server.email.is_some() && matches!(&flow.purpose, FlowPurpose::SignIn(_));
    let verified = selected
        .finish(&code, &flow.nonce, flow.verifier, notification_email)
        .await?;
    // Recheck current native authority after the exchange as well as before it.
    // No verified response can publish a session/test for a stopped revision.
    auth.state
        .validate_flow_context(&flow.purpose, &flow.provider)
        .await?;
    match flow.purpose {
        FlowPurpose::SignIn(sign_in) => {
            let snapshot = runtime(auth, connection).await?;
            if sign_in.connection != super::ConnectionContext::new(&snapshot)? {
                return Err(AuthError::Invalid);
            }
            establish_session(&server, &headers, sign_in, snapshot, verified).await
        }
        // Linking must never enter normal enrollment/session establishment.
        FlowPurpose::LinkIdentity(_) => Err(AuthError::Invalid),
        FlowPurpose::TestConnection(test) => {
            let evidence = selected.test_evidence(&verified)?;
            let mutation =
                app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
            let outcome = auth
                .state
                .cells
                .command::<lifecycle::RecordTest>(
                    Address::Directory,
                    mutation,
                    lifecycle::RecordTestInput {
                        actor: test.operator,
                        connection,
                        expected_version: test.candidate.lifecycle_version,
                        expected_draft_version: test.candidate.draft.version,
                        test: test.test,
                        evidence,
                        reason: test.reason,
                    },
                )
                .await?
                .output;
            match outcome {
                lifecycle::Outcome::Applied(_) => Ok((
                    [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
                    "Connection test succeeded. Return to server administration to activate this connection.",
                ).into_response()),
                _ => Err(AuthError::AccountChanged),
            }
        }
    }
}

async fn establish_session(
    server: &Server,
    headers: &HeaderMap,
    sign_in: SignInContext,
    snapshot: RuntimeSnapshot,
    verified: VerifiedIdentity,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let qualified = identities::Identity {
        connection: snapshot.connection,
        identity: IdentityKey {
            issuer: verified.identity.issuer.clone(),
            subject: verified.identity.subject.clone(),
        },
    };
    // Required provisioning belongs only to the positively qualified original
    // source. An independent provider cannot inherit its subject namespace.
    if matches!(&sign_in.source, IdentitySource::PreparedOriginal { .. })
        && auth
            .provisioning_state(&qualified)
            .await?
            .suspended(auth.state.require_provisioning)
    {
        return Err(AuthError::Suspended);
    }
    let mutation = app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
    let outcome = auth
        .state
        .cells
        .command::<identities::login::RegisterVerified>(
            Address::Directory,
            mutation,
            identities::login::Input {
                identity: qualified,
                expected_connection: snapshot.digest()?,
            },
        )
        .await?
        .output;
    let binding = match outcome {
        identities::login::Outcome::Applied(binding) => binding,
        identities::login::Outcome::Inactive => return Err(AuthError::Suspended),
        identities::login::Outcome::SourceNotPrepared => {
            return Err(AuthError::PreparationRequired);
        }
        identities::login::Outcome::ConnectionChanged => return Err(AuthError::Invalid),
    };
    let context = SessionContext::new(
        &snapshot,
        sign_in.source,
        &binding,
        AuthenticationEvidence {
            verified_at: verified.verified_at,
            auth_time: verified.auth_time,
            acr: verified.acr,
            amr: verified.amr,
        },
    )?;
    let expires_at = verified
        .expires_at
        .min(context.expires_at_limit(&verified.groups));
    let lifetime = Duration::from_secs(
        expires_at
            .checked_sub(now_epoch()?)
            .filter(|s| *s > 0)
            .ok_or(AuthError::Invalid)?,
    );
    let token = CsrfToken::new_random_len(32);
    let session = Arc::new(Session::new(
        context,
        binding.account,
        verified.identity,
        verified.groups,
        expires_at,
        key(token.secret()),
    )?);
    // store_session verifies the exact current binding, source and lifecycle
    // revisions again; historical native registration receipts grant no authority.
    auth.store_session(session.clone()).await?;
    if server.email.is_some() {
        bind_email(server, auth, &session, verified.verified_email).await?;
    }
    if let Some(old) = cookie_value(headers, auth.cookie_name(false)) {
        auth.remove_session(key(old)).await?;
    }
    let mut response = Redirect::to(&sign_in.return_to).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        auth.cookie(false, token.secret(), lifetime)?,
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?);
    Ok(response)
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum SessionMode {
    Local,
    Account,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SessionIdentity {
    issuer: String,
    subject: String,
    name: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "Session"))]
pub(crate) struct SessionResponse {
    authenticated: bool,
    mode: SessionMode,
    account: Option<uuid::Uuid>,
    user: Option<SessionIdentity>,
    csrf: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    avatar: Option<crate::cells::directory::avatar::AvatarConfig>,
}

pub(crate) async fn session(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<SessionResponse>, AuthError> {
    let mode = if server.auth.is_some() {
        SessionMode::Account
    } else {
        SessionMode::Local
    };
    let account = if crate::app::account(&principal).is_ok() {
        crate::repository::access::credential_account(&server, &principal)
            .await
            .map_err(|error| AuthError::Authority(Box::new(error)))?
    } else {
        None
    };
    let avatar = match (account, server.cells()) {
        (Some(account), Some(cells)) => crate::app::query_output(
            cells
                .query::<crate::cells::directory::avatar::GetOwnAvatar>(
                    crate::cells::Address::Directory,
                    None,
                    account,
                )
                .await,
        )
        .ok()
        .flatten(),
        _ => None,
    };
    let value = if principal.is_local() {
        SessionResponse {
            authenticated: true,
            mode: SessionMode::Local,
            account,
            user: None,
            csrf: None,
            avatar,
        }
    } else if let Some(session) = principal.user_session() {
        SessionResponse {
            authenticated: true,
            mode,
            account,
            // Keep the HTTP projection explicit so future private identity
            // fields cannot enter the browser session through serialization.
            user: Some(SessionIdentity {
                issuer: session.identity.issuer.clone(),
                subject: session.identity.subject.clone(),
                name: session.identity.name.clone(),
            }),
            csrf: Some(session.csrf.clone()),
            avatar,
        }
    } else {
        SessionResponse {
            authenticated: false,
            mode,
            account: None,
            user: None,
            csrf: None,
            avatar: None,
        }
    };
    Ok(Json(value))
}

pub(crate) async fn logout(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    // The transport boundary has already required both session CSRF and the canonical Origin.
    let token = cookie_value(&headers, auth.cookie_name(false)).ok_or(AuthError::Invalid)?;
    auth.remove_session(key(token)).await?;
    Ok((
        [(header::SET_COOKIE, auth.cookie(false, "", Duration::ZERO)?)],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}

#[cfg(test)]
mod check_accounts_tests;
#[cfg(test)]
mod issue_accounts_tests;
#[cfg(test)]
mod lfs_accounts_tests;
#[cfg(test)]
mod project_accounts_tests;
#[cfg(test)]
mod pull_accounts_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod actor_preparation_tests;

#[cfg(test)]
mod cursor_accounts_tests;

#[cfg(test)]
mod star_accounts_tests;
