use std::sync::Arc;

use crate::app::Error;
use crate::cells::{
    Address,
    actions::Inspect,
    directory::IdentityKey,
    repository::actions::{self as queue, Decision},
};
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
    actions,
    app::{self, Result},
    auth::Principal,
    server::Server,
};

#[derive(Serialize)]
struct Listing {
    commit: Option<String>,
    execution_enabled: bool,
    #[serde(flatten)]
    discovery: actions::Discovery,
}

pub(super) async fn workflows(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
) -> Result<Response> {
    inspect(&server, &principal, &key, None).await
}

pub(super) async fn preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, filename)): Path<(String, String, String)>,
    Json(event): Json<actions::plan::Event>,
) -> Result<Response> {
    inspect(&server, &principal, &(owner, name), Some((filename, event))).await
}

async fn inspect(
    server: &Server,
    principal: &Principal,
    key: &(String, String),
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
    let (commit, discovery) = if let Some(head) = git.refs().head.as_ref() {
        let revision = Revision::Reference(head.name.clone());
        let operation = git
            .operation(OperationKind::Tree, &cancel)
            .await
            .map_err(crate::Error::from)?;
        let outcome = async {
            let snapshot = git.snapshot(&revision, &operation).await?;
            let discovery = actions::discover(&snapshot, &operation).await?;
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
        let plan =
            tokio::task::spawn_blocking(move || actions::plan::preview(&discovery, &path, &event))
                .await
                .map_err(crate::Error::from)?;
        match plan {
            Ok(jobs) => Json(json!({
                "commit": commit, "matched": !jobs.is_empty(), "jobs": jobs, "execution_enabled": false
            })).into_response(),
            Err(problem) => (StatusCode::UNPROCESSABLE_ENTITY, Json(problem)).into_response(),
        }
    } else {
        Json(Listing {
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
            Json(json!({"run":run,"execution_enabled":false})),
        )
            .into_response()),
        Decision::Full => Ok((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"workflow_queue_full"})),
        )
            .into_response()),
        Decision::Conflict => Err(Error::Conflict),
        Decision::Unprepared => Err(Error::Cell(crate::cells::Error::SchemaUnavailable)),
    }
}

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, filename)): Path<(String, String, String)>,
    Json(request): Json<Dispatch>,
) -> Result<Response> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let member = app::membership(&server, &principal, &repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    let actor = app::actor(&member.principal)?;
    if request.submission_id.is_nil()
        || filename.len() > 255
        || filename.contains(['/', '\\'])
        || !matches!(filename.rsplit_once('.'), Some((_, "yml" | "yaml")))
    {
        return Err(Error::Invalid("Invalid workflow or submission ID"));
    }
    let path = format!(".github/workflows/{filename}");
    let payload = serde_json::to_vec(&(&path, &request))
        .map_err(crate::cells::Error::from)
        .map_err(Error::Cell)?;
    let binding = queue::Binding {
        repository: repo.id,
        owner_epoch: repo.ownership_epoch,
        actor: IdentityKey {
            issuer: actor.issuer,
            subject: actor.subject,
        },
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
        return decision(saved);
    }
    let Ok(_admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let capture = Capture::observe(&server, &repo.layout)
        .await
        .map_err(crate::Error::from)?;
    let options = RepositoryOptions::default().without_ref_namespace(crate::git::ACTIONS_EVENTS);
    let (view, git) = repo
        .open_capsule_repository(&server, options, &cancel)
        .await?;
    let head = git.refs().head.as_ref().ok_or(Error::NotFound)?;
    let selected = request.reference.as_deref().unwrap_or(&head.name);
    if !selected.starts_with("refs/heads/") {
        return Err(Error::Invalid("Select a branch with a full reference name"));
    }
    let target = git.refs().find(selected).ok_or(Error::NotFound)?;
    if target.target.to_string() != request.expected_commit {
        return Err(Error::Conflict);
    }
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
        if selected == head.name {
            return Ok(Some((paths, default)));
        }
        let selected = git
            .snapshot(&Revision::Reference(selected.into()), &operation)
            .await?;
        Ok(Some((
            paths,
            actions::discover(&selected, &operation).await?,
        )))
    }
    .await;
    let (paths, discovery) = operation
        .finish(outcome)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
    let workflow = path.clone();
    let reference = selected.to_owned();
    let plan = match tokio::task::spawn_blocking(move || {
        actions::plan::manual(&discovery, &workflow, request.inputs, &reference)
    })
    .await
    .map_err(crate::Error::from)?
    {
        Ok(plan) => plan,
        Err(problem) => {
            return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(problem)).into_response());
        }
    };
    pin.ensure_valid().map_err(crate::Error::from)?;
    let intent = queue::Intent {
        binding,
        generation: git.generation(),
        paths,
        reference: selected.to_owned(),
        path,
        commit: request.expected_commit,
        plan,
    };
    let head = head.clone();
    // A dropped HTTP response cannot abandon ref leases or the claim while
    // admission is in flight. The server drains this task during shutdown.
    let (send, reply) = tokio::sync::oneshot::channel();
    let tracker = server.receives.clone();
    tracker.spawn(async move {
        let result = admit(&server, &principal, &repo, &head, intent, &pin).await;
        drop(retained);
        let _ = send.send(result);
    });
    decision(reply.await.map_err(|_| Error::CellUnavailable)??)
}

async fn admit(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    head: &crab_remote_git::HeadReference,
    intent: queue::Intent,
    pin: &crab_coordination::read_retention_runtime::ReadRetentionPin,
) -> Result<Decision> {
    let refs = std::collections::BTreeSet::from([head.name.clone(), intent.reference.clone()]);
    crab_remote::publication::with_leases(
        &repo.store,
        &repo.layout,
        refs.clone(),
        crate::storage_root::POLICY_LEASE_TTL,
        &server.cancellation,
        |_, scoped| async move {
            settings::with_ruleset_lease(
                server,
                settings::RulesetScope::Repository(repo),
                &scoped,
                |cancel| async move {
                    let key = (repo.config.owner.clone(), repo.config.name.clone());
                    let current = app::repository(server, principal, &key)?;
                    if current.id != repo.id
                        || current.ownership_epoch != repo.ownership_epoch
                        || current.identity != repo.identity
                    {
                        return Err(Error::Conflict);
                    }
                    if !app::membership(server, principal, &current)
                        .await?
                        .principal
                        .can_write(repo.id)
                    {
                        return Err(Error::Forbidden);
                    }
                    let cell = app::repository_cell(server, &current)?;
                    // Another copy of this submission may have committed while we
                    // planned. Its receipt wins even if the branch moved since.
                    if let Some(saved) = app::query_output(
                        cell.client
                            .query::<queue::Submission>(repo.id, None, intent.binding.clone())
                            .await,
                    )? {
                        return Ok(saved);
                    }
                    let live = current.ref_view_for_refs(&refs).await?;
                    if live.head() != head.name
                        || live.refs().get(&head.name) != Some(&head.target.to_string())
                        || live.refs().get(&intent.reference) != Some(&intent.commit)
                    {
                        return Err(Error::Conflict);
                    }
                    pin.ensure_valid().map_err(crate::Error::from)?;
                    if cancel.is_cancelled() {
                        return Err(Error::CellUnavailable);
                    }
                    app::command_output(
                        cell.client
                            .command::<queue::Admit>(repo.id, app::mutation_identity()?, intent)
                            .await,
                    )
                },
            )
            .await
        },
    )
    .await
}

pub(super) async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, run)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let member = app::membership(&server, &principal, &repo).await?;
    if !member.principal.can_write(repo.id) {
        return Err(Error::Forbidden);
    }
    app::actor(&member.principal)?;
    let request = queue::CancelRun {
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
        queue::CancelResult::Missing => Err(Error::NotFound),
        queue::CancelResult::Accepted => Ok(StatusCode::ACCEPTED),
        queue::CancelResult::Finished => Ok(StatusCode::NO_CONTENT),
    }
}

pub(super) async fn run(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let cell = app::repository_cell(&server, &repo)?;
    let entry = app::query_output(cell.client.query::<queue::Lookup>(repo.id, None, id).await)?
        .filter(|e| e.run.key.repository == repo.id && e.run.owner_epoch == repo.ownership_epoch)
        .ok_or(Error::NotFound)?;
    let superseded_by = entry.superseded_by();
    if entry.cancelling() {
        return Ok(Json(
            json!({"run":entry.run,"status":"cancelling","superseded_by":superseded_by,"execution_enabled":false}),
        ));
    }
    if entry.pending {
        return Ok(Json(
            json!({"run":entry.run,"status":"pending","execution_enabled":false}),
        ));
    }
    let target = Address::ActionRun(entry.run.key);
    let view = app::query_output(cell.client.query::<Inspect>(target, None, entry.run).await)?;
    let reserved_jobs: Vec<_> = view
        .jobs
        .iter()
        .enumerate()
        .filter(|(i, job)| job.state == "queued" && entry.permitted.contains(i))
        .map(|(_, job)| &job.id)
        .collect();
    let pending = view.status == "queued" && !entry.permitted.is_subset(&view.permits);
    Ok(Json(json!({
        "run":view.run, "status":view.status, "superseded_by":superseded_by,
        "jobs":view.jobs, "reserved_jobs":reserved_jobs, "permits_pending":pending,
        "execution_enabled":false
    })))
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
