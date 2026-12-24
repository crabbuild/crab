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

use std::{sync::Arc, time::Instant};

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
    now_epoch,
    state::is_current,
};
use crate::{RepositoryAccess, server::Server};

mod sigv4;

pub(crate) use sigv4::{SignatureError, SignedRequest};

const ACCESS_KEY_PREFIX: &str = "CRAB";
const SECRET_BYTES: usize = 20;

/// The most a key may do with the repositories its account reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "S3KeyScope"))]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Read,
    Write,
}

/// A verified S3 access key acting for one account.
pub(crate) struct S3Key {
    access_key_id: String,
    identity: Identity,
    scope: Scope,
    expires_at: u64,
    /// Time before the check of this request read storage.
    checked: Instant,
}

impl S3Key {
    pub(crate) fn access_key_id(&self) -> &str {
        &self.access_key_id
    }

    pub(crate) fn expires_at(&self) -> u64 {
        self.expires_at
    }

    /// Whether a request may still rely on its own check of this key.
    pub(super) fn is_fresh(&self) -> bool {
        is_current(self.checked)
    }

    pub(super) fn active(&self) -> bool {
        now_epoch().is_ok_and(|now| now < self.expires_at)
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

/// A non-secret S3-key admission or issue summary.
#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct S3KeySummary {
    access_key_id: String,
    name: String,
    scope: Scope,
    created_at: u64,
    expires_at: u64,
    expired: bool,
}

impl TryFrom<credentials::Summary> for S3KeySummary {
    type Error = AuthError;

    fn try_from(value: credentials::Summary) -> Result<Self, Self::Error> {
        let credentials::Scope::S3Key(scope) = value.scope else {
            return Err(AuthError::CredentialIntegrity);
        };
        Ok(Self {
            access_key_id: access_key_id(value.id),
            name: value.name,
            scope,
            created_at: value.created_at,
            expires_at: value.expires_at,
            expired: now_epoch().is_ok_and(|now| now >= value.expires_at),
        })
    }
}

/// An exact browser S3-key intent bound to its original sign-in.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct S3KeyCreateRequest {
    pub(crate) name: String,
    pub(crate) scope: Scope,
    pub(crate) expires_in_days: Option<u64>,
    pub(crate) request_id: Uuid,
    pub(crate) expected_sign_in_id: Uuid,
}

impl S3KeyCreateRequest {
    fn input(&self) -> Result<Input, AuthError> {
        Input::new(
            self.request_id,
            self.expected_sign_in_id,
            &self.name,
            self.expires_in_days,
            credentials::Scope::S3Key(self.scope),
        )
    }
}

/// The original invocation's one-time S3 secret result.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct CreatedS3Key {
    secret_access_key: String,
    #[serde(flatten)]
    summary: S3KeySummary,
}

/// A one-time issue result or non-secret historical request status.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum S3KeyCreation {
    Issued {
        credential: CreatedS3Key,
    },
    Existing {
        request: AccountCredentialRequestStatus,
    },
}

/// A complete bounded S3-key inventory or explicit missing index.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum S3KeyInventory {
    Missing {
        enabled: bool,
    },
    Ready {
        enabled: bool,
        endpoint: Option<String>,
        region: String,
        keys: Vec<S3KeySummary>,
        pending: Vec<S3KeySummary>,
    },
}

fn access_key_id(id: Uuid) -> String {
    format!("{ACCESS_KEY_PREFIX}{}", id.simple()).to_ascii_uppercase()
}

pub(crate) fn parse_access_key_id(value: &str) -> Option<Uuid> {
    let hex = value.strip_prefix(ACCESS_KEY_PREFIX)?;
    if hex.len() != 32 || hex.bytes().any(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    Uuid::try_parse(hex).ok().filter(|id| !id.is_nil())
}

fn secret(derivation: &[u8; 32], id: Uuid, salt: &str) -> String {
    let mut hasher = blake3::Hasher::new_keyed(derivation);
    hasher.update(id.as_bytes());
    hasher.update(salt.as_bytes());
    let mut secret = [0u8; SECRET_BYTES];
    hasher.finalize_xof().fill(&mut secret);
    secret.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Authentication {
    pub(crate) async fn s3_credential(
        &self,
        access_key_id: &str,
    ) -> Result<Option<(String, Principal)>, AuthError> {
        let (Some(derivation), Some(id)) =
            (self.s3_key.as_ref(), parse_access_key_id(access_key_id))
        else {
            return Ok(None);
        };
        let checked = Instant::now();
        self.require_credential_preparation().await?;
        let Some(record) = self
            .state
            .live_credential(self.issuer(), Family::S3Key, id)
            .await?
        else {
            return Ok(None);
        };
        let SecretMaterial::S3Key { salt } = record.material else {
            return Err(AuthError::CredentialIntegrity);
        };
        let credentials::Scope::S3Key(scope) = record.scope else {
            return Err(AuthError::CredentialIntegrity);
        };
        Ok(Some((
            secret(derivation, id, &salt),
            Principal::s3_key(Arc::new(S3Key {
                access_key_id: access_key_id.to_owned(),
                identity: record.identity,
                scope,
                expires_at: record.expires_at,
                checked,
            })),
        )))
    }
}

async fn key_manager<'a>(
    server: &'a Server,
    principal: &'a Principal,
) -> Result<(&'a Authentication, Identity, &'a super::Session), AuthError> {
    if server.s3.is_none() {
        return Err(AuthError::Disabled);
    }
    manager(server, principal).await
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/s3-access-keys", get(list).post(create))
        .route("/api/s3-access-keys/{id}", delete(revoke))
        .route("/api/s3-access-keys/requests/status", post(status))
        .route("/api/s3-access-keys/requests/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(2048))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<S3KeyInventory>, AuthError> {
    let (auth, identity, _) = manager(&server, &principal).await?;
    let enabled = server.s3.is_some();
    let inventory = match auth.credential_inventory(&identity, Family::S3Key).await? {
        None => S3KeyInventory::Missing { enabled },
        Some(inventory) => S3KeyInventory::Ready {
            enabled,
            endpoint: server
                .s3
                .as_ref()
                .and_then(|s3| s3.url.as_ref())
                .map(|url| url.as_str().trim_end_matches('/').to_owned()),
            region: crate::s3::REGION.into(),
            keys: inventory
                .issued
                .into_iter()
                .map(S3KeySummary::try_from)
                .collect::<Result<_, _>>()?,
            pending: inventory
                .pending
                .into_iter()
                .map(S3KeySummary::try_from)
                .collect::<Result<_, _>>()?,
        },
    };
    Ok(Json(inventory))
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<S3KeyCreateRequest>,
) -> Result<(StatusCode, Json<S3KeyCreation>), AuthError> {
    let (auth, identity, session) = key_manager(&server, &principal).await?;
    let derivation = auth
        .s3_key
        .as_ref()
        .ok_or(AuthError::CredentialPreparation)?;
    match auth
        .issue_credential(&identity, session, request.input()?, |id| {
            let salt = blake3::Hash::from_bytes(rand::random())
                .to_hex()
                .to_string();
            let secret = secret(derivation, id, &salt);
            (SecretMaterial::S3Key { salt }, secret)
        })
        .await?
    {
        credentials::authority::Creation::Issued(value) => Ok((
            StatusCode::CREATED,
            Json(S3KeyCreation::Issued {
                credential: CreatedS3Key {
                    secret_access_key: value.secret,
                    summary: value.summary.try_into()?,
                },
            }),
        )),
        credentials::authority::Creation::Existing(request) => {
            Ok((StatusCode::OK, Json(S3KeyCreation::Existing { request })))
        }
    }
}

// Disabling the transport must not strand retained credential intent.
// Recovery and revocation keep their verified account boundary without it.
async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<S3KeyCreateRequest>,
) -> Result<Json<AccountCredentialRequestStatus>, AuthError> {
    let (auth, identity, _) = manager(&server, &principal).await?;
    Ok(Json(
        auth.credential_status(&identity, &request.input()?).await?,
    ))
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<S3KeyCreateRequest>,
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
    Path(access_key_id): Path<String>,
) -> Result<StatusCode, AuthError> {
    let (auth, identity, session) = manager(&server, &principal).await?;
    let id = parse_access_key_id(&access_key_id).ok_or(AuthError::Invalid)?;
    auth.delete_credential(&identity, session, Family::S3Key, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_key_ids_round_trip_only_in_canonical_form() {
        for id in [
            Uuid::now_v7(),
            uuid::Builder::from_custom_bytes([7; 16]).into_uuid(),
        ] {
            let access = access_key_id(id);
            assert_eq!(access.len(), 36);
            assert_eq!(parse_access_key_id(&access), Some(id));
            for invalid in [
                String::new(),
                ACCESS_KEY_PREFIX.into(),
                access.to_ascii_lowercase(),
                format!("AKIA{}", &access[4..]),
                format!("{ACCESS_KEY_PREFIX}{}", Uuid::nil().simple()),
                format!("{access}0"),
            ] {
                assert_eq!(parse_access_key_id(&invalid), None);
            }
        }
    }

    #[test]
    fn secrets_depend_on_the_server_key_and_the_salt() {
        let id = Uuid::now_v7();
        let original = secret(&[1; 32], id, &"00".repeat(32));
        assert_eq!(original.len(), 40);
        assert_eq!(original, secret(&[1; 32], id, &"00".repeat(32)));
        assert_ne!(original, secret(&[2; 32], id, &"00".repeat(32)));
        assert_ne!(original, secret(&[1; 32], id, &"01".repeat(32)));
    }
}
