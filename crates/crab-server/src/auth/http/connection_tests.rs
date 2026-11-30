use super::*;
use crate::cells::tenant::connections::qualification;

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
    let selected = provider::resume_connection_test(
        &flow.provider,
        flow.purpose
            .connection_test_owner()
            .ok_or(AuthError::Invalid)?,
        &auth.config.public_url,
        &auth.cursor_key(),
    )
    .await?;
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&flow.verifier);
    let destination = selected.begin(&state.csrf_token(), &flow.nonce, &challenge)?;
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

pub(super) async fn finish(
    auth: &Authentication,
    flow: Flow,
    code: &str,
) -> Result<Response, AuthError> {
    let owner = flow
        .purpose
        .connection_test_owner()
        .ok_or(AuthError::Invalid)?;
    let selected = provider::resume_connection_test(
        &flow.provider,
        owner,
        &auth.config.public_url,
        &auth.cursor_key(),
    )
    .await?;
    // The opaque test capability exposes evidence, never a serving identity.
    // Even a Tenant IdP claiming a platform subject cannot enroll that account.
    let evidence = selected.finish(code, &flow.nonce, flow.verifier).await?;
    auth.state
        .validate_flow_context(&flow.purpose, &flow.provider)
        .await?;
    let mutation = app::mutation_identity().map_err(|e| AuthError::Authority(Box::new(e)))?;
    let connection = flow.provider.connection;
    let message = match flow.purpose {
        FlowPurpose::TestConnection(test) => {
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
            if !matches!(outcome, lifecycle::Outcome::Applied(_)) {
                return Err(AuthError::AccountChanged);
            }
            "Connection test succeeded. Return to server administration to activate this connection."
        }
        FlowPurpose::TestTenantConnection(test) => {
            let candidate = test.candidate;
            let outcome = auth
                .state
                .cells
                .command::<qualification::RecordTest>(
                    Address::Tenant(candidate.tenant),
                    mutation,
                    qualification::RecordTestInput {
                        actor: test.operator,
                        connection,
                        expected_version: candidate.qualification_version,
                        expected_draft_version: candidate.draft.version,
                        expected_operator_version: candidate.operator_version,
                        expected_operator_incarnation: candidate.operator_incarnation,
                        test: test.test,
                        evidence,
                        reason: test.reason,
                    },
                )
                .await?
                .output;
            if !matches!(outcome, qualification::Outcome::Applied(_)) {
                return Err(AuthError::AccountChanged);
            }
            "Tenant connection test succeeded. Return to tenant administration to inspect the qualification receipt."
        }
        _ => return Err(AuthError::Invalid),
    };
    Ok((
        [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
        message,
    )
        .into_response())
}
