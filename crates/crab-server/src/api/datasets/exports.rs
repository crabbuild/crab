//! Actor-bound exports of a contiguous interval in the immutable source ordering.
use super::*;
use crate::cells::repository::{
    dataset_exports::{
        Action, Change, Inspect, Job, MAX_BYTES, MAX_ROWS, Outcome, Plan, State as ExportState,
    },
    dataset_jobs::{Artifact, Receipt, Status},
};
use axum::{body::Body, routing::post};
use crab_storage::StorageError;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/exports",
            get(history).post(submit),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/exports/{id}",
            post(download).delete(revoke),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    request_id: String,
    rev: String,
    config: String,
    split: String,
    offset: u64,
    count: usize,
}

async fn change(
    server: &Server,
    repo: &Repository,
    id: Uuid,
    action: Action,
) -> Result<Outcome, Problem> {
    let cell = app::repository_cell(server, repo)?;
    Ok(cell
        .client
        .command::<Change>(
            cell.target,
            app::mutation_identity()?,
            (index::scope(repo), id, action),
        )
        .await
        .map_err(app::Error::Cell)?
        .output)
}

async fn jobs(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
) -> Result<Vec<Job>, Problem> {
    let who = queries::actor(server, repo, principal).await?;
    let cell = app::repository_cell(server, repo)?;
    let jobs = cell
        .client
        .query::<Inspect>(cell.target, None, (index::scope(repo), who))
        .await
        .map_err(app::Error::Cell)?
        .output;
    queries::actor(server, repo, principal).await?;
    Ok(jobs)
}

async fn history(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let jobs = jobs(&server, &repo, &principal).await?;
    let items = jobs
        .into_iter()
        .rev()
        .map(|job| {
            json!({
                "id": job.id, "source": job.plan.target.split,
                "offset": job.plan.offset, "count": job.plan.count,
                "state": job.state, "created": job.created, "expires": job.expires,
                "revoked": job.revoked, "attempts": job.attempts, "releases": job.releases,
                "last_release": job.last_release, "bytes": job.artifact.as_ref().map(|a| a.bytes),
                "blake3": job.artifact.map(|a| blake3::Hash::from_bytes(a.digest).to_string())
            })
        })
        .collect::<Vec<_>>();
    Ok(no_store(Json(json!({"items":items}))))
}

async fn submit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(req): Json<Submission>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    queries::actor(&server, &repo, &principal).await?;
    let id = Uuid::from_bytes(app::submission_id(&req.request_id)?);
    let Ok(_read) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let selector = index::Selector {
        rev: req.rev,
        config: req.config,
        split: req.split,
    };
    let key = tokio::time::timeout(DEADLINE, index::resolve(&server, &repo, &selector, &cancel))
        .await
        .map_err(|_| Problem::Timeout)??;
    let Some(Status::Complete(
        Receipt::Ready { rows, .. }
        | Receipt::Sharded { rows, .. }
        | Receipt::Columnar { rows, .. },
    )) = index::observe(&server, &repo, &key).await?
    else {
        return Err(input("Prepare the split before exporting rows"));
    };
    if !(1..=MAX_ROWS).contains(&req.count)
        || req
            .offset
            .checked_add(req.count as u64)
            .is_none_or(|end| end > rows)
    {
        return Err(input("Select 1 to 10,000 source rows within this split"));
    }
    let plan = Plan {
        target: key.target(),
        actor: queries::actor(&server, &repo, &principal).await?,
        local: principal.is_local(),
        offset: req.offset,
        count: req.count,
    };
    match change(&server, &repo, id, Action::Submit(plan, Uuid::now_v7())).await? {
        Outcome::Accepted => {
            server.dataset_indexes.wake();
            Ok(no_store((StatusCode::ACCEPTED, Json(json!({"id":id})))))
        }
        Outcome::Conflict => Err(input("Export request ID already used")),
        Outcome::Busy => Err(input(
            "One export can run at once. Revoke an older export if four are retained.",
        )),
        _ => Err(Problem::Busy),
    }
}

fn path(repo: &Repository, job: &Job) -> object_store::path::Path {
    repo.layout.repo_path(&format!(
        "v2/derived/dataset-exports-v1/{}/{}.jsonl",
        repo.id, job.object
    ))
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let actor = queries::actor(&server, &repo, &principal).await?;
    if !matches!(
        change(&server, &repo, id, Action::Revoke(actor)).await?,
        Outcome::Accepted
    ) {
        return Err(app::Error::NotFound.into());
    }
    server.dataset_indexes.wake();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn download(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let job = jobs(&server, &repo, &principal)
        .await?
        .into_iter()
        .find(|j| j.id == id && j.state == ExportState::Ready)
        .ok_or(app::Error::NotFound)?;
    let artifact = job.artifact.as_ref().ok_or(index::Error::Invalid)?;
    let Ok(permit) = read_admission::acquire_bulk(&server) else {
        return Err(Problem::Busy);
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    // Recheck commit reachability even while the temporary object exists.
    let selector = selector(&job);
    let key = tokio::time::timeout(DEADLINE, index::resolve(&server, &repo, &selector, &cancel))
        .await
        .map_err(|_| Problem::Timeout)??;
    if key.target() != job.plan.target {
        return Err(app::Error::NotFound.into());
    }
    let body = repo
        .store
        .get_immutable_bounded(&path(&repo, &job), MAX_BYTES)
        .await
        .map_err(index::Error::from)?;
    if body.len() as u64 != artifact.bytes || blake3::hash(&body).as_bytes() != &artifact.digest {
        return Err(index::Error::Invalid.into());
    }
    let actor = queries::actor(&server, &repo, &principal).await?;
    if !matches!(
        change(&server, &repo, id, Action::Release(actor)).await?,
        Outcome::Accepted
    ) {
        return Err(app::Error::NotFound.into());
    }
    Ok(read_admission::retain(
        no_store((
            [
                (header::CONTENT_TYPE, "application/x-ndjson"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=dataset.jsonl",
                ),
            ],
            Body::from(body),
        )),
        permit,
    ))
}

fn selector(job: &Job) -> index::Selector {
    let split = &job.plan.target.split;
    index::Selector {
        rev: split.commit.clone(),
        config: split.config.clone(),
        split: split.split.clone(),
    }
}

async fn produce(
    server: &Server,
    repo: &Repository,
    job: &Job,
    cancel: &CancellationToken,
) -> Result<Artifact, Problem> {
    let principal = if job.plan.local && server.auth.is_none() {
        Principal::local().scoped_to_repository(Some(repo.id))
    } else {
        Principal::table_maintenance(repo.id, job.plan.actor.clone())
    };
    queries::actor(server, repo, &principal).await?;
    let (key, data) = index::resolve_open(server, repo, &selector(job), cancel).await?;
    let result = async {
        if key.target() != job.plan.target {
            return Err(index::Error::Invalid.into());
        }
        let projections = super::super::artifact_content::ProjectionReuse::for_preparation();
        let reader =
            sharded::Reader::new(server, &principal, repo, &data, cancel, &projections, None);
        let mut body = Vec::new();
        let mut offset = job.plan.offset;
        let end = offset + job.plan.count as u64;
        while offset < end {
            let query = sharded::Query {
                length: ((end - offset) as usize).min(1000),
                offset: Some(offset),
                columns: None,
                cursor: None,
            };
            let rows::Page::Ready { rows, .. } =
                index::page(&reader, &key, rows::Selection::Rows, query).await?
            else {
                return Err(Problem::Busy);
            };
            if rows.is_empty() {
                return Err(Problem::Budget);
            }
            for row in rows {
                if row.row_idx != offset {
                    return Err(index::Error::Invalid.into());
                }
                serde_json::to_writer(&mut body, &row.row).map_err(index::Error::from)?;
                body.push(b'\n');
                if body.len() as u64 > MAX_BYTES {
                    return Err(Problem::Budget);
                }
                offset += 1;
            }
        }
        Ok::<_, Problem>(bytes::Bytes::from(body))
    }
    .await;
    data.operation.finish(Ok(())).await?;
    let body = result?;
    queries::actor(server, repo, &principal).await?;
    let artifact = Artifact {
        bytes: body.len() as u64,
        digest: *blake3::hash(&body).as_bytes(),
    };
    let path = path(repo, job);
    match repo.store.create_strict(&path, body).await {
        Ok(()) => {}
        Err(StorageError::StateConflict { .. }) => {
            let prior = repo
                .store
                .get_immutable_bounded(&path, MAX_BYTES)
                .await
                .map_err(index::Error::from)?;
            if blake3::hash(&prior).as_bytes() != &artifact.digest {
                return Err(index::Error::Invalid.into());
            }
        }
        Err(error) => return Err(index::Error::from(error).into()),
    }
    Ok(artifact)
}

pub(super) async fn run(server: &Server, repo: &Repository, id: Uuid) -> Result<bool, Problem> {
    let lease = Uuid::now_v7();
    let Outcome::Task(job) = change(server, repo, id, Action::Claim(lease)).await? else {
        return Ok(false);
    };
    let action = if job.state == ExportState::Running {
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        match tokio::time::timeout(
            Duration::from_secs(150),
            produce(server, repo, &job, &cancel),
        )
        .await
        {
            Ok(Ok(artifact)) => Action::Finish(lease, Some(artifact)),
            Ok(Err(Problem::Busy | Problem::Index(index::Error::Storage(_)))) | Err(_) => {
                return Ok(false);
            }
            Ok(Err(error)) => {
                tracing::debug!(%id,%error,"Dataset export failed");
                Action::Finish(lease, None)
            }
        }
    } else {
        match repo.store.delete(&path(repo, &job)).await {
            Ok(()) | Err(StorageError::NotFound { .. }) => {}
            Err(error) => return Err(index::Error::from(error).into()),
        }
        Action::Remove(lease)
    };
    Ok(matches!(
        change(server, repo, id, action).await?,
        Outcome::Accepted
    ))
}
