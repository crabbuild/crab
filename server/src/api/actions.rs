use std::{collections::BTreeMap, sync::Arc};

use crate::app::Error;
use crate::cells::{
    Address,
    actions::{Inspect, RerunScope},
    application::Mutation,
    directory::IdentityKey,
    repository::actions::{
        self as queue, Decision,
        schedules::{Due, Refuse},
        skips::Reason,
    },
};
use crate::git::receive::{ActionSource, ReceiveError, fence::Fence};
use axum::http::StatusCode;
use axum::{
    Extension, Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use crab_remote_git::{OperationKind, RepositoryOptions, Revision};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{artifact_content::Capture, read_admission};
use crate::repository::{Repository, settings};
use crate::{
    actions::{
        self,
        imports::{self, Reader},
    },
    app::{self, Result},
    auth::{Identity, Principal},
    server::Server,
};

#[derive(Serialize)]
struct Listing {
    dispatch_forms: BTreeMap<String, actions::plan::DispatchForm>,
    /// What an administrator can require in a branch rule.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pull_request_workflows: Vec<queue::gate::Available>,
    commit: Option<String>,
    execution_enabled: bool,
    #[serde(flatten)]
    discovery: actions::Discovery,
}

#[derive(Deserialize)]
pub(super) struct WorkflowQuery {
    #[serde(rename = "ref")]
    reference: Option<String>,
}

pub(super) async fn workflows(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<WorkflowQuery>,
) -> Result<Response> {
    inspect(&server, &principal, &key, query.reference, None).await
}

pub(super) async fn preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, filename)): Path<(String, String, String)>,
    axum::extract::Query(query): axum::extract::Query<WorkflowQuery>,
    Json(event): Json<actions::plan::Event>,
) -> Result<Response> {
    inspect(
        &server,
        &principal,
        &(owner, name),
        query.reference,
        Some((filename, event)),
    )
    .await
}

async fn inspect(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
    selected: Option<String>,
    preview: Option<(String, actions::plan::Event)>,
) -> Result<Response> {
    let repo = app::repository(server, principal, key)?;
    let Ok(admission) = read_admission::acquire_bulk(server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let git = repo
        .open_current(server, RepositoryOptions::default(), &cancel)
        .await?;
    // Branch previews must read the same named branch as dispatch. Do not
    // allow arbitrary object IDs or private event references here.
    if let Some(reference) = &selected
        && (!reference.starts_with("refs/heads/") || git.refs().find(reference).is_none())
    {
        return Err(Error::NotFound);
    }
    let branch = selected
        .as_ref()
        .or_else(|| git.refs().head.as_ref().map(|h| &h.name));
    let (commit, mut discovery) = if let Some(name) = branch {
        let revision = Revision::Reference(name.clone());
        let operation = git
            .operation(OperationKind::Tree, &cancel)
            .await
            .map_err(crate::Error::from)?;
        let outcome = async {
            let snapshot = git.snapshot(&revision, &operation).await?;
            let mut discovery = actions::discover(&snapshot, &operation).await?;
            if let Some((filename, _)) = &preview {
                let path = format!(".github/workflows/{filename}");
                discovery
                    .load_actions([&path], &snapshot, &operation)
                    .await?;
            }
            Ok((Some(snapshot.commit_oid().to_string()), discovery))
        }
        .await;
        operation
            .finish(outcome)
            .await
            .map_err(crate::Error::from)?
    } else {
        (None, actions::Discovery::default())
    };
    let response = if let Some((filename, event)) = preview {
        let path = format!(".github/workflows/{filename}");
        if !discovery.contains(&path) {
            return Err(Error::NotFound);
        }
        let reference = branch.ok_or(Error::NotFound)?.clone();
        let reader = Reader::Person(principal);
        imports::load(&mut discovery, server, &repo, reader, &cancel).await?;
        let plan = tokio::task::spawn_blocking(move || {
            actions::plan::preview(&discovery, &path, event, &reference)
        })
        .await
        .map_err(crate::Error::from)?;
        match plan {
            Ok(plan) => {
                let matched = !plan.jobs.is_empty();
                let digest = matched
                    .then(|| plan.digest())
                    .transpose()
                    .map_err(Error::Cell)?;
                // An approval names the labels and the private repositories.
                let shared = imports::describe(server, &plan).await?;
                Json(json!({
                    "repository":repo.id, "owner_epoch":repo.ownership_epoch,
                    "commit":commit, "matched":matched, "plan_digest":digest,
                    "jobs":plan.jobs, "shared_actions":shared, "unset":plan.unset(),
                    "runner_labels":plan.labels(), "times":plan.times,
                    "execution_enabled":false
                }))
                .into_response()
            }
            Err(problem) => (StatusCode::UNPROCESSABLE_ENTITY, Json(problem)).into_response(),
        }
    } else {
        let pull_request_workflows = if selected.is_none()
            && principal.can_admin(repo.id)
            && server
                .actions_policy(repo.id)
                .is_some_and(|policy| policy.workflows.iter().any(|w| w.include_updates))
            && let (Some(head), Some(oid)) = (git.refs().head.as_ref(), &commit)
        {
            let cell = app::repository_cell(server, &repo)?;
            let input = (repo.ownership_epoch, head.name.clone(), oid.clone());
            let mut workflows = app::query_output(
                cell.client
                    .query::<queue::gate::Available>(repo.id, None, input)
                    .await,
            )?;
            workflows.retain(|workflow| discovery.contains(&workflow.path));
            workflows
        } else {
            Vec::new()
        };
        // Only the writer's listing needs forms. Parse the exact blobs already
        // charged to discovery, off the async worker and outside publication.
        let (discovery, dispatch_forms) = if principal.can_write(repo.id) {
            tokio::task::spawn_blocking(move || {
                let forms = actions::plan::dispatch_forms(&discovery);
                (discovery, forms)
            })
            .await
            .map_err(crate::Error::from)?
        } else {
            (discovery, Default::default())
        };
        Json(Listing {
            dispatch_forms,
            pull_request_workflows,
            commit,
            discovery,
            execution_enabled: false,
        })
        .into_response()
    };
    Ok(read_admission::retain(response, admission))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dispatch {
    #[cfg(test)]
    #[serde(default)]
    short_source: bool,
    submission_id: Uuid,
    expected_commit: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    inputs: serde_json::Map<String, Value>,
}

fn decision(result: Decision) -> Result<Response> {
    match result {
        Decision::Accepted(run) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({"run":run,"execution_enabled":run.enrollment.is_some()})),
        )
            .into_response()),
        Decision::Full => Ok((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"workflow_queue_full"})),
        )
            .into_response()),
        Decision::Reserved(_) => Err(Error::CellUnavailable),
        Decision::Conflict => Err(Error::Conflict),
        Decision::Unapproved => Err(Error::Forbidden),
        Decision::Unprepared => Err(Error::Cell(crate::cells::Error::SchemaUnavailable)),
    }
}

async fn writer(server: &Server, principal: &Principal, repo: &Repository) -> Result<IdentityKey> {
    let member = app::membership(server, principal, repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    let actor = app::actor(&member.principal)?;
    Ok(IdentityKey {
        issuer: actor.issuer,
        subject: actor.subject,
    })
}

pub(super) async fn receipt(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, submission)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>> {
    let path = (owner, name);
    let repo = app::repository(&server, &principal, &path)?;
    let actor = writer(&server, &principal, &repo).await?;
    let request = queue::Receipt {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        actor,
        submission,
    };
    let cell = app::repository_cell(&server, &repo)?;
    let key = app::query_output(
        cell.client
            .query::<queue::Receipt>(repo.id, None, request)
            .await,
    )?
    .ok_or(Error::NotFound)?;
    let current = app::repository(&server, &principal, &path)?;
    if current.id != repo.id || current.ownership_epoch != repo.ownership_epoch {
        return Err(Error::NotFound);
    }
    Ok(Json(json!({"submission_id":submission,"key":key})))
}

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, filename)): Path<(String, String, String)>,
    Json(request): Json<Dispatch>,
) -> Result<Response> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let actor = writer(&server, &principal, &repo).await?;
    if request.submission_id.is_nil() || !actions::workflow_filename(&filename) {
        return Err(Error::Invalid("Invalid workflow or submission ID"));
    }
    let path = format!(".github/workflows/{filename}");
    let payload = serde_json::to_vec(&(&path, &request))
        .map_err(crate::cells::Error::from)
        .map_err(Error::Cell)?;
    let binding = queue::Binding {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        actor,
        submission: request.submission_id,
        fingerprint: blake3::hash(&payload).to_string(),
    };
    let cell = app::repository_cell(&server, &repo)?;
    // Replay under current authority before resolving a possibly moved ref.
    if let Some(saved) = app::query_output(
        cell.client
            .query::<queue::Submission>(repo.id, None, binding.clone())
            .await,
    )? {
        match saved {
            Decision::Reserved(commit) => {
                // A response can disappear after Git commits but before the
                // Repository schedules the run. Never replan a proven capture.
                let source = ActionSource::capture(&repo, binding.submission, &commit)
                    .map_err(source_error)?;
                if let Some(transaction) = source.receipt(&repo).await.map_err(source_error)? {
                    let proof = queue::Admit {
                        binding,
                        commit,
                        transaction,
                    };
                    let tracker = server.receives.clone();
                    let result = tracker
                        .spawn(async move {
                            confirm_under_lease(&server, Some(&principal), &repo, proof).await
                        })
                        .await
                        .map_err(|_| Error::CellUnavailable)??;
                    return decision(result);
                }
            }
            _ => return decision(saved),
        }
    }
    let Ok(_admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    let trigger = Trigger::Manual(principal, request);
    match capture(server, repo, binding, path, trigger).await? {
        Admission::Decided(result) => decision(result),
        Admission::Skipped(Refuse {
            reason: Reason::Unsupported(problem),
            ..
        }) => Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(problem)).into_response()),
        Admission::Skipped(_) => Err(Error::NotFound),
    }
}

enum Admission {
    Decided(Decision),
    Skipped(Refuse),
}

enum Trigger {
    Manual(Principal, Dispatch),
    Schedule { reference: String, line: String },
}

/// The alarm is a hint. Reserve consumes its event only under the current
/// signed approval, with the same Git leases as a manual request.
pub(crate) async fn scheduled(server: Arc<Server>, due: Due) -> Result<()> {
    let repo = server
        .repositories
        .by_id(due.binding.repository)
        .ok_or(Error::NotFound)?;
    let event = due.binding.submission;
    let refuse = |reason| Refuse {
        event,
        commit: String::new(),
        reason,
    };
    let trigger = Trigger::Schedule {
        reference: due.reference,
        line: due.line,
    };
    let refused = if repo.ownership_epoch != due.binding.owner_epoch {
        refuse(Reason::Unapproved)
    } else if repo.mirror.is_some() || settings::load_lifecycle(&server, &repo).await?.archived {
        refuse(Reason::Archived)
    } else {
        match capture(server.clone(), repo.clone(), due.binding, due.path, trigger).await {
            Ok(Admission::Decided(Decision::Accepted(_))) => return Ok(()),
            Ok(Admission::Skipped(refused)) => refused,
            Err(Error::NotFound) => refuse(Reason::Missing),
            Err(error) => return Err(error),
            Ok(Admission::Decided(_)) => return Err(Error::Conflict),
        }
    };
    confirm(&server, &repo, refused).await
}

async fn capture(
    server: Arc<Server>,
    repo: Arc<Repository>,
    binding: queue::Binding,
    path: String,
    trigger: Trigger,
) -> Result<Admission> {
    use actions::plan::Event;
    #[cfg(test)]
    let short_source = matches!(&trigger, Trigger::Manual(_, request) if request.short_source);
    let (principal, reference, expected, schedule, event) = match trigger {
        Trigger::Manual(principal, request) => (
            Some(principal),
            request.reference,
            Some(request.expected_commit),
            None,
            Event::WorkflowDispatch {
                inputs: request.inputs,
            },
        ),
        Trigger::Schedule { reference, line } => (
            None,
            Some(reference),
            None,
            Some(line.clone()),
            Event::Schedule { cron: Some(line) },
        ),
    };
    let scheduled = schedule.is_some();
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let capture = Capture::observe(&server, &repo.layout)
        .await
        .map_err(crate::Error::from)?;
    let options = RepositoryOptions::default().without_ref_namespaces(crate::git::PRIVATE_ROOTS);
    let (view, git) = repo
        .open_capsule_repository(&server, options, &cancel)
        .await?;
    let head = git.refs().head.as_ref().ok_or(Error::NotFound)?;
    let selected = reference.as_deref().unwrap_or(&head.name);
    if !selected.starts_with("refs/heads/") {
        return Err(Error::Invalid("Select a branch with a full reference name"));
    }
    let target = git.refs().find(selected).ok_or(Error::NotFound)?;
    let commit = target.target.to_string();
    if expected.is_some_and(|expected| expected != commit) {
        return Err(Error::Conflict);
    }
    let submission = binding.submission;
    let refuse = |reason| {
        Ok(Admission::Skipped(Refuse {
            event: submission,
            commit: commit.clone(),
            reason,
        }))
    };
    // The claim and the reader must describe the same Capsule capture.
    // Observe both GC domains before opening and validate after claiming.
    let lookup = view
        .pointer_catalog_lookup(
            &repo.layout,
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .map_err(crate::Error::from)?;
    let retained = capture
        .retain(&repo.layout, &view, &lookup)
        .await
        .map_err(crate::Error::from)?;
    let pin = retained.pin().map_err(crate::Error::from)?;
    let operation = git
        .operation(OperationKind::Tree, &cancel)
        .await
        .map_err(crate::Error::from)?;
    let outcome = async {
        let snapshot = git
            .snapshot(&Revision::Reference(head.name.clone()), &operation)
            .await?;
        let default = actions::discover(&snapshot, &operation).await?;
        if !default.contains(&path) {
            return Ok(None);
        }
        let paths = default.paths();
        let (snapshot, mut discovery) = if selected == head.name {
            (snapshot, default)
        } else {
            let revision = Revision::Reference(selected.into());
            let snapshot = git.snapshot(&revision, &operation).await?;
            let discovery = actions::discover(&snapshot, &operation).await?;
            (snapshot, discovery)
        };
        discovery
            .load_actions([&path], &snapshot, &operation)
            .await?;
        Ok(Some((paths, discovery, snapshot.commit(&operation).await?)))
    }
    .await;
    let Some((paths, mut discovery, revision)) = operation
        .finish(outcome)
        .await
        .map_err(crate::Error::from)?
    else {
        return refuse(Reason::Missing);
    };
    if scheduled && !discovery.contains(&path) {
        return refuse(Reason::Missing);
    }
    imports::load(&mut discovery, &server, &repo, Reader::Jobs, &cancel).await?;
    let workflow = path.clone();
    let reference = selected.to_owned();
    let plan = match tokio::task::spawn_blocking(move || {
        actions::plan::preview(&discovery, &workflow, event, &reference)
    })
    .await
    .map_err(crate::Error::from)?
    {
        Ok(plan) => plan,
        Err(problem) if scheduled => return refuse(problem.into()),
        Err(problem) => return refuse(Reason::Unsupported(problem)),
    };
    if scheduled {
        if plan.jobs.is_empty() {
            return refuse(Reason::Filtered);
        }
        if !plan.supports_executor() {
            return refuse(Reason::Executor);
        }
    }
    pin.ensure_valid().map_err(crate::Error::from)?;
    let intent = queue::Intent {
        #[cfg(test)]
        short_queue: false,
        #[cfg(test)]
        short_source,
        schedule,
        binding,
        generation: git.generation(),
        head: (head.name.clone(), head.target.to_string()),
        paths,
        reference: selected.to_owned(),
        path,
        commit: commit.clone(),
        revision: Some(actions::RevisionInfo::from_commit(&revision).with_jobs(&plan)),
        plan,
        full_name: repo.full_name(),
    };
    let head = head.clone();
    // A dropped HTTP response cannot abandon ref leases or the claim while
    // admission is in flight. The server drains this task during shutdown.
    let tracker = server.receives.clone();
    let result = tracker
        .spawn(async move {
            let result = admit(&server, principal.as_ref(), &repo, &head, intent, &pin).await;
            drop(retained);
            result
        })
        .await
        .map_err(|_| Error::CellUnavailable)??;
    match result {
        Decision::Full if scheduled => refuse(Reason::QueueFull),
        Decision::Unapproved => refuse(Reason::Unapproved),
        result => Ok(Admission::Decided(result)),
    }
}

fn source_error(error: ReceiveError) -> Error {
    match error {
        ReceiveError::Settings(error) => *error,
        ReceiveError::NotFound => Error::NotFound,
        ReceiveError::BranchChanged => Error::Conflict,
        error => Error::ActionSource(Box::new(error)),
    }
}

async fn authorize(
    server: &Server,
    principal: Option<&Principal>,
    repo: &Repository,
) -> Result<()> {
    let key = (repo.config.owner.clone(), repo.config.name.clone());
    let current = match principal {
        Some(person) => app::repository(server, person, &key)?,
        None => server.repositories.get(&key).ok_or(Error::NotFound)?,
    };
    if current.id != repo.id
        || current.ownership_epoch != repo.ownership_epoch
        || current.identity != repo.identity
    {
        return Err(Error::Conflict);
    }
    if let Some(person) = principal
        && !app::membership(server, person, &current)
            .await?
            .principal
            .can_write(repo.id)
    {
        return Err(Error::Forbidden);
    }
    if current.mirror.is_some() || settings::load_lifecycle(server, &current).await?.archived {
        return Err(Error::Forbidden);
    }
    Ok(())
}

async fn confirm<C: Mutation<Input = C>>(
    server: &Server,
    repo: &Repository,
    proof: C,
) -> Result<C::Output> {
    app::command_output(
        app::repository_cell(server, repo)?
            .client
            .command::<C>(repo.id, app::mutation_identity()?, proof)
            .await,
    )
}

async fn confirm_under_lease<C: Mutation<Input = C>>(
    server: &Server,
    principal: Option<&Principal>,
    repo: &Repository,
    proof: C,
) -> Result<C::Output> {
    settings::with_ruleset_lease::<_, ReceiveError, _, _>(
        server,
        settings::RulesetScope::Repository(repo),
        &server.cancellation,
        |cancel| async move {
            authorize(server, principal, repo).await?;
            if cancel.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            Ok(confirm(server, repo, proof).await?)
        },
    )
    .await
    .map_err(source_error)
}

async fn admit(
    server: &Server,
    principal: Option<&Principal>,
    repo: &Repository,
    head: &crab_remote_git::HeadReference,
    intent: queue::Intent,
    pin: &crab_coordination::read_retention_runtime::ReadRetentionPin,
) -> Result<Decision> {
    let source = ActionSource::capture(repo, intent.binding.submission, &intent.commit)
        .map_err(source_error)?;
    let fence = Fence::start(server, principal, repo, &server.cancellation)
        .await
        .map_err(source_error)?;
    let refs = std::collections::BTreeSet::from([head.name.clone(), intent.reference.clone()]);
    let binding = intent.binding.clone();
    let commit = intent.commit.clone();
    let source = &source;
    let outcome = source
        .with_leases(server, repo, refs.clone(), |writers, cancel| async move {
            authorize(server, principal, repo).await?;
            let live = repo.ref_view_for_refs(&refs).await?;
            if live.head() != head.name
                || live.refs().get(&head.name) != Some(&head.target.to_string())
                || live.refs().get(&intent.reference) != Some(&intent.commit)
            {
                return Err(ReceiveError::BranchChanged);
            }
            pin.ensure_valid().map_err(crate::Error::from)?;
            if cancel.is_cancelled() {
                return Err(ReceiveError::Cancelled);
            }
            let binding = intent.binding.clone();
            let expected = intent.commit.clone();
            let reservation = app::command_output(
                app::repository_cell(server, repo)?
                    .client
                    .command::<queue::Reserve>(repo.id, app::mutation_identity()?, intent)
                    .await,
            )?;
            let Decision::Reserved(commit) = reservation else {
                return Ok(reservation);
            };
            if commit != expected {
                return Err(ReceiveError::BranchChanged);
            }
            let transaction = Box::pin(source.publish(
                server,
                repo,
                fence.as_ref(),
                &writers,
                &cancel,
                Vec::new(),
            ))
            .await?;
            let proof = queue::Admit {
                binding,
                commit,
                transaction,
            };
            Ok(confirm(server, repo, proof).await?)
        })
        .await;
    // An identical request can win the plan lease after our initial read.
    // Only the matching committed pair can resolve an attempted marker.
    if let Err(ReceiveError::Metadata(crab_metadata::error::MetadataError::PlanAlreadyAttempted {
        ..
    })) = &outcome
        && let Some(transaction) = source.receipt(repo).await.map_err(source_error)?
    {
        return confirm_under_lease(
            server,
            principal,
            repo,
            queue::Admit {
                binding,
                commit,
                transaction,
            },
        )
        .await;
    }
    outcome.map_err(source_error)
}

/// Finish a request that lost its publication or the reply that confirmed it.
pub(crate) async fn settle_capture(
    server: &Server,
    repo: &Repository,
    pending: queue::captures::Unconfirmed,
) -> Result<()> {
    use queue::captures::{Settle, Unconfirmed};
    let Unconfirmed {
        binding,
        commit,
        expired,
        scheduled,
    } = pending;
    let source = ActionSource::capture(repo, binding.submission, &commit).map_err(source_error)?;
    // Recover an accepted publication before trusting a missing receipt.
    Fence::start(server, None, repo, &server.cancellation)
        .await
        .map_err(source_error)?;
    let transaction = source.receipt(repo).await.map_err(source_error)?;
    let published = transaction.is_some();
    let transferred = binding.owner_epoch != repo.ownership_epoch;
    let requester = Identity {
        issuer: binding.actor.issuer.clone(),
        subject: binding.actor.subject.clone(),
        name: String::new(),
    };
    let proof = Settle {
        binding,
        transaction,
    };
    let settled = if !published {
        // A request that is still publishing holds this plan lease.
        source
            .with_leases(server, repo, Default::default(), |_, cancel| async move {
                if cancel.is_cancelled() {
                    return Err(ReceiveError::Cancelled);
                }
                Ok(confirm(server, repo, proof).await?)
            })
            .await
            .map_err(source_error)?
    } else if expired {
        confirm(server, repo, proof).await?
    } else if transferred {
        return Err(Error::Forbidden);
    } else if scheduled {
        confirm_under_lease(server, None, repo, proof).await?
    } else {
        // A request that may no longer start waits for its deadline and ends.
        let writer = app::durable_writer(server, repo, requester)
            .await?
            .ok_or(Error::Forbidden)?;
        confirm_under_lease(server, Some(&writer), repo, proof).await?
    };
    if settled {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rerun {
    submission_id: Uuid,
    expected_attempt: u32,
    #[serde(default)]
    failed_only: bool,
    job: Option<String>,
}

pub(super) async fn rerun(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(request): Json<Rerun>,
) -> Result<Response> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let actor = writer(&server, &principal, &repo).await?;
    if request.submission_id.is_nil() || request.expected_attempt == 0 {
        return Err(Error::Invalid("Invalid submission or run attempt"));
    }
    let previous = crate::cells::actions::Key {
        repository: repo.id,
        run: id,
        attempt: request.expected_attempt,
    };
    let (mode, scope) = match (request.failed_only, request.job) {
        (false, None) => (String::from("rerun"), RerunScope::All),
        (true, None) => (String::from("rerun-failed"), RerunScope::Failed),
        (false, Some(job)) if !job.is_empty() => (format!("rerun-job:{job}"), RerunScope::Job(job)),
        _ => return Err(Error::Invalid("Choose one rerun scope")),
    };
    let binding = queue::Binding {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        actor,
        submission: request.submission_id,
        fingerprint: blake3::hash(format!("{mode}:{id}:{}", previous.attempt).as_bytes())
            .to_string(),
    };
    let cell = app::repository_cell(&server, &repo)?;
    if let Some(saved) = app::query_output(
        cell.client
            .query::<queue::Submission>(repo.id, None, binding.clone())
            .await,
    )? {
        return decision(saved);
    }
    // An identical submission may have won after our first receipt read.
    // Load the exact attempt so the command can still resolve its receipt.
    let entry = load_attempt(&cell, &repo, id, Some(previous.attempt)).await?;
    // The check limit ends a run before its plan reaches an attempt.
    if !entry.finished()
        || entry.phase() == "check_limit"
        || (request.failed_only && entry.phase() != "failure")
    {
        return Err(Error::Conflict);
    }
    let (plan, replay) = app::query_output(
        cell.client
            .query::<crate::cells::actions::RetainedPlan>(
                Address::ActionRun(previous),
                None,
                (entry.run, scope),
            )
            .await,
    )?
    .ok_or(Error::Conflict)?;
    let input = queue::rerun::Rerun {
        binding,
        previous,
        plan,
        replay,
    };
    let tracker = server.receives.clone();
    let result = tracker
        .spawn(async move { confirm_under_lease(&server, Some(&principal), &repo, input).await })
        .await
        .map_err(|_| Error::CellUnavailable)??;
    decision(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AttemptQuery {
    attempt: Option<u32>,
}

// Loading a run crosses other Cells while grants can change. The route table
// and the admitted principal both outlive a revocation, so reread durable
// membership before exposing what was loaded.
async fn reauthorize(
    server: &Server,
    principal: &Principal,
    path: &(String, String),
    repo: &Repository,
) -> Result<app::Membership> {
    let current = app::repository(server, principal, path)?;
    if current.id != repo.id || current.ownership_epoch != repo.ownership_epoch {
        return Err(Error::NotFound);
    }
    app::membership(server, principal, &current).await
}

pub(super) async fn load_attempt(
    cell: &crate::cells::RepositoryCell,
    repo: &Repository,
    id: Uuid,
    attempt: Option<u32>,
) -> Result<queue::Entry> {
    app::query_output(
        cell.client
            .query::<queue::rerun::Attempt>(repo.id, None, queue::rerun::Attempt { id, attempt })
            .await,
    )?
    .filter(|e| e.run.key.repository == repo.id && e.run.owner_epoch == repo.ownership_epoch)
    .ok_or(Error::NotFound)
}

pub(super) async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, run)): Path<(String, String, Uuid)>,
    axum::extract::Query(query): axum::extract::Query<AttemptQuery>,
) -> Result<StatusCode> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    writer(&server, &principal, &repo).await?;
    let request = queue::CancelRun {
        attempt: query.attempt.unwrap_or(1),
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        run,
    };
    let cell = app::repository_cell(&server, &repo)?;
    match app::command_output(
        cell.client
            .command::<queue::CancelRun>(repo.id, app::mutation_identity()?, request)
            .await,
    )? {
        queue::CancelResult::Stale => Err(Error::Conflict),
        queue::CancelResult::Missing => Err(Error::NotFound),
        queue::CancelResult::Accepted => Ok(StatusCode::ACCEPTED),
        queue::CancelResult::Finished => Ok(StatusCode::NO_CONTENT),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogCursor {
    attempt: Option<u32>,
    #[serde(default)]
    cursor: usize,
}

pub(super) async fn log_page(
    cell: &crate::cells::RepositoryCell,
    repo: &Repository,
    run: crate::cells::actions::Run,
    job: String,
    cursor: usize,
) -> Result<Value> {
    use crate::cells::action_logs::Page;
    let key = run.key;
    let target = Address::ActionRun(key);
    let page = Page { run, job, cursor };
    app::query_output(cell.client.query::<Page>(target, None, page).await)?
        .ok_or(Error::NotFound)?
        .read(repo, key)
        .await
        .map_err(Error::Cell)
}

pub(super) async fn logs(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, job)): Path<(String, String, Uuid, String)>,
    axum::extract::Query(query): axum::extract::Query<LogCursor>,
) -> Result<Response> {
    let path = (owner, name);
    let repo = app::repository(&server, &principal, &path)?;
    let member = app::membership(&server, &principal, &repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    let cell = app::repository_cell(&server, &repo)?;
    let entry = load_attempt(&cell, &repo, id, Some(query.attempt.unwrap_or(1))).await?;
    if entry.pending || entry.run.enrollment.is_none() {
        return Err(Error::NotFound);
    }
    let value = log_page(&cell, &repo, entry.run, job, query.cursor).await?;
    let member = reauthorize(&server, &principal, &path, &repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    let now = crate::cells::unix_now_ms().map_err(Error::Cell)?;
    if value["expires_ms"].as_i64().is_some_and(|at| now >= at) {
        return Err(Error::NotFound);
    }
    Ok(Json(value).into_response())
}

pub(super) async fn skipped(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(path): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &path)?;
    let cell = app::repository_cell(&server, &repo)?;
    let skips = app::query_output(
        cell.client
            .query::<queue::skips::List>(repo.id, None, repo.ownership_epoch)
            .await,
    )?;
    reauthorize(&server, &principal, &path, &repo).await?;
    let events: Vec<_> = skips.iter().flat_map(|skip| skip.view()).collect();
    Ok(Json(json!({"events":events})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CachePage {
    before: Option<i64>,
    limit: Option<usize>,
}

// A key can carry step output that the logs redact. Show it only to writers.
pub(super) async fn caches(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(path): Path<(String, String)>,
    axum::extract::Query(page): axum::extract::Query<CachePage>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &path)?;
    writer(&server, &principal, &repo).await?;
    let limit = page.limit.unwrap_or(20);
    if !(1..=20).contains(&limit) {
        return Err(Error::Invalid("Request 1 to 20 caches"));
    }
    let request = queue::caches::List {
        epoch: repo.ownership_epoch,
        before: page.before,
        limit,
    };
    let cell = app::repository_cell(&server, &repo)?;
    let value = app::query_output(
        cell.client
            .query::<queue::caches::List>(repo.id, None, request)
            .await,
    )?;
    let member = reauthorize(&server, &principal, &path, &repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    Ok(Json(value))
}

pub(super) async fn remove_cache(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    authorize(&server, Some(&principal), &repo).await?;
    let request = queue::caches::Remove {
        epoch: repo.ownership_epoch,
        id,
    };
    let cell = app::repository_cell(&server, &repo)?;
    let removed = app::command_output(
        cell.client
            .command::<queue::caches::Remove>(repo.id, app::mutation_identity()?, request)
            .await,
    )?;
    if !removed {
        return Err(Error::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn artifact(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, artifact)): Path<(String, String, Uuid, Uuid)>,
    axum::extract::Query(query): axum::extract::Query<AttemptQuery>,
) -> Result<Response> {
    use futures_util::{StreamExt, stream};
    let path = (owner, name);
    let repo = app::repository(&server, &principal, &path)?;
    app::membership(&server, &principal, &repo).await?;
    let cell = app::repository_cell(&server, &repo)?;
    let entry = load_attempt(&cell, &repo, id, query.attempt).await?;
    if entry.pending || entry.run.enrollment.is_none() {
        return Err(Error::NotFound);
    }
    let key = entry.run.key;
    let view = app::query_output(
        cell.client
            .query::<Inspect>(Address::ActionRun(key), None, entry.run)
            .await,
    )?;
    let record = view
        .artifacts
        .iter()
        .find(|r| r.id == artifact)
        .ok_or(Error::NotFound)?;
    let cancel = server.cancellation.child_token();
    let guard = cancel.clone().drop_guard();
    let permit = server
        .acquire_transfer(&cancel)
        .await
        .map_err(Error::AttachmentAdmission)?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let body = tokio::select! {
        ()=cancel.cancelled()=>return Err(Error::CellUnavailable),
        result=tokio::time::timeout_at(deadline,record.read(&repo,key))=>result.map_err(|_|Error::CellUnavailable)?.map_err(Error::Cell)?,
    };
    if record.expires_ms <= crate::cells::unix_now_ms().map_err(Error::Cell)? {
        return Err(Error::NotFound);
    }
    reauthorize(&server, &principal, &path, &repo).await?;
    // Verify the complete archive before sending headers, then retain the
    // transfer charge until the reader finishes or disconnects.
    let size = body.len();
    let chunks = stream::iter((0..size).step_by(64 * 1024))
        .map(move |start| {
            let _ = (&permit, &guard);
            Ok::<_, std::convert::Infallible>(body.slice(start..(start + 64 * 1024).min(size)))
        })
        .take_until(async move {
            tokio::select! {
                ()=cancel.cancelled()=>{},
                ()=tokio::time::sleep_until(deadline)=>{},
            }
        });
    let filename = url::form_urlencoded::byte_serialize(record.name.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    Ok((
        [
            ("content-type", "application/zip".into()),
            ("content-length", size.to_string()),
            (
                "content-disposition",
                format!("attachment; filename*=UTF-8''{filename}.zip"),
            ),
            ("cache-control", "private, no-store".into()),
        ],
        axum::body::Body::from_stream(chunks),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryPage {
    before: Option<Uuid>,
    limit: Option<usize>,
    workflow: Option<String>,
    event: Option<String>,
    status: Option<String>,
    branch: Option<String>,
    q: Option<String>,
    actor: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

// Author names in Git are unverified. Only the admission identity may select
// a Crab profile. Directory outages must not hide cancellation controls.
async fn portraits(
    server: &Server,
    principal: &Principal,
    actors: &[Option<IdentityKey>],
) -> Vec<Value> {
    use crate::cells::directory::avatar::Portraits;
    let mut keys = Vec::new();
    let positions: Vec<_> = actors
        .iter()
        .map(|actor| {
            actor.as_ref().map(|actor| {
                keys.iter().position(|key| key == actor).unwrap_or_else(|| {
                    keys.push(actor.clone());
                    keys.len() - 1
                })
            })
        })
        .collect();
    let missing = || vec![Value::Null; actors.len()];
    if keys.is_empty() || app::account(principal).is_err() {
        return missing();
    }
    let Some(cells) = server.cells() else {
        return missing();
    };
    let count = keys.len();
    let Ok(reply) = cells
        .query::<Portraits>(Address::Directory, None, keys)
        .await
    else {
        tracing::warn!("Actions profile lookup unavailable");
        return missing();
    };
    if reply.output.len() != count {
        return missing();
    }
    positions
        .into_iter()
        .map(|pos| pos.map_or(Value::Null, |i| json!(reply.output[i])))
        .collect()
}

pub(super) async fn history(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(path): Path<(String, String)>,
    axum::extract::Query(page): axum::extract::Query<HistoryPage>,
) -> Result<Response> {
    let repo = app::repository(&server, &principal, &path)?;
    let midnight = |day: &str| {
        time::Date::parse(day, &time::format_description::well_known::Iso8601::DATE)
            .map(|date| date.midnight().assume_utc().unix_timestamp() * 1000)
            .map_err(|_| Error::Invalid("Use YYYY-MM-DD for workflow dates"))
    };
    let from = page
        .from
        .as_deref()
        .map(midnight)
        .transpose()?
        .unwrap_or(i64::MIN);
    let through = page
        .to
        .as_deref()
        .map(midnight)
        .transpose()?
        .map_or(i64::MAX, |day| day + 86_399_999);
    let handle = page
        .actor
        .as_deref()
        .map(|v| v.trim().trim_start_matches('@'));
    if from > through || handle.is_some_and(str::is_empty) {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }
    let limit = page.limit.unwrap_or(20);
    if !(1..=20).contains(&limit) {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }
    let cell = app::repository_cell(&server, &repo)?;
    let request = queue::History {
        repository: repo.id,
        epoch: repo.ownership_epoch,
        before: page.before,
        limit,
        workflow: page.workflow,
        event: page.event,
        status: page.status,
        branch: page.branch,
        q: page.q,
    };
    let (mut value, actors) = app::query_output(
        cell.client
            .query::<queue::History>(repo.id, None, request)
            .await,
    )?;
    if let Some(runs) = value["runs"]
        .as_array_mut()
        .filter(|r| r.len() == actors.len())
    {
        for (run, portrait) in runs
            .iter_mut()
            .zip(portraits(&server, &principal, &actors).await)
        {
            run["actor"] = portrait;
        }
        // Filter the bounded page after the single Directory lookup. The cursor
        // still advances across nonmatches, including missing profiles.
        runs.retain(|run| {
            run["queued_ms"]
                .as_i64()
                .is_some_and(|at| (from..=through).contains(&at))
                && handle.is_none_or(|name| {
                    run["actor"]["profile"]["handle"]
                        .as_str()
                        .is_some_and(|value| value.eq_ignore_ascii_case(name))
                })
        });
    } else {
        return Err(Error::CellUnavailable);
    }
    reauthorize(&server, &principal, &path, &repo).await?;
    Ok(Json(value).into_response())
}

pub(super) async fn run(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    axum::extract::Query(query): axum::extract::Query<AttemptQuery>,
) -> Result<Json<Value>> {
    let path = (owner, name);
    let repo = app::repository(&server, &principal, &path)?;
    // The Repository and ActionRun snapshots can straddle a handoff or a
    // revocation. Every status leaves through the same recheck.
    let value = inspect_run(&server, &principal, &repo, id, query.attempt).await?;
    reauthorize(&server, &principal, &path, &repo).await?;
    Ok(Json(value))
}

async fn inspect_run(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    id: Uuid,
    attempt: Option<u32>,
) -> Result<Value> {
    let cell = app::repository_cell(server, repo)?;
    let entry = load_attempt(&cell, repo, id, attempt).await?;
    let actor = portraits(server, principal, std::slice::from_ref(&entry.actor))
        .await
        .pop();
    let source = if entry.retained() {
        "retained"
    } else {
        "expired"
    };
    if entry.phase() == "check_limit" {
        return Ok(json!({
            "actor":actor, "revision":entry.revision, "run":entry.run, "status":entry.phase(), "source":source, "execution_enabled":false
        }));
    }
    let superseded_by = entry.superseded_by();
    if entry.cancelling() {
        return Ok(
            json!({"actor":actor,"revision":entry.revision,"run":entry.run,"status":"cancelling","superseded_by":superseded_by,"execution_enabled":false}),
        );
    }
    if entry.pending {
        return Ok(
            json!({"actor":actor,"revision":entry.revision,"run":entry.run,"status":"pending","execution_enabled":entry.run.enrollment.is_some()}),
        );
    }
    let target = Address::ActionRun(entry.run.key);
    let view = app::query_output(
        cell.client
            .query::<Inspect>(target, None, entry.run.clone())
            .await,
    )?;
    let reserved_jobs: Vec<_> = view
        .jobs
        .iter()
        .enumerate()
        .filter(|(i, job)| job.state == "queued" && entry.permitted.contains(i))
        .map(|(_, job)| &job.id)
        .collect();
    let executor_jobs: Vec<_> = view
        .jobs
        .iter()
        .enumerate()
        .filter(|(i, _)| entry.executing.contains(i))
        .map(|(_, job)| &job.id)
        .collect();
    let pending = view.status == "queued" && !entry.permitted.is_subset(&view.permits);
    // Name the run that holds each concurrency group this one waits for.
    let waiting_for = entry.behind(None);
    let waiting_jobs: BTreeMap<_, _> = view
        .jobs
        .iter()
        .enumerate()
        .filter_map(|(i, job)| Some((&job.id, entry.behind(Some(i))?)))
        .collect();
    let status = match view.status.as_str() {
        "queued" if waiting_for.is_some() => "pending",
        status => status,
    };
    Ok(json!({
        "actor":actor, "run":view.run, "status":status, "superseded_by":superseded_by,
        "waiting_for":waiting_for, "waiting_jobs":waiting_jobs,
        "jobs":view.jobs, "timings":entry.timings, "revision":entry.revision, "reused_jobs":view.reused_jobs,"finished_ms":entry.finished_ms,"artifacts":view.artifacts, "reserved_jobs":reserved_jobs, "permits_pending":pending,
        "executor_jobs":executor_jobs, "source":source,
        "execution_enabled":view.run.enrollment.is_some()
    }))
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
