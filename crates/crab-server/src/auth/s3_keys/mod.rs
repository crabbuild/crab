//! Account-bound S3 access keys.
//!
//! A key acts as its account through the S3 listener only, with individual,
//! organization, and team grants and no identity-provider group claims. Its
//! scope caps that role at read or write.
//!
//! SigV4 derives signing keys from the secret itself, so the server must know
//! each secret; a digest cannot verify a signature. The server derives every
//! secret from a random per-key salt with a key derived from
//! `auth.state_key_file`, so storage never holds a secret and every replica
//! derives the same one. Without a state key the server issues no keys.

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
    AuthError, Authentication, Identity, Principal,
    account_credentials::{Credential, CredentialIssuer, Issuance, Issued, expired, manager},
    now_epoch,
};
use crate::{RepositoryAccess, server::Server};

const RECORD_FORMAT: u8 = 3;
const ACCESS_KEY_PREFIX: &str = "CRAB";
const SECRET_BYTES: usize = 20;

/// The most a key may do with the repositories its account reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Read,
    Write,
}

/// A verified S3 access key acting for one account.
pub(crate) struct S3Key {
    account: Uuid,
    identity: Identity,
    scope: Scope,
    expires_at: u64,
}

impl S3Key {
    pub(super) fn account(&self) -> Uuid {
        self.account
    }

    pub(super) fn active(&self) -> bool {
        !self.account.is_nil() && now_epoch().is_ok_and(|now| now < self.expires_at)
    }

    pub(super) fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The highest repository role this key may exercise.
    pub(super) fn ceiling(&self) -> RepositoryAccess {
        match self.scope {
            Scope::Read => RepositoryAccess::Read,
            Scope::Write => RepositoryAccess::Admin,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredKey {
    format: u8,
    id: Uuid,
    account: Uuid,
    /// Public input to the secret derivation. A key recreated under the same
    /// ID gets a new salt, so a revoked secret never becomes valid again.
    salt: String,
    issuer: String,
    subject: String,
    account_name: String,
    name: String,
    scope: Scope,
    created_at: u64,
    expires_at: u64,
    account_revision: u64,
    provisioning_revision: u64,
}

impl Credential for StoredKey {
    const RECORDS: &'static str = "account-s3-keys";
    const INDEX: &'static str = "account-s3-key-index";

    fn issued(&self) -> Issued<'_> {
        Issued {
            current: self.format == RECORD_FORMAT,
            id: self.id,
            account: self.account,
            issuer: &self.issuer,
            subject: &self.subject,
            created_at: self.created_at,
            expires_at: self.expires_at,
            account_revision: self.account_revision,
            provisioning_revision: self.provisioning_revision,
        }
    }
}

/// What an account sees about one of its keys; never the secret.
#[derive(Serialize)]
pub(crate) struct KeySummary {
    access_key_id: String,
    name: String,
    scope: Scope,
    created_at: u64,
    expires_at: u64,
    expired: bool,
}

impl From<&StoredKey> for KeySummary {
    fn from(key: &StoredKey) -> Self {
        Self {
            access_key_id: access_key_id(key.id),
            name: key.name.clone(),
            scope: key.scope,
            created_at: key.created_at,
            expires_at: key.expires_at,
            expired: expired(key.expires_at),
        }
    }
}

/// An AWS-shaped access key ID (`[A-Z0-9]`, 16-128 characters) naming a key.
fn access_key_id(id: Uuid) -> String {
    format!("{ACCESS_KEY_PREFIX}{}", id.simple()).to_ascii_uppercase()
}

fn parse_access_key_id(value: &str) -> Option<Uuid> {
    let hex = value.strip_prefix(ACCESS_KEY_PREFIX)?;
    // Only the canonical spelling names a key; lowercase digits would let one
    // key answer to many IDs.
    if hex.len() != 32 || hex.bytes().any(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    Uuid::try_parse(hex).ok().filter(|id| !id.is_nil())
}

/// Derives a key's secret: 160 bits as 40 hexadecimal characters.
fn secret(derivation: &[u8; 32], key: &StoredKey) -> String {
    let mut hasher = blake3::Hasher::new_keyed(derivation);
    hasher.update(key.id.as_bytes());
    hasher.update(key.salt.as_bytes());
    let mut secret = [0u8; SECRET_BYTES];
    hasher.finalize_xof().fill(&mut secret);
    secret.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Authentication {
    /// Resolves an access key for signature verification: its secret and the
    /// principal it acts as, or `None` for an unknown, expired, or revoked key.
    pub(crate) async fn s3_credential(
        &self,
        access_key_id: &str,
    ) -> Result<Option<(String, Principal)>, AuthError> {
        let (Some(derivation), Some(id)) =
            (self.s3_key.as_ref(), parse_access_key_id(access_key_id))
        else {
            return Ok(None);
        };
        let Some(record) = self
            .state
            .live_credential::<StoredKey>(self.issuer(), id)
            .await?
        else {
            return Ok(None);
        };
        let secret = secret(derivation, &record);
        let key = S3Key {
            account: record.account,
            identity: Identity {
                issuer: record.issuer,
                subject: record.subject,
                name: record.account_name,
            },
            scope: record.scope,
            expires_at: record.expires_at,
        };
        Ok(Some((secret, Principal::s3_key(Arc::new(key)))))
    }

    async fn create_s3_key(
        &self,
        issuer: &CredentialIssuer<'_>,
        request: CreateRequest,
    ) -> Result<Created, AuthError> {
        let derivation = self.s3_key.as_ref().ok_or(AuthError::Disabled)?;
        let Issuance {
            id,
            account,
            issuer,
            subject,
            account_name,
            name,
            created_at,
            expires_at,
            account_revision,
            provisioning_revision,
        } = self
            .state
            .issue::<StoredKey>(issuer, &request.name, request.expires_in_days)
            .await?;
        let salt: [u8; 32] = rand::random();
        let record = StoredKey {
            format: RECORD_FORMAT,
            id,
            account,
            salt: salt.iter().map(|byte| format!("{byte:02x}")).collect(),
            issuer,
            subject,
            account_name,
            name,
            scope: request.scope,
            created_at,
            expires_at,
            account_revision,
            provisioning_revision,
        };
        self.state.store_credential(&record).await?;
        Ok(Created {
            secret_access_key: secret(derivation, &record),
            summary: KeySummary::from(&record),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    name: String,
    scope: Scope,
    expires_in_days: Option<u64>,
}

/// The account's keys and what an S3 client needs to use them.
#[derive(Serialize)]
struct KeyList {
    /// The S3 endpoint URL, when the operator configured one.
    endpoint: Option<String>,
    region: &'static str,
    keys: Vec<KeySummary>,
}

#[derive(Serialize)]
struct Created {
    secret_access_key: String,
    #[serde(flatten)]
    summary: KeySummary,
}

/// Keys only exist where the server serves S3; configuration then also
/// guarantees the state key their secrets derive from.
async fn key_manager<'a>(
    server: &'a Server,
    principal: &'a Principal,
) -> Result<(&'a Authentication, CredentialIssuer<'a>), AuthError> {
    if server.s3.is_none() {
        return Err(AuthError::Disabled);
    }
    manager(server, principal).await
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/s3-access-keys",
            get(list).post(create).layer(DefaultBodyLimit::max(2048)),
        )
        .route("/api/s3-access-keys/{id}", delete(revoke))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<KeyList>, AuthError> {
    let (auth, issuer) = key_manager(&server, &principal).await?;
    let keys = auth
        .state
        .list_credentials::<StoredKey>(issuer.account())
        .await?;
    Ok(Json(KeyList {
        endpoint: server
            .s3
            .as_ref()
            .and_then(|s3| s3.url.as_ref())
            .map(|url| url.as_str().trim_end_matches('/').to_owned()),
        region: crate::s3::REGION,
        keys: keys.iter().map(KeySummary::from).collect(),
    }))
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<CreateRequest>,
) -> Result<(StatusCode, Json<Created>), AuthError> {
    let (auth, issuer) = key_manager(&server, &principal).await?;
    let created = auth.create_s3_key(&issuer, request).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(access_key_id): Path<String>,
) -> Result<StatusCode, AuthError> {
    let (auth, issuer) = key_manager(&server, &principal).await?;
    let id = parse_access_key_id(&access_key_id).ok_or(AuthError::Invalid)?;
    auth.state
        .revoke_credential::<StoredKey>(issuer.account(), id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::http::Harness;
    use axum::http::{HeaderMap, header};

    #[tokio::test]
    async fn browser_issued_credentials_keep_their_own_lifetime_ownership_and_revocation() {
        let h = Harness::with_ci_key("issuance-s3").await;
        let auth = h.server.auth.as_ref().unwrap();
        let cookie = h.login().await;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let principal = auth.principal(&headers).await;
        let account = principal.account_id().unwrap();
        let (_, issuer) = manager(&h.server, &principal).await.unwrap();
        let created = auth
            .create_s3_key(
                &issuer,
                CreateRequest {
                    name: "client".into(),
                    scope: Scope::Write,
                    expires_in_days: Some(90),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            created.summary.expires_at - created.summary.created_at,
            90 * 86400
        );
        let (secret, verified) = auth
            .s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (secret, verified.account_id()),
            (created.secret_access_key.clone(), Some(account))
        );
        let id = parse_access_key_id(&created.summary.access_key_id).unwrap();
        assert_eq!(
            auth.state
                .list_credentials::<StoredKey>(account)
                .await
                .unwrap()
                .len(),
            1
        );
        let other = Uuid::now_v7();
        assert!(
            auth.state
                .list_credentials::<StoredKey>(other)
                .await
                .unwrap()
                .is_empty()
        );
        auth.state
            .revoke_credential::<StoredKey>(other, id)
            .await
            .unwrap();
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_some()
        );
        // A long-lived credential survives browser logout, but that browser can
        // no longer issue another credential from its captured request authority.
        auth.remove_session(principal.user_session().unwrap().session_key)
            .await
            .unwrap();
        assert!(manager(&h.server, &principal).await.is_err());
        assert!(matches!(
            auth.create_s3_key(
                &issuer,
                CreateRequest {
                    name: "client".into(),
                    scope: Scope::Write,
                    expires_in_days: Some(90)
                }
            )
            .await,
            Err(AuthError::AccountChanged)
        ));
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_some()
        );
        auth.state
            .revoke_credential::<StoredKey>(account, id)
            .await
            .unwrap();
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_none()
        );
        h.close().await;
    }

    #[tokio::test]
    async fn captured_browser_authority_cannot_mint_after_account_or_provisioning_reactivation() {
        let h = Harness::with_ci_key("issuance-s3").await;
        let auth = h.server.auth.as_ref().unwrap();
        let managed_id = Uuid::now_v7();
        let mut managed_version = 0;
        for provisioning in [false, true] {
            for after_manager in [false, true] {
                let cookie = h.login().await;
                let mut headers = HeaderMap::new();
                headers.insert(header::COOKIE, cookie.parse().unwrap());
                let principal = auth.principal(&headers).await;
                let account = principal.account_id().unwrap();
                let issuer = if after_manager {
                    Some(manager(&h.server, &principal).await.unwrap().1)
                } else {
                    None
                };
                if provisioning {
                    for active in [false, true] {
                        managed_version += 1;
                        auth.apply_managed(
                            &principal.identity().unwrap().subject,
                            super::super::accounts::Managed {
                                id: managed_id,
                                version: managed_version,
                                active,
                            },
                        )
                        .await
                        .unwrap();
                    }
                } else {
                    let current = auth.account_state(account).await.unwrap();
                    let held = auth
                        .set_account_suspended(account, current.revision, true)
                        .await
                        .unwrap();
                    auth.set_account_suspended(account, held.revision, false)
                        .await
                        .unwrap();
                }
                if let Some(issuer) = issuer {
                    assert!(
                        matches!(
                            auth.create_s3_key(
                                &issuer,
                                CreateRequest {
                                    name: "client".into(),
                                    scope: Scope::Write,
                                    expires_in_days: Some(90)
                                }
                            )
                            .await,
                            Err(AuthError::AccountChanged)
                        ),
                        "provisioning={provisioning}"
                    );
                } else {
                    assert!(
                        matches!(
                            manager(&h.server, &principal).await,
                            Err(AuthError::Invalid)
                        ),
                        "provisioning={provisioning}"
                    );
                }
                assert!(
                    auth.state
                        .list_credentials::<StoredKey>(account)
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
        }
        // A newly authenticated browser pins the resumed revisions and can issue.
        let cookie = h.login().await;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let principal = auth.principal(&headers).await;
        let (_, issuer) = manager(&h.server, &principal).await.unwrap();
        let created = auth
            .create_s3_key(
                &issuer,
                CreateRequest {
                    name: "client".into(),
                    scope: Scope::Write,
                    expires_in_days: Some(90),
                },
            )
            .await
            .unwrap();
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_some()
        );
        let account = principal.account_id().unwrap();
        assert_eq!(
            auth.state
                .list_credentials::<StoredKey>(account)
                .await
                .unwrap()
                .len(),
            1
        );
        h.close().await;
    }
    #[test]
    fn access_key_ids_round_trip_only_in_canonical_form() {
        let id = Uuid::now_v7();
        let access_key_id = access_key_id(id);
        assert_eq!(access_key_id.len(), 36);
        assert_eq!(parse_access_key_id(&access_key_id), Some(id));
        for invalid in [
            String::new(),
            ACCESS_KEY_PREFIX.to_owned(),
            access_key_id.to_ascii_lowercase(),
            format!("AKIA{}", &access_key_id[4..]),
            format!("{ACCESS_KEY_PREFIX}{}", Uuid::nil().simple()),
            format!("{access_key_id}0"),
        ] {
            assert_eq!(parse_access_key_id(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn secrets_depend_on_the_server_key_and_the_salt() {
        let mut key = StoredKey {
            format: RECORD_FORMAT,
            id: Uuid::now_v7(),
            account: Uuid::now_v7(),
            salt: "00".repeat(32),
            issuer: "issuer".into(),
            subject: "subject".into(),
            account_name: "Alice".into(),
            name: "laptop".into(),
            scope: Scope::Read,
            created_at: 0,
            expires_at: 1,
            account_revision: 0,
            provisioning_revision: 0,
        };
        let original = secret(&[1; 32], &key);
        assert_eq!(original.len(), 40);
        assert_eq!(original, secret(&[1; 32], &key));
        assert_ne!(original, secret(&[2; 32], &key));
        key.salt = "01".repeat(32);
        assert_ne!(original, secret(&[1; 32], &key));
    }
}
