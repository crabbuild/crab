//! Account-bound personal access tokens for GitHub-compatible clients.
//!
//! A token acts as its account through the GitHub API and HTTPS Git, never
//! through the browser API. It carries no OIDC group evidence, so only
//! durable individual, organization, and team grants apply. Issuance pins the
//! account revision: suspension or a provisioning change revokes the token for
//! good, exactly like the browser sessions issued before that change.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::{delete, get},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    AuthError, Authentication, Identity, IdentityContext, Principal,
    account_credentials::{Credential, CredentialIssuer, Issuance, Issued, expired, manager},
    key, now_epoch,
};
use crate::{RepositoryAccess, server::Server};

const PREFIX: &str = "crab_pat_";
const RECORD_FORMAT: u8 = 4;

/// A GitHub classic OAuth scope that Crab enforces or explicitly accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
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
    capture: super::CredentialCapture,
    identity: Identity,
    scopes: BTreeSet<Scope>,
}

impl PersonalToken {
    pub(in crate::auth) fn capture(&self) -> &super::CredentialCapture {
        &self.capture
    }

    pub(super) fn identity_context(&self) -> &IdentityContext {
        &self.capture.identity
    }

    pub(super) fn account(&self) -> Uuid {
        self.capture.account
    }

    pub(super) fn active(&self) -> bool {
        !self.capture.account.is_nil() && now_epoch().is_ok_and(|now| now < self.capture.expires_at)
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredToken {
    format: u8,
    id: Uuid,
    account: Uuid,
    digest: String,
    issuer: String,
    subject: String,
    // The issuing session's display name, recorded as attribution fallback
    // like other credentials; Directory profiles still supply public names.
    account_name: String,
    context: IdentityContext,
    name: String,
    scopes: BTreeSet<Scope>,
    created_at: u64,
    expires_at: u64,
    account_revision: u64,
    provisioning_revision: u64,
}

/// What an account sees about one of its tokens; the secret is never stored.
#[derive(Serialize)]
pub(crate) struct TokenSummary {
    id: Uuid,
    name: String,
    scopes: Vec<&'static str>,
    created_at: u64,
    expires_at: u64,
    expired: bool,
}

impl From<&StoredToken> for TokenSummary {
    fn from(token: &StoredToken) -> Self {
        Self {
            id: token.id,
            name: token.name.clone(),
            scopes: token.scopes.iter().map(|scope| scope.as_str()).collect(),
            created_at: token.created_at,
            expires_at: token.expires_at,
            expired: expired(token.expires_at),
        }
    }
}

impl Credential for StoredToken {
    const RECORDS: &'static str = "connection-personal-tokens";
    const INDEX: &'static str = "connection-personal-token-index";

    fn personal_credential(&self) -> super::PersonalCredential {
        super::PersonalCredential::PersonalToken { id: self.id }
    }
    fn repository_ceiling(&self) -> Option<RepositoryAccess> {
        self.scopes
            .contains(&Scope::Repo)
            .then_some(RepositoryAccess::Admin)
    }
    fn organization_read(&self) -> bool {
        self.scopes.contains(&Scope::ReadOrg)
    }
    fn capture_material(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&(&self.scopes, &self.digest))
    }

    fn issued(&self) -> Issued<'_> {
        Issued {
            current: self.format == RECORD_FORMAT,
            id: self.id,
            account: self.account,
            issuer: &self.issuer,
            subject: &self.subject,
            context: &self.context,
            created_at: self.created_at,
            expires_at: self.expires_at,
            account_revision: self.account_revision,
            provisioning_revision: self.provisioning_revision,
        }
    }
}

pub(super) fn recognizes(secret: &str) -> bool {
    secret.starts_with(PREFIX)
}

fn parse(token: &str) -> Option<Uuid> {
    let (id, secret) = token.strip_prefix(PREFIX)?.split_once('.')?;
    blake3::Hash::from_hex(secret).ok()?;
    Uuid::parse_str(id).ok().filter(|id| !id.is_nil())
}

impl Authentication {
    /// Verifies a presented token against its record and the account's
    /// current lifecycle revision.
    pub(super) async fn verify_personal_token(
        &self,
        token: &str,
    ) -> Result<Option<Principal>, AuthError> {
        let Some(id) = parse(token) else {
            return Ok(None);
        };
        let Some(record) = self.state.live_credential::<StoredToken>(id).await? else {
            return Ok(None);
        };
        // `blake3::Hash` equality is constant time.
        if blake3::Hash::from_hex(&record.digest).ok() != Some(blake3::Hash::from_bytes(key(token)))
        {
            return Ok(None);
        }
        let Some(capture) = super::CredentialCapture::from_record(&record, &self.cursor_key())?
        else {
            return Ok(None);
        };
        let token = PersonalToken {
            capture,
            identity: Identity {
                issuer: record.issuer,
                subject: record.subject,
                name: record.account_name,
            },
            scopes: record.scopes,
        };
        Ok(Some(Principal::token(Arc::new(token))))
    }

    async fn create_personal_token(
        &self,
        issuer: &CredentialIssuer<'_>,
        request: CreateRequest,
    ) -> Result<Created, AuthError> {
        let scopes: BTreeSet<Scope> = request
            .scopes
            .iter()
            .map(|scope| Scope::parse(scope).ok_or(AuthError::Invalid))
            .collect::<Result<_, _>>()?;
        let Issuance {
            id,
            account,
            issuer,
            subject,
            account_name,
            context,
            name,
            created_at,
            expires_at,
            account_revision,
            provisioning_revision,
        } = self
            .state
            .issue::<StoredToken>(issuer, &request.name, request.expires_in_days)
            .await?;
        let secret = blake3::Hash::from_bytes(rand::random());
        let token = format!("{PREFIX}{}.{secret}", id.simple());
        let record = StoredToken {
            format: RECORD_FORMAT,
            id,
            account,
            digest: blake3::Hash::from_bytes(key(&token)).to_hex().to_string(),
            issuer,
            subject,
            account_name,
            context,
            name,
            scopes,
            created_at,
            expires_at,
            account_revision,
            provisioning_revision,
        };
        self.state.store_credential(&record).await?;
        Ok(Created {
            token,
            summary: TokenSummary::from(&record),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    name: String,
    scopes: Vec<String>,
    expires_in_days: Option<u64>,
}

#[derive(Serialize)]
struct Created {
    token: String,
    #[serde(flatten)]
    summary: TokenSummary,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/personal-access-tokens",
            get(list).post(create).layer(DefaultBodyLimit::max(2048)),
        )
        .route("/api/personal-access-tokens/{id}", delete(revoke))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Vec<TokenSummary>>, AuthError> {
    let (auth, issuer) = manager(&server, &principal).await?;
    let tokens = auth
        .state
        .list_credentials::<StoredToken>(issuer.account())
        .await?;
    Ok(Json(tokens.iter().map(TokenSummary::from).collect()))
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<CreateRequest>,
) -> Result<(StatusCode, Json<Created>), AuthError> {
    let (auth, issuer) = manager(&server, &principal).await?;
    let created = auth.create_personal_token(&issuer, request).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AuthError> {
    let (auth, issuer) = manager(&server, &principal).await?;
    auth.state
        .revoke_credential::<StoredToken>(issuer.account(), id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
