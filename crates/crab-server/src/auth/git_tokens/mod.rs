use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{
    AuthError, AuthState, Authentication, GitToken, Key, Principal, STATE_CAS_ATTEMPTS, Session,
    StoredGitToken, StoredSession, key, now_epoch,
};
use crate::{RepositoryAccess, server::Server};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use bytes::Bytes;
use crab_storage::StorageError;
use openidconnect::CsrfToken;
use serde::Deserialize;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenRequest {
    owner: String,
    repository: String,
    access: GitTokenAccess,
    #[serde(default)]
    close_related_issues: bool,
}

#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum GitTokenAccess {
    Read,
    Write,
}

impl Authentication {
    pub(crate) async fn git_principal(
        &self,
        server: &Server,
        headers: &HeaderMap,
        git_transport: bool,
    ) -> Principal {
        let Some(header) = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.len() <= 1024)
        else {
            return Principal::anonymous();
        };
        let Some((scheme, encoded)) = header.split_once(' ') else {
            return Principal::anonymous();
        };
        if !scheme.eq_ignore_ascii_case("Basic") {
            return Principal::anonymous();
        }
        let Ok(decoded) = STANDARD.decode(encoded) else {
            return Principal::anonymous();
        };
        let Some((username, token)) = std::str::from_utf8(&decoded)
            .ok()
            .and_then(|value| value.split_once(':'))
        else {
            return Principal::anonymous();
        };
        // GitHub clients send their login or `x-access-token` as the username.
        // A personal token identifies its account itself, so any name works.
        if super::personal_tokens::recognizes(token) {
            return if git_transport {
                self.verify_personal_token(token)
                    .await
                    .unwrap_or_else(Principal::anonymous)
            } else {
                Principal::anonymous()
            };
        }
        if username != "crab" {
            return Principal::anonymous();
        }
        if super::automation::recognizes(token) {
            return if git_transport {
                super::automation::verify(server, token)
                    .await
                    .unwrap_or_else(Principal::anonymous)
            } else {
                Principal::anonymous()
            };
        }
        if super::deploy_tokens::recognizes(token) {
            if git_transport {
                return super::deploy_tokens::verify(server, token)
                    .await
                    .unwrap_or_else(Principal::anonymous);
            }
            return Principal::anonymous();
        }
        self.load_git_token(key(token))
            .await
            .map(Principal::git)
            .unwrap_or(Principal::anonymous())
    }

    /// Authenticates a GitHub API request from its `Authorization` header
    /// alone; cookies never authenticate this surface, so it needs no CSRF
    /// token. Absent credentials yield the anonymous principal and invalid
    /// ones `None`, which GitHub clients expect as `401 Bad credentials`.
    pub(crate) async fn api_principal(&self, headers: &HeaderMap) -> Option<Principal> {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let Some(value) = values.next() else {
            return Some(Principal::anonymous());
        };
        if values.next().is_some() {
            return None;
        }
        let value = value.to_str().ok().filter(|value| value.len() <= 1024)?;
        let (scheme, credential) = value.split_once(' ')?;
        let credential = credential.trim();
        let token = if scheme.eq_ignore_ascii_case("token") || scheme.eq_ignore_ascii_case("bearer")
        {
            credential.to_owned()
        } else if scheme.eq_ignore_ascii_case("basic") {
            let decoded = STANDARD.decode(credential).ok()?;
            let (_, password) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
            password.to_owned()
        } else {
            return None;
        };
        if !super::personal_tokens::recognizes(&token) {
            return None;
        }
        self.verify_personal_token(&token).await
    }

    pub(super) async fn load_git_token(&self, token_key: Key) -> Option<Arc<GitToken>> {
        let state = &self.state;
        let body = state
            .store
            .get_with_etag_bounded(&state.path("git-tokens", &token_key), 64 * 1024)
            .await
            .ok()?
            .0;
        let record: StoredGitToken = serde_json::from_slice(&body).ok()?;
        if record.format != 3 || record.account.is_nil() || record.repository_id.is_nil() {
            return None;
        }
        if record.expires_at <= now_epoch().ok()? {
            let _ = state
                .store
                .delete(&state.path("git-tokens", &token_key))
                .await;
            return None;
        }
        let session = self
            .load_session_scoped(record.session_key, Some(token_key))
            .await?;
        if session.account != record.account {
            return None;
        }
        let token = Arc::new(GitToken {
            repository_id: record.repository_id,
            session,
            owner: record.owner,
            repository: record.repository,
            access: record.access,
            close_related_issues: record.close_related_issues,
            revoked: AtomicBool::new(false),
        });
        if !token.active() {
            return None;
        }
        let mut tokens = self.git_tokens.lock().await;
        tokens.retain(|_, token| token.active());
        if let Some(cached) = tokens.get(&token_key) {
            if Arc::ptr_eq(&cached.session, &token.session)
                && cached.repository_id == token.repository_id
                && cached.owner == token.owner
                && cached.repository == token.repository
                && cached.access == token.access
                && cached.close_related_issues == token.close_related_issues
            {
                return Some(Arc::clone(cached));
            }
            cached.revoked.store(true, Ordering::Release);
        }
        if tokens.len() < 4096 {
            tokens.insert(token_key, Arc::clone(&token));
        }
        Some(token)
    }

    pub(super) async fn store_git_token(
        &self,
        token_key: Key,
        token: Arc<GitToken>,
    ) -> Result<(), AuthError> {
        let state = &self.state;
        let record = StoredGitToken {
            format: 3,
            account: token.session.account,
            repository_id: token.repository_id,
            session_key: token.session.session_key,
            owner: token.owner.clone(),
            repository: token.repository.clone(),
            access: token.access,
            close_related_issues: token.close_related_issues,
            expires_at: token.session.expires_at,
        };
        state
            .store
            .create_strict(
                &state.path("git-tokens", &token_key),
                Bytes::from(serde_json::to_vec(&record)?),
            )
            .await?;
        if let Err(error) = self
            .attach_git_token(state, &token.session, token_key)
            .await
        {
            let _ = state
                .store
                .delete(&state.path("git-tokens", &token_key))
                .await;
            return Err(error);
        }
        Ok(())
    }

    async fn attach_git_token(
        &self,
        state: &AuthState,
        parent: &Session,
        token_key: Key,
    ) -> Result<(), AuthError> {
        let path = state.path("account-sessions", &parent.session_key);
        for _ in 0..STATE_CAS_ATTEMPTS {
            let (body, etag) = state
                .store
                .get_with_etag_bounded(&path, 64 * 1024)
                .await
                .map_err(|error| match error {
                    StorageError::NotFound { .. } => AuthError::Invalid,
                    other => AuthError::Storage(other),
                })?;
            let mut session: StoredSession = serde_json::from_slice(&body)?;
            if session.format != 3
                || session.account.is_nil()
                || session.account != parent.account
                || session.expires_at <= now_epoch()?
            {
                return Err(AuthError::Invalid);
            }
            if session.git_tokens.contains(&token_key) {
                return Ok(());
            }
            if session.git_tokens.len() >= 10 {
                return Err(AuthError::Busy);
            }
            session.git_tokens.push(token_key);
            match state
                .store
                .update(&path, Bytes::from(serde_json::to_vec(&session)?), etag)
                .await
            {
                Ok(_) => return Ok(()),
                Err(StorageError::StateConflict { .. }) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::Busy)
    }

    pub(super) async fn remove_git_tokens(&self, session: &Arc<Session>) -> Result<(), AuthError> {
        let state = &self.state;
        let session_path = state.path("account-sessions", &session.session_key);
        let mut token_keys = None;
        for _ in 0..STATE_CAS_ATTEMPTS {
            let (body, etag) = state
                .store
                .get_with_etag_bounded(&session_path, 64 * 1024)
                .await
                .map_err(|error| match error {
                    StorageError::NotFound { .. } => AuthError::Invalid,
                    other => AuthError::Storage(other),
                })?;
            let mut stored: StoredSession = serde_json::from_slice(&body)?;
            if stored.format != 3 || stored.account != session.account {
                return Err(AuthError::Invalid);
            }
            let keys = std::mem::take(&mut stored.git_tokens);
            match state
                .store
                .update(
                    &session_path,
                    Bytes::from(serde_json::to_vec(&stored)?),
                    etag,
                )
                .await
            {
                Ok(_) => {
                    token_keys = Some(keys);
                    break;
                }
                Err(StorageError::StateConflict { .. }) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let token_keys = token_keys.ok_or(AuthError::Busy)?;
        self.git_tokens.lock().await.retain(|key, token| {
            if token_keys.contains(key) {
                token.revoked.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
        for token_key in token_keys {
            if state
                .delete_if_present(&state.path("git-tokens", &token_key))
                .await
                .is_err()
            {
                // The detachment already denies use. Auth-state expiration collects abandoned records.
                tracing::warn!("could not clean up a revoked Git token object");
            }
        }
        Ok(())
    }
}

pub(crate) async fn issue_git_token(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<TokenRequest>,
) -> Result<Json<serde_json::Value>, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let repository = server
        .repositories
        .get(&(request.owner.clone(), request.repository.clone()))
        .ok_or(AuthError::Forbidden)?;
    let Some(session) = principal.user_session() else {
        return Err(AuthError::Invalid);
    };
    if !session.active() {
        return Err(AuthError::Invalid);
    }
    let current = crate::app::membership(&server, &principal, &repository)
        .await
        .map_err(|error| match error {
            crate::app::Error::NotFound => AuthError::Forbidden,
            error => AuthError::Authority(Box::new(error)),
        })?;
    let allowed = match request.access {
        GitTokenAccess::Read => current.principal.can_read(repository.id),
        GitTokenAccess::Write => current.principal.can_write(repository.id),
    };
    if !allowed
        || (request.close_related_issues
            && (!matches!(request.access, GitTokenAccess::Write)
                || repository.organization.is_none()))
    {
        return Err(AuthError::Forbidden);
    }
    let token = format!("crab_git_{}", CsrfToken::new_random_len(32).secret());
    let expires_in = session.expires_at.saturating_sub(now_epoch()?);
    auth.store_git_token(
        key(&token),
        Arc::new(GitToken {
            repository_id: repository.id,
            session: Arc::clone(session),
            owner: repository.config.owner.clone(),
            repository: repository.config.name.clone(),
            access: match request.access {
                GitTokenAccess::Read => RepositoryAccess::Read,
                GitTokenAccess::Write => RepositoryAccess::Write,
            },
            close_related_issues: request.close_related_issues,
            revoked: AtomicBool::new(false),
        }),
    )
    .await?;
    Ok(Json(
        json!({"username":"crab","token":token,"expires_in":expires_in,
            "owner":request.owner,"repository":request.repository,"access":request.access}),
    ))
}

pub(crate) async fn revoke_git_tokens(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
) -> Result<StatusCode, AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let Some(session) = principal.user_session() else {
        return Err(AuthError::Invalid);
    };
    auth.remove_git_tokens(session).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
