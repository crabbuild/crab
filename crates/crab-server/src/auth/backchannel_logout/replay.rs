use super::*;
use crate::{auth::accounts::sessions::FenceIntent, cells::directory::IdentityKey};
use object_store::path::Path;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct Replay {
    pub format: u32,
    pub delivery_id: Uuid,
    pub token_digest: String,
    pub expires_at: u64,
    pub target: Option<IdentityKey>,
    pub phase: ReplayPhase,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::auth) enum ReplayPhase {
    Intent { intent: FenceIntent },
    Fenced { intent: FenceIntent },
    Completed { intent: FenceIntent },
    Covered { by: FenceIntent },
    LegacyCompleted,
    LegacyUncertain,
}

impl Replay {
    pub(in crate::auth) fn bytes(&self) -> Result<axum::body::Bytes, AuthError> {
        if self.format != 2
            || self.delivery_id.is_nil()
            || self.token_digest.len() != 64
            || blake3::Hash::from_hex(&self.token_digest).is_err()
        {
            return Err(AuthError::Invalid);
        }
        if let Some(target) = &self.target {
            target.validate().map_err(|_| AuthError::Invalid)?;
        }
        match &self.phase {
            ReplayPhase::Intent { intent }
            | ReplayPhase::Fenced { intent }
            | ReplayPhase::Completed { intent } => {
                intent.valid()?;
                if Some(&intent.target) != self.target.as_ref()
                    || intent.delivery_id != self.delivery_id
                {
                    return Err(AuthError::Invalid);
                }
            }
            ReplayPhase::Covered { by } => {
                by.valid()?;
                if Some(&by.target) != self.target.as_ref() {
                    return Err(AuthError::Invalid);
                }
            }
            ReplayPhase::LegacyCompleted | ReplayPhase::LegacyUncertain => {
                if self.target.is_some() {
                    return Err(AuthError::Invalid);
                }
            }
        }
        let body = crate::auth::session_state::encoded(self, 64 * 1024)?;
        if body.len() > 64 * 1024 {
            return Err(AuthError::Invalid);
        }
        Ok(body)
    }
}

async fn read(
    auth: &Authentication,
    path: &Path,
) -> Result<(Replay, crab_storage::ETag), AuthError> {
    let (body, etag) = auth
        .state
        .store
        .get_with_etag_bounded(path, 64 * 1024)
        .await?;
    let replay: Replay = serde_json::from_slice(&body)?;
    replay.bytes()?;
    Ok((replay, etag))
}

pub(super) async fn process_verified(
    auth: &Authentication,
    path: &Path,
    token: &str,
    claims: &Claims,
) -> Result<(), AuthError> {
    auth.require_session_prepared().await?;
    let target = IdentityKey {
        issuer: claims.iss.clone(),
        subject: claims.sub.clone(),
    };
    target.validate().map_err(|_| AuthError::Invalid)?;
    let token_digest = blake3::hash(token.as_bytes()).to_hex().to_string();
    let absent = match auth
        .state
        .store
        .get_with_etag_bounded(path, 64 * 1024)
        .await
    {
        Ok(_) => false,
        Err(StorageError::NotFound { .. }) => true,
        Err(error) => return Err(error.into()),
    };
    if absent {
        let current = auth
            .state
            .session_authority(&target.issuer, &target.subject)
            .await?;
        let delivery_id = Uuid::new_v4();
        let phase = match current.fence {
            Some(by) => ReplayPhase::Covered { by },
            None => ReplayPhase::Intent {
                intent: FenceIntent::new(target.clone(), delivery_id, current.generation)?,
            },
        };
        let replay = Replay {
            format: 2,
            delivery_id,
            token_digest: token_digest.clone(),
            expires_at: claims.exp,
            target: Some(target.clone()),
            phase,
        };
        match auth.state.store.create_strict(path, replay.bytes()?).await {
            Ok(()) | Err(StorageError::StateConflict { .. }) => (),
            Err(e) => return Err(e.into()),
        }
    }
    for _ in 0..8 {
        let (mut saved, etag) = read(auth, path).await?;
        if saved.token_digest != token_digest
            || saved.expires_at != claims.exp
            || saved.target.as_ref().is_some_and(|v| *v != target)
        {
            return Err(AuthError::Invalid);
        }
        match saved.phase.clone() {
            ReplayPhase::LegacyCompleted
            | ReplayPhase::Completed { .. }
            | ReplayPhase::Covered { .. } => return Ok(()),
            ReplayPhase::LegacyUncertain => return Err(AuthError::LegacyLogoutUncertain),
            ReplayPhase::Fenced { intent } => {
                // A stale worker cannot advance another generation: the saved
                // intent survives clearing its bounded account receipt.
                auth.state.clear_session_fence_receipt(&intent).await?;
                saved.phase = ReplayPhase::Completed { intent };
            }
            ReplayPhase::Intent { intent } => {
                match auth.state.install_session_fence(&intent).await {
                    Ok(()) => saved.phase = ReplayPhase::Fenced { intent },
                    Err(AuthError::AccountChanged) => {
                        // Re-read our replay first. A peer may already have
                        // completed it and opened admission for a later login.
                        let (latest, _) = read(auth, path).await?;
                        if !matches!(latest.phase, ReplayPhase::Intent { .. }) {
                            continue;
                        }
                        let current = auth
                            .state
                            .session_authority(&target.issuer, &target.subject)
                            .await?;
                        let Some(by) = current
                            .fence
                            .filter(|v| v.delta.revision >= intent.delta.revision)
                        else {
                            return Err(AuthError::AccountChanged);
                        };
                        saved.phase = ReplayPhase::Covered { by };
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        match auth.state.store.update(path, saved.bytes()?, etag).await {
            Ok(_) | Err(StorageError::StateConflict { .. }) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Err(AuthError::Busy)
}
