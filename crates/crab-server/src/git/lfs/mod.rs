mod admission;
mod direct;
mod locking;
pub(crate) mod xet;

use std::{ops::Range, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    body::Body,
    extract::{
        FromRequest, Path, Query, Request, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_git::lfs_pointer::{LFS_VERSION_URL, LfsPointer};
use crab_lfs::{LfsError, LfsLockError, LfsObjectStore};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::{app, auth::Principal, repository::Repository, server::Server};

const CONTENT_TYPE: &str = "application/vnd.git-lfs+json";
const BUDGET: Duration = super::receive::REQUEST_BUDGET;
type Result<T> = std::result::Result<T, Error>;

pub(crate) use admission::LfsGcAdmission;
pub(crate) use direct::Transfers;
pub(crate) use locking::{create_lock, list_locks, unlock_lock, verify_locks};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Request(&'static str),
    #[error("repository not found")]
    NotFound,
    #[error("write access required")]
    Forbidden,
    #[error("repository is archived and read-only")]
    Archived,
    #[error("LFS transfer exceeds server limits")]
    TooLarge,
    #[error("LFS requests are busy")]
    Busy,
    #[error("LFS staging failed")]
    Staging(#[source] crate::local_disk::Error),
    #[error("LFS lock is owned by another user")]
    LockOwner,
    #[error("LFS lock changed concurrently")]
    LockConflict,
    #[error("LFS operation cancelled or timed out")]
    Cancelled,
    #[error("LFS byte range is not satisfiable")]
    RangeNotSatisfiable { size: u64 },
    #[error("invalid LFS request body")]
    Json(#[from] JsonRejection),
    #[error("invalid LFS lock query")]
    Query(#[from] QueryRejection),
    #[error("invalid LFS object identity")]
    Identity(#[from] crab_git::lfs_pointer::LfsPointerError),
    #[error("LFS action signing failed")]
    Signing(#[source] object_store::Error),
    #[error("LFS object operation failed")]
    Object(#[from] LfsError),
    #[error("LFS lock operation failed")]
    Lock(#[from] LfsLockError),
    #[error("LFS lock coordination failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
    #[error("invalid stored LFS lock timestamp")]
    LockTimestamp,
    #[error("LFS request stream failed")]
    Body(#[from] axum::Error),
    #[error("LFS temporary file operation failed")]
    Io(#[from] std::io::Error),
    #[error("LFS worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("repository settings failed")]
    Settings(#[source] Box<app::Error>),
}

impl From<crab_remote::publication::Error> for Error {
    fn from(error: crab_remote::publication::Error) -> Self {
        match error {
            crab_remote::publication::Error::Cancelled => Self::Cancelled,
            crab_remote::publication::Error::Coordination(error) => Self::Coordination(error),
        }
    }
}

impl From<crate::transfer_admission::Error> for Error {
    fn from(error: crate::transfer_admission::Error) -> Self {
        match error {
            crate::transfer_admission::Error::Busy => Self::Busy,
            crate::transfer_admission::Error::Cancelled => Self::Cancelled,
            crate::transfer_admission::Error::Coordination(error) => Self::Coordination(error),
        }
    }
}

impl From<crate::local_disk::Error> for Error {
    fn from(error: crate::local_disk::Error) -> Self {
        Self::Staging(error)
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        if let Self::RangeNotSatisfiable { size } = &self {
            tracing::error!(error = ?self, "LFS transfer failed");
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [
                    (header::CONTENT_TYPE, CONTENT_TYPE.to_owned()),
                    (header::ACCEPT_RANGES, "bytes".to_owned()),
                    (header::CONTENT_RANGE, format!("bytes */{size}")),
                ],
                Json(json!({"message":"LFS byte range is not satisfiable"})),
            )
                .into_response();
        }
        tracing::error!(error = ?self, "LFS transfer failed");
        let (status, message) = match self {
            Self::Request(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::NotFound | Self::Object(LfsError::ObjectMissing { .. }) => {
                (StatusCode::NOT_FOUND, "Repository or LFS object not found")
            }
            Self::Forbidden => (StatusCode::FORBIDDEN, "Write access required"),
            Self::LockOwner => (
                StatusCode::FORBIDDEN,
                "Lock is owned by another user; use force to unlock it",
            ),
            Self::LockConflict
            | Self::Lock(LfsLockError::Conflict { .. } | LfsLockError::IdMismatch { .. }) => (
                StatusCode::CONFLICT,
                "LFS lock changed; refresh the lock list and retry",
            ),
            Self::Archived => (
                StatusCode::FORBIDDEN,
                "Repository is archived and read-only",
            ),
            Self::Settings(ref error) if matches!(error.as_ref(), app::Error::RepositoryBilling(source) if matches!(source.as_ref(), crate::billing::Error::StorageLimit)) => {
                (
                    StatusCode::INSUFFICIENT_STORAGE,
                    "Organization storage limit exceeded",
                )
            }
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "LFS request exceeds the batch or storage-provider object limit",
            ),
            Self::Staging(crate::local_disk::Error::TooLarge) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "LFS staging exceeds the node disk capacity",
            ),
            Self::Busy
            | Self::Staging(crate::local_disk::Error::Busy(_))
            | Self::Coordination(crab_coordination::CoordinationError::GcFenceHeld { .. }) => (
                StatusCode::TOO_MANY_REQUESTS,
                "LFS requests are busy; retry shortly",
            ),
            Self::Cancelled | Self::Staging(crate::local_disk::Error::Cancelled) => (
                StatusCode::REQUEST_TIMEOUT,
                "LFS operation cancelled or timed out",
            ),
            Self::RangeNotSatisfiable { .. } => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                "LFS byte range is not satisfiable",
            ),
            Self::Json(error) => (error.status(), "Invalid LFS request"),
            Self::Query(error) => (error.status(), "Invalid LFS lock query"),
            Self::Body(_) | Self::Identity(_) => (StatusCode::BAD_REQUEST, "Invalid LFS request"),
            Self::Lock(LfsLockError::NotFound { .. }) => {
                (StatusCode::NOT_FOUND, "LFS lock not found")
            }
            Self::Object(LfsError::ObjectCorrupt { .. }) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "LFS object size or SHA-256 does not match",
            ),
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                "LFS storage unavailable; retry or inspect server logs",
            ),
        };
        (
            status,
            [(header::CONTENT_TYPE, CONTENT_TYPE)],
            Json(json!({"message":message})),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Upload,
    Download,
}

#[derive(Deserialize)]
pub(crate) struct Batch {
    operation: Operation,
    transfers: Option<Vec<String>>,
    hash_algo: Option<String>,
    objects: Vec<Object>,
}

#[derive(Deserialize)]
struct Object {
    oid: String,
    size: u64,
}

#[derive(Deserialize)]
pub(crate) struct Size {
    size: u64,
}

pub(crate) fn pointer(oid: &str, size: u64, store: &crab_storage::Store) -> Result<LfsPointer> {
    validate_size(size, store)?;
    if oid.len() != 64 {
        return Err(Error::Request("Expected a SHA-256 object ID"));
    }
    Ok(LfsPointer::parse(
        format!("version {LFS_VERSION_URL}\noid sha256:{oid}\nsize {size}\n").as_bytes(),
    )?)
}

pub(crate) fn validate_size(size: u64, store: &crab_storage::Store) -> Result<()> {
    if size > crab_storage::multipart::upload_limits(store.bucket_identity().cloud).max_object_size
    {
        return Err(Error::TooLarge);
    }
    Ok(())
}

fn repository(
    server: &Server,
    principal: &Principal,
    owner: &str,
    name: &str,
    write: bool,
) -> Result<Arc<Repository>> {
    let name = name.strip_suffix(".git").ok_or(Error::NotFound)?;
    let entry = server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .filter(|entry| principal.can_read(entry.id))
        .ok_or(Error::NotFound)?;
    if write && !principal.can_write(entry.id) {
        return Err(Error::Forbidden);
    }
    Ok(entry)
}

async fn ensure_active(
    server: &Server,
    principal: &Principal,
    repository: &Repository,
) -> Result<()> {
    if principal.identity().is_none() {
        return Err(if principal.is_anonymous() || principal.authenticated() {
            Error::Forbidden
        } else {
            Error::NotFound
        });
    }
    let current = crate::app::membership(server, principal, repository)
        .await
        .map_err(|error| match error {
            crate::app::Error::NotFound => Error::NotFound,
            error => Error::Settings(Box::new(error)),
        })?;
    current.principal.identity().ok_or(Error::Forbidden)?;
    if !current.principal.can_write(repository.id) {
        return Err(if current.principal.can_read(repository.id) {
            Error::Forbidden
        } else {
            Error::NotFound
        });
    }
    if crate::repository::settings::load_lifecycle(server, repository)
        .await
        .map_err(|error| Error::Settings(Box::new(error)))?
        .archived
    {
        return Err(Error::Archived);
    }
    Ok(())
}

pub(crate) async fn batch(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response> {
    let entry = repository(&server, &principal, &owner, &name, false)?;
    // Host was validated by the boundary; authenticated deployments always use
    // their configured origin so action URLs cannot redirect Git credentials.
    let origin = match &server.auth {
        Some(auth) => auth.origin(),
        None => format!(
            "http://{}",
            headers
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .ok_or(Error::NotFound)?
        ),
    };
    let objects_url = format!("{origin}/git/{owner}/{name}/info/lfs/objects");
    let action_url = |pointer: &LfsPointer, _| {
        format!(
            "{objects_url}/{}?size={}",
            crab_git::lfs_pointer::hex_encode(&pointer.oid),
            pointer.size
        )
    };
    batch_for_repository(&server, &principal, &entry, request, false, action_url).await
}

/// Exchange the LFS batch protocol for a repository admitted by its HTTP surface.
pub(crate) async fn batch_for_repository(
    server: &Arc<Server>,
    principal: &Principal,
    entry: &Repository,
    request: Request,
    allow_xet: bool,
    action_url: impl Fn(&LfsPointer, bool) -> String,
) -> Result<Response> {
    let headers = request.headers().clone();
    let _permit = server.admission.try_acquire().map_err(|_| Error::Busy)?;
    let Json(batch) = tokio::select! {
        () = server.cancellation.cancelled() => return Err(Error::Cancelled),
        result = tokio::time::timeout(Duration::from_secs(30), Json::<Batch>::from_request(request, server)) => result.map_err(|_| Error::Cancelled)??,
    };
    let upload = matches!(batch.operation, Operation::Upload);
    // Hub clients negotiate up to 256 paths in one request.
    let max_objects = if allow_xet { 256 } else { 200 };
    if batch.objects.len() > max_objects {
        return Err(Error::TooLarge);
    }
    let offers = |name| {
        batch
            .transfers
            .as_ref()
            .is_some_and(|transfers| transfers.iter().any(|transfer| transfer == name))
    };
    let delegate = if allow_xet || upload {
        None
    } else {
        Transfers::for_repository(server, entry, principal)
    };
    let xet = allow_xet && upload && offers("xet");
    let native = !allow_xet
        && upload
        && offers("crab-xet")
        && principal.personal_token().is_some()
        && batch
            .objects
            .iter()
            .any(|object| object.size >= 1024 * 1024)
        && batch
            .objects
            .iter()
            .all(|object| (1..=xet::MAX_SIZE).contains(&object.size));
    if batch
        .hash_algo
        .as_deref()
        .is_some_and(|hash| hash != "sha256")
        || (!xet && !native && batch.transfers.is_some() && !offers("basic"))
    {
        return Err(Error::Request(
            "Only supported SHA-256 transfers can be requested",
        ));
    }
    let objects = batch
        .objects
        .iter()
        .map(|object| pointer(&object.oid, object.size, &entry.store))
        .collect::<Result<Vec<_>>>()?;
    if upload {
        if let (Some(billing), Some(organization)) = (&server.billing, entry.owning_organization())
            && let Err(error) = billing.require_writable(organization).await
        {
            return Ok(crate::billing::http::repository_rejection(error));
        }
        ensure_active(server, principal, entry).await?;
    }
    if xet {
        let objects = batch
            .objects
            .iter()
            .map(|object| json!({"oid":object.oid,"size":object.size,"authenticated":true}))
            .collect::<Vec<_>>();
        return Ok(batch_response("xet", objects));
    }
    let mut action_headers = serde_json::Map::new();
    if !allow_xet
        && let Some(value) = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
    {
        action_headers.insert("Authorization".into(), json!(value));
    }
    let lfs = LfsObjectStore::new(entry.store.clone(), &entry.config.prefix);
    let cancel = server.cancellation.child_token();
    let _gc_admission = if upload {
        LfsGcAdmission::acquire(server, entry, &cancel).await?
    } else {
        None
    };
    let work = async {
        let mut results = Vec::with_capacity(objects.len());
        let mut already_uploaded = Vec::new();
        // Bound concurrent metadata reads while preserving batch order. Keep
        // uploads serial so duplicate OIDs cannot race receipt publication.
        let checks = futures_util::stream::iter(batch.objects.into_iter().zip(objects))
            .map(|(object, pointer)| {
                let lfs = &lfs;
                async move {
                    let transfer = delegate.filter(|_| pointer.size >= direct::MIN_SIZE);
                    let verified = match transfer {
                        Some(store) => store.verify_download(lfs, &pointer).await,
                        None => lfs.verify_size(&pointer.oid, pointer.size).await,
                    };
                    (object, pointer, verified.map(|()| transfer))
                }
            })
            .buffered(if delegate.is_some() { 4 } else { 1 });
        tokio::pin!(checks);
        while let Some((object, pointer, verified)) = checks.next().await {
            let mut result = json!({"oid":object.oid,"size":object.size,"authenticated":true});
            match verified {
                Ok(None) if upload => already_uploaded.push((pointer.oid, pointer.size)),
                Ok(Some(transfers)) => {
                    // An authenticated basic action needs no credential helper.
                    // Never attach the Crab Authorization header to a storage URL.
                    result["actions"] =
                        json!({"download":direct::download(transfers, entry, &pointer).await?});
                }
                Ok(None) => {
                    result["actions"] = json!({"download":{"href":action_url(&pointer, false),"header":action_headers}});
                }
                Err(LfsError::ObjectMissing { .. } | LfsError::ObjectCorrupt { .. }) if upload => {
                    result["actions"] = if native {
                        let href =
                            format!("{}&repository={}", action_url(&pointer, true), entry.id);
                        json!({"upload":{"href":href}})
                    } else {
                        json!({"upload":{"href":action_url(&pointer, true),"header":action_headers}})
                    };
                }
                Err(LfsError::ObjectMissing { .. }) => {
                    result["error"] = json!({"code":404,"message":"LFS object not found"})
                }
                Err(LfsError::ObjectCorrupt { .. }) => {
                    result["error"] =
                        json!({"code":422,"message":"LFS object size or SHA-256 does not match"})
                }
                Err(error) => return Err(Error::Object(error)),
            }
            results.push(result);
        }
        if let Some(billing) = &server.billing
            && entry.owning_organization().is_some()
        {
            // An upload response without an action promises that the client
            // may publish this object without sending it again.
            billing
                .protect_lfs_uploads(entry, &already_uploaded)
                .await
                .map_err(|error| {
                    Error::Settings(Box::new(app::Error::RepositoryBilling(Box::new(error))))
                })?;
        }
        Ok::<_, Error>(results)
    };
    let results = tokio::select! {
        () = cancel.cancelled() => return Err(Error::Cancelled),
        result = tokio::time::timeout(BUDGET, work) => result.map_err(|_| Error::Cancelled)??,
    };
    Ok(batch_response(
        if native { "crab-xet" } else { "basic" },
        results,
    ))
}

fn batch_response(transfer: &str, objects: Vec<serde_json::Value>) -> Response {
    (
        [
            (header::CONTENT_TYPE, CONTENT_TYPE),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(json!({"transfer":transfer,"hash_algo":"sha256","objects":objects})),
    )
        .into_response()
}

pub(crate) async fn download(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    Query(size): Query<Size>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    let entry = repository(&server, &principal, &owner, &name, false)?;
    let pointer = pointer(&oid, size.size, &entry.store)?;
    download_object(&server, &entry, &pointer, method, &headers).await
}

pub(crate) async fn download_object(
    server: &Server,
    entry: &Repository,
    pointer: &LfsPointer,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response> {
    let etag = format!("\"{}\"", crab_git::lfs_pointer::hex_encode(&pointer.oid));
    let range = if method == Method::GET {
        requested_range(headers, pointer.size, &etag)?
    } else {
        None
    };
    let cancel = server.cancellation.child_token();
    if method == Method::HEAD {
        let lfs = LfsObjectStore::new(entry.store.clone(), &entry.config.prefix);
        // Metadata requests must not compete with payload transfers. Actual
        // GETs retain the reader's complete-object integrity verification.
        let metadata = tokio::select! {
            () = cancel.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout(BUDGET, lfs.head(&pointer.oid)) => result.map_err(|_| Error::Cancelled)?,
        }.map_err(|error| match error {
            LfsError::Storage { source: crab_storage::StorageError::NotFound { .. } } => LfsError::ObjectMissing {
                oid: crab_git::lfs_pointer::hex_encode(&pointer.oid),
            },
            other => other,
        })?;
        if metadata.size != pointer.size {
            return Err(LfsError::ObjectCorrupt {
                oid: crab_git::lfs_pointer::hex_encode(&pointer.oid),
            }
            .into());
        }
        return Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (header::CONTENT_LENGTH, pointer.size.to_string()),
                (header::ETAG, etag),
            ],
            Body::empty(),
        )
            .into_response());
    }
    let permit = server.acquire_transfer(&cancel).await?;
    let guard = cancel.clone().drop_guard();
    let gc_admission = LfsGcAdmission::acquire(server, entry, &cancel).await?;
    let store = if method == Method::GET {
        let layout = entry.read_layout();
        if range.is_none() {
            layout.observe_cdn_read_target(crab_storage::cdn::CdnConsumer::Server);
        }
        layout.store()
    } else {
        &entry.store
    };
    let lfs = LfsObjectStore::new(store.clone(), &entry.config.prefix);
    let deadline = tokio::time::Instant::now() + BUDGET;
    let read = async {
        #[cfg(feature = "provider-cdn")]
        if method == Method::GET
            && let Some(cache) = &server.lfs_read_cache
        {
            return cache
                .stream_content(&lfs, &pointer.oid, pointer.size, range.clone())
                .await;
        }
        lfs.stream_content(&pointer.oid, pointer.size, range.clone(), None)
            .await
    };
    let (delivered_range, stream) = tokio::select! {
        () = cancel.cancelled() => return Err(Error::Cancelled),
        result = tokio::time::timeout_at(deadline, read) => result.map_err(|_| Error::Cancelled)??,
    };
    let stream = stream.take_until(async move {
        tokio::select! { () = cancel.cancelled() => {}, () = tokio::time::sleep_until(deadline) => {} }
    }).map(move |chunk| {
        // The response owns transfer capacity through its last byte or disconnect.
        let _ = (&permit, &guard, &gc_admission);
        chunk
    });
    let body = Body::from_stream(stream);
    if range.is_some() {
        return Ok((
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (
                    header::CONTENT_RANGE,
                    format!(
                        "bytes {}-{}/{}",
                        delivered_range.start,
                        delivered_range.end - 1,
                        pointer.size
                    ),
                ),
                (
                    header::CONTENT_LENGTH,
                    (delivered_range.end - delivered_range.start).to_string(),
                ),
                (header::ETAG, etag),
            ],
            body,
        )
            .into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (header::CONTENT_LENGTH, pointer.size.to_string()),
            (header::ETAG, etag),
        ],
        body,
    )
        .into_response())
}

pub(crate) fn requested_range(
    headers: &HeaderMap,
    size: u64,
    etag: &str,
) -> Result<Option<Range<u64>>> {
    let mut values = headers.get_all(header::RANGE).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Ok(None);
    }
    if !if_range_matches(headers, etag) {
        return Ok(None);
    }
    let value = value
        .to_str()
        .map_err(|_| Error::RangeNotSatisfiable { size })?;
    let Some((unit, ranges)) = value.split_once('=') else {
        return Err(Error::RangeNotSatisfiable { size });
    };
    if !unit.eq_ignore_ascii_case("bytes") || ranges.contains(',') {
        return Ok(None);
    }
    parse_byte_range(value, size).map(Some)
}

fn if_range_matches(headers: &HeaderMap, etag: &str) -> bool {
    let mut values = headers.get_all(header::IF_RANGE).iter();
    let Some(value) = values.next() else {
        return true;
    };
    values.next().is_none() && value.as_bytes() == etag.as_bytes()
}

pub(crate) fn parse_byte_range(value: &str, size: u64) -> Result<Range<u64>> {
    let (unit, range) = value
        .split_once('=')
        .ok_or(Error::RangeNotSatisfiable { size })?;
    if !unit.eq_ignore_ascii_case("bytes") || range.contains(',') {
        return Err(Error::RangeNotSatisfiable { size });
    }
    let (first, last) = range
        .split_once('-')
        .ok_or(Error::RangeNotSatisfiable { size })?;
    if first.is_empty() {
        let suffix = last
            .parse::<u64>()
            .map_err(|_| Error::RangeNotSatisfiable { size })?;
        if suffix == 0 || size == 0 {
            return Err(Error::RangeNotSatisfiable { size });
        }
        return Ok(size.saturating_sub(suffix)..size);
    }
    let first = first
        .parse::<u64>()
        .map_err(|_| Error::RangeNotSatisfiable { size })?;
    if first >= size {
        return Err(Error::RangeNotSatisfiable { size });
    }
    let end = if last.is_empty() {
        size
    } else {
        let last = last
            .parse::<u64>()
            .map_err(|_| Error::RangeNotSatisfiable { size })?;
        if last < first {
            return Err(Error::RangeNotSatisfiable { size });
        }
        last.saturating_add(1).min(size)
    };
    Ok(first..end)
}

pub(crate) async fn upload(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    Query(size): Query<Size>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response> {
    let entry = repository(&server, &principal, &owner, &name, true)?;
    let pointer = pointer(&oid, size.size, &entry.store)?;
    upload_object(&server, principal, entry, pointer, headers, request).await
}

/// Stream and verify an LFS object after repository admission by the HTTP surface.
pub(crate) async fn upload_object(
    server: &Arc<Server>,
    principal: Principal,
    entry: Arc<Repository>,
    pointer: LfsPointer,
    headers: HeaderMap,
    request: Request,
) -> Result<Response> {
    ensure_active(server, &principal, &entry).await?;
    if headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|value| value != "identity")
    {
        return Err(Error::Request(
            "LFS uploads require identity content encoding",
        ));
    }
    publish_upload(server, principal, entry, pointer, Upload::Body(request)).await
}

enum Upload {
    Body(Request),
    Prepared(Payload),
}

enum Payload {
    Local(crate::local_disk::StagingDirectory),
    Direct(direct::Incoming),
}

// All transfer modes revalidate the grant and destination before publication.
async fn publish_upload(
    server: &Arc<Server>,
    principal: Principal,
    entry: Arc<Repository>,
    pointer: LfsPointer,
    upload: Upload,
) -> Result<Response> {
    let cancel = server.cancellation.child_token();
    let permit = server.acquire_transfer(&cancel).await?;
    let _guard = cancel.clone().drop_guard();
    let worker_server = Arc::clone(server);
    let (send, result) = tokio::sync::oneshot::channel();
    server.receives.spawn(async move {
        let _permit = permit;
        let work = async {
            let ready = match upload {
                Upload::Prepared(payload) => payload,
                Upload::Body(request) => {
                    let directory = worker_server
                        .stage_upload(&entry, pointer.size, &cancel)
                        .await?;
                    let path = directory.path().join("lfs");
                    let mut file = tokio::fs::File::create(&path).await?;
                    let mut stream = request.into_body().into_data_stream();
                    let mut received = 0_u64;
                    loop {
                        let chunk = tokio::select! {
                            () = cancel.cancelled() => return Err(Error::Cancelled),
                            chunk = stream.next() => chunk,
                        };
                        let Some(chunk) = chunk else {
                            break;
                        };
                        let chunk = chunk?;
                        received = received
                            .checked_add(chunk.len() as u64)
                            .filter(|size| *size <= pointer.size)
                            .ok_or(Error::Request("LFS upload exceeds declared size"))?;
                        file.write_all(&chunk).await?;
                    }
                    file.flush().await?;
                    drop(file);
                    if received != pointer.size {
                        return Err(Error::Request("LFS upload does not match declared size"));
                    }
                    Payload::Local(directory)
                }
            };
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // Recheck the destination after streaming without retargeting
            // the upload if the address was reused.
            let key = (entry.config.owner.clone(), entry.config.name.clone());
            let entry = worker_server
                .repositories
                .get(&key)
                .filter(|current| current.id == entry.id)
                .ok_or(Error::NotFound)?;
            if let Some(token) = principal.personal_token() {
                let auth = worker_server.auth.as_ref().ok_or(Error::NotFound)?;
                let (id, _) = token.grant_identity();
                if auth
                    .personal_token_grant(id)
                    .await
                    .map_err(|error| {
                        Error::Settings(Box::new(app::Error::IdentityAuthority(Box::new(error))))
                    })?
                    .is_none()
                {
                    return Err(Error::NotFound);
                }
            }
            ensure_active(&worker_server, &principal, &entry).await?;
            if let Some(admission) = principal.repository_owner() {
                admission
                    .verify(&worker_server)
                    .await
                    .map_err(|source| Error::Settings(Box::new(app::Error::Cell(source))))?;
            }
            let _gc_admission = LfsGcAdmission::acquire(&worker_server, &entry, &cancel).await?;
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // Record the claim before writing so an interrupted upload can expire.
            if let Some(billing) = &worker_server.billing
                && entry.owning_organization().is_some()
            {
                billing
                    .protect_lfs_uploads(&entry, &[(pointer.oid, pointer.size)])
                    .await
                    .map_err(|error| {
                        Error::Settings(Box::new(app::Error::RepositoryBilling(Box::new(error))))
                    })?;
            }
            let directory = match ready {
                Payload::Local(directory) => directory,
                Payload::Direct(incoming) => {
                    let transfers = Transfers::for_repository(&worker_server, &entry, &principal)
                        .ok_or(Error::Forbidden)?;
                    let lfs = LfsObjectStore::new(transfers.origin.clone(), &entry.config.prefix);
                    return incoming.publish(&lfs, &pointer).await;
                }
            };
            let lfs = LfsObjectStore::new(entry.store.clone(), &entry.config.prefix);
            let path = directory.path().join("lfs");
            // Once multipart publication starts, drain it through completion/abort.
            // Dropping this future on disconnect could strand uploaded parts.
            lfs.put_stream_with_size(&pointer.oid, Some(pointer.size), &path)
                .await?;
            Ok::<_, Error>(())
        };
        tokio::pin!(work);
        let completed = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(BUDGET) => { cancel.cancel(); work.await },
        };
        if let Err(Err(error)) = send.send(completed) {
            tracing::error!(error = ?error, "disconnected LFS upload failed");
        }
    });
    result.await.map_err(|_| Error::Cancelled)??;
    Ok(StatusCode::OK.into_response())
}

#[cfg(test)]
mod tests;
