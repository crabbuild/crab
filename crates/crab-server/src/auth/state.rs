use super::{
    AuthError, AuthState, Authentication, GROUP_SESSION_LIFETIME, IdentitySessionMarker, Key,
    Session, StoredSession, VerifiedSession, hex_key, now_epoch, principal::group_access,
};
use crate::{RepositoryGroup, cells::repository::git_log::Authority};
use crab_storage::StorageError;
use futures_util::{FutureExt, StreamExt, future::Shared};
use object_store::path::Path as ObjectPath;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long Git requests may rely on one check of their credential.
///
/// Every replica must use the same limit, because a revocation waits for it.
const CHECK_REUSE: Duration = Duration::from_secs(2);
const CHECK_ATTEMPTS: usize = 3;

/// Wait until no replica can still rely on a check that preceded a revocation.
///
/// Call this after the revocation is durable and before reporting it as done.
pub(super) async fn revocation_settled() {
    // The margin covers clocks that run at slightly different rates.
    tokio::time::sleep(CHECK_REUSE + CHECK_REUSE / 10).await;
    // The last push that passed such a check still has this long to commit.
    Authority::settled().await;
}

/// Whether a request may rely on a check that `started` before its first read.
pub(super) fn is_current(started: Instant) -> bool {
    started.elapsed() < CHECK_REUSE
}

/// Repeat a `check` that passed until it did so in time.
///
/// Slow storage can stretch one beyond the report of a revocation that its first reads
/// missed. A refusal stands, because what ends a credential never reverts.
pub(super) async fn in_time<T, F>(check: impl Fn() -> F) -> Result<Option<T>, AuthError>
where
    F: Future<Output = Result<Option<T>, AuthError>>,
{
    for _ in 0..CHECK_ATTEMPTS {
        let started = Instant::now();
        let passed = check().await?;
        if passed.is_none() || is_current(started) {
            return Ok(passed);
        }
    }
    Err(AuthError::Busy)
}

/// A credential that passed its durable checks.
pub(super) struct Checked<T> {
    pub(super) value: T,
    /// Time before the first of these checks read storage.
    pub(super) started: Instant,
}

impl<T> Checked<T> {
    pub(super) fn is_current(&self) -> bool {
        is_current(self.started)
    }
}

pub(crate) struct GroupEvidence(Arc<VerifiedSession>);

impl GroupEvidence {
    pub(crate) fn can_read(&self, grants: &[RepositoryGroup]) -> bool {
        self.0.expires_at > now_epoch().unwrap_or(u64::MAX)
            && group_access(&self.0.groups, grants).is_some()
    }
}

impl Authentication {
    pub(crate) async fn verified_owner_account(
        &self,
        principal: &super::Principal,
    ) -> Option<(crate::cells::directory::IdentityKey, u64)> {
        let session = principal.user_session()?;
        let revision = self.verified_account_revision(session).await?;
        Some((
            crate::cells::directory::IdentityKey {
                issuer: session.identity.issuer.clone(),
                subject: session.identity.subject.clone(),
            },
            revision,
        ))
    }

    pub(crate) async fn verified_account_revision(&self, session: &Session) -> Option<u64> {
        if !session.active() {
            return None;
        }
        let checked = self
            .state
            .session_check(session.session_key, None)
            .await
            .await?;
        if checked.sign_in_id != session.sign_in_id
            || checked.identity != session.identity
            || checked.expires_at <= now_epoch().ok()?
        {
            return None;
        }
        Some(checked.account_revision)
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
            let paths = state.session_authority_paths(issuer, subject, &session_key);
            if meta.location != paths.0 {
                continue;
            }
            let Some(session) = state.session_check(session_key, Some(paths)).await.await else {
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

    pub(super) async fn load_session(&self, session_key: Key) -> Option<Arc<Session>> {
        self.load_session_scoped(session_key, None).await
    }

    pub(super) async fn load_session_scoped(
        &self,
        session_key: Key,
        required_git_token: Option<(Key, [u8; 32])>,
    ) -> Option<Arc<Session>> {
        let state = &self.state;
        let cached_paths = {
            let mut sessions = self.sessions.lock().await;
            sessions.retain(|_, session| session.active());
            sessions.get(&session_key).map(|session| {
                let identity = &session.identity;
                state.session_authority_paths(&identity.issuer, &identity.subject, &session_key)
            })
        };
        let read = state.session_check(session_key, cached_paths).await;
        let checked = read.await?;
        // The marker owns detachment; immutable child storage can outlive revocation.
        if required_git_token.is_some_and(|token| !checked.git_tokens.contains(&token)) {
            return None;
        }
        let session = Arc::new(Session {
            sign_in_id: checked.sign_in_id,
            identity: checked.identity.clone(),
            github_login: checked.github_login.clone(),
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
                if cached.sign_in_id == session.sign_in_id
                    && cached.identity == session.identity
                    && cached.github_login == session.github_login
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
            None
        }
    }
}

impl AuthState {
    async fn session_check(
        &self,
        session_key: Key,
        cached_paths: Option<(ObjectPath, ObjectPath)>,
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
            let verify = || async {
                let session = state.verify_session(session_key, cached_paths.as_ref());
                Ok(session.await)
            };
            in_time(verify).await.ok().flatten()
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
        cached_paths: Option<&(ObjectPath, ObjectPath)>,
    ) -> Option<Arc<VerifiedSession>> {
        let session_path = self.path("sessions", &session_key);
        let record = self.store.get_with_etag_bounded(&session_path, 64 * 1024);
        let cached = async { self.read_session_authority(cached_paths?).await };
        // Cached addresses only overlap I/O. The current record selects the
        // session marker and account revision before any grant is admitted.
        let (record, cached) = tokio::join!(record, cached);
        let body = record.ok()?.0;
        let digest = *blake3::hash(&body).as_bytes();
        let record: StoredSession = serde_json::from_slice(&body).ok()?;
        if record.format != 2
            || record.sign_in_id.is_nil()
            || record.expires_at <= now_epoch().ok()?
        {
            return None;
        }
        let identity = &record.identity;
        let paths = self.session_authority_paths(&identity.issuer, &identity.subject, &session_key);
        let (marker, account) = if cached_paths == Some(&paths) {
            cached?
        } else {
            self.read_session_authority(&paths).await?
        };
        if !marker.permits(&record, digest, session_key)
            || account.account.suspended
            || account.account.revision != record.account_revision
            || account.generation != record.session_generation
        {
            return None;
        }
        Some(Arc::new(VerifiedSession {
            sign_in_id: record.sign_in_id,
            identity: record.identity,
            github_login: record.github_login,
            account_revision: record.account_revision,
            groups: super::oidc::groups(record.groups).ok()?,
            csrf: record.csrf,
            expires_at: record.expires_at,
            git_tokens: marker
                .children
                .into_iter()
                .filter(|v| v.active)
                .map(|v| (v.key, v.digest))
                .collect(),
        }))
    }

    fn session_authority_paths(
        &self,
        issuer: &str,
        subject: &str,
        session_key: &Key,
    ) -> (ObjectPath, ObjectPath) {
        (
            self.identity_session_path(issuer, subject, session_key),
            self.account_path(issuer, subject),
        )
    }

    async fn read_session_authority(
        &self,
        (marker_path, account_path): &(ObjectPath, ObjectPath),
    ) -> Option<(
        IdentitySessionMarker,
        super::accounts::sessions::SessionAuthority,
    )> {
        let (marker, account) = tokio::join!(
            self.marker(marker_path),
            self.session_authority_at(account_path),
        );
        Some((marker.ok()?.0, account.ok()?))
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
            "{}/identity-sessions/{}/",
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
