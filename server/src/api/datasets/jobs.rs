use axum::{extract::rejection::JsonRejection, routing::post};
use uuid::Uuid;

use super::*;
use crate::cells::repository::dataset_jobs::{self, JobAction, JobAddress, JobCommand, JobOutcome};

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub(crate) enum DatasetJobOperation {
    Prepare,
    PrepareSearch,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub(crate) struct DatasetJobRequest {
    operation: DatasetJobOperation,
    #[cfg_attr(test, ts(optional))]
    search: Option<dataset_jobs::SearchSpec>,
    rev: String,
    config: String,
    split: String,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    request_id: String,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/datasets/jobs", post(prepare))
        .route("/api/repos/{owner}/{name}/datasets/jobs/{job}", get(status))
        .route(
            "/api/repos/{owner}/{name}/datasets/jobs/{job}/cancel",
            post(cancel),
        )
}

async fn writer(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
) -> Result<[u8; 32], Problem> {
    let current = app::membership(server, principal, repo).await?;
    if !current.principal.can_write(repo.id) {
        return Err(app::Error::Forbidden.into());
    }
    let actor = app::actor(&current.principal)?;
    let identity = serde_json::to_vec(&(actor.issuer, actor.subject)).map_err(app::Error::from)?;
    Ok(blake3::derive_key(
        "Crab dataset job submitter v1",
        &identity,
    ))
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    request: std::result::Result<Json<DatasetJobRequest>, JsonRejection>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    writer(&server, &principal, &repo).await?;
    let Json(request) = request.map_err(app::Error::from)?;
    let request_id = Uuid::from_bytes(app::submission_id(&request.request_id)?);
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let selector = index::Selector {
        rev: request.rev,
        config: request.config,
        split: request.split,
    };
    let (target, action) = tokio::time::timeout(DEADLINE, async {
        match (request.operation, request.search) {
            (DatasetJobOperation::Prepare, None) => {
                let target = index::resolve(&server, &repo, &selector, &cancel)
                    .await?
                    .target();
                Ok::<_, Problem>((target.scope, JobAction::Prepare(target.split)))
            }
            (DatasetJobOperation::PrepareSearch, Some(spec)) if spec.valid() => {
                let (key, data) = index::resolve_open(&server, &repo, &selector, &cancel).await?;
                data.operation.finish(Ok(())).await?;
                let mut target = key.target();
                target.split.search = Some(spec);
                let writer = dataset_jobs::SearchWriter {
                    actor: app::actor(&principal)?,
                    local: principal.is_local(),
                };
                Ok((target.scope, JobAction::PrepareSearch(target.split, writer)))
            }
            _ => Err(input("Invalid dataset job or search specification")),
        }
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    let actor = writer(&server, &principal, &repo).await?;
    let command = JobCommand {
        scope: target,
        actor,
        request: request_id,
        action,
    };
    control(&server, &repo, command, StatusCode::ACCEPTED).await
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, String)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    app::membership(&server, &principal, &repo).await?;
    let cell = app::repository_cell(&server, &repo)?;
    let outcome = cell
        .client
        .query::<dataset_jobs::GetJob>(
            cell.target,
            None,
            JobAddress {
                scope: index::scope(&repo),
                id,
            },
        )
        .await
        .map_err(app::Error::Cell)?;
    app::membership(&server, &principal, &repo).await?;
    let job = outcome.output.ok_or(app::Error::NotFound)?;
    Ok(read_admission::retain(no_store(Json(job)), admission))
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: std::result::Result<Json<CancelRequest>, JsonRejection>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let actor = writer(&server, &principal, &repo).await?;
    let Json(request) = request.map_err(app::Error::from)?;
    let command = JobCommand {
        scope: index::scope(&repo),
        actor,
        request: Uuid::from_bytes(app::submission_id(&request.request_id)?),
        action: JobAction::Cancel(id),
    };
    control(&server, &repo, command, StatusCode::OK).await
}

async fn control(
    server: &Server,
    repo: &Repository,
    command: JobCommand,
    status: StatusCode,
) -> Result<Response, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let outcome = cell
        .client
        .command::<dataset_jobs::Control>(cell.target, app::mutation_identity()?, command)
        .await
        .map_err(app::Error::Cell)?;
    match outcome.output {
        JobOutcome::Applied(job) => {
            if status == StatusCode::ACCEPTED {
                server.dataset_indexes.wake();
            }
            let location = format!(
                "/api/repos/{}/{}/datasets/jobs/{}",
                repo.config.owner, repo.config.name, job.id
            );
            Ok(no_store((
                status,
                [(header::LOCATION, location)],
                Json(job),
            )))
        }
        JobOutcome::Busy => Ok(no_store(read_admission::busy())),
        JobOutcome::Missing => Err(app::Error::NotFound.into()),
        JobOutcome::Finished => Ok(no_store((
            StatusCode::CONFLICT,
            Json(json!({
                "error":{"code":"dataset_job_finished","message":"This preparation job has already finished"}
            })),
        ))),
    }
}
