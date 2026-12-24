use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use crab_remote_git::{GitPath, Revision};
use futures_util::FutureExt as _;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ApiError, Kind, stored_content};
use crate::api::{decode_hex, read_admission};
use crate::{app, auth::Principal, repository::Repository, server::Server};

const LIFETIME: u64 = 10 * 60;
const CONTEXT: &str = "crab browser download ticket v1";
// CloudFront rejects cacheable full responses above 50 GB. Larger files keep
// the same authorized reader through the distribution's uncached behavior.
const MAX_CACHED_BYTES: u64 = 50_000_000_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    kind: Kind,
    session: Option<[u8; 32]>,
    expires: u64,
    etag: String,
    size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Parameters {
    ticket: String,
}

pub(super) fn disposition(path: &GitPath) -> Result<HeaderValue, ApiError> {
    let name = String::from_utf8_lossy(path.file_name().unwrap_or(b"download"));
    let mut value = String::from("attachment; filename*=UTF-8''");
    use std::fmt::Write as _;
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            value.push(char::from(byte));
        } else {
            write!(value, "%{byte:02X}").map_err(|_| ApiError::Input("Invalid filename"))?;
        }
    }
    HeaderValue::from_str(&value).map_err(|_| ApiError::Input("Invalid filename"))
}

fn now() -> Result<u64, ApiError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| ApiError::Input("Download clock is unavailable"))
}

fn aad(viewer: &url::Url, resource: &str) -> String {
    format!(
        "{CONTEXT}\n{}{resource}",
        viewer.origin().ascii_serialization()
    )
}

fn seal(key: &[u8; 32], audience: &str, ticket: &Ticket) -> Result<String, ApiError> {
    let nonce: [u8; 24] = rand::random();
    let key = blake3::derive_key(CONTEXT, key);
    let bytes = serde_json::to_vec(ticket)?;
    let encrypted = XChaCha20Poly1305::new((&key).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &bytes,
                aad: audience.as_bytes(),
            },
        )
        .map_err(|_| ApiError::Input("Download ticket could not be issued"))?;
    let mut token = nonce.to_vec();
    token.extend(encrypted);
    Ok(URL_SAFE_NO_PAD.encode(token))
}

fn open(key: &[u8; 32], audience: &str, token: &str, now: u64) -> Option<Ticket> {
    if token.len() > 8192 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    if bytes.len() < 24 {
        return None;
    }
    let key = blake3::derive_key(CONTEXT, key);
    let bytes = XChaCha20Poly1305::new((&key).into())
        .decrypt(
            XNonce::from_slice(&bytes[..24]),
            Payload {
                msg: &bytes[24..],
                aad: audience.as_bytes(),
            },
        )
        .ok()?;
    let ticket: Ticket = serde_json::from_slice(&bytes).ok()?;
    (ticket.expires > now).then_some(ticket)
}

fn identity(response: &Response) -> Option<(String, u64)> {
    let headers = response.headers();
    Some((
        headers.get(header::ETAG)?.to_str().ok()?.to_owned(),
        headers
            .get(header::CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse()
            .ok()?,
    ))
}

pub(super) async fn redirect(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    kind: Kind,
    revision: &Revision,
    path: &GitPath,
    viewer: &url::Url,
) -> Result<Response, ApiError> {
    // Only browser sessions and public readers can delegate a download. The
    // encrypted reference is reloaded at the edge gate, never a copied grant.
    let session = principal.download_session();
    if session.is_none() && !principal.is_public_reader(entry.id) && !principal.is_local() {
        return Ok(app::Error::NotFound.into_response());
    }
    // Erase the composed reader state so each router does not expand its
    // reconstruction future again when proving the ticket handler is Send.
    let metadata = stored_content(
        server,
        principal,
        entry,
        kind,
        revision,
        path,
        super::ContentRequest::immediate(Method::HEAD, &HeaderMap::new()),
    )
    .boxed()
    .await?;
    if !metadata.status().is_success() {
        return Ok(metadata);
    }
    let Some((etag, size)) = identity(&metadata) else {
        return Err(ApiError::Input("Download metadata is unavailable"));
    };
    let Revision::Commit(commit) = revision else {
        return Err(ApiError::Input("Downloads require an exact commit"));
    };
    let delivery = if size <= MAX_CACHED_BYTES {
        "cached"
    } else {
        "stream"
    };
    // UUID and ownership epoch isolate cache entries across deletion, name
    // reuse and transfers. The exact commit/path identifies immutable bytes.
    let resource = format!(
        "/downloads/{delivery}/{}/{}/{commit}/{}",
        entry.id,
        entry.ownership_epoch,
        super::super::encode_hex(path.as_bytes())
    );
    let ticket = Ticket {
        kind,
        session,
        expires: now()?.saturating_add(LIFETIME),
        etag,
        size,
    };
    let token = seal(&server.cursor_key, &aad(viewer, &resource), &ticket)?;
    let mut url = viewer.clone();
    url.set_path(&resource);
    url.query_pairs_mut().append_pair("ticket", &token);
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Redirect::temporary(url.as_str()),
    )
        .into_response())
}

pub(crate) async fn serve(
    State(server): State<Arc<Server>>,
    Path((delivery, id, epoch, commit, path_hex)): Path<(String, Uuid, u32, String, String)>,
    Query(parameters): Query<Parameters>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(viewer) = &server.download_url else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let resource = format!("/downloads/{delivery}/{id}/{epoch}/{commit}/{path_hex}");
    let Some(ticket) = open(
        &server.cursor_key,
        &aad(viewer, &resource),
        &parameters.ticket,
        now()?,
    ) else {
        return Ok(StatusCode::FORBIDDEN.into_response());
    };
    let Some(entry) = server
        .repositories
        .by_id(id)
        .filter(|entry| entry.ownership_epoch == epoch)
    else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let revision = Revision::parse(&commit)?;
    if !matches!(revision, Revision::Commit(_)) {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let path = GitPath::new(decode_hex(&path_hex)?)?;
    let mut principal = match (&server.auth, ticket.session) {
        (Some(auth), Some(session)) => match auth.download_principal(session).await {
            Some(principal) => principal,
            None => return Ok(StatusCode::FORBIDDEN.into_response()),
        },
        (Some(_), None) => Principal::anonymous(),
        (None, None) => Principal::local(),
        (None, Some(_)) => return Ok(StatusCode::FORBIDDEN.into_response()),
    };
    principal.allow_public_reads();
    let principal = match app::membership(&server, &principal, &entry).await {
        Ok(current) => current.principal.scoped_to_repository(Some(id)),
        Err(error) => return Ok(error.into_response()),
    };
    let admission = if method == Method::HEAD {
        read_admission::acquire_metadata(&server)
    } else {
        read_admission::acquire_bulk(&server)
    };
    let Ok(_admission) = admission else {
        return Ok(read_admission::busy());
    };
    // The viewer gate must apply the same range policy before warm cache hits.
    // A probe validates metadata only; ordinary HEADs still ignore Range.
    let probe = method == Method::HEAD
        && headers
            .get("x-crab-download-probe")
            .is_some_and(|value| value == "1");
    let probe_range = if probe {
        match crate::git::lfs::requested_range(&headers, ticket.size, &ticket.etag) {
            Ok(range) => range,
            Err(_) => {
                return Ok((
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [
                        (header::CONTENT_RANGE, format!("bytes */{}", ticket.size)),
                        (header::ACCEPT_RANGES, "bytes".to_owned()),
                        (header::CACHE_CONTROL, "private, no-store".to_owned()),
                        (
                            header::HeaderName::from_static("x-crab-download-authorized"),
                            "1".to_owned(),
                        ),
                    ],
                )
                    .into_response());
            }
        }
    } else {
        None
    };
    let mut response = if method == Method::HEAD {
        // The ticket already proves the immutable representation. Cache-hit
        // admission checks live grants without reading payloads or taking a
        // transfer slot; cold GETs still resolve through the canonical reader.
        (
            [
                (header::CONTENT_LENGTH, ticket.size.to_string()),
                (header::ETAG, ticket.etag.clone()),
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (header::CACHE_CONTROL, "private, no-store".to_owned()),
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            ],
            axum::body::Body::empty(),
        )
            .into_response()
    } else {
        server.catch_up(&entry).await?;
        stored_content(
            &server,
            &principal,
            &entry,
            ticket.kind,
            &revision,
            &path,
            super::ContentRequest::immediate(method, &headers),
        )
        .boxed()
        .await?
    };
    if !response.status().is_success() {
        return Ok(response);
    }
    if response
        .headers()
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        != Some(ticket.etag.as_str())
    {
        return Ok(StatusCode::CONFLICT.into_response());
    }
    if response.status() == StatusCode::OK
        && identity(&response).is_none_or(|(_, size)| size != ticket.size)
    {
        return Ok(StatusCode::CONFLICT.into_response());
    }
    // The origin is never publicly cacheable. The deployed edge caches only
    // after its viewer-request gate and restores no-store before delivery.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
        .headers_mut()
        .insert(header::CONTENT_DISPOSITION, disposition(&path)?);
    response
        .headers_mut()
        .insert("x-crab-download-authorized", HeaderValue::from_static("1"));
    if probe {
        let selected = probe_range
            .map(|range| format!("bytes={}-{}", range.start, range.end - 1))
            .unwrap_or_else(|| "full".to_owned());
        response.headers_mut().insert(
            "x-crab-download-range",
            HeaderValue::from_str(&selected)
                .map_err(|_| ApiError::Input("Invalid download range"))?,
        );
    }
    Ok(response)
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
