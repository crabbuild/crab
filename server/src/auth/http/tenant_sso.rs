use super::*;
use crate::cells::tenant::{self, sso};
use uuid::Uuid;

fn authority(error: app::Error) -> AuthError {
    AuthError::Authority(Box::new(error))
}

pub(super) fn configuration(
    auth: &Authentication,
    candidate: &sso::Candidate,
) -> Result<crate::OidcConfig, AuthError> {
    let mut config = auth.config.clone();
    config.issuer = openidconnect::IssuerUrl::new(candidate.link.identity.issuer.clone())
        .map_err(AuthError::provider)?;
    validate_identity_url(config.issuer.url(), config.public_url.scheme() == "http")
        .map_err(AuthError::provider)?;
    config.provider = AuthProvider::Oidc;
    config.client_id = candidate.link.client_id.clone();
    config.github = None;
    config.client_secret_file = None;
    Ok(config)
}

async fn selected(
    server: &Server,
    headers: &HeaderMap,
    tenant: Uuid,
) -> Result<(Uuid, sso::Candidate), AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let principal = auth.principal(headers).await;
    let sign_in = principal
        .user_session()
        .ok_or(AuthError::Forbidden)?
        .sign_in_id;
    let key = app::account(&principal).map_err(authority)?;
    let actor = crate::repository::access::actor_id(server, key)
        .await
        .map_err(authority)?
        .ok_or(AuthError::Forbidden)?;
    let cells = server.cells().ok_or(AuthError::Busy)?;
    let selected = app::query_output(
        cells
            .query::<sso::Select>(Address::Tenant(tenant), None, tenant::Caller { actor })
            .await,
    )
    .map_err(authority)?
    .ok_or(AuthError::Forbidden)?;
    Ok((sign_in, selected))
}

fn digest(selection: &sso::Candidate) -> Result<[u8; 32], AuthError> {
    Ok(*blake3::hash(&serde_json::to_vec(selection)?).as_bytes())
}

pub(super) async fn current(
    server: &Server,
    headers: &HeaderMap,
    tenant: Uuid,
    sign_in: Uuid,
    selection: [u8; 32],
) -> Result<sso::Candidate, AuthError> {
    let (parent, candidate) = selected(server, headers, tenant).await?;
    if parent != sign_in || digest(&candidate)? != selection {
        return Err(AuthError::Forbidden);
    }
    Ok(candidate)
}

pub(in crate::auth) async fn start(
    State(server): State<Arc<Server>>,
    axum::extract::Path(tenant): axum::extract::Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let (sign_in, candidate) = selected(&server, &headers, tenant).await?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let destination = Destination::Tenant {
        tenant,
        sign_in,
        selection: digest(&candidate)?,
    };
    let config = configuration(auth, &candidate)?;
    let provider = discover(&config, None, &auth.http).await?;
    redirect_oidc(auth, &provider, destination, false, false).await
}

pub(super) async fn finish(
    server: &Server,
    headers: &HeaderMap,
    tenant: Uuid,
    sign_in: Uuid,
    selection: [u8; 32],
    lifetime: Duration,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    // The provider exchange can outlive the parent login or the operator's link.
    let candidate = current(server, headers, tenant, sign_in, selection).await?;
    let expires_at = now_epoch()? + lifetime.min(GROUP_SESSION_LIFETIME).as_secs();
    let cells = server.cells().ok_or(AuthError::Busy)?;
    let verified = sso::Verified {
        actor: candidate.actor,
        candidate,
        sign_in,
        expires_at,
    };
    app::command_output(
        cells
            .command::<sso::Authorize>(
                Address::Tenant(tenant),
                app::mutation_identity().map_err(authority)?,
                verified,
            )
            .await,
    )
    .map_err(authority)?;
    Ok((
        [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
        Json(serde_json::json!({"tenant":tenant,"expires_at":expires_at})),
    )
        .into_response())
}
