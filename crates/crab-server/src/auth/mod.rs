mod actor;
pub(crate) use actor::ActorAuthority;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
mod account_credentials;
mod credential_capture;
pub(crate) use credential_capture::CredentialCapture;
pub(crate) mod accounts;
pub(crate) mod automation;
mod backchannel_logout;
pub(crate) mod connections;
pub(crate) mod deploy_tokens;
mod git_tokens;
mod identity_links;
pub(crate) mod tenant_credentials;
pub(crate) mod tenant_sso;
#[cfg(test)]
pub(crate) use identity_links::dto::{LinkFailure, LinkRequest, LinkStarted, LinkStatus};
#[cfg(test)]
pub(crate) use identity_links::{AccountIdentities, AccountIdentity, IdentityConnection};
mod http;
mod notification_email;
pub(crate) mod personal_tokens;
pub(crate) mod s3_keys;
pub(crate) mod scim;
mod state;
pub(crate) mod tenant_access;
pub(crate) use accounts::AccountState;
use backchannel_logout::backchannel_logout;
use git_tokens::{issue_git_token, revoke_git_tokens};
#[cfg(test)]
pub(crate) use http::choices::{AuthChoice, AuthChoices};
#[cfg(test)]
pub(crate) use http::{SessionIdentity, SessionMode, SessionResponse};
use http::{begin_test, callback, connection_choices, login, logout, session};
#[cfg(test)]
pub(crate) use state::BindingContext;
pub(crate) use state::{
    AuthenticationEvidence, ConnectionContext, FlowPurpose, GroupEvidence, IdentityContext,
    IdentitySource, OAuthState, SessionContext, SignInContext, TenantTestFlowContext,
    TestFlowContext,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{AuthProvider, OidcConfig, RepositoryAccess};
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_storage::{StorageError, Store};
use openidconnect::{Nonce, PkceCodeVerifier};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, Semaphore};

mod oidc;

type Key = [u8; 32];
const FLOW_LIFETIME: Duration = Duration::from_secs(600);
pub(crate) const SESSION_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const GROUP_SESSION_LIFETIME: Duration = Duration::from_secs(15 * 60);
const STATE_CAS_ATTEMPTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub(crate) enum AuthError {
    #[error("sign-in suspended")]
    Suspended,
    #[error("account lifecycle preparation required")]
    PreparationRequired,
    #[error(
        "original identity source differs; restore the matching storage root and prepared connection before continuing"
    )]
    OriginalSourceMismatch,
    #[error("account state changed")]
    AccountChanged,
    #[error("credential account is missing")]
    AccountMissing,
    #[error("invalid or expired sign-in")]
    Invalid,
    #[error("repository access denied")]
    Forbidden,
    #[error("tenant access denied")]
    TenantAccessDenied,
    #[error("identity claims failed verification")]
    Verification(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("sign-in capacity exceeded")]
    Busy,
    #[error("feature not enabled")]
    Disabled,
    #[error("repository authorization unavailable")]
    Authority(#[source] Box<crate::app::Error>),
    #[error("native identity authority unavailable")]
    NativeAuthority(#[from] crate::cells::Error),
    #[error("session authority verification failed")]
    SessionVerification {
        #[source]
        source: Arc<AuthError>,
    },
    #[error("identity provider request failed")]
    Provider(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("shared identity state storage failed")]
    Storage(#[from] StorageError),
    #[error("shared identity state encoding failed")]
    Json(#[from] serde_json::Error),
}

impl AuthError {
    fn verification(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Verification(Box::new(error))
    }

    fn provider(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Provider(Box::new(error))
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Suspended => (
                StatusCode::FORBIDDEN,
                "account_suspended",
                "This account is suspended.",
            ),
            Self::PreparationRequired => (
                StatusCode::SERVICE_UNAVAILABLE,
                "account_preparation_required",
                "Complete private account lifecycle preparation before sign-in.",
            ),
            Self::OriginalSourceMismatch => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_preparation_required",
                "The identity source changed. An administrator must restore the matching storage root and prepared connection before continuing.",
            ),
            Self::AccountChanged => (
                StatusCode::CONFLICT,
                "account_changed",
                "Account state changed. Read the current revision before retrying.",
            ),
            Self::AccountMissing => (
                StatusCode::UNAUTHORIZED,
                "account_unavailable",
                "The account for this credential is unavailable.",
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "repository_access_denied",
                "You do not have the requested repository access.",
            ),
            Self::TenantAccessDenied => (
                StatusCode::FORBIDDEN,
                "tenant_access_denied",
                "This account cannot access this tenant.",
            ),
            Self::Invalid | Self::Verification(_) => (
                StatusCode::BAD_REQUEST,
                "invalid_sign_in",
                "Sign-in expired or could not be verified. Start again from the sign-in page.",
            ),
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                "sign_in_busy",
                "Sign-in is busy. Try again shortly.",
            ),
            Self::Disabled => (
                StatusCode::NOT_FOUND,
                "not_enabled",
                "This feature is not enabled on this server.",
            ),
            Self::NativeAuthority(_) | Self::SessionVerification { .. } => (
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_authority_unavailable",
                "Sign-in authority is temporarily unavailable. Try again.",
            ),
            Self::Authority(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "membership_unavailable",
                "Repository permissions are temporarily unavailable.",
            ),
            Self::Provider(_) | Self::Storage(_) | Self::Json(_) => (
                StatusCode::BAD_GATEWAY,
                "identity_unavailable",
                "The identity provider is unavailable. Try signing in again.",
            ),
        };
        // Provider errors can contain token endpoint bodies. Only fixed messages cross HTTP.
        (
            status,
            Json(json!({"error":{"code":code,"message":message}})),
        )
            .into_response()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct Identity {
    pub issuer: String,
    pub subject: String,
    pub name: String,
}

impl Identity {
    pub(crate) fn local() -> Self {
        Self {
            issuer: "urn:crab:local".into(),
            subject: "operator".into(),
            name: "Local operator".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AccountAuthority {
    Local,
    Account { account: uuid::Uuid },
}

impl AccountAuthority {
    pub(crate) fn account(self) -> Option<uuid::Uuid> {
        match self {
            Self::Local => None,
            Self::Account { account } => Some(account),
        }
    }
}

pub(crate) struct Session {
    context: SessionContext,
    account: uuid::Uuid,
    identity: Identity,
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    session_key: Key,
    revoked: AtomicBool,
}

impl Session {
    pub(crate) fn new(
        context: SessionContext,
        account: uuid::Uuid,
        identity: Identity,
        groups: Vec<String>,
        expires_at: u64,
        session_key: Key,
    ) -> Result<Self, AuthError> {
        let now = now_epoch()?;
        context.identity.validate_shape()?;
        context
            .authentication
            .validate(context.identity.connection.provider, now)?;
        let key = crate::cells::directory::IdentityKey {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
        };
        key.validate().map_err(|_| AuthError::Invalid)?;
        let groups = oidc::groups(groups)?;
        if account.is_nil()
            || identity.name.is_empty()
            || identity.name.chars().any(char::is_control)
            || expires_at <= now
            || expires_at > context.expires_at_limit(&groups)
            || context.identity.connection.provider == AuthProvider::GitHub && !groups.is_empty()
        {
            return Err(AuthError::Invalid);
        }
        Ok(Self {
            context,
            account,
            identity,
            groups,
            csrf: openidconnect::CsrfToken::new_random_len(32)
                .secret()
                .clone(),
            expires_at,
            session_key,
            revoked: AtomicBool::new(false),
        })
    }
    fn active(&self) -> bool {
        !self.account.is_nil()
            && self.expires_at <= self.context.expires_at_limit(&self.groups)
            && self.expires_at > now_epoch().unwrap_or(u64::MAX)
            && !self.revoked.load(Ordering::Acquire)
    }
}

pub(crate) struct GitToken {
    repository_id: uuid::Uuid,
    session: Arc<Session>,
    owner: String,
    repository: String,
    access: RepositoryAccess,
    close_related_issues: bool,
    revoked: AtomicBool,
}

impl GitToken {
    fn active(&self) -> bool {
        self.session.active() && !self.revoked.load(Ordering::Acquire)
    }
}

/// The verified record naming a personal credential, scoped by its family.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "family", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "PersonalCredential"))]
pub(crate) enum PersonalCredential {
    PersonalToken { id: uuid::Uuid },
    S3Key { id: uuid::Uuid },
}

mod principal;
pub(crate) use principal::Principal;

struct Flow {
    provider: connections::provider::ProviderSnapshot,
    purpose: FlowPurpose,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    expires_at: u64,
}

#[derive(Clone)]
struct AuthState {
    cells: Arc<crate::cells::CellClient>,
    public_url: url::Url,
    original_client: connections::ClientConfig,
    store: Store,
    prefix: String,
    logout_prefix: String,
    account_prefix: String,
    retained_account_prefix: String,
    scim_prefix: String,
    accounts_prepared: Arc<AtomicBool>,
    require_provisioning: bool,
    pending_checks: Arc<Mutex<HashMap<Key, futures_util::future::WeakShared<SessionCheck>>>>,
}

// Shared verification must not publish a mutable cache entry. A newer check
// can revoke a cached session while an earlier batch still has waiting callers.
struct VerifiedSession {
    context: SessionContext,
    account: uuid::Uuid,
    account_revision: u64,
    provisioning_revision: u64,
    identity: Identity,
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    git_tokens: Vec<Key>,
}

type SessionCheck =
    futures_util::future::BoxFuture<'static, Result<Option<Arc<VerifiedSession>>, Arc<AuthError>>>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum FlowPhase {
    AwaitingBrowser,
    AwaitingProvider,
    Consumed,
    LinkCommitting,
    LinkCompleted,
    LinkFailed,
    SsoCommitting,
    SsoCompleted,
    SsoFailed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredFlow {
    format: u8,
    state: OAuthState,
    provider: connections::provider::ProviderSnapshot,
    purpose: FlowPurpose,
    nonce: String,
    verifier: String,
    expires_at: u64,
    phase: FlowPhase,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredSession {
    format: u8,
    context: SessionContext,
    account: uuid::Uuid,
    identity: Identity,
    account_revision: u64,
    provisioning_revision: u64,
    // Missing group evidence carries no provider grants.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    git_tokens: Vec<Key>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IdentitySessionMarker {
    schema_version: u32,
    connection: uuid::Uuid,
    context_binding: Key,
    account: uuid::Uuid,
    issuer: String,
    subject: String,
    session_key: Key,
    expires_at: u64,
    git_tokens: Vec<Key>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredGitToken {
    format: u8,
    account: uuid::Uuid,
    repository_id: uuid::Uuid,
    session_key: Key,
    owner: String,
    repository: String,
    access: RepositoryAccess,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    close_related_issues: bool,
    expires_at: u64,
}

pub(crate) struct Authentication {
    config: OidcConfig,
    sessions: Mutex<HashMap<Key, Arc<Session>>>,
    git_tokens: Mutex<HashMap<Key, Arc<GitToken>>>,
    state: AuthState,
    cursor_key: [u8; 32],
    webhook_key: Option<[u8; 32]>,
    mirror_key: Option<[u8; 32]>,
    s3_key: Option<[u8; 32]>,
    scim_key: Option<blake3::Hash>,
    scim_admission: Semaphore,
    admission: Semaphore,
    logout_admission: Semaphore,
    #[cfg(test)]
    link_commit_fault: std::sync::atomic::AtomicU8,
    #[cfg(test)]
    tenant_sso_commit_fault: std::sync::atomic::AtomicU8,
    #[cfg(test)]
    tenant_credential_commit_fault: std::sync::atomic::AtomicU8,
}

impl Authentication {
    pub(crate) async fn new(
        config: OidcConfig,
        root: &crate::storage_root::StorageRoot,
        cells: Arc<crate::cells::CellClient>,
    ) -> Result<Self, AuthError> {
        if config.scim_token_file.is_some() && config.provider != AuthProvider::Oidc {
            return Err(AuthError::Invalid);
        }
        // This metadata identifies the retained client only. Runtime sign-in
        // resolves tested native connections, never this configuration.
        let reference = |path: &std::path::Path| -> Result<std::path::PathBuf, AuthError> {
            if path.is_absolute() {
                return Ok(path.to_owned());
            }
            Ok(std::env::current_dir()
                .map_err(AuthError::provider)?
                .join(path))
        };
        let issuer = config.issuer.as_str().to_owned();
        let client_id = config.client_id.clone();
        let original_client = match config.provider {
            AuthProvider::Oidc => connections::ClientConfig::Oidc {
                issuer,
                client_id,
                client_secret_file: config
                    .client_secret_file
                    .as_deref()
                    .map(reference)
                    .transpose()?,
            },
            AuthProvider::GitHub => connections::ClientConfig::GitHub {
                issuer,
                client_id,
                client_secret_file: reference(
                    config
                        .client_secret_file
                        .as_deref()
                        .ok_or(AuthError::Invalid)?,
                )?,
                endpoints: config.github.clone().unwrap_or_default(),
            },
        };
        original_client.validate().map_err(|_| AuthError::Invalid)?;
        let scim_key = config
            .scim_token_file
            .as_ref()
            .map(|path| {
                let secret = std::fs::read_to_string(path).map_err(AuthError::provider)?;
                let secret = secret.trim_end_matches(['\r', '\n']);
                if !(32..=512).contains(&secret.len())
                    || !secret.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err(AuthError::Invalid);
                }
                Ok(blake3::hash(secret.as_bytes()))
            })
            .transpose()?;
        let path = config.state_key_file.as_ref().ok_or(AuthError::Invalid)?;
        let secret = std::fs::read(path).map_err(AuthError::provider)?;
        if secret.len() < 32 {
            return Err(AuthError::Invalid);
        }
        let cursor_key = blake3::derive_key("crab http server state key v1", &secret);
        let webhook_key = Some(blake3::derive_key(
            "crab github actions webhook key v1",
            &secret,
        ));
        let mirror_key = Some(blake3::derive_key(
            "crab git mirror credential key v1",
            &secret,
        ));
        let s3_key = Some(blake3::derive_key("crab s3 access key secret v1", &secret));
        let state = AuthState {
            cells,
            public_url: config.public_url.clone(),
            original_client,
            store: root.store.clone(),
            prefix: root.path(".crab/http-server/v2/auth").to_string(),
            logout_prefix: root.path(".crab/http-server/v1/logout-replays").to_string(),
            account_prefix: root.path(".crab/http-server/v2/accounts").to_string(),
            retained_account_prefix: root.path(".crab/http-server/v1/accounts").to_string(),
            scim_prefix: root.path(".crab/http-server/v1/auth").to_string(),
            accounts_prepared: Arc::new(AtomicBool::new(false)),
            require_provisioning: scim_key.is_some(),
            pending_checks: Arc::default(),
        };
        let auth = Self {
            config,
            sessions: Mutex::new(HashMap::new()),
            git_tokens: Mutex::new(HashMap::new()),
            state,
            cursor_key,
            webhook_key,
            mirror_key,
            s3_key,
            scim_key,
            scim_admission: Semaphore::new(4),
            admission: Semaphore::new(8),
            logout_admission: Semaphore::new(4),
            #[cfg(test)]
            link_commit_fault: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            tenant_sso_commit_fault: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            tenant_credential_commit_fault: std::sync::atomic::AtomicU8::new(0),
        };
        auth.refresh_accounts_prepared().await;
        Ok(auth)
    }

    #[cfg(test)]
    pub(crate) async fn replica(
        &self,
        root: &crate::storage_root::StorageRoot,
        cells: Arc<crate::cells::CellClient>,
    ) -> Result<Self, AuthError> {
        Self::new(self.config.clone(), root, cells).await
    }

    pub(crate) fn original_client(&self) -> &connections::ClientConfig {
        &self.state.original_client
    }

    pub(crate) fn cursor_key(&self) -> [u8; 32] {
        self.cursor_key
    }

    pub(crate) fn webhook_key(&self) -> Option<&[u8; 32]> {
        self.webhook_key.as_ref()
    }

    /// Key sealing pull-mirror source credentials; shared by every replica.
    pub(crate) fn mirror_key(&self) -> Option<&[u8; 32]> {
        self.mirror_key.as_ref()
    }

    pub fn origin(&self) -> String {
        self.config.public_url.origin().ascii_serialization()
    }

    pub fn allows_host(&self, host: Option<&str>) -> bool {
        let origin = self.origin();
        origin
            .split_once("://")
            .map(|(_, authority)| Some(authority) == host)
            .unwrap_or(false)
    }

    fn cookie_name(&self, login: bool) -> &'static str {
        match (self.config.public_url.scheme() == "https", login) {
            (true, true) => "__Host-crab_login",
            (true, false) => "__Host-crab_session",
            (false, true) => "crab_login",
            (false, false) => "crab_session",
        }
    }

    fn cookie(
        &self,
        login: bool,
        value: &str,
        lifetime: Duration,
    ) -> Result<HeaderValue, AuthError> {
        let secure = if self.config.public_url.scheme() == "https" {
            "; Secure"
        } else {
            ""
        };
        HeaderValue::from_str(&format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
            self.cookie_name(login),
            lifetime.as_secs()
        ))
        .map_err(AuthError::provider)
    }

    pub async fn principal(&self, headers: &HeaderMap) -> Result<Principal, AuthError> {
        let Some(token) = cookie_value(headers, self.cookie_name(false)) else {
            return Ok(Principal::anonymous());
        };
        Ok(self
            .load_session(key(token))
            .await?
            .map(Principal::user)
            .unwrap_or_else(Principal::anonymous))
    }

    pub(crate) async fn download_principal(
        &self,
        session: Key,
    ) -> Result<Option<Principal>, AuthError> {
        Ok(self.load_session(session).await?.map(Principal::user))
    }

    pub fn accepts_mutation(&self, principal: &Principal, headers: &HeaderMap) -> bool {
        let Some(session) = principal.user_session() else {
            return false;
        };
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        let csrf = headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok());
        origin == Some(self.origin().as_str())
            && csrf.is_some_and(|csrf| {
                blake3::hash(csrf.as_bytes()) == blake3::hash(session.csrf.as_bytes())
            })
    }
}

fn hex_key(key: &Key) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_epoch() -> Result<u64, AuthError> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(AuthError::provider)?
        .as_secs())
}

fn key(value: &str) -> Key {
    *blake3::hash(value.as_bytes()).as_bytes()
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value);
    let value = values.next()?;
    if values.next().is_some() || value.len() > 128 {
        return None;
    }
    Some(value)
}

pub(crate) fn backchannel_logout_path(path: &str) -> bool {
    let Some(value) = path
        .strip_prefix("/auth/connections/")
        .and_then(|p| p.strip_suffix("/backchannel-logout"))
    else {
        return false;
    };
    uuid::Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && value == id.to_string())
}

pub(crate) fn routes() -> axum::Router<std::sync::Arc<crate::server::Server>> {
    use axum::routing::{get, post};

    axum::Router::new()
        .route(
            "/api/git-token",
            post(issue_git_token)
                .delete(revoke_git_tokens)
                .layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .merge(identity_links::routes())
        .merge(tenant_sso::http::routes())
        .merge(tenant_credentials::http::routes())
        .merge(personal_tokens::routes())
        .merge(s3_keys::routes())
        .route("/api/session", get(session))
        .route("/auth/connections", get(connection_choices))
        .route("/auth/connections/{connection}/login", get(login))
        .route("/auth/connections/{connection}/callback", get(callback))
        .route("/auth/connections/{connection}/test", get(begin_test))
        .route("/auth/logout", post(logout))
        .route(
            "/auth/connections/{connection}/backchannel-logout",
            post(backchannel_logout).layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
}

#[cfg(test)]
mod tests;
