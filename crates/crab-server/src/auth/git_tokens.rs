use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{
    AuthError, Authentication, GitToken, Key, Principal, StoredGitToken, key, now_epoch,
    state::Checked,
};
use crate::{RepositoryAccess, server::Server};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use openidconnect::CsrfToken;
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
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

/// The user name and the token of a Git request, with a colon in between.
fn basic_credential(headers: &HeaderMap) -> Option<String> {
    let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (_, encoded) = header
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Basic") && header.len() <= 1024)?;
    let decoded = STANDARD.decode(encoded).ok()?;
    String::from_utf8(decoded).ok()
}

impl Authentication {
    pub(crate) async fn git_principal(
        &self,
        server: &Server,
        headers: &HeaderMap,
        git_transport: bool,
    ) -> Result<Principal, AuthError> {
        let Some(credential) = basic_credential(headers) else {
            return Ok(Principal::anonymous());
        };
        let Some((username, token)) = credential.split_once(':') else {
            return Ok(Principal::anonymous());
        };
        if super::personal_tokens::recognizes(token) {
            return Ok(if git_transport {
                self.verify_personal_token(token)
                    .await
                    .unwrap_or_else(Principal::anonymous)
            } else {
                Principal::anonymous()
            });
        }
        if username != "crab" {
            return Ok(Principal::anonymous());
        }
        if super::automation::recognizes(token) {
            return Ok(if git_transport {
                super::automation::verify(server, token)
                    .await
                    .map_err(|error| AuthError::Authority(Box::new(error)))?
                    .unwrap_or_else(Principal::anonymous)
            } else {
                Principal::anonymous()
            });
        }
        if super::deploy_tokens::recognizes(token) {
            return Ok(if git_transport {
                super::deploy_tokens::verify(server, token)
                    .await
                    .map_err(|error| AuthError::Authority(Box::new(error)))?
                    .unwrap_or_else(Principal::anonymous)
            } else {
                Principal::anonymous()
            });
        }
        Ok(self
            .load_git_token(key(token))
            .await
            .map(Principal::git)
            .unwrap_or_else(Principal::anonymous))
    }

    /// Whether a Git request has a personal token that this node verified before. The
    /// token may have ended since, so this grants nothing.
    pub(crate) async fn recognizes(&self, headers: &HeaderMap) -> bool {
        let credential = basic_credential(headers).unwrap_or_default();
        match credential.split_once(':') {
            Some((_, token)) => self.knows_personal_token(token).await,
            None => false,
        }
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
        // Snapshot enrollment before provider I/O. A local fence invalidates a
        // loader even if its old authority reply arrives after cache revocation.
        let capture = {
            let tokens = self.git_tokens.lock().await;
            if let Some(token) = tokens.entries.get(&token_key)
                && token.is_current()
                && token.value.active()
            {
                return Some(Arc::clone(&token.value));
            }
            Arc::clone(&tokens.capture)
        };
        let started = Instant::now();
        let state = &self.state;
        let body = state
            .store
            .get_with_etag_bounded(&state.path("git-tokens", &token_key), 64 * 1024)
            .await
            .ok()?
            .0;
        let record: StoredGitToken = serde_json::from_slice(&body).ok()?;
        if record.format != 3
            || record.repository_id.is_nil()
            || record.audit_id.is_nil()
            || record.sign_in_id.is_nil()
        {
            return None;
        }
        if record.expires_at <= now_epoch().ok()? {
            return None;
        }
        let session = self
            .load_session_scoped(
                record.session_key,
                Some((token_key, *blake3::hash(&body).as_bytes())),
            )
            .await?;
        if session.sign_in_id != record.sign_in_id || session.expires_at != record.expires_at {
            return None;
        }
        let token = Arc::new(GitToken {
            key: token_key,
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
        if !Arc::ptr_eq(&capture, &tokens.capture) {
            return None;
        }
        // Only the cache owns these Arcs, with no Weak consumers. Reclaiming
        // unused entries never strands a retained grant outside revocation.
        let used = |entry: &Checked<Arc<GitToken>>| Arc::strong_count(&entry.value) > 1;
        tokens
            .entries
            .retain(|_, entry| entry.value.active() && (entry.is_current() || used(entry)));
        if let Some(entry) = tokens.entries.get_mut(&token_key) {
            let cached = &entry.value;
            if Arc::ptr_eq(&cached.session, &token.session)
                && cached.repository_id == token.repository_id
                && cached.owner == token.owner
                && cached.repository == token.repository
                && cached.access == token.access
                && cached.close_related_issues == token.close_related_issues
            {
                entry.started = entry.started.max(started);
                return Some(Arc::clone(&entry.value));
            }
            cached.revoked.store(true, Ordering::Release);
        }
        if tokens.entries.len() >= 4096 {
            tokens.entries.retain(|_, entry| used(entry));
        }
        if tokens.entries.len() >= 4096 {
            return None;
        }
        let entry = Checked {
            value: Arc::clone(&token),
            started,
        };
        tokens.entries.insert(token_key, entry);
        Some(token)
    }

    pub(super) async fn begin_git_fence(&self, session: &super::Session) -> Vec<Arc<GitToken>> {
        let mut cache = self.git_tokens.lock().await;
        // A global local-cache capture conservatively denies concurrent loaders
        // for other sessions too; a fresh request rechecks their durable grants.
        cache.capture = Arc::new(());
        cache
            .entries
            .values()
            .map(|entry| &entry.value)
            .filter(|token| {
                token.session.session_key == session.session_key
                    && token.session.sign_in_id == session.sign_in_id
            })
            .cloned()
            .collect()
    }

    pub(super) async fn finish_git_fence(
        &self,
        session: &super::Session,
        captured: &[Arc<GitToken>],
        fenced: &[Key],
    ) {
        let mut cache = self.git_tokens.lock().await;
        cache.capture = Arc::new(());
        for token in captured {
            token.revoked.store(true, Ordering::Release);
        }
        cache.entries.retain(|key, entry| {
            let token = &entry.value;
            let selected = captured.iter().any(|old| Arc::ptr_eq(old, token))
                || (token.session.session_key == session.session_key
                    && token.session.sign_in_id == session.sign_in_id
                    && fenced.contains(key));
            if selected {
                token.revoked.store(true, Ordering::Release);
            }
            !selected
        });
    }

    pub(super) async fn store_git_token(&self, token: Arc<GitToken>) -> Result<(), AuthError> {
        let state = &self.state;
        let (marker, etag) = self.capture_git_attachment(&token.session).await?;
        let record = StoredGitToken {
            format: 3,
            audit_id: uuid::Uuid::new_v4(),
            sign_in_id: token.session.sign_in_id,
            repository_id: token.repository_id,
            session_key: token.session.session_key,
            owner: token.owner.clone(),
            repository: token.repository.clone(),
            access: token.access,
            close_related_issues: token.close_related_issues,
            expires_at: token.session.expires_at,
        };
        let body = super::session_state::encoded(&record, 64 * 1024)?;
        let digest = *blake3::hash(&body).as_bytes();
        state
            .store
            .create_strict(&state.path("git-tokens", &token.key), body)
            .await?;
        // A failed/uncertain attachment may have committed. The marker scanner
        // retains authoritative descriptors; never delete its evidence here.
        self.attach_git_child(marker, etag, token.key, &record, digest)
            .await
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
    auth.store_git_token(Arc::new(GitToken {
        key: key(&token),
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
    }))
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
#[path = "git_tokens_tests.rs"]
mod tests;
