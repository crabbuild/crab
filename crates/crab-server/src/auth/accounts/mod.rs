use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AuthError, AuthState, Authentication};
pub(super) use crate::cells::directory::security_audit::Managed;
use crate::cells::directory::{
    IdentityKey,
    security_audit::{Change, Delta, Event, Initiator, Source},
};
pub(super) mod audit;
pub(super) mod sessions;
pub(crate) use audit::AccountAuditScan;
const MAX_ACCOUNT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountState {
    pub(crate) revision: u64,
    pub(crate) suspended: bool,
    #[serde(skip)]
    pub(crate) managed: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AccountRecord {
    format: u32,
    target: Option<IdentityKey>,
    revision: u64,
    suspended: bool,
    managed: Option<Managed>,
    session_generation: u64,
    pending_session_logout: Option<sessions::FenceReceipt>,
    outbox: Vec<PendingEvent>,
}

impl Default for AccountRecord {
    fn default() -> Self {
        Self {
            format: 3,
            target: None,
            revision: 0,
            suspended: false,
            managed: None,
            session_generation: 0,
            pending_session_logout: None,
            outbox: Vec::new(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingEvent {
    source: Source,
    delta: Delta,
    digest: [u8; 32],
}

impl AccountRecord {
    fn validate(&self) -> Result<(), AuthError> {
        if self.format != 3
            || self.revision == 0 && self.outbox.iter().any(|v| v.source == Source::Account)
            || self.outbox.len() > 4
            || self
                .outbox
                .iter()
                .any(|event| !matches!(event.source, Source::Account | Source::IdentitySessions))
            || self
                .managed
                .is_some_and(|v| v.id.is_nil() || v.version == 0)
            || self.target.is_none()
                && (!self.outbox.is_empty()
                    || self.pending_session_logout.is_some()
                    || self.session_generation != 0)
        {
            return Err(AuthError::Invalid);
        }
        if let Some(target) = &self.target {
            target.validate().map_err(|_| AuthError::Invalid)?;
            let mut ids = std::collections::HashSet::new();
            let mut previous = 0;
            let (mut positive, mut operator_negative, mut managed_negative) = (0, 0, 0);
            let mut last_operator = None;
            let mut last_managed: Option<Managed> = None;
            if self
                .outbox
                .iter()
                .map(|v| v.delta.id)
                .collect::<std::collections::HashSet<_>>()
                .len()
                != self.outbox.len()
            {
                return Err(AuthError::Invalid);
            }
            sessions::validate_fence(self, target)?;
            for (index, pending) in self
                .outbox
                .iter()
                .filter(|v| v.source == Source::Account)
                .enumerate()
            {
                if !ids.insert(pending.delta.id)
                    || pending.delta.revision <= previous
                    || pending.delta.revision > self.revision
                {
                    return Err(AuthError::Invalid);
                }
                previous = pending.delta.revision;
                match pending.delta.change {
                    Change::OperatorHold { before, after } => {
                        if last_operator.is_some_and(|last| last != before) {
                            return Err(AuthError::Invalid);
                        }
                        last_operator = Some(after);
                        if after {
                            operator_negative += 1;
                        } else {
                            positive += 1;
                            if index != 0 {
                                return Err(AuthError::Invalid);
                            }
                        }
                    }
                    Change::ManagedState { before, after } => {
                        if last_managed.is_some_and(|last| {
                            before.is_none_or(|v| {
                                v.id != last.id
                                    || v.active != last.active
                                    || v.version < last.version
                            })
                        }) {
                            return Err(AuthError::Invalid);
                        }
                        last_managed = Some(after);
                        if after.active {
                            positive += 1;
                            if index != 0 {
                                return Err(AuthError::Invalid);
                            }
                        } else {
                            managed_negative += 1;
                        }
                    }
                    _ => return Err(AuthError::Invalid),
                }
                if pending
                    .event(target)
                    .digest()
                    .map_err(|_| AuthError::Invalid)?
                    != pending.digest
                {
                    return Err(AuthError::Invalid);
                }
            }
            if positive > 1
                || operator_negative > 1
                || managed_negative > 1
                || last_operator.is_some_and(|value| value != self.suspended)
                || last_managed.is_some_and(|last| {
                    self.managed.is_none_or(|value| {
                        value.id != last.id
                            || value.active != last.active
                            || value.version < last.version
                    })
                })
            {
                return Err(AuthError::Invalid);
            }
        }
        Ok(())
    }

    fn event(
        &mut self,
        target: IdentityKey,
        previous_revision: u64,
        initiator: Initiator,
        change: Change,
        positive: bool,
    ) -> Result<(), AuthError> {
        // A positive transition must leave room for BOTH independent negative
        // authorities while its own event is waiting for the sink.
        if positive && !self.outbox.is_empty() {
            return Err(AuthError::Busy);
        }
        if self
            .outbox
            .iter()
            .filter(|v| v.source == Source::Account)
            .count()
            >= 3
        {
            return Err(AuthError::Invalid);
        }
        if self.target.as_ref().is_some_and(|saved| *saved != target) {
            return Err(AuthError::Invalid);
        }
        let delta = Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: super::now_epoch()?
                .checked_mul(1000)
                .ok_or(AuthError::Invalid)?,
            previous_revision,
            revision: self.revision,
            initiator,
            change,
        };
        let event = Event {
            format: 1,
            source: Source::Account,
            target: Some(target.clone()),
            delta: delta.clone(),
        };
        let digest = event.digest().map_err(|_| AuthError::Invalid)?;
        self.target = Some(target);
        self.outbox.push(PendingEvent {
            source: Source::Account,
            delta,
            digest,
        });
        Ok(())
    }
}

impl PendingEvent {
    fn event(&self, target: &IdentityKey) -> Event {
        Event {
            format: 1,
            source: self.source,
            target: Some(target.clone()),
            delta: self.delta.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ManagedProof {
    Exact {
        id: Uuid,
        version: u64,
        active: bool,
        account_revision: u64,
    },
    InactiveCoverage {
        id: Uuid,
        requested_version: u64,
        applied_version: u64,
        account_revision: u64,
    },
}

impl Authentication {
    pub(super) async fn managed_proof(
        &self,
        subject: &str,
    ) -> Result<Option<ManagedProof>, AuthError> {
        validate_subject(subject)?;
        let (record, _) = self
            .state
            .read_record(&self.state.account_path(self.issuer(), subject))
            .await?;
        Ok(record
            .managed
            .map(|managed| ManagedProof::new(managed, record.revision)))
    }

    pub(crate) async fn consent_account_state(
        &self,
        identity: &crate::cells::directory::IdentityKey,
    ) -> Result<AccountState, AuthError> {
        identity.validate().map_err(|_| AuthError::Invalid)?;
        self.state
            .account_state(&identity.issuer, &identity.subject)
            .await
    }

    pub(crate) async fn account_state(&self, subject: &str) -> Result<AccountState, AuthError> {
        validate_subject(subject)?;
        self.state.account_state(self.issuer(), subject).await
    }

    pub(crate) async fn set_account_suspended(
        &self,
        certificate_sha256: [u8; 32],
        subject: &str,
        expected_revision: u64,
        suspended: bool,
    ) -> Result<AccountState, AuthError> {
        validate_subject(subject)?;
        let path = self.state.account_path(self.issuer(), subject);
        let (mut current, etag) = self.state.read_record(&path).await?;
        if current.revision != expected_revision {
            return Err(AuthError::AccountChanged);
        }
        if current.suspended != suspended {
            let previous_revision = current.revision;
            let before = current.suspended;
            current.revision = current.revision.checked_add(1).ok_or(AuthError::Invalid)?;
            current.suspended = suspended;
            current.event(
                IdentityKey {
                    issuer: self.issuer().to_owned(),
                    subject: subject.to_owned(),
                },
                previous_revision,
                Initiator::Operator { certificate_sha256 },
                Change::OperatorHold {
                    before,
                    after: suspended,
                },
                !suspended,
            )?;
            self.state.write_record(&path, &current, etag).await?;
        } else if etag.is_some() && current.target.is_none() {
            current.target = Some(IdentityKey {
                issuer: self.issuer().to_owned(),
                subject: subject.to_owned(),
            });
            self.state.write_record(&path, &current, etag).await?;
        }
        if suspended {
            super::state::revocation_settled().await;
        }
        Ok(self.state.effective(&current))
    }

    pub(super) async fn apply_managed(
        &self,
        subject: &str,
        managed: Managed,
    ) -> Result<ManagedProof, AuthError> {
        validate_subject(subject)?;
        if managed.id.is_nil() || managed.version == 0 {
            return Err(AuthError::Invalid);
        }
        let path = self.state.account_path(self.issuer(), subject);
        for _ in 0..8 {
            let (mut current, etag) = self.state.read_record(&path).await?;
            let bind = etag.is_some() && current.target.is_none();
            if bind {
                current.target = Some(IdentityKey {
                    issuer: self.issuer().to_owned(),
                    subject: subject.to_owned(),
                });
            }
            if let Some(previous) = current.managed {
                if previous.id != managed.id {
                    return Err(AuthError::Invalid);
                }
                if previous.version > managed.version {
                    if previous.active {
                        return Err(AuthError::AccountChanged);
                    }
                    if bind {
                        match self.state.write_record(&path, &current, etag).await {
                            Ok(()) => (),
                            Err(AuthError::AccountChanged) => continue,
                            Err(error) => return Err(error),
                        }
                    }
                    return Ok(ManagedProof::InactiveCoverage {
                        id: managed.id,
                        requested_version: managed.version,
                        applied_version: previous.version,
                        account_revision: current.revision,
                    });
                }
                if previous.version == managed.version && previous != managed {
                    return Err(AuthError::AccountChanged);
                }
                if previous == managed {
                    if bind {
                        match self.state.write_record(&path, &current, etag).await {
                            Ok(()) => (),
                            Err(AuthError::AccountChanged) => continue,
                            Err(error) => return Err(error),
                        }
                    }
                    return Ok(ManagedProof::new(managed, current.revision));
                }
            }
            // Preserve the independent operator hold. Advancing the account
            // fence on a lifecycle change denies previously issued credentials.
            if current
                .managed
                .is_none_or(|old| old.active != managed.active)
            {
                let previous_revision = current.revision;
                current.revision = current.revision.checked_add(1).ok_or(AuthError::Invalid)?;
                current.event(
                    IdentityKey {
                        issuer: self.issuer().to_owned(),
                        subject: subject.to_owned(),
                    },
                    previous_revision,
                    Initiator::Provisioning,
                    Change::ManagedState {
                        before: current.managed,
                        after: managed,
                    },
                    managed.active,
                )?;
            }
            current.managed = Some(managed);
            match self.state.write_record(&path, &current, etag).await {
                Err(AuthError::AccountChanged) => continue,
                Ok(()) => return Ok(ManagedProof::new(managed, current.revision)),
                Err(error) => return Err(error),
            }
        }
        Err(AuthError::AccountChanged)
    }
}

impl ManagedProof {
    fn new(managed: Managed, account_revision: u64) -> Self {
        Self::Exact {
            id: managed.id,
            version: managed.version,
            active: managed.active,
            account_revision,
        }
    }
}

impl AuthState {
    pub(super) async fn account_state(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<AccountState, AuthError> {
        self.read_account(&self.account_path(issuer, subject)).await
    }

    pub(super) fn account_path(&self, issuer: &str, subject: &str) -> ObjectPath {
        let mut digest = blake3::Hasher::new_derive_key("crab account state v1");
        digest.update(&(issuer.len() as u64).to_le_bytes());
        digest.update(issuer.as_bytes());
        digest.update(subject.as_bytes());
        ObjectPath::from(format!(
            "{}/{}",
            self.account_prefix,
            digest.finalize().to_hex()
        ))
    }

    pub(super) async fn read_account(&self, path: &ObjectPath) -> Result<AccountState, AuthError> {
        let (record, _) = self.read_record(path).await?;
        Ok(self.effective(&record))
    }

    fn effective(&self, record: &AccountRecord) -> AccountState {
        AccountState {
            revision: record.revision,
            suspended: record.suspended
                || record
                    .managed
                    .map_or(self.require_provisioning, |managed| !managed.active),
            managed: record.managed.is_some(),
        }
    }

    async fn read_record(
        &self,
        path: &ObjectPath,
    ) -> Result<(AccountRecord, Option<ETag>), AuthError> {
        match self
            .store
            .get_with_etag_bounded(path, MAX_ACCOUNT_BYTES as u64)
            .await
        {
            Ok((body, etag)) => {
                let state: AccountRecord = serde_json::from_slice(&body)?;
                state.validate()?;
                if state.target.as_ref().is_some_and(|target| {
                    self.account_path(&target.issuer, &target.subject) != *path
                }) {
                    return Err(AuthError::Invalid);
                }
                Ok((state, Some(etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok((AccountRecord::default(), None)),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_record(
        &self,
        path: &ObjectPath,
        next: &AccountRecord,
        etag: Option<ETag>,
    ) -> Result<(), AuthError> {
        next.validate()?;
        sessions::reserve_negatives(next)?;
        let body = super::session_state::encoded(next, MAX_ACCOUNT_BYTES)?;
        if body.len() > MAX_ACCOUNT_BYTES {
            return Err(AuthError::Invalid);
        }
        let write = match etag {
            Some(etag) => self.store.update(path, body, etag).await.map(drop),
            None => self.store.create_strict(path, body).await,
        };
        match write {
            Ok(()) => Ok(()),
            Err(StorageError::StateConflict { .. }) => Err(AuthError::AccountChanged),
            Err(error) => Err(error.into()),
        }
    }
}

fn validate_subject(subject: &str) -> Result<(), AuthError> {
    if subject.is_empty() || subject.chars().count() > 1024 || subject.chars().any(char::is_control)
    {
        return Err(AuthError::Invalid);
    }
    Ok(())
}
