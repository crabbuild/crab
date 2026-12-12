pub(super) mod tenant_sso;
use super::{
    AuthError, Authentication, Destination, FLOW_LIFETIME, Flow, GROUP_SESSION_LIFETIME, Identity,
    Principal, SESSION_LIFETIME, Session, cookie_value, key, now_epoch,
    transport::{bounded_http, discover},
};
use crate::{
    AuthProvider, app,
    cells::{
        Address,
        directory::{
            IdentityKey,
            notifications::email::{self, BindEmail, Binding},
        },
    },
    config::validate_identity_url,
    server::Server,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use openidconnect::{
    AccessTokenHash, AuthorizationCode, CsrfToken, Nonce, OAuth2TokenResponse, PkceCodeChallenge,
    Scope, TokenResponse, core::CoreAuthenticationFlow,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

#[derive(Deserialize)]
pub(crate) struct LoginQuery {
    return_to: Option<String>,
    #[serde(default)]
    sign_up: bool,
}

pub(crate) async fn login(
    State(server): State<Arc<Server>>,
    Query(query): Query<LoginQuery>,
) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let return_to = query.return_to.unwrap_or_else(|| "/".into());
    validate_return_to(auth, &return_to)?;
    start(
        auth,
        Destination::Login(return_to),
        server.email.is_some(),
        query.sign_up,
    )
    .await
}

fn configuration(auth: &Authentication) -> Result<[u8; 32], AuthError> {
    let config = &auth.config;
    let github = config.github.as_ref();
    let registration = serde_json::to_vec(&(
        config.provider,
        auth.issuer(),
        &config.client_id,
        config.public_url.as_str(),
        github.map(|g| (&g.authorize_url, &g.token_url, &g.api_url)),
    ))?;
    let mut hash = blake3::Hasher::new_derive_key("crab provider qualification v1");
    hash.update(&registration);
    if let Some(secret) = &auth.secret {
        hash.update(secret.secret().as_bytes());
    }
    Ok(*hash.finalize().as_bytes())
}

pub(super) async fn qualify(State(server): State<Arc<Server>>) -> Result<Response, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let target = Destination::ProviderCheck {
        configuration: configuration(auth)?,
    };
    start(auth, target, false, false).await
}

async fn start(
    auth: &Authentication,
    return_to: Destination,
    notification_email: bool,
    sign_up: bool,
) -> Result<Response, AuthError> {
    match auth.config.provider {
        AuthProvider::Oidc => login_oidc(auth, return_to, notification_email, sign_up).await,
        AuthProvider::GitHub => {
            if sign_up {
                return Err(AuthError::Invalid);
            }
            login_github(auth, return_to, notification_email).await
        }
    }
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

async fn login_oidc(
    auth: &Authentication,
    return_to: Destination,
    notification_email: bool,
    sign_up: bool,
) -> Result<Response, AuthError> {
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let oidc = auth.login_metadata().await?;
    redirect_oidc(auth, oidc, return_to, notification_email, sign_up).await
}

async fn redirect_oidc(
    auth: &Authentication,
    oidc: &super::transport::DiscoveredOidc,
    return_to: Destination,
    notification_email: bool,
    sign_up: bool,
) -> Result<Response, AuthError> {
    if sign_up && !oidc.can_sign_up {
        return Err(AuthError::Invalid);
    }
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let request = oidc
        .client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("profile".into()))
        .set_pkce_challenge(challenge);
    let request = if notification_email {
        request
            .add_scope(Scope::new("email".into()))
            .add_extra_param(
                "claims",
                r#"{"id_token":{"groups":null,"email":null,"email_verified":null}}"#,
            )
    } else {
        request.add_extra_param("claims", r#"{"id_token":{"groups":null}}"#)
    };
    // Groups is provider-specific; requesting an unadvertised scope breaks
    // otherwise valid OIDC providers such as Entra ID.
    let request = if oidc.groups_scope {
        request.add_scope(Scope::new("groups".into()))
    } else {
        request
    };
    let request = if sign_up {
        // Start registration through the same state-, nonce-, and PKCE-bound flow.
        request.add_extra_param("prompt", "create")
    } else {
        request
    };
    let (url, state, nonce) = request.url();
    auth.store_flow(
        key(state.secret()),
        Flow {
            provider: AuthProvider::Oidc,
            nonce,
            verifier,
            return_to,
            expires_at: now_epoch()? + FLOW_LIFETIME.as_secs(),
        },
    )
    .await?;
    Ok((
        [(
            header::SET_COOKIE,
            auth.cookie(true, state.secret(), FLOW_LIFETIME)?,
        )],
        Redirect::to(url.as_str()),
    )
        .into_response())
}

async fn login_github(
    auth: &Authentication,
    return_to: Destination,
    notification_email: bool,
) -> Result<Response, AuthError> {
    let github = auth.config.github.clone().unwrap_or_default();
    let authorize_url = Url::parse(&github.authorize_url).map_err(AuthError::provider)?;
    validate_identity_url(&authorize_url, auth.config.public_url.scheme() == "http")
        .map_err(AuthError::provider)?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let state = CsrfToken::new_random();
    let nonce = Nonce::new_random();
    let redirect = auth
        .config
        .public_url
        .join("auth/callback")
        .map_err(AuthError::provider)?;
    let mut url = authorize_url;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", &auth.config.client_id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("response_type", "code")
            .append_pair(
                "scope",
                if notification_email {
                    "read:user user:email"
                } else {
                    "read:user"
                },
            )
            .append_pair("state", state.secret())
            .append_pair("code_challenge", challenge.as_str())
            .append_pair("code_challenge_method", "S256");
    }
    auth.store_flow(
        key(state.secret()),
        Flow {
            provider: AuthProvider::GitHub,
            nonce,
            verifier,
            return_to,
            expires_at: now_epoch()? + FLOW_LIFETIME.as_secs(),
        },
    )
    .await?;
    Ok((
        [(
            header::SET_COOKIE,
            auth.cookie(true, state.secret(), FLOW_LIFETIME)?,
        )],
        Redirect::to(url.as_str()),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(crate) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

pub(crate) async fn callback(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let result = finish_login(&server, headers, query).await;
    match result {
        Ok(response) => response,
        Err(_) => Redirect::to("/?auth_error=sign_in_failed").into_response(),
    }
}

struct VerifiedLogin {
    identity: Identity,
    github_login: Option<String>,
    groups: Vec<String>,
    lifetime: Duration,
    verified_email: Option<String>,
}

async fn finish_login(
    server: &Server,
    headers: HeaderMap,
    query: CallbackQuery,
) -> Result<Response, AuthError> {
    use crate::cells::directory::security_audit::SignInStage;
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let _permit = auth.admission.try_acquire().map_err(|_| AuthError::Busy)?;
    let original = async {
        let state = query.state.ok_or(AuthError::Invalid)?;
        let cookie = cookie_value(&headers, auth.cookie_name(true)).ok_or(AuthError::Invalid)?;
        if blake3::hash(state.as_bytes()) != blake3::hash(cookie.as_bytes()) {
            return Err(AuthError::Invalid);
        }
        auth.take_flow(key(&state)).await
    }
    .await;
    let claim = match original {
        Ok(claim) => claim,
        Err(error) => {
            server.metrics.record_unclaimed_callback_failure();
            return Err(error);
        }
    };
    let mut stage = SignInStage::Request;
    let verified = async {
        if let Destination::Tenant {
            tenant,
            sign_in,
            selection,
        } = &claim.flow.return_to
        {
            let selected =
                tenant_sso::current(server, &headers, *tenant, *sign_in, *selection).await?;
            let config = tenant_sso::configuration(auth, &selected)?;
            let verified = verify_oidc_login(
                server,
                &claim.flow,
                query.code.ok_or(AuthError::Invalid)?,
                &mut stage,
                Some(config),
            )
            .await?;
            if verified.identity.subject != selected.link.identity.subject
                || verified.identity.issuer != selected.link.identity.issuer
            {
                return Err(AuthError::Forbidden);
            }
            return Ok(verified);
        }
        if claim.flow.provider != auth.config.provider {
            return Err(AuthError::Invalid);
        }
        if let Destination::ProviderCheck {
            configuration: expected,
        } = &claim.flow.return_to
            && *expected != configuration(auth)?
        {
            return Err(AuthError::Invalid);
        }
        let code = query.code.ok_or(AuthError::Invalid)?;
        match auth.config.provider {
            AuthProvider::Oidc => {
                verify_oidc_login(server, &claim.flow, code, &mut stage, None).await
            }
            AuthProvider::GitHub => {
                verify_github_login(server, &claim.flow, code, &mut stage).await
            }
        }
    }
    .await;
    match verified {
        Err(error) => {
            claim.reject(auth, stage, &error).await?;
            Err(error)
        }
        Ok(verified) => {
            let flow = claim.admit(auth).await?;
            match flow.return_to {
                Destination::Tenant {
                    tenant,
                    sign_in,
                    selection,
                } => {
                    tenant_sso::finish(
                        server,
                        &headers,
                        tenant,
                        sign_in,
                        selection,
                        verified.lifetime,
                    )
                    .await
                }
                Destination::Login(target) => {
                    establish_session(server, &headers, target, verified).await
                }
                Destination::ProviderCheck { .. } => Ok((
                    [(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?)],
                    Json(serde_json::json!({"provider":flow.provider,"verified":true})),
                )
                    .into_response()),
            }
        }
    }
}

async fn verify_oidc_login(
    server: &Server,
    flow: &Flow,
    code: String,
    stage: &mut crate::cells::directory::security_audit::SignInStage,
    secondary: Option<crate::OidcConfig>,
) -> Result<VerifiedLogin, AuthError> {
    use crate::cells::directory::security_audit::SignInStage;
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    *stage = SignInStage::Discovery;
    // Discover fresh signing keys at every callback so provider rotation does not require a restart.
    let (config, secret) = match &secondary {
        Some(config) => (config, None),
        None => (&auth.config, auth.secret.clone()),
    };
    let client = discover(config, secret, &auth.http).await?.client;
    let transport = |request| {
        bounded_http(
            auth.http.clone(),
            request,
            config.public_url.scheme() == "http",
        )
    };
    *stage = SignInStage::Exchange;
    let tokens = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(AuthError::provider)?
        .set_pkce_verifier(openidconnect::PkceCodeVerifier::new(
            flow.verifier.secret().clone(),
        ))
        .request_async(&transport)
        .await
        .map_err(AuthError::provider)?;
    *stage = SignInStage::Verification;
    let id_token = tokens.id_token().ok_or(AuthError::Invalid)?;
    let verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&verifier, &flow.nonce)
        .map_err(AuthError::verification)?;
    // The library deliberately leaves azp policy to callers. Bind any authorized party
    // to this relying party so a token issued to another client cannot start a session.
    if claims
        .authorized_party()
        .is_some_and(|party| party.as_str() != config.client_id)
        || (claims.audiences().len() > 1 && claims.authorized_party().is_none())
    {
        return Err(AuthError::Invalid);
    }
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            tokens.access_token(),
            id_token.signing_alg().map_err(AuthError::verification)?,
            id_token
                .signing_key(&verifier)
                .map_err(AuthError::verification)?,
        )
        .map_err(AuthError::verification)?;
        if actual != *expected {
            return Err(AuthError::Invalid);
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(AuthError::provider)?
        .as_secs();
    if claims.issue_time().timestamp() > now as i64 + 60 {
        return Err(AuthError::Invalid);
    }
    let expiration =
        u64::try_from(claims.expiration().timestamp()).map_err(AuthError::verification)?;
    let seconds = expiration
        .checked_sub(now)
        .filter(|seconds| *seconds > 0)
        .ok_or(AuthError::Invalid)?;
    let groups = claims.additional_claims().groups()?;
    // Group grants are refreshed by a new verified SSO login, never by trusting
    // browser data. Bound stale IdP membership to fifteen minutes at most.
    let maximum = if groups.is_empty() {
        SESSION_LIFETIME
    } else {
        GROUP_SESSION_LIFETIME
    };
    let lifetime = Duration::from_secs(seconds).min(maximum);
    let subject = claims.subject().as_str().to_owned();
    if subject.is_empty() {
        return Err(AuthError::Invalid);
    }
    let name = claims
        .preferred_username()
        .map(|name| name.as_str())
        .unwrap_or(&subject)
        .to_owned();
    let verified_email = claims
        .email()
        .filter(|_| claims.email_verified() == Some(true))
        .map(|address| address.as_str().to_owned());
    Ok(VerifiedLogin {
        identity: Identity {
            issuer: config.issuer.as_str().to_owned(),
            subject,
            name,
        },
        github_login: None,
        groups,
        lifetime,
        verified_email,
    })
}

async fn establish_session(
    server: &Server,
    headers: &HeaderMap,
    return_to: String,
    verified: VerifiedLogin,
) -> Result<Response, AuthError> {
    let VerifiedLogin {
        identity,
        github_login,
        groups,
        lifetime,
        verified_email,
    } = verified;
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    if server.email.is_some() {
        bind_email(server, auth, &identity, verified_email).await?;
    }
    let now = now_epoch()?;
    let token = CsrfToken::new_random_len(32);
    let session_key = key(token.secret());
    let session = Arc::new(Session {
        sign_in_id: uuid::Uuid::new_v4(),
        groups,
        identity,
        github_login,
        csrf: CsrfToken::new_random_len(32).secret().clone(),
        expires_at: now
            .checked_add(lifetime.as_secs())
            .ok_or(AuthError::Invalid)?,
        session_key,
        revoked: AtomicBool::new(false),
    });
    if let Some(old) = cookie_value(headers, auth.cookie_name(false)) {
        auth.remove_session(key(old)).await?;
    }
    auth.store_session(session).await?;
    let mut response = Redirect::to(&return_to).into_response();
    // Axum's tuple header arrays replace duplicate names; both cookies must reach the browser.
    response.headers_mut().append(
        header::SET_COOKIE,
        auth.cookie(false, token.secret(), lifetime)?,
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, auth.cookie(true, "", Duration::ZERO)?);
    Ok(response)
}

async fn bind_email(
    server: &Server,
    auth: &Authentication,
    identity: &Identity,
    address: Option<String>,
) -> Result<(), AuthError> {
    if auth.account_state(&identity.subject).await?.suspended {
        return Err(AuthError::Suspended);
    }
    let result = async {
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        app::command_output(
            cells
                .command::<BindEmail>(
                    Address::Directory,
                    app::mutation_identity()?,
                    Binding {
                        identity: IdentityKey {
                            issuer: identity.issuer.clone(),
                            subject: identity.subject.clone(),
                        },
                        address: address.filter(|address| email::valid_address(address)),
                    },
                )
                .await,
        )
    }
    .await;
    result.map_err(|error| AuthError::Authority(Box::new(error)))
}

#[derive(Deserialize)]
struct GitHubTokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct GitHubUserResponse {
    id: u64,
    login: String,
    name: Option<String>,
}

fn github_endpoints(auth: &Authentication) -> Result<(Url, Url, Url), AuthError> {
    let github = auth.config.github.clone().unwrap_or_default();
    let authorize = Url::parse(&github.authorize_url).map_err(AuthError::provider)?;
    let token = Url::parse(&github.token_url).map_err(AuthError::provider)?;
    let api = Url::parse(&github.api_url).map_err(AuthError::provider)?;
    let allow_http = auth.config.public_url.scheme() == "http";
    for endpoint in [&authorize, &token, &api] {
        validate_identity_url(endpoint, allow_http).map_err(AuthError::provider)?;
    }
    if !api.path().ends_with('/') {
        return Err(AuthError::Invalid);
    }
    Ok((authorize, token, api))
}

async fn bounded_json<T: DeserializeOwned>(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<T, AuthError> {
    if !response.status().is_success() {
        return Err(AuthError::provider(std::io::Error::other(
            "GitHub endpoint returned an unsuccessful response",
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(AuthError::provider)? {
        if body.len() + chunk.len() > limit {
            return Err(AuthError::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(AuthError::provider)
}

#[derive(Deserialize)]
struct GitHubEmail {
    email: String,
    primary: bool,
    verified: bool,
}

async fn github_email(
    auth: &Authentication,
    api_url: &Url,
    token: &str,
) -> Result<Option<String>, AuthError> {
    let url = api_url.join("user/emails").map_err(AuthError::provider)?;
    for page in 1..=5_u16 {
        let response = auth
            .http
            .get(url.clone())
            .query(&[("per_page", 100_u16), ("page", page)])
            .header(header::ACCEPT, "application/vnd.github+json")
            .header(header::USER_AGENT, "crab-server")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(token)
            .send()
            .await
            .map_err(AuthError::provider)?;
        let addresses: Vec<GitHubEmail> = bounded_json(response, 64 * 1024).await?;
        let has_next = addresses.len() == 100;
        if let Some(primary) = addresses.into_iter().find(|address| address.primary) {
            return Ok(primary.verified.then_some(primary.email));
        }
        if !has_next {
            break;
        }
    }
    Ok(None)
}

async fn verify_github_login(
    server: &Server,
    flow: &Flow,
    code: String,
    stage: &mut crate::cells::directory::security_audit::SignInStage,
) -> Result<VerifiedLogin, AuthError> {
    use crate::cells::directory::security_audit::SignInStage;
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    *stage = SignInStage::Exchange;
    let secret = auth.secret.as_ref().ok_or(AuthError::Invalid)?;
    let (_, token_url, api_url) = github_endpoints(auth)?;
    let redirect = auth
        .config
        .public_url
        .join("auth/callback")
        .map_err(AuthError::provider)?;
    let client_secret = secret.secret().as_str();
    let form = [
        ("client_id", auth.config.client_id.as_str()),
        ("client_secret", client_secret),
        ("code", code.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("code_verifier", flow.verifier.secret().as_str()),
    ];
    let token_response = auth
        .http
        .post(token_url)
        .header(header::ACCEPT, "application/json")
        .header(header::USER_AGENT, "crab-server")
        .form(&form)
        .send()
        .await
        .map_err(AuthError::provider)?;
    let token: GitHubTokenResponse = bounded_json(token_response, 64 * 1024).await?;
    if token.access_token.is_empty() || token.access_token.len() > 16 * 1024 {
        return Err(AuthError::Invalid);
    }
    *stage = SignInStage::Profile;
    let user_url = api_url.join("user").map_err(AuthError::provider)?;
    let user_response = auth
        .http
        .get(user_url)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "crab-server")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .bearer_auth(&token.access_token)
        .send()
        .await
        .map_err(AuthError::provider)?;
    let user: GitHubUserResponse = bounded_json(user_response, 64 * 1024).await?;
    if user.id == 0
        || user.login.is_empty()
        || user.login.chars().any(char::is_control)
        || user.login.chars().count() > 160
    {
        return Err(AuthError::Invalid);
    }
    let name = user
        .name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| user.login.clone());
    if name.chars().any(char::is_control) || name.chars().count() > 160 {
        return Err(AuthError::Invalid);
    }
    let verified_email = if server.email.is_some() {
        match github_email(auth, &api_url, &token.access_token).await {
            Ok(address) => address,
            Err(_) => {
                tracing::warn!("GitHub could not verify a notification email address");
                None
            }
        }
    } else {
        None
    };
    drop(token);
    Ok(VerifiedLogin {
        identity: Identity {
            issuer: auth.config.issuer.as_str().to_owned(),
            subject: user.id.to_string(),
            name,
        },
        github_login: Some(user.login),
        groups: Vec::new(),
        lifetime: SESSION_LIFETIME,
        verified_email,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum SessionMode {
    Local,
    Oidc,
    GitHub,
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
    sign_in_id: Option<uuid::Uuid>,
    authenticated: bool,
    mode: SessionMode,
    user: Option<SessionIdentity>,
    csrf: Option<String>,
    can_sign_up: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    avatar: Option<crate::cells::directory::avatar::AvatarConfig>,
}

pub(crate) async fn session(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Json<SessionResponse> {
    let mode = server
        .auth
        .as_ref()
        .map(|auth| match auth.config.provider {
            AuthProvider::Oidc => SessionMode::Oidc,
            AuthProvider::GitHub => SessionMode::GitHub,
        })
        .unwrap_or(SessionMode::Local);
    let can_sign_up = server
        .auth
        .as_ref()
        .is_some_and(Authentication::can_sign_up);
    let avatar = match (crate::app::account(&principal).ok(), server.cells()) {
        (Some(identity), Some(cells)) => crate::app::query_output(
            cells
                .query::<crate::cells::directory::avatar::GetOwnAvatar>(
                    crate::cells::Address::Directory,
                    None,
                    identity,
                )
                .await,
        )
        .ok()
        .flatten(),
        _ => None,
    };
    let value = if principal.is_local() {
        SessionResponse {
            sign_in_id: None,
            authenticated: true,
            mode: SessionMode::Local,
            user: None,
            csrf: None,
            can_sign_up: false,
            avatar,
        }
    } else if let Some(session) = principal.user_session() {
        SessionResponse {
            sign_in_id: Some(session.sign_in_id),
            authenticated: true,
            mode,
            // Keep the HTTP projection explicit so future private identity
            // fields cannot enter the browser session through serialization.
            user: Some(SessionIdentity {
                issuer: session.identity.issuer.clone(),
                subject: session.identity.subject.clone(),
                name: session.identity.name.clone(),
            }),
            csrf: Some(session.csrf.clone()),
            can_sign_up,
            avatar,
        }
    } else {
        SessionResponse {
            sign_in_id: None,
            authenticated: false,
            mode,
            user: None,
            csrf: None,
            can_sign_up,
            avatar: None,
        }
    };
    Json(value)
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
mod tests;
