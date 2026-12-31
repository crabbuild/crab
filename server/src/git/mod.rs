mod assembly;
pub(crate) mod clones;
#[cfg(feature = "git-assembly-qualification")]
pub(crate) mod dispatch;
mod keepalive;
pub(crate) mod objects;
pub(crate) mod replies;
#[cfg(feature = "git-assembly-qualification")]
mod retention;
#[cfg(feature = "git-assembly-qualification")]
mod snapshot;
mod stall_limit;
pub(crate) mod templates;

pub(crate) mod go_import;
pub(crate) mod lfs;
pub(crate) mod receive;

use std::{io::Read, sync::Arc, time::Duration};

use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::BytesMut;
use crab_metadata::capsule_protocol::VisibilityReconciliation;
use crab_read::{
    FetchNegotiation, FetchSelection, UploadPackRequest, capsule_protocol::CapsuleRepositoryView,
    native_fetch, plan_upload_pack, upload_pack_repository_options, upload_pack_wire as wire,
};
use crab_remote_git::{GeneratedPack, GrowingPack, RemoteGitRepository, RepositoryRefs};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use tokio::{
    io::AsyncWrite,
    sync::{Semaphore, SemaphorePermit, oneshot},
};
use tokio_util::{
    io::ReaderStream,
    sync::{CancellationToken, DropGuard},
};

use crate::{
    auth::Principal,
    local_disk::LocalStaging,
    metrics::{FetchMetrics, FetchPhase},
    server::{
        Server,
        http::owner::{self, Admission},
    },
};
use stall_limit::{LEAST, StallLimit, give_way};

// HTTP response EOF delimits commands: Git's remote-curl rejects an on-wire 0002.
// The stdio helper separately emits response-end packets for stateless-connect.

pub(crate) const MAX_BODY_BYTES: usize = wire::MAX_REQUEST_BYTES + 4 * 65_536;
/// Largest request body that may arrive without a slot. Few are larger.
const SMALL_BODY_BYTES: usize = 64 * 1024;
/// How long a client may wait for a pack before its reply starts.
const SILENCE: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub(crate) enum GitError {
    #[error("Git receive failed")]
    Receive(#[source] Box<crate::git::receive::ReceiveError>),
    #[error("{0}")]
    Request(&'static str),
    #[error("repository not found")]
    NotFound,
    #[cfg(feature = "git-assembly-qualification")]
    #[error("Git delivery authorization failed")]
    Delivery(#[source] Box<crate::app::Error>),
    #[error("Git transport is busy")]
    Busy,
    #[error("Git transport was cancelled")]
    Cancelled,
    #[error("Git request body exceeded its deadline")]
    BodyTimeout,
    #[error("Git request body could not be read")]
    Body(#[source] axum::Error),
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
    #[error("the pack for several identical fetches failed")]
    Shared(#[source] Arc<GitError>),
    #[error("a slow download gave its disk space to another one")]
    GaveWay,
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
            // A server that stops drops requests that are fine, so clients may repeat them.
            Self::Cancelled | Self::Wire(wire::WireError::Cancelled) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Git transfer was cancelled",
            ),
            Self::BodyTimeout => (StatusCode::REQUEST_TIMEOUT, "Git request body timed out"),
            Self::Body(_) => (
                StatusCode::BAD_REQUEST,
                "Git request body could not be read",
            ),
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
            Self::Service(crate::Error::RepositoryOwner(_)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The latest pushes are being recovered; retry shortly",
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
        "fetch=shallow filter wait-for-done sideband-all\n",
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

/// Wait for one of `slots`, since a burst of clones can fill them all.
async fn acquire_slot<'a>(
    server: &Server,
    slots: &'a Semaphore,
) -> Result<SemaphorePermit<'a>, crate::transfer_admission::Error> {
    use crate::transfer_admission::{Error, GIT_WAIT};
    tokio::select! {
        biased;
        () = server.cancellation.cancelled() => Err(Error::Cancelled),
        permit = tokio::time::timeout(GIT_WAIT, slots.acquire()) => {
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

// Ordinary pushes already reject this entire parent. Merge candidates
// use decimal PR numbers, so no existing user or candidate ref can collide.
pub(crate) const AGENT_SESSIONS: &str = "refs/crab/merge-queue/agent-sessions";
pub(crate) const PRIVATE_ROOTS: &[&str] = &[ACTIONS_EVENTS, AGENT_SESSIONS];

pub(crate) fn agent_root(session: uuid::Uuid) -> String {
    format!("{AGENT_SESSIONS}/{session}/source")
}

pub(crate) fn retention_ref(name: &str) -> bool {
    PRIVATE_ROOTS.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
    })
}

pub(crate) fn actions_event_ref(name: &str) -> bool {
    name.strip_prefix(ACTIONS_EVENTS)
        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
}

fn advertised_refs(refs: &RepositoryRefs) -> impl Iterator<Item = &crab_remote_git::RepositoryRef> {
    refs.entries
        .iter()
        .filter(|entry| !retention_ref(&entry.name))
}

/// Read a request body, and hold a slot for a large one until the caller drops it.
///
/// Anyone who can read a repository can open a request and send nothing. Such a client
/// must not keep others from listing refs, so a request takes its discovery slot only
/// after its body arrived. The slots for large bodies bound their memory until then.
async fn read_body(
    server: &Server,
    body: Body,
) -> Result<(Bytes, Option<SemaphorePermit<'_>>), GitError> {
    let mut chunks = body.into_data_stream();
    let mut received = BytesMut::new();
    let mut slot = None;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(GitError::Body)?;
        let size = received.len() + chunk.len();
        if size > MAX_BODY_BYTES {
            return Err(GitError::BodyTooLarge);
        }
        if size > SMALL_BODY_BYTES && slot.is_none() {
            slot = Some(acquire_slot(server, &server.git_bodies).await?);
        }
        received.extend_from_slice(&chunk);
    }
    Ok((received.freeze(), slot))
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
    #[cfg(feature = "git-assembly-qualification")]
    let principal = request.extensions().get::<Principal>().cloned();
    let epoch = request
        .extensions()
        .get::<Arc<Admission>>()
        .and_then(|owner| owner.epoch_for(entry.id));
    // Names the reply that a peer already has for its client.
    let known = headers.get(replies::TAG).cloned();
    let forwarded = owner::is_forwarded(&request);
    let known = known.filter(|_| forwarded);
    let pinned_import = server
        .git_import
        .as_ref()
        .and_then(|context| context.authorizes_git(&request))
        .and_then(|grant| match grant {
            crate::git_import::InternalGit::Fetch(grant) => Some(grant.capture()),
            crate::git_import::InternalGit::Receive(_) => None,
        });
    let body = read_body(&server, request.into_body());
    let (body, slot) = tokio::select! {
        () = cancel.cancelled() => return Err(wire::WireError::Cancelled.into()),
        result = tokio::time::timeout(Duration::from_secs(30), body) => {
            result.map_err(|_| GitError::BodyTimeout)??
        }
    };
    // Bound decompression and parsing before the command is known. Only a fetch
    // needs a transfer slot.
    let discovery = acquire_slot(&server, &server.git_discovery).await?;
    drop(slot);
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
    let mut request = wire::read_command_request(&mut input, &cancel)
        .await?
        .ok_or(GitError::Request("Expected one Git command"))?;
    if !input.is_empty() {
        return Err(GitError::Request(
            "Only one command is allowed per HTTP request",
        ));
    }
    drop(body);
    if pinned_import.is_none()
        && let Some(epoch) = epoch
    {
        entry.push_log.read(&server, &entry, epoch);
    }
    match request.command.as_str() {
        "ls-refs" => {
            let request = wire::parse_ls_refs(&request.args)?;
            // Imports must advertise the exact capture the eventual fetch will use.
            let current;
            let refs = match &pinned_import {
                Some((_, repository)) => repository.refs(),
                None => {
                    current = entry.advertised_refs(&server).await?;
                    &current
                }
            };
            let scoped_refs = scoped(scope.as_ref(), refs)?;
            let mut response = Vec::new();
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
            // The shared parser also serves transports that do not offer this feature.
            let arguments = request.args.len();
            request.args.retain(|argument| argument != "sideband-all");
            let band = (request.args.len() < arguments).then_some(1);
            let request = wire::parse_fetch(&request.args)?;
            drop(discovery);
            let headers = pack_headers(&server, scope.is_some());
            let access = if pinned_import.is_some() {
                assembly::Access::Import
            } else if scope.is_some() {
                assembly::Access::Scoped
            } else if let Some(epoch) = epoch {
                assembly::Access::Owner {
                    repository: entry.id,
                    epoch,
                }
            } else {
                assembly::Access::NoOwner
            };
            let route = FetchRoute {
                access,
                forwarded,
                #[cfg(feature = "git-assembly-qualification")]
                principal,
            };
            let work = fetch(
                server,
                entry,
                request,
                band,
                pinned_import,
                scope,
                guard,
                route,
            );
            let work = async { work.await.unwrap_or_else(IntoResponse::into_response) };
            let waiting = std::future::ready(band.is_some());
            let reply = keepalive::reply(work, waiting, keepalive::PROGRESS, headers).await;
            Ok(replies::confirm(reply, known.as_ref()))
        }
        _ => Err(GitError::Request("Unsupported Git protocol-v2 command")),
    }
}

struct FetchRoute {
    #[cfg(feature = "git-assembly-qualification")]
    principal: Option<Principal>,
    access: assembly::Access,
    forwarded: bool,
}

/// Plan one fetch and send its pack. A `band` multiplexes the whole reply.
async fn fetch(
    server: Arc<Server>,
    entry: Arc<crate::repository::Repository>,
    request: wire::FetchRequest,
    band: Option<u8>,
    pinned_import: Option<(Arc<CapsuleRepositoryView>, RemoteGitRepository)>,
    scope: Option<(String, gix_hash::ObjectId)>,
    guard: DropGuard,
    route: FetchRoute,
) -> Result<Response, GitError> {
    let FetchRoute {
        access,
        forwarded,
        #[cfg(feature = "git-assembly-qualification")]
        principal,
    } = route;
    let cancel = guard.disarm();
    let guard = cancel.clone().drop_guard();
    let mut response = Vec::new();
    let mut permit = Some(server.acquire_git_transfer(&cancel).await?);
    let metrics = server.metrics.fetch(forwarded);
    let opening = metrics.start(FetchPhase::Open);
    let (view, repository) = match pinned_import {
        Some(capture) => capture,
        None => {
            // A scope names the only commit that its request may see.
            let wants = if scope.is_none() {
                &*request.wants
            } else {
                &[]
            };
            let options = upload_pack_repository_options()?;
            let options = options.without_ref_namespace(ACTIONS_EVENTS);
            entry
                .open_listed_repository(&server, wants, options, &cancel)
                .await?
        }
    };
    let mut headers = pack_headers(&server, scope.is_some());
    let scoped_refs = scoped(scope.as_ref(), repository.refs())?;
    let advertised = scoped_refs.as_ref().unwrap_or_else(|| repository.refs());
    if let Some(scoped_refs) = &scoped_refs
        && request
            .deepen_not
            .iter()
            .any(|name| scoped_refs.find(name).is_none())
    {
        return Err(crab_read::ReadError::UnauthorizedObject.into());
    }
    // A scoped grant or pinned import cannot borrow another client's plan.
    // Its owner still performs the same negotiation and streams its own pack.
    let sharing = match access {
        assembly::Access::Scoped | assembly::Access::Import => None,
        assembly::Access::Owner { .. } | assembly::Access::NoOwner => Some(server.as_ref()),
    };
    #[cfg(feature = "git-assembly-qualification")]
    let binding = match access {
        assembly::Access::Owner {
            repository: id,
            epoch,
        } if request.haves.is_empty()
            && principal.is_some()
            && repository.identity().placement() == entry.identity
            && repository.matches_store_layout(&entry.layout) =>
        {
            view.git_capture_digest().map(|capture| assembly::Binding {
                repository: id,
                epoch,
                capture,
                placement: entry.identity.placement_generation(),
            })
        }
        _ => None,
    };
    #[cfg(feature = "git-assembly-qualification")]
    let qualify = binding.is_some();
    #[cfg(not(feature = "git-assembly-qualification"))]
    let qualify = false;
    let mut clone = match sharing {
        Some(server) => {
            join_clones(
                server,
                &view,
                &repository,
                advertised,
                &request,
                &cancel,
                #[cfg(feature = "git-assembly-qualification")]
                binding,
            )
            .await?
        }
        None => None,
    };
    drop(opening);
    let is_follower = clone.as_ref().is_some_and(|clone| !clone.is_first);
    if is_follower {
        // Waiting for another client's pack uses nothing up.
        permit = None;
    }
    let (mut common, mut update) = (Vec::new(), None);
    let selection = match &clone {
        // This reply is multiplexed throughout, so it can carry empty packets while its
        // client waits for others.
        Some(_) if band.is_some() => None,
        Some(clone) if clone.is_built_within(SILENCE, metrics).await => None,
        // Any other reply can carry them once it names the boundary of its pack.
        _ => {
            let _slot = match &permit {
                Some(_) => None,
                None => Some(server.acquire_git_transfer(&cancel).await?),
            };
            match select(
                sharing,
                &view,
                &repository,
                advertised,
                &request,
                &cancel,
                metrics,
            )
            .await?
            {
                Reply::Pack {
                    haves,
                    joined,
                    selection,
                } => {
                    (common, update) = (haves, joined);
                    selection
                }
                Reply::Acknowledgments(common) => {
                    wire::write_acknowledgments(&mut response, &common, band, &cancel).await?;
                    return Ok((
                        [("content-type", "application/x-git-upload-pack-result")],
                        response,
                    )
                        .into_response());
                }
            }
        }
    };
    if update.as_ref().is_some_and(|update| !update.is_first) {
        permit = None;
    }
    if !request.done && !common.is_empty() {
        wire::write_packet(&mut response, b"acknowledgments\n", band, &cancel).await?;
        for oid in &common {
            wire::write_packet(
                &mut response,
                format!("ACK {oid}\n").as_bytes(),
                band,
                &cancel,
            )
            .await?;
        }
        wire::write_packet(&mut response, b"ready\n", band, &cancel).await?;
        wire::write_delimiter(&mut response, &cancel).await?;
    }
    if let Some(FetchSelection::Planned(plan)) = &selection
        && (!plan.shallow.is_empty() || !plan.unshallow.is_empty())
    {
        wire::write_packet(&mut response, b"shallow-info\n", band, &cancel).await?;
        for (name, oids) in [("shallow", &plan.shallow), ("unshallow", &plan.unshallow)] {
            for oid in oids {
                wire::write_packet(
                    &mut response,
                    format!("{name} {oid}\n").as_bytes(),
                    band,
                    &cancel,
                )
                .await?;
            }
        }
        wire::write_delimiter(&mut response, &cancel).await?;
    }
    // The boundary of a native clone or a shared one is known once its pack is there,
    // so its shallow-info and packfile lines follow generation. An update has none.
    let planned = update.is_some() || matches!(selection, Some(FetchSelection::Planned(_)));
    if planned {
        wire::write_packet(&mut response, b"packfile\n", band, &cancel).await?;
    } else if selection.is_some() && is_follower {
        // This reply stays silent until its pack is there, so it must not wait for others.
        clone = None;
    }
    let shared = clone.or(update);
    let is_shared = shared.is_some();
    // Only the client whose own request builds the pack can read along. Others wait for
    // the finished one, because the next of them starts over if that client leaves.
    let (started, growing) = oneshot::channel();
    let build = {
        let (server, cancel) = (Arc::clone(&server), cancel.clone());
        #[cfg(feature = "git-assembly-qualification")]
        let entry = Arc::clone(&entry);
        async move {
            let metrics = server.metrics.fetch(forwarded);
            let build = async {
                // A finished pack uses only disk, which it holds itself. The next
                // transfer can start while a slow client downloads this one.
                let _permit = match permit {
                    Some(permit) => permit,
                    None => server.acquire_git_transfer(&cancel).await?,
                };
                let selection = match selection {
                    Some(selection) => selection,
                    None => {
                        let refs = scoped_refs.as_ref().unwrap_or_else(|| repository.refs());
                        plan(&view, &repository, refs, &request, &cancel, metrics).await?
                    }
                };
                // Only the future elected by the shared pack builds. A waiter can
                // take over after cancellation, even if it joined second.
                let class = access.classify(&request, &selection, view.has_pending_overlay());
                metrics.producer(class);
                let prepared = if class == crate::metrics::PackClass::Candidate
                    && (qualify
                        || tracing::enabled!(target: "crab_server::git::assembly", tracing::Level::DEBUG))
                {
                    let placement = repository.identity().placement_generation();
                    access
                        .preflight(&selection, placement, view.git_capture_digest(), forwarded)
                        .await
                } else {
                    None
                };
                let selection_bytes = prepared.as_ref().map(|plan| plan.bytes);
                let _generating = metrics.start(FetchPhase::Generate);
                #[cfg(feature = "git-assembly-qualification")]
                let retained = match prepared {
                    Some(job) if qualify => {
                        retention::execute(&server, &entry, access, &view, job, &cancel).await?
                    }
                    _ => None,
                };
                #[cfg(not(feature = "git-assembly-qualification"))]
                let retained = None;
                let pack = match retained {
                    Some(pack) => pack,
                    None => generate(&repository, &selection, &request, started, &cancel).await?,
                };
                tracing::debug!(target: "crab_server::git::assembly",
                    forwarded, objects = pack.object_count(), bytes = pack.size(), selection_bytes, "Git pack generated");
                Ok(pack)
            };
            match &shared {
                Some(shared) => shared.pack(&cancel, build, metrics).await,
                None => build.await,
            }
        }
    };
    let (whole, small) = oneshot::channel();
    let (complete, completed) = oneshot::channel::<()>();
    let (writer, reader) = tokio::io::duplex(128 * 1024);
    let mut writer = StallLimit::new(writer);
    tokio::spawn(async move {
        let mut packfile_started = planned;
        // The reply starts as a stream once this is gone.
        let mut whole = Some(whole);
        let result = async {
            tokio::pin!(build);
            let ready = {
                let ready = async {
                    tokio::select! {
                        biased;
                        pack = &mut build => pack.map(Ready::Finished),
                        Ok((pack, boundary)) = growing => Ok(Ready::Growing(pack, boundary)),
                    }
                };
                tokio::pin!(ready);
                match tokio::time::timeout(SILENCE, &mut ready).await {
                    Ok(ready) => ready?,
                    Err(_) => {
                        whole = None;
                        // A planned reply has opened its packfile section. Other replies can
                        // carry an empty packet only when they are multiplexed throughout.
                        let quiet = if planned {
                            Some(keepalive::DATA)
                        } else {
                            band.map(|_| keepalive::PROGRESS)
                        };
                        let opening = std::mem::take(&mut response);
                        keepalive::during(&mut writer, &opening, quiet, &cancel, ready).await??
                    }
                }
            };
            let _writing = server.metrics.fetch(forwarded).start(FetchPhase::Write);
            if !packfile_started {
                let boundary = match &ready {
                    Ready::Finished(pack) => pack.shallow_boundary(),
                    Ready::Growing(_, boundary) => boundary,
                };
                if !boundary.is_empty() {
                    wire::write_packet(&mut response, b"shallow-info\n", band, &cancel).await?;
                    for oid in boundary {
                        let line = format!("shallow {oid}\n");
                        wire::write_packet(&mut response, line.as_bytes(), band, &cancel).await?;
                    }
                    wire::write_delimiter(&mut response, &cancel).await?;
                }
                wire::write_packet(&mut response, b"packfile\n", band, &cancel).await?;
                packfile_started = true;
            }
            let reply = match (&whole, &ready) {
                (Some(_), Ready::Finished(pack)) => {
                    server.replies.whole(pack, &response, is_shared).await?
                }
                _ => None,
            };
            // Each waiter rechecks its own credential and repository grant,
            // including a cache hit, after the last potentially slow disk read.
            #[cfg(feature = "git-assembly-qualification")]
            if qualify && matches!(ready, Ready::Finished(_)) {
                let principal = principal.as_ref().ok_or(GitError::NotFound)?;
                let grant = crate::app::membership(&server, principal, &entry)
                    .await
                    .map_err(|error| match error {
                        crate::app::Error::NotFound => GitError::NotFound,
                        error => GitError::Delivery(Box::new(error)),
                    })?;
                if !grant.principal.can_read(entry.id) || !principal.is_admitted(&server).await {
                    return Err(GitError::NotFound);
                }
                retention::verify_owner(&server, &entry, access).await?;
            }
            if let (Some(whole), Some(reply)) = (whole.take(), reply) {
                let _ = whole.send(reply);
                return Ok(());
            }
            let head = std::mem::take(&mut response);
            let staging = &server.local_staging;
            match ready {
                Ready::Finished(pack) => {
                    wire::write_all_cancellable(&mut writer, &head, &cancel).await?;
                    let taken = writer.taken();
                    tokio::select! {
                        sent = pack.write_sideband(&mut writer, &cancel) => sent?,
                        // A small pack holds little that others could use.
                        () = give_way(taken, staging), if pack.size() >= LEAST => {
                            return Err(GitError::GaveWay);
                        }
                    }
                }
                Ready::Growing(pack, _) => {
                    send_growing(&mut writer, &head, pack, build, staging, &cancel).await?;
                }
            }
            wire::write_flush(&mut writer, &cancel).await?;
            Ok::<(), GitError>(())
        }
        .await;
        let sent = match result {
            Err(error) if !cancel.is_cancelled() => {
                tracing::warn!(error = ?error, "Git fetch ended without its complete pack");
                drop(whole);
                // Unless the whole reply is multiplexed, a failure sideband
                // belongs to the packfile section.
                if !packfile_started && band.is_none() {
                    let _ = wire::write_packet(&mut response, b"packfile\n", None, &cancel).await;
                }
                let message = transfer_failure(&error).as_bytes();
                let _ = wire::write_packet(&mut response, message, Some(3), &cancel).await;
                let _ = wire::write_flush(&mut response, &cancel).await;
                let sent = wire::write_all_cancellable(&mut writer, &response, &cancel).await;
                sent.map_err(GitError::from)
            }
            result => result,
        };
        if sent.is_ok() {
            let _ = complete.send(());
        }
    });
    if let Ok(reply) = small.await {
        if forwarded && let Some(tag) = reply.tag().await.map_err(GitError::Body)? {
            headers.insert(replies::TAG, tag);
        }
        return Ok((headers, Body::from(reply.body)).into_response());
    }
    // A server that stops leaves a reply without its end. The HTTP response must fail then,
    // or it would look complete.
    let end = stream::once(completed).filter_map(|end| async move {
        let cut_off = || std::io::Error::other("Git reply was cut off");
        end.is_err().then(|| Err(cut_off()))
    });
    let reply = ReaderStream::with_capacity(reader, 64 * 1024).chain(end);
    // Dropping the HTTP body cancels pack production, including while it is awaiting storage.
    let reply = reply.inspect(move |_| {
        let _ = &guard;
    });
    Ok((headers, Body::from_stream(reply)).into_response())
}

/// A pack that a reply can start with.
enum Ready {
    Finished(GeneratedPack),
    /// The rest of it is still written. Its shallow boundary comes with it.
    Growing(GrowingPack, Vec<gix_hash::ObjectId>),
}

/// Send `head` and then a pack while `build` writes the rest of it.
///
/// If the build fails, this sends the packets that it completed first, so that a message
/// can follow them. The build ends early if the client is gone.
async fn send_growing(
    writer: &mut StallLimit<impl AsyncWrite + Unpin>,
    head: &[u8],
    pack: GrowingPack,
    build: impl Future<Output = Result<GeneratedPack, GitError>>,
    staging: &LocalStaging,
    cancel: &CancellationToken,
) -> Result<(), GitError> {
    let taken = writer.taken();
    let built = CancellationToken::new();
    let build = async {
        let pack = build.await;
        built.cancel();
        Ok(pack)
    };
    let send = async {
        let is_slow = async {
            // Before, a client can wait for the build as well as the build for it.
            built.cancelled().await;
            give_way(taken, staging).await;
        };
        let sent = async {
            wire::write_all_cancellable(writer, head, cancel).await?;
            pack.write_sideband(writer, keepalive::INTERVAL, cancel)
                .await?;
            Ok(())
        };
        tokio::select! {
            sent = sent => sent,
            () = is_slow => Err(GitError::GaveWay),
        }
    };
    let (pack, ()) = tokio::try_join!(build, send)?;
    pack.map(drop)
}

/// What a client reads when its pack fails after the reply has started.
fn transfer_failure(error: &GitError) -> &'static str {
    use crab_remote_git::Error::{LimitExceeded, ResponseSpaceBusy};
    match error {
        GitError::Shared(error) => transfer_failure(error),
        GitError::Remote(ResponseSpaceBusy) => {
            "The server's disk is full of other downloads; retry shortly\n"
        }
        GitError::Remote(LimitExceeded { .. }) => {
            "This download exceeds a limit of the server; its log names the limit\n"
        }
        _ => "Repository transfer failed; retry or check storage/index health\n",
    }
}

fn scoped(
    scope: Option<&(String, gix_hash::ObjectId)>,
    refs: &RepositoryRefs,
) -> Result<Option<RepositoryRefs>, GitError> {
    let Some((name, target)) = scope else {
        return Ok(None);
    };
    let reference = refs
        .find(name)
        .filter(|reference| reference.target == *target && !retention_ref(&reference.name))
        .ok_or(GitError::NotFound)?;
    Ok(Some(RepositoryRefs {
        entries: vec![reference.clone()],
        ..RepositoryRefs::default()
    }))
}

/// Headers of a reply that carries a pack, the only fetch reply that billing counts.
fn pack_headers(server: &Server, scoped: bool) -> HeaderMap {
    let mut headers = HeaderMap::from_iter([(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-git-upload-pack-result"),
    )]);
    if server.billing.is_some() && !scoped {
        headers.insert(
            crate::billing::delivery::GIT_PACK_RESPONSE,
            HeaderValue::from_static("1"),
        );
    }
    headers
}

/// Join the clients that clone the same objects, if this request is such a clone.
async fn join_clones(
    server: &Server,
    view: &CapsuleRepositoryView,
    repository: &RemoteGitRepository,
    refs: &RepositoryRefs,
    request: &wire::FetchRequest,
    cancel: &CancellationToken,
    #[cfg(feature = "git-assembly-qualification")] binding: Option<assembly::Binding>,
) -> Result<Option<clones::Joined>, GitError> {
    let Some(key) = clones::Key::clone_of(repository, refs, request) else {
        return Ok(None);
    };
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await? else {
        return Ok(None);
    };
    // The pack may exist already. This client must see its wants all the same.
    FetchNegotiation::open(&closures, refs, &request.wants, &[], cancel).await?;
    // A waiter without this same capture and epoch must not bypass the
    // delivery checks by joining a qualified producer.
    #[cfg(feature = "git-assembly-qualification")]
    let key = key.bind(binding);
    Ok(Some(server.clones.join(key, &server.metrics)))
}

/// What one round of a fetch answers.
enum Reply {
    /// The client names more history first, or it only asked for common history.
    Acknowledgments(Vec<gix_hash::ObjectId>),
    Pack {
        /// What both sides are known to have.
        haves: Vec<gix_hash::ObjectId>,
        /// Set if clients with the same request share the pack.
        joined: Option<clones::Joined>,
        /// Empty if an earlier client selects the pack.
        selection: Option<FetchSelection>,
    },
}

/// Negotiate one fetch, and select its pack once the client named enough history.
async fn select(
    sharing: Option<&Server>,
    view: &CapsuleRepositoryView,
    repository: &RemoteGitRepository,
    refs: &RepositoryRefs,
    request: &wire::FetchRequest,
    cancel: &CancellationToken,
    metrics: &FetchMetrics,
) -> Result<Reply, GitError> {
    let negotiating = metrics.start(FetchPhase::Negotiate);
    let is_pending = request.wants.is_empty() || (request.wait_for_done && !request.done);
    let semantic = UploadPackRequest::from(request);
    let mut joined = None;
    let mut negotiation = negotiate(view, refs, &semantic, cancel).await?;
    if let Some(negotiation) = &mut negotiation {
        if is_pending || (!request.done && !negotiation.is_ready().await?) {
            let common = negotiation.common_haves().await?;
            return Ok(Reply::Acknowledgments(common));
        }
        let haves = negotiation.known_haves();
        if !haves.is_empty()
            && let Some(server) = sharing
        {
            let key = clones::Key::update(repository, refs, request);
            let update = server.clones.join(key, &server.metrics);
            if !update.is_first {
                return Ok(Reply::Pack {
                    haves,
                    joined: Some(update),
                    selection: None,
                });
            }
            joined = Some(update);
        }
    }
    if request.wants.is_empty() {
        let visibility = view.git_visibility_index().await?;
        let common = request.visible_haves(&visibility, &names(refs));
        return Ok(Reply::Acknowledgments(common));
    }
    drop(negotiating);
    let selection = finish_plan(
        view,
        repository,
        refs,
        &semantic,
        cancel,
        negotiation,
        metrics,
    )
    .await?;
    let haves = selection.common_haves().to_vec();
    if is_pending || (!request.done && haves.is_empty()) {
        return Ok(Reply::Acknowledgments(haves));
    }
    Ok(Reply::Pack {
        haves,
        joined,
        selection: Some(selection),
    })
}

/// Compare a request with the closures that the view reads by page.
///
/// They answer a clone and a client that continues complete history without the
/// closures of all other refs. Returns `None` if the request or the view needs those.
async fn negotiate<'a>(
    view: &CapsuleRepositoryView,
    refs: &'a RepositoryRefs,
    request: &UploadPackRequest,
    cancel: &'a CancellationToken,
) -> Result<Option<FetchNegotiation<'a>>, GitError> {
    let is_clone = request.haves.is_empty() && request.shallow.is_empty();
    if !is_clone && !request.is_ordinary() && !request.wants.is_empty() {
        return Ok(None);
    }
    let VisibilityReconciliation::Paged(closures) = view.git_visibility().await? else {
        return Ok(None);
    };
    let (wants, haves) = (&request.wants, &request.haves);
    let negotiation = FetchNegotiation::open(&closures, refs, wants, haves, cancel).await?;
    Ok(Some(negotiation))
}

fn names(refs: &RepositoryRefs) -> Vec<String> {
    let names = advertised_refs(refs).map(|reference| reference.name.clone());
    names.collect()
}

/// Select a pack without a word to its client.
async fn plan(
    view: &CapsuleRepositoryView,
    repository: &RemoteGitRepository,
    refs: &RepositoryRefs,
    request: &wire::FetchRequest,
    cancel: &CancellationToken,
    metrics: &FetchMetrics,
) -> Result<FetchSelection, GitError> {
    let negotiating = metrics.start(FetchPhase::Negotiate);
    let request = UploadPackRequest::from(request);
    let negotiation = negotiate(view, refs, &request, cancel).await?;
    drop(negotiating);
    finish_plan(
        view,
        repository,
        refs,
        &request,
        cancel,
        negotiation,
        metrics,
    )
    .await
}

/// Prefer a paged selection, falling back to the complete visible closures.
async fn finish_plan(
    view: &CapsuleRepositoryView,
    repository: &RemoteGitRepository,
    refs: &RepositoryRefs,
    request: &UploadPackRequest,
    cancel: &CancellationToken,
    negotiation: Option<FetchNegotiation<'_>>,
    metrics: &FetchMetrics,
) -> Result<FetchSelection, GitError> {
    let _selecting = metrics.start(FetchPhase::Select);
    if let Some(negotiation) = negotiation
        && let Some(selection) = negotiation.plan(repository, request).await?
    {
        return Ok(selection);
    }
    let visibility = view.git_visibility_index().await?;
    let names = names(refs);
    let native = native_fetch(repository, &visibility, &names, request, cancel).await?;
    if let Some(selection) = native {
        return Ok(FetchSelection::Native(selection));
    }
    let plan = plan_upload_pack(repository, &visibility, &names, request, cancel).await?;
    Ok(FetchSelection::Planned(Box::new(plan)))
}

/// Build the pack that a plan selected.
///
/// `started` gets a large pack and its shallow boundary once a client can read along.
async fn generate(
    repository: &RemoteGitRepository,
    selection: &FetchSelection,
    request: &wire::FetchRequest,
    started: oneshot::Sender<(GrowingPack, Vec<gix_hash::ObjectId>)>,
    cancel: &CancellationToken,
) -> Result<GeneratedPack, GitError> {
    let pack = match selection {
        FetchSelection::Planned(plan) => {
            let (bases, completed) = if request.thin_pack {
                (plan.common_haves.as_slice(), plan.completed.as_ref())
            } else {
                (&[][..], None)
            };
            let (objects, versions) = (&plan.object_ids, &plan.versions);
            let boundary = &plan.shallow;
            let follow = move |pack| {
                // It fails only if the client is gone.
                let _ = started.send((pack, boundary.clone()));
            };
            let pack = repository.generate_pack_with_bases(
                objects,
                bases,
                completed,
                versions,
                Some(Box::new(follow)),
                cancel,
            );
            pack.await?.with_shallow_boundary(boundary.clone())
        }
        FetchSelection::Native(selection) => {
            let pack = repository.generate_native_fetch_pack(selection, cancel);
            pack.await?
        }
    };
    Ok(pack)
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
        if matches("HEAD") && !retention_ref(&head.name) {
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
        && !retention_ref(target)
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
        for hidden in [
            "refs/crab/actions/events/attempt/source",
            AGENT_SESSIONS,
            "refs/crab/merge-queue/agent-sessions/attempt/source",
        ] {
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

    #[tokio::test]
    async fn a_listing_that_ends_because_the_server_stops_is_no_bad_request() {
        let stopped = CancellationToken::new();
        stopped.cancel();
        let refs = RepositoryRefs::default();
        let error = write_refs(&mut Vec::new(), &refs, &Default::default(), &stopped)
            .await
            .unwrap_err();
        let status = error.into_response().status();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
