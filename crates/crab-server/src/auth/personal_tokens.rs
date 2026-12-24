//! Account-bound personal access tokens for GitHub-compatible clients.
//!
//! A token acts as its account through the GitHub API and HTTPS Git, never
//! through the browser API. It carries no OIDC group evidence, so only
//! durable individual, organization, and team grants apply. Issuance pins the
//! account revision: suspension or a provisioning change revokes the token for
//! good, exactly like the browser sessions issued before that change.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Weak},
    time::Instant,
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    AuthError, Authentication, Identity, Principal,
    account_credentials::{
        self as credentials, AccountCredentialRequestStatus, Family, Input, SecretMaterial, manager,
    },
    key, now_epoch,
    state::Checked,
};
use crate::{RepositoryAccess, server::Server};

const PREFIX: &str = "crab_pat_";

/// A GitHub classic OAuth scope that Crab enforces or explicitly accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "PersonalTokenScope"))]
pub(crate) enum Scope {
    /// Repository access bounded by the account's own current role. Without
    /// it a token reads public repositories only.
    #[serde(rename = "repo")]
    Repo,
    /// Organization and team membership reads.
    #[serde(rename = "read:org")]
    ReadOrg,
    /// Repository deletion, which also requires an administrator role.
    #[serde(rename = "delete_repo")]
    DeleteRepo,
    /// Accepted for GitHub CLI's default request. Crab has no workflow files
    /// behind this scope and grants nothing for it.
    #[serde(rename = "workflow")]
    Workflow,
    /// Accepted for GitHub CLI's default request. Crab has no gists.
    #[serde(rename = "gist")]
    Gist,
}

impl Scope {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::ReadOrg => "read:org",
            Self::DeleteRepo => "delete_repo",
            Self::Workflow => "workflow",
            Self::Gist => "gist",
        }
    }

    /// Parses a requested scope. Write and admin organization scopes imply
    /// the read scope, which is the only organization capability exposed.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "repo" => Some(Self::Repo),
            "read:org" | "write:org" | "admin:org" => Some(Self::ReadOrg),
            "delete_repo" => Some(Self::DeleteRepo),
            "workflow" => Some(Self::Workflow),
            "gist" => Some(Self::Gist),
            _ => None,
        }
    }
}

/// A verified token bound to one account and request.
pub(crate) struct PersonalToken {
    id: Uuid,
    identity: Identity,
    scopes: BTreeSet<Scope>,
    expires_at: u64,
}

impl PersonalToken {
    pub(crate) fn grant_identity(&self) -> (Uuid, u64) {
        (self.id, self.expires_at)
    }

    pub(super) fn active(&self) -> bool {
        now_epoch().is_ok_and(|now| now < self.expires_at)
    }

    pub(super) fn identity(&self) -> &Identity {
        &self.identity
    }

    pub(crate) fn has(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// The `X-OAuth-Scopes` value GitHub clients use to check capabilities.
    pub(crate) fn scope_header(&self) -> String {
        self.scopes
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The highest repository role this token may exercise, or `None` when
    /// it may only read public repositories.
    pub(super) fn ceiling(&self) -> Option<RepositoryAccess> {
        self.has(Scope::Repo).then_some(RepositoryAccess::Admin)
    }
}

/// A non-secret personal-token admission or issue summary.
#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct PersonalTokenSummary {
    id: Uuid,
    name: String,
    scopes: Vec<Scope>,
    created_at: u64,
    expires_at: u64,
    expired: bool,
}

impl TryFrom<credentials::Summary> for PersonalTokenSummary {
    type Error = AuthError;

    fn try_from(value: credentials::Summary) -> Result<Self, Self::Error> {
        let credentials::Scope::PersonalToken(scopes) = value.scope else {
            return Err(AuthError::CredentialIntegrity);
        };
        Ok(Self {
            id: value.id,
            name: value.name,
            scopes: scopes.into_iter().collect(),
            created_at: value.created_at,
            expires_at: value.expires_at,
            expired: now_epoch().is_ok_and(|now| now >= value.expires_at),
        })
    }
}

/// An exact browser issuance intent bound to its original sign-in.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct PersonalTokenCreateRequest {
    pub(crate) name: String,
    pub(crate) scopes: Vec<String>,
    pub(crate) expires_in_days: Option<u64>,
    pub(crate) request_id: Uuid,
    pub(crate) expected_sign_in_id: Uuid,
}

impl PersonalTokenCreateRequest {
    fn input(&self) -> Result<Input, AuthError> {
        let scopes = self
            .scopes
            .iter()
            .map(|scope| Scope::parse(scope).ok_or(AuthError::Invalid))
            .collect::<Result<_, _>>()?;
        Input::new(
            self.request_id,
            self.expected_sign_in_id,
            &self.name,
            self.expires_in_days,
            credentials::Scope::PersonalToken(scopes),
        )
    }
}

/// The original invocation's one-time personal-token result.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct CreatedPersonalToken {
    token: String,
    #[serde(flatten)]
    summary: PersonalTokenSummary,
}

/// A one-time issue result or non-secret historical request status.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum PersonalTokenCreation {
    Issued {
        credential: CreatedPersonalToken,
    },
    Existing {
        request: AccountCredentialRequestStatus,
    },
}

/// A complete bounded inventory or explicit missing index.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum PersonalTokenInventory {
    Missing,
    Ready {
        items: Vec<PersonalTokenSummary>,
        pending: Vec<PersonalTokenSummary>,
    },
}

pub(super) fn recognizes(secret: &str) -> bool {
    secret.starts_with(PREFIX)
}

fn parse(token: &str) -> Option<Uuid> {
    let (id, secret) = token.strip_prefix(PREFIX)?.split_once('.')?;
    blake3::Hash::from_hex(secret).ok()?;
    Uuid::parse_str(id).ok().filter(|id| !id.is_nil())
}

type Check = tokio::sync::OnceCell<Option<credentials::LiveCredential>>;

#[derive(Default)]
pub(super) struct Checks {
    /// Checks that have not read storage yet.
    pending: HashMap<Uuid, Weak<Check>>,
    /// Successful checks that later requests may still rely on.
    passed: HashMap<Uuid, Checked<Arc<Check>>>,
}

impl Authentication {
    async fn live_personal_token(
        &self,
        id: Uuid,
    ) -> Result<Option<credentials::LiveCredential>, AuthError> {
        self.require_credential_preparation().await?;
        self.state
            .live_credential(self.issuer(), Family::PersonalToken, id)
            .await
    }

    pub(super) async fn verify_personal_token(&self, token: &str) -> Option<Principal> {
        let id = parse(token)?;
        // Only the public credential ID indexes enrollment. A caller knowing
        // that ID must still prove the secret independently of every peer.
        let check = self.check_personal_token(id).await;
        let record = check.get()?.as_ref()?;
        let SecretMaterial::PersonalToken { digest } = record.material else {
            return None;
        };
        if blake3::Hash::from_bytes(digest) != blake3::Hash::from_bytes(key(token)) {
            return None;
        }
        personal_principal(id, record)
    }

    /// Whether a token that a request has already proven is still in force.
    pub(super) async fn is_personal_token_live(&self, token: &PersonalToken) -> bool {
        let check = self.check_personal_token(token.id).await;
        check.get().is_some_and(Option::is_some)
    }

    async fn check_personal_token(&self, id: Uuid) -> Arc<Check> {
        let group = {
            let mut checks = self.personal_checks.lock().await;
            let passed = checks.passed.get(&id).filter(|check| check.is_current());
            if let Some(passed) = passed {
                Arc::clone(&passed.value)
            } else if let Some(group) = checks.pending.get(&id).and_then(Weak::upgrade) {
                group
            } else {
                let pending = &mut checks.pending;
                let group = Arc::new(Check::new());
                if pending.len() >= 4096 {
                    pending.retain(|_, check| check.strong_count() != 0);
                }
                if pending.len() < 4096 {
                    pending.insert(id, Arc::downgrade(&group));
                }
                group
            }
        };
        group
            .get_or_init(|| async {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                // Close before the first authority read. Cancellation may elect
                // a replacement after another group has already registered.
                {
                    let pending = &mut self.personal_checks.lock().await.pending;
                    if pending
                        .get(&id)
                        .is_some_and(|entry| entry.as_ptr() == Arc::as_ptr(&group))
                    {
                        pending.remove(&id);
                    }
                }
                let started = Instant::now();
                let record = self.live_personal_token(id).await.ok().flatten()?;
                let passed = &mut self.personal_checks.lock().await.passed;
                passed.retain(|_, check| check.is_current());
                if passed.len() < 4096 {
                    let value = Arc::clone(&group);
                    passed.insert(id, Checked { value, started });
                }
                Some(record)
            })
            .await;
        group
    }

    /// LFS clients PUT to the advertised URL without sending their PAT.
    pub(crate) fn sign_hub_lfs_action(
        &self,
        principal: &Principal,
        repository: Uuid,
        pointer: &crab_git::LfsPointer,
        upload: bool,
    ) -> Option<String> {
        let token = principal.personal_token()?;
        let expires = token.expires_at.min(now_epoch().ok()?.saturating_add(300));
        let signature = lfs_action_mac(
            self.xet_key()?,
            repository,
            pointer,
            upload,
            token.id,
            expires,
        );
        Some(format!(
            "{}.{expires}.{}",
            token.id.simple(),
            signature.to_hex()
        ))
    }

    pub(crate) async fn verify_hub_lfs_action(
        &self,
        grant: &str,
        repository: Uuid,
        pointer: &crab_git::LfsPointer,
        upload: bool,
    ) -> Option<Principal> {
        let (id, grant) = grant.split_once('.')?;
        let (expires, signature) = grant.split_once('.')?;
        let id = Uuid::parse_str(id).ok()?;
        let expires = expires.parse().ok()?;
        if now_epoch().ok()? >= expires
            || blake3::Hash::from_hex(signature).ok()?
                != lfs_action_mac(self.xet_key()?, repository, pointer, upload, id, expires)
        {
            return None;
        }
        self.personal_token_grant(id).await.ok()?
    }

    /// Resolves a PAT identity already authenticated by a signed, scoped action.
    pub(crate) async fn personal_token_grant(
        &self,
        id: Uuid,
    ) -> Result<Option<Principal>, AuthError> {
        Ok(self
            .live_personal_token(id)
            .await?
            .and_then(|record| personal_principal(id, &record)))
    }
}

fn personal_principal(id: Uuid, record: &credentials::LiveCredential) -> Option<Principal> {
    if record.expires_at <= now_epoch().ok()? {
        return None;
    }
    let credentials::Scope::PersonalToken(scopes) = &record.scope else {
        return None;
    };
    Some(Principal::token(Arc::new(PersonalToken {
        id,
        identity: record.identity.clone(),
        scopes: scopes.clone(),
        expires_at: record.expires_at,
    })))
}

// All fields after the protocol tag have fixed widths.
fn lfs_action_mac(
    key: &[u8; 32],
    repository: Uuid,
    pointer: &crab_git::LfsPointer,
    upload: bool,
    credential: Uuid,
    expires: u64,
) -> blake3::Hash {
    blake3::Hasher::new_keyed(key)
        .update(b"crab/HF LFS action/v1")
        .update(repository.as_bytes())
        .update(&pointer.oid)
        .update(&pointer.size.to_le_bytes())
        .update(&[u8::from(upload)])
        .update(credential.as_bytes())
        .update(&expires.to_le_bytes())
        .finalize()
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/personal-access-tokens", get(list).post(create))
        .route("/api/personal-access-tokens/{id}", delete(revoke))
        .route("/api/personal-access-tokens/requests/status", post(status))
        .route("/api/personal-access-tokens/requests/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(2048))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<PersonalTokenInventory>, AuthError> {
    let (auth, identity, _) = manager(&server, &principal).await?;
    let inventory = match auth
        .credential_inventory(&identity, Family::PersonalToken)
        .await?
    {
        None => PersonalTokenInventory::Missing,
        Some(inventory) => PersonalTokenInventory::Ready {
            items: inventory
                .issued
                .into_iter()
                .map(PersonalTokenSummary::try_from)
                .collect::<Result<_, _>>()?,
            pending: inventory
                .pending
                .into_iter()
                .map(PersonalTokenSummary::try_from)
                .collect::<Result<_, _>>()?,
        },
    };
    Ok(Json(inventory))
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<PersonalTokenCreateRequest>,
) -> Result<(StatusCode, Json<PersonalTokenCreation>), AuthError> {
    let (auth, _, session) = manager(&server, &principal).await?;
    match issue(auth, session, &request).await? {
        credentials::authority::Creation::Issued(value) => Ok((
            StatusCode::CREATED,
            Json(PersonalTokenCreation::Issued {
                credential: CreatedPersonalToken {
                    token: value.secret,
                    summary: value.summary.try_into()?,
                },
            }),
        )),
        credentials::authority::Creation::Existing(request) => Ok((
            StatusCode::OK,
            Json(PersonalTokenCreation::Existing { request }),
        )),
    }
}

pub(super) async fn issue(
    auth: &Authentication,
    session: &super::Session,
    request: &PersonalTokenCreateRequest,
) -> Result<credentials::authority::Creation, AuthError> {
    auth.issue_credential(&session.identity, session, request.input()?, |id| {
        let token = format!(
            "{PREFIX}{}.{}",
            id.simple(),
            blake3::Hash::from_bytes(rand::random())
        );
        (
            SecretMaterial::PersonalToken {
                digest: key(&token),
            },
            token,
        )
    })
    .await
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<PersonalTokenCreateRequest>,
) -> Result<Json<AccountCredentialRequestStatus>, AuthError> {
    let (auth, identity, _) = manager(&server, &principal).await?;
    Ok(Json(
        auth.credential_status(&identity, &request.input()?).await?,
    ))
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<PersonalTokenCreateRequest>,
) -> Result<Json<AccountCredentialRequestStatus>, AuthError> {
    let (auth, identity, session) = manager(&server, &principal).await?;
    Ok(Json(
        auth.cancel_credential(&identity, session, &request.input()?)
            .await?,
    ))
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AuthError> {
    let (auth, identity, session) = manager(&server, &principal).await?;
    auth.delete_credential(&identity, session, Family::PersonalToken, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
