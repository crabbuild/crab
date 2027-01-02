use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Cursor},
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_coordination::LFS_LOCKS_RESOURCE;
use crab_git::receive_wire;
use crab_lfs::LfsLockManager;
use crab_metadata::capsule_protocol::VisibilityReconciliation;
use crab_read::{dependency_proof::DependencyProofLimits, pointer_proof::PointerProofLimits};
use crab_remote::publication::{GcWriters, LeaseOptions};
use crab_remote_git::RepositoryOptions;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{
    CandidatePublication, MERGE_CANDIDATE_PREFIX, PullPublication, ReceiveError, Result,
    check_cancelled,
    fence::{self, Fence},
    merge_candidate_ref,
    push_log::{self, Commit, Push, Turn},
    validate,
};
use crate::{
    auth::Principal,
    cells::repository::{
        actions::lines::Root,
        collaboration::links::{commits, keywords},
        git_log::Authority,
        git_publication::{Head, Hints},
    },
    local_disk::StagingReservation,
    repository::{MaintenanceTrigger, Repository, commit_closures, maintenance, settings},
    server::{Server, webhooks},
    transfer_admission::TransferPermit,
};

pub(super) const TTL: Duration = Duration::from_secs(300);
// Keyed Iceberg writes can resume the frozen plan on another owner. Renew
// every two seconds so a dead publisher blocks the branch for at most
// one short lease after its last renewal.
const ICEBERG_LEASE_TTL: Duration = crate::cells::runtime::SERVING_LEASE;
const MAX_ACTIVE_LFS_LOCKS: usize = 10_000;
const MAX_IMPORT_REF_UPDATES: usize = 100_000;
const MAX_IMPORT_COMMAND_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECEIVE_LOGICAL_OBJECTS: u64 = 5_000_000;
const MAX_RECEIVE_STORAGE_REQUESTS: u64 = 6_000_000;
/// Pushes of one logged branch that make its next checkpoint urgent. A process that
/// opens the repository follows the branch back to its last one, page after page.
const LOGGED_CHECKPOINT: u32 = 1024;
/// Pushes of all logged branches that do the same. A checkpoint costs about the same
/// for each push, so rare ones save only their fixed part.
const LOGGED_CHECKPOINTS: u64 = 4096;
/// Pushes that the log takes to one branch without a checkpoint. A ref head can name
/// four times as many.
const MAX_LOGGED_PUSHES: u32 = 8192;

pub(crate) fn repository_options(server: &Server) -> crate::Result<RepositoryOptions> {
    let mut operation = server.options.operation_limits();
    operation.max_duration = super::REQUEST_BUDGET;
    operation.max_logical_objects = MAX_RECEIVE_LOGICAL_OBJECTS;
    operation.max_storage_requests = MAX_RECEIVE_STORAGE_REQUESTS;
    Ok(RepositoryOptions::new(
        server.options.object_limits(),
        operation,
    )?)
}

#[derive(Serialize)]
struct NativePlanBinding<'a> {
    repository_owner: &'a str,
    repository_name: &'a str,
    actor_issuer: &'a str,
    actor_subject: &'a str,
    body_digest: [u8; 32],
}

/// Plan of one publication whose request cannot name it. Refs can be deleted and
/// recreated with identical old and new OIDs, so the request alone may repeat.
fn fresh_plan() -> String {
    blake3::hash(uuid::Uuid::now_v7().as_bytes())
        .to_hex()
        .to_string()
}

fn is_branch_update(updates: &[crab_git::receive_plan::RefUpdate]) -> bool {
    matches!(updates, [update] if update.name.starts_with("refs/heads/")
        && update.old.is_some() && update.new.is_some())
}

/// Longest ref name whose head every storage provider can hold. That object is
/// named after the ref in hexadecimal, and some providers stop at 255 bytes.
const MAX_LOGGED_NAME: usize = (255 - ".json".len()) / 2;

/// Whether one owner's push log can commit these updates together.
///
/// The origin must be able to take whatever the log accepts. The direct path tells
/// the client if it cannot.
fn fits_push_log(updates: &[crab_git::receive_plan::RefUpdate]) -> bool {
    !updates.is_empty()
        && updates.iter().all(|update| {
            webhooks::is_public_ref(&update.name)
                && update.name.len() <= MAX_LOGGED_NAME
                && update.old != update.new
        })
}

/// Whether this repository's push log can take pushes of the principal at all.
pub(super) fn may_use_log(server: &Server, principal: &Principal, entry: &Repository) -> bool {
    principal.import_grant().is_none()
        && entry.forked_from.is_none()
        && entry.mirror.is_none()
        // The direct path reserves billed storage before it publishes.
        && (entry.organization.is_none() || server.billing.is_none())
}

fn native_plan_id(
    key: &(String, String),
    principal: &Principal,
    body_digest: [u8; 32],
) -> Result<String> {
    let identity = principal.identity().ok_or(ReceiveError::Forbidden)?;
    let binding = NativePlanBinding {
        repository_owner: &key.0,
        repository_name: &key.1,
        actor_issuer: &identity.issuer,
        actor_subject: &identity.subject,
        body_digest,
    };
    let request_digest = crab_metadata::receipts::publication_request_digest(&binding)?;
    // Native Git has no idempotency header. A fixed nonce makes an identical
    // wire request resolve to the same durable plan after a lost response.
    let plan = crab_metadata::receipts::publication_plan_id(&request_digest, &[0; 16]);
    Ok(blake3::Hash::from(plan).to_hex().to_string())
}

pub(super) enum Publication {
    NativePush,
    ReleaseTag(crate::cells::repository::releases::protection::Attempt),
    FileCommand(Box<super::FilePublication>),
    IssueBranch(super::IssueBranchPublication),
    PullBranch(super::PullBranchPublication),
    ReviewSuggestions(super::SuggestionPublication),
    BranchUpdate(super::BranchUpdatePublication),
    ForkSync {
        source: Arc<Repository>,
        plan_id: String,
    },
    PullRequest(PullPublication),
}

impl Publication {
    fn lease_ttl(&self) -> Duration {
        match self {
            Self::FileCommand(file)
                if file.binding.kind == crate::cells::repository::file_commands::Kind::Iceberg =>
            {
                ICEBERG_LEASE_TTL
            }
            _ => TTL,
        }
    }

    fn plan_id(&self) -> Option<String> {
        match self {
            Self::NativePush | Self::ReleaseTag(_) => None,
            Self::FileCommand(file) => Some(file.intended.plan_id.clone()),
            Self::IssueBranch(branch) => Some(branch.request.plan(branch.source.id)),
            Self::PullBranch(edit) => Some(edit.plan_id.clone()),
            Self::ReviewSuggestions(batch) => Some(batch.plan_id.clone()),
            Self::BranchUpdate(update) => Some(update.plan_id.clone()),
            Self::ForkSync { plan_id, .. } => Some(plan_id.clone()),
            Self::PullRequest(pull) => pull.plan_id.clone(),
        }
    }

    pub(super) fn cancellation<'a>(
        &'a self,
        server: &'a CancellationToken,
    ) -> &'a CancellationToken {
        match self {
            Self::NativePush
            | Self::ReleaseTag(_)
            | Self::FileCommand(_)
            | Self::IssueBranch(_)
            | Self::PullBranch(_)
            | Self::ReviewSuggestions(_)
            | Self::BranchUpdate(_)
            | Self::ForkSync { .. } => server,
            Self::PullRequest(pull) => &pull.cancel,
        }
    }
}

pub(super) struct PackPublication {
    pub source_view: Option<(
        uuid::Uuid,
        Arc<crab_read::capsule_protocol::CapsuleRepositoryView>,
    )>,
    pub visibility_base: Option<(String, gix_hash::ObjectId)>,
    pub kind: Publication,
    /// Native Crab artifacts the pack's new pointers depend on.
    pub content: Option<crab_remote::prepare::PreparedContent>,
}

/// The request of a push. Its publication can start over and read it again.
pub(super) enum Body {
    Memory(axum::body::Bytes),
    File(tempfile::TempPath),
}

pub(super) type Pack = Box<dyn BufRead + Send>;

struct ReceiveInput {
    source_view: Option<(
        uuid::Uuid,
        Arc<crab_read::capsule_protocol::CapsuleRepositoryView>,
    )>,
    pack: Option<Pack>,
    plan_id: Option<String>,
    publication: Publication,
    visibility_bases: BTreeMap<String, (String, gix_hash::ObjectId)>,
    defer_readiness: bool,
    wire: bool,
    native_repeat: Option<Box<NativeRepeat>>,
    route: Route,
    content: Option<crab_remote::prepare::PreparedContent>,
    /// The push slot, unless the caller holds one.
    slot: Option<TransferPermit>,
}

/// How a request may reach the repository. Another run of it can take another route.
#[derive(Clone)]
enum Route {
    /// Through the push log, if that takes the request.
    Log {
        /// Whether the closure of a new tip may build on the tips of other refs.
        borrows: bool,
        /// Other refs that must not move meanwhile, because an earlier run lost them.
        hold: BTreeSet<String>,
    },
    /// The push log could not decide this request.
    Direct,
}

impl Default for Route {
    fn default() -> Self {
        Self::Log {
            borrows: true,
            hold: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct NativeRepeat {
    epoch: String,
    transactions: BTreeMap<String, Option<String>>,
}

impl NativeRepeat {
    fn plan(&self, original: &str) -> Result<String> {
        Ok(
            blake3::Hash::from(crab_metadata::receipts::publication_request_digest(&(
                "crab.native-push-repeat.v1",
                original,
                self,
            ))?)
            .to_hex()
            .to_string(),
        )
    }

    fn matches(&self, view: &crab_read::capsule_protocol::CapsuleRepositoryView) -> bool {
        self.epoch == view.root_snapshot().record().root().ref_epoch()
            && self.transactions.iter().all(|(name, transaction)| {
                view.visible_ref_transactions().get(name) == transaction.as_ref()
            })
    }
}

#[derive(Clone, Copy)]
enum Recovery {
    Ordinary,
    ConsiderRepeat,
    DeferReadiness,
}

struct PublishAttempt<'a> {
    batch: Option<super::batch::Candidate<'a>>,
    // Private roots by branch. The plan creates those that turn out to be needed.
    tips: BTreeMap<String, Root>,
    fence: Option<Fence>,
    log: Option<Turn>,
    staging: Arc<StagingReservation>,
    plan_id: Option<String>,
    stack: Option<crate::api::stacked_pulls::Stack>,
    native_deletions: Option<crate::api::stacked_pulls::native::Deletions>,
}

impl PublishAttempt<'_> {
    fn stacks(&self) -> impl Iterator<Item = &crate::api::stacked_pulls::Stack> {
        self.stack.iter().chain(
            self.native_deletions
                .iter()
                .flat_map(crate::api::stacked_pulls::native::Deletions::stacks),
        )
    }
}

pub(super) async fn run(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    staging: StagingReservation,
    (body, body_digest): (Body, [u8; 32]),
    defer_readiness: bool,
    waiting: tokio::sync::oneshot::Sender<()>,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let staging = Arc::new(staging);
    let mut parsed = read_native_request(&body, defer_readiness).await?;
    let (request, _) = &parsed;
    if request.updates.is_empty() && request.absent.is_empty() {
        return Ok(vec![]);
    }
    let warning = (!request.absent.is_empty()).then_some("deleting a non-existent ref");
    let sideband = request.sideband;
    if sideband {
        // The client may already have disconnected.
        let _ = waiting.send(());
    }
    let original = native_plan_id(key, principal, body_digest)?;
    let mut native_repeat: Option<Box<NativeRepeat>> = None;
    let mut route = Route::default();
    loop {
        let (request, input) = parsed;
        let first = native_repeat.is_none();
        let plan_id = native_repeat
            .as_ref()
            .map_or_else(|| Ok(original.clone()), |repeat| repeat.plan(&original))?;
        // Each run takes a slot, since the previous one returned its slot before it
        // waited for the log. No run holds one here, or runs could block each other.
        let slot = server.acquire_push_slot(cancel).await?;
        match run_request(
            server,
            principal,
            key,
            Arc::clone(&staging),
            request,
            ReceiveInput {
                source_view: principal
                    .import_grant()
                    .and_then(|grant| grant.source_view.clone()),
                pack: Some(input),
                plan_id: Some(plan_id),
                publication: Publication::NativePush,
                visibility_bases: BTreeMap::new(),
                defer_readiness,
                wire: true,
                native_repeat: native_repeat.take(),
                route: route.clone(),
                content: None,
                slot: Some(slot),
            },
            cancel,
        )
        .await
        {
            Err(ReceiveError::NativeRepeat(repeat)) if first => {
                native_repeat = Some(repeat);
                route = Route::Direct;
            }
            Err(ReceiveError::Direct) if !matches!(route, Route::Direct) => route = Route::Direct,
            // The log names refs to hold only once, and then none without `borrows`.
            Err(ReceiveError::Moved(hold)) if matches!(route, Route::Log { borrows: true, .. }) => {
                route = Route::Log {
                    borrows: hold.is_some(),
                    hold: hold.unwrap_or_default(),
                };
            }
            Ok(report) if sideband => {
                let mut reply = Vec::with_capacity(report.len() + 16);
                receive_wire::sideband(&mut reply, warning, &report)?;
                return Ok(reply);
            }
            result => return result,
        }
        parsed = read_native_request(&body, defer_readiness).await?;
    }
}

async fn read_native_request(
    body: &Body,
    defer_readiness: bool,
) -> Result<(receive_wire::ReceiveRequest, Pack)> {
    let read = move |mut input: Pack| -> Result<_> {
        let request = if defer_readiness {
            receive_wire::read_request_with_limits(
                &mut input,
                receive_wire::ReceiveRequestLimits {
                    max_commands: MAX_IMPORT_REF_UPDATES,
                    max_command_bytes: MAX_IMPORT_COMMAND_BYTES,
                },
            )?
        } else {
            receive_wire::read_request(&mut input)?
        };
        if request.updates.is_empty() && !input.fill_buf()?.is_empty() {
            return Err(ReceiveError::Request("Unexpected data after receive probe"));
        }
        Ok((request, input))
    };
    let (mut request, input) = match body {
        Body::Memory(bytes) => read(Box::new(Cursor::new(bytes.clone())))?,
        Body::File(path) => {
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || {
                read(Box::new(BufReader::new(std::fs::File::open(path)?)))
            })
            .await??
        }
    };
    if defer_readiness {
        // The loopback importer owns both ends of this exchange.  Always emit
        // a terminal receive-pack report so a client that omitted the
        // capability cannot wait indefinitely for an empty HTTP body.
        request.report_status = true;
    }
    Ok((request, input))
}

pub(crate) async fn publish_existing_objects(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    update: crab_git::receive_plan::RefUpdate,
    publication: Publication,
    cancel: &CancellationToken,
) -> Result<()> {
    let staging = server.local_staging.reserve(1, cancel)?;
    let request = receive_wire::ReceiveRequest {
        updates: vec![update],
        ..Default::default()
    };
    run_request(
        server,
        principal,
        key,
        Arc::new(staging),
        request,
        ReceiveInput {
            source_view: None,
            pack: None,
            plan_id: publication.plan_id(),
            publication,
            visibility_bases: BTreeMap::new(),
            defer_readiness: false,
            wire: false,
            native_repeat: None,
            route: Route::default(),
            content: None,
            slot: None,
        },
        cancel,
    )
    .await
    .map(drop)
}

pub(crate) async fn publish_default_branch(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    expected_head: &str,
    branch: &str,
    expected_oid: gix_hash::ObjectId,
    cancel: &CancellationToken,
) -> Result<()> {
    let entry = server.repositories.get(key).ok_or(ReceiveError::NotFound)?;
    // A mirror's default branch follows its upstream HEAD.
    if entry.mirror.is_some() {
        return Err(ReceiveError::RefRule(super::READ_ONLY_MIRROR));
    }
    let current = crate::app::membership(server, principal, &entry).await?;
    if !current.principal.can_admin(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    let fence = Fence::start(server, Some(principal), &entry, cancel).await?;
    let leased_entry = Arc::clone(&entry);
    crab_remote::publication::with_leases(
        &entry.store,
        &entry.layout,
        [branch.to_owned()],
        TTL,
        cancel,
        move |writers, cancel| {
            let entry = Arc::clone(&leased_entry);
            async move {
                let entry = entry.as_ref();
                let changed = settings::with_ruleset_lease(
                    server,
                    settings::RulesetScope::Repository(entry),
                    &cancel,
                    |cancel| async move {
                        check_cancelled(&cancel)?;
                        let view = entry.open_ref_view().await?;
                        if view.head() != expected_head {
                            return Err(ReceiveError::DefaultBranchChanged);
                        }
                        let expected_oid = expected_oid.to_string();
                        if view.refs().get(branch) != Some(&expected_oid) {
                            return Err(ReceiveError::BranchChanged);
                        }
                        if view.head() == branch {
                            return Ok(false);
                        }
                        let current = crate::app::membership(server, principal, entry).await?;
                        if !current.principal.can_admin(entry.id) {
                            return Err(ReceiveError::Forbidden);
                        }
                        match fence::retarget(
                            server,
                            entry,
                            fence.as_ref(),
                            &writers,
                            view.root_snapshot().clone(),
                            Head {
                                expected: expected_head.to_owned(),
                                branch: branch.to_owned(),
                                oid: expected_oid,
                            },
                        )
                        .await
                        {
                            Ok(_) => Ok(true),
                            Err(crab_write::WriteError::CapsuleRootChanged { .. }) => {
                                Err(ReceiveError::DefaultBranchChanged)
                            }
                            Err(error) => Err(error.into()),
                        }
                    },
                )
                .await?;
                if changed {
                    let _readiness = crab_remote::publication::finish_committed(async {
                        entry.invalidate().await;
                        let repository = entry
                            .open_current(server, repository_options(server)?, &cancel)
                            .await?;
                        Ok::<_, crate::Error>(repository.generation())
                    })
                    .await;
                }
                Ok(())
            }
        },
    )
    .await
}

pub(super) async fn publish_pack(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    staging: StagingReservation,
    pack: Pack,
    update: crab_git::receive_plan::RefUpdate,
    publication: PackPublication,
    cancel: &CancellationToken,
) -> Result<()> {
    let visibility_bases = publication
        .visibility_base
        .map(|base| BTreeMap::from([(update.name.clone(), base)]))
        .unwrap_or_default();
    let request = receive_wire::ReceiveRequest {
        updates: vec![update],
        ..Default::default()
    };
    run_request(
        server,
        principal,
        key,
        Arc::new(staging),
        request,
        ReceiveInput {
            source_view: publication.source_view,
            pack: Some(pack),
            plan_id: publication.kind.plan_id(),
            publication: publication.kind,
            visibility_bases,
            defer_readiness: false,
            wire: false,
            native_repeat: None,
            route: Route::default(),
            content: publication.content,
            slot: None,
        },
        cancel,
    )
    .await
    .map(drop)
}

// The Cell has one pending decision. Allow time for the previous ref update
// to reach storage before competing for LFS and policy leases. Storage leases
// and the Cell epoch still fence other processes and replaced catalog entries.
pub(super) async fn publication_turn<'a>(
    entry: &'a Repository,
    cancel: &CancellationToken,
) -> Result<tokio::sync::MutexGuard<'a, ()>> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ReceiveError::Cancelled),
        turn = tokio::time::timeout(super::REF_UPDATE_BUDGET, entry.git_publication.lock()) => {
            turn.map_err(|_| ReceiveError::Busy)
        }
    }
}

async fn run_request(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    staging: Arc<StagingReservation>,
    request: receive_wire::ReceiveRequest,
    mut input: ReceiveInput,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let mut slot = input.slot.take();
    let entry = super::target(server, principal, key).ok_or(ReceiveError::NotFound)?;
    if matches!(&input.publication, Publication::IssueBranch(branch)
        if branch.request.branch.repository != entry.id
            || branch.request.target_epoch != entry.ownership_epoch)
    {
        return Err(ReceiveError::NotFound);
    }
    if matches!(&input.publication, Publication::BranchUpdate(update) if update.repository != entry.id)
        || matches!(&input.publication, Publication::PullBranch(edit)
            if edit.source.id != entry.id || edit.source.ownership_epoch != entry.ownership_epoch
                || edit.source.identity.placement_generation() != entry.identity.placement_generation())
    {
        return Err(ReceiveError::NotFound);
    }
    // Staging can outlive a catalog change. The freshly resolved destination
    // must still belong to the source captured by this fork command.
    if let Publication::ForkSync { source, .. } = &input.publication
        && !entry
            .fork_source(server)
            .is_some_and(|upstream| upstream.id == source.id)
    {
        return Err(ReceiveError::NotFound);
    }
    if let Publication::FileCommand(file) = &input.publication
        && file_command_committed(server, principal, &entry, &file.binding, &file.intended).await?
    {
        return Ok(vec![]);
    }
    let (access, _) = writer(server, principal, &entry).await?;
    if request.updates.is_empty() && !request.absent.is_empty() {
        // The live view can already hide a deletion that the origin still lacks.
        let _direct = fence::hold_refs(server, &entry).await?;
        let refs = entry.ref_oids(&request.absent).await?;
        if let Err(error) = confirm_absent(&refs, &request.absent) {
            return report_rejection(server, principal, &request, error).await;
        }
        // No commit proves that these refs came from the owner.
        fence::confirm_owner(server, principal).await?;
        return report_success(&request);
    }
    let pushed = input.wire && matches!(input.publication, Publication::NativePush);
    // Inherited organization policy and import grants have separate
    // authorities and cannot be captured by a single Repository Cell read.
    let native = pushed
        && principal.import_grant().is_none()
        && entry.forked_from.is_none()
        && entry.organization.is_none();
    let mut log = if pushed
        && may_use_log(server, principal, &entry)
        && let Route::Log { hold, .. } = &input.route
        && !input.defer_readiness
        && fits_push_log(&request.updates)
        && let Some(wire) = &input.plan_id
        && let Some(owner) = principal.repository_owner()
        && let Some(epoch) = owner.epoch_for(entry.id)
    {
        let refs = request.updates.iter().map(|update| &update.name);
        let log = &entry.push_log;
        let refs = refs.chain(&request.absent).cloned().collect();
        log.enter(server, &entry, epoch, refs, hold, wire.clone(), cancel)
            .await?
    } else {
        None
    };
    if let Some(turn) = &mut log {
        turn.slot = slot.take();
    }
    let mut fence = if input.defer_readiness || log.is_some() {
        // The import grant writes an unpublished destination under its job
        // lease. Its Repository Cell is prepared after Git snapshot verification.
        // The log's owner session holds the Cell epoch and GC admission instead.
        None
    } else {
        let mut fence = Fence::start_for(server, Some(principal), &entry, cancel, native).await?;
        if let Some(fence) = &mut fence {
            fence.pusher = Some(principal.clone());
        }
        fence
    };
    if !input.defer_readiness && log.is_none() {
        use crate::cells::repository::releases::protection::{CheckTags, TagEdit};
        let mut edits = Vec::new();
        for update in &request.updates {
            if let Some(tag) = update.name.strip_prefix("refs/tags/") {
                let publication = match (&input.publication, update.old, update.new) {
                    (Publication::ReleaseTag(attempt), None, Some(target)) => {
                        Some((*attempt, target.to_string()))
                    }
                    _ => None,
                };
                edits.push(TagEdit {
                    tag: tag.to_owned(),
                    publication,
                });
            }
        }
        if !edits.is_empty() {
            // Give Git a useful denial before staging. Decide checks again
            // inside the transaction in case a release has since sealed.
            let repo = crate::app::repository_cell(server, &entry)?;
            if !crate::app::query_output(
                repo.client
                    .query::<CheckTags>(&repo.target, None, edits.clone())
                    .await,
            )? {
                return report_rejection(
                    server,
                    principal,
                    &request,
                    ReceiveError::RefRule(super::RELEASE_LOCKED),
                )
                .await;
            }
            if let Some(fence) = &mut fence {
                fence.events.observed.tag_edits = edits;
            }
        }
    }
    let stack = if let (Publication::PullBranch(edit), [update]) =
        (&input.publication, request.updates.as_slice())
        && update.new.is_none()
        && edit.upstream.id == entry.id
    {
        if committed_pull_branch(server, &entry, &request.updates, edit).await? {
            return Ok(vec![]);
        }
        crate::api::stacked_pulls::plan(server, &entry, edit).await?
    } else {
        None
    };
    let consider_repeat = input.wire && !input.defer_readiness && input.native_repeat.is_none();
    let recovery = if input.defer_readiness {
        Recovery::DeferReadiness
    } else if consider_repeat {
        Recovery::ConsiderRepeat
    } else {
        Recovery::Ordinary
    };
    let native_deletions = if matches!(input.publication, Publication::NativePush)
        && !input.defer_readiness
        && server.cells().is_some()
        && request
            .updates
            .iter()
            .any(|update| update.new.is_none() && update.name.starts_with("refs/heads/"))
    {
        let plan = input.plan_id.as_deref().filter(|_| input.wire);
        // A turn of the log looks for an earlier commit once it has the live refs.
        if let Some(plan) = plan
            && log.is_none()
            && committed_plan(&entry, &request.updates, plan).await?
        {
            if consider_repeat {
                require_fresh_native_attempt(&entry, &request).await?;
            }
            let trigger = maintenance_after(&entry, &request.updates, false);
            return report_committed(server, &entry, &request, Some(trigger), false).await;
        }
        match crate::api::stacked_pulls::native::plan(server, &entry, &request.updates, plan).await
        {
            // Moving pull requests to another base needs the leases of its ref.
            Ok(deletions) if log.is_some() && deletions.stacks().next().is_some() => {
                return Err(ReceiveError::Direct);
            }
            Ok(deletions) => Some(deletions),
            Err(error) => {
                return report_rejection(server, principal, &request, error.into()).await;
            }
        }
    } else {
        None
    };
    let relied_on = fence.as_ref().map_or_else(Vec::new, |fence| {
        super::action_push::relied_on(server, &entry, &fence.interest.held, &request.updates)
    });
    // The log keeps its receipts by request, so its publications need no fixed plan.
    let request_plan = input.plan_id.clone().filter(|_| log.is_none());
    let plan_id = request_plan.or_else(|| {
        (log.is_some()
            || !relied_on.is_empty()
            || sends_publication_webhook(server, principal, &entry, &request.updates)
            || tracks_issue_closures(server, principal, &request.updates)
            || super::push_attribution::tracks(server, principal, &request.updates))
        .then(fresh_plan)
    });
    let mut tips = BTreeMap::new();
    let events = fence
        .as_mut()
        .map(|f| &mut f.events)
        .or_else(|| log.as_mut().map(|turn| &mut turn.events));
    if let (Some(events), Some(plan)) = (events, plan_id.as_deref()) {
        tips = super::action_push::previous_tips(&entry, plan, &relied_on);
        super::action_push::capture(
            server,
            &entry,
            principal,
            &input.publication,
            &request.updates,
            plan,
            events,
        )
        .await?;
    }
    let upload_pin = fence.as_ref().filter(|f| f.preflight.is_some()).map(|f| {
        crab_coordination::PublicationPin {
            repository: entry.id,
            epoch: f.epoch,
            attempt: uuid::Uuid::now_v7(),
        }
    });
    // Plan and ref claims can outlast the leader's shared lease acquisition.
    // Register interest now. Only a validated ref holder can enter the queue.
    let batch = (input.wire
        && fence.is_some()
        && plan_id.is_some()
        && matches!(input.publication, Publication::NativePush)
        && principal.import_grant().is_none()
        && entry.owning_organization().is_none()
        && is_branch_update(&request.updates))
    .then(|| entry.git_batches.prepare());
    let logged = log
        .as_ref()
        .map(|turn| (turn.writers(), turn.rules().version()));
    let attempt = PublishAttempt {
        batch,
        tips,
        fence,
        log,
        staging,
        plan_id: plan_id.clone(),
        stack,
        native_deletions,
    };
    if let Some((writers, version)) = logged {
        // The turn already excludes other pushes of these refs, and the log
        // resolves an append without a reply itself.
        let cancel = cancel.child_token();
        let published = Box::pin(publish_attempt(
            server, principal, &entry, &request, input, attempt, &writers, &cancel,
        ));
        return match published.await {
            Ok(bytes) => Ok(bytes),
            // The log's rules and shared access can be older than a change that
            // allows this push.
            Err(ReceiveError::Protected | ReceiveError::RefRule(_) | ReceiveError::Graph(_))
                if settings::load_ref_policy(server, &entry).await?.version() != version
                    || crate::app::membership(server, principal, &entry)
                        .await?
                        .bypass_context(entry.id)
                        != access.bypass_context(entry.id) =>
            {
                Err(ReceiveError::Direct)
            }
            Err(error) => report_rejection(server, principal, &request, error).await,
        };
    }
    let names: Vec<_> = request
        .updates
        .iter()
        .map(|update| &update.name)
        .chain(&request.absent)
        .cloned()
        .chain(
            attempt
                .stacks()
                .flat_map(crate::api::stacked_pulls::Stack::local_refs),
        )
        .chain(match &input.publication {
            Publication::NativePush
            | Publication::ReleaseTag(_)
            | Publication::FileCommand(_)
            | Publication::IssueBranch(_)
            | Publication::PullBranch(_)
            | Publication::ReviewSuggestions(_)
            | Publication::ForkSync { .. } => None,
            Publication::PullRequest(pull)
                if pull.head_repository.is_none()
                    && !matches!(pull.candidate, Some(CandidatePublication::Remove)) =>
            {
                Some(pull.head_ref.clone())
            }
            Publication::BranchUpdate(update) if update.upstream.is_none() => {
                Some(update.base_ref.clone())
            }
            Publication::PullRequest(_) | Publication::BranchUpdate(_) => None,
        })
        .chain(match &input.publication {
            Publication::BranchUpdate(update) => {
                update.previous_head.as_ref().map(|(name, _)| name.clone())
            }
            _ => None,
        })
        .chain(match &input.publication {
            Publication::PullRequest(PullPublication {
                candidate: Some(CandidatePublication::Prepare { base_ref, .. }),
                ..
            }) => Some(base_ref.clone()),
            Publication::PullRequest(pull) if pull.tested_candidate => {
                Some(merge_candidate_ref(pull.number))
            }
            _ => None,
        })
        .chain(match &input.publication {
            Publication::PullRequest(PullPublication {
                candidate:
                    Some(CandidatePublication::Prepare {
                        base_ref,
                        build_ref,
                        ..
                    }),
                ..
            }) if base_ref != build_ref => Some(build_ref.clone()),
            _ => None,
        })
        .collect();
    let fork = match &input.publication {
        Publication::PullRequest(pull)
            if !matches!(pull.candidate, Some(CandidatePublication::Remove)) =>
        {
            pull.head_repository
                .as_ref()
                .map(|repo| (Arc::clone(repo), pull.head_ref.clone()))
        }
        _ => None,
    };
    let upstream = match &input.publication {
        Publication::BranchUpdate(update) => update
            .upstream
            .as_ref()
            .map(|repo| (Arc::clone(repo), update.base_ref.clone())),
        _ => None,
    };
    let entry = entry.as_ref();
    let request = &request;
    let lease_ttl = input.publication.lease_ttl();
    // Native plan IDs hash the actor, repository and complete wire request.
    // Two attempts at the same plan must acquire this very same branch.
    // All other operations retain explicit plan-before-ref ordering.
    let branch = match (
        upload_pin,
        attempt.batch.as_ref(),
        plan_id.as_deref(),
        request.updates.as_slice(),
    ) {
        (Some(pin), Some(_), Some(plan), [update]) if names.len() == 1 => Some((
            pin,
            crab_remote::publication::NativeBranch {
                name: &update.name,
                plan,
                ttl: lease_ttl,
                shutdown: &server.cancellation,
                workers: &server.receives,
            },
        )),
        _ => None,
    };
    let branch_bound = branch.is_some();
    let publish_destination = |cancel: CancellationToken| async move {
        let operation = move |writers: GcWriters, cancel: CancellationToken| async move {
            let run = |cancel| async move {
                let mut fork_leases = Vec::new();
                let result = async {
                    let stacks = attempt.stacks().collect::<Vec<_>>();
                    if !stacks.is_empty() {
                        crate::api::stacked_pulls::lease_forks(
                            &stacks,
                            LeaseOptions::renewing(TTL),
                            &cancel,
                            &mut fork_leases,
                        )
                        .await?;
                    }
                    // The prepared capsule future is large on debug Tokio workers.
                    Box::pin(publish_attempt(
                        server, principal, entry, request, input, attempt, &writers, &cancel,
                    ))
                    .await
                }
                .await;
                while let Some(lease) = fork_leases.pop() {
                    lease.release().await;
                }
                result
            };
            if let Some((fork, branch)) = fork {
                // Fork sync also locks upstream before fork. Hold both
                // leases through publication so neither tip can move.
                crab_remote::publication::with_leases(
                    &fork.store,
                    &fork.layout,
                    [branch],
                    TTL,
                    &cancel,
                    |_, scoped| run(scoped),
                )
                .await
            } else {
                run(cancel).await
            }
        };
        if let Some((pin, branch)) = branch {
            return Box::pin(entry.git_admission.run_branch(
                &entry.layout,
                pin,
                branch,
                &cancel,
                operation,
            ))
            .await;
        }
        match upload_pin {
            Some(pin) => {
                Box::pin(entry.git_admission.run(
                    &entry.layout,
                    pin,
                    names,
                    lease_ttl,
                    &cancel,
                    operation,
                ))
                .await
            }
            None => {
                crab_remote::publication::with_leases(
                    &entry.store,
                    &entry.layout,
                    names,
                    lease_ttl,
                    &cancel,
                    operation,
                )
                .await
            }
        }
    };
    let publish = |cancel: CancellationToken| async move {
        // Base-to-fork updates and fork-to-base merges share upstream-first
        // lock order even though they publish to opposite repositories.
        if let Some((upstream, branch)) = upstream {
            crab_remote::publication::with_leases(
                &upstream.store,
                &upstream.layout,
                [branch],
                TTL,
                &cancel,
                |_, scoped| publish_destination(scoped),
            )
            .await
        } else {
            publish_destination(cancel).await
        }
    };
    let result = match plan_id.as_deref() {
        Some(plan_id) => {
            let result = if branch_bound {
                publish(cancel.child_token()).await
            } else {
                crab_remote::publication::with_capsule_plan(
                    &entry.store,
                    &entry.layout,
                    plan_id,
                    lease_ttl,
                    cancel,
                    publish,
                )
                .await
            };
            match result {
                Err(
                    error @ (ReceiveError::Write(_)
                    | ReceiveError::Protected
                    | ReceiveError::RefRule(_)
                    | ReceiveError::ActionsQueueFull),
                )
                | Err(
                    error @ ReceiveError::Metadata(
                        crab_metadata::error::MetadataError::PlanAlreadyAttempted { .. },
                    ),
                ) => recover_native_plan(server, entry, request, plan_id, recovery, error).await,
                response => response,
            }
        }
        None => publish(cancel.child_token()).await,
    };
    match result {
        Ok(bytes) => Ok(bytes),
        Err(error) => report_rejection(server, principal, request, error).await,
    }
}

/// Refuse to delete a ref that exists, if the client found none with its name.
fn confirm_absent(refs: &BTreeMap<String, String>, absent: &BTreeSet<String>) -> Result<()> {
    // The client cannot know about a ref that the listing hides.
    let mut shown = absent
        .iter()
        .filter(|name| !crate::git::actions_event_ref(name));
    match shown.find(|name| refs.contains_key(*name)) {
        Some(name) => Err(crab_git::receive_plan::ReceivePlanError::Ref {
            name: name.clone(),
            reason: "ref exists; fetch and retry",
        }
        .into()),
        None => Ok(()),
    }
}

/// Tell Git why its push was refused. Errors that prove no refusal pass through.
async fn report_rejection(
    server: &Server,
    principal: &Principal,
    request: &receive_wire::ReceiveRequest,
    error: ReceiveError,
) -> Result<Vec<u8>> {
    use crab_git::receive_plan::ReceivePlanError;

    if !request.report_status || error.staging_status().is_some() {
        return Err(error);
    }
    let mut unpack = None;
    let reason: Cow<'_, str> = match &error {
        ReceiveError::ActionsQueueFull => super::ACTIONS_QUEUE_FULL.into(),
        ReceiveError::Protected => "protected branch requires a pull request".into(),
        ReceiveError::RefRule(message) => (*message).into(),
        ReceiveError::Pack(_) => {
            unpack = Some("incoming pack rejected");
            "incoming refs or graph rejected".into()
        }
        ReceiveError::Graph(ReceivePlanError::Subtree { source }) => source.to_string().into(),
        ReceiveError::Graph(ReceivePlanError::Ref { reason, .. }) => (*reason).into(),
        ReceiveError::Graph(ReceivePlanError::NonFastForward { .. }) => {
            "non-fast-forward update rejected by ref policy".into()
        }
        ReceiveError::Graph(_) | ReceiveError::Request(_) => {
            "incoming refs or graph rejected".into()
        }
        ReceiveError::Settings(cause) => match cause.as_ref() {
            crate::app::Error::StackedDeletionBlocked(message) => (*message).into(),
            crate::app::Error::PullBranchInUse => {
                "an open pull request still uses the branch".into()
            }
            crate::app::Error::PullBranchChanged => {
                "the stacked pull requests changed; retry the push".into()
            }
            _ => return Err(error),
        },
        _ => return Err(error),
    };
    tracing::warn!(?error, "Git push refused");
    super::fence::confirm_owner(server, principal).await?;
    let mut bytes = Vec::new();
    receive_wire::report(&mut bytes, request, unpack, Some(&reason))?;
    Ok(bytes)
}

fn sends_publication_webhook(
    server: &Server,
    principal: &Principal,
    repository: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
) -> bool {
    principal.import_grant().is_none()
        && webhooks::observes_publication(server, repository, updates)
}

struct RefMutation<'a> {
    fence: Option<Fence>,
    log: Option<Turn>,
    installation: &'a mut Option<push_log::Installation>,
    writers: &'a GcWriters,
    updates: &'a [crab_git::receive_plan::RefUpdate],
    previous: &'a crab_read::capsule_protocol::CapsuleRepositoryView,
    publication: &'a Publication,
    stack: Option<&'a crate::api::stacked_pulls::Stack>,
    native_deletions: Option<&'a crate::api::stacked_pulls::native::Deletions>,
    has_branch: bool,
    initial_head: Option<(crab_write::capsule_protocol::RootSnapshot, String, String)>,
    closing_ref: Option<&'a crab_git::receive_plan::RefUpdate>,
    closing_issues: BTreeMap<u64, String>,
    qualified_closing_issues: BTreeMap<keywords::Qualified, String>,
    linear_history: Option<BTreeMap<String, bool>>,
    rewritten_refs: std::collections::BTreeSet<String>,
}

fn tracks_issue_closures(
    server: &Server,
    principal: &Principal,
    updates: &[crab_git::receive_plan::RefUpdate],
) -> bool {
    server.cells().is_some()
        && principal.import_grant().is_none()
        && updates.iter().any(|update| {
            update.name.starts_with("refs/heads/")
                && update.new.is_some()
                && update.old != update.new
        })
}

fn updated_default<'a>(
    updates: &'a [crab_git::receive_plan::RefUpdate],
    default_ref: &str,
) -> Option<&'a crab_git::receive_plan::RefUpdate> {
    updates.iter().find(|update| {
        update.name == default_ref && update.new.is_some() && update.old != update.new
    })
}

impl RefMutation<'_> {
    /// Whether an updated ref no longer reaches its old value.
    fn replaces(&self) -> bool {
        self.updates.iter().any(|update| {
            let is_rewritten = self.rewritten_refs.contains(&update.name);
            update.old.is_some() && (update.new.is_none() || is_rewritten)
        })
    }

    fn linear_violation(&self, update: &crab_git::receive_plan::RefUpdate) -> Option<&'static str> {
        update.new?;
        match self.linear_history.as_ref()?.get(&update.name) {
            Some(true) => None,
            Some(false) => Some("ref requires linear history; merge commits are prohibited"),
            None => Some("linear history policy changed; retry the ref update"),
        }
    }

    fn check_policy(
        &self,
        policy: &settings::RefPolicy,
        default_ref: &str,
        actor: crate::cells::repository::rulesets::BypassContext<'_>,
    ) -> Result<std::collections::BTreeSet<crate::cells::repository::rulesets::RulesetId>> {
        let pull = matches!(self.publication, Publication::PullRequest(_));
        let automatic_cleanup = matches!(
            self.publication,
            Publication::PullBranch(super::PullBranchPublication {
                binding: super::PullBranchBinding::Automatic { .. },
                ..
            })
        );
        if let Publication::PullRequest(PullPublication {
            candidate: Some(candidate),
            number,
            ..
        }) = self.publication
        {
            let [update] = self.updates else {
                return Err(ReceiveError::Request(
                    "Merge candidates require a single ref edit",
                ));
            };
            if update.name != merge_candidate_ref(*number)
                || update.new.is_some() != matches!(candidate, CandidatePublication::Prepare { .. })
            {
                return Err(ReceiveError::Request(
                    "Merge candidate publication targets a reserved ref",
                ));
            }
            return Ok(Default::default());
        }
        let rules = policy.active()?;
        let mut bypassed = std::collections::BTreeSet::new();
        for update in self.updates {
            if update.name.starts_with(MERGE_CANDIDATE_PREFIX)
                || matches!(update.name.as_str(), "refs/crab" | "refs/crab/merge-queue")
            {
                return Err(ReceiveError::RefRule(
                    "Merge candidate refs are managed by Crab",
                ));
            }
            // A ref at either ancestor would also block creation of every event root.
            if update.name == "refs/crab/actions" || crate::git::actions_event_ref(&update.name) {
                return Err(ReceiveError::RefRule(
                    "Actions retention refs are managed by Crab",
                ));
            }
            let rewrite = self.rewritten_refs.contains(&update.name);
            for (id, rule) in rules.matches(&update.name, default_ref) {
                let violation = rule.violation(update, pull).or_else(|| {
                    if rewrite && rule.blocks_force_push() {
                        return Some("Repository ruleset blocks force pushes");
                    }
                    if !pull && rule.require_linear_history {
                        self.linear_violation(update)
                    } else {
                        None
                    }
                });
                if let Some(message) = violation {
                    if pull || automatic_cleanup || !rule.allows_bypass(actor.for_rule(id), false) {
                        return Err(ReceiveError::RefRule(message));
                    }
                    bypassed.insert(id);
                }
            }
            if rewrite
                && matches!(self.publication, Publication::NativePush)
                && !rules.allows_force_push(&update.name, default_ref)
            {
                return Err(ReceiveError::RefRule(
                    "Force pushes are not enabled for this branch",
                ));
            }
            if !pull && let Some(protection) = policy.protections.protection(&update.name) {
                if update.new.is_none() && protection.allow_deletions {
                    continue;
                }
                if update.old.is_some() || self.has_branch {
                    return Err(if protection.require_merge_queue {
                        ReceiveError::RefRule("protected branch requires the merge queue")
                    } else {
                        ReceiveError::Protected
                    });
                }
                if protection.require_linear_history
                    && let Some(message) = self.linear_violation(update)
                {
                    return Err(ReceiveError::RefRule(message));
                }
            }
        }
        Ok(bypassed)
    }
}

/// Whether a validated push may commit under the rules of a log session.
pub(super) struct Authorization<'a> {
    server: &'a Server,
    principal: &'a Principal,
    entry: &'a Repository,
    mutation: &'a RefMutation<'a>,
    default_ref: String,
}

impl Authorization<'_> {
    /// Read access and organization policy again and apply them with `rules`.
    ///
    /// Also renew what `hints` tell about the access of the push.
    pub(super) async fn check(
        &self,
        rules: Arc<settings::RefPolicy>,
        auto_merge: bool,
        hints: &mut Hints,
    ) -> Result<Authority> {
        let (server, entry) = (self.server, self.entry);
        readmit(server, self.principal).await?;
        let (current, granted) = writer(server, self.principal, entry).await?;
        let policy = settings::with_inherited(server, entry, rules).await?;
        let teams = policy.organization_teams(server, &current).await?;
        let actor = current
            .bypass_context(entry.id)
            .organization_teams(teams.as_deref());
        self.mutation
            .check_policy(&policy, &self.default_ref, actor)?;
        let Some(attribution) = &mut hints.attribution else {
            return Ok(granted);
        };
        let until = super::push_attribution::authorize(
            server,
            entry,
            self.principal,
            attribution,
            Some(auto_merge),
        );
        Ok(granted.min(until.await))
    }
}

/// Refuse a push whose credential was revoked while the server worked on it.
pub(super) async fn readmit(server: &Server, principal: &Principal) -> Result<()> {
    if principal.is_admitted(server).await {
        Ok(())
    } else {
        Err(ReceiveError::Forbidden)
    }
}

/// Current membership of a principal that can write, and how long the commit of a
/// push may rely on it. A direct publication also reads it under its leases.
pub(super) async fn writer(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
) -> Result<(crate::app::Membership, Authority)> {
    let (current, until) = crate::app::push_membership(server, principal, entry).await?;
    if !current.principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    Ok((current, until))
}

/// Keep what a publication replaces for clients that listed it.
///
/// Take the publication turn first. Another push could otherwise commit between this view
/// and the publication, and no kept view would have all refs that such a client saw.
async fn keep_replaced(
    server: &Server,
    entry: &Repository,
    mutation: &RefMutation<'_>,
) -> Result<()> {
    if mutation.replaces() {
        // The origin shows the update before this process learns that it committed.
        entry.push_log.replace(entry.open_git_view(server).await?);
    }
    Ok(())
}

async fn publish_attempt(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
    input: ReceiveInput,
    mut attempt: PublishAttempt<'_>,
    writers: &GcWriters,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    check_cancelled(cancel)?;
    let (current, _) = writer(server, principal, entry).await?;
    if let Publication::PullBranch(edit) = &input.publication
        && committed_pull_branch(server, entry, &request.updates, edit).await?
    {
        // A later deletion or restoration does not reopen this action.
        return Ok(vec![]);
    }
    let defer_readiness = input.defer_readiness;
    let mut view = if let Some(turn) = &mut attempt.log {
        turn.git_view().await?
    } else if attempt.batch.is_some() {
        entry.push_view(server).await?
    } else {
        entry.open_git_view(server).await?
    };
    view.root().root().require_current_format()?;
    let logged = attempt.log.is_some();
    // A client that lost the reply repeats a request that moved these refs. The
    // direct path must recognize one that the log committed, too.
    if input.wire
        && !defer_readiness
        && let Some(plan) = &input.plan_id
        && request.updates.iter().any(|update| {
            view.refs().get(&update.name).cloned() != update.old.map(|oid| oid.to_string())
        })
        && may_have_committed(&view, &request.updates).await?
        && committed_request(server, entry, &request.updates, plan).await?
    {
        // FindRequest includes uninstalled entries. A repeated wire request
        // has no original wait handle, so settle before reporting its receipt.
        if let Some(turn) = attempt.log.take() {
            let epoch = turn.epoch();
            drop(turn);
            entry.push_log.settle(server, entry, epoch).await?;
        }
        let trigger = maintenance_after(entry, &request.updates, logged);
        return report_committed(server, entry, request, Some(trigger), logged).await;
    }
    // Maintenance checkpoints a logged branch long before its head can name no more
    // pushes or nobody can open them. Otherwise the direct path has to do so first.
    let limit = if logged {
        MAX_LOGGED_PUSHES
    } else {
        maintenance::FOREGROUND_CAPSULE_THRESHOLD
    };
    let is_full = |view: &crab_read::capsule_protocol::CapsuleRepositoryView| {
        let names = request.updates.iter().map(|update| update.name.as_str());
        maintenance::is_full(view, names, limit)
    };
    if logged && is_full(&view) {
        return Err(ReceiveError::Direct);
    }
    for _ in 0..2 {
        if !is_full(&view) {
            break;
        }
        entry.checkpoint_now(server, &view, cancel).await?;
        view = entry.open_git_view(server).await?;
    }
    if is_full(&view) {
        return Err(crab_write::WriteError::Internal(
            "repository checkpoint could not bound the selected ref frontier".to_owned(),
        )
        .into());
    }
    let refs = view.refs().clone();
    confirm_absent(&refs, &request.absent)?;
    if input
        .native_repeat
        .as_ref()
        .is_some_and(|repeat| !repeat.matches(&view))
    {
        return Err(ReceiveError::BranchChanged);
    }
    if let (Publication::PullBranch(edit), [update]) =
        (&input.publication, request.updates.as_slice())
        && let super::PullBranchBinding::Automatic {
            ref_transaction, ..
        } = &edit.binding
        && view.visible_ref_transactions().get(&update.name) != Some(ref_transaction)
    {
        return Err(ReceiveError::BranchChanged);
    }
    if matches!(input.publication, Publication::ForkSync { .. })
        && request.updates.iter().any(|update| {
            refs.get(&update.name).map(String::as_str)
                != update.old.map(|oid| oid.to_string()).as_deref()
        })
    {
        return Err(ReceiveError::BranchChanged);
    }
    if let Some(grant) = principal.import_grant()
        && !grant.accepts_updates(view.head(), &refs, &request.updates)
    {
        return Err(ReceiveError::Request(
            "Git import must create exactly the pinned refs",
        ));
    }
    let mut inspect_visible_tip = None;
    if let Publication::PullRequest(pull) = &input.publication
        && !matches!(pull.candidate, Some(CandidatePublication::Remove))
    {
        // The source is leased alongside the destination. It participates in
        // admission only and never enters the set of refs being changed.
        let head = if let Some(fork) = &pull.head_repository {
            if !fork
                .fork_source(server)
                .is_some_and(|source| source.id == entry.id)
            {
                return Err(ReceiveError::NotFound);
            }
            fork.ref_oid(&pull.head_ref).await?
        } else {
            refs.get(&pull.head_ref).cloned()
        };
        if head.as_deref() != Some(pull.head_oid.to_string().as_str()) {
            return Err(ReceiveError::BranchChanged);
        }
        if pull.tested_candidate {
            let [update] = request.updates.as_slice() else {
                return Err(ReceiveError::Request(
                    "Expected one tested candidate ref update",
                ));
            };
            let tested_oid = update.new.ok_or(ReceiveError::BranchChanged)?;
            // A promotion must still point to the protected scratch commit.
            // Its paths need a fresh lock check even though Git can read it.
            if refs.get(&merge_candidate_ref(pull.number)) != Some(&tested_oid.to_string()) {
                return Err(ReceiveError::BranchChanged);
            }
            inspect_visible_tip = Some(tested_oid);
        }
        if let Some(CandidatePublication::Prepare {
            base_ref,
            build_ref,
            base_oid,
            target_oid,
            ..
        }) = &pull.candidate
            && (refs.get(base_ref) != Some(&target_oid.to_string())
                || refs.get(build_ref) != Some(&base_oid.to_string()))
        {
            return Err(ReceiveError::BranchChanged);
        }
    }
    if let Publication::BranchUpdate(update) = &input.publication {
        let base = if let Some(upstream) = &update.upstream {
            if !entry
                .fork_source(server)
                .is_some_and(|source| source.id == upstream.id)
            {
                return Err(ReceiveError::NotFound);
            }
            upstream.ref_oid(&update.base_ref).await?
        } else {
            refs.get(&update.base_ref).cloned()
        };
        if base.as_deref() != Some(update.base_oid.to_string().as_str()) {
            return Err(ReceiveError::BranchChanged);
        }
        if let Some((name, oid)) = &update.previous_head
            && refs.get(name) != Some(&oid.to_string())
        {
            return Err(ReceiveError::BranchChanged);
        }
    }
    // Keep pack I/O and cancellation local even for a shared capture.
    let repository = Repository::repository_for_view(
        &view,
        &entry.layout,
        &entry.identity,
        server,
        repository_options(server)?,
        cancel,
    )
    .await?;
    let restored_pack = if let (Publication::PullBranch(edit), [update]) =
        (&input.publication, request.updates.as_slice())
        && let Some(commit) = update.new
    {
        crate::api::authorize_pull_branch(server, entry, edit, update, principal, None, cancel)
            .await?;
        if refs.contains_key(&update.name) {
            return Err(ReceiveError::BranchChanged);
        }
        let visibility = view.git_visibility_index().await?;
        let space = server.local_staging.for_own_packs();
        let git = repository.clone().with_pack_space(space);
        super::fork_merge::restore_pack(&git, &visibility, commit, cancel).await?
    } else {
        None
    };
    let pack: Option<Pack> = match restored_pack.as_ref() {
        Some(pack) if pack.size() <= super::MAX_BODY => {
            Some(Box::new(BufReader::new(std::fs::File::open(pack.path())?)))
        }
        Some(_) => return Err(ReceiveError::TooLarge),
        None => input.pack,
    };
    let has_branch = refs.keys().any(|name| name.starts_with("refs/heads/"));
    principal.identity().ok_or(ReceiveError::Forbidden)?;
    let initial_head = (!defer_readiness && !has_branch)
        .then(|| {
            request
                .updates
                .iter()
                .find(|update| update.name.starts_with("refs/heads/") && update.new.is_some())
        })
        .flatten()
        .filter(|update| update.name != view.head())
        .map(|update| {
            (
                view.root_snapshot().clone(),
                view.head().to_owned(),
                update.name.clone(),
            )
        });
    if logged && initial_head.is_some() {
        // This branch becomes the default one, which moves the root. The log then takes
        // only first pushes that create the default branch. They wait for each other, so
        // the second one is bound by the rules for a repository with branches.
        return Err(ReceiveError::Direct);
    }
    let closing_ref = tracks_issue_closures(server, principal, &request.updates)
        .then(|| updated_default(&request.updates, view.head()))
        .flatten();
    let mut installation = None;
    let mut mutation = RefMutation {
        installation: &mut installation,
        fence: attempt.fence,
        log: attempt.log,
        writers,
        updates: &request.updates,
        previous: &view,
        publication: &input.publication,
        stack: attempt.stack.as_ref(),
        native_deletions: attempt.native_deletions.as_ref(),
        has_branch,
        initial_head,
        closing_ref,
        closing_issues: BTreeMap::new(),
        qualified_closing_issues: BTreeMap::new(),
        linear_history: None,
        rewritten_refs: Default::default(),
    };
    let policy = if defer_readiness {
        Arc::new(settings::import_ref_policy(server, entry).await?)
    } else if let Some(turn) = &mutation.log {
        settings::with_inherited(server, entry, turn.rules()).await?
    } else if let Some(fence) = &mut mutation.fence
        && let Some(policy) = fence.preflight.take()
    {
        fence.policy = Some(policy.version());
        Arc::new(*policy)
    } else {
        Arc::new(settings::load_ref_policy(server, entry).await?)
    };
    let organization_teams = policy.organization_teams(server, &current).await?;
    let actor = current
        .bypass_context(entry.id)
        .organization_teams(organization_teams.as_deref());
    mutation.check_policy(&policy, view.head(), actor)?;
    let events = mutation
        .fence
        .as_ref()
        .map(|f| &f.events)
        .or_else(|| mutation.log.as_ref().map(|turn| &turn.events));
    if let Some(events) = events.filter(|e| e.observed.tags.is_empty()) {
        super::action_push::check_queue(server, entry, events).await?;
    }
    let active = policy.active()?;
    let linear_refs = request
        .updates
        .iter()
        .filter(|update| {
            update.new.is_some()
                && (policy
                    .protections
                    .protection(&update.name)
                    .is_some_and(|rule| rule.require_linear_history)
                    || active
                        .matches(&update.name, view.head())
                        .any(|(_, rule)| rule.require_linear_history))
        })
        .map(|update| update.name.clone())
        .collect();
    let visibility_bases = input.visibility_bases;
    // Only the log keeps another ref's tip until this push is in place.
    let borrows = logged && matches!(input.route, Route::Log { borrows: true, .. });
    let default_branch = repository
        .refs()
        .head
        .as_ref()
        .map(|head| head.name.clone());
    let max_ref_updates = if defer_readiness {
        MAX_IMPORT_REF_UPDATES
    } else {
        crab_git::receive_wire::MAX_COMMANDS
    };
    // The pack validator classifies each update independently. Publication
    // rechecks the rules only for refs proved to be non-fast-forward.
    let rewritable_refs = match (&input.publication, request.updates.as_slice()) {
        (Publication::NativePush, updates) if principal.import_grant().is_none() => updates
            .iter()
            .filter(|update| {
                update.old.is_some()
                    && update.new.is_some()
                    && active.allows_force_push(&update.name, view.head())
            })
            .map(|update| update.name.clone())
            .collect(),
        (Publication::BranchUpdate(branch), [update]) if branch.rebase => {
            [update.name.clone()].into()
        }
        (
            Publication::PullRequest(PullPublication {
                candidate: Some(CandidatePublication::Prepare { .. }),
                ..
            }),
            [update],
        ) => [update.name.clone()].into(),
        _ => Default::default(),
    };
    let mut options = validate::options(
        entry.layout.clone(),
        default_branch,
        max_ref_updates,
        rewritable_refs,
        inspect_visible_tip,
        linear_refs,
    );
    options.subtree = Some(crate::iceberg::publication_observer(server, entry));
    options.watched_directory = (mutation.log.as_ref().is_some_and(Turn::tracks_workflows)
        || mutation
            .fence
            .as_ref()
            .is_some_and(|fence| fence.interest.workflows))
    .then(|| crate::actions::directory(view.head()));
    let tips = attempt.tips.iter();
    options.retained_tips = tips
        .map(|(reference, root)| (root.name.clone(), reference.clone()))
        .collect();
    options.borrow_closures = borrows;
    options.history = server.histories.of(&entry.identity);
    let closing_issues = Arc::new(Mutex::new((BTreeMap::new(), BTreeMap::new())));
    let observe_qualified = entry.organization.is_some()
        && current
            .principal
            .related_issue_writer(entry.id, entry.id)
            .is_some();
    let commit_observer = closing_ref.map(|update| {
        let issues = Arc::clone(&closing_issues);
        let observe: Box<crab_git::receive_plan::CommitObserver<'static>> =
            Box::new(move |oid, message| {
                if message.contains(&b'#') {
                    let mut issues = issues
                        .lock()
                        .map_err(|_| crab_git::receive_plan::ReceivePlanError::Cancelled)?;
                    let (issues, qualified) = &mut *issues;
                    // The history of a project that moves here can name thousands of
                    // issues, and nobody can rewrite it. Never refuse it for that.
                    let mut room =
                        commits::MAX_CLOSURES.saturating_sub(issues.len() + qualified.len());
                    if room == 0 {
                        return Ok(());
                    }
                    let message = String::from_utf8_lossy(message);
                    for number in keywords::numbers(&message) {
                        if room > 0 && !issues.contains_key(&number) {
                            issues.insert(number, oid.to_string());
                            room -= 1;
                        }
                    }
                    if room > 0 && observe_qualified && message.contains('/') {
                        for target in keywords::qualified_with_limit(&message, room) {
                            qualified.entry(target).or_insert_with(|| oid.to_string());
                        }
                    }
                }
                Ok(())
            });
        (update.name.clone(), observe)
    });
    let scratch = server.local_staging.scratch(Arc::clone(&attempt.staging));
    let prepared = match crab_remote::prepare::prepare_capsule_with_commit_observer(
        repository.clone(),
        view.git_visibility().await?,
        scratch,
        pack,
        request.updates.clone(),
        visibility_bases,
        cancel,
        options,
        commit_observer,
    )
    .await
    .map_err(validate::map_error)
    {
        Ok(prepared) => prepared,
        // The caller first checks that the log's rules are current.
        Err(error) if logged => return Err(error),
        Err(error) => return report_rejection(server, principal, request, error).await,
    };
    let prepared = match &input.publication {
        Publication::FileCommand(file) => prepared
            .attach_literal_blobs(&file.literal_blobs)
            .map_err(validate::map_error)?,
        _ => prepared,
    };
    // Prepared Crab content uploads with this capsule, before the pointers
    // that depend on it become visible.
    let mut prepared = match input.content {
        Some(content) => prepared
            .attach_content(content)
            .map_err(validate::map_error)?,
        None => prepared,
    };
    let history = prepared.take_history();
    (mutation.closing_issues, mutation.qualified_closing_issues) =
        std::mem::take(&mut *closing_issues.lock().map_err(|_| ReceiveError::Cancelled)?);
    let events = mutation
        .fence
        .as_mut()
        .map(|f| &mut f.events)
        .or_else(|| mutation.log.as_mut().map(|turn| &mut turn.events));
    if let Some(events) = events {
        use super::action_push;
        let (updates, plan) = (&request.updates, prepared.plan());
        if let Some(push) = &mut events.push {
            action_push::record_base(push, plan);
        }
        if !events.observed.tags.is_empty() {
            // Validation already walked the tag chain. Trees and blobs start
            // no run and must not consume a queue place.
            events.observed.tags.retain_mut(|event| {
                let Some(commit) = plan.tag_commit(&event.reference) else {
                    return false;
                };
                event.tag_oid = Some(std::mem::replace(&mut event.commit, commit.to_string()));
                true
            });
            action_push::check_queue(server, entry, events).await?;
        }
        events.observed.continuity = action_push::continuity(entry, &view, updates, plan);
        if principal.import_grant().is_none() {
            events.observed.pulls = action_push::changes(server, entry, &view, updates);
        }
    }
    if let Some(fence) = &mut mutation.fence {
        let plan = prepared.plan();
        fence.kept = attempt.tips;
        fence
            .kept
            .retain(|_, root| plan.refs().contains_key(&root.name));
    }
    let changed_path_hashes = prepared.plan().changed_path_hashes().clone();
    mutation.linear_history = Some(prepared.plan().linear_history().clone());
    mutation.rewritten_refs = prepared.plan().rewritten_refs().clone();
    mutation.check_policy(&policy, view.head(), actor)?;
    let dependency_limits = dependency_limits();
    let pointers = prepared.plan().pointers();
    let source = match &input.publication {
        Publication::ForkSync { source, .. } => Some(Arc::clone(source)),
        Publication::PullRequest(pull) => pull.head_repository.clone(),
        Publication::BranchUpdate(update) => update.upstream.clone(),
        _ => match principal.import_grant() {
            Some(grant) => grant.fork_source(server).await?,
            None => None,
        },
    };
    let artifacts = if let Some((source_id, source_view)) = &input.source_view {
        let source = source
            .filter(|source| source.id == *source_id)
            .ok_or(ReceiveError::NotFound)?;
        super::fork_lfs::copy(
            server,
            principal,
            entry,
            &source,
            pointers,
            dependency_limits.max_dependencies,
            cancel,
        )
        .await?;
        prepared
            .upload_capsule_from_shared_source(
                &view,
                source.layout.repo_prefix(),
                source_view,
                dependency_limits,
                cancel,
            )
            .await
    } else {
        prepared
            .upload_capsule(&view, dependency_limits, cancel)
            .await
    }
    .map_err(validate::map_error)?;
    // Its files and indexes would stay for as long as the push waits for its commit.
    drop(prepared);
    let plan = attempt.plan_id.as_deref();
    let keeps_tips = mutation.fence.as_ref().is_some_and(|f| !f.kept.is_empty());
    let outcome = if logged {
        Box::pin(async move {
            let mut locks = None;
            if let Some(turn) = &mut mutation.log {
                let lenders = artifacts.lenders();
                let lenders = lenders.map(|(_, lender)| lender.to_owned());
                turn.hold(lenders.collect(), cancel).await?;
                // A lock change waits for this push, or this push sees it.
                if !changed_path_hashes.is_empty() {
                    let read = entry.push_log.lfs_locks(entry, turn.epoch(), cancel);
                    locks = Some(read.await?);
                }
            }
            if let Some(locks) = locks.as_deref().and_then(Option::as_ref) {
                check_locks(principal, &changed_path_hashes, &locks.records)?;
            }
            commit_authorized(server, principal, entry, artifacts, mutation, plan, cancel).await
        })
        .await
    } else if let Some(candidate) = attempt.batch.filter(|_| {
        mutation.initial_head.is_none() && !keeps_tips && !changed_path_hashes.is_empty()
    }) {
        Box::pin(
            candidate.run(server, entry, cancel, move |ticket, locks, scoped| {
                Box::pin(async move {
                    check_locks(principal, &changed_path_hashes, &locks)?;
                    keep_replaced(server, entry, &mutation).await?;
                    if let Some(fence) = &mut mutation.fence {
                        fence.ticket = Some(ticket);
                    }
                    commit_authorized(server, principal, entry, artifacts, mutation, plan, &scoped)
                        .await
                })
            }),
        )
        .await
    } else {
        let _turn = publication_turn(entry, cancel).await?;
        keep_replaced(server, entry, &mutation).await?;
        if changed_path_hashes.is_empty() {
            commit_prepared(server, principal, entry, artifacts, mutation, plan, cancel).await
        } else {
            // Lock endpoints take this lease for every mutation. Keep the final lock
            // read and journal commit together so replicas cannot create a lock between them.
            crab_remote::publication::with_internal_lease(
                &entry.store,
                &entry.layout,
                LFS_LOCKS_RESOURCE,
                input.publication.lease_ttl(),
                cancel,
                move |lease_cancel| async move {
                    let locks = active_locks(entry, &lease_cancel).await?;
                    check_locks(principal, &changed_path_hashes, &locks)?;
                    commit_prepared(
                        server,
                        principal,
                        entry,
                        artifacts,
                        mutation,
                        plan,
                        &lease_cancel,
                    )
                    .await
                },
            )
            .await
        }
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(ReceiveError::Locked) if request.report_status => {
            super::fence::confirm_owner(server, principal).await?;
            let mut bytes = Vec::new();
            receive_wire::report(
                &mut bytes,
                request,
                None,
                Some("path is locked by another user"),
            )?;
            return Ok(bytes);
        }
        Err(error) => return Err(error),
    };
    if let crab_remote::prepare::CapsuleCommitOutcome::Indeterminate { source, .. } = outcome {
        // Storage admission and the last check of access precede the decision. Only
        // these typed refusals prove that the Repository Cell accepted none.
        let source = match *source {
            crab_write::WriteError::PublicationAuthority(error) => {
                if matches!(
                    error.downcast_ref::<crate::billing::Error>(),
                    Some(crate::billing::Error::StorageLimit)
                ) {
                    return Err(ReceiveError::RefRule("Organization storage limit exceeded"));
                }
                match error.downcast::<ReceiveError>() {
                    Ok(refused) => return Err(*refused),
                    Err(error) => crab_write::WriteError::PublicationAuthority(error),
                }
            }
            source => source,
        };
        // The deterministic native plan can recover a committed receipt after
        // transport loss, but an absent receipt is not proof of rejection.
        return Err(ReceiveError::Write(source));
    }
    if let Some(history) = history {
        server.histories.keep(&entry.identity, history);
    }
    let urgent = logged
        && (view.capsule_count()? + 1 >= LOGGED_CHECKPOINTS
            || view.frontier_bytes() >= maintenance::DUE_BYTES
            || request
                .updates
                .iter()
                .any(|update| view.ref_capsule_count(&update.name) + 1 >= LOGGED_CHECKPOINT));
    let trigger = if defer_readiness {
        None
    } else if urgent {
        Some(MaintenanceTrigger::Checkpoint)
    } else {
        Some(maintenance_after(entry, &request.updates, logged))
    };
    let bytes = report_committed(server, entry, request, trigger, logged).await?;
    // The Cell decision can wake readers and maintenance immediately. Hold
    // the wire reply until a standalone CLI can recover the push as well.
    if let Some(installation) = installation {
        installation.confirm(cancel).await?;
    }
    // Imports, cross-repository copies and initial HEAD retargets can
    // involve writes outside this capsule's visibility proof. Pushes in the
    // log share a pin that outlives them.
    if input.wire && !logged && !defer_readiness && principal.import_grant().is_none() && has_branch
    {
        writers.mark_committed();
    }
    Ok(bytes)
}

async fn recover_native_plan(
    server: &Server,
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
    plan_id: &str,
    recovery: Recovery,
    original: ReceiveError,
) -> Result<Vec<u8>> {
    match committed_plan(entry, &request.updates, plan_id).await {
        Ok(true) => (),
        Ok(false) => return Err(original),
        Err(error) => {
            tracing::warn!(%plan_id, %error, "native receive plan reconciliation was inconclusive");
            return Err(original);
        }
    }
    if matches!(recovery, Recovery::ConsiderRepeat) {
        require_fresh_native_attempt(entry, request).await?;
    }
    let trigger = (!matches!(recovery, Recovery::DeferReadiness))
        .then(|| maintenance_after(entry, &request.updates, false));
    report_committed(server, entry, request, trigger, false).await
}

/// Maintenance that a publication of these refs needs.
///
/// Logged pushes come too often for a rebuild each. A reader that needs an index of
/// new refs asks for its repair.
fn maintenance_after<'a>(
    entry: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
    logged: bool,
) -> MaintenanceTrigger<'a> {
    if logged || (entry.owning_organization().is_none() && is_branch_update(updates)) {
        MaintenanceTrigger::BranchMove
    } else {
        MaintenanceTrigger::Repair
    }
}

async fn report_committed(
    server: &Server,
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
    maintenance: Option<MaintenanceTrigger<'_>>,
    logged: bool,
) -> Result<Vec<u8>> {
    // The decision is final. Logged callers still have to confirm installation
    // before sending these bytes to Git.
    // Fresh Git reads verify their own snapshot and the maintenance worker
    // opens its own view, so reopening here only prolongs the writer leases.
    entry.invalidate().await;
    if let Some(trigger) = maintenance
        && let Err(error) = entry.schedule_maintenance(server, trigger).await
    {
        tracing::warn!(repository = %entry.id, ?error, "committed Git maintenance pending");
    }
    // The reply of a push may have started before it committed, or its client may be
    // gone, so no response can wake the webhook sender for it. The log does so itself,
    // and only for a push that queued deliveries.
    if !logged {
        webhooks::wake(server, entry);
    }
    report_success(request)
}

fn report_success(request: &receive_wire::ReceiveRequest) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if request.report_status {
        receive_wire::report(&mut bytes, request, None, None)?;
    }
    Ok(bytes)
}

async fn require_fresh_native_attempt(
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
) -> Result<()> {
    if !request
        .updates
        .iter()
        .any(|update| update.old.is_some() && update.name.starts_with("refs/heads/"))
    {
        return Ok(());
    }
    let names: BTreeSet<_> = request
        .updates
        .iter()
        .map(|update| update.name.clone())
        .collect();
    let view = entry.ref_view_for_refs(&names).await?;
    if request.updates.iter().any(|update| {
        view.refs().get(&update.name).map(String::as_str)
            != update.old.map(|oid| oid.to_string()).as_deref()
    }) {
        return Ok(());
    }
    if request.updates.iter().any(|update| {
        update.old.is_some() && !view.visible_ref_transactions().contains_key(&update.name)
    }) {
        return Err(ReceiveError::BranchChanged);
    }
    // A committed request's old tips can become live again after a rewrite.
    // A new publication must bind the incarnations that are live now.
    let transactions = names
        .into_iter()
        .map(|name| {
            let transaction = view.visible_ref_transactions().get(&name).cloned();
            (name, transaction)
        })
        .collect();
    Err(ReceiveError::NativeRepeat(Box::new(NativeRepeat {
        epoch: view.root_snapshot().record().root().ref_epoch().to_owned(),
        transactions,
    })))
}

fn matches_file_update(
    update: &crab_git::receive_plan::RefUpdate,
    intended: &crate::cells::repository::file_commands::Intended,
) -> bool {
    update.name == intended.reference
        && update.old.map(|oid| oid.to_string()) == intended.old
        && update.new.map(|oid| oid.to_string()).as_deref() == Some(intended.new.as_str())
}

async fn authorize_file_command(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    binding: &crate::cells::repository::file_commands::Binding,
) -> Result<()> {
    let fresh = server
        .repositories
        .by_id(binding.repository)
        .ok_or(ReceiveError::NotFound)?;
    let actor = principal.identity().ok_or(ReceiveError::Forbidden)?;
    let catalog = server.catalog().ok_or(ReceiveError::NotFound)?;
    let (document, _) = catalog
        .load_snapshot()
        .await
        .map_err(crate::app::repository_access_error)?;
    let placement = document
        .repository_by_id(binding.repository)
        .ok_or(ReceiveError::NotFound)?;
    if entry.id != binding.repository
        || fresh.ownership_epoch != binding.target.ownership_epoch
        || fresh.identity.placement_generation() != binding.target.placement_generation
        || placement.prefix != binding.target.prefix
        || placement.ownership_epoch != binding.target.ownership_epoch
        || placement.placement_generation != binding.target.placement_generation
        || entry.config.prefix != fresh.config.prefix
        || actor.issuer != binding.actor.issuer
        || actor.subject != binding.actor.subject
    {
        return Err(ReceiveError::NotFound);
    }
    if !crate::app::membership(server, principal, &fresh)
        .await?
        .principal
        .can_write(fresh.id)
    {
        return Err(ReceiveError::Forbidden);
    }
    if settings::load_lifecycle(server, &fresh).await?.archived {
        return Err(ReceiveError::Archived);
    }
    Ok(())
}

pub(crate) async fn file_command_committed(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    binding: &crate::cells::repository::file_commands::Binding,
    intended: &crate::cells::repository::file_commands::Intended,
) -> Result<bool> {
    authorize_file_command(server, principal, entry, binding).await?;
    frozen_file_committed(server, entry, binding, intended).await
}

// Recovery matches the historical command against the installed placement.
// Checking a receipt must never grant the caller the actor's publication rights.
pub(crate) async fn frozen_file_committed(
    server: &Server,
    entry: &Repository,
    binding: &crate::cells::repository::file_commands::Binding,
    intended: &crate::cells::repository::file_commands::Intended,
) -> Result<bool> {
    if binding.plan().map_err(crate::app::Error::Cell)? != intended.plan_id {
        return Err(ReceiveError::Request(
            "File-command plan differs from its original binding",
        ));
    }
    let parse = |s: &str| {
        gix_hash::ObjectId::from_hex(s.as_bytes())
            .map_err(|_| ReceiveError::Request("Invalid frozen file-command OID"))
    };
    let update = crab_git::receive_plan::RefUpdate {
        name: intended.reference.clone(),
        old: intended.old.as_deref().map(parse).transpose()?,
        new: Some(parse(&intended.new)?),
    };
    let generation = entry.identity.placement_generation();
    if binding.target.placement_generation == generation {
        return committed_plan(entry, &[update], &intended.plan_id).await;
    }
    if binding.repository != entry.id
        || binding.kind != crate::cells::repository::file_commands::Kind::Lance
        || binding.target.placement_generation > generation
    {
        return Err(ReceiveError::NotFound);
    }
    // A storage move copies immutable evidence verbatim. The frozen prefix
    // identifies the receipt, but must never select the store or a repair key.
    let original = server
        .catalog()
        .ok_or(ReceiveError::NotFound)?
        .root()
        .repository_prefix(&binding.target.prefix)
        .map_err(|_| ReceiveError::Request("Invalid frozen repository prefix"))?;
    let Some(receipt) = crab_metadata::capsule_protocol::read_copied_capsule_plan_receipt(
        &entry.store,
        &entry.layout,
        &intended.plan_id,
        &original,
    )
    .await?
    else {
        return Ok(false);
    };
    let edits = super::requested_edits(entry.id, &intended.plan_id, receipt.transaction().edits());
    matches_transaction(&[update], edits.into_iter())
}

pub(super) async fn committed_plan(
    entry: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
    plan_id: &str,
) -> Result<bool> {
    Ok(committed_transaction(entry, updates, plan_id)
        .await?
        .is_some())
}

async fn committed_transaction(
    entry: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
    plan_id: &str,
) -> Result<Option<String>> {
    let Some(receipt) = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
        &entry.store,
        &entry.layout,
        plan_id,
    )
    .await?
    else {
        return Ok(None);
    };
    let edits = super::requested_edits(entry.id, plan_id, receipt.transaction().edits());
    matches_transaction(updates, edits.into_iter())?;
    Ok(Some(receipt.transaction().id()?))
}

/// Whether the repository can know every new tip of these updates.
///
/// Most pushes that find other refs than they expect lost a race, and their commits
/// are unknown here. None of them has to search for an earlier attempt.
async fn may_have_committed(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    updates: &[crab_git::receive_plan::RefUpdate],
) -> Result<bool> {
    let tips = updates.iter().filter_map(|update| update.new);
    let tips = tips.map(|tip| <[u8; 20]>::try_from(tip.as_bytes()));
    let tips = tips.collect::<std::result::Result<Vec<_>, _>>();
    match (tips, view.git_visibility().await?) {
        (Ok(tips), VisibilityReconciliation::Paged(closures)) => {
            Ok(!closures.may_hold(&tips).await?.contains(&false))
        }
        _ => Ok(true),
    }
}

/// Whether an earlier attempt at this wire request committed, in the log or directly.
async fn committed_request(
    server: &Server,
    entry: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
    original: &str,
) -> Result<bool> {
    let logged = push_log::find_request(server, entry, original).await?;
    Ok(logged.is_some() || committed_plan(entry, updates, original).await?)
}

fn matches_transaction<'a>(
    updates: &[crab_git::receive_plan::RefUpdate],
    edits: impl Iterator<Item = &'a crab_metadata::capsule_protocol::CapsuleRefEdit>,
) -> Result<bool> {
    let receipt_updates = edits
        .map(|edit| (edit.ref_name(), (edit.expected_old(), edit.new_oid())))
        .collect::<BTreeMap<_, _>>();
    if updates.len() != receipt_updates.len()
        || updates.iter().any(|update| {
            let expected_old = update.old.map(|oid| oid.to_string());
            let new_oid = update.new.map(|oid| oid.to_string());
            receipt_updates
                .get(update.name.as_str())
                .is_none_or(|(receipt_old, receipt_new)| {
                    *receipt_old != expected_old.as_deref() || *receipt_new != new_oid.as_deref()
                })
        })
    {
        return Err(ReceiveError::Request(
            "Publication receipt does not match the ref update",
        ));
    }
    Ok(true)
}

async fn committed_pull_branch(
    server: &Server,
    entry: &Repository,
    updates: &[crab_git::receive_plan::RefUpdate],
    edit: &super::PullBranchPublication,
) -> Result<bool> {
    if !committed_plan(entry, updates, &edit.plan_id).await? {
        return Ok(false);
    }
    if let [update] = updates
        && update.new.is_none()
        && edit.upstream.id == entry.id
    {
        crate::api::stacked_pulls::validate_replay(server, entry, &update.name, edit).await?;
    }
    Ok(true)
}

pub(super) async fn active_locks(
    entry: &Repository,
    cancel: &CancellationToken,
) -> Result<Vec<crab_lfs::LockRecord>> {
    check_cancelled(cancel)?;
    let manager = LfsLockManager::lfs(entry.store.clone(), &entry.config.prefix);
    let locks = tokio::select! {
        () = cancel.cancelled() => return Err(ReceiveError::Cancelled),
        result = manager.list_page(None, None, None, MAX_ACTIVE_LFS_LOCKS + 1) => result?,
    };
    if locks.len() > MAX_ACTIVE_LFS_LOCKS {
        return Err(ReceiveError::LfsLockLimit);
    }
    Ok(locks)
}

fn check_locks(
    principal: &Principal,
    changed_path_hashes: &BTreeSet<[u8; 32]>,
    locks: &[crab_lfs::LockRecord],
) -> Result<()> {
    let subject = principal.identity().ok_or(ReceiveError::Forbidden)?.subject;
    if locks.iter().any(|lock| {
        lock.owner != subject
            && changed_path_hashes.contains(blake3::hash(lock.path.as_bytes()).as_bytes())
    }) {
        return Err(ReceiveError::Locked);
    }
    Ok(())
}

async fn commit_prepared(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    artifacts: crab_remote::prepare::CapsuleArtifacts,
    mutation: RefMutation<'_>,
    plan_id: Option<&str>,
    cancel: &CancellationToken,
) -> Result<crab_remote::prepare::CapsuleCommitOutcome> {
    let checks_ruleset_policy = matches!(mutation.publication, Publication::PullRequest(_))
        || mutation.updates.iter().any(|update| {
            update.name.starts_with("refs/heads/") || update.name.starts_with("refs/tags/")
        });
    let related = match mutation.publication {
        Publication::ForkSync { source, .. } => Some(source.as_ref()),
        Publication::BranchUpdate(branch) => branch.upstream.as_deref(),
        Publication::PullRequest(pull) => pull.head_repository.as_deref(),
        Publication::PullBranch(edit) if edit.upstream.id != entry.id => {
            Some(edit.upstream.as_ref())
        }
        Publication::PullBranch(edit) => Some(edit.source.as_ref()),
        _ => None,
    };
    // The policy and LFS leases nest this callback. Boxing it leaves room
    // for object-store I/O on a default debug worker stack.
    let lease_ttl = mutation.publication.lease_ttl();
    let commit = |cancel| {
        Box::pin(async move {
            commit_authorized(
                server, principal, entry, artifacts, mutation, plan_id, &cancel,
            )
            .await
        })
    };
    if checks_ruleset_policy && let Some(related) = related {
        // Visibility, ownership and related-source authorization can change
        // independently. Hold both actual policy owners through the final check.
        settings::with_related_ruleset_leases(
            server,
            settings::RulesetScope::Repository(entry),
            settings::RulesetScope::Repository(related),
            lease_ttl,
            cancel,
            commit,
        )
        .await
    } else if checks_ruleset_policy {
        settings::with_ruleset_lease_for(
            server,
            settings::RulesetScope::Repository(entry),
            lease_ttl,
            cancel,
            commit,
        )
        .await
    } else {
        commit(cancel.clone()).await
    }
}

async fn commit_authorized(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    mut artifacts: crab_remote::prepare::CapsuleArtifacts,
    mut mutation: RefMutation<'_>,
    plan_id: Option<&str>,
    cancel: &CancellationToken,
) -> Result<crab_remote::prepare::CapsuleCommitOutcome> {
    check_cancelled(cancel)?;
    let mut log = mutation.log.take();
    if let Publication::FileCommand(file) = mutation.publication {
        authorize_file_command(server, principal, entry, &file.binding).await?;
        if mutation.updates.len() != 1 || !matches_file_update(&mutation.updates[0], &file.intended)
        {
            return Err(ReceiveError::Request(
                "File-command publication differs from its frozen update",
            ));
        }
    }

    // Pack preparation can outlive a grant. Revalidate while the ref lease is
    // held so a permission downgrade cannot use an earlier request snapshot.
    // A logged push holds no lease. It has to commit before `granted` expires.
    // A revocation waits for both, so check the credential before `granted` starts.
    readmit(server, principal).await?;
    let (current, mut granted) = if log.is_some() {
        writer(server, principal, entry).await?
    } else {
        let granted = Authority::begin();
        let current = crate::app::membership(server, principal, entry).await?;
        if !current.principal.can_write(entry.id) {
            return Err(ReceiveError::Forbidden);
        }
        (current, granted)
    };
    let upstream = match mutation.publication {
        Publication::ForkSync { source, .. } => Some(source.as_ref()),
        Publication::BranchUpdate(branch) => branch.upstream.as_deref(),
        _ => None,
    };
    if let Some(upstream) = upstream {
        crate::app::require_related_read(server, &current.principal, entry, upstream).await?;
    }
    let identity = principal.identity().ok_or(ReceiveError::Forbidden)?;
    // The append of a logged push checks the repository's lifecycle itself.
    if log.is_none()
        && principal.import_grant().is_none()
        && crate::repository::settings::load_lifecycle(server, entry)
            .await
            .map_err(|error| ReceiveError::Settings(Box::new(error)))?
            .archived
    {
        return Err(ReceiveError::Archived);
    }
    // A mirror's refs follow its upstream through the import path, never a push.
    if entry.mirror.is_some() {
        return Err(ReceiveError::RefRule(super::READ_ONLY_MIRROR));
    }
    if let Publication::IssueBranch(branch) = mutation.publication {
        crate::repository::development_branches::authorize(server, entry, principal, branch)
            .await?;
    }
    let closure_default = if tracks_issue_closures(server, principal, mutation.updates) {
        Some(entry.default_ref().await?)
    } else {
        None
    };
    let closing_ref = if let Some(default_ref) = &closure_default {
        let update = updated_default(mutation.updates, default_ref);
        if update != mutation.closing_ref {
            return Err(ReceiveError::DefaultBranchChanged);
        }
        update
    } else {
        None
    };
    let bypassed = if !matches!(mutation.publication, Publication::PullRequest(_)) {
        let policy = if principal.import_grant().is_some() {
            Arc::new(settings::import_ref_policy(server, entry).await?)
        } else if let Some(turn) = &log {
            settings::with_inherited(server, entry, turn.rules()).await?
        } else {
            Arc::new(settings::load_ref_policy(server, entry).await?)
        };
        let default_ref = match &closure_default {
            Some(reference) => reference.clone(),
            None => policy.default_ref(entry).await?,
        };
        let organization_teams = policy.organization_teams(server, &current).await?;
        let actor = current
            .bypass_context(entry.id)
            .organization_teams(organization_teams.as_deref());
        mutation.check_policy(&policy, &default_ref, actor)?
    } else {
        Default::default()
    };
    if let Publication::PullRequest(pull) = mutation.publication {
        let [update] = mutation.updates else {
            return Err(ReceiveError::Request(
                "Pull request merges require a single ref edit",
            ));
        };
        if let Some(candidate) = &pull.candidate {
            crate::api::authorize_merge_candidate(server, entry, pull, candidate).await?;
        } else {
            // Preserve the linked-issue closure when branch Git publication
            // finished before its issue-side receipt was acknowledged.
            crate::repository::development_branches::recover_for_pull(server, entry, pull.number)
                .await?;
            crate::repository::development_branches::promotion::finish(server, entry, pull.number)
                .await?;
            let linear = mutation
                .linear_history
                .as_ref()
                .and_then(|status| status.get(&update.name))
                .copied();
            crate::api::authorize_merge_publication(
                server, entry, &current, pull, plan_id, update, linear,
            )
            .await
            .map_err(|error| ReceiveError::Settings(Box::new(error)))?;
        }
    }
    if let Publication::ReviewSuggestions(suggestion) = mutation.publication {
        let [update] = mutation.updates else {
            return Err(ReceiveError::Request(
                "Review suggestions require a single branch update",
            ));
        };
        crate::api::authorize_suggestion_publication(
            server,
            entry,
            &current.principal,
            suggestion,
            &update.name,
        )
        .await?;
    }
    if let Publication::BranchUpdate(branch) = mutation.publication {
        let [update] = mutation.updates else {
            return Err(ReceiveError::Request(
                "Branch updates require a single ref edit",
            ));
        };
        crate::api::authorize_branch_update(server, entry, branch, &update.name).await?;
    }
    if let Publication::PullBranch(edit) = mutation.publication {
        let [update] = mutation.updates else {
            return Err(ReceiveError::Request(
                "Pull request branch actions require one ref edit",
            ));
        };
        crate::api::authorize_pull_branch(
            server,
            entry,
            edit,
            update,
            &current.principal,
            mutation.stack,
            cancel,
        )
        .await?;
    }
    if let Some(deletions) = mutation.native_deletions {
        Box::pin(deletions.apply(server, entry, &current.principal, cancel)).await?;
    }
    if let Some(plan) = plan_id
        && log.is_none()
        && sends_publication_webhook(server, principal, entry, mutation.updates)
    {
        // Reserve before publication so a process loss after the ref CAS
        // cannot lose the event. Delivery requires the exact plan receipt.
        Box::pin(webhooks::reserve_publication(
            server,
            entry,
            plan,
            mutation.updates,
        ))
        .await?;
    }
    let mut closing_publication = None;
    let mut closure = None;
    if let Some(update) = closing_ref {
        let pull = match mutation.publication {
            Publication::PullRequest(pull) if pull.candidate.is_none() => Some(pull.number),
            _ => None,
        };
        let cross = commit_closures::capture(
            server,
            entry,
            &current.principal,
            pull,
            std::mem::take(&mut mutation.qualified_closing_issues),
        )
        .await?;
        if log.is_some() && cross.is_some() {
            // Closing issues in other repositories needs the organization's lease.
            return Err(ReceiveError::Direct);
        }
        if !mutation.closing_issues.is_empty() || cross.is_some() {
            let plan = plan_id.ok_or(ReceiveError::Request(
                "Missing issue closure publication plan",
            ))?;
            let publication = commits::Publication {
                plan: plan.to_owned(),
                reference: update.name.clone(),
                before: update.old.map(|old| old.to_string()),
                after: update.new.ok_or(ReceiveError::BranchChanged)?.to_string(),
            };
            let reservation = commits::Reservation {
                publication: publication.clone(),
                actor: (&identity).into(),
                issues: std::mem::take(&mut mutation.closing_issues),
                cross,
            };
            if log.is_some() {
                closure = Some(reservation);
            } else if commit_closures::reserve(server, entry, reservation).await? {
                closing_publication = Some(publication);
            }
        }
    }
    let mut hints = Hints::default();
    if let Some(plan) = plan_id
        && matches!(
            mutation.publication,
            Publication::NativePush | Publication::FileCommand(_)
        )
        && principal.import_grant().is_none()
        && principal.automation_credential().is_none()
    {
        let default = if entry.forked_from.is_none() {
            mutation
                .initial_head
                .as_ref()
                .map(|(_, _, head)| head.as_str())
                .or(closure_default.as_deref())
        } else {
            None
        };
        hints.recent = super::recent_pushes::candidate(&identity, plan, mutation.updates, default);
    }
    if let Some(plan) = plan_id {
        match super::push_attribution::prepare(
            server,
            principal,
            &mut artifacts,
            plan,
            mutation.previous,
            mutation.updates,
        ) {
            Ok(attribution) => hints.attribution = attribution,
            Err(error) => {
                tracing::warn!(repository = %entry.id, ?error, "Git push attribution was not prepared")
            }
        }
    }
    if let Some(attribution) = &mut hints.attribution {
        let auto_merge = log.as_ref().map(Turn::auto_merge);
        let until =
            super::push_attribution::authorize(server, entry, principal, attribution, auto_merge);
        granted = granted.min(Box::pin(until).await);
    }
    // Other publication paths have no group command. Persist their hints
    // before visibility so a lost response cannot erase a successful push.
    if log.is_none()
        && mutation
            .fence
            .as_ref()
            .is_none_or(|fence| fence.ticket.is_none())
    {
        if let Some(recent) = hints.recent.take() {
            super::recent_pushes::record(server, entry, recent).await;
        }
        if let Some(attribution) = hints.attribution.take()
            && let Err(error) = super::push_attribution::record(server, entry, attribution).await
        {
            tracing::warn!(repository = %entry.id, ?error, "Git push attribution was not recorded");
        }
    }
    let lease_ttl = mutation.publication.lease_ttl();
    let outcome = if let Some(turn) = &mut log {
        let plan = plan_id.ok_or(ReceiveError::Request("Logged push requires a plan"))?;
        let authorization = Authorization {
            server,
            principal,
            entry,
            mutation: &mutation,
            default_ref: entry.default_ref().await?,
        };
        let authorization = &authorization;
        let webhooks = webhooks::audience(server, entry);
        let heads = turn.current()?;
        let replaces = mutation.replaces();
        let mut appended = None;
        let slot = &mut appended;
        let outcome = Box::pin(artifacts.commit_logged(
            plan,
            &heads,
            cancel,
            |transaction, logged| async move {
                let push = Push {
                    transaction,
                    logged,
                    hints,
                    closure,
                    webhooks,
                    replaces,
                };
                let commit = turn
                    .append(server, entry, push, cancel, authorization, granted)
                    .await;
                let accepted = matches!(commit, Ok(Commit::Accepted(_) | Commit::Recovered));
                *slot = Some(commit);
                if accepted {
                    Ok(())
                } else {
                    Err(crab_write::WriteError::Cancelled)
                }
            },
        ))
        .await;
        match appended {
            Some(Ok(Commit::Direct)) => return Err(ReceiveError::Direct),
            Some(Ok(Commit::Moved(hold))) => return Err(ReceiveError::Moved(hold)),
            Some(Err(error)) => return Err(error),
            Some(Ok(Commit::Accepted(proof))) => *mutation.installation = Some(proof),
            Some(Ok(Commit::Recovered)) | None => {}
        }
        outcome
    } else if let Some(fence) = &mutation.fence
        && fence.ticket.is_some()
    {
        let plan = plan_id.ok_or(ReceiveError::Request("Grouped push requires a plan"))?;
        let writers = mutation.writers;
        Box::pin(artifacts.commit_group_member(
            &entry.git_activations,
            plan,
            cancel,
            |prepared| async move {
                let proposal = fence::Proposal::Group(Box::new((prepared, hints)));
                if fence.decide(server, entry, writers, proposal).await? {
                    Ok(())
                } else {
                    Err(crab_write::WriteError::Cancelled)
                }
            },
        ))
        .await
    } else if let Some(fence) = &mutation.fence {
        let authority = fence.publication_authority(server, entry, mutation.writers);
        let outcome = artifacts
            .commit_authorized(plan_id, lease_ttl, cancel, Some(authority))
            .await;
        if matches!(
            &outcome,
            Ok(crab_remote::prepare::CapsuleCommitOutcome::Committed { .. })
        ) {
            fence.finished(server, entry).await;
        }
        outcome
    } else {
        artifacts.commit(plan_id, lease_ttl, cancel).await
    }
    .map_err(validate::map_error)?;
    if let crab_remote::prepare::CapsuleCommitOutcome::Committed { transaction_id } = &outcome {
        if let Some(publication) = closing_publication {
            commit_closures::finish(server, entry, publication).await;
        }
        if !bypassed.is_empty() {
            tracing::info!(repository = %entry.id, %transaction_id, rulesets = ?bypassed, "Git publication used ruleset bypass");
        }
        if let Some((root, expected, branch)) = mutation.initial_head
            && let Some(oid) = mutation
                .updates
                .iter()
                .find(|update| update.name == branch)
                .and_then(|update| update.new)
            && let Err(error) = fence::retarget(
                server,
                entry,
                mutation.fence.as_ref(),
                mutation.writers,
                root,
                Head {
                    expected,
                    branch: branch.clone(),
                    oid: oid.to_string(),
                },
            )
            .await
        {
            // The ref transaction is committed. Acknowledge it even if HEAD needs repair.
            tracing::error!(%branch, %error, "first branch committed but HEAD retargeting failed");
        }
    }
    Ok(outcome)
}

fn dependency_limits() -> DependencyProofLimits {
    DependencyProofLimits {
        max_dependencies: super::MAX_POINTER_DEPENDENCIES,
        // Content is streamed; logical file sizes do not measure retained
        // memory or repository capacity. Bound metadata, workers and elapsed
        // time instead, while preserving full origin verification.
        max_total_file_bytes: u64::MAX,
        max_duration: super::REQUEST_BUDGET,
        lookup: crab_metadata::file_index_lookup::FileIndexLookupLimits {
            max_files: 1024,
            max_shard_visits: 4096,
            max_shard_bytes: 128 * 1024 * 1024,
            max_recipe_entries: 1_000_000,
        },
        content: PointerProofLimits {
            max_file_bytes: u64::MAX,
            max_shard_bytes: 128 * 1024 * 1024,
            max_xorb_bytes: 128 * 1024 * 1024,
            max_read_bytes: u64::MAX,
            max_chunks: 1_000_000,
            max_duration: super::REQUEST_BUDGET,
        },
    }
}

// Internal roots may add a server-built PR merge. Never accept ref names, packs,
// policy bypasses or a plan ID from the HTTP request.
pub(crate) struct ActionSource {
    plan: String,
    update: crab_git::receive_plan::RefUpdate,
}

impl ActionSource {
    pub(crate) fn capture(repo: &Repository, event: uuid::Uuid, commit: &str) -> Result<Self> {
        let prefix = format!("{}/{event}", crate::git::ACTIONS_EVENTS);
        let name = crate::git::actions_root(event, crate::git::ACTIONS_SOURCE);
        Self::new(&format!("{}:{prefix}:{commit}", repo.id), name, commit)
    }

    pub(crate) fn agent(key: crate::cells::agents::Key, commit: &str) -> Result<Self> {
        let name = crate::git::agent_root(key.session);
        Self::new(
            &format!("agent:{}:{name}:{commit}", key.repository),
            name,
            commit,
        )
    }

    /// Removes the root that `transaction` created.
    pub(crate) fn removal(root: &Root, transaction: &str) -> Result<Self> {
        let Root {
            repository,
            name,
            commit,
        } = root;
        // Cleanup has its own stable plan, so an unknown marker is never
        // resubmitted.
        let plan = format!("expire:{repository}:{name}:{transaction}");
        let mut source = Self::new(&plan, name.clone(), commit)?;
        source.update.old = source.update.new.take();
        Ok(source)
    }

    fn new(plan: &str, name: String, commit: &str) -> Result<Self> {
        let commit = gix_hash::ObjectId::from_hex(commit.as_bytes())
            .map_err(|_| ReceiveError::BranchChanged)?;
        Ok(Self {
            plan: blake3::hash(plan.as_bytes()).to_string(),
            update: crab_git::receive_plan::RefUpdate {
                name,
                old: None,
                new: Some(commit),
            },
        })
    }

    pub(crate) async fn receipt(&self, repo: &Repository) -> Result<Option<String>> {
        committed_transaction(repo, std::slice::from_ref(&self.update), &self.plan).await
    }

    // Capture and expiry must serialize against the same writers in the
    // same order. Only capture also needs the selected and default branches.
    pub(crate) async fn with_leases<T, Fut>(
        &self,
        server: &Server,
        repo: &Repository,
        names: BTreeSet<String>,
        operation: impl FnOnce(GcWriters, CancellationToken) -> Fut,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        crab_remote::publication::with_capsule_plan(
            &repo.store,
            &repo.layout,
            &self.plan,
            crate::storage_root::POLICY_LEASE_TTL,
            &server.cancellation,
            |scoped| self.with_ref_leases(server, repo, names, scoped, operation),
        )
        .await
    }

    // Receipt recovery still needs comparison and policy leases. A committed
    // plan can never reacquire publication admission or write another pack.
    pub(crate) async fn with_ref_leases<T, Fut>(
        &self,
        server: &Server,
        repo: &Repository,
        mut names: BTreeSet<String>,
        scoped: CancellationToken,
        operation: impl FnOnce(GcWriters, CancellationToken) -> Fut,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        names.insert(self.update.name.clone());
        crab_remote::publication::with_leases(
            &repo.store,
            &repo.layout,
            names,
            crate::storage_root::POLICY_LEASE_TTL,
            &scoped,
            |writers, scoped| async move {
                // Hidden Actions refs share the Repository's pending decision.
                // Match Git's ref → publication → policy order so a concurrent
                // push cannot try to recover this still-live source plan.
                let _turn = publication_turn(repo, &scoped).await?;
                settings::with_ruleset_lease(
                    server,
                    settings::RulesetScope::Repository(repo),
                    &scoped,
                    |cancel| operation(writers, cancel),
                )
                .await
            },
        )
        .await
    }

    // Caller holds the plan, source, destination and policy leases in that
    // order. Use the normal publication authority including billing and GC
    // pins, without synthesizing user push events for these internal refs.
    pub(crate) async fn publish(
        &self,
        server: &Server,
        repo: &Repository,
        fence: Option<&Fence>,
        writers: &GcWriters,
        cancel: &CancellationToken,
        objects: Vec<(gix_object::Kind, Vec<u8>)>,
    ) -> Result<String> {
        let (view, git) = repo
            .open_capsule_repository(server, repository_options(server)?, cancel)
            .await?;
        view.root().root().require_current_format()?;
        let visibility = view.git_visibility_index().await?;
        let (reservation, pack) = if objects.is_empty() {
            (server.local_staging.reserve(1, cancel)?, None)
        } else {
            let (reservation, pack) = super::generated_pack(server, objects, None, cancel).await?;
            (reservation, Some(pack))
        };
        let scratch = server.local_staging.scratch(Arc::new(reservation));
        let options = validate::options(
            repo.layout.clone(),
            None,
            1,
            BTreeSet::new(),
            None,
            BTreeSet::new(),
        );
        let prepared = crab_remote::prepare::prepare_capsule(
            git,
            visibility,
            scratch,
            pack,
            vec![self.update.clone()],
            BTreeMap::new(),
            cancel,
            options,
        )
        .await
        .map_err(validate::map_error)?;
        let artifacts = prepared
            .upload_capsule(&view, dependency_limits(), cancel)
            .await
            .map_err(validate::map_error)?;
        let authority = fence.map(|f| f.publication_authority(server, repo, writers));
        let outcome = artifacts
            .commit_authorized(Some(&self.plan), TTL, cancel, authority)
            .await
            .map_err(validate::map_error)?;
        repo.invalidate().await;
        if let crab_remote::prepare::CapsuleCommitOutcome::Indeterminate { source, .. } = outcome {
            return Err(ReceiveError::Write(*source));
        }
        if let Some(fence) = fence {
            fence.finished(server, repo).await;
        }
        self.receipt(repo)
            .await?
            .ok_or(ReceiveError::Request("Missing Actions source receipt"))
    }
}
