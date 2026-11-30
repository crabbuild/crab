use crate::{
    auth::{
        AuthError, Authentication, FLOW_LIFETIME,
        connections::{ClientConfig, RuntimeSnapshot, provider},
        now_epoch,
    },
    cells::{
        Address, Error as CellError,
        directory::{IdentityKey, connections::Owner},
        tenant::{
            connections::runtime::GetRuntime,
            sso::source::{LogoutTarget, RevokeSource, RevokeSourceInput},
        },
    },
};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

const EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

#[derive(Deserialize)]
struct Claims {
    iss: String,
    iat: u64,
    exp: u64,
    jti: String,
    events: BTreeMap<String, Value>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

fn bounded(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn identifier<'a>(claims: &'a Claims, name: &str) -> Result<Option<&'a str>, AuthError> {
    claims
        .extra
        .get(name)
        .map(|value| {
            value
                .as_str()
                .filter(|value| bounded(value, 1024))
                .ok_or(AuthError::Invalid)
        })
        .transpose()
}

async fn runtime(
    auth: &Authentication,
    tenant: Uuid,
    connection: Uuid,
) -> Result<RuntimeSnapshot, AuthError> {
    if tenant.is_nil() || connection.is_nil() {
        return Err(AuthError::Invalid);
    }
    let value = auth
        .state
        .cells
        .query::<GetRuntime>(Address::Tenant(tenant), None, connection)
        .await?
        .output
        .ok_or(AuthError::Disabled)?;
    if value.owner != (Owner::Tenant { tenant }) || value.connection != connection {
        return Err(AuthError::Invalid);
    }
    let application =
        crate::cells::directory::connections::oidc_applications::Application::from_client(
            &value.evidence.client,
        )?
        .ok_or(AuthError::Invalid)?
        .key()?;
    auth.state
        .verify_oidc_application(application, connection, Owner::Tenant { tenant })
        .await?;
    Ok(value)
}

// The route already holds logout_admission and has parsed its bounded form.
// Its Tenant UUID comes from immutable Directory connection ownership.
pub(in crate::auth) async fn process(
    auth: &Authentication,
    tenant: Uuid,
    connection: Uuid,
    token: &str,
) -> Result<(), AuthError> {
    if token.is_empty() || token.len() > 48 * 1024 {
        return Err(AuthError::Invalid);
    }
    let selected = runtime(auth, tenant, connection).await?;
    let input = verify(auth, tenant, &selected, token).await?;
    apply(auth, tenant, &selected, input).await
}

async fn apply(
    auth: &Authentication,
    tenant: Uuid,
    selected: &RuntimeSnapshot,
    input: RevokeSourceInput,
) -> Result<(), AuthError> {
    if runtime(auth, tenant, selected.connection).await? != *selected {
        return Err(AuthError::Invalid);
    }
    let mutation =
        crate::app::mutation_identity().map_err(|source| AuthError::Authority(Box::new(source)))?;
    match auth
        .state
        .cells
        .command::<RevokeSource>(Address::Tenant(tenant), mutation, input)
        .await
    {
        Ok(_) => Ok(()),
        Err(CellError::AccessDenied | CellError::RequestConflict) => Err(AuthError::Invalid),
        Err(source) => Err(source.into()),
    }
}

async fn verify(
    auth: &Authentication,
    tenant: Uuid,
    selected: &RuntimeSnapshot,
    token: &str,
) -> Result<RevokeSourceInput, AuthError> {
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
    } = &selected.evidence.client
    else {
        return Err(AuthError::Disabled);
    };
    let verification =
        provider::tenant_logout_verification(selected, tenant, &auth.config.public_url).await?;
    if !verification.algorithms.contains(&header.alg) {
        return Err(AuthError::Invalid);
    }
    let mut matching = verification
        .keys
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
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    validation.leeway = 0;
    validation.validate_nbf = true;
    let claims = decode::<Claims>(token, &decoding, &validation)
        .map_err(AuthError::verification)?
        .claims;
    let now = now_epoch()?;
    // Current Back-Channel Logout errata requires exp. The protocol window
    // limits delayed delivery without inventing an expiry for an absent claim.
    let deadline = claims
        .iat
        .checked_add(FLOW_LIFETIME.as_secs())
        .ok_or(AuthError::Invalid)?;
    if claims.iat == 0
        || claims.iat > now.saturating_add(60)
        || claims.iat >= claims.exp
        || claims.exp <= now
        || deadline <= now
        || !bounded(&claims.jti, 512)
        || claims.extra.contains_key("nonce")
        || !matches!(claims.events.get(EVENT), Some(Value::Object(_)))
    {
        return Err(AuthError::Invalid);
    }
    let identity = identifier(&claims, "sub")?.map(|subject| IdentityKey {
        issuer: claims.iss.clone(),
        subject: subject.into(),
    });
    let target = match (identity, identifier(&claims, "sid")?) {
        (identity, Some(sid)) => LogoutTarget::Sid {
            sid: provider::tenant_sid(
                tenant,
                selected.connection,
                &selected.evidence.client,
                sid,
                &auth.cursor_key(),
            )?,
            identity,
        },
        (Some(identity), None) => LogoutTarget::Subject { identity },
        (None, None) => return Err(AuthError::Invalid),
    };
    let mut replay = blake3::Hasher::new_keyed(&auth.cursor_key());
    replay.update(b"crab tenant backchannel logout replay v1\0");
    replay.update(&serde_json::to_vec(&(
        tenant,
        selected.connection,
        issuer,
        client_id,
        &claims.jti,
    ))?);
    Ok(RevokeSourceInput {
        connection: selected.connection,
        expected_runtime: selected.digest()?,
        replay: *replay.finalize().as_bytes(),
        token_digest: *blake3::hash(token.as_bytes()).as_bytes(),
        issued_at: claims.iat,
        expires_at: claims.exp.min(deadline),
        target,
    })
}

#[cfg(test)]
mod tests;
