//! Durable, actor-bound SQL over a pinned sharded split.
use super::*;
use crate::{
    auth::Identity,
    cells::repository::{
        dataset_exports::Format,
        dataset_jobs::{Receipt, Status},
        dataset_sql::{
            Action, Batch, Change, Command, History, Inspect, Outcome, Plan, Position, Task,
        },
    },
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    format: Format,
}

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/queries",
            get(history).post(submit),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/queries/{id}/export",
            get(download),
        )
        .route(
            "/api/repos/{owner}/{name}/datasets/queries/{id}",
            get(status).delete(cancel),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    request_id: String,
    rev: String,
    config: String,
    split: String,
    query: String,
}

pub(super) async fn actor(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
) -> Result<Identity, Problem> {
    let current = app::membership(server, principal, repo).await?;
    // The persisted worker credential is capped at Write. Recheck its
    // durable admin role without accepting write-scoped HTTP tokens.
    let allowed = if principal.is_persisted_actor() {
        current.principal.write_role(repo.id) == Some(crate::RepositoryAccess::Admin)
    } else {
        current.principal.can_admin(repo.id)
    };
    if !allowed {
        return Err(app::Error::Forbidden.into());
    }
    Ok(app::actor(&current.principal)?)
}

async fn change(
    server: &Server,
    repo: &Repository,
    id: Uuid,
    action: Action,
) -> Result<Outcome, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let cmd = Command {
        scope: index::scope(repo),
        id,
        action,
    };
    Ok(cell
        .client
        .command::<Change>(cell.target, app::mutation_identity()?, cmd)
        .await
        .map_err(app::Error::Cell)?
        .output)
}

async fn submit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(req): Json<Submission>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    actor(&server, &repo, &principal).await?;
    if req.query.len() > 2048 {
        return Err(input("Query too long"));
    }
    let id = Uuid::from_bytes(app::submission_id(&req.request_id)?);
    let Ok(_read) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let prepare = async {
        let selector = index::Selector {
            rev: req.rev,
            config: req.config,
            split: req.split,
        };
        let key = index::resolve(&server, &repo, &selector, &cancel).await?;
        let Some(Status::Complete(Receipt::Sharded { root, rows, .. })) =
            index::observe(&server, &repo, &key).await?
        else {
            return Err(input(
                "Prepare the sharded Parquet split before submitting SQL",
            ));
        };
        let reductions = sharded::sql::reductions(&server, &repo, &root, rows, &req.query).await?;
        let actor = actor(&server, &repo, &principal).await?;
        Ok::<_, Problem>(Plan {
            actor,
            local: principal.is_local(),
            sql: req.query,
            root,
            rows,
            reductions,
            target: key.target(),
        })
    };
    let plan = tokio::time::timeout(DEADLINE, prepare)
        .await
        .map_err(|_| Problem::Timeout)??;
    match change(&server, &repo, id, Action::Submit(Box::new(plan))).await? {
        Outcome::Accepted => {
            server.dataset_indexes.wake();
            Ok(no_store((StatusCode::ACCEPTED, Json(json!({"id":id})))))
        }
        Outcome::Conflict => Err(input("Query request ID was already used")),
        _ => Err(Problem::Busy),
    }
}

async fn history(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selector): Query<index::Selector>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let who = actor(&server, &repo, &principal).await?;
    let Ok(_permit) = read_admission::acquire_metadata(&server) else {
        return Err(Problem::Busy);
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let key = tokio::time::timeout(DEADLINE, index::resolve(&server, &repo, &selector, &cancel))
        .await
        .map_err(|_| Problem::Timeout)??;
    let cell = app::repository_cell(&server, &repo)?;
    let items = cell
        .client
        .query::<History>(cell.target, None, (key.target(), who))
        .await
        .map_err(app::Error::Cell)?
        .output;
    actor(&server, &repo, &principal).await?;
    Ok(no_store(Json(items)))
}

async fn download(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Query(download): Query<Download>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let Ok(permit) = read_admission::acquire_bulk(&server) else {
        return Err(Problem::Busy);
    };
    let view = inspect(&server, &repo, &principal, id).await?;
    let rows = view.rows.ok_or(app::Error::NotFound)?;
    let selector = index::Selector {
        rev: view.commit,
        config: view.config,
        split: view.split,
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    // Recheck reachability without opening shards or re-executing SQL.
    tokio::time::timeout(DEADLINE, index::resolve(&server, &repo, &selector, &cancel))
        .await
        .map_err(|_| Problem::Timeout)??;
    let (mime, extension, body) =
        tokio::task::spawn_blocking(move || -> Result<_, index::Error> {
            let mut body = Vec::new();
            for row in rows {
                serde_json::to_writer(&mut body, &row)?;
                body.push(b'\n');
            }
            let text = std::str::from_utf8(&body).map_err(|_| index::Error::Invalid)?;
            let limit = 2 << 20;
            Ok(match download.format {
                Format::Csv => (
                    "text/csv; charset=utf-8",
                    "csv",
                    index::export_csv(text, limit, &cancel, None)?,
                ),
                Format::Parquet => (
                    "application/vnd.apache.parquet",
                    "parquet",
                    index::export_parquet(text, limit, &cancel, None)?,
                ),
                Format::Jsonl => ("application/x-ndjson", "jsonl", body),
            })
        })
        .await
        .map_err(index::Error::from)??;
    actor(&server, &repo, &principal).await?;
    let disposition = format!("attachment; filename=query-{id}.{extension}");
    Ok(read_admission::retain(
        no_store((
            [
                (header::CONTENT_TYPE, mime),
                (header::CONTENT_DISPOSITION, disposition.as_str()),
            ],
            body,
        )),
        permit,
    ))
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    Ok(no_store(Json(
        inspect(&server, &repo, &principal, id).await?,
    )))
}

async fn inspect(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    id: Uuid,
) -> Result<crate::cells::repository::dataset_sql::View, Problem> {
    let who = actor(server, repo, principal).await?;
    let cell = app::repository_cell(server, repo)?;
    let view = cell
        .client
        .query::<Inspect>(cell.target, None, (index::scope(repo), id, who))
        .await
        .map_err(app::Error::Cell)?
        .output
        .ok_or(app::Error::NotFound)?;
    actor(server, repo, principal).await?;
    Ok(view)
}

async fn cancel(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let who = actor(&server, &repo, &principal).await?;
    match change(&server, &repo, id, Action::Cancel(who)).await? {
        Outcome::Accepted => Ok(StatusCode::NO_CONTENT.into_response()),
        _ => Err(app::Error::NotFound.into()),
    }
}

pub(super) async fn run(server: &Server, repo: &Repository, id: Uuid) -> Result<bool, Problem> {
    // The dispatcher already owns a dataset compute slot. Never borrow a
    // foreground page or interactive Iceberg query permit for a partition.
    let lease = Uuid::now_v7();
    let Outcome::Claimed(task) = change(server, repo, id, Action::Claim { lease }).await? else {
        return Ok(false);
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let execute = execute(server, repo, &task, &cancel);
    let action = match tokio::time::timeout(Duration::from_secs(150), execute).await {
        Ok(Ok((_, None))) => Action::TooLarge { lease },
        Ok(Ok((next, Some(values)))) => Action::Complete {
            lease,
            next,
            values,
        },
        Ok(Err(Problem::Busy)) | Err(_) => return Ok(false),
        Ok(Err(error)) => {
            tracing::debug!(%id,%error,"Dataset SQL partition failed");
            Action::Fail { lease }
        }
    };
    Ok(matches!(
        change(server, repo, id, action).await?,
        Outcome::Accepted
    ))
}

async fn execute(
    server: &Server,
    repo: &Repository,
    task: &Task,
    cancel: &CancellationToken,
) -> Result<(Option<Position>, Option<Batch>), Problem> {
    // Re-resolve account suspension and current repository grants on each
    // replica. A local job cannot cross into an authenticated deployment.
    let principal = if task.plan.local && server.auth.is_none() {
        Principal::local().scoped_to_repository(Some(repo.id))
    } else {
        Principal::table_maintenance(repo.id, task.plan.actor.clone())
    };
    actor(server, repo, &principal).await?;
    let split = &task.plan.target.split;
    let selector = index::Selector {
        rev: split.commit.clone(),
        config: split.config.clone(),
        split: split.split.clone(),
    };
    let (key, data) = index::resolve_open(server, repo, &selector, cancel).await?;
    let result = async {
        if key.target() != task.plan.target {
            return Err(index::Error::Invalid.into());
        }
        let reader = sharded::Reader::new(
            server,
            &principal,
            repo,
            &data,
            cancel,
            &server.dataset_indexes.projections,
            None,
        );
        sharded::sql::partition(&reader, task).await
    }
    .await;
    data.operation.finish(Ok(())).await?;
    actor(server, repo, &principal).await?;
    result
}
