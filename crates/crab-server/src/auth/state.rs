use super::{
    AuthError, AuthState, Authentication, Flow, GROUP_SESSION_LIFETIME, IdentitySessionMarker, Key,
    STATE_CAS_ATTEMPTS, Session, StoredFlow, StoredSession, VerifiedSession, hex_key, now_epoch,
    principal::group_access,
};
use crate::RepositoryGroup;
use bytes::Bytes;
use crab_storage::StorageError;
use futures_util::{FutureExt, StreamExt, future::Shared};
use object_store::path::Path as ObjectPath;
use openidconnect::{Nonce, PkceCodeVerifier};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const SESSION_BYTES: u64 = 128 * 1024;
pub(super) const MARKER_BYTES: u64 = 32 * 1024;

pub(super) fn bounded_record<T: serde::Serialize>(
    record: &T,
    limit: u64,
) -> Result<Bytes, AuthError> {
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() as u64 > limit {
        return Err(AuthError::Invalid);
    }
    Ok(Bytes::from(bytes))
}

pub(crate) struct GroupEvidence(Arc<VerifiedSession>);

impl GroupEvidence {
    pub(crate) fn account_id(&self) -> uuid::Uuid {
        self.0.account
    }

    pub(crate) fn can_read(&self, grants: &[RepositoryGroup]) -> bool {
        self.0.expires_at > now_epoch().unwrap_or(u64::MAX)
            && group_access(&self.0.groups, grants).is_some()
    }
}

impl Authentication {
    fn flow_binding(&self) -> Result<Key, AuthError> {
        let redirect = self
            .config
            .public_url
            .join("auth/callback")
            .map_err(AuthError::provider)?;
        let github = (self.config.provider == crate::AuthProvider::GitHub)
            .then(|| self.config.github.clone().unwrap_or_default())
            .map(|config| (config.authorize_url, config.token_url, config.api_url));
        let client = serde_json::to_vec(&(
            self.config.provider,
            self.issuer(),
            &self.config.client_id,
            redirect.as_str(),
            github,
        ))?;
        Ok(blake3::derive_key(
            "crab sign-in client binding v1",
            &client,
        ))
    }

    pub(crate) async fn mention_group(
        &self,
        subject: &str,
        grants: &[RepositoryGroup],
    ) -> Result<Option<GroupEvidence>, StorageError> {
        let issuer = self.issuer();
        let state = &self.state;
        let prefix = state.identity_sessions_prefix(issuer, subject);
        let mut markers = state.store.list_stream(&prefix);
        // Old markers can remain after browser expiry. Use metadata to skip
        // stale records, leaving clock skew margin before verifying each session.
        let oldest = now_epoch()
            .unwrap_or(0)
            .saturating_sub(GROUP_SESSION_LIFETIME.as_secs() * 2);
        while let Some(meta) = markers.next().await {
            let meta = meta?;
            if u64::try_from(meta.last_modified.timestamp()).is_ok_and(|time| time < oldest) {
                continue;
            }
            let Some(digest) = meta
                .location
                .filename()
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            let Ok(digest) = blake3::Hash::from_hex(digest) else {
                continue;
            };
            let session_key = *digest.as_bytes();
            if meta.location != state.identity_session_path(issuer, subject, &session_key) {
                continue;
            }
            let Some(session) = state.session_check(session_key, None).await.await else {
                continue;
            };
            if session.identity.issuer == issuer && session.identity.subject == subject {
                let evidence = GroupEvidence(session);
                if evidence.can_read(grants) {
                    return Ok(Some(evidence));
                }
            }
        }
        Ok(None)
    }

    pub(super) async fn store_flow(&self, state_key: Key, flow: Flow) -> Result<(), AuthError> {
        if flow.provider != self.config.provider {
            return Err(AuthError::Invalid);
        }
        let state = &self.state;
        let record = StoredFlow {
            format: 3,
            client_binding: self.flow_binding()?,
            provider: flow.provider,
            nonce: flow.nonce.secret().clone(),
            verifier: flow.verifier.secret().clone(),
            return_to: flow.return_to,
            expires_at: flow.expires_at,
            consumed: false,
        };
        state
            .store
            .create_strict(
                &state.path("flows", &state_key),
                Bytes::from(serde_json::to_vec(&record)?),
            )
            .await?;
        Ok(())
    }

    pub(super) async fn take_flow(&self, state_key: Key) -> Result<Flow, AuthError> {
        let state = &self.state;
        let path = state.path("flows", &state_key);
        let (body, etag) = state
            .store
            .get_with_etag_bounded(&path, 64 * 1024)
            .await
            .map_err(|error| match error {
                StorageError::NotFound { .. } => AuthError::Invalid,
                other => AuthError::Storage(other),
            })?;
        let mut record: StoredFlow = serde_json::from_slice(&body)?;
        // Shared storage is not proof that two serving replicas represent the
        // same login client. Reject replacement intent before consuming state
        // or releasing a code/PKCE verifier to a different provider endpoint.
        if record.format != 3 || record.client_binding != self.flow_binding()? {
            return Err(AuthError::Invalid);
        }
        if record.consumed || record.expires_at <= now_epoch()? {
            let _ = state.store.delete(&path).await;
            return Err(AuthError::Invalid);
        }
        record.consumed = true;
        state
            .store
            .update(&path, Bytes::from(serde_json::to_vec(&record)?), etag)
            .await
            .map_err(|error| match error {
                StorageError::StateConflict { .. } => AuthError::Invalid,
                other => AuthError::Storage(other),
            })?;
        Ok(Flow {
            provider: record.provider,
            nonce: Nonce::new(record.nonce),
            verifier: PkceCodeVerifier::new(record.verifier),
            return_to: record.return_to,
            expires_at: record.expires_at,
        })
    }

    pub(super) async fn store_session(&self, session: Arc<Session>) -> Result<(), AuthError> {
        if session.account.is_nil() {
            return Err(AuthError::Invalid);
        }
        let state = &self.state;
        let (account, provisioning) = tokio::try_join!(
            state.account_state(session.account),
            state.provisioning_state(&session.identity.issuer, &session.identity.subject),
        )?;
        if account.suspended || provisioning.suspended(state.require_provisioning) {
            return Err(AuthError::Suspended);
        }
        let record = StoredSession {
            format: 3,
            account: session.account,
            identity: session.identity.clone(),
            account_revision: account.revision,
            provisioning_revision: provisioning.revision(),
            groups: session.groups.clone(),
            csrf: session.csrf.clone(),
            expires_at: session.expires_at,
            git_tokens: Vec::new(),
        };
        let marker_path = state.identity_session_path(
            &session.identity.issuer,
            &session.identity.subject,
            &session.session_key,
        );
        let marker = IdentitySessionMarker {
            schema_version: 3,
            account: session.account,
            issuer: session.identity.issuer.clone(),
            subject: session.identity.subject.clone(),
            session_key: session.session_key,
            expires_at: session.expires_at,
            git_tokens: Vec::new(),
        };
        // Validate both envelopes before the first durable write; an oversized
        // parent must not leave a marker that no session reader can complete.
        let record_bytes = bounded_record(&record, SESSION_BYTES)?;
        let marker_bytes = bounded_record(&marker, MARKER_BYTES)?;
        state
            .store
            .create_strict(&marker_path, marker_bytes)
            .await?;
        if let Err(error) = state
            .store
            .create_strict(
                &state.path("account-sessions", &session.session_key),
                record_bytes,
            )
            .await
        {
            let _ = state.store.delete(&marker_path).await;
            return Err(error.into());
        }
        // Revocation fences the marker before removing the parent. Recheck after
        // creation so a login racing that removal cannot publish an unindexed session.
        let verified = async {
            let (body, _) = state
                .store
                .get_with_etag_bounded(&marker_path, MARKER_BYTES)
                .await?;
            let current: IdentitySessionMarker = serde_json::from_slice(&body)?;
            if current.schema_version != 3
                || current.account != marker.account
                || current.issuer != marker.issuer
                || current.subject != marker.subject
                || current.session_key != marker.session_key
                || current.expires_at != marker.expires_at
            {
                return Err(AuthError::Invalid);
            }
            // A suspension may have committed while the session was being written.
            if state.account_state(marker.account).await? != account
                || state
                    .provisioning_state(&marker.issuer, &marker.subject)
                    .await?
                    != provisioning
            {
                return Err(AuthError::Suspended);
            }
            Ok(())
        }
        .await;
        if let Err(error) = verified {
            let _ = self.remove_session(session.session_key).await;
            return Err(error);
        }
        Ok(())
    }

    pub(super) async fn load_session(&self, session_key: Key) -> Option<Arc<Session>> {
        self.load_session_scoped(session_key, None).await
    }

    pub(super) async fn load_session_scoped(
        &self,
        session_key: Key,
        required_git_token: Option<Key>,
    ) -> Option<Arc<Session>> {
        let state = &self.state;
        let cached_paths = self.sessions.lock().await.get(&session_key).map(|session| {
            let identity = &session.identity;
            state.session_authority_paths(
                session.account,
                &identity.issuer,
                &identity.subject,
                &session_key,
            )
        });
        let read = state.session_check(session_key, cached_paths).await;
        let checked = read.await?;
        // Revocation commits on the parent. Token storage cleanup can finish later.
        if required_git_token.is_some_and(|token| !checked.git_tokens.contains(&token)) {
            return None;
        }
        let session = Arc::new(Session {
            account: checked.account,
            identity: checked.identity.clone(),
            groups: checked.groups.clone(),
            csrf: checked.csrf.clone(),
            expires_at: checked.expires_at,
            session_key,
            revoked: AtomicBool::new(false),
        });
        if session.active() {
            let mut sessions = self.sessions.lock().await;
            sessions.retain(|_, session| session.active());
            if let Some(cached) = sessions.get(&session_key) {
                if cached.account == session.account
                    && cached.identity == session.identity
                    && cached.groups == session.groups
                    && cached.csrf == session.csrf
                    && cached.expires_at == session.expires_at
                {
                    return Some(Arc::clone(cached));
                }
                cached.revoked.store(true, Ordering::Release);
            }
            if sessions.len() < 4096 {
                sessions.insert(session_key, Arc::clone(&session));
            }
            Some(session)
        } else {
            let _ = self.remove_session(session_key).await;
            None
        }
    }

    pub(super) async fn remove_session(&self, session_key: Key) -> Result<(), AuthError> {
        let state = &self.state;
        let path = state.path("account-sessions", &session_key);
        let mut stored = None;
        for attempt in 0..STATE_CAS_ATTEMPTS {
            let (body, etag) = match state
                .store
                .get_with_etag_bounded(&path, SESSION_BYTES)
                .await
            {
                Ok(value) => value,
                Err(StorageError::NotFound { .. }) => break,
                Err(error) => return Err(error.into()),
            };
            let mut record: StoredSession = serde_json::from_slice(&body)?;
            if record.format != 3 || record.account.is_nil() {
                return Err(AuthError::Invalid);
            }
            // Fence token attachment before taking the cleanup inventory. The
            // durable expired parent rejects new credentials during a retry.
            record.expires_at = 0;
            match state
                .store
                .update(&path, bounded_record(&record, SESSION_BYTES)?, etag)
                .await
            {
                Ok(_) => {
                    stored = Some(record);
                    break;
                }
                Err(StorageError::StateConflict { .. }) if attempt + 1 < STATE_CAS_ATTEMPTS => {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        if let Some(stored) = stored {
            let marker = IdentitySessionMarker {
                schema_version: 3,
                account: stored.account,
                issuer: stored.identity.issuer,
                subject: stored.identity.subject,
                session_key,
                expires_at: 0,
                git_tokens: stored.git_tokens,
            };
            let marker_path =
                state.identity_session_path(&marker.issuer, &marker.subject, &session_key);
            // Keep the bounded token cleanup inventory after deleting the parent,
            // so a failed deletion can resume through the identity marker.
            state
                .store
                .put_overwrite(&marker_path, bounded_record(&marker, MARKER_BYTES)?)
                .await?;
            state.delete_if_present(&path).await?;
            state.cleanup_marker(&marker, &marker_path).await?;
        }
        if let Some(session) = self.sessions.lock().await.remove(&session_key) {
            session.revoked.store(true, Ordering::Release);
        }
        self.git_tokens.lock().await.retain(|_, token| {
            if token.session.session_key == session_key {
                token.revoked.store(true, Ordering::Release);
                token.session.revoked.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
        Ok(())
    }

    pub(crate) async fn revoke_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<u64, AuthError> {
        let state = &self.state;
        let prefix = state.identity_sessions_prefix(issuer, subject);
        let mut stream = state.store.list_stream(&prefix);
        let mut revoked = 0;
        while let Some(meta) = stream.next().await {
            let meta = meta?;
            let (body, etag) = match state
                .store
                .get_with_etag_bounded(&meta.location, MARKER_BYTES)
                .await
            {
                Ok(value) => value,
                Err(StorageError::NotFound { .. }) => continue,
                Err(error) => return Err(error.into()),
            };
            let mut marker: IdentitySessionMarker = serde_json::from_slice(&body)?;
            if marker.schema_version != 3
                || marker.account.is_nil()
                || marker.issuer != issuer
                || marker.subject != subject
                || meta.location
                    != state.identity_session_path(issuer, subject, &marker.session_key)
            {
                return Err(AuthError::Invalid);
            }
            // Fence in-progress creation before inspecting the parent: otherwise
            // removing a stale-looking marker can race the session's first write.
            marker.expires_at = 0;
            state
                .store
                .update(&meta.location, bounded_record(&marker, MARKER_BYTES)?, etag)
                .await?;
            let parent_path = state.path("account-sessions", &marker.session_key);
            match state
                .store
                .get_with_etag_bounded(&parent_path, SESSION_BYTES)
                .await
            {
                Ok((body, _)) => {
                    let parent: StoredSession = serde_json::from_slice(&body)?;
                    if parent.format != 3
                        || parent.account != marker.account
                        || parent.identity.issuer != issuer
                        || parent.identity.subject != subject
                    {
                        return Err(AuthError::Invalid);
                    }
                }
                Err(StorageError::NotFound { .. }) => {}
                Err(error) => return Err(error.into()),
            }
            self.remove_session(marker.session_key).await?;
            state.cleanup_marker(&marker, &meta.location).await?;
            revoked += 1;
        }
        Ok(revoked)
    }
}

impl AuthState {
    /// Revalidates the exact browser parent and returns its durable lifecycle pins.
    pub(super) async fn session_issuance(
        &self,
        session: &Session,
    ) -> Result<Option<(u64, u64)>, AuthError> {
        if !session.active() {
            return Ok(None);
        }
        let Some(checked) = self.session_check(session.session_key, None).await.await else {
            return Ok(None);
        };
        if !session.active()
            || checked.expires_at <= now_epoch()?
            || checked.account != session.account
            || checked.identity != session.identity
            || checked.csrf != session.csrf
            || checked.expires_at != session.expires_at
            || checked.groups != session.groups
        {
            return Ok(None);
        }
        Ok(Some((
            checked.account_revision,
            checked.provisioning_revision,
        )))
    }

    async fn session_check(
        &self,
        session_key: Key,
        cached_paths: Option<(ObjectPath, ObjectPath, ObjectPath)>,
    ) -> Shared<super::SessionCheck> {
        let mut pending = self.pending_checks.lock().await;
        if let Some(read) = pending.get(&session_key).and_then(|read| read.upgrade()) {
            return read;
        }
        if pending.len() >= 4096 {
            pending.retain(|_, read| read.upgrade().is_some());
        }
        // At capacity the same fresh check runs without retaining another key.
        let registered = pending.len() < 4096;
        let state = self.clone();
        let read = async move {
            tokio::task::yield_now().await;
            // Enrollment ends before either provider read starts. Later arrivals
            // must observe fresh durable state, including completed revocations.
            if registered {
                state.pending_checks.lock().await.remove(&session_key);
            }
            state.verify_session(session_key, cached_paths).await
        }
        .boxed()
        .shared();
        // Weak entries cannot retain a producer after its last caller leaves.
        if registered && let Some(weak) = read.downgrade() {
            pending.insert(session_key, weak);
        }
        read
    }

    async fn verify_session(
        &self,
        session_key: Key,
        cached_paths: Option<(ObjectPath, ObjectPath, ObjectPath)>,
    ) -> Option<Arc<VerifiedSession>> {
        let session_path = self.path("account-sessions", &session_key);
        let record = self
            .store
            .get_with_etag_bounded(&session_path, SESSION_BYTES);
        let cached = async {
            let paths = cached_paths.as_ref()?;
            self.read_session_authority(paths).await
        };
        // Cached addresses only overlap I/O. The current record selects the
        // session marker and account revision before any grant is admitted.
        let (record, cached) = tokio::join!(record, cached);
        let record: StoredSession = serde_json::from_slice(&record.ok()?.0).ok()?;
        let identity = &record.identity;
        let paths = self.session_authority_paths(
            record.account,
            &identity.issuer,
            &identity.subject,
            &session_key,
        );
        let (marker, account, provisioning) = if cached_paths.as_ref() == Some(&paths) {
            cached?
        } else {
            self.read_session_authority(&paths).await?
        };
        if record.format != 3
            || record.account.is_nil()
            || marker.schema_version != 3
            || marker.account != record.account
            || marker.session_key != session_key
            || marker.issuer != record.identity.issuer
            || marker.subject != record.identity.subject
            || marker.expires_at != record.expires_at
            || account.suspended
            || account.revision != record.account_revision
            || provisioning.suspended(self.require_provisioning)
            || provisioning.revision() != record.provisioning_revision
        {
            return None;
        }
        Some(Arc::new(VerifiedSession {
            account_revision: record.account_revision,
            provisioning_revision: record.provisioning_revision,
            account: record.account,
            identity: record.identity,
            groups: super::oidc::groups(record.groups).ok()?,
            csrf: record.csrf,
            expires_at: record.expires_at,
            git_tokens: record.git_tokens,
        }))
    }

    fn session_authority_paths(
        &self,
        account: uuid::Uuid,
        issuer: &str,
        subject: &str,
        session_key: &Key,
    ) -> (ObjectPath, ObjectPath, ObjectPath) {
        (
            self.identity_session_path(issuer, subject, session_key),
            self.account_path(account),
            self.provisioning_path(issuer, subject),
        )
    }

    async fn read_session_authority(
        &self,
        (marker_path, account_path, provisioning_path): &(ObjectPath, ObjectPath, ObjectPath),
    ) -> Option<(
        IdentitySessionMarker,
        super::AccountState,
        super::accounts::ProvisioningState,
    )> {
        let (marker, account, provisioning) = tokio::join!(
            self.store.get_with_etag_bounded(marker_path, MARKER_BYTES),
            self.read_account(account_path),
            self.read_provisioning(provisioning_path),
        );
        Some((
            serde_json::from_slice(&marker.ok()?.0).ok()?,
            account.ok()?,
            provisioning.ok()?,
        ))
    }

    pub(super) async fn cleanup_marker(
        &self,
        marker: &IdentitySessionMarker,
        path: &ObjectPath,
    ) -> Result<(), AuthError> {
        for key in &marker.git_tokens {
            self.delete_if_present(&self.path("git-tokens", key))
                .await?;
        }
        self.delete_if_present(path).await
    }
    pub(super) async fn delete_if_present(&self, path: &ObjectPath) -> Result<(), AuthError> {
        match self.store.delete(path).await {
            Ok(()) | Err(StorageError::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn path(&self, kind: &str, key: &Key) -> ObjectPath {
        ObjectPath::from(format!("{}/{kind}/{}", self.prefix, hex_key(key)))
    }

    pub(super) fn identity_sessions_prefix(&self, issuer: &str, subject: &str) -> ObjectPath {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"crab identity sessions v1\0");
        hasher.update(issuer.as_bytes());
        hasher.update(b"\0");
        hasher.update(subject.as_bytes());
        ObjectPath::from(format!(
            "{}/account-session-markers/{}/",
            self.prefix,
            hasher.finalize().to_hex()
        ))
    }

    pub(super) fn identity_session_path(
        &self,
        issuer: &str,
        subject: &str,
        key: &Key,
    ) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}.json",
            self.identity_sessions_prefix(issuer, subject),
            hex_key(key)
        ))
    }
}
