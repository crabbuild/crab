//! Sole lifecycle authority for account-issued PAT and S3 credentials.

use std::sync::{Arc, atomic::Ordering};

use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    AccountState, AuthError, AuthState, Authentication, Identity, Principal, Session, now_epoch,
    session_state::encoded,
    state::{in_time, revocation_settled},
};
use crate::{
    cells::directory::{
        IdentityKey,
        security_audit::{self as audit, Delta, Initiator},
    },
    server::Server,
};

pub(super) mod authority;
pub(in crate::auth) mod discovery;
pub(in crate::auth) mod preparation;
#[cfg(test)]
mod tests;

const MAX_PRIMARY: usize = 128 * 1024;
const MAX_INDEX: usize = 32 * 1024;
const MAX_MATERIAL: usize = 8 * 1024;
const MAX_CREDENTIALS: usize = 50;
/// Credentials to remember before starting over.
const MAX_KNOWN: usize = 4096;
const DAY: u64 = 86400;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Family {
    PersonalToken,
    S3Key,
}

impl Family {
    fn records(self) -> &'static str {
        match self {
            Self::PersonalToken => "personal-tokens",
            Self::S3Key => "s3-keys",
        }
    }

    fn index(self) -> (&'static str, &'static str) {
        match self {
            Self::PersonalToken => (
                "identity-personal-tokens",
                "crab identity personal tokens v1",
            ),
            Self::S3Key => ("identity-s3-keys", "crab identity s3 keys v1"),
        }
    }

    fn source(self) -> audit::Source {
        match self {
            Self::PersonalToken => audit::Source::PersonalToken,
            Self::S3Key => audit::Source::S3Key,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "access",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Scope {
    PersonalToken(std::collections::BTreeSet<super::personal_tokens::Scope>),
    S3Key(super::s3_keys::Scope),
}

impl Scope {
    pub(crate) fn family(&self) -> Family {
        match self {
            Self::PersonalToken(_) => Family::PersonalToken,
            Self::S3Key(_) => Family::S3Key,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum CredentialRequestState {
    Absent,
    Pending,
    Active,
    Revoked,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AccountCredentialRequestStatus {
    pub(crate) request_id: Uuid,
    pub(crate) credential_id: Uuid,
    pub(crate) state: CredentialRequestState,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    request_id: Uuid,
    expected_sign_in_id: Uuid,
    name: String,
    expires_in_days: u64,
    scope: Scope,
}

impl Input {
    pub(super) fn new(
        request_id: Uuid,
        expected_sign_in_id: Uuid,
        name: &str,
        days: Option<u64>,
        scope: Scope,
    ) -> Result<Self, AuthError> {
        let name = name.trim();
        let days = days.unwrap_or(30);
        if request_id.is_nil()
            || expected_sign_in_id.is_nil()
            || name.is_empty()
            || name.chars().count() > 100
            || name.chars().any(char::is_control)
            || !(1..=366).contains(&days)
        {
            return Err(AuthError::Invalid);
        }
        Ok(Self {
            request_id,
            expected_sign_in_id,
            name: name.into(),
            expires_in_days: days,
            scope,
        })
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Origin {
    Request {
        input: Input,
        digest: [u8; 32],
    },
    Prepared {
        original_digest: [u8; 32],
        denial: Option<audit::CredentialRevocation>,
    },
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Facts {
    account_revision: u64,
    account_name: String,
    created_at: u64,
    expires_at: u64,
    sign_in_id: Option<Uuid>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PendingEvent {
    delta: Delta,
    digest: [u8; 32],
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Primary {
    format: u32,
    id: Uuid,
    target: IdentityKey,
    family: Family,
    origin: Origin,
    name: String,
    scope: Scope,
    facts: Option<Facts>,
    phase: CredentialRequestState,
    material_digest: Option<[u8; 32]>,
    index_generation: Option<Uuid>,
    cancellation: Option<Cancellation>,
    revision: u64,
    outbox: Vec<PendingEvent>,
}

// Permanent browser tombstones retain their existing exact wire shape. The
// disjoint strict cause records add maintenance without inventing a browser.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
enum Cancellation {
    Browser(BrowserCancellation),
    Ineligible(PendingDenial),
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BrowserCancellation {
    sign_in_id: Uuid,
    at_ms: u64,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PendingDenial {
    reason: audit::CredentialRevocation,
    at_ms: u64,
}

impl Cancellation {
    fn browser(sign_in_id: Uuid) -> Result<Self, AuthError> {
        if sign_in_id.is_nil() {
            return Err(AuthError::Invalid);
        }
        Ok(Self::Browser(BrowserCancellation {
            sign_in_id,
            at_ms: now_epoch()?.checked_mul(1000).ok_or(AuthError::Invalid)?,
        }))
    }

    fn ineligible(reason: audit::CredentialRevocation) -> Result<Self, AuthError> {
        if reason == audit::CredentialRevocation::Explicit {
            return Err(AuthError::CredentialIntegrity);
        }
        Ok(Self::Ineligible(PendingDenial {
            reason,
            at_ms: now_epoch()?.checked_mul(1000).ok_or(AuthError::Invalid)?,
        }))
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Index {
    format: u32,
    target: IdentityKey,
    family: Family,
    generation: Uuid,
    revision: u64,
    ids: std::collections::BTreeSet<Uuid>,
}

impl Index {
    fn bytes(&self) -> Result<Bytes, AuthError> {
        self.target
            .validate()
            .map_err(|_| AuthError::CredentialIntegrity)?;
        if self.format != 2
            || self.generation.is_nil()
            || self.ids.len() > MAX_CREDENTIALS
            || self.ids.iter().any(Uuid::is_nil)
        {
            return Err(AuthError::CredentialIntegrity);
        }
        encoded(self, MAX_INDEX)
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SecretMaterial {
    PersonalToken { digest: [u8; 32] },
    S3Key { salt: String },
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Material {
    format: u32,
    id: Uuid,
    family: Family,
    secret: SecretMaterial,
}

impl Material {
    fn bytes(&self) -> Result<Bytes, AuthError> {
        if self.format != 2
            || self.id.is_nil()
            || !matches!(
                (&self.secret, self.family),
                (SecretMaterial::PersonalToken { .. }, Family::PersonalToken)
                    | (SecretMaterial::S3Key { .. }, Family::S3Key)
            )
        {
            return Err(AuthError::CredentialIntegrity);
        }
        if let SecretMaterial::S3Key { salt } = &self.secret
            && blake3::Hash::from_hex(salt).is_err()
        {
            return Err(AuthError::CredentialIntegrity);
        }
        encoded(self, MAX_MATERIAL)
    }
}

/// What stays the same for as long as a credential exists.
pub(super) struct KnownCredential {
    target: IdentityKey,
    material_digest: [u8; 32],
    material: SecretMaterial,
}

pub(super) type KnownCredentials = std::collections::HashMap<(Family, Uuid), Arc<KnownCredential>>;

pub(super) struct LiveCredential {
    pub(super) identity: Identity,
    pub(super) scope: Scope,
    pub(super) expires_at: u64,
    pub(super) material: SecretMaterial,
}

#[derive(Clone)]
pub(super) struct Summary {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) scope: Scope,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
}

pub(super) struct Inventory {
    pub(super) issued: Vec<Summary>,
    pub(super) pending: Vec<Summary>,
}

impl Primary {
    fn summary(&self) -> Result<Summary, AuthError> {
        let f = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
        Ok(Summary {
            id: self.id,
            name: self.name.clone(),
            scope: self.scope.clone(),
            created_at: f.created_at,
            expires_at: f.expires_at,
        })
    }

    fn event(&self, delta: Delta) -> audit::Event {
        audit::Event {
            format: 1,
            source: self.family.source(),
            target: Some(self.target.clone()),
            delta,
        }
    }

    fn bytes(&self) -> Result<Bytes, AuthError> {
        self.target
            .validate()
            .map_err(|_| AuthError::CredentialIntegrity)?;
        if self.format != 2
            || self.id.is_nil()
            || self.scope.family() != self.family
            || self.phase == CredentialRequestState::Absent
            || self.outbox.len() > 2
            || self.name.is_empty()
            || self.name.chars().count() > 100
            || self.name.chars().any(char::is_control)
        {
            return Err(AuthError::CredentialIntegrity);
        }
        match &self.origin {
            Origin::Request { input, digest } => {
                if input.name != self.name
                    || input.scope != self.scope
                    || input.request_id.is_nil()
                    || input.expected_sign_in_id.is_nil()
                    || !(1..=366).contains(&input.expires_in_days)
                    || request_digest(&self.target, input)? != *digest
                {
                    return Err(AuthError::CredentialIntegrity);
                }
                if let Some(f) = &self.facts
                    && f.sign_in_id != Some(input.expected_sign_in_id)
                {
                    return Err(AuthError::CredentialIntegrity);
                }
            }
            Origin::Prepared { denial, .. } => {
                if self.facts.as_ref().is_none_or(|f| f.sign_in_id.is_some())
                    || denial.is_some_and(|reason| reason == audit::CredentialRevocation::Explicit)
                    || denial.is_some()
                        && (self.phase != CredentialRequestState::Revoked
                            || self.revision != 0
                            || !self.outbox.is_empty())
                {
                    return Err(AuthError::CredentialIntegrity);
                }
            }
        }
        if (self.phase == CredentialRequestState::Cancelled) != self.cancellation.is_some() {
            return Err(AuthError::CredentialIntegrity);
        }
        match &self.cancellation {
            Some(Cancellation::Browser(cause))
                if cause.sign_in_id.is_nil() || cause.at_ms > i64::MAX as u64 =>
            {
                return Err(AuthError::CredentialIntegrity);
            }
            Some(Cancellation::Ineligible(cause)) => {
                let facts = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
                if cause.at_ms > i64::MAX as u64
                    || cause.reason == audit::CredentialRevocation::Explicit
                    || cause.reason == audit::CredentialRevocation::Expired
                        && facts.expires_at > cause.at_ms / 1000
                {
                    return Err(AuthError::CredentialIntegrity);
                }
            }
            _ => (),
        }
        let bound =
            self.material_digest.is_some() && self.index_generation.is_some_and(|id| !id.is_nil());
        if matches!(
            self.phase,
            CredentialRequestState::Active | CredentialRequestState::Revoked
        ) && (self.facts.is_none() || !bound)
        {
            return Err(AuthError::CredentialIntegrity);
        }
        if matches!(
            self.phase,
            CredentialRequestState::Pending | CredentialRequestState::Cancelled
        ) && (self.material_digest.is_some()
            || self.index_generation.is_some()
            || !self.outbox.is_empty())
        {
            return Err(AuthError::CredentialIntegrity);
        }
        if let Some(f) = &self.facts
            && (f.expires_at <= f.created_at
                || f.account_name.chars().count() > 160
                || f.sign_in_id.is_some_and(|id| id.is_nil()))
        {
            return Err(AuthError::CredentialIntegrity);
        }
        let expected_revision = match (&self.origin, self.phase) {
            (Origin::Request { .. }, CredentialRequestState::Pending) => 0,
            (
                Origin::Request { .. },
                CredentialRequestState::Active | CredentialRequestState::Cancelled,
            ) => 1,
            (Origin::Request { .. }, CredentialRequestState::Revoked) => 2,
            (Origin::Prepared { denial: None, .. }, CredentialRequestState::Active) => 0,
            (Origin::Prepared { denial: None, .. }, CredentialRequestState::Revoked) => 1,
            (
                Origin::Prepared {
                    denial: Some(_), ..
                },
                CredentialRequestState::Revoked,
            ) => 0,
            _ => return Err(AuthError::CredentialIntegrity),
        };
        if self.revision != expected_revision
            || self.phase == CredentialRequestState::Pending && self.facts.is_none()
        {
            return Err(AuthError::CredentialIntegrity);
        }
        let mut previous = 0;
        let mut ids = std::collections::HashSet::new();
        let mut issued = 0;
        let mut revoked = 0;
        for pending in &self.outbox {
            if !ids.insert(pending.delta.id) || pending.delta.revision <= previous {
                return Err(AuthError::CredentialIntegrity);
            }
            previous = pending.delta.revision;
            if self
                .event(pending.delta.clone())
                .digest()
                .map_err(|_| AuthError::CredentialIntegrity)?
                != pending.digest
                || pending.delta.revision > self.revision
            {
                return Err(AuthError::CredentialIntegrity);
            }
            match &pending.delta.change {
                audit::Change::CredentialIssued {
                    credential_id,
                    account_revision,
                    scope,
                    expires_at,
                } => {
                    let f = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
                    if *credential_id != self.id
                        || *account_revision != f.account_revision
                        || *scope != self.scope
                        || *expires_at != f.expires_at
                        || f.sign_in_id.is_none()
                        || pending.delta.initiator
                            != (Initiator::Browser {
                                sign_in_id: f.sign_in_id.ok_or(AuthError::CredentialIntegrity)?,
                            })
                    {
                        return Err(AuthError::CredentialIntegrity);
                    }
                    issued += 1;
                }
                audit::Change::CredentialRevoked {
                    credential_id,
                    account_revision,
                    ..
                } => {
                    if self.phase != CredentialRequestState::Revoked
                        || *credential_id != self.id
                        || self
                            .facts
                            .as_ref()
                            .is_none_or(|f| f.account_revision != *account_revision)
                    {
                        return Err(AuthError::CredentialIntegrity);
                    }
                    revoked += 1;
                }
                _ => return Err(AuthError::CredentialIntegrity),
            }
        }
        if issued > 1 || revoked > 1 {
            return Err(AuthError::CredentialIntegrity);
        }
        encoded(self, MAX_PRIMARY)
    }

    fn push(&mut self, initiator: Initiator, change: audit::Change) -> Result<(), AuthError> {
        let previous_revision = self.revision;
        self.revision = previous_revision
            .checked_add(1)
            .ok_or(AuthError::CredentialIntegrity)?;
        let delta = Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: now_epoch()?.checked_mul(1000).ok_or(AuthError::Invalid)?,
            previous_revision,
            revision: self.revision,
            initiator,
            change,
        };
        let digest = self
            .event(delta.clone())
            .digest()
            .map_err(|_| AuthError::CredentialIntegrity)?;
        self.outbox.push(PendingEvent { delta, digest });
        self.bytes()?;
        Ok(())
    }

    fn reserve_revoke(&self) -> Result<(), AuthError> {
        let facts = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
        // All admitted negative actors are either a fixed-width browser UUID
        // or maintenance. Reserve every legal shape, including digest bytes.
        for (initiator, reason) in [
            (
                Initiator::Browser {
                    sign_in_id: Uuid::from_u128(u128::MAX),
                },
                audit::CredentialRevocation::Explicit,
            ),
            (
                Initiator::CredentialMaintenance,
                audit::CredentialRevocation::AccountChanged,
            ),
            (
                Initiator::CredentialMaintenance,
                audit::CredentialRevocation::Expired,
            ),
        ] {
            let mut reserved = self.clone();
            let delta = Delta {
                id: Uuid::from_u128(u128::MAX),
                occurred_at_ms: i64::MAX as u64,
                previous_revision: u64::MAX - 1,
                revision: u64::MAX,
                initiator,
                change: audit::Change::CredentialRevoked {
                    credential_id: self.id,
                    account_revision: facts.account_revision,
                    reason,
                },
            };
            self.event(delta.clone())
                .bytes()
                .map_err(|_| AuthError::CredentialIntegrity)?;
            reserved.outbox.push(PendingEvent {
                delta,
                digest: [255; 32],
            });
            encoded(&reserved, MAX_PRIMARY)?;
        }
        Ok(())
    }
}

fn request_digest(target: &IdentityKey, input: &Input) -> Result<[u8; 32], AuthError> {
    let bytes = encoded(&(target, input), 32 * 1024)?;
    let mut hash = blake3::Hasher::new_derive_key("crab account credential request digest v2");
    hash.update(&bytes);
    Ok(*hash.finalize().as_bytes())
}

pub(super) async fn manager<'a>(
    server: &'a Server,
    principal: &'a Principal,
) -> Result<(&'a Authentication, Identity, &'a Session), AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    auth.verified_account_revision(session)
        .await
        .ok_or(AuthError::Invalid)?;
    Ok((
        auth,
        principal.identity().ok_or(AuthError::Invalid)?,
        session,
    ))
}
