use super::*;
use crate::cells::directory::{
    IdentityKey,
    security_audit::{Change, Delta, Event, Initiator, Source},
};
use bytes::Bytes;
use crab_storage::ETag;
use object_store::path::Path as ObjectPath;
use uuid::Uuid;

pub(super) mod audit;
pub(super) mod preparation;
const MAX_MARKER_BYTES: u64 = 128 * 1024;

pub(in crate::auth) fn encoded(value: &impl Serialize, maximum: usize) -> Result<Bytes, AuthError> {
    struct Output {
        bytes: Vec<u8>,
        maximum: usize,
    }
    impl std::io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("identity state byte limit exceeded"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output {
        bytes: Vec::new(),
        maximum,
    };
    serde_json::to_writer(&mut output, value)?;
    Ok(output.bytes.into())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Pending,
    Active,
    Revoked,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Child {
    pub key: Key,
    pub digest: [u8; 32],
    pub audit_id: Uuid,
    pub repository_id: Uuid,
    pub active: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingEvent {
    delta: Delta,
    digest: [u8; 32],
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdentitySessionMarker {
    pub schema_version: u32,
    pub issuer: String,
    pub subject: String,
    pub sign_in_id: Uuid,
    pub session_key: Key,
    pub parent_digest: [u8; 32],
    pub expires_at: u64,
    pub account_revision: u64,
    pub session_generation: u64,
    pub authority_revision: u64,
    pub phase: Phase,
    pub children: Vec<Child>,
    outbox: Vec<PendingEvent>,
    preparation: Option<Box<preparation::Admission>>,
}

impl IdentitySessionMarker {
    fn target(&self) -> IdentityKey {
        IdentityKey {
            issuer: self.issuer.clone(),
            subject: self.subject.clone(),
        }
    }

    fn event(&self, delta: Delta) -> Event {
        Event {
            format: 1,
            source: Source::Session,
            target: Some(self.target()),
            delta,
        }
    }

    fn validate(&self) -> Result<(), AuthError> {
        self.target().validate().map_err(|_| AuthError::Invalid)?;
        if self.schema_version != 2
            || self.sign_in_id.is_nil()
            || self.phase == Phase::Active && self.authority_revision == u64::MAX
            || self.children.len() > 10
            || self.outbox.len() > 3
            || self.phase == Phase::Pending
                && (!self.outbox.is_empty()
                    || self.preparation.is_none() && !self.children.is_empty())
            || self.phase != Phase::Pending && self.preparation.is_some()
        {
            return Err(AuthError::Invalid);
        }
        if let Some(admission) = &self.preparation {
            admission.validate(self)?;
        }
        let mut ids = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for child in &self.children {
            if child.audit_id.is_nil()
                || child.repository_id.is_nil()
                || !ids.insert(child.audit_id)
                || !keys.insert(child.key)
                || self.phase != Phase::Active && child.active
            {
                return Err(AuthError::Invalid);
            }
        }
        let (mut positive, mut batch, mut revoked, mut previous) = (0, 0, 0, 0);
        for event in &self.outbox {
            if !ids.insert(event.delta.id)
                || event.delta.revision <= previous
                || event.delta.revision > self.authority_revision
                || self
                    .event(event.delta.clone())
                    .digest()
                    .map_err(|_| AuthError::Invalid)?
                    != event.digest
            {
                return Err(AuthError::Invalid);
            }
            previous = event.delta.revision;
            let sign_in_id = match &event.delta.change {
                Change::SessionIssued {
                    sign_in_id,
                    account_revision,
                    session_generation,
                }
                | Change::GitIssued {
                    sign_in_id,
                    account_revision,
                    session_generation,
                    ..
                } => {
                    if *account_revision != self.account_revision
                        || *session_generation != self.session_generation
                    {
                        return Err(AuthError::Invalid);
                    }
                    positive += 1;
                    sign_in_id
                }
                Change::GitBatchFenced { sign_in_id, .. } => {
                    batch += 1;
                    sign_in_id
                }
                Change::SessionRevoked { sign_in_id } => {
                    revoked += 1;
                    sign_in_id
                }
                _ => return Err(AuthError::Invalid),
            };
            if *sign_in_id != self.sign_in_id {
                return Err(AuthError::Invalid);
            }
        }
        if positive > 1 || batch > 1 || revoked > 1 {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }

    fn bytes(&self) -> Result<Bytes, AuthError> {
        self.validate()?;
        encoded(self, MAX_MARKER_BYTES as usize)
    }

    fn push(&mut self, initiator: Initiator, change: Change) -> Result<(), AuthError> {
        let previous_revision = self.authority_revision;
        self.authority_revision = previous_revision.checked_add(1).ok_or(AuthError::Invalid)?;
        let delta = Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: now_epoch()?.checked_mul(1000).ok_or(AuthError::Invalid)?,
            previous_revision,
            revision: self.authority_revision,
            initiator,
            change,
        };
        let digest = self
            .event(delta.clone())
            .digest()
            .map_err(|_| AuthError::Invalid)?;
        self.outbox.push(PendingEvent { delta, digest });
        self.bytes()?;
        Ok(())
    }

    fn reserve_negatives(&self) -> Result<(), AuthError> {
        let mut reserved = self.clone();
        let changes = [
            Change::GitBatchFenced {
                sign_in_id: self.sign_in_id,
                credential_ids: vec![Uuid::from_u128(u128::MAX); 10],
            },
            Change::SessionRevoked {
                sign_in_id: self.sign_in_id,
            },
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let delta = Delta {
                id: Uuid::from_u128(u128::MAX - index as u128),
                occurred_at_ms: i64::MAX as u64,
                previous_revision: u64::MAX - 1,
                revision: u64::MAX,
                initiator: Initiator::Browser {
                    sign_in_id: self.sign_in_id,
                },
                change,
            };
            // The reservation includes the maximum child set. Duplicate dummy
            // UUIDs size the bytes only; actual events validate unique IDs.
            let bytes = encoded(&self.event(delta.clone()), 32 * 1024)?;
            reserved.outbox.push(PendingEvent {
                delta,
                digest: *blake3::hash(&bytes).as_bytes(),
            });
        }
        encoded(&reserved, MAX_MARKER_BYTES as usize)?;
        Ok(())
    }

    pub(super) fn permits(&self, parent: &StoredSession, digest: [u8; 32], key: Key) -> bool {
        self.phase == Phase::Active
            && self.session_key == key
            && self.sign_in_id == parent.sign_in_id
            && self.parent_digest == digest
            && self.issuer == parent.identity.issuer
            && self.subject == parent.identity.subject
            && self.expires_at == parent.expires_at
            && self.account_revision == parent.account_revision
            && self.session_generation == parent.session_generation
    }

    fn admits_positive(&self) -> Result<(), AuthError> {
        if self.phase != Phase::Active || self.expires_at <= now_epoch()? {
            return Err(AuthError::Invalid);
        }
        if !self.outbox.is_empty() || self.children.iter().any(|v| !v.active) {
            return Err(AuthError::AuditPending);
        }
        if self.children.len() >= 10 || self.authority_revision.checked_add(3).is_none() {
            return Err(AuthError::Busy);
        }
        Ok(())
    }
}

impl AuthState {
    pub(super) async fn marker(
        &self,
        path: &ObjectPath,
    ) -> Result<(IdentitySessionMarker, ETag), AuthError> {
        let (body, etag) = self
            .store
            .get_with_etag_bounded(path, MAX_MARKER_BYTES)
            .await?;
        let marker: IdentitySessionMarker = serde_json::from_slice(&body)?;
        marker.validate()?;
        if self.identity_session_path(&marker.issuer, &marker.subject, &marker.session_key) != *path
        {
            return Err(AuthError::Invalid);
        }
        Ok((marker, etag))
    }

    /// Revoke one session and return whether it had Git tokens.
    pub(super) async fn revoke_marker(
        &self,
        path: &ObjectPath,
        initiator: Initiator,
    ) -> Result<bool, AuthError> {
        for _ in 0..STATE_CAS_ATTEMPTS {
            let (mut marker, etag) = self.marker(path).await?;
            let tokens = !marker.children.is_empty();
            if marker.phase == Phase::Revoked {
                return Ok(tokens);
            }
            let active = marker.phase == Phase::Active;
            marker.phase = Phase::Revoked;
            marker.preparation = None;
            for child in &mut marker.children {
                child.active = false;
            }
            if active {
                marker.push(
                    initiator.clone(),
                    Change::SessionRevoked {
                        sign_in_id: marker.sign_in_id,
                    },
                )?;
            } else {
                marker.authority_revision = marker
                    .authority_revision
                    .checked_add(1)
                    .ok_or(AuthError::Invalid)?;
            }
            match self.store.update(path, marker.bytes()?, etag).await {
                Err(StorageError::StateConflict { .. }) => continue,
                value => return value.map(|_| tokens).map_err(Into::into),
            }
        }
        Err(AuthError::Busy)
    }
}

impl Authentication {
    pub(in crate::auth) async fn require_session_prepared(&self) -> Result<(), AuthError> {
        let path = ObjectPath::from(format!("{}/security-audit/sessions-v2", self.state.prefix));
        match self.state.store.get_with_etag_bounded(&path, 1024).await {
            Ok((body, _))
                if serde_json::from_slice::<accounts::audit::Preparation>(&body)?
                    == accounts::audit::Preparation::Ready =>
            {
                Ok(())
            }
            Ok(_) | Err(StorageError::NotFound { .. }) => Err(AuthError::AuditPending),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn store_session(&self, session: Arc<Session>) -> Result<(), AuthError> {
        self.require_session_prepared().await?;
        if session.sign_in_id.is_nil() || !session.active() {
            return Err(AuthError::Invalid);
        }
        let state = &self.state;
        let authority = state
            .session_authority(&session.identity.issuer, &session.identity.subject)
            .await?;
        if authority.account.suspended {
            return Err(AuthError::Suspended);
        }
        if authority.blocked {
            return Err(AuthError::AuditPending);
        }
        let record = StoredSession {
            format: 2,
            sign_in_id: session.sign_in_id,
            identity: session.identity.clone(),
            github_login: session.github_login.clone(),
            account_revision: authority.account.revision,
            session_generation: authority.generation,
            groups: oidc::groups(session.groups.clone())?,
            csrf: session.csrf.clone(),
            expires_at: session.expires_at,
        };
        let body = encoded(&record, 64 * 1024)?;
        if body.len() > 64 * 1024 {
            return Err(AuthError::Invalid);
        }
        let path = state.identity_session_path(
            &record.identity.issuer,
            &record.identity.subject,
            &session.session_key,
        );
        let mut marker = IdentitySessionMarker {
            schema_version: 2,
            issuer: record.identity.issuer.clone(),
            subject: record.identity.subject.clone(),
            sign_in_id: record.sign_in_id,
            session_key: session.session_key,
            parent_digest: *blake3::hash(&body).as_bytes(),
            expires_at: record.expires_at,
            account_revision: record.account_revision,
            session_generation: record.session_generation,
            authority_revision: 0,
            phase: Phase::Pending,
            children: Vec::new(),
            outbox: Vec::new(),
            preparation: None,
        };
        let etag = state
            .store
            .create_strict_with_etag(&path, marker.bytes()?)
            .await?;
        // A cancelled or failed parent creation leaves a denying Pending marker,
        // never an unindexed Active parent. Only its original CAS may activate.
        state
            .store
            .create_strict(&state.path("sessions", &session.session_key), body)
            .await?;
        let current = state
            .session_authority(&marker.issuer, &marker.subject)
            .await?;
        if current.account != authority.account
            || current.generation != authority.generation
            || current.blocked
        {
            return Err(AuthError::AccountChanged);
        }
        marker.phase = Phase::Active;
        marker.push(
            Initiator::SignIn,
            Change::SessionIssued {
                sign_in_id: marker.sign_in_id,
                account_revision: marker.account_revision,
                session_generation: marker.session_generation,
            },
        )?;
        marker.reserve_negatives()?;
        state.store.update(&path, marker.bytes()?, etag).await?;
        Ok(())
    }

    pub(super) async fn remove_session(&self, key: Key) -> Result<(), AuthError> {
        let path = self.state.path("sessions", &key);
        let (body, _) = match self
            .state
            .store
            .get_with_etag_bounded(&path, 64 * 1024)
            .await
        {
            Ok(v) => v,
            Err(StorageError::NotFound { .. }) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let parent: StoredSession = serde_json::from_slice(&body)?;
        if parent.format != 2 {
            return Err(AuthError::Invalid);
        }
        let marker_path = self.state.identity_session_path(
            &parent.identity.issuer,
            &parent.identity.subject,
            &key,
        );
        let git_tokens = match self
            .state
            .revoke_marker(
                &marker_path,
                Initiator::Browser {
                    sign_in_id: parent.sign_in_id,
                },
            )
            .await
        {
            Ok(git_tokens) => git_tokens,
            Err(AuthError::Storage(StorageError::NotFound { .. })) => false,
            Err(e) => return Err(e),
        };
        if let Some(session) = self.sessions.lock().await.remove(&key) {
            session.revoked.store(true, Ordering::Release);
        }
        {
            let mut tokens = self.git_tokens.lock().await;
            tokens.capture = Arc::new(());
            tokens.entries.retain(|_, entry| {
                if entry.value.session.session_key == key {
                    entry.value.revoked.store(true, Ordering::Release);
                    false
                } else {
                    true
                }
            });
        }
        if git_tokens {
            state::revocation_settled().await;
        }
        Ok(())
    }

    pub(super) async fn capture_git_attachment(
        &self,
        session: &Session,
    ) -> Result<(IdentitySessionMarker, ETag), AuthError> {
        self.require_session_prepared().await?;
        if self.load_session(session.session_key).await.is_none() {
            return Err(AuthError::Invalid);
        }
        let path = self.state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        );
        let (marker, etag) = self.state.marker(&path).await?;
        if marker.sign_in_id != session.sign_in_id {
            return Err(AuthError::Invalid);
        }
        marker.admits_positive()?;
        marker.reserve_negatives()?;
        Ok((marker, etag))
    }

    pub(super) async fn attach_git_child(
        &self,
        mut marker: IdentitySessionMarker,
        etag: ETag,
        key: Key,
        child: &StoredGitToken,
        digest: [u8; 32],
    ) -> Result<(), AuthError> {
        marker.admits_positive()?;
        if marker.sign_in_id != child.sign_in_id || marker.session_key != child.session_key {
            return Err(AuthError::Invalid);
        }
        marker.children.push(Child {
            key,
            digest,
            audit_id: child.audit_id,
            repository_id: child.repository_id,
            active: true,
        });
        marker.push(
            Initiator::Browser {
                sign_in_id: marker.sign_in_id,
            },
            Change::GitIssued {
                sign_in_id: marker.sign_in_id,
                account_revision: marker.account_revision,
                session_generation: marker.session_generation,
                credential_id: child.audit_id,
                repository_id: child.repository_id,
                access: child.access,
                close_related_issues: child.close_related_issues,
            },
        )?;
        marker.reserve_negatives()?;
        let path =
            self.state
                .identity_session_path(&marker.issuer, &marker.subject, &marker.session_key);
        // Never recapture after child creation: even an empty batch fence changes
        // authority_revision and defeats this exact previously-issued CAS.
        self.state
            .store
            .update(&path, marker.bytes()?, etag)
            .await?;
        Ok(())
    }

    pub(super) async fn remove_git_tokens(&self, session: &Arc<Session>) -> Result<(), AuthError> {
        if self.fence_git_tokens(session).await? {
            state::revocation_settled().await;
        }
        Ok(())
    }

    /// Revoke the session's Git tokens and return whether it had any.
    async fn fence_git_tokens(&self, session: &Arc<Session>) -> Result<bool, AuthError> {
        let cached = self.begin_git_fence(session).await;
        let path = self.state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        );
        for _ in 0..STATE_CAS_ATTEMPTS {
            let (mut marker, etag) = self.state.marker(&path).await?;
            if marker.sign_in_id != session.sign_in_id {
                return Err(AuthError::Invalid);
            }
            if marker.authority_revision >= u64::MAX - 1
                && !marker.children.iter().any(|v| v.active)
            {
                // The final session-negative slot stays reserved. Counter
                // exhaustion already rejects all new attachment admission.
                let fenced: Vec<_> = marker
                    .children
                    .iter()
                    .filter(|child| !child.active)
                    .map(|child| child.key)
                    .collect();
                self.finish_git_fence(session, &cached, &fenced).await;
                return Ok(!fenced.is_empty());
            }
            if marker.phase == Phase::Revoked
                || marker
                    .outbox
                    .iter()
                    .any(|v| matches!(v.delta.change, Change::GitBatchFenced { .. }))
            {
                let fenced: Vec<_> = marker
                    .children
                    .iter()
                    .filter(|child| !child.active)
                    .map(|child| child.key)
                    .collect();
                self.finish_git_fence(session, &cached, &fenced).await;
                return Ok(!fenced.is_empty());
            }
            let ids = marker
                .children
                .iter()
                .filter(|v| v.active)
                .map(|v| v.audit_id)
                .collect();
            for child in &mut marker.children {
                child.active = false;
            }
            marker.push(
                Initiator::Browser {
                    sign_in_id: marker.sign_in_id,
                },
                Change::GitBatchFenced {
                    sign_in_id: marker.sign_in_id,
                    credential_ids: ids,
                },
            )?;
            match self.state.store.update(&path, marker.bytes()?, etag).await {
                Err(StorageError::StateConflict { .. }) => continue,
                Ok(_) => {
                    let fenced: Vec<_> = marker.children.iter().map(|child| child.key).collect();
                    self.finish_git_fence(session, &cached, &fenced).await;
                    return Ok(!fenced.is_empty());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::Busy)
    }
}

#[cfg(test)]
mod tests;
