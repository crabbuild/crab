use std::{
    collections::BTreeSet,
    io::{BufReader, BufWriter, Seek},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Extension,
    body::{BodyDataStream, Bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_git::receive_wire;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::{
    auth::Principal, cells::repository::suggestions::SuggestionVersion, repository::Repository,
    server::Server, transfer_admission::GIT_WAIT,
};

mod action_push;
pub(crate) mod batch;
pub(crate) mod fence;
mod fork_lfs;
mod fork_merge;
mod fork_sync;
mod publish;
mod push_attribution;
pub(crate) mod push_log;
mod recent_pushes;
pub(crate) use action_push::{confirm_push, requested_edits};
pub(crate) use fork_sync::{merge_fork_head, synchronize_fork};
pub(crate) use publish::{ActionSource, repository_options};
pub(crate) use publish::{file_command_committed, frozen_file_committed};
mod validate;

const MAX_BODY: u64 = 8 * 1024 * 1024 * 1024;
/// Git declares the length of pushes up to its own buffer of this size. They
/// stay in memory, so an ordinary push creates no file.
const MAX_BUFFERED_BODY: u64 = 1024 * 1024;
/// Pack framing and per-object headers above a generated pack's object bytes.
const GENERATED_PACK_OVERHEAD: u64 = 1024 * 1024;
pub(crate) const IMPORT_RECEIVE_INITIAL_RESERVATION: u64 = 64 * 1024 * 1024;
/// First disk reservation of a push that does not declare its size. It doubles while the
/// body arrives, so that many unfinished uploads cannot use up the disk budget.
const STREAMED_RESERVATION: u64 = 16 * 1024 * 1024;
pub(crate) const REQUEST_BUDGET: Duration = Duration::from_secs(30 * 60);
/// Longest pause within the body of a push. A client that stopped sending must not
/// keep the place and the disk space that other pushes need.
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_POINTER_DEPENDENCIES: usize = 1024;
pub(crate) const ACTIONS_QUEUE_FULL: &str =
    "The Actions queue is full; retry after some workflow runs finish or are cancelled";
pub(crate) const READ_ONLY_MIRROR: &str =
    "This repository is a read-only mirror; its branches and tags follow the upstream";
const REF_UPDATE_BUDGET: Duration = Duration::from_secs(30);

type Result<T> = std::result::Result<T, ReceiveError>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReceiveError {
    #[error("{0}")]
    Request(&'static str),
    #[error("repository not found")]
    NotFound,
    #[error("write access required")]
    Forbidden,
    #[error("protected branch requires a pull request")]
    Protected,
    #[error("{0}")]
    RefRule(&'static str),
    #[error("changed path is locked by another user")]
    Locked,
    /// Nothing was published. Unlike a rule, the queue clears by itself, so no
    /// caller may store this refusal as the result of a request.
    #[error("{}", ACTIONS_QUEUE_FULL)]
    ActionsQueueFull,
    #[error("repository is archived and read-only")]
    Archived,
    #[error("Git transfers are busy")]
    Busy,
    #[error("receive cancelled or deadline exceeded")]
    Cancelled,
    #[error("receive body exceeds 8 GiB")]
    TooLarge,
    #[error("receive staging failed")]
    Staging(#[source] crate::local_disk::Error),
    #[error("receive body failed")]
    Body(#[from] axum::Error),
    #[error("receive body stopped arriving")]
    Stalled,
    #[error("receive temporary I/O failed")]
    Io(#[from] std::io::Error),
    #[error("receive worker failed")]
    Worker(#[from] tokio::task::JoinError),
    #[error("receive protocol failed")]
    Wire(#[from] receive_wire::ReceiveWireError),
    #[error("incoming pack rejected")]
    Pack(#[from] crab_git::incoming_pack::IncomingPackError),
    #[error("incoming graph rejected")]
    Graph(#[from] crab_git::receive_plan::ReceivePlanError),
    #[error("generated pack construction failed")]
    PackWrite(#[from] crab_git::pack_writer::Error),
    #[error("pack preparation failed")]
    Prepare(#[from] crab_git::incoming_pack::PreparePackError),
    #[error("remote lookup failed")]
    Remote(#[from] crab_remote_git::Error),
    #[error("capsule repository read failed")]
    Read(#[from] crab_read::ReadError),
    #[error("repository service failed")]
    Service(#[from] crate::Error),
    #[error("repository default branch changed")]
    DefaultBranchChanged,
    #[error("selected branch changed or was deleted")]
    BranchChanged,
    #[error("native push has a new predecessor for a previously committed request")]
    NativeRepeat(Box<publish::NativeRepeat>),
    #[error("only a direct publication can decide this push")]
    Direct,
    #[error("refs moved that this push builds on")]
    Moved(Option<BTreeSet<String>>),
    #[error("receive metadata failed")]
    Metadata(#[from] crab_metadata::error::MetadataError),
    #[error("receive storage failed")]
    Storage(#[from] crab_storage::StorageError),
    #[error("repository settings failed")]
    Settings(#[source] Box<crate::app::Error>),
    #[error("receive coordination failed")]
    Coordination(#[from] crab_coordination::CoordinationError),
    #[error("LFS lock lookup failed")]
    LfsLock(#[from] crab_lfs::LfsLockError),
    #[error("active LFS lock set exceeds the receive safety limit")]
    LfsLockLimit,
    #[error("receive publication failed")]
    Write(#[from] crab_write::WriteError),
    #[error("pointer content rejected")]
    Dependency(#[source] Box<crab_read::dependency_proof::DependencyProofError>),
    #[error("receive failed and its remote reader also failed to close")]
    Close {
        #[source]
        operation: Box<ReceiveError>,
        close: crab_remote_git::Error,
    },
}

impl From<crate::app::Error> for ReceiveError {
    fn from(error: crate::app::Error) -> Self {
        match error {
            crate::app::Error::NotFound => Self::NotFound,
            error => Self::Settings(Box::new(error)),
        }
    }
}

impl From<crate::transfer_admission::Error> for ReceiveError {
    fn from(error: crate::transfer_admission::Error) -> Self {
        match error {
            crate::transfer_admission::Error::Busy => Self::Busy,
            crate::transfer_admission::Error::Cancelled => Self::Cancelled,
            crate::transfer_admission::Error::Coordination(error) => Self::Coordination(error),
        }
    }
}

impl From<crate::local_disk::Error> for ReceiveError {
    fn from(error: crate::local_disk::Error) -> Self {
        Self::Staging(error)
    }
}

impl ReceiveError {
    /// Whether publication lost a race to another writer of the branch, so a
    /// writer that rebuilds its commit on the new head may retry.
    pub(crate) fn branch_moved(&self) -> bool {
        use crab_git::receive_plan::ReceivePlanError;
        matches!(
            self,
            Self::BranchChanged
                | Self::Graph(
                    ReceivePlanError::Stale { .. } | ReceivePlanError::NonFastForward { .. }
                )
                | Self::Write(crab_write::WriteError::RefChanged { .. })
        )
    }

    pub(crate) fn staging_status(&self) -> Option<(StatusCode, &'static str)> {
        // Git mechanics preserve admission failures through I/O wrappers. Inspect
        // typed causes here so disk pressure cannot become "invalid pack" or a
        // misleading body-size violation at the transport boundary.
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(self);
        let mut staging = false;
        while let Some(error) = cause {
            if matches!(
                error.downcast_ref::<crate::local_disk::Error>(),
                Some(crate::local_disk::Error::TooLarge)
            ) || matches!(
                error.downcast_ref::<crab_git::incoming_pack::ScratchError>(),
                Some(crab_git::incoming_pack::ScratchError::Capacity { .. })
            ) {
                return Some((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Receive staging exceeds the node disk capacity",
                ));
            }
            if matches!(
                error.downcast_ref::<crate::local_disk::Error>(),
                Some(crate::local_disk::Error::Busy(_))
            ) || matches!(
                error.downcast_ref::<crab_remote_git::Error>(),
                Some(crab_remote_git::Error::ResponseSpaceBusy)
            ) {
                return Some((
                    StatusCode::TOO_MANY_REQUESTS,
                    "Receive staging disk is busy; retry shortly",
                ));
            }
            staging |= error.is::<crate::local_disk::Error>()
                || error.is::<crab_git::incoming_pack::ScratchError>();
            if matches!(
                error.downcast_ref::<crate::local_disk::Error>(),
                Some(crate::local_disk::Error::Cancelled)
            ) {
                return Some((
                    StatusCode::REQUEST_TIMEOUT,
                    "Receive cancelled or timed out",
                ));
            }
            // io::Error::source() skips its custom payload. Inspect that payload
            // as well, or a leaf scratch refusal is misreported as corrupt input.
            cause = match error.downcast_ref::<std::io::Error>() {
                Some(error) => error
                    .get_ref()
                    .map(|inner| inner as &(dyn std::error::Error + 'static))
                    .or_else(|| std::error::Error::source(error)),
                None => error.source(),
            };
        }
        staging.then_some((
            StatusCode::SERVICE_UNAVAILABLE,
            "Receive staging could not finish; inspect server logs",
        ))
    }
}

impl From<crab_remote::publication::Error> for ReceiveError {
    fn from(error: crab_remote::publication::Error) -> Self {
        match error {
            crab_remote::publication::Error::Cancelled => Self::Cancelled,
            crab_remote::publication::Error::Coordination(error) => Self::Coordination(error),
        }
    }
}

/// Publishes generated objects. `content` carries native Crab artifacts that
/// the objects' new Crab pointers depend on; they upload with the capsule.
pub(crate) async fn publish_objects(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    visibility_base: Option<(String, gix_hash::ObjectId)>,
    content: Option<crab_remote::prepare::PreparedContent>,
) -> Result<()> {
    publish_generated_objects(
        server,
        principal,
        key,
        update,
        objects,
        visibility_base,
        publish::Publication::NativePush,
        content,
    )
    .await
}

pub(crate) struct FilePublication {
    pub binding: crate::cells::repository::file_commands::Binding,
    pub intended: crate::cells::repository::file_commands::Intended,
    pub literal_blobs: std::collections::BTreeMap<String, u64>,
}

pub(crate) async fn publish_file_command(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    visibility_base: Option<(String, gix_hash::ObjectId)>,
    file: FilePublication,
) -> Result<()> {
    publish_generated_objects(
        server,
        principal,
        key,
        update,
        objects,
        visibility_base,
        publish::Publication::FileCommand(Box::new(file)),
        None,
    )
    .await
}

pub(crate) async fn publish_pull_request_objects(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    pull: PullPublication,
) -> Result<()> {
    let visibility_base = match &pull.candidate {
        Some(CandidatePublication::Prepare {
            build_ref,
            base_oid,
            ..
        }) => Some((build_ref.clone(), *base_oid)),
        _ => None,
    };
    publish_generated_objects(
        server,
        principal,
        key,
        update,
        objects,
        visibility_base,
        publish::Publication::PullRequest(pull),
        None,
    )
    .await
}

pub(crate) struct SuggestionPublication {
    pub upstream: Option<uuid::Uuid>,
    pub number: u64,
    pub threads: Vec<SuggestionVersion>,
    pub plan_id: String,
}

pub(crate) struct BranchUpdatePublication {
    pub repository: uuid::Uuid,
    pub upstream: Option<Arc<Repository>>,
    pub number: u64,
    pub version: u64,
    pub base_ref: String,
    pub base_oid: gix_hash::ObjectId,
    pub previous_head: Option<(String, gix_hash::ObjectId)>,
    pub plan_id: String,
    pub rebase: bool,
}

pub(crate) async fn publish_branch_update(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    source: BranchUpdatePublication,
) -> Result<()> {
    publish_generated_objects(
        server,
        principal,
        key,
        update,
        objects,
        source.previous_head.clone(),
        publish::Publication::BranchUpdate(source),
        None,
    )
    .await
}

pub(crate) async fn publish_suggestion_objects(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    suggestion: SuggestionPublication,
) -> Result<()> {
    publish_generated_objects(
        server,
        principal,
        key,
        update,
        objects,
        None,
        publish::Publication::ReviewSuggestions(suggestion),
        None,
    )
    .await
}

async fn generated_pack(
    server: &Server,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    base_pack: Option<crab_remote_git::GeneratedPack>,
    cancel: &CancellationToken,
) -> Result<(
    crate::local_disk::StagingReservation,
    BufReader<std::fs::File>,
)> {
    if base_pack
        .as_ref()
        .is_some_and(|pack| pack.size() > MAX_BODY)
    {
        return Err(ReceiveError::TooLarge);
    }
    // The pack holds only these objects and the base pack, so reserve
    // their size, not the receive limit; capsule scratch grows the
    // reservation as it needs. An 8 GiB reservation per browser edit
    // would starve concurrent publications of local staging.
    let raw = objects
        .iter()
        .map(|(_, data)| data.len() as u64)
        .chain(base_pack.as_ref().map(|pack| pack.size()))
        .fold(0u64, u64::saturating_add);
    let reserved = raw
        .saturating_add(raw / 64)
        .saturating_add(GENERATED_PACK_OVERHEAD);
    let staging = &server.local_staging;
    let reservation = staging.reserve(reserved, cancel)?;
    let file = staging.file().await?;
    let packing_cancel = cancel.clone();
    let (pack, size) = tokio::task::spawn_blocking(move || -> Result<_> {
        let output = BufWriter::new(file.as_file());
        let inputs = objects
            .iter()
            .map(|(kind, data)| Ok((*kind, data.len() as u64, data.as_slice())));
        let cancelled = || packing_cancel.is_cancelled();
        if let Some(pack) = base_pack {
            let mut input = BufReader::new(std::fs::File::open(pack.path())?);
            crab_git::pack_writer::append_objects(
                output,
                &mut input,
                pack.size(),
                inputs,
                MAX_BODY,
                cancelled,
            )?;
        } else {
            crab_git::pack_writer::write_pack(output, inputs, MAX_BODY, cancelled)?;
        }
        let mut pack = file.into_file();
        let size = pack.stream_position()?;
        pack.rewind()?;
        Ok((BufReader::new(pack), size))
    })
    .await??;
    staging.resize(&reservation, size)?;
    Ok((reservation, pack))
}

async fn publish_generated_objects(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    update: crab_git::receive_plan::RefUpdate,
    objects: Vec<(gix_object::Kind, Vec<u8>)>,
    visibility_base: Option<(String, gix_hash::ObjectId)>,
    publication: publish::Publication,
    content: Option<crab_remote::prepare::PreparedContent>,
) -> Result<()> {
    let cancel = publication.cancellation(&server.cancellation).child_token();
    let permit = server.acquire_receive(&cancel).await?;
    let worker_cancel = cancel.clone();
    let worker_server = Arc::clone(&server);
    let (send, result) = tokio::sync::oneshot::channel();
    server.receives.spawn(async move {
        let permit = permit;
        let work = async {
            let source = match &publication {
                publish::Publication::PullRequest(pull) => pull.head_repository.clone(),
                publish::Publication::BranchUpdate(update) => update.upstream.clone(),
                _ => None,
            };
            let source = if let Some(source) = source {
                let destination =
                    target(&worker_server, &principal, &key).ok_or(ReceiveError::NotFound)?;
                if !crate::app::membership(&worker_server, &principal, &destination)
                    .await?
                    .principal
                    .can_write(destination.id)
                {
                    return Err(ReceiveError::Forbidden);
                }
                if source.id != destination.id {
                    if principal.is_auto_merge()
                        && matches!(publication, publish::Publication::PullRequest(_))
                    {
                        // The worker's authority comes from the saved pull request.
                        // Check its fork before reading objects, without widening the worker grant.
                        if !source
                            .fork_source(&worker_server)
                            .is_some_and(|upstream| upstream.id == destination.id)
                        {
                            return Err(ReceiveError::NotFound);
                        }
                    } else {
                        crate::app::require_related_read(
                            &worker_server,
                            &principal,
                            &destination,
                            &source,
                        )
                        .await?;
                    }
                    Some(source)
                } else {
                    None
                }
            } else {
                None
            };
            let publish = |worker_cancel: CancellationToken| async move {
                let source = match &publication {
                    publish::Publication::PullRequest(pull) => pull
                        .head_repository
                        .as_deref()
                        .map(|repo| (repo, pull.head_ref.as_str(), pull.head_oid)),
                    publish::Publication::BranchUpdate(update) => update
                        .upstream
                        .as_deref()
                        .map(|repo| (repo, update.base_ref.as_str(), update.base_oid)),
                    _ => None,
                };
                let (objects, base_pack, source_view) = match source {
                    Some(source) => {
                        let destination = target(&worker_server, &principal, &key)
                            .ok_or(ReceiveError::NotFound)?;
                        if !crate::app::membership(&worker_server, &principal, &destination)
                            .await?
                            .principal
                            .can_write(destination.id)
                        {
                            return Err(ReceiveError::Forbidden);
                        }
                        let previous = visibility_base.as_ref();
                        let (prior_ref, prior_oid) = if let Some((name, oid)) = previous {
                            (name.as_str(), *oid)
                        } else {
                            (
                                update.name.as_str(),
                                update.old.ok_or(ReceiveError::BranchChanged)?,
                            )
                        };
                        let result = update.new.ok_or(ReceiveError::BranchChanged)?;
                        let (objects, pack, view) = fork_merge::select_pack(
                            &worker_server,
                            &destination,
                            (prior_ref, prior_oid),
                            result,
                            source,
                            objects,
                            &worker_cancel,
                        )
                        .await?;
                        (objects, pack, Some((source.0.id, view)))
                    }
                    _ => (objects, None, None),
                };
                let (reservation, pack) =
                    generated_pack(&worker_server, objects, base_pack, &worker_cancel).await?;
                publish::publish_pack(
                    &worker_server,
                    &principal,
                    &key,
                    reservation,
                    Box::new(pack),
                    update,
                    publish::PackPublication {
                        source_view,
                        visibility_base,
                        kind: publication,
                        content,
                    },
                    &worker_cancel,
                )
                .await
            };
            if let Some(source) = source {
                // Empty-ref admission owns the source batch resource and GC
                // fences from pack capture through publish, without taking its
                // branch twice; run_request keeps upstream-first ref admission.
                crab_remote::publication::with_leases(
                    &source.store,
                    &source.layout,
                    Vec::<String>::new(),
                    publish::TTL,
                    &worker_cancel,
                    |_, scoped| publish(scoped),
                )
                .await
            } else {
                publish(worker_cancel.clone()).await
            }
        };
        tokio::pin!(work);
        let completed = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(REQUEST_BUDGET) => {
                worker_cancel.cancel();
                work.await
            }
        };
        if let Err(Err(error)) = send.send(completed) {
            tracing::error!(error = ?error, "disconnected browser Git publication failed");
        }
        permit.release().await;
    });
    result
        .await
        .map_err(|_| ReceiveError::Request("Browser publication worker stopped"))?
}

impl IntoResponse for ReceiveError {
    fn into_response(self) -> Response {
        tracing::error!(error = ?self, "Git receive failed");
        let (status, message) = self.staging_status().unwrap_or(match self {
            Self::Metadata(crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired { .. }) => (
                StatusCode::CONFLICT,
                "An operator must upgrade repository storage before Git writes can continue",
            ),
            Self::NotFound => (StatusCode::NOT_FOUND, "Repository not found"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "Write access required"),
            Self::Protected => (
                StatusCode::FORBIDDEN,
                "Protected branch requires a pull request",
            ),
            Self::RefRule(message) => (StatusCode::FORBIDDEN, message),
            Self::Locked => (
                StatusCode::CONFLICT,
                "A changed path is locked by another user",
            ),
            Self::Archived => (
                StatusCode::FORBIDDEN,
                "Repository is archived and read-only",
            ),
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                "Git transfers are busy; retry shortly",
            ),
            Self::ActionsQueueFull => (StatusCode::TOO_MANY_REQUESTS, ACTIONS_QUEUE_FULL),
            Self::Request(message) => (StatusCode::BAD_REQUEST, message),
            Self::DefaultBranchChanged
            | Self::BranchChanged
            | Self::NativeRepeat(_)
            | Self::Direct
            | Self::Moved(_) => (StatusCode::CONFLICT, "Repository changed; retry"),
            Self::PackWrite(crab_git::pack_writer::Error::Cancelled) => (
                StatusCode::REQUEST_TIMEOUT,
                "Receive cancelled or timed out",
            ),
            Self::TooLarge | Self::PackWrite(crab_git::pack_writer::Error::Limit) => {
                (StatusCode::PAYLOAD_TOO_LARGE, "Receive body exceeds 8 GiB")
            }
            Self::Cancelled
            | Self::Stalled
            | Self::Staging(crate::local_disk::Error::Cancelled) => (
                StatusCode::REQUEST_TIMEOUT,
                "Receive cancelled or timed out",
            ),
            Self::Wire(_) | Self::Pack(_) | Self::Graph(_) | Self::Body(_) => {
                (StatusCode::BAD_REQUEST, "Invalid Git receive request")
            }
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Receive could not finish; check remote refs before retrying and inspect server logs",
            ),
        });
        (
            status,
            [("content-type", "text/plain; charset=utf-8")],
            message,
        )
            .into_response()
    }
}

fn target(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
) -> Option<Arc<Repository>> {
    match principal.import_grant() {
        Some(grant)
            if grant.repository.config.owner == key.0 && grant.repository.config.name == key.1 =>
        {
            Some(Arc::clone(&grant.repository))
        }
        Some(_) => None,
        None => server.repositories.get(key),
    }
}

pub(crate) async fn advertise(
    server: &Arc<Server>,
    principal: &Principal,
    owner: &str,
    name: &str,
) -> Result<Response> {
    let entry = target(server, principal, &(owner.to_owned(), name.to_owned()))
        .filter(|entry| principal.can_read(entry.id))
        .ok_or(ReceiveError::NotFound)?;
    if !principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    // Git prints a plain-text refusal of the advertisement before any upload.
    if entry.mirror.is_some() {
        return Err(ReceiveError::RefRule(READ_ONLY_MIRROR));
    }
    let _permit = super::acquire_slot(server, &server.git_discovery).await?;
    if let Some(grant) = principal.import_grant()
        && !grant.active(server).await
    {
        return Err(ReceiveError::NotFound);
    }
    if publish::may_use_log(server, principal, &entry)
        && let Some(owner) = principal.repository_owner()
        && let Some(epoch) = owner.epoch_for(entry.id)
    {
        entry.push_log.expect_push(server, &entry, epoch);
    }
    let advertised = entry.advertised_refs(server).await?;
    let refs = Arc::unwrap_or_clone(advertised)
        .entries
        .into_iter()
        .filter(|reference| !super::actions_event_ref(&reference.name))
        .map(|reference| (reference.name, reference.target))
        .collect();
    // Smart HTTP wraps the receive advertisement in a service announcement.
    let mut response = b"001f# service=git-receive-pack\n0000".to_vec();
    receive_wire::advertise(&mut response, &refs)?;
    Ok((
        [(
            "content-type",
            "application/x-git-receive-pack-advertisement",
        )],
        response,
    )
        .into_response())
}

pub(crate) async fn receive(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response> {
    let name = name
        .strip_suffix(".git")
        .ok_or(ReceiveError::NotFound)?
        .to_owned();
    let entry = target(&server, &principal, &(owner.clone(), name.clone()))
        .filter(|entry| principal.can_read(entry.id))
        .ok_or(ReceiveError::NotFound)?;
    if !principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    if entry.mirror.is_some() {
        return Err(ReceiveError::RefRule(READ_ONLY_MIRROR));
    }
    if headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        != Some("application/x-git-receive-pack-request")
    {
        return Err(ReceiveError::Request(
            "Expected application/x-git-receive-pack-request",
        ));
    }
    if headers
        .get("content-encoding")
        .is_some_and(|value| value != "identity")
    {
        return Err(ReceiveError::Request(
            "Receive requires identity content encoding",
        ));
    }
    check_cancelled(&server.cancellation)?;
    let internal_import = principal.import_grant().is_some();
    // Git declares the length of a small push. A streamed one can be any size.
    let declared = http_body::Body::size_hint(request.body()).exact();
    let spooled = declared.is_none_or(|size| size > MAX_BUFFERED_BODY);
    let cancel = server.cancellation.child_token();
    let place = server.admit_push(spooled, &cancel).await?;
    let guard = cancel.clone().drop_guard();
    let worker_cancel = cancel.clone();
    let worker_server = Arc::clone(&server);
    let (send, result) = tokio::sync::oneshot::channel();
    let (waiting, received) = tokio::sync::oneshot::channel();
    let span = tracing::info_span!(
        "git_receive",
        receive_id = %uuid::Uuid::now_v7(),
        repository_id = %entry.id,
    );
    // The tracker owns the worker even if the HTTP response future disappears.
    // Shutdown cancels and drains it before closing remote readers.
    let worker = async move {
        let place = place;
        let work = async {
            let mut reserved = match declared {
                Some(size) if size > MAX_BODY => return Err(ReceiveError::TooLarge),
                Some(size) => size,
                None if internal_import => IMPORT_RECEIVE_INITIAL_RESERVATION,
                None => STREAMED_RESERVATION,
            };
            let reservation = worker_server
                .reserve_staging(&entry, reserved, GIT_WAIT, &worker_cancel)
                .await?;
            let mut buffer = Vec::new();
            let mut file = None;
            if spooled {
                let (created, path) = worker_server.local_staging.file().await?.into_parts();
                file = Some((tokio::fs::File::from_std(created), path));
            }
            let mut stream = request.into_body().into_data_stream();
            let mut body_hasher = blake3::Hasher::new_derive_key("crab http receive body v1");
            let started = Instant::now();
            let mut size = 0_u64;
            while let Some(chunk) = next_chunk(&mut stream, &worker_cancel).await? {
                size = size
                    .checked_add(chunk.len() as u64)
                    .filter(|size| *size <= MAX_BODY)
                    .ok_or(ReceiveError::TooLarge)?;
                if size > reserved {
                    reserved = size
                        .saturating_add(size.min(crate::local_disk::RESERVATION_GROWTH))
                        .min(MAX_BODY);
                    worker_server
                        .resize_upload(&reservation, reserved, &worker_cancel)
                        .await?;
                }
                body_hasher.update(&chunk);
                match &mut file {
                    Some((file, _)) => file.write_all(&chunk).await?,
                    None => buffer.extend_from_slice(&chunk),
                }
            }
            let body = match file {
                Some((mut file, path)) => {
                    file.flush().await?;
                    publish::Body::File(path)
                }
                None => publish::Body::Memory(buffer.into()),
            };
            worker_server
                .resize_upload(&reservation, size, &worker_cancel)
                .await?;
            tracing::info!(
                phase = "body",
                bytes = size,
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                "Git receive phase completed"
            );
            publish::run(
                &worker_server,
                &principal,
                &(owner, name),
                reservation,
                (body, *body_hasher.finalize().as_bytes()),
                internal_import,
                waiting,
                &worker_cancel,
            )
            .await
        };
        tokio::pin!(work);
        let completed = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(REQUEST_BUDGET) => {
                worker_cancel.cancel();
                work.await
            }
        };
        let completed = match completed {
            Err(error) => {
                let confirmed = fence::confirm_owner(&worker_server, &principal).await;
                Err(confirmed.err().unwrap_or(error))
            }
            report => report,
        };
        // Free the place before the client can send its next push.
        drop(place);
        if let Err(Err(error)) = send.send(completed) {
            tracing::error!(error = ?error, "disconnected Git receive failed");
        }
    };
    server.receives.spawn(worker.instrument(span));
    let headers = HeaderMap::from_iter([(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-git-receive-pack-result"),
    )]);
    let completed = headers.clone();
    let work = async move {
        // Dropping an unfinished reply cancels its push.
        let _guard = guard;
        match result.await {
            Ok(Ok(report)) => (completed, report).into_response(),
            Ok(Err(error)) => error.into_response(),
            Err(_) => ReceiveError::Request("Receive worker stopped").into_response(),
        }
    };
    let waiting = async { received.await.is_ok() };
    Ok(super::keepalive::reply(work, waiting, super::keepalive::DATA, headers).await)
}

async fn next_chunk(
    body: &mut BodyDataStream,
    cancel: &CancellationToken,
) -> Result<Option<Bytes>> {
    tokio::select! {
        () = cancel.cancelled() => Err(ReceiveError::Cancelled),
        chunk = tokio::time::timeout(BODY_IDLE_TIMEOUT, body.next()) => {
            let chunk = chunk.map_err(|_| ReceiveError::Stalled)?;
            Ok(chunk.transpose()?)
        }
    }
}

fn check_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(ReceiveError::Cancelled);
    }
    Ok(())
}

pub(crate) async fn fast_forward(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    name: String,
    old: gix_hash::ObjectId,
    new: gix_hash::ObjectId,
    pull: PullPublication,
) -> Result<()> {
    publish_ref(
        server,
        principal,
        key,
        RefPublication::Update {
            update: crab_git::receive_plan::RefUpdate {
                name,
                old: Some(old),
                new: Some(new),
            },
            publication: Box::new(publish::Publication::PullRequest(pull)),
        },
    )
    .await
}

pub(crate) async fn create_branch(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    name: String,
    new: gix_hash::ObjectId,
) -> Result<()> {
    create_reference(
        server,
        principal,
        key,
        name,
        new,
        publish::Publication::NativePush,
    )
    .await
}

pub(crate) struct IssueBranchPublication {
    pub source: Arc<Repository>,
    pub request: crate::cells::repository::collaboration::links::branches::creation::Request,
}

impl IssueBranchPublication {
    fn update(&self) -> Result<crab_git::receive_plan::RefUpdate> {
        let oid = self.request.oid().map_err(crate::app::Error::Cell)?;
        Ok(crab_git::receive_plan::RefUpdate {
            name: self.request.branch.reference.clone(),
            old: None,
            new: Some(oid),
        })
    }
}

pub(crate) async fn create_issue_branch(
    server: Arc<Server>,
    principal: Principal,
    target: &Repository,
    publication: IssueBranchPublication,
) -> Result<()> {
    let update = publication.update()?;
    publish_ref(
        server,
        principal,
        (target.config.owner.clone(), target.config.name.clone()),
        RefPublication::Update {
            update,
            publication: Box::new(publish::Publication::IssueBranch(publication)),
        },
    )
    .await
}

pub(crate) async fn issue_branch_committed(
    target: &Repository,
    publication: &IssueBranchPublication,
) -> Result<bool> {
    publish::committed_plan(
        target,
        &[publication.update()?],
        &publication.request.plan(publication.source.id),
    )
    .await
}

const RELEASE_LOCKED: &str = "The tag is protected by an immutable release";

pub(crate) async fn create_tag(
    release: Option<crate::cells::repository::releases::protection::Attempt>,
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    name: String,
    new: gix_hash::ObjectId,
) -> Result<()> {
    create_reference(
        server,
        principal,
        key,
        name,
        new,
        release.map_or(
            publish::Publication::NativePush,
            publish::Publication::ReleaseTag,
        ),
    )
    .await
}

async fn create_reference(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    name: String,
    new: gix_hash::ObjectId,
    publication: publish::Publication,
) -> Result<()> {
    publish_ref(
        server,
        principal,
        key,
        RefPublication::Update {
            update: crab_git::receive_plan::RefUpdate {
                name,
                old: None,
                new: Some(new),
            },
            publication: Box::new(publication),
        },
    )
    .await
}

pub(crate) async fn delete_reference(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    name: String,
    old: gix_hash::ObjectId,
) -> Result<()> {
    publish_ref(
        server,
        principal,
        key,
        RefPublication::Update {
            update: crab_git::receive_plan::RefUpdate {
                name,
                old: Some(old),
                new: None,
            },
            publication: Box::new(publish::Publication::NativePush),
        },
    )
    .await
}

pub(crate) struct PullBranchPublication {
    pub upstream: Arc<Repository>,
    pub source: Arc<Repository>,
    pub pull: u64,
    pub binding: PullBranchBinding,
    pub plan_id: String,
}

pub(crate) enum PullBranchBinding {
    Manual {
        version: u64,
        retarget_token: Option<String>,
    },
    Automatic {
        merge: uuid::Uuid,
        setting_generation: u64,
        ref_transaction: String,
    },
}

pub(crate) async fn edit_pull_branch(
    server: Arc<Server>,
    principal: Principal,
    update: crab_git::receive_plan::RefUpdate,
    edit: PullBranchPublication,
) -> Result<()> {
    let key = (
        edit.source.config.owner.clone(),
        edit.source.config.name.clone(),
    );
    publish_ref(
        server,
        principal,
        key,
        RefPublication::Update {
            update,
            publication: Box::new(publish::Publication::PullBranch(edit)),
        },
    )
    .await
}

pub(crate) async fn set_default_branch(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    expected_head: String,
    branch: String,
    expected_oid: gix_hash::ObjectId,
) -> Result<()> {
    publish_ref(
        server,
        principal,
        key,
        RefPublication::DefaultBranch {
            expected_head,
            branch,
            expected_oid,
        },
    )
    .await
}

enum RefPublication {
    Update {
        update: crab_git::receive_plan::RefUpdate,
        publication: Box<publish::Publication>,
    },
    DefaultBranch {
        expected_head: String,
        branch: String,
        expected_oid: gix_hash::ObjectId,
    },
}

pub(crate) struct PullPublication {
    pub number: u64,
    pub head_ref: String,
    pub head_repository: Option<Arc<Repository>>,
    pub head_oid: gix_hash::ObjectId,
    pub plan_id: Option<String>,
    pub cancel: CancellationToken,
    pub candidate: Option<CandidatePublication>,
    pub tested_candidate: bool,
}

pub(crate) const MERGE_CANDIDATE_PREFIX: &str = "refs/crab/merge-queue/";

pub(crate) fn merge_candidate_ref(number: u64) -> String {
    format!("{MERGE_CANDIDATE_PREFIX}{number}")
}

pub(crate) enum CandidatePublication {
    Prepare {
        base_ref: String,
        build_ref: String,
        base_oid: gix_hash::ObjectId,
        target_oid: gix_hash::ObjectId,
        version: u64,
        queue: Option<uuid::Uuid>,
        method: crate::cells::repository::MergeMethod,
    },
    Remove,
}

pub(crate) async fn remove_merge_candidate(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    old: gix_hash::ObjectId,
    pull: PullPublication,
) -> Result<()> {
    publish_ref(
        server,
        principal,
        key,
        RefPublication::Update {
            update: crab_git::receive_plan::RefUpdate {
                name: merge_candidate_ref(pull.number),
                old: Some(old),
                new: None,
            },
            publication: Box::new(publish::Publication::PullRequest(pull)),
        },
    )
    .await
}

async fn publish_ref(
    server: Arc<Server>,
    principal: Principal,
    key: (String, String),
    publication: RefPublication,
) -> Result<()> {
    let cancel = match &publication {
        RefPublication::Update { publication, .. } => {
            publication.cancellation(&server.cancellation)
        }
        RefPublication::DefaultBranch { .. } => &server.cancellation,
    }
    .child_token();
    let permit = server.acquire_receive(&cancel).await?;
    let worker_cancel = cancel.clone();
    let worker_server = Arc::clone(&server);
    let (send, result) = tokio::sync::oneshot::channel();
    server.receives.spawn(async move {
        let permit = permit;
        let work = async {
            match publication {
                RefPublication::Update {
                    update,
                    publication,
                } => {
                    publish::publish_existing_objects(
                        &worker_server,
                        &principal,
                        &key,
                        update,
                        *publication,
                        &worker_cancel,
                    )
                    .await
                }
                RefPublication::DefaultBranch {
                    expected_head,
                    branch,
                    expected_oid,
                } => {
                    publish::publish_default_branch(
                        &worker_server,
                        &principal,
                        &key,
                        &expected_head,
                        &branch,
                        expected_oid,
                        &worker_cancel,
                    )
                    .await
                }
            }
        };
        tokio::pin!(work);
        let completed = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(REF_UPDATE_BUDGET) => {
                worker_cancel.cancel();
                work.await
            }
        };
        if let Err(Err(error)) = send.send(completed) {
            tracing::error!(error = ?error, "disconnected ref publication failed");
        }
        permit.release().await;
    });
    result
        .await
        .map_err(|_| ReceiveError::Request("Ref publication worker stopped"))?
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{
    fault_plan_intent, fault_plan_receipt, hold_activation_commit, hold_policy_lease,
    reject_plan_commit,
};
