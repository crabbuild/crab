use std::{path::Path, sync::Arc};

use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    FetchGrant, ForkSource, ImportAccount, ImportContext, ImportError, InternalGit,
    OrganizationDestination, ReceiveGrant,
    git::{configure_git, default_branch, mirror_refs, mirror_size, push_mirror, run_git},
    jobs, native,
    remote::Remote,
    repository_route,
    source::ValidatedImport,
};
use crate::{
    RepositoryAccess, RepositoryMember,
    catalog::{
        BrowserNamespace, CatalogRecord, CatalogStore, GitImportReservation, MembershipActor,
        PullMirror, RepositoryApplicationState, RepositoryBaseline,
    },
    repository::{
        MaintenanceTrigger, Repository,
        access::organization_role,
        settings::{RulesetScope, with_destination_ruleset_leases, with_ruleset_lease},
    },
    server::Server,
};

const MAX_IMPORT_REFS: usize = 100_000;
const MAX_IMPORT_MIRROR_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const IMPORT_MIRROR_RESERVE_MARGIN: u64 = 64 * 1024 * 1024;

pub(super) async fn run_import(
    server: Arc<Server>,
    context: ImportContext,
    job: Arc<jobs::Writer>,
    request: ValidatedImport,
    account: ImportAccount,
    id: Uuid,
    cancellation: CancellationToken,
) {
    let finished = CancellationToken::new();
    let run = async {
        let result = async {
            job.update(jobs::State::Running, "Checking import progress")
                .await?;
            let catalog = server.catalog().ok_or(ImportError::Unavailable)?;
            let repository_id = account.jobs(&catalog).repository_id(id)?;
            Box::pin(import_repository(
                &server,
                &context,
                &job,
                &request,
                &account,
                repository_id,
                &cancellation,
            ))
            .await
        }
        .await;
        finished.cancel();
        result
    };
    let heartbeat = async {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + jobs::HEARTBEAT,
            jobs::HEARTBEAT,
        );
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = finished.cancelled() => break,
                _ = interval.tick() => {
                    if let Err(error) = job.heartbeat().await {
                        tracing::warn!(error = ?error, "Git import status heartbeat failed");
                        cancellation.cancel();
                        break;
                    }
                }
            }
        }
    };
    let (result, ()) = tokio::join!(run, heartbeat);
    let (state, message) = match result {
        Ok(()) => (
            jobs::State::Succeeded,
            "Repository imported; indexing in background",
        ),
        Err(error) => {
            let message = match &error {
                ImportError::NativePointer(_) => super::NATIVE_POINTER_MESSAGE,
                ImportError::RepositoryFormat(_) => {
                    "An operator must upgrade repository storage before this import can resume"
                }
                ImportError::Git(_) if request.fork_source.is_some() => {
                    "The fork could not copy Git history or large-file payloads. Check the source and resume this job."
                }
                ImportError::Git(_) => {
                    "The Git source could not be cloned or published; verify the URL, access, token, and server capacity"
                }
                ImportError::Cancelled | ImportError::Timeout => {
                    "The import did not finish. Resume this job to continue."
                }
                ImportError::Busy => "Import storage is busy; retry shortly",
                ImportError::LegacySnapshotUnavailable => {
                    "The original ref snapshot is unavailable. Ask an operator to inspect offline recovery; the original job is retained."
                }
                ImportError::SourceChanged => {
                    "The source refs changed. Restore the original source snapshot before resuming."
                }
                ImportError::DestinationChanged => {
                    "The destination no longer matches this import. Contact your server administrator."
                }
                ImportError::NotFound => {
                    "Organization owner access ended. Share the import link with a current owner to resume."
                }
                ImportError::Ruleset => {
                    "Organization rules restrict the imported refs. Review the organization's rulesets before resuming."
                }
                ImportError::ForkingDisabled | ImportError::ExternalForkingDisabled => {
                    "The organization or source repository disabled private forks. Restore permission before resuming."
                }
                ImportError::CreationRestricted => {
                    "The organization restricts repository creation at this visibility. An organization owner can resume this job."
                }
                ImportError::Organization(_) => {
                    "Organization permissions are unavailable. Resume this job to try again."
                }
                ImportError::LeaseLost => {
                    "The import worker lost its lease. Resume this job to continue."
                }
                ImportError::Catalog(crate::catalog::CatalogError::Conflict) => {
                    "A repository with this owner and name already exists"
                }
                _ => "The repository could not be prepared for import",
            };
            tracing::error!(error = ?error, "Git import job failed");
            (jobs::State::Failed, message)
        }
    };
    if let Err(error) = job.update(state, message).await {
        tracing::warn!(error = ?error, "Git import terminal status write failed");
    }
}

pub(super) async fn import_repository(
    server: &Arc<Server>,
    context: &ImportContext,
    job: &Arc<jobs::Writer>,
    request: &ValidatedImport,
    account: &ImportAccount,
    id: Uuid,
    cancellation: &CancellationToken,
) -> Result<(), ImportError> {
    account.check(server).await?;
    let organization = account.organization;
    let catalog = server.catalog().ok_or(ImportError::Unavailable)?;
    let fork = account
        .fork_source(server, &catalog, request.fork_source, request.visibility)
        .await?;
    let namespace = account.destination(&request.owner, request.visibility, fork.as_deref())?;
    let authority = organization.map(|owner| owner.id).or_else(|| {
        fork.as_ref()
            .filter(|source| !source.visibility.is_public())
            .and_then(|source| source.organization)
    });
    let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
    let record = document.repositories.iter().find(|record| {
        record.owner.eq_ignore_ascii_case(&request.owner)
            && record.name.eq_ignore_ascii_case(&request.name)
    });
    if let Some(record) = record {
        if record.id != id
            || record.owner != request.owner
            || record.name != request.name
            || record.organization_id() != authority
            || record.forked_from != request.fork_source
            || record.mirror.as_ref().map(|mirror| &mirror.source)
                != request.mirror.then_some(&request.source)
            || record.creation_visibility != request.visibility
        {
            return Err(ImportError::Catalog(crate::catalog::CatalogError::Conflict));
        }
        if record.application == RepositoryApplicationState::CellReady {
            // Ready means an earlier attempt verified publication. A normal push may
            // already have advanced the new repository since it became visible.
            return install_destination(server, &catalog, id).await;
        }
    }
    // The lease pins an immutable snapshot. Reuse the verified map through
    // reconciliation and fetch so large resumes decode it only once.
    job.require_full_capture().await?;
    let saved = job.snapshot().await?;
    if let Some(record) = record {
        let snapshot = saved.as_ref().ok_or(ImportError::DestinationChanged)?;
        if let Some(owner) = organization {
            owner
                .initialize_properties(server, job, record.id, &request.properties)
                .await?;
        }
        let repository = open_destination(&catalog, record, snapshot).await?;
        let view = repository
            .open_ref_view()
            .await
            .map_err(ImportError::Setup)?;
        if snapshot.matches(view.head(), view.refs()) {
            // Receive verifies reachable payloads before committing refs. A
            // lost reply can finish from this snapshot without rereading them.
            return finish_destination(
                server,
                &catalog,
                job,
                id,
                organization,
                fork.as_deref(),
                snapshot,
            )
            .await;
        }
        if !view.refs().is_empty()
            || view.head().strip_prefix("refs/heads/") != Some(snapshot.default_branch())
        {
            return Err(ImportError::DestinationChanged);
        }
    } else if saved.is_none() {
        // A new-format pre-pin crash may capture once only if no durable
        // destination or Git staging exists. A partial prior attempt is not a new intent.
        let root = catalog.root();
        let prefix = root
            .repository_prefix(&format!("git-imports/{id}"))
            .map_err(ImportError::Setup)?;
        if document
            .repositories
            .iter()
            .any(|record| record.id == id || record.prefix == format!("git-imports/{id}"))
            || root
                .store
                .list_prefix_bounded(&object_store::path::Path::from(format!("{prefix}/")), 1)
                .await?
                .is_none_or(|keys| !keys.is_empty())
        {
            return Err(ImportError::DestinationChanged);
        }
        let staging = root.path(&format!(
            ".crab/http-server/v1/git-imports/staging/{id}.pack"
        ));
        match root.store.head(&staging).await {
            Ok(_) => return Err(ImportError::DestinationChanged),
            Err(crab_storage::StorageError::NotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    if request.fork_source.is_none() {
        return import_source(
            server,
            job,
            request,
            account,
            id,
            namespace,
            saved,
            cancellation,
        )
        .await;
    }

    let (source, _) = fork
        .as_ref()
        .ok_or(ImportError::NotFound)?
        .current(server)
        .await?;
    // The pinned source pack and its catalog must survive clone and publication.
    // Reusing publication admission drains renewals on every error/cancellation exit.
    crab_remote::publication::with_leases(
        &source.store,
        &source.layout,
        Vec::<String>::new(),
        std::time::Duration::from_secs(300),
        cancellation,
        |_, scoped| async move {
            let cancellation = &scoped;
            job.update(jobs::State::Running, "Cloning from Git").await?;
            // Leave the receiver's initial pack reservation available while cloning.
            // A fixed 8 GiB reservation rejects small imports on a constrained node
            // before the mirror size is known, even though the mirror would fit.
            let clone_reservation = MAX_IMPORT_MIRROR_BYTES.min(
                server
                    .local_staging
                    .available_bytes()
                    .saturating_sub(crate::git::receive::IMPORT_RECEIVE_INITIAL_RESERVATION),
            );
            if clone_reservation == 0 {
                return Err(ImportError::Busy);
            }
            let directory = match server
                .local_staging
                .create(clone_reservation, cancellation)
                .await
            {
                Ok(directory) => directory,
                Err(error) => return Err(ImportError::Staging(error)),
            };
            let mirror = directory.path().join("repository.git");
            let fork_source = match &fork {
                None => None,
                Some(fork) => {
                    account.check(server).await?;
                    let (source, _) = fork.current(server).await?;
                    server.catch_up(&source).await.map_err(ImportError::Setup)?;
                    let capture = source
                        .open_capsule_repository(
                            server,
                            crab_read::upload_pack_repository_options()
                                .map_err(|error| ImportError::Setup(error.into()))?,
                            cancellation,
                        )
                        .await
                        .map_err(ImportError::Setup)?;
                    // Compare against the exact view served to Git. On resume the
                    // immutable saved snapshot already owns the refs to fetch.
                    if saved.is_none()
                        && let Some(head) = &request.fork_head
                        && (capture.0.head() != head.branch
                            || capture.0.refs().get(&head.branch) != Some(&head.oid))
                    {
                        return Err(ImportError::SourceChanged);
                    }
                    let source_view = (source.id, capture.0.clone());
                    let grant = context.register(InternalGit::Fetch(Arc::new(FetchGrant {
                        capture: Arc::new(capture),
                        route: repository_route(&source),
                        writer: Arc::clone(job),
                        fork: Arc::clone(fork),
                        destination: organization,
                    })));
                    Some((
                        context.destination_url(&source.config.owner, &source.config.name),
                        grant,
                        source_view,
                    ))
                }
            };
            let (source, key) = match &fork_source {
                Some((url, grant, _)) => (url.as_str(), Some(grant.key.to_hex())),
                None => (request.source.as_str(), None),
            };
            let key = key.as_ref().map(|value| value.as_str());
            if let Some(snapshot) = &saved {
                super::git::fetch_snapshot(
                    &mirror,
                    source,
                    &snapshot.discovered()?,
                    request.token.as_deref(),
                    key,
                    cancellation,
                )
                .await?;
            } else {
                let mut clone = Command::new("git");
                clone.args(["clone", "--quiet"]);
                if request.default_branch_only {
                    clone.args(["--bare", "--single-branch", "--no-tags"]);
                } else {
                    clone.arg("--mirror");
                }
                clone.arg("--").arg(source).arg(&mirror);
                configure_git(&mut clone, request.token.as_deref(), key);
                run_git(clone, cancellation, key.or(request.token.as_deref()), None).await?;
            }
            let source_view = fork_source.as_ref().map(|(_, _, view)| view.clone());
            drop(fork_source);

            // The upper bound protects the clone while it is being created, but keeping
            // that reservation during publication double-counts the local mirror and
            // incoming receive pack. Shrink it to the measured mirror plus a small
            // command margin before the first internal push so normal-sized imports can
            // share the node's bounded staging budget with the receiver.
            let mirror_bytes = mirror_size(&mirror).await?;
            let mirror_reservation = mirror_bytes
                .checked_add(IMPORT_MIRROR_RESERVE_MARGIN)
                .filter(|reservation| *reservation <= MAX_IMPORT_MIRROR_BYTES)
                .ok_or_else(|| {
                    ImportError::Git("Git source exceeds the import storage limit".into())
                })?;
            server
                .local_staging
                .resize(&directory, mirror_reservation)
                .map_err(ImportError::Staging)?;

            job.update(jobs::State::Running, "Validating Git history")
                .await?;
            let refs = mirror_refs(&mirror, cancellation).await?;
            if refs.len() > MAX_IMPORT_REFS {
                return Err(ImportError::Git(format!(
                    "Git source has too many refs (maximum {MAX_IMPORT_REFS})"
                )));
            }
            let branch = default_branch(&mirror, &refs, cancellation).await?;
            if request.default_branch_only && refs.len() != 1 {
                return Err(ImportError::Git(
                    "The default-branch clone contains extra refs".into(),
                ));
            }
            let discovered = native::Discovered {
                head: branch,
                refs,
                peeled: super::git::mirror_peeled(&mirror, cancellation).await?,
            };
            let snapshot = match saved {
                Some(snapshot) => snapshot,
                None => {
                    let snapshot = job.capture(&discovered).await?;
                    job.pin(&snapshot).await?;
                    snapshot
                }
            };
            let refs = &discovered.refs;
            job.update(jobs::State::Running, "Preparing Crab repository")
                .await?;
            let record = reserve_destination(
                server,
                account,
                job,
                &catalog,
                namespace,
                GitImportReservation {
                    id,
                    name: request.name.clone(),
                    description: request.description.clone(),
                    visibility: request.visibility,
                    forked_from: request.fork_source,
                    mirror: None,
                },
            )
            .await?;
            if record.application == RepositoryApplicationState::GitImportPending
                && let Some(owner) = organization
            {
                owner
                    .initialize_properties(server, job, record.id, &request.properties)
                    .await?;
            }
            let repository = open_destination(&catalog, &record, &snapshot).await?;
            let publication = if request.fork_source.is_some() {
                "Publishing Git history and large files"
            } else {
                "Publishing Git history"
            };
            job.update(
                jobs::State::Running,
                &format!("{publication} ({} refs)", refs.len()),
            )
            .await?;
            let receive = ReceiveGrant::new(
                repository,
                Arc::clone(job),
                snapshot.clone(),
                organization,
                fork.clone(),
                source_view,
            );
            publish_snapshot(context, receive, &mirror, cancellation).await?;
            finish_destination(
                server,
                &catalog,
                job,
                id,
                organization,
                fork.as_deref(),
                &snapshot,
            )
            .await
        },
    )
    .await
}

/// Import branches and tags from an external Git host without local storage.
///
/// The fetched pack is staged in object storage under the job's destination ID,
/// so a resumed job re-verifies that pack instead of fetching it again.
async fn import_source(
    server: &Arc<Server>,
    job: &Arc<jobs::Writer>,
    request: &ValidatedImport,
    account: &ImportAccount,
    id: Uuid,
    namespace: BrowserNamespace,
    saved: Option<jobs::Snapshot>,
    cancellation: &CancellationToken,
) -> Result<(), ImportError> {
    let catalog = server.catalog.as_ref().ok_or(ImportError::Unavailable)?;
    let organization = account.organization;
    job.update(jobs::State::Running, "Reading Git refs").await?;
    let remote = Remote::new(&request.source, request.token.as_deref())?;
    let resuming = saved.is_some();
    let (snapshot, discovered) = match saved {
        Some(snapshot) => {
            let discovered = snapshot.discovered()?;
            (snapshot, discovered)
        }
        None => {
            let discovered = native::discover(&remote).await?;
            let snapshot = job.capture(&discovered).await?;
            job.pin(&snapshot).await?;
            (snapshot, discovered)
        }
    };
    job.update(jobs::State::Running, "Preparing Crab repository")
        .await?;
    let record = reserve_destination(
        server,
        account,
        job,
        catalog,
        namespace,
        GitImportReservation {
            id,
            name: request.name.clone(),
            description: request.description.clone(),
            visibility: request.visibility,
            forked_from: None,
            mirror: request.mirror.then(|| PullMirror {
                source: request.source.clone(),
            }),
        },
    )
    .await?;
    if record.application == RepositoryApplicationState::GitImportPending
        && let Some(owner) = organization
    {
        owner
            .initialize_properties(server, job, record.id, &request.properties)
            .await?;
    }
    let repository = open_destination(catalog, &record, &snapshot).await?;
    // Published-snapshot reconciliation above remains read-only on tagged roots.
    // New import bytes and saved mirror credentials require explicit upgrade.
    let destination = crab_write::capsule_protocol::open_root(&repository.layout).await?;
    destination.record().root().require_current_format()?;
    if request.mirror
        && let Some(token) = request.token.as_deref()
    {
        // Unattended syncs need the token after this request's memory is gone.
        super::mirror::store_credential(server, record.id, &request.source, token).await?;
    }
    let root = catalog.root();
    let staging = root.path(&format!(
        ".crab/http-server/v1/git-imports/staging/{id}.pack"
    ));
    // Pre-pin admission already proved staging absent. Only a pinned attempt
    // could have uploaded a reusable pack before this worker took over.
    let cached = if resuming {
        native::rescan(&root.store, &staging).await?
    } else {
        None
    };
    let staged = match cached {
        Some(staged) => staged,
        None => {
            job.update(
                jobs::State::Running,
                &format!("Fetching Git history ({} refs)", discovered.refs.len()),
            )
            .await?;
            native::stage(
                &root.store,
                &staging,
                &remote,
                &discovered.tips()?,
                &[],
                cancellation,
            )
            .await?
        }
    };
    job.update(jobs::State::Running, "Verifying and publishing Git history")
        .await?;
    let rules = ImportRules::load(server, &repository, organization, None).await?;
    native::publish(
        server,
        job,
        &repository,
        native::InitialPack {
            staged: &staged,
            path: &staging,
            discovered: &discovered,
            fresh: !resuming,
        },
        &rules,
        native::LfsSource {
            url: &request.source,
            token: request.token.as_deref(),
        },
        cancellation,
    )
    .await?;
    if let Err(error) = root.store.delete(&staging).await {
        tracing::warn!(error = %error, "published Git import kept its staged pack");
    }
    finish_destination(server, catalog, job, id, organization, None, &snapshot).await
}

pub(super) async fn open_destination(
    catalog: &CatalogStore,
    record: &CatalogRecord,
    snapshot: &jobs::Snapshot,
) -> Result<Arc<Repository>, ImportError> {
    if record.application != RepositoryApplicationState::GitImportPending {
        return Err(ImportError::DestinationChanged);
    }
    catalog
        .initialize_git(record, snapshot.default_branch(), true)
        .await
        .map_err(ImportError::Catalog)?;
    crate::repository::catalog::materialize_record(catalog, record)
        .await
        .map(Arc::new)
        .map_err(ImportError::Setup)
}

pub(super) async fn publish_snapshot(
    context: &ImportContext,
    receive: ReceiveGrant,
    mirror: &Path,
    cancellation: &CancellationToken,
) -> Result<(), ImportError> {
    receive.writer.verify().await?;
    let repository = Arc::clone(&receive.repository);
    let snapshot = receive.snapshot.clone();
    let grant = context.register(InternalGit::Receive(Arc::new(receive)));
    let destination = context.destination_url(&repository.config.owner, &repository.config.name);
    let pushed = push_mirror(
        mirror,
        &destination,
        grant.key.to_hex().as_str(),
        cancellation,
    )
    .await;
    drop(grant);
    // A missing Git reply can follow a successful atomic commit. Prove the
    // complete snapshot from the authoritative journal before publishing it.
    let view = repository
        .open_ref_view()
        .await
        .map_err(ImportError::Setup)?;
    if snapshot.matches(view.head(), view.refs()) {
        return Ok(());
    }
    pushed?;
    Err(ImportError::DestinationChanged)
}

pub(super) async fn finish_destination(
    server: &Arc<Server>,
    catalog: &CatalogStore,
    job: &jobs::Writer,
    id: Uuid,
    organization: Option<OrganizationDestination>,
    fork: Option<&ForkSource>,
    snapshot: &jobs::Snapshot,
) -> Result<(), ImportError> {
    job.update(jobs::State::Running, "Making repository available")
        .await?;
    server
        .prepare_catalog_repository(catalog, id, RepositoryApplicationState::GitImportPending)
        .await
        .map_err(ImportError::Setup)?;
    job.verify().await?;
    let mark_ready = |baseline, capture_import_cutover| async move {
        catalog
            .publish_cell(id, baseline, capture_import_cutover)
            .await
            .map(|_| ())
            .map_err(ImportError::Catalog)
    };
    let destination = organization.map(|owner| owner.id);
    let source_repository = if let Some(fork) = fork {
        Some(
            server
                .repositories
                .by_id(fork.source)
                .ok_or(ImportError::NotFound)?,
        )
    } else {
        None
    };
    let scope = source_repository
        .as_deref()
        .map(RulesetScope::Repository)
        .or_else(|| destination.map(RulesetScope::Organization));
    if let Some(scope) = scope {
        // Hold both policy scopes through the final catalog commit so a
        // source restriction or destination edit cannot bypass verification.
        let published: crate::app::Result<_> = with_destination_ruleset_leases(
            server,
            scope,
            destination,
            &server.cancellation,
            |cancel| async move {
                let outcome = async {
                    if cancel.is_cancelled() {
                        return Err(ImportError::Cancelled);
                    }
                    let (policy, baseline) = validate_destination_policy(
                        server,
                        catalog,
                        id,
                        organization,
                        fork,
                        snapshot,
                    )
                    .await?;
                    if let Some(owner) = organization {
                        owner
                            .authorize_publication(server, id, snapshot, policy)
                            .await?;
                    }
                    let capture_import_cutover = if let Some(billing) = &server.billing {
                        billing
                            .capture_import(server, catalog, id)
                            .await
                            .map_err(|error| {
                                ImportError::Setup(crate::Error::Billing(Box::new(error)))
                            })?
                    } else {
                        false
                    };
                    // Publish the captured base permission while policy writers
                    // still wait on this lease.
                    if cancel.is_cancelled() {
                        return Err(ImportError::Cancelled);
                    }
                    mark_ready(baseline, capture_import_cutover).await
                }
                .await;
                Ok(outcome)
            },
        )
        .await;
        published.map_err(ImportError::organization)??;
    } else {
        mark_ready(RepositoryBaseline::Organization, false).await?;
    }
    install_destination(server, catalog, id).await
}

pub(super) async fn reserve_destination(
    server: &Server,
    account: &ImportAccount,
    job: &jobs::Writer,
    catalog: &CatalogStore,
    namespace: BrowserNamespace,
    reservation: GitImportReservation,
) -> Result<CatalogRecord, ImportError> {
    let personal_admin = server.auth.is_some()
        && matches!(
            &namespace,
            BrowserNamespace::Personal(_) | BrowserNamespace::ManagedPersonal { .. }
        );
    let reserve = |creator: Option<crate::auth::Identity>| async move {
        job.verify().await?;
        account.check(server).await?;
        let members = creator
            .iter()
            .map(|actor| RepositoryMember {
                subject: actor.subject.clone(),
                name: actor.name.trim().into(),
                access: RepositoryAccess::Admin,
            })
            .collect();
        let actor = creator.as_ref().unwrap_or(&account.identity);
        catalog
            .reserve_git_import(
                namespace,
                reservation,
                MembershipActor {
                    issuer: actor.issuer.clone(),
                    subject: actor.subject.clone(),
                },
                members,
            )
            .await
            .map_err(ImportError::Catalog)
    };
    let Some(destination) = account.organization else {
        let creator = personal_admin.then(|| account.identity.clone());
        return reserve(creator).await;
    };
    with_ruleset_lease(
        server,
        RulesetScope::Organization(destination.id),
        &server.cancellation,
        |cancel| async move {
            let result = async {
                let mut creator_identity = None;
                // Membership removal shares this lease and can revoke a grant
                // already reserved for the original creator.
                if let Some(creator) = job.creator().await
                    && creator.member_identity.is_some()
                    && organization_role(server, destination.id, creator.actor)
                        .await
                        .map_err(ImportError::organization)?
                        .is_some()
                {
                    creator_identity = creator.member_identity;
                }
                if cancel.is_cancelled() {
                    return Err(ImportError::Cancelled);
                }
                reserve(creator_identity).await
            }
            .await;
            Ok(result)
        },
    )
    .await
    .map_err(ImportError::organization)?
}

async fn validate_destination_policy(
    server: &Server,
    catalog: &CatalogStore,
    id: Uuid,
    owner: Option<OrganizationDestination>,
    fork: Option<&ForkSource>,
    snapshot: &jobs::Snapshot,
) -> Result<(u64, RepositoryBaseline), ImportError> {
    let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
    let organization = owner.map(|destination| destination.id).or_else(|| {
        fork.filter(|source| !source.visibility.is_public())
            .and_then(|source| source.organization)
    });
    let record = document
        .repositories
        .iter()
        .find(|row| row.id == id && row.organization_id() == organization)
        .ok_or(ImportError::DestinationChanged)?;
    if record.forked_from != fork.map(|source| source.source) {
        return Err(ImportError::DestinationChanged);
    }
    let baseline = if let Some(source) = fork {
        // This read shares the organization's policy lease with both settings
        // writers. A disabled fork stays quarantined even after its refs commit.
        source.current(server).await?;
        if source.visibility.is_public() {
            RepositoryBaseline::Organization
        } else {
            let upstream = record
                .access_record(document.repository_by_id(source.source))
                .map_err(ImportError::Catalog)?;
            let policy = source.policy_grant(server, false).await?;
            RepositoryBaseline::capture(upstream.baseline().resolve(policy.baseline))
                .map_err(ImportError::Catalog)?
        }
    } else {
        RepositoryBaseline::Organization
    };
    let repository = crate::repository::catalog::materialize_record(catalog, record)
        .await
        .map_err(ImportError::Setup)?;
    let view = repository
        .open_ref_view()
        .await
        .map_err(ImportError::Setup)?;
    if !snapshot.matches(view.head(), view.refs()) {
        return Err(ImportError::DestinationChanged);
    }
    let rules = ImportRules::load(server, &repository, owner, fork).await?;
    let creations = view
        .refs()
        .iter()
        .map(|(name, oid)| {
            Ok(crab_git::receive_plan::RefUpdate {
                name: name.clone(),
                old: None,
                new: Some(gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|_| {
                    ImportError::Git("The import destination holds an invalid ref target".into())
                })?),
            })
        })
        .collect::<Result<Vec<_>, ImportError>>()?;
    rules.check(&creations, view.head(), &Default::default(), |_| false)?;
    Ok((rules.inherited.version, baseline))
}

/// Organization rulesets inherited by an import destination, and the importer's bypass standing.
pub(super) struct ImportRules {
    inherited: crate::cells::repository::rulesets::Rulesets,
    organization_owner: bool,
    teams: Vec<Uuid>,
}

impl ImportRules {
    pub(super) async fn load(
        server: &Server,
        repository: &Repository,
        owner: Option<OrganizationDestination>,
        fork: Option<&ForkSource>,
    ) -> Result<Self, ImportError> {
        use crate::cells::repository::rulesets::BypassActor;
        let inherited = crate::repository::settings::inherited_rulesets(server, repository)
            .await
            .map_err(ImportError::organization)?;
        let organization_owner = match owner {
            Some(destination) => destination.check(server).await?,
            None => false,
        };
        let teams = if inherited.rulesets.iter().any(|rule| {
            rule.bypass_actors
                .iter()
                .any(|entry| matches!(entry.actor, BypassActor::Team { .. }))
        }) {
            match (owner, fork) {
                (Some(owner), _) => owner
                    .policy_grant(server)
                    .await
                    .map_err(ImportError::organization)?,
                (None, Some(fork)) => fork.policy_grant(server, true).await?,
                (None, None) => return Err(ImportError::DestinationChanged),
            }
            .bypass_teams
        } else {
            Vec::new()
        };
        Ok(Self {
            inherited,
            organization_owner,
            teams,
        })
    }

    /// Inherited rulesets for the server's own mirror sync, which bypasses none.
    pub(super) async fn unattended(
        server: &Server,
        repository: &Repository,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            inherited: crate::repository::settings::inherited_rulesets(server, repository)
                .await
                .map_err(ImportError::organization)?,
            organization_owner: false,
            teams: Vec::new(),
        })
    }

    /// Reject updates an inherited ruleset prohibits for this importer.
    ///
    /// Creation, update, and deletion restrictions apply as for a push; refs in
    /// `rewritten` must also allow force pushes, and `nonlinear` reports whether
    /// an updated ref's new history adds a merge to a ref that requires none.
    pub(super) fn check(
        &self,
        updates: &[crab_git::receive_plan::RefUpdate],
        head: &str,
        rewritten: &std::collections::BTreeSet<String>,
        nonlinear: impl Fn(&str) -> bool,
    ) -> Result<(), ImportError> {
        let actor = self.actor();
        let rules = self.active()?;
        for update in updates {
            if rules.matches(&update.name, head).any(|rule| {
                (rule.violation(update, false).is_some()
                    || (rewritten.contains(&update.name) && rule.blocks_force_push())
                    || (rule.require_linear_history
                        && update.new.is_some()
                        && nonlinear(&update.name)))
                    && !rule.allows_bypass(actor, false)
            }) {
                return Err(ImportError::Ruleset);
            }
        }
        Ok(())
    }

    /// Whether an inherited ruleset requires linear history on `reference`.
    pub(super) fn requires_linear(&self, reference: &str, head: &str) -> bool {
        self.active().is_ok_and(|rules| {
            rules
                .matches(reference, head)
                .any(|rule| rule.require_linear_history)
        })
    }

    fn active(
        &self,
    ) -> Result<crate::cells::repository::rulesets::ActiveRulesets<'_>, ImportError> {
        crate::cells::repository::rulesets::ActiveRulesets::new(&self.inherited)
            .map_err(|error| ImportError::organization(crate::app::Error::Cell(error)))
    }

    fn actor(&self) -> crate::cells::repository::rulesets::BypassContext<'_> {
        crate::cells::repository::rulesets::BypassContext {
            role: Some(if self.organization_owner {
                RepositoryAccess::Admin
            } else {
                RepositoryAccess::Write
            }),
            organization_owner: self.organization_owner,
            teams: &self.teams,
            organization_teams: &self.teams,
        }
    }
}

async fn install_destination(
    server: &Arc<Server>,
    catalog: &CatalogStore,
    id: Uuid,
) -> Result<(), ImportError> {
    let (document, _) = catalog.load().await.map_err(ImportError::Catalog)?;
    server
        .install_catalog(document)
        .await
        .map_err(ImportError::Setup)?;
    // Import receive defers projection because nothing can read the reservation.
    if let Some(repository) = server.repositories.by_id(id)
        && let Err(error) = repository
            .schedule_maintenance(server, MaintenanceTrigger::Repair)
            .await
    {
        tracing::warn!(repository_id = %id, error = ?error, "import projection scheduling deferred");
    }
    Ok(())
}
