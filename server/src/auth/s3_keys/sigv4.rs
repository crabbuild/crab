//! SigV4 verification of Iceberg catalog requests.
//!
//! Catalog clients sign with the AWS SDKs' generic SigV4 signer under their
//! own signing name, usually `execute-api`, which the S3 listener's verifier
//! does not accept. This verifier rebuilds the canonical request as those
//! signers do: dot and empty path segments removed and the path encoded once
//! more, the query decoded and encoded again in sorted order, and the payload
//! hashed from the body received. `x-amz-content-sha256` is an ordinary
//! signed header here, so an unsigned or substituted body fails.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, Method, Uri, header};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::auth::{AuthError, Authentication, Principal};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const TERMINATOR: &str = "aws4_request";
/// The clock skew AWS services accept.
const MAX_SKEW: Duration = Duration::from_secs(15 * 60);

/// A request as its client signed it.
pub(crate) struct SignedRequest<'a> {
    pub(crate) method: &'a Method,
    pub(crate) uri: &'a Uri,
    pub(crate) headers: &'a HeaderMap,
    pub(crate) body: &'a [u8],
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SignatureError {
    #[error("Sign catalog requests with SigV4 and a Crab S3 access key")]
    Unsigned,
    #[error("The SigV4 Authorization header is malformed")]
    Malformed,
    #[error("The request's x-amz-date is missing or more than 15 minutes from the server clock")]
    Expired,
    #[error("The S3 access key is unknown, revoked, or expired")]
    UnknownKey,
    #[error("The SigV4 signature does not match the request")]
    Mismatch,
    #[error("S3 access keys are temporarily unavailable")]
    Unavailable(#[source] AuthError),
}

impl Authentication {
    /// The principal of the S3 access key that signed `request`.
    ///
    /// Requires an `Authorization` header signature whose `x-amz-date` is
    /// within 15 minutes of `now` and which signs `host` and `x-amz-date`.
    /// Accepts any region and signing name in the credential scope.
    pub(crate) async fn signed_principal(
        &self,
        request: &SignedRequest<'_>,
        now: SystemTime,
    ) -> Result<Principal, SignatureError> {
        let authorization = Authorization::parse(request.headers)?;
        let (secret, principal) = self
            .s3_credential(authorization.access_key)
            .await
            .map_err(SignatureError::Unavailable)?
            .ok_or(SignatureError::UnknownKey)?;
        verify(&secret, &authorization, request, now)?;
        Ok(principal)
    }
}

/// The parts of a SigV4 `Authorization` header.
struct Authorization<'a> {
    access_key: &'a str,
    date: &'a str,
    region: &'a str,
    service: &'a str,
    signed_headers: Vec<&'a str>,
    signature: Vec<u8>,
}

impl<'a> Authorization<'a> {
    fn parse(headers: &'a HeaderMap) -> Result<Self, SignatureError> {
        let value = headers
            .get(header::AUTHORIZATION)
            .ok_or(SignatureError::Unsigned)?
            .to_str()
            .map_err(|_| SignatureError::Malformed)?;
        let fields = value
            .strip_prefix(ALGORITHM)
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or(SignatureError::Unsigned)?;
        let (mut credential, mut signed_headers, mut signature) = (None, None, None);
        for field in fields.split(',') {
            let (name, value) = field
                .trim()
                .split_once('=')
                .ok_or(SignatureError::Malformed)?;
            let slot = match name {
                "Credential" => &mut credential,
                "SignedHeaders" => &mut signed_headers,
                "Signature" => &mut signature,
                _ => return Err(SignatureError::Malformed),
            };
            if slot.replace(value).is_some() {
                return Err(SignatureError::Malformed);
            }
        }
        let (Some(credential), Some(signed_headers), Some(signature)) =
            (credential, signed_headers, signature)
        else {
            return Err(SignatureError::Malformed);
        };
        let scope: [&str; 5] = credential
            .split('/')
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| SignatureError::Malformed)?;
        let [access_key, date, region, service, terminator] = scope;
        if date.len() != 8 || terminator != TERMINATOR {
            return Err(SignatureError::Malformed);
        }
        let signed_headers: Vec<&str> = signed_headers.split(';').collect();
        // The signature must cover where the request was sent and when.
        if !["host", "x-amz-date"]
            .iter()
            .all(|required| signed_headers.contains(required))
        {
            return Err(SignatureError::Malformed);
        }
        Ok(Self {
            access_key,
            date,
            region,
            service,
            signed_headers,
            signature: decode_hex(signature).ok_or(SignatureError::Malformed)?,
        })
    }
}

fn verify(
    secret: &str,
    authorization: &Authorization<'_>,
    request: &SignedRequest<'_>,
    now: SystemTime,
) -> Result<(), SignatureError> {
    let timestamp = request
        .headers
        .get("x-amz-date")
        .and_then(|value| value.to_str().ok())
        .ok_or(SignatureError::Expired)?;
    let signed_at = parse_timestamp(timestamp).ok_or(SignatureError::Expired)?;
    let skew = now
        .duration_since(signed_at)
        .unwrap_or_else(|early| early.duration());
    if skew > MAX_SKEW || timestamp.get(..8) != Some(authorization.date) {
        return Err(SignatureError::Expired);
    }
    let canonical = canonical_request(request, &authorization.signed_headers)?;
    let scope = format!(
        "{}/{}/{}/{TERMINATOR}",
        authorization.date, authorization.region, authorization.service
    );
    let string_to_sign = format!(
        "{ALGORITHM}\n{timestamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let key = [
        authorization.date,
        authorization.region,
        authorization.service,
        TERMINATOR,
    ]
    .iter()
    .try_fold(format!("AWS4{secret}").into_bytes(), |key, part| {
        hmac(&key, part.as_bytes()).map(|mac| mac.finalize().into_bytes().to_vec())
    })?;
    hmac(&key, string_to_sign.as_bytes())?
        .verify_slice(&authorization.signature)
        .map_err(|_| SignatureError::Mismatch)
}

fn hmac(key: &[u8], data: &[u8]) -> Result<Hmac<Sha256>, SignatureError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| SignatureError::Malformed)?;
    mac.update(data);
    Ok(mac)
}

fn canonical_request(
    request: &SignedRequest<'_>,
    signed_headers: &[&str],
) -> Result<String, SignatureError> {
    let mut canonical = format!(
        "{}\n{}\n{}\n",
        request.method,
        canonical_path(request.uri.path()),
        canonical_query(request.uri.query().unwrap_or_default()),
    );
    for name in signed_headers {
        let mut values = request
            .headers
            .get_all(*name)
            .iter()
            .map(|value| std::str::from_utf8(value.as_bytes()).map(trim_all))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SignatureError::Malformed)?;
        // HTTP/2 carries the host in the URI authority instead of a header.
        if values.is_empty() && *name == "host" {
            values.extend(
                request
                    .uri
                    .authority()
                    .map(|authority| authority.to_string()),
            );
        }
        if values.is_empty() {
            return Err(SignatureError::Mismatch);
        }
        canonical.push_str(&format!("{name}:{}\n", values.join(",")));
    }
    canonical.push_str(&format!(
        "\n{}\n{}",
        signed_headers.join(";"),
        hex(&Sha256::digest(request.body))
    ));
    Ok(canonical)
}

/// Collapses whitespace runs to one space and trims both ends.
fn trim_all(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The path as generic SigV4 signers sign it: empty and dot segments
/// removed, then encoded again, so `%1F` signs as `%251F`.
fn canonical_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    let mut normalized = String::from("/");
    normalized.push_str(&segments.join("/"));
    if path.ends_with('/') && !segments.is_empty() {
        normalized.push('/');
    }
    encode(normalized.as_bytes(), true)
}

/// The query's pairs decoded, encoded again, and sorted.
fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (encode(&decode(name), false), encode(&decode(value), false))
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-decodes a query component, reading `+` as a space as form
/// encoding does. An invalid escape stays as written.
fn decode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match (byte, escaped) {
            (_, Some(escaped)) => {
                decoded.push(escaped);
                index += 3;
            }
            (b'+', None) => {
                decoded.push(b' ');
                index += 1;
            }
            (byte, None) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    decoded
}

/// Percent-encodes every byte except RFC 3986 unreserved characters, and
/// `/` when `keep_slash`.
fn encode(bytes: &[u8], keep_slash: bool) -> String {
    let mut encoded = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && byte == b'/')
        {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(value.get(index..index + 2)?, 16).ok())
        .collect()
}

/// Reads an `x-amz-date` timestamp, `YYYYMMDD'T'HHMMSS'Z'`.
fn parse_timestamp(value: &str) -> Option<SystemTime> {
    let digits = |range: std::ops::Range<usize>| -> Option<u16> {
        let part = value.get(range)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if value.len() != 16 || value.get(8..9) != Some("T") || value.get(15..) != Some("Z") {
        return None;
    }
    let date = time::Date::from_calendar_date(
        i32::from(digits(0..4)?),
        time::Month::try_from(u8::try_from(digits(4..6)?).ok()?).ok()?,
        u8::try_from(digits(6..8)?).ok()?,
    )
    .ok()?;
    let clock = time::Time::from_hms(
        u8::try_from(digits(9..11)?).ok()?,
        u8::try_from(digits(11..13)?).ok()?,
        u8::try_from(digits(13..15)?).ok()?,
    )
    .ok()?;
    let seconds = time::PrimitiveDateTime::new(date, clock)
        .assume_utc()
        .unix_timestamp();
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}

#[cfg(test)]
#[path = "sigv4_tests.rs"]
mod tests;
