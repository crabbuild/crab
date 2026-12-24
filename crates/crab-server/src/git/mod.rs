pub(crate) mod objects;
pub(crate) mod templates;

pub(crate) mod go_import;
pub(crate) mod lfs;
pub(crate) mod receive;

use std::{io::Read, sync::Arc, time::Duration};

use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{FromRequest, Path, Query, Request, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use crab_read::{
    PackPlan, UploadPackRequest, native_fetch, plan_upload_pack, upload_pack_repository_options,
    upload_pack_wire as wire,
};
use crab_remote_git::RepositoryRefs;
use futures_util::StreamExt;
use serde::Deserialize;
use tokio::io::AsyncWrite;
use tokio_util::{io::ReaderStream, sync::CancellationToken};

use crate::{auth::Principal, server::Server};

// HTTP response EOF delimits commands: Git's remote-curl rejects an on-wire 0002.
// The stdio helper separately emits response-end packets for stateless-connect.

pub(crate) const MAX_BODY_BYTES: usize = wire::MAX_REQUEST_BYTES + 4 * 65_536;

#[derive(Debug, thiserror::Error)]
pub(crate) enum GitError {
    #[error("Git receive failed")]
    Receive(#[source] Box<crate::git::receive::ReceiveError>),
    #[error("{0}")]
    Request(&'static str),
    #[error("repository not found")]
    NotFound,
    #[error("Git transport is busy")]
    Busy,
    #[error("Git transport was cancelled")]
    Cancelled,
    #[error("Git request body exceeded its deadline")]
    BodyTimeout,
    #[error("Git request body could not be read")]
    Body(#[from] BytesRejection),
    #[error("Unsupported Git request content encoding")]
    Encoding,
    #[error("Git request body exceeds its decoded size limit")]
    BodyTooLarge,
    #[error("Git request compression is invalid")]
    Compression(#[source] std::io::Error),
    #[error("Git request decoding task failed")]
    DecodeTask(#[from] tokio::task::JoinError),
    #[error("Git protocol failed")]
    Wire(#[from] wire::WireError),
    #[error("Git object read failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("repository service failed")]
    Service(#[from] crate::Error),
    #[error("Git fetch planning failed")]
    Read(#[from] crab_read::ReadError),
    #[error("Git transfer admission failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
}

impl From<crate::transfer_admission::Error> for GitError {
    fn from(error: crate::transfer_admission::Error) -> Self {
        match error {
            crate::transfer_admission::Error::Busy => Self::Busy,
            crate::transfer_admission::Error::Cancelled => Self::Cancelled,
            crate::transfer_admission::Error::Coordination(error) => Self::Coordination(error),
        }
    }
}

impl IntoResponse for GitError {
    fn into_response(self) -> Response {
        if let Self::Receive(error) = self {
            return error.into_response();
        }
        if let Self::Service(crate::Error::Maintenance(error)) = &self {
            tracing::error!(error = ?error, "Git repository maintenance request failed");
        }
        if let Self::Service(crate::Error::Worker(error)) = &self {
            tracing::error!(error = %error, "Git repository maintenance task failed");
        }
        if let Self::Body(error) = self {
            return error.into_response();
        }
        if matches!(
            self,
            Self::Remote(_) | Self::Read(_) | Self::Coordination(_)
        ) {
            tracing::error!(error = ?self, "Git repository read failed");
        }
        let (status, message) = match self {
            Self::Request(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound => (StatusCode::NOT_FOUND, "Repository not found"),
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                "Git transfers are busy; retry shortly",
            ),
            Self::Cancelled => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Git transfer was cancelled",
            ),
            Self::BodyTimeout => (StatusCode::REQUEST_TIMEOUT, "Git request body timed out"),
            Self::Encoding => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Use identity or gzip content encoding",
            ),
            Self::BodyTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "Git request body is too large",
            ),
            Self::Compression(_) => (StatusCode::BAD_REQUEST, "Invalid gzip request body"),
            Self::Wire(_) => (StatusCode::BAD_REQUEST, "Invalid Git protocol-v2 request"),
            Self::Service(crate::Error::Maintenance(_) | crate::Error::Worker(_))
            | Self::Service(crate::Error::Remote(crab_remote_git::Error::RepositoryIndexing {
                ..
            }))
            | Self::Remote(crab_remote_git::Error::RepositoryIndexing { .. }) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Repository indexing could not finish; retry or check server logs",
            ),
            Self::Coordination(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Git transfer admission is unavailable; retry or check storage coordination",
            ),
            Self::Read(crab_read::ReadError::UnauthorizedObject) => (
                StatusCode::FORBIDDEN,
                "Requested object is not reachable from this repository's refs",
            ),
            _ => (
                StatusCode::BAD_GATEWAY,
                "Repository data could not be read; check storage and indexing",
            ),
        };
        (
            status,
            [("content-type", "text/plain; charset=utf-8")],
            message,
        )
            .into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Discovery {
    service: String,
}

fn require_v2(headers: &HeaderMap) -> Result<(), GitError> {
    if headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
        != Some("version=2")
    {
        return Err(GitError::Request(
            "This server requires Git protocol v2; use git -c protocol.version=2",
        ));
    }
    Ok(())
}

pub(crate) async fn advertise(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<Discovery>,
    headers: HeaderMap,
) -> Result<Response, GitError> {
    let name = name
        .strip_suffix(".git")
        .ok_or(GitError::NotFound)?
        .to_owned();
    if query.service == "git-receive-pack" {
        return crate::git::receive::advertise(&server, &principal, &owner, &name)
            .await
            .map_err(|error| GitError::Receive(Box::new(error)));
    }
    if !server
        .repositories
        .get(&(owner, name))
        .is_some_and(|entry| principal.can_read(entry.id))
    {
        return Err(GitError::NotFound);
    }
    advertise_read(&server, query, &headers).await
}

pub(crate) async fn advertise_read(
    server: &Server,
    query: Discovery,
    headers: &HeaderMap,
) -> Result<Response, GitError> {
    require_v2(headers)?;
    if query.service != "git-upload-pack" {
        return Err(GitError::Request("Unsupported Git service"));
    }
    let cancel = server.cancellation.child_token();
    let mut bytes = Vec::new();
    for line in [
        "version 2\n",
        "agent=crab-http\n",
        "ls-refs=unborn\n",
        "fetch=shallow filter wait-for-done\n",
    ] {
        wire::write_packet(&mut bytes, line.as_bytes(), None, &cancel).await?;
    }
    wire::write_flush(&mut bytes, &cancel).await?;
    Ok((
        [(
            "content-type",
            "application/x-git-upload-pack-advertisement",
        )],
        bytes,
    )
        .into_response())
}

pub(crate) async fn upload_pack(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, GitError> {
    let name = name
        .strip_suffix(".git")
        .ok_or(GitError::NotFound)?
        .to_owned();
    let entry = server
        .repositories
        .get(&(owner, name))
        .filter(|entry| principal.can_read(entry.id))
        .ok_or(GitError::NotFound)?;
    upload_pack_read(server, entry, headers, request, None).await
}

async fn acquire_discovery(
    server: &Server,
) -> Result<tokio::sync::SemaphorePermit<'_>, crate::transfer_admission::Error> {
    use crate::transfer_admission::{Error, INTERACTIVE_WAIT};
    // A burst of clones can fill discovery before any pack is requested.
    // Queue before buffering the body, keeping the same bound on active parsers.
    tokio::select! {
        biased;
        () = server.cancellation.cancelled() => Err(Error::Cancelled),
        permit = tokio::time::timeout(INTERACTIVE_WAIT, server.git_discovery.acquire()) => {
            permit.map_err(|_| Error::Busy)?.map_err(|_| Error::Cancelled)
        }
    }
}

// A retention root keeps objects live for a captured run. It must never
// grant normal Git clients access to an otherwise unreachable commit.
pub(crate) const ACTIONS_EVENTS: &str = "refs/crab/actions/events";
// The commit that an event or a request runs, and the tip that an update of a
// branch replaced.
pub(crate) const ACTIONS_SOURCE: &str = "source";
pub(crate) const ACTIONS_PREVIOUS: &str = "before";

pub(crate) fn actions_root(event: uuid::Uuid, kind: &str) -> String {
    format!("{ACTIONS_EVENTS}/{event}/{kind}")
}

pub(crate) fn actions_event_ref(name: &str) -> bool {
    name.strip_prefix(ACTIONS_EVENTS)
        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
}

fn advertised_refs(refs: &RepositoryRefs) -> impl Iterator<Item = &crab_remote_git::RepositoryRef> {
    refs.entries
        .iter()
        .filter(|entry| !actions_event_ref(&entry.name))
}

pub(crate) async fn upload_pack_read(
    server: Arc<Server>,
    entry: Arc<crate::repository::Repository>,
    headers: HeaderMap,
    request: Request,
    scope: Option<(String, gix_hash::ObjectId)>,
) -> Result<Response, GitError> {
    if headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        != Some("application/x-git-upload-pack-request")
    {
        return Err(GitError::Request(
            "Expected application/x-git-upload-pack-request",
        ));
    }
    let cancel = server.cancellation.child_token();
    let guard = cancel.clone().drop_guard();
    // Bound body buffering and decompression even before the command is known.
    // Only fetch needs a deployment-wide transfer lease.
    let discovery = acquire_discovery(&server).await?;
    let pinned_import = server
        .git_import
        .as_ref()
        .and_then(|context| context.authorizes_git(&request))
        .and_then(|grant| match grant {
            crate::git_import::InternalGit::Fetch(grant) => Some(grant.capture()),
            crate::git_import::InternalGit::Receive(_) => None,
        });
    let body = tokio::select! {
        () = cancel.cancelled() => return Err(wire::WireError::Cancelled.into()),
        result = tokio::time::timeout(Duration::from_secs(30), Bytes::from_request(request, &server)) => {
            result.map_err(|_| GitError::BodyTimeout)??
        }
    };
    let body = decode_body(&headers, body).await?;
    // remote-curl probes authorization before a chunked POST, omitting Git-Protocol.
    // Authenticate and check membership above, then acknowledge without opening storage.
    if body.as_ref() == b"0000" {
        return Ok((
            [("content-type", "application/x-git-upload-pack-result")],
            "",
        )
            .into_response());
    }
    require_v2(&headers)?;
    let mut input = body.as_ref();
    let request = wire::read_command_request(&mut input, &cancel)
        .await?
        .ok_or(GitError::Request("Expected one Git command"))?;
    if !input.is_empty() {
        return Err(GitError::Request(
            "Only one command is allowed per HTTP request",
        ));
    }
    drop(body);
    let scoped = |refs: &RepositoryRefs| -> Result<Option<RepositoryRefs>, GitError> {
        let Some((name, target)) = &scope else {
            return Ok(None);
        };
        let reference = refs
            .find(name)
            .filter(|reference| reference.target == *target && !actions_event_ref(&reference.name))
            .ok_or(GitError::NotFound)?;
        Ok(Some(RepositoryRefs {
            entries: vec![reference.clone()],
            ..RepositoryRefs::default()
        }))
    };
    let mut response = Vec::new();
    match request.command.as_str() {
        "ls-refs" => {
            let request = wire::parse_ls_refs(&request.args)?;
            // Imports must advertise the exact capture the eventual fetch will use.
            let current;
            let refs = match &pinned_import {
                Some((_, repository)) => repository.refs(),
                None => {
                    current = entry.advertised_refs().await?;
                    &current
                }
            };
            let scoped_refs = scoped(refs)?;
            write_refs(
                &mut response,
                scoped_refs.as_ref().unwrap_or(refs),
                &request,
                &cancel,
            )
            .await?;
            Ok((
                [("content-type", "application/x-git-upload-pack-result")],
                response,
            )
                .into_response())
        }
        "fetch" => {
            let request = wire::parse_fetch(&request.args)?;
            drop(discovery);
            let permit = server.acquire_git_transfer(&cancel).await?;
            let (view, repository) = match pinned_import {
                Some(capture) => capture,
                None => {
                    entry
                        .open_capsule_read_repository(
                            &server,
                            upload_pack_repository_options()?,
                            &cancel,
                        )
                        .await?
                }
            };
            let classify_billing_payload = server.billing.is_some() && scope.is_none();
            let scoped_refs = scoped(repository.refs())?;
            let advertised = scoped_refs.as_ref().unwrap_or_else(|| repository.refs());
            if let Some(scoped_refs) = &scoped_refs
                && request
                    .deepen_not
                    .iter()
                    .any(|name| scoped_refs.find(name).is_none())
            {
                return Err(crab_read::ReadError::UnauthorizedObject.into());
            }
            let visibility = view.git_visibility_index().await?;
            let refs = advertised_refs(advertised)
                .map(|reference| reference.name.clone())
                .collect::<Vec<_>>();
            // A negotiation-only push has no wants to plan. Use the same
            // scoped snapshot as fetch, never physical pack membership.
            if request.wants.is_empty() {
                let common = request.visible_haves(&visibility, &refs);
                wire::write_acknowledgments(&mut response, &common, &cancel).await?;
                return Ok((
                    [("content-type", "application/x-git-upload-pack-result")],
                    response,
                )
                    .into_response());
            }
            let semantic = UploadPackRequest {
                wants: request.wants.clone(),
                haves: request.haves.clone(),
                shallow: request.shallow.clone(),
                deepen: request.deepen,
                deepen_since: request.deepen_since,
                deepen_not: request.deepen_not.clone(),
                deepen_relative: request.deepen_relative,
                include_tags: request.include_tags,
                filter: request.filter.clone(),
            };
            let source = match native_fetch(&repository, &visibility, &refs, &semantic, &cancel)
                .await?
            {
                Some(selection) => FetchSource::Native(selection),
                None => FetchSource::Planned(
                    plan_upload_pack(&repository, &visibility, &refs, &semantic, &cancel).await?,
                ),
            };
            if !request.done {
                if request.wait_for_done || source.common_haves().is_empty() {
                    wire::write_acknowledgments(&mut response, source.common_haves(), &cancel)
                        .await?;
                    return Ok((
                        [("content-type", "application/x-git-upload-pack-result")],
                        response,
                    )
                        .into_response());
                }
                wire::write_packet(&mut response, b"acknowledgments\n", None, &cancel).await?;
                for oid in source.common_haves() {
                    wire::write_packet(
                        &mut response,
                        format!("ACK {oid}\n").as_bytes(),
                        None,
                        &cancel,
                    )
                    .await?;
                }
                wire::write_packet(&mut response, b"ready\n", None, &cancel).await?;
                wire::write_delimiter(&mut response, &cancel).await?;
            }
            if let FetchSource::Planned(plan) = &source
                && (!plan.shallow.is_empty() || !plan.unshallow.is_empty())
            {
                wire::write_packet(&mut response, b"shallow-info\n", None, &cancel).await?;
                for (name, oids) in [("shallow", &plan.shallow), ("unshallow", &plan.unshallow)] {
                    for oid in oids {
                        wire::write_packet(
                            &mut response,
                            format!("{name} {oid}\n").as_bytes(),
                            None,
                            &cancel,
                        )
                        .await?;
                    }
                }
                wire::write_delimiter(&mut response, &cancel).await?;
            }
            // Git derives a native response's boundary while generating it, so
            // its shallow-info and packfile lines follow generation.
            let planned = matches!(source, FetchSource::Planned(_));
            if planned {
                wire::write_packet(&mut response, b"packfile\n", None, &cancel).await?;
            }
            let (mut writer, reader) = tokio::io::duplex(128 * 1024);
            let transfer_cancel = cancel.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let mut packfile_started = planned;
                let result = async {
                    wire::write_all_cancellable(&mut writer, &response, &transfer_cancel).await?;
                    let pack = match &source {
                        FetchSource::Planned(plan) => {
                            let bases = if request.thin_pack {
                                plan.common_haves.as_slice()
                            } else {
                                &[]
                            };
                            repository
                                .generate_pack_with_bases(&plan.object_ids, bases, &transfer_cancel)
                                .await?
                        }
                        FetchSource::Native(selection) => {
                            let pack = repository
                                .generate_native_fetch_pack(selection, &transfer_cancel)
                                .await?;
                            let mut lines = Vec::new();
                            if !pack.shallow_boundary().is_empty() {
                                wire::write_packet(
                                    &mut lines,
                                    b"shallow-info\n",
                                    None,
                                    &transfer_cancel,
                                )
                                .await?;
                                for oid in pack.shallow_boundary() {
                                    wire::write_packet(
                                        &mut lines,
                                        format!("shallow {oid}\n").as_bytes(),
                                        None,
                                        &transfer_cancel,
                                    )
                                    .await?;
                                }
                                wire::write_delimiter(&mut lines, &transfer_cancel).await?;
                            }
                            wire::write_packet(&mut lines, b"packfile\n", None, &transfer_cancel)
                                .await?;
                            wire::write_all_cancellable(&mut writer, &lines, &transfer_cancel)
                                .await?;
                            packfile_started = true;
                            pack
                        }
                    };
                    pack.write_sideband(&mut writer, &transfer_cancel).await?;
                    wire::write_flush(&mut writer, &transfer_cancel).await?;
                    Ok::<(), GitError>(())
                }
                .await;
                if result.is_err() && !transfer_cancel.is_cancelled() {
                    // The failure sideband belongs to the packfile section.
                    if !packfile_started {
                        let _ =
                            wire::write_packet(&mut writer, b"packfile\n", None, &transfer_cancel)
                                .await;
                    }
                    let _ = wire::write_packet(
                        &mut writer,
                        b"Repository transfer failed; retry or check storage/index health\n",
                        Some(3),
                        &transfer_cancel,
                    )
                    .await;
                    let _ = wire::write_flush(&mut writer, &transfer_cancel).await;
                }
            });
            // Dropping the HTTP body cancels pack production, including while it is awaiting storage.
            let stream = futures_util::stream::unfold(
                (ReaderStream::new(reader), guard),
                |(mut stream, guard)| async move {
                    stream.next().await.map(|chunk| (chunk, (stream, guard)))
                },
            );
            let mut response = (
                [("content-type", "application/x-git-upload-pack-result")],
                Body::from_stream(stream),
            )
                .into_response();
            if classify_billing_payload {
                response.headers_mut().insert(
                    crate::billing::delivery::GIT_PACK_RESPONSE,
                    axum::http::HeaderValue::from_static("1"),
                );
            }
            Ok(response)
        }
        _ => Err(GitError::Request("Unsupported Git protocol-v2 command")),
    }
}

/// How a fetch response's pack is produced.
enum FetchSource {
    Planned(PackPlan),
    /// Git negotiates the response over local pinned packs.
    Native(crab_git::repack::NativeFetch),
}

impl FetchSource {
    fn common_haves(&self) -> &[gix_hash::ObjectId] {
        match self {
            Self::Planned(plan) => &plan.common_haves,
            Self::Native(selection) => &selection.common_haves,
        }
    }
}

async fn decode_body(headers: &HeaderMap, body: Bytes) -> Result<Bytes, GitError> {
    let mut encodings = headers.get_all("content-encoding").iter();
    let Some(encoding) = encodings.next() else {
        return Ok(body);
    };
    if encodings.next().is_some() {
        return Err(GitError::Encoding);
    }
    let encoding = encoding.to_str().map_err(|_| GitError::Encoding)?.trim();
    if encoding.eq_ignore_ascii_case("identity") {
        return Ok(body);
    }
    if !encoding.eq_ignore_ascii_case("gzip") {
        return Err(GitError::Encoding);
    }
    // Limit decoded bytes as well as transport bytes; gzip never expands on a Tokio worker.
    tokio::task::spawn_blocking(move || {
        let mut decoded = Vec::new();
        flate2::read::MultiGzDecoder::new(body.as_ref())
            .take(MAX_BODY_BYTES as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(GitError::Compression)?;
        if decoded.len() > MAX_BODY_BYTES {
            return Err(GitError::BodyTooLarge);
        }
        Ok(Bytes::from(decoded))
    })
    .await?
}

async fn write_refs<W: AsyncWrite + Unpin>(
    writer: &mut W,
    refs: &RepositoryRefs,
    request: &wire::LsRefsRequest,
    cancel: &CancellationToken,
) -> Result<(), GitError> {
    let matches = |name: &str| {
        request.prefixes.is_empty()
            || request
                .prefixes
                .iter()
                .any(|prefix| name.starts_with(prefix))
    };
    if let Some(head) = &refs.head {
        if matches("HEAD") && !actions_event_ref(&head.name) {
            let suffix = if request.symrefs {
                format!(" symref-target:{}", head.name)
            } else {
                String::new()
            };
            wire::write_packet(
                writer,
                format!("{} HEAD{suffix}\n", head.target).as_bytes(),
                None,
                cancel,
            )
            .await?;
        }
    } else if request.unborn
        && matches("HEAD")
        && let Some(target) = &refs.unborn_head
        && !actions_event_ref(target)
    {
        wire::write_packet(
            writer,
            format!("unborn HEAD symref-target:{target}\n").as_bytes(),
            None,
            cancel,
        )
        .await?;
    }
    for reference in advertised_refs(refs) {
        if matches(&reference.name) {
            let suffix = if request.peel {
                reference
                    .peeled
                    .map(|oid| format!(" peeled:{oid}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            wire::write_packet(
                writer,
                format!("{} {}{suffix}\n", reference.target, reference.name).as_bytes(),
                None,
                cancel,
            )
            .await?;
        }
    }
    wire::write_flush(writer, cancel).await?;
    Ok(())
}

/// The smart HTTP tail of a Git transport path: everything after the
/// repository address at the native `/git/{owner}/{name}.git/` prefix or at
/// GitHub's `/{owner}/{name}.git/` layout, which GitHub clients build from a
/// host and an `owner/name` pair.
pub(crate) fn transport_tail(path: &str) -> Option<&str> {
    // Every native path stays a Git request, even when malformed, so it keeps
    // the Git credential challenge instead of reaching browser routes.
    if let Some(rest) = path.strip_prefix("/git/") {
        return Some(rest.splitn(3, '/').nth(2).unwrap_or(""));
    }
    let mut segments = path.strip_prefix('/')?.splitn(3, '/');
    let (owner, name, tail) = (segments.next()?, segments.next()?, segments.next()?);
    let smart = matches!(tail, "info/refs" | "git-upload-pack" | "git-receive-pack")
        || tail.starts_with("info/lfs/");
    // Reserved owners name server routes, so the alias never shadows them.
    (smart
        && !owner.is_empty()
        && !crate::config::reserved_owner(owner)
        && name
            .strip_suffix(".git")
            .is_some_and(|repository| !repository.is_empty()))
    .then_some(tail)
}

pub(crate) fn routes() -> axum::Router<Arc<Server>> {
    use axum::routing::{get, post};

    let mut router = axum::Router::new();
    // One handler set serves both layouts; the boundary admits either form.
    for prefix in ["/git", ""] {
        router = router
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/crab-xet"),
                post(lfs::xet::begin),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/crab-xet/{{session}}"),
                post(lfs::xet::complete).put(lfs::xet::append),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/objects/batch"),
                post(lfs::batch).layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/objects/{{oid}}"),
                get(lfs::download).put(lfs::upload),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/locks"),
                get(lfs::list_locks)
                    .post(lfs::create_lock)
                    .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/locks/verify"),
                post(lfs::verify_locks).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/lfs/locks/{{id}}/unlock"),
                post(lfs::unlock_lock).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/info/refs"),
                get(advertise),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/git-receive-pack"),
                post(receive::receive),
            )
            .route(
                &format!("{prefix}/{{owner}}/{{name}}/git-upload-pack"),
                post(upload_pack).layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES)),
            );
    }
    router
}

#[cfg(test)]
mod shallow_fetch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gzip(body: &[u8]) -> Bytes {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(body).unwrap();
        encoder.finish().unwrap().into()
    }

    #[tokio::test]
    async fn gzip_requests_preserve_framing_and_reject_corruption_and_expansion() {
        let headers =
            HeaderMap::from_iter([("content-encoding".parse().unwrap(), "gzip".parse().unwrap())]);
        let request = b"0014command=ls-refs\n00010000";
        let body = decode_body(&headers, gzip(request)).await.unwrap();
        let parsed = wire::read_command_request(&mut body.as_ref(), &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(parsed.command, "ls-refs");

        let mut corrupt = gzip(request).to_vec();
        let trailer = corrupt.len() - 8;
        corrupt[trailer] ^= 1;
        for (body, status) in [
            (Bytes::from(corrupt), StatusCode::BAD_REQUEST),
            (Bytes::from_static(b"not gzip"), StatusCode::BAD_REQUEST),
            (
                gzip(&vec![b'x'; MAX_BODY_BYTES + 1]),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ] {
            assert_eq!(
                decode_body(&headers, body)
                    .await
                    .unwrap_err()
                    .into_response()
                    .status(),
                status
            );
        }
    }

    #[tokio::test]
    async fn unsupported_or_stacked_content_encodings_are_rejected() {
        for encoding in ["br", "gzip, identity", ""] {
            let headers = HeaderMap::from_iter([(
                "content-encoding".parse().unwrap(),
                encoding.parse().unwrap(),
            )]);
            assert!(matches!(
                decode_body(&headers, Bytes::new()).await,
                Err(GitError::Encoding)
            ));
        }
        let mut headers = HeaderMap::new();
        headers.append("content-encoding", "gzip".parse().unwrap());
        headers.append("content-encoding", "identity".parse().unwrap());
        assert!(matches!(
            decode_body(&headers, Bytes::new()).await,
            Err(GitError::Encoding)
        ));
    }

    #[tokio::test]
    async fn retention_roots_are_neither_advertised_nor_fetch_roots() {
        let hidden = "refs/crab/actions/events/attempt/source";
        let sibling = "refs/crab/actions/events-other";
        let target =
            gix_hash::ObjectId::from_hex(b"0123456789012345678901234567890123456789").unwrap();
        let refs = RepositoryRefs {
            head: Some(crab_remote_git::HeadReference {
                name: hidden.into(),
                target,
            }),
            entries: [sibling, hidden]
                .map(|name| crab_remote_git::RepositoryRef {
                    name: name.into(),
                    target,
                    peeled: None,
                })
                .into(),
            ..RepositoryRefs::default()
        };
        assert_eq!(
            advertised_refs(&refs)
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            [sibling]
        );
        let mut request = wire::LsRefsRequest {
            symrefs: true,
            ..Default::default()
        };
        for prefix in ["", hidden] {
            request.prefixes = vec![prefix.to_owned()];
            let mut bytes = Vec::new();
            write_refs(&mut bytes, &refs, &request, &CancellationToken::new())
                .await
                .unwrap();
            let listing = String::from_utf8(bytes).unwrap();
            assert!(!listing.contains(hidden));
            assert!(!listing.contains("HEAD"));
            assert_eq!(listing.contains(sibling), prefix.is_empty());
        }
    }

    #[tokio::test]
    async fn http_ref_listing_ends_at_flush_without_helper_response_end() {
        let mut response = Vec::new();
        write_refs(
            &mut response,
            &RepositoryRefs::default(),
            &wire::LsRefsRequest::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(response, b"0000");
    }
}
