use super::*;
use crate::{
    RepositoryGroup,
    auth::{GROUP_SESSION_LIFETIME, principal::group_access},
    cells::{
        Address,
        directory::identities::{
            Identity as QualifiedIdentity, LookupIdentity, preparation::Status,
        },
    },
};
use futures_util::StreamExt;
use uuid::Uuid;

#[cfg(test)]
mod tests;

pub(crate) struct GroupEvidence(Arc<VerifiedSession>);
impl GroupEvidence {
    pub(crate) fn account_id(&self) -> Uuid {
        self.0.account
    }
    pub(crate) fn can_read(&self, grants: &[RepositoryGroup]) -> bool {
        matches!(
            &self.0.context.identity.source,
            IdentitySource::PreparedOriginal { .. }
        ) && self.0.context.identity.connection.provider == crate::AuthProvider::Oidc
            && self.0.expires_at > now_epoch().unwrap_or(u64::MAX)
            && group_access(&self.0.groups, grants).is_some()
    }
}
impl Authentication {
    pub(crate) async fn mention_group(
        &self,
        account: Uuid,
        grants: &[RepositoryGroup],
    ) -> Result<Option<GroupEvidence>, AuthError> {
        if account.is_nil() {
            return Err(AuthError::Invalid);
        }
        let state = &self.state;
        let progress = state
            .cells
            .query::<Status>(Address::Directory, None, ())
            .await?
            .output
            .ok_or(AuthError::PreparationRequired)?;
        if !progress.complete {
            return Err(AuthError::PreparationRequired);
        }
        state.original_namespace(&progress).await?;
        let original = IdentitySource::PreparedOriginal {
            connection: progress.connection,
            preparation_digest: progress.completed_digest()?,
        };
        let prefix = state.account_sessions_prefix(account, progress.connection);
        let mut markers = state.store.list_stream(&prefix);
        let oldest = now_epoch()?.saturating_sub(GROUP_SESSION_LIFETIME.as_secs() * 2);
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
            if meta.location
                != state.account_session_path(account, progress.connection, &session_key)
            {
                continue;
            }
            let Some(session) = state
                .session_check(session_key, None)
                .await
                .await
                .map_err(|source| AuthError::SessionVerification { source })?
            else {
                continue;
            };
            if session.account != account
                || session.context.identity.connection.connection != progress.connection
                || session.context.identity.source != original
            {
                continue;
            }
            let evidence = GroupEvidence(session);
            if evidence.can_read(grants) {
                return Ok(Some(evidence));
            }
        }
        Ok(None)
    }
    pub(crate) async fn revoke_identity(
        &self,
        identity: &QualifiedIdentity,
    ) -> Result<u64, AuthError> {
        if identity.connection.is_nil() || identity.identity.validate().is_err() {
            return Err(AuthError::Invalid);
        }
        let state = &self.state;
        let Some(binding) = state
            .cells
            .query::<LookupIdentity>(Address::Directory, None, identity.clone())
            .await?
            .output
        else {
            return Ok(0);
        };
        if binding.account.is_nil() {
            return Err(AuthError::Invalid);
        }
        let account = binding.account;
        let prefix = state.account_sessions_prefix(account, identity.connection);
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
            if marker.schema_version != MARKER_FORMAT
                || marker.account != account
                || marker.connection != identity.connection
                || meta.location
                    != state.account_session_path(account, identity.connection, &marker.session_key)
            {
                return Err(AuthError::Invalid);
            }
            // Several immutable bindings can own one account in this connection.
            // Logout for one claim must not retire a sibling identity's sessions.
            if marker.issuer != identity.identity.issuer
                || marker.subject != identity.identity.subject
            {
                continue;
            }
            // Fence in-progress creation before inspecting the parent: otherwise
            // removing a stale-looking marker can race the session's first write.
            marker.expires_at = 0;
            state
                .store
                .update(&meta.location, bounded_record(&marker, MARKER_BYTES)?, etag)
                .await?;
            let parent_path = state.path(SESSION_KIND, &marker.session_key);
            match state
                .store
                .get_with_etag_bounded(&parent_path, SESSION_BYTES)
                .await
            {
                Ok((body, _)) => {
                    let parent: StoredSession = serde_json::from_slice(&body)?;
                    if parent.format != SESSION_FORMAT
                        || parent.account != marker.account
                        || parent.context.identity.connection.connection != identity.connection
                        || parent.identity.issuer != identity.identity.issuer
                        || parent.identity.subject != identity.identity.subject
                        || parent.context.digest()? != marker.context_binding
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
    pub(super) async fn cleanup_marker(
        &self,
        marker: &IdentitySessionMarker,
        path: &ObjectPath,
    ) -> Result<(), AuthError> {
        for key in &marker.git_tokens {
            self.delete_if_present(&self.path(GIT_KIND, key)).await?;
        }
        self.delete_if_present(path).await
    }

    fn account_sessions_prefix(&self, account: Uuid, connection: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/connection-session-markers/{account}/{connection}/",
            self.prefix
        ))
    }
    pub(in crate::auth) fn account_session_path(
        &self,
        account: Uuid,
        connection: Uuid,
        key: &Key,
    ) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}.json",
            self.account_sessions_prefix(account, connection),
            hex_key(key)
        ))
    }
}
