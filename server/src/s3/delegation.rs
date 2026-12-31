//! Short-lived S3 credentials for a single Iceberg table on this gateway.

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use s3s::{S3Result, access::S3AccessContext, path::S3Path, s3_error};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::{Authentication, Principal},
    iceberg::{CatalogError, tree},
    server::Server,
};

const PREFIX: &str = "CRBT";
const TTL_SECONDS: u64 = 900;
const MAX_TOKEN_BYTES: usize = 512;
const TOKEN_HEADER: &str = "x-amz-security-token";

#[derive(Deserialize, Serialize)]
struct Grant {
    access_key: String,
    parent_key: String,
    repository: Uuid,
    table: Uuid,
    expires_at: u64,
    write: bool,
}

#[derive(Serialize)]
pub(crate) struct StorageCredential {
    prefix: String,
    pub(crate) config: BTreeMap<String, String>,
}

pub(super) fn is_vended(access_key: &str) -> bool {
    access_key.starts_with(PREFIX)
}

pub(super) fn secret(auth: &Authentication, access_key: &str) -> Option<String> {
    let key = auth.credential_key()?;
    let id = access_key.strip_prefix(PREFIX)?;
    if id.len() != 20 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let key = blake3::keyed_hash(&key, b"iceberg/s3-secret/v1");
    let secret = blake3::keyed_hash(key.as_bytes(), access_key.as_bytes());
    Some(secret.to_hex()[..40].to_owned())
}

fn token_key(auth: &Authentication) -> Option<blake3::Hash> {
    Some(blake3::keyed_hash(
        &auth.credential_key()?,
        b"iceberg/s3-token/v1",
    ))
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub(crate) fn issue(
    server: &Server,
    principal: &Principal,
    repository: Uuid,
    table: Uuid,
    location: &str,
    write: bool,
) -> Result<StorageCredential, CatalogError> {
    let unavailable = || CatalogError::Unavailable("Table credentials are unavailable".into());
    let auth = server.auth.as_ref().ok_or_else(unavailable)?;
    let parent = principal.account_s3_key().ok_or_else(|| {
        CatalogError::NotAuthorized("An active account S3 key is required".into())
    })?;
    let access_key = format!("{PREFIX}{:020X}", rand::random::<u128>() >> 48);
    let expires_at = now()
        .ok_or_else(unavailable)?
        .saturating_add(TTL_SECONDS)
        .min(parent.expires_at());
    let secret = secret(auth, &access_key).ok_or_else(unavailable)?;
    let key = token_key(auth).ok_or_else(unavailable)?;
    let grant = Grant {
        access_key: access_key.clone(),
        parent_key: parent.access_key_id().to_owned(),
        repository,
        table,
        expires_at,
        write,
    };
    let mut payload = serde_json::to_vec(&grant).map_err(|_| unavailable())?;
    let tag = blake3::keyed_hash(key.as_bytes(), &payload);
    payload.extend_from_slice(tag.as_bytes());
    Ok(StorageCredential {
        prefix: format!("{location}/"),
        config: BTreeMap::from([
            ("s3.access-key-id".into(), access_key),
            ("s3.secret-access-key".into(), secret),
            ("s3.session-token".into(), URL_SAFE_NO_PAD.encode(payload)),
            (
                "s3.session-token-expires-at-ms".into(),
                expires_at.saturating_mul(1000).to_string(),
            ),
        ]),
    })
}

fn session_token(cx: &S3AccessContext<'_>) -> Option<String> {
    let mut headers = cx.headers().get_all(TOKEN_HEADER).iter();
    let mut query = url::form_urlencoded::parse(cx.uri().query().unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == "X-Amz-Security-Token");
    match (headers.next(), query.next()) {
        (Some(header), None) if headers.next().is_none() => Some(header.to_str().ok()?.to_owned()),
        (None, Some((_, token))) if query.next().is_none() => Some(token.into_owned()),
        _ => None,
    }
}

fn read_grant(auth: &Authentication, token: &str, access_key: &str) -> Option<Grant> {
    if token.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    let (payload, tag) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
    let tag = blake3::Hash::from_bytes(tag.try_into().ok()?);
    if blake3::keyed_hash(token_key(auth)?.as_bytes(), payload) != tag {
        return None;
    }
    let grant: Grant = serde_json::from_slice(payload).ok()?;
    (grant.access_key == access_key && now()? < grant.expires_at).then_some(grant)
}

pub(super) async fn authorize(
    server: &Server,
    cx: &S3AccessContext<'_>,
    access_key: &str,
) -> S3Result<Principal> {
    let denied = || {
        s3_error!(
            AccessDenied,
            "This request needs valid table credentials for its scope"
        )
    };
    let auth = server.auth.as_ref().ok_or_else(denied)?;
    let token = session_token(cx).ok_or_else(denied)?;
    let grant = read_grant(auth, &token, access_key).ok_or_else(denied)?;
    let operation = cx.s3_op().name();
    let bucket = tree::bucket(grant.repository);
    let prefix = format!("{}/", grant.table);
    let allowed = match cx.s3_path() {
        S3Path::Object {
            bucket: target,
            key,
        } if target.as_ref() == bucket && key.starts_with(&prefix) => {
            // Copy operations also name a source and have a separate authority boundary.
            matches!(operation, "GetObject" | "HeadObject")
                || (grant.write
                    && matches!(
                        operation,
                        "PutObject"
                            | "CreateMultipartUpload"
                            | "UploadPart"
                            | "ListParts"
                            | "CompleteMultipartUpload"
                            | "AbortMultipartUpload"
                    ))
        }
        S3Path::Bucket { bucket: target } if target.as_ref() == bucket => match operation {
            "HeadBucket" | "GetBucketLocation" => true,
            "ListObjects" | "ListObjectsV2" => {
                let mut values =
                    url::form_urlencoded::parse(cx.uri().query().unwrap_or_default().as_bytes())
                        .filter(|(name, _)| name == "prefix");
                values
                    .next()
                    .is_some_and(|(_, value)| value.starts_with(&prefix))
                    && values.next().is_none()
            }
            _ => false,
        },
        _ => false,
    };
    if !allowed {
        return Err(denied());
    }
    let (_, parent) = auth
        .s3_credential(&grant.parent_key)
        .await
        .map_err(|_| {
            s3_error!(
                ServiceUnavailable,
                "Access keys are temporarily unavailable"
            )
        })?
        .ok_or_else(denied)?;
    parent.account_s3_key().ok_or_else(denied)?;
    // The storage operation subsequently checks current repository membership
    // and, for writes, the repository lifecycle and the parent key's scope.
    Ok(parent)
}
