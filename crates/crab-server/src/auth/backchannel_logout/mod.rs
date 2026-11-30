use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AuthError, Authentication, IdentitySource,
    connections::{ClientConfig, RuntimeSnapshot, provider},
    now_epoch,
};
use crate::cells::{
    Address,
    directory::{
        IdentityKey,
        connections::{GetConnectionOwner, Owner, platform::lifecycle::GetRuntime},
        identities::{Identity as QualifiedIdentity, preparation::Status},
    },
};
use crate::server::Server;
use crab_storage::StorageError;
use uuid::Uuid;

pub(in crate::auth) mod link_proof;

const BACKCHANNEL_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    exp: u64,
    iat: u64,
    jti: String,
    events: BTreeMap<String, Value>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    token_digest: String,
    expires_at: u64,
    completed: bool,
}

fn invalid() -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({"error":"invalid_request"})),
    )
        .into_response()
}

pub(crate) async fn backchannel_logout(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Ok(body) = body else {
        return invalid();
    };
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(';').next().is_some_and(|mime| {
                mime.trim()
                    .eq_ignore_ascii_case("application/x-www-form-urlencoded")
            })
        })
    {
        return invalid();
    }
    let mut values = url::form_urlencoded::parse(&body).filter(|(name, _)| name == "logout_token");
    let Some((_, token)) = values.next() else {
        return invalid();
    };
    if values.next().is_some() || token.is_empty() || token.len() > 48 * 1024 {
        return invalid();
    }
    let Some(auth) = server.auth.as_ref() else {
        return invalid();
    };
    let Ok(_permit) = auth.logout_admission.try_acquire() else {
        return invalid();
    };
    match process(auth, connection, &token).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => {
            let category = match &error {
                AuthError::Storage(_) | AuthError::Json(_) => "state",
                AuthError::Provider(_) => "provider",
                _ => "validation",
            };
            tracing::warn!(category, "back-channel logout rejected");
            match error {
                AuthError::Invalid | AuthError::Verification(_) | AuthError::Disabled => invalid(),
                error => error.into_response(),
            }
        }
    }
}

async fn process(auth: &Authentication, connection: Uuid, token: &str) -> Result<(), AuthError> {
    let owner = auth
        .state
        .cells
        .query::<GetConnectionOwner>(Address::Directory, None, connection)
        .await?
        .output
        .ok_or(AuthError::Disabled)?;
    if let Owner::Tenant { tenant } = owner {
        // Connection ownership, rather than issuer equality, selects the logout
        // authority. Tenant source fences must never retire Platform sessions.
        return super::tenant_sso::logout::process(auth, tenant, connection, token).await;
    }
    let snapshot = auth
        .state
        .cells
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await?
        .output
        .ok_or(AuthError::Disabled)?;
    let claims = verify(auth, &snapshot, token).await?;
    let current = auth
        .state
        .cells
        .query::<GetRuntime>(Address::Directory, None, connection)
        .await?
        .output
        .ok_or(AuthError::Disabled)?;
    if current != snapshot {
        return Err(AuthError::Invalid);
    }
    let state = &auth.state;
    let (path, replay_key) = replay_path(auth, &snapshot, &claims).await?;
    let mut replay = Replay {
        token_digest: blake3::hash(token.as_bytes()).to_hex().to_string(),
        expires_at: claims.exp,
        completed: false,
    };
    let etag = match state
        .store
        .create_strict_with_etag(&path, Bytes::from(serde_json::to_vec(&replay)?))
        .await
    {
        Ok(etag) => etag,
        Err(StorageError::StateConflict { .. }) => {
            let (body, etag) = state.store.get_with_etag_bounded(&path, 1024).await?;
            let previous: Replay = serde_json::from_slice(&body)?;
            if previous.token_digest != replay.token_digest
                || previous.expires_at != replay.expires_at
            {
                return Err(AuthError::Invalid);
            }
            if previous.completed {
                return Ok(());
            }
            etag
        }
        Err(error) => return Err(error.into()),
    };
    let identity = QualifiedIdentity {
        connection,
        identity: IdentityKey {
            issuer: claims.iss.clone(),
            subject: claims.sub.clone(),
        },
    };
    // Advance before cleanup so an interrupted revocation cannot leave action
    // proof live. Pending retries may advance again; completed replay never does.
    state.retire_link_proof(&identity).await?;
    let revoked = auth.revoke_identity(&identity).await?;
    replay.completed = true;
    match state
        .store
        .update(&path, Bytes::from(serde_json::to_vec(&replay)?), etag)
        .await
    {
        Ok(_) | Err(StorageError::StateConflict { .. }) => {
            tracing::info!(replay_key = %replay_key.to_hex(), issuer = %claims.iss, subject = %claims.sub, revoked, "back-channel logout completed");
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

async fn replay_path(
    auth: &Authentication,
    snapshot: &RuntimeSnapshot,
    claims: &Claims,
) -> Result<(object_store::path::Path, blake3::Hash), AuthError> {
    let state = &auth.state;
    let progress = state
        .cells
        .query::<Status>(Address::Directory, None, ())
        .await?
        .output
        .ok_or(AuthError::PreparationRequired)?;
    // Only the explicitly prepared, physically qualified original connection
    // owns shipped replay receipts. Equal issuer claims cannot adopt that owner.
    state.original_namespace(&progress).await?;
    let source = IdentitySource::for_connection(snapshot, &progress)?;
    let mut hasher = blake3::Hasher::new();
    let prefix = match source {
        IdentitySource::PreparedOriginal { .. } => {
            hasher.update(b"crab logout replay v1\0");
            state.logout_prefix.clone()
        }
        IdentitySource::Independent { .. } => {
            hasher.update(b"crab connection logout replay v1\0");
            hasher.update(snapshot.connection.as_bytes());
            let root = state
                .prefix
                .strip_suffix("/auth")
                .ok_or(AuthError::Invalid)?;
            format!("{root}/connection-logout-replays/{}", snapshot.connection)
        }
    };
    hasher.update(claims.iss.as_bytes());
    hasher.update(b"\0");
    hasher.update(claims.jti.as_bytes());
    let key = hasher.finalize();
    // Both owners retain replay protection beyond auth's 24-hour lifecycle.
    // Choose one namespace from proof; never probe or copy another on a miss.
    let path = object_store::path::Path::from(format!("{prefix}/{}", key.to_hex()));
    Ok((path, key))
}

async fn verify(
    auth: &Authentication,
    snapshot: &RuntimeSnapshot,
    token: &str,
) -> Result<Claims, AuthError> {
    let header = decode_header(token).map_err(AuthError::verification)?;
    let kid = header
        .kid
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(AuthError::Invalid)?;
    if !matches!(
        header.alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::ES256
            | Algorithm::ES384
            | Algorithm::EdDSA
    ) || header.jwk.is_some()
        || header.crit.as_ref().is_some_and(|items| !items.is_empty())
        || header
            .typ
            .as_deref()
            .is_some_and(|value| value != "logout+jwt" && value != "application/logout+jwt")
    {
        return Err(AuthError::Invalid);
    }
    let ClientConfig::Oidc {
        issuer, client_id, ..
    } = &snapshot.evidence.client
    else {
        return Err(AuthError::Disabled);
    };
    let verification = provider::logout_verification(snapshot, &auth.config.public_url).await?;
    if !verification.algorithms.contains(&header.alg) {
        return Err(AuthError::Invalid);
    }
    let keys = verification.keys;
    let mut matching = keys
        .keys
        .iter()
        .filter(|key| key.common.key_id.as_deref() == Some(kid));
    let key = matching.next().ok_or(AuthError::Invalid)?;
    if matching.next().is_some()
        || key
            .common
            .key_algorithm
            .is_some_and(|algorithm| algorithm != KeyAlgorithm::from(header.alg))
        || key
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|usage| *usage != PublicKeyUse::Signature)
        || key
            .common
            .key_operations
            .as_ref()
            .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
    {
        return Err(AuthError::Invalid);
    }
    let decoding = DecodingKey::try_from(key).map_err(AuthError::verification)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer.as_str()]);
    validation.set_audience(&[client_id.as_str()]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 0;
    let claims = decode::<Claims>(token, &decoding, &validation)
        .map_err(AuthError::verification)?
        .claims;
    if claims.sub.is_empty()
        || claims.sub.chars().count() > 1024
        || claims.sub.chars().any(char::is_control)
        || claims.jti.is_empty()
        || claims.jti.chars().count() > 512
        || claims.jti.chars().any(char::is_control)
        || claims.iat > now_epoch()? + 60
        || claims.iat >= claims.exp
        || claims.extra.contains_key("nonce")
        || !matches!(claims.events.get(BACKCHANNEL_EVENT), Some(Value::Object(_)))
    {
        return Err(AuthError::Invalid);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests;
