use super::{
    AuthError, AuthState, Authentication, Flow, Identity, IdentitySessionMarker, Key,
    STATE_CAS_ATTEMPTS, Session, StoredSession, VerifiedSession, hex_key, now_epoch,
};
use bytes::Bytes;
use crab_storage::StorageError;
use futures_util::{FutureExt, future::Shared};
use object_store::path::Path as ObjectPath;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod context;
pub(in crate::auth) mod flows;
mod link_parent;
mod tenant_parent;
pub(crate) use flows::OAuthState;
pub(in crate::auth) use tenant_parent::capture_parent;
mod markers;
use super::StoredFlow;
#[cfg(test)]
pub(crate) use context::BindingContext;
pub(crate) use context::{
    AuthenticationEvidence, ConnectionContext, FlowPurpose, IdentityContext, IdentitySource,
    SessionContext, SignInContext, TenantTestFlowContext, TestFlowContext,
};
pub(crate) use markers::GroupEvidence;

pub(super) const SESSION_KIND: &str = "connection-sessions";
pub(super) const GIT_KIND: &str = "connection-git-tokens";
pub(super) const SESSION_FORMAT: u8 = 4;
pub(super) const SESSION_BYTES: u64 = 128 * 1024;
const MARKER_FORMAT: u32 = 4;
const MARKER_BYTES: u64 = 32 * 1024;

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

type AuthorityPaths = (ObjectPath, ObjectPath);
type SessionAuthority = (IdentitySessionMarker, super::AccountState);

#[derive(Clone)]
struct CachedSession {
    context: SessionContext,
    account: uuid::Uuid,
    identity: Identity,
    paths: AuthorityPaths,
}

impl Authentication {
    pub(super) async fn store_session(&self, session: Arc<Session>) -> Result<(), AuthError> {
        let state = &self.state;
        let now = now_epoch()?;
        if session.account.is_nil()
            || session.expires_at <= now
            || session.expires_at > session.context.expires_at_limit(&session.groups)
        {
            return Err(AuthError::Invalid);
        }
        let (provisioning, account) = tokio::try_join!(
            state.validate_session_context(&session.context, session.account, &session.identity),
            state.account_state(session.account)
        )?;
        let provisioning = provisioning.ok_or(AuthError::Invalid)?;
        if account.suspended || provisioning.state.suspended(provisioning.required) {
            return Err(AuthError::Suspended);
        }
        let record = StoredSession {
            format: SESSION_FORMAT,
            context: session.context.clone(),
            account: session.account,
            identity: session.identity.clone(),
            account_revision: account.revision,
            provisioning_revision: provisioning.state.revision(),
            groups: super::oidc::groups(session.groups.clone())?,
            csrf: session.csrf.clone(),
            expires_at: session.expires_at,
            git_tokens: Vec::new(),
        };
        let bytes = bounded_record(&record, SESSION_BYTES)?;
        let connection = session.context.identity.connection.connection;
        let marker_path =
            state.account_session_path(session.account, connection, &session.session_key);
        let marker = IdentitySessionMarker {
            schema_version: MARKER_FORMAT,
            connection,
            context_binding: session.context.digest()?,
            account: session.account,
            issuer: session.identity.issuer.clone(),
            subject: session.identity.subject.clone(),
            session_key: session.session_key,
            expires_at: session.expires_at,
            git_tokens: Vec::new(),
        };
        // Check both envelopes before publishing either half of the session.
        let marker_bytes = bounded_record(&marker, MARKER_BYTES)?;
        state
            .store
            .create_strict(&marker_path, marker_bytes)
            .await?;
        if let Err(error) = state
            .store
            .create_strict(&state.path(SESSION_KIND, &session.session_key), bytes)
            .await
        {
            let _ = state.store.delete(&marker_path).await;
            return Err(error.into());
        }
        let verified = async {
            let (body, _) = state
                .store
                .get_with_etag_bounded(&marker_path, MARKER_BYTES)
                .await?;
            let current: IdentitySessionMarker = serde_json::from_slice(&body)?;
            if current.schema_version != MARKER_FORMAT
                || current.connection != marker.connection
                || current.context_binding != marker.context_binding
                || current.account != marker.account
                || current.issuer != marker.issuer
                || current.subject != marker.subject
                || current.session_key != marker.session_key
                || current.expires_at != marker.expires_at
            {
                return Err(AuthError::Invalid);
            }
            let (current, current_account) = tokio::try_join!(
                state.validate_session_context(
                    &session.context,
                    session.account,
                    &session.identity
                ),
                state.account_state(marker.account)
            )?;
            if current != Some(provisioning) || current_account != account {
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

    pub(super) async fn load_session(
        &self,
        session_key: Key,
    ) -> Result<Option<Arc<Session>>, AuthError> {
        self.load_session_scoped(session_key, None).await
    }

    pub(super) async fn load_session_scoped(
        &self,
        session_key: Key,
        required_git_token: Option<Key>,
    ) -> Result<Option<Arc<Session>>, AuthError> {
        let state = &self.state;
        let cached = {
            let mut sessions = self.sessions.lock().await;
            sessions.retain(|_, session| session.active());
            sessions.get(&session_key).map(|session| {
                let connection = session.context.identity.connection.connection;
                let paths =
                    state.session_authority_paths(session.account, connection, &session_key);
                CachedSession {
                    context: session.context.clone(),
                    account: session.account,
                    identity: session.identity.clone(),
                    paths,
                }
            })
        };
        let checked = state
            .session_check(session_key, cached)
            .await
            .await
            .map_err(|source| AuthError::SessionVerification { source })?;
        let Some(checked) = checked else {
            return Ok(None);
        };
        if required_git_token.is_some_and(|token| !checked.git_tokens.contains(&token)) {
            return Ok(None);
        }
        let session = Arc::new(Session {
            context: checked.context.clone(),
            account: checked.account,
            identity: checked.identity.clone(),
            groups: checked.groups.clone(),
            csrf: checked.csrf.clone(),
            expires_at: checked.expires_at,
            session_key,
            revoked: AtomicBool::new(false),
        });
        if !session.active() {
            return Ok(None);
        }
        let mut sessions = self.sessions.lock().await;
        if let Some(cached) = sessions.get(&session_key) {
            if cached.context == session.context
                && cached.account == session.account
                && cached.identity == session.identity
                && cached.groups == session.groups
                && cached.csrf == session.csrf
                && cached.expires_at == session.expires_at
            {
                return Ok(Some(Arc::clone(cached)));
            }
            cached.revoked.store(true, Ordering::Release);
        }
        if sessions.len() < 4096 {
            sessions.insert(session_key, Arc::clone(&session));
        }
        Ok(Some(session))
    }

    pub(super) async fn remove_session(&self, session_key: Key) -> Result<(), AuthError> {
        let state = &self.state;
        let path = state.path(SESSION_KIND, &session_key);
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
            if record.format != SESSION_FORMAT || record.account.is_nil() {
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
                schema_version: MARKER_FORMAT,
                connection: stored.context.identity.connection.connection,
                context_binding: stored.context.digest()?,
                account: stored.account,
                issuer: stored.identity.issuer,
                subject: stored.identity.subject,
                session_key,
                expires_at: 0,
                git_tokens: stored.git_tokens,
            };
            let marker_path =
                state.account_session_path(marker.account, marker.connection, &session_key);
            // Keep the bounded token cleanup inventory after deleting the parent,
            // so a failed deletion can resume through the account marker.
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
}

impl AuthState {
    pub(super) async fn session_issuance(
        &self,
        session: &Session,
    ) -> Result<Option<(u64, u64)>, AuthError> {
        if !session.active() {
            return Ok(None);
        }
        let Some(checked) = self
            .session_check(session.session_key, None)
            .await
            .await
            .map_err(|source| AuthError::SessionVerification { source })?
        else {
            return Ok(None);
        };
        if !session.active()
            || checked.expires_at <= now_epoch()?
            || checked.context != session.context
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
        cached: Option<CachedSession>,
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
            state
                .verify_session(session_key, cached)
                .await
                .map_err(Arc::new)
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
        cached: Option<CachedSession>,
    ) -> Result<Option<Arc<VerifiedSession>>, AuthError> {
        let path = self.path(SESSION_KIND, &session_key);
        let record = self.store.get_with_etag_bounded(&path, SESSION_BYTES);
        let prefetched = async {
            if let Some(plan) = cached.as_ref() {
                Some(tokio::join!(
                    self.validate_session_context(&plan.context, plan.account, &plan.identity),
                    self.read_session_authority(&plan.paths)
                ))
            } else {
                None
            }
        };
        let (record, prefetched) = tokio::join!(record, prefetched);
        let record = match record {
            Ok((body, _)) => body,
            Err(StorageError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let record: StoredSession = match serde_json::from_slice(&record) {
            Ok(record) => record,
            Err(_) => return Ok(None),
        };
        if record.format != SESSION_FORMAT
            || record.account.is_nil()
            || record.expires_at <= now_epoch()?
            || record.expires_at > record.context.expires_at_limit(&record.groups)
            || record.context.identity.connection.provider == crate::AuthProvider::GitHub
                && !record.groups.is_empty()
        {
            return Ok(None);
        }
        let connection = record.context.identity.connection.connection;
        let paths = self.session_authority_paths(record.account, connection, &session_key);
        // A cache entry only schedules independent reads. Its proof can serve
        // this record only after every authority input matches durable bytes.
        let (context, authority) = match (cached, prefetched) {
            (Some(plan), Some(proof))
                if plan.context == record.context
                    && plan.account == record.account
                    && plan.identity == record.identity
                    && plan.paths == paths =>
            {
                proof
            }
            _ => tokio::join!(
                self.validate_session_context(&record.context, record.account, &record.identity),
                self.read_session_authority(&paths)
            ),
        };
        let Some(provisioning) = context? else {
            return Ok(None);
        };
        let Some((marker, account)) = authority? else {
            return Ok(None);
        };
        if marker.schema_version != MARKER_FORMAT
            || marker.connection != connection
            || marker.context_binding != record.context.digest()?
            || marker.account != record.account
            || marker.session_key != session_key
            || marker.issuer != record.identity.issuer
            || marker.subject != record.identity.subject
            || marker.expires_at != record.expires_at
            || account.suspended
            || account.revision != record.account_revision
            || provisioning.state.suspended(provisioning.required)
            || provisioning.state.revision() != record.provisioning_revision
        {
            return Ok(None);
        }
        let groups = match super::oidc::groups(record.groups) {
            Ok(groups) => groups,
            Err(AuthError::Invalid) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(Arc::new(VerifiedSession {
            context: record.context,
            account: record.account,
            account_revision: record.account_revision,
            provisioning_revision: record.provisioning_revision,
            identity: record.identity,
            groups,
            csrf: record.csrf,
            expires_at: record.expires_at,
            git_tokens: record.git_tokens,
        })))
    }

    fn session_authority_paths(
        &self,
        account: uuid::Uuid,
        connection: uuid::Uuid,
        session_key: &Key,
    ) -> AuthorityPaths {
        (
            self.account_session_path(account, connection, session_key),
            self.account_path(account),
        )
    }

    async fn read_session_authority(
        &self,
        (marker_path, account_path): &AuthorityPaths,
    ) -> Result<Option<SessionAuthority>, AuthError> {
        let (marker, account) = tokio::join!(
            self.store.get_with_etag_bounded(marker_path, MARKER_BYTES),
            self.read_account(account_path)
        );
        let marker = match marker {
            Ok((body, _)) => match serde_json::from_slice(&body) {
                Ok(marker) => marker,
                Err(_) => return Ok(None),
            },
            Err(StorageError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some((marker, account?)))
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
}

#[cfg(test)]
mod tests;
