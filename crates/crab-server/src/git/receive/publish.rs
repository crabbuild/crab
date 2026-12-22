use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader},
    sync::{Arc, Mutex},
    time::Duration,
};

use crab_coordination::LFS_LOCKS_RESOURCE;
use crab_git::receive_wire;
use crab_lfs::LfsLockManager;
use crab_read::{dependency_proof::DependencyProofLimits, pointer_proof::PointerProofLimits};
use crab_remote::publication::{GcWriters, LeaseOptions};
use crab_remote_git::RepositoryOptions;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::{
    CandidatePublication, MERGE_CANDIDATE_PREFIX, PullPublication, ReceiveError, Result,
    check_cancelled,
    fence::{self, Fence},
    merge_candidate_ref, validate,
};
use crate::{
    auth::Principal,
    cells::repository::{
        collaboration::links::{commits, keywords},
        git_publication::Head,
    },
    repository::{MaintenanceTrigger, Repository, commit_closures, settings},
    server::{Server, webhooks},
};

pub(super) const TTL: Duration = Duration::from_secs(300);
const ICEBERG_LEASE_TTL: Duration = Duration::from_secs(30);
const MAX_ACTIVE_LFS_LOCKS: usize = 10_000;
const MAX_IMPORT_REF_UPDATES: usize = 100_000;
const MAX_IMPORT_COMMAND_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECEIVE_LOGICAL_OBJECTS: u64 = 5_000_000;
const MAX_RECEIVE_STORAGE_REQUESTS: u64 = 6_000_000;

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
            // Keyed catalog clients replay after owner loss. Live publishers
            // renew these leases, so recovery can use a shorter expiry.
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
            Self::NativePush => None,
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
        crab_read::capsule_protocol::CapsuleRepositoryView,
    )>,
    pub visibility_base: Option<(String, gix_hash::ObjectId)>,
    pub kind: Publication,
    /// Native Crab artifacts the pack's new pointers depend on.
    pub content: Option<crab_remote::prepare::PreparedContent>,
}

struct ReceiveInput {
    source_view: Option<(
        uuid::Uuid,
        crab_read::capsule_protocol::CapsuleRepositoryView,
    )>,
    pack: Option<BufReader<std::fs::File>>,
    plan_id: Option<String>,
    publication: Publication,
    visibility_bases: BTreeMap<String, (String, gix_hash::ObjectId)>,
    defer_readiness: bool,
    wire: bool,
    native_repeat: Option<Box<NativeRepeat>>,
    content: Option<crab_remote::prepare::PreparedContent>,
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
    capture: Option<ActionSource>,
    fence: Option<Fence>,
    directory: Arc<crate::local_disk::StagingDirectory>,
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
    directory: crate::local_disk::StagingDirectory,
    body_digest: [u8; 32],
    defer_readiness: bool,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let directory = Arc::new(directory);
    let path = directory.path().join("receive");
    let mut parsed = read_native_request(path.clone(), defer_readiness).await?;
    let (request, _) = &parsed;
    if request.updates.is_empty() {
        return Ok(vec![]);
    }
    let original = native_plan_id(key, principal, body_digest)?;
    let mut native_repeat: Option<Box<NativeRepeat>> = None;
    loop {
        let (request, input) = parsed;
        let first = native_repeat.is_none();
        let plan_id = native_repeat
            .as_ref()
            .map_or_else(|| Ok(original.clone()), |repeat| repeat.plan(&original))?;
        match run_request(
            server,
            principal,
            key,
            Arc::clone(&directory),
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
                content: None,
            },
            cancel,
        )
        .await
        {
            Err(ReceiveError::NativeRepeat(repeat)) if first => {
                parsed = read_native_request(path.clone(), defer_readiness).await?;
                native_repeat = Some(repeat);
            }
            result => return result,
        }
    }
}

async fn read_native_request(
    path: std::path::PathBuf,
    defer_readiness: bool,
) -> Result<(receive_wire::ReceiveRequest, BufReader<std::fs::File>)> {
    let (mut request, input) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut input = BufReader::new(std::fs::File::open(path)?);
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
    })
    .await??;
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
    let directory = server.local_staging.create(1, cancel).await?;
    let request = receive_wire::ReceiveRequest {
        updates: vec![update],
        report_status: false,
    };
    run_request(
        server,
        principal,
        key,
        Arc::new(directory),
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
            content: None,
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
    directory: crate::local_disk::StagingDirectory,
    pack: BufReader<std::fs::File>,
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
        report_status: false,
    };
    run_request(
        server,
        principal,
        key,
        Arc::new(directory),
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
            content: publication.content,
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
    directory: Arc<crate::local_disk::StagingDirectory>,
    request: receive_wire::ReceiveRequest,
    input: ReceiveInput,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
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
    let current = crate::app::membership(server, principal, &entry).await?;
    if !current.principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    let mut fence = if input.defer_readiness {
        // The import grant writes an unpublished destination under its job
        // lease. Its Repository Cell is prepared after Git snapshot verification.
        None
    } else {
        // Inherited organization policy and import grants have separate
        // authorities and cannot be captured by a single Repository Cell read.
        let native = input.wire
            && matches!(input.publication, Publication::NativePush)
            && principal.import_grant().is_none()
            && entry.organization.is_none()
            && entry.forked_from.is_none()
            && entry.owning_organization().is_none();
        // Native validation can overlap the previous group. The fence then
        // takes the publication turn only to recover pending work.
        Fence::start_for(server, Some(principal), &entry, cancel, native).await?
    };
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
        if let Some(plan) = plan
            && committed_plan(&entry, &request.updates, plan).await?
        {
            if consider_repeat {
                require_fresh_native_attempt(&entry, &request).await?;
            }
            return report_committed(server, &entry, &request, false).await;
        }
        match crate::api::stacked_pulls::native::plan(server, &entry, &request.updates, plan).await
        {
            Ok(deletions) => Some(deletions),
            Err(error) => return report_rejection(&request, error.into()),
        }
    } else {
        None
    };
    let plan_id = input.plan_id.clone().or_else(|| {
        if sends_publication_webhook(server, principal, &entry, &request.updates)
            || tracks_issue_closures(server, principal, &request.updates)
            || super::push_attribution::tracks(server, principal, &request.updates)
        {
            // A ref can be deleted and recreated with identical old and new
            // OIDs. Give an unplanned write its own receipt for this operation.
            Some(
                blake3::hash(uuid::Uuid::now_v7().as_bytes())
                    .to_hex()
                    .to_string(),
            )
        } else {
            None
        }
    });
    let mut capture = None;
    if let (Some(fence), Some(plan)) = (&mut fence, plan_id.as_deref())
        && let Some(push) = super::action_push::capture(
            server,
            &entry,
            principal,
            &input.publication,
            &request.updates,
            plan,
        )
        .await?
    {
        capture = Some(ActionSource::for_event(
            &entry,
            push.binding.submission,
            &push.commit,
            Some(&push.origin),
        )?);
        fence.push = Some(push);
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
    // Each member has one branch edit and no event. Captured roots and pull
    // request refreshes therefore need a decision of their own.
    let batch = (input.wire
        && capture.is_none()
        && super::action_push::refresh_policy(server, &entry).is_none()
        && plan_id.is_some()
        && matches!(input.publication, Publication::NativePush)
        && fence.is_some()
        && principal.import_grant().is_none()
        && entry.owning_organization().is_none()
        && matches!(request.updates.as_slice(), [update] if update.name.starts_with("refs/heads/")
            && update.old.is_some() && update.new.is_some()))
    .then(|| entry.git_batches.prepare());
    let attempt = PublishAttempt {
        batch,
        capture,
        fence,
        directory,
        plan_id: plan_id.clone(),
        stack,
        native_deletions,
    };
    let names: Vec<_> = request
        .updates
        .iter()
        .map(|update| update.name.clone())
        .chain(attempt.capture.iter().flat_map(ActionSource::names))
        .chain(
            attempt
                .stacks()
                .flat_map(crate::api::stacked_pulls::Stack::local_refs),
        )
        .chain(match &input.publication {
            Publication::NativePush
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
        Err(error) => report_rejection(request, error),
    }
}

fn report_rejection(
    request: &receive_wire::ReceiveRequest,
    error: ReceiveError,
) -> Result<Vec<u8>> {
    let reason = match &error {
        ReceiveError::Protected => Some("protected branch requires a pull request"),
        ReceiveError::RefRule(message) => Some(*message),
        ReceiveError::ActionsQueueFull => Some(super::ACTIONS_QUEUE_FULL),
        ReceiveError::Settings(error) => match error.as_ref() {
            crate::app::Error::StackedDeletionBlocked(message) => Some(*message),
            crate::app::Error::PullBranchInUse => {
                Some("an open pull request still uses the branch")
            }
            crate::app::Error::PullBranchChanged => {
                Some("the stacked pull requests changed; retry the push")
            }
            _ => None,
        },
        _ => None,
    };
    if let Some(reason) = reason.filter(|_| request.report_status) {
        let mut bytes = Vec::new();
        receive_wire::report(&mut bytes, &request.updates, None, Some(reason))?;
        Ok(bytes)
    } else {
        Err(error)
    }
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

async fn publish_attempt(
    server: &Server,
    principal: &Principal,
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
    input: ReceiveInput,
    attempt: PublishAttempt<'_>,
    writers: &GcWriters,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    check_cancelled(cancel)?;
    let current = crate::app::membership(server, principal, entry).await?;
    if !current.principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    if let Publication::PullBranch(edit) = &input.publication
        && committed_pull_branch(server, entry, &request.updates, edit).await?
    {
        // A later deletion or restoration does not reopen this action.
        return Ok(vec![]);
    }
    let defer_readiness = input.defer_readiness;
    let mut view = if attempt.batch.is_some() {
        entry.push_view().await?
    } else {
        Arc::new(entry.open_git_view().await?)
    };
    view.root().root().require_current_format()?;
    for _ in 0..2 {
        if request.updates.iter().all(|update| {
            view.ref_capsule_count(&update.name)
                < crate::repository::maintenance::FOREGROUND_CAPSULE_THRESHOLD
        }) {
            break;
        }
        entry.checkpoint_now(server, cancel).await?;
        view = Arc::new(entry.open_git_view().await?);
    }
    if request.updates.iter().any(|update| {
        view.ref_capsule_count(&update.name)
            >= crate::repository::maintenance::FOREGROUND_CAPSULE_THRESHOLD
    }) {
        return Err(crab_write::WriteError::Internal(
            "repository checkpoint could not bound the selected ref frontier".to_owned(),
        )
        .into());
    }
    let refs = view.refs().clone();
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
    let visibility = view.git_visibility_index().await?;
    let restored_pack = if let (Publication::PullBranch(edit), [update]) =
        (&input.publication, request.updates.as_slice())
        && let Some(commit) = update.new
    {
        crate::api::authorize_pull_branch(server, entry, edit, update, principal, None, cancel)
            .await?;
        if refs.contains_key(&update.name) {
            return Err(ReceiveError::BranchChanged);
        }
        super::fork_merge::restore_pack(&repository, &visibility, commit, cancel).await?
    } else {
        None
    };
    let pack = match restored_pack.as_ref() {
        Some(pack) if pack.size() <= super::MAX_BODY => {
            Some(BufReader::new(std::fs::File::open(pack.path())?))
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
    let closing_ref = tracks_issue_closures(server, principal, &request.updates)
        .then(|| updated_default(&request.updates, view.head()))
        .flatten();
    let mut mutation = RefMutation {
        fence: attempt.fence,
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
        settings::import_ref_policy(server, entry).await?
    } else if let Some(fence) = &mut mutation.fence
        && let Some(policy) = fence.preflight.take()
    {
        fence.policy = Some(policy.version());
        *policy
    } else {
        settings::load_ref_policy(server, entry).await?
    };
    let organization_teams = policy.organization_teams(server, &current).await?;
    let actor = current
        .bypass_context(entry.id)
        .organization_teams(organization_teams.as_deref());
    mutation.check_policy(&policy, view.head(), actor)?;
    if let Some(push) = mutation.fence.as_ref().and_then(|f| f.push.as_deref()) {
        super::action_push::check_queue(server, entry, push).await?;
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
    let default_branch = repository
        .refs()
        .head
        .as_ref()
        .map(|head| head.name.clone());
    let max_ref_updates = if defer_readiness {
        MAX_IMPORT_REF_UPDATES
    } else {
        // Private roots accompany the public commands. They must not
        // displace an otherwise valid command from a full atomic push.
        crab_git::receive_wire::MAX_COMMANDS
            + attempt
                .capture
                .as_ref()
                .map_or(0, |source| source.updates.len())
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
                    let message = String::from_utf8_lossy(message);
                    for number in keywords::numbers(&message) {
                        issues.entry(number).or_insert_with(|| oid.to_string());
                    }
                    if observe_qualified && message.contains('/') {
                        for target in
                            keywords::qualified_with_limit(&message, commits::MAX_CLOSURES + 1)
                        {
                            qualified.entry(target).or_insert_with(|| oid.to_string());
                        }
                    }
                    if issues.len() + qualified.len() > commits::MAX_CLOSURES {
                        return Err(crab_git::receive_plan::ReceivePlanError::Limit(
                            "closing issue references",
                        ));
                    }
                }
                Ok(())
            });
        (update.name.clone(), observe)
    });
    let scratch = server
        .local_staging
        .scratch(Arc::clone(&attempt.directory))?;
    // Internal refs share the public transaction and its ref/GC leases.
    // Keep auth, webhook and protocol acknowledgements on the original commands.
    let mut edits = request.updates.clone();
    if let Some(capture) = &attempt.capture {
        edits.extend_from_slice(&capture.updates);
    }
    let prepared = match crab_remote::prepare::prepare_capsule_with_commit_observer(
        repository.clone(),
        visibility,
        scratch,
        pack,
        edits,
        visibility_bases,
        cancel,
        options,
        commit_observer,
    )
    .await
    .map_err(validate::map_error)
    {
        Ok(prepared) => prepared,
        Err(
            error @ (ReceiveError::Pack(_) | ReceiveError::Graph(_) | ReceiveError::Request(_)),
        ) if request.report_status && error.staging_status().is_none() => {
            tracing::warn!(error = ?error, "Git receive validation rejected");
            let mut bytes = Vec::new();
            let unpack = matches!(error, ReceiveError::Pack(_)).then_some("incoming pack rejected");
            let reason = match &error {
                ReceiveError::Graph(crab_git::receive_plan::ReceivePlanError::Subtree {
                    source,
                }) => {
                    let message = source.to_string();
                    receive_wire::report(&mut bytes, &request.updates, unpack, Some(&message))?;
                    return Ok(bytes);
                }
                ReceiveError::Graph(crab_git::receive_plan::ReceivePlanError::Ref {
                    reason,
                    ..
                }) => *reason,
                ReceiveError::Graph(crab_git::receive_plan::ReceivePlanError::Limit(
                    "closing issue references",
                )) => "too many closing issue references",
                ReceiveError::Graph(crab_git::receive_plan::ReceivePlanError::NonFastForward {
                    ..
                }) => "non-fast-forward update rejected by ref policy",
                _ => "incoming refs or graph rejected",
            };
            receive_wire::report(&mut bytes, &request.updates, unpack, Some(reason))?;
            return Ok(bytes);
        }
        Err(error) => return Err(error),
    };
    let prepared = match &input.publication {
        Publication::FileCommand(file) => prepared
            .attach_literal_blobs(&file.literal_blobs)
            .map_err(validate::map_error)?,
        _ => prepared,
    };
    // Prepared Crab content uploads with this capsule, before the pointers
    // that depend on it become visible.
    let prepared = match input.content {
        Some(content) => prepared
            .attach_content(content)
            .map_err(validate::map_error)?,
        None => prepared,
    };
    (mutation.closing_issues, mutation.qualified_closing_issues) =
        std::mem::take(&mut *closing_issues.lock().map_err(|_| ReceiveError::Cancelled)?);
    let prepared = match mutation.fence.as_mut().and_then(|f| f.push.as_deref_mut()) {
        Some(push) => super::action_push::record_base(push, prepared),
        None => prepared,
    };
    let changed_path_hashes = prepared.plan().changed_path_hashes().clone();
    mutation.linear_history = Some(prepared.plan().linear_history().clone());
    mutation.rewritten_refs = prepared.plan().rewritten_refs().clone();
    mutation.check_policy(&policy, view.head(), actor)?;
    if let Some(fence) = mutation.fence.as_mut()
        && !defer_readiness
        && principal.import_grant().is_none()
        && let Some(branch) = super::action_push::refresh_policy(server, entry)
        && view.head() == branch.reference
        && crate::cells::unix_now_ms().map_err(crate::Error::from)? < branch.expires_ms
    {
        fence.pulls =
            super::action_push::changes(branch, refs.get(&branch.reference), &request.updates);
    }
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
    let plan = attempt.plan_id.as_deref();
    let outcome = if let Some(candidate) = attempt
        .batch
        .filter(|_| mutation.initial_head.is_none() && !changed_path_hashes.is_empty())
    {
        Box::pin(
            candidate.run(server, entry, cancel, move |ticket, locks, scoped| {
                Box::pin(async move {
                    check_locks(principal, &changed_path_hashes, &locks)?;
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
            let mut bytes = Vec::new();
            receive_wire::report(
                &mut bytes,
                &request.updates,
                None,
                Some("path is locked by another user"),
            )?;
            return Ok(bytes);
        }
        Err(error) => return Err(error),
    };
    if let crab_remote::prepare::CapsuleCommitOutcome::Indeterminate { source, .. } = outcome {
        // Storage admission precedes the publication pin. Only this typed
        // refusal proves no decision was dispatched to the Repository Cell.
        if let crab_write::WriteError::PublicationAuthority(error) = source.as_ref()
            && matches!(
                error.downcast_ref::<crate::billing::Error>(),
                Some(crate::billing::Error::StorageLimit)
            )
        {
            return Err(ReceiveError::RefRule("Organization storage limit exceeded"));
        }
        // The deterministic native plan can recover a committed receipt after
        // transport loss, but an absent receipt is not proof of rejection.
        return Err(ReceiveError::Write(*source));
    }
    let bytes = report_committed(server, entry, request, defer_readiness).await?;
    // Imports, cross-repository copies and initial HEAD retargets can
    // involve writes outside this capsule's visibility proof.
    if input.wire && !defer_readiness && principal.import_grant().is_none() && has_branch {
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
    let defer_readiness = matches!(recovery, Recovery::DeferReadiness);
    report_committed(server, entry, request, defer_readiness).await
}

async fn report_committed(
    server: &Server,
    entry: &Repository,
    request: &receive_wire::ReceiveRequest,
    defer_readiness: bool,
) -> Result<Vec<u8>> {
    // Every caller has durable visibility proof. Invalidate before replying.
    // Fresh Git reads verify their own snapshot and the maintenance worker
    // opens its own view, so reopening here only prolongs the writer leases.
    entry.invalidate().await;
    let trigger = match request.updates.as_slice() {
        [update]
            if entry.owning_organization().is_none()
                && update.name.starts_with("refs/heads/")
                && update.old.is_some()
                && update.new.is_some() =>
        {
            MaintenanceTrigger::BranchMove
        }
        _ => MaintenanceTrigger::Repair,
    };
    if !defer_readiness && let Err(error) = entry.schedule_maintenance(server, trigger).await {
        tracing::warn!(repository = %entry.id, ?error, "committed Git maintenance pending");
    }
    let mut bytes = Vec::new();
    if request.report_status {
        receive_wire::report(&mut bytes, &request.updates, None, None)?;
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
    committed_plan(entry, &[update], &intended.plan_id).await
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
    let edits = receipt.transaction().edits();
    let receipt_updates = super::requested_edits(entry.id, plan_id, edits)
        .into_iter()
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
    Ok(Some(receipt.transaction().id()?))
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
    mutation: RefMutation<'_>,
    plan_id: Option<&str>,
    cancel: &CancellationToken,
) -> Result<crab_remote::prepare::CapsuleCommitOutcome> {
    check_cancelled(cancel)?;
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
    let current = crate::app::membership(server, principal, entry).await?;
    if !current.principal.can_write(entry.id) {
        return Err(ReceiveError::Forbidden);
    }
    let upstream = match mutation.publication {
        Publication::ForkSync { source, .. } => Some(source.as_ref()),
        Publication::BranchUpdate(branch) => branch.upstream.as_deref(),
        _ => None,
    };
    if let Some(upstream) = upstream {
        crate::app::require_related_read(server, &current.principal, entry, upstream).await?;
    }
    let identity = principal.identity().ok_or(ReceiveError::Forbidden)?;
    if principal.import_grant().is_none()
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
            settings::import_ref_policy(server, entry).await?
        } else {
            settings::load_ref_policy(server, entry).await?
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
            mutation.qualified_closing_issues,
        )
        .await?;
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
            if commit_closures::reserve(
                server,
                entry,
                commits::Reservation {
                    publication: publication.clone(),
                    actor: (&identity).into(),
                    issues: mutation.closing_issues,
                    cross,
                },
            )
            .await?
            {
                closing_publication = Some(publication);
            }
        }
    }
    let mut hints = crate::cells::repository::git_publication::Hints::default();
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
        match Box::pin(super::push_attribution::prepare(
            server,
            entry,
            principal,
            &mut artifacts,
            plan,
            mutation.previous,
            mutation.updates,
        ))
        .await
        {
            Ok(attribution) => hints.attribution = attribution,
            Err(error) => {
                tracing::warn!(repository = %entry.id, ?error, "Git push attribution was not prepared")
            }
        }
    }
    // Other publication paths have no group command. Persist their hints
    // before visibility so a lost response cannot erase a successful push.
    if mutation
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
    let outcome = if let Some(fence) = &mutation.fence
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
    updates: Vec<crab_git::receive_plan::RefUpdate>,
}

impl ActionSource {
    pub(crate) fn capture(repo: &Repository, event: uuid::Uuid, commit: &str) -> Result<Self> {
        Self::for_event(repo, event, commit, None)
    }

    fn for_event(
        repo: &Repository,
        event: uuid::Uuid,
        commit: &str,
        origin: Option<&crate::cells::repository::actions::push::Origin>,
    ) -> Result<Self> {
        use crate::cells::repository::actions::push::Comparison;
        let parse = |oid: &str| {
            gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|_| ReceiveError::BranchChanged)
        };
        let target = parse(commit)?;
        // On a force push the previous tree may immediately lose its last
        // public ref. Retain it in the same transaction until source expiry.
        let previous = match origin {
            Some(origin) if matches!(origin.comparison, Some(Comparison::Previous)) => Some(parse(
                origin
                    .previous
                    .as_deref()
                    .ok_or(ReceiveError::BranchChanged)?,
            )?),
            _ => None,
        };
        let prefix = format!("{}/{event}", crate::git::ACTIONS_EVENTS);
        let plan = blake3::hash(format!("{}:{prefix}:{target}", repo.id).as_bytes()).to_string();
        let updates = super::action_push::roots(event, target, previous);
        Ok(Self { plan, updates })
    }

    pub(crate) async fn removal(
        repo: &Repository,
        run: &crate::cells::actions::Run,
    ) -> Result<Self> {
        let source = Self::for_event(repo, run.event, &run.commit, run.push.as_ref())?;
        if let Some(origin) = &run.push {
            source
                .verify_push(repo, &run.reference, origin, &run.source_transaction)
                .await?;
        } else if source.receipt(repo).await?.as_deref() != Some(&run.source_transaction) {
            return Err(ReceiveError::BranchChanged);
        }
        Ok(source.deletion(&run.source_transaction))
    }

    pub(crate) async fn push_roots(
        repo: &Repository,
        pending: &crate::cells::repository::actions::push::Pending,
    ) -> Result<Self> {
        let push = &pending.push;
        let source = Self::for_event(
            repo,
            push.binding.submission,
            &push.commit,
            Some(&push.origin),
        )?;
        source
            .verify_push(repo, &push.reference, &push.origin, &pending.transaction)
            .await?;
        Ok(source)
    }

    async fn verify_push(
        &self,
        repo: &Repository,
        reference: &str,
        origin: &crate::cells::repository::actions::push::Origin,
        transaction: &str,
    ) -> Result<()> {
        let receipt = crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            &repo.store,
            &repo.layout,
            &origin.plan,
        )
        .await?
        .ok_or(ReceiveError::BranchChanged)?;
        let edits = receipt.transaction().edits();
        let commit = self.updates[0]
            .new
            .ok_or(ReceiveError::BranchChanged)?
            .to_string();
        if receipt.transaction().id()? != transaction
            || !edits.iter().any(|e| {
                e.ref_name() == reference
                    && e.expected_old() == origin.previous.as_deref()
                    && e.new_oid() == Some(commit.as_str())
            })
            || !self.updates.iter().all(|u| {
                edits.iter().any(|e| {
                    e.ref_name() == u.name
                        && e.expected_old().is_none()
                        && e.new_oid() == u.new.map(|oid| oid.to_string()).as_deref()
                })
            })
        {
            return Err(ReceiveError::BranchChanged);
        }
        Ok(())
    }

    pub(crate) fn deletion(mut self, transaction: &str) -> Self {
        // The original publication binds all names and old OIDs. Cleanup
        // has its own stable plan so an unknown marker is never resubmitted.
        self.plan =
            blake3::hash(format!("expire:{}:{transaction}", self.plan).as_bytes()).to_string();
        for update in &mut self.updates {
            update.old = update.new.take();
        }
        self
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.updates.iter().map(|edit| edit.name.clone())
    }

    pub(crate) async fn receipt(&self, repo: &Repository) -> Result<Option<String>> {
        committed_transaction(repo, &self.updates, &self.plan).await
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
        names.extend(self.names());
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
        let (directory, pack) = if objects.is_empty() {
            (server.local_staging.create(1, cancel).await?, None)
        } else {
            let (directory, file) = super::generated_pack(server, objects, None, cancel).await?;
            (directory, Some(BufReader::new(file)))
        };
        let scratch = server.local_staging.scratch(Arc::new(directory))?;
        let options = validate::options(
            repo.layout.clone(),
            None,
            self.updates.len(),
            BTreeSet::new(),
            None,
            BTreeSet::new(),
        );
        let prepared = crab_remote::prepare::prepare_capsule(
            git,
            visibility,
            scratch,
            pack,
            self.updates.clone(),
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
