use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_remote_git::{BlobMetadata, Error, GitPath, OperationContext, RemoteGitSnapshot};

use super::{Action, representation, response_json};
use crate::server::Server;
use std::time::{Duration, Instant};

pub(crate) fn shared_cause(mut error: &Error) -> &Error {
    while let Error::SharedRead { source } = error {
        error = source;
    }
    error
}

fn validator(snapshot: &RemoteGitSnapshot, metadata: &BlobMetadata, preview: bool) -> String {
    let mut digest = blake3::Hasher::new();
    // Identity coding is the only representation served on these routes. A
    // coding or serialization/policy change must version this namespace too.
    if preview {
        digest.update(b"crab-file-preview-json-v3:identity");
        digest.update(&(representation::MAX_INLINE_TEXT_BYTES as u64).to_le_bytes());
        digest.update(snapshot.commit_oid().as_bytes());
        digest.update(&snapshot.generation().to_le_bytes());
        digest.update(&metadata.mode.raw().to_le_bytes());
        digest.update(format!("{:?}", metadata.classification).as_bytes());
    } else {
        digest.update(b"crab-git-blob-v1:identity");
    }
    // The object ID and policy uniquely determine preview state and text;
    // validating a small cached preview need not inflate it a second time.
    digest.update(metadata.oid.as_bytes());
    digest.update(&metadata.git_size.to_le_bytes());
    format!("\"{}\"", digest.finalize().to_hex())
}

fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    let mut matched = false;
    for value in headers.get_all(header::IF_NONE_MATCH) {
        let bytes = value.as_bytes();
        if bytes.trim_ascii() == b"*" {
            return true;
        }
        let mut rest = bytes;
        // Entity tags may contain commas. Split only outside a quoted opaque
        // tag; malformed fields are ignored rather than guessed into a match.
        while !rest.is_empty() {
            rest = rest.trim_ascii_start();
            if let Some(next) = rest.strip_prefix(b",") {
                rest = next;
                continue;
            }
            if let Some(next) = rest.strip_prefix(b"W/") {
                rest = next;
            }
            let Some(opaque) = rest.strip_prefix(b"\"") else {
                return false;
            };
            let Some(end) = opaque.iter().position(|byte| *byte == b'"') else {
                return false;
            };
            if opaque[..end]
                .iter()
                .any(|byte| *byte < 0x21 || *byte == 0x7f)
            {
                return false;
            }
            matched |= &rest[..end + 2] == etag.as_bytes();
            rest = opaque[end + 1..].trim_ascii_start();
            if !rest.is_empty() && rest[0] != b',' {
                return false;
            }
        }
    }
    matched
}

fn decorate(mut response: Response, etag: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
}

pub(super) async fn read(
    server: &Server,
    snapshot: &RemoteGitSnapshot,
    path: &GitPath,
    operation: &OperationContext,
    action: Action,
    headers: &HeaderMap,
) -> crab_remote_git::Result<(Response, Duration)> {
    if matches!(action, Action::Blob)
        && !headers.contains_key(header::RANGE)
        && !headers.contains_key(header::IF_NONE_MATCH)
    {
        // read_blob proves visibility and verifies the complete body. A separate
        // metadata probe would repeat alpha.1's full encoded-entry CRC read on
        // ordinary unconditional downloads.
        let blob = snapshot.read_blob(path, operation).await?;
        let etag = validator(snapshot, &blob.metadata, false);
        return Ok((
            decorate(representation::blob_response(blob, None), &etag),
            Duration::ZERO,
        ));
    }
    // The HTTP boundary has authenticated current UUID grants; resolve the
    // visible pinned path before inspecting validators or exposing any 304.
    let metadata = snapshot.blob_metadata(path, operation).await?;
    let preview = matches!(action, Action::FilePreview);
    let etag = validator(snapshot, &metadata, preview);
    if not_modified(headers, &etag) {
        return Ok((
            decorate(StatusCode::NOT_MODIFIED.into_response(), &etag),
            Duration::ZERO,
        ));
    }
    let mut encoded = Duration::ZERO;
    let response = if preview {
        let memory = server
            .runtime
            .reserve_bytes(
                512 + metadata
                    .git_size
                    .min(representation::MAX_INLINE_TEXT_BYTES as u64)
                    as usize,
            )
            .await?;
        let value = representation::file_preview_metadata(snapshot, metadata, operation).await?;
        let encoding = Instant::now();
        let bytes =
            response_json::preview(&server.runtime, operation.cancellation(), value, memory)
                .await?;
        encoded = encoding.elapsed();
        ([("content-type", "application/json")], bytes).into_response()
    } else {
        // If-Range accepts an exact strong entity tag. Dates are deliberately
        // unsupported without Last-Modified, so a mismatch sends the full body.
        let range = headers.get(header::RANGE).filter(|_| {
            headers
                .get(header::IF_RANGE)
                .is_none_or(|value| value.as_bytes() == etag.as_bytes())
        });
        if let Some(range) = range {
            let total = usize::try_from(metadata.git_size).map_err(|_| Error::LimitExceeded {
                limit: "blob bytes",
                actual: metadata.git_size,
                maximum: usize::MAX as u64,
            })?;
            if range
                .to_str()
                .ok()
                .and_then(|range| representation::parse_byte_range(range, total).ok())
                .is_none()
            {
                let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                    response.headers_mut().insert(header::CONTENT_RANGE, value);
                }
                response
                    .headers_mut()
                    .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                return Ok((response, Duration::ZERO));
            }
        }
        representation::blob_response(snapshot.read_blob(path, operation).await?, range)
    };
    Ok((decorate(response, &etag), encoded))
}

#[cfg(test)]
#[path = "revalidation_tests.rs"]
mod tests;
