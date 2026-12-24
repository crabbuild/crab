use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) mod account_credentials;
mod accounts;
pub(crate) mod automation;
mod backchannel_logout;
pub(crate) mod deploy_tokens;
pub(crate) mod device;
mod flows;
mod git_tokens;
mod http;
pub(crate) mod personal_tokens;
pub(crate) mod s3_keys;
pub(crate) mod scim;
mod session_state;
mod state;
pub(crate) mod tenant_access;
use session_state::IdentitySessionMarker;
mod transport;
pub(crate) use accounts::AccountState;
pub(crate) use accounts::audit::ReconcileProgress;
use backchannel_logout::backchannel_logout;
use git_tokens::{issue_git_token, revoke_git_tokens};
#[cfg(test)]
pub(crate) use http::{SessionIdentity, SessionMode, SessionResponse};
use http::{callback, login, logout, session};
pub(crate) use state::GroupEvidence;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{AuthProvider, OidcConfig, RepositoryAccess};
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_storage::{StorageError, Store};
use openidconnect::{ClientSecret, Nonce, PkceCodeVerifier};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, OnceCell, Semaphore};
use transport::DiscoveredOidc;

mod oidc;
use oidc::Client;

type Key = [u8; 32];
const FLOW_LIFETIME: Duration = Duration::from_secs(600);
const SESSION_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const GROUP_SESSION_LIFETIME: Duration = Duration::from_secs(15 * 60);
const STATE_CAS_ATTEMPTS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub(crate) enum AuthError {
    #[error("sign-in suspended")]
    Suspended,
    #[error("account state changed")]
    AccountChanged,
    #[error("invalid or expired sign-in")]
    Invalid,
    #[error("repository access denied")]
    Forbidden,
    #[error("identity claims failed verification")]
    Verification(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("sign-in capacity exceeded")]
    Busy,
    #[error("security audit delivery is pending")]
    AuditPending,
    #[error("legacy provider logout outcome is uncertain")]
    LegacyLogoutUncertain,
    #[error("credential request conflicts with its captured input")]
    CredentialConflict,
    #[error("credential inventory is at capacity")]
    CredentialCapacity,
    #[error("credential authority or inventory is inconsistent")]
    CredentialIntegrity,
    #[error("credential state encoding is invalid")]
    CredentialEncoding(#[source] serde_json::Error),
    #[error("credential preparation and a matching persistent state key are required")]
    CredentialPreparation,
    #[error("credential preparation requires operator review")]
    CredentialPreparationIssue(#[source] Box<account_credentials::preparation::Problem>),
    #[error("credential mutation outcome is uncertain")]
    CredentialUncertain(#[source] Box<AuthError>),
    #[error("feature not enabled")]
    Disabled,
    #[error("repository authorization unavailable")]
    Authority(#[source] Box<crate::app::Error>),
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
        let retry = matches!(self, Self::AuditPending);
        let (status, code, message) = match self {
            Self::Suspended => (
                StatusCode::FORBIDDEN,
                "account_suspended",
                "This account is suspended.",
            ),
            Self::AccountChanged => (
                StatusCode::CONFLICT,
                "account_changed",
                "Account state changed. Read the current revision before retrying.",
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "repository_access_denied",
                "You do not have the requested repository access.",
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
            Self::AuditPending => (
                StatusCode::SERVICE_UNAVAILABLE,
                "security_audit_pending",
                "Security-event delivery is pending. Retry after it becomes available.",
            ),
            Self::LegacyLogoutUncertain => (
                StatusCode::CONFLICT,
                "logout_outcome_uncertain",
                "This historical logout requires operator review; it cannot be resumed.",
            ),
            Self::CredentialConflict => (
                StatusCode::CONFLICT,
                "credential_request_conflict",
                "This credential request differs from its original input or sign-in.",
            ),
            Self::CredentialCapacity => (
                StatusCode::TOO_MANY_REQUESTS,
                "credential_capacity",
                "Resolve pending requests or wait for acknowledged revocation cleanup before issuing another.",
            ),
            Self::CredentialIntegrity | Self::CredentialEncoding(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "credential_inventory_unavailable",
                "Credential inventory requires operator review.",
            ),
            Self::CredentialPreparation | Self::CredentialPreparationIssue(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "credential_preparation_required",
                "Credential issuance requires operator preparation.",
            ),
            Self::CredentialUncertain(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "credential_outcome_uncertain",
                "Inspect or cancel this exact credential request before creating a new one.",
            ),
            Self::Disabled => (
                StatusCode::NOT_FOUND,
                "not_enabled",
                "This feature is not enabled on this server.",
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
        let mut response = (
            status,
            Json(json!({"error":{"code":code,"message":message}})),
        )
            .into_response();
        if retry {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct Identity {
    pub issuer: String,
    pub subject: String,
    pub name: String,
}

pub(crate) struct Session {
    sign_in_id: uuid::Uuid,
    identity: Identity,
    github_login: Option<String>,
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    session_key: Key,
    revoked: AtomicBool,
}

impl Session {
    fn active(&self) -> bool {
        self.expires_at > now_epoch().unwrap_or(u64::MAX) && !self.revoked.load(Ordering::Acquire)
    }
}

pub(crate) struct GitToken {
    /// Names its stored record.
    key: Key,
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

mod principal;
pub(crate) use principal::Principal;

// Ordinary login keeps the tagged release's string destination. A provider
// check is a distinct object so an older replica cannot issue a session for it.
#[derive(Clone, Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
enum Destination {
    Login(String),
    ProviderCheck {
        configuration: [u8; 32],
    },
    Tenant {
        tenant: uuid::Uuid,
        sign_in: uuid::Uuid,
        selection: [u8; 32],
    },
}

struct Flow {
    provider: AuthProvider,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    return_to: Destination,
    expires_at: u64,
}

#[derive(Clone)]
struct AuthState {
    store: Store,
    prefix: String,
    account_prefix: String,
    require_provisioning: bool,
    session_preparation_scan: Arc<Mutex<session_state::preparation::Scan>>,
    account_audit_scan: Arc<Mutex<accounts::AccountAuditScan>>,
    account_audit_preparation_scan: Arc<Mutex<accounts::AccountAuditScan>>,
    credential_preparation_scan: Arc<Mutex<account_credentials::preparation::Scan>>,
    credentials_prepared: Arc<AtomicBool>,
    known_credentials: Arc<Mutex<account_credentials::KnownCredentials>>,
    flow_preparation_scan: Arc<Mutex<flows::Scan>>,
    pending_checks: Arc<Mutex<HashMap<Key, futures_util::future::WeakShared<SessionCheck>>>>,
}

// Shared verification must not publish a mutable cache entry. A newer check
// can revoke a cached session while an earlier batch still has waiting callers.
struct VerifiedSession {
    sign_in_id: uuid::Uuid,
    identity: Identity,
    github_login: Option<String>,
    account_revision: u64,
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    git_tokens: Vec<(Key, [u8; 32])>,
}

type SessionCheck = futures_util::future::BoxFuture<'static, Option<Arc<VerifiedSession>>>;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredSession {
    format: u32,
    sign_in_id: uuid::Uuid,
    identity: Identity,
    // Omit the field for earlier sessions to preserve their parent digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    github_login: Option<String>,
    account_revision: u64,
    session_generation: u64,
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredGitToken {
    format: u8,
    audit_id: uuid::Uuid,
    sign_in_id: uuid::Uuid,
    repository_id: uuid::Uuid,
    session_key: Key,
    owner: String,
    repository: String,
    access: RepositoryAccess,
    close_related_issues: bool,
    expires_at: u64,
}

#[derive(Default)]
struct GitTokenCache {
    entries: HashMap<Key, state::Checked<Arc<GitToken>>>,
    capture: Arc<()>,
}

pub(crate) struct Authentication {
    config: OidcConfig,
    secret: Option<ClientSecret>,
    http: reqwest::Client,
    oidc: OnceCell<DiscoveredOidc>,
    sessions: Mutex<HashMap<Key, Arc<Session>>>,
    git_tokens: Mutex<GitTokenCache>,
    personal_checks: Mutex<personal_tokens::Checks>,
    state: AuthState,
    cursor_key: [u8; 32],
    webhook_key: Option<[u8; 32]>,
    mirror_key: Option<[u8; 32]>,
    s3_key: Option<[u8; 32]>,
    /// Signs the Xet access tokens and fetch URLs of the Hugging Face listener.
    xet_key: Option<[u8; 32]>,
    credential_key: Option<[u8; 32]>,
    scim_key: Option<blake3::Hash>,
    device_admission: Mutex<device::Admission>,
    scim_admission: Semaphore,
    admission: Semaphore,
    logout_admission: Semaphore,
}

impl Authentication {
    pub(crate) fn new(
        config: OidcConfig,
        root: &crate::storage_root::StorageRoot,
    ) -> Result<Self, AuthError> {
        if config.scim_token_file.is_some() && config.provider != AuthProvider::Oidc {
            return Err(AuthError::Invalid);
        }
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
        let state = AuthState {
            store: root.store.clone(),
            prefix: root.path(".crab/http-server/v1/auth").to_string(),
            account_prefix: root.path(".crab/http-server/v1/accounts").to_string(),
            require_provisioning: scim_key.is_some(),
            session_preparation_scan: Arc::default(),
            account_audit_scan: Arc::default(),
            account_audit_preparation_scan: Arc::default(),
            pending_checks: Arc::default(),
            credential_preparation_scan: Arc::default(),
            credentials_prepared: Arc::default(),
            known_credentials: Arc::default(),
            flow_preparation_scan: Arc::default(),
        };
        let secret = config
            .client_secret_file
            .as_ref()
            .map(|path| {
                let text = std::fs::read_to_string(path).map_err(AuthError::provider)?;
                let text = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix('\n'))
                    .unwrap_or(&text);
                if text.is_empty() {
                    return Err(AuthError::Invalid);
                }
                Ok(ClientSecret::new(text.to_owned()))
            })
            .transpose()?;
        let (cursor_key, webhook_key, mirror_key, s3_key, credential_key, xet_key) =
            match &config.state_key_file {
                Some(path) => {
                    let secret = std::fs::read(path).map_err(AuthError::provider)?;
                    if secret.len() < 32 {
                        return Err(AuthError::Invalid);
                    }
                    (
                        blake3::derive_key("crab http server state key v1", &secret),
                        Some(blake3::derive_key(
                            "crab github actions webhook key v1",
                            &secret,
                        )),
                        Some(blake3::derive_key(
                            "crab git mirror credential key v1",
                            &secret,
                        )),
                        Some(blake3::derive_key("crab s3 access key secret v1", &secret)),
                        Some(blake3::derive_key(
                            "crab account credential identifiers v2",
                            &secret,
                        )),
                        Some(blake3::derive_key(
                            "crab hugging face xet token v1",
                            &secret,
                        )),
                    )
                }
                None => (rand::random(), None, None, None, None, None),
            };
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(AuthError::provider)?;
        Ok(Self {
            config,
            secret,
            http,
            oidc: OnceCell::new(),
            sessions: Mutex::new(HashMap::new()),
            git_tokens: Mutex::default(),
            personal_checks: Mutex::default(),
            state,
            cursor_key,
            webhook_key,
            mirror_key,
            s3_key,
            credential_key,
            xet_key,
            scim_key,
            device_admission: Mutex::default(),
            scim_admission: Semaphore::new(4),
            admission: Semaphore::new(8),
            logout_admission: Semaphore::new(4),
        })
    }

    fn can_sign_up(&self) -> bool {
        self.oidc.get().is_some_and(|oidc| oidc.can_sign_up)
    }

    pub(crate) fn is_oidc(&self) -> bool {
        self.config.provider == AuthProvider::Oidc
    }

    pub(crate) fn issuer(&self) -> &str {
        self.config.issuer.as_str()
    }

    pub(crate) fn cursor_key(&self) -> [u8; 32] {
        self.cursor_key
    }

    pub(crate) fn credential_key(&self) -> Option<[u8; 32]> {
        self.credential_key
    }

    pub(crate) async fn verify_oci_personal_token(&self, token: &str) -> Option<Principal> {
        self.verify_personal_token(token).await
    }

    /// The key of Hugging Face Xet tokens; present with a shared state key.
    pub(crate) fn xet_key(&self) -> Option<&[u8; 32]> {
        self.xet_key.as_ref()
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

    pub async fn principal(&self, headers: &HeaderMap) -> Principal {
        let Some(token) = cookie_value(headers, self.cookie_name(false)) else {
            return Principal::anonymous();
        };
        self.load_session(key(token))
            .await
            .map(Principal::user)
            .unwrap_or(Principal::anonymous())
    }

    pub(crate) async fn download_principal(&self, session: Key) -> Option<Principal> {
        self.load_session(session).await.map(Principal::user)
    }

    pub fn accepts_mutation(
        &self,
        principal: &Principal,
        headers: &HeaderMap,
        forwarded: bool,
    ) -> bool {
        let Some(session) = principal.user_session() else {
            return false;
        };
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        let csrf = headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok());
        let expected = headers
            .get(header::HOST)
            .filter(|_| forwarded)
            .and_then(|host| host.to_str().ok())
            .map_or_else(
                || self.origin(),
                |host| format!("{}://{host}", self.config.public_url.scheme()),
            );
        origin == Some(expected.as_str())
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

pub(crate) fn routes() -> axum::Router<std::sync::Arc<crate::server::Server>> {
    use axum::routing::{get, post};

    axum::Router::new()
        .route(
            "/api/git-token",
            post(issue_git_token)
                .delete(revoke_git_tokens)
                .layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .merge(device::routes())
        .merge(personal_tokens::routes())
        .merge(s3_keys::routes())
        .route("/api/session", get(session))
        .route("/auth/login", get(login))
        .route("/auth/qualify", get(http::qualify))
        .route("/auth/tenants/{tenant}/sso", get(http::tenant_sso::start))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
        .route(
            "/auth/backchannel-logout",
            post(backchannel_logout).layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
}

#[cfg(test)]
mod tests;
