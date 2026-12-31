//! Actor-bound exports of source ranges and complete pinned viewer selections.
use super::*;
use crate::cells::repository::{
    dataset_exports::{
        Action, Change, Format, Inspect, Job, MAX_BYTES, MAX_ROWS, Outcome, PARTITIONED_ROWS, Plan,
        State as ExportState, VIEW_BYTES, VIEW_ROWS, View,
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
    offset: Option<u64>,
    count: Option<usize>,
    view: Option<View>,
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
            let mut parts = Vec::new();
            if job.state == ExportState::Ready {
                for (position,index) in job.order().into_iter().enumerate() {
                    let part = &job.parts[index];
                    let Some(artifact) = part.artifact.as_ref().filter(|a|a.bytes>0) else {continue};
                    let range = job.range(index);
                    parts.push(json!({
                        "number":position+1, "offset":range.start, "count":range.len(),
                        "matched":part.matched, "bytes":artifact.bytes,
                        "blake3":blake3::Hash::from_bytes(artifact.digest).to_string()
                    }));
                }
            }
            json!({
                "part_count":job.parts.len(),"completed":job.parts.iter().filter(|p|p.artifact.is_some()).count(),"parts":parts,
                "id": job.id, "source": job.plan.target.split,
                "offset": job.plan.offset, "count": job.plan.count,
                "format": format(&job), "view":job.plan.view,"selection":job.plan.view.is_some(),"matched":job.matched,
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
    let state = index::observe(&server, &repo, &key).await?;
    let (receipt, rows) = match state {
        Some(Status::Complete(
            receipt @ (Receipt::Ready { rows, .. }
            | Receipt::Sharded { rows, .. }
            | Receipt::Columnar { rows, .. }),
        )) => (receipt, rows),
        _ => return Err(input("Prepare the split before exporting rows")),
    };
    let (offset, count) = match (&req.view, req.offset, req.count) {
        (Some(view), None, None) => {
            rows::view_selection(view)?;
            if view.columns.as_deref().is_some_and(|ids| {
                ids.len() > 1024 || ids.split(',').any(|id| id.parse::<u32>().is_err())
            }) {
                return Err(input("Pass comma-separated dataset field IDs"));
            }
            if view.partitioned {
                if rows == 0 || rows > PARTITIONED_ROWS as u64 || view.sort.is_some() {
                    return Err(input(
                        "Partitioned views require source order and 1 to 2,000,000 source rows",
                    ));
                }
                (0, rows as usize)
            } else {
                (0, VIEW_ROWS)
            }
        }
        (None, Some(offset), Some(count))
            if (1..=MAX_ROWS).contains(&count)
                && offset
                    .checked_add(count as u64)
                    .is_some_and(|end| end <= rows) =>
        {
            (offset, count)
        }
        _ => return Err(input("Select 1 to 10,000 source rows or a complete view")),
    };
    let schema = if let Some(view) = req
        .view
        .as_ref()
        .filter(|v| v.partitioned && v.format != Format::Jsonl)
    {
        let fields = tokio::time::timeout(
            DEADLINE,
            index::export_schema(&server, &repo, &key, &receipt, view.columns.as_deref()),
        )
        .await
        .map_err(|_| Problem::Timeout)??;
        if fields.is_empty()
            || fields.len() > 1024
            || fields
                .keys()
                .any(|s| s.is_empty() || s.contains('\0') || s.len() > 256)
        {
            return Err(input("Choose JSONL or select fewer, named fields"));
        }
        Some(fields)
    } else {
        None
    };
    let plan = Plan {
        schema,
        target: key.target(),
        actor: queries::actor(&server, &repo, &principal).await?,
        local: principal.is_local(),
        offset,
        count,
        view: req.view,
    };
    if serde_json::to_vec(&plan).map_err(index::Error::from)?.len() > 4096 {
        return Err(input(
            "Reduce the size of the export selection or choose JSONL",
        ));
    }
    match change(
        &server,
        &repo,
        id,
        Action::Submit(Box::new(plan), Uuid::now_v7()),
    )
    .await?
    {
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

fn format(job: &Job) -> Format {
    job.plan.view.as_ref().map_or(Format::Jsonl, |v| v.format)
}

fn limit(job: &Job) -> u64 {
    if job.plan.view.is_some() {
        VIEW_BYTES
    } else {
        MAX_BYTES
    }
}

fn path(repo: &Repository, job: &Job, part: Option<usize>) -> object_store::path::Path {
    repo.layout.repo_path(&format!(
        "v2/derived/dataset-exports-v1/{}/{}{}.{}",
        repo.id,
        job.object,
        part.map(|i| format!("-part-{}", i + 1)).unwrap_or_default(),
        match format(job) {
            Format::Jsonl => "jsonl",
            Format::Csv => "csv",
            Format::Parquet => "parquet",
        }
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    part: Option<usize>,
}

async fn download(
    Query(request): Query<Download>,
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
    let part = match (job.parts.is_empty(), request.part) {
        (true, None) => None,
        (false, Some(n)) if n > 0 && n <= job.parts.len() => Some(job.order()[n - 1]),
        _ => return Err(input("Select a valid export part")),
    };
    let artifact = match part {
        Some(i) => job.parts[i].artifact.as_ref().filter(|a| a.bytes > 0),
        None => job.artifact.as_ref(),
    }
    .ok_or(app::Error::NotFound)?;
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
        .get_immutable_bounded(&path(&repo, &job, part), limit(&job))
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
    let (mime, disposition) = match format(&job) {
        Format::Jsonl => ("application/x-ndjson", "attachment; filename=dataset.jsonl"),
        Format::Csv => (
            "text/csv; charset=utf-8",
            "attachment; filename=dataset.csv",
        ),
        Format::Parquet => (
            "application/vnd.apache.parquet",
            "attachment; filename=dataset.parquet",
        ),
    };
    Ok(read_admission::retain(
        no_store((
            [
                (header::CONTENT_TYPE, mime),
                (header::CONTENT_DISPOSITION, disposition),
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
    lease: Uuid,
    cancel: &CancellationToken,
) -> Result<Action, Problem> {
    let part = job.partition(lease);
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
        let mut offset = part.map_or(job.plan.offset, |i| job.range(i).start as u64);
        let end = part.map(|i| job.range(i).end as u64);
        let mut previous = None;
        let mut cursor = None;
        let mut matched = 0;
        let view = job.plan.view.as_ref();
        // An offset can be an original ordinal or a sorted rank. Never
        // derive it from the match count. Shards use opaque cursors.
        for _ in 0..256 {
            let selection = view
                .map(rows::view_selection)
                .transpose()?
                .unwrap_or(rows::Selection::Rows);
            let query = sharded::Query {
                length: if view.is_some() {
                    1000
                } else {
                    (job.plan.count - matched).min(1000)
                },
                offset: cursor.is_none().then_some(offset),
                columns: view.and_then(|v| v.columns.clone()),
                cursor: cursor.take(),
            };
            let rows::Page::Ready {
                rows,
                next_offset,
                next_cursor,
            } = index::page(&reader, &key, selection, query).await?
            else {
                return Err(Problem::Busy);
            };
            // Partition boundaries are absolute source ordinals. A sparse
            // filtered page may already contain matches in the next part.
            for row in rows {
                if let Some(end) = end {
                    if row.row_idx >= end {
                        return Ok((body, matched));
                    }
                    if row.row_idx < offset || previous.is_some_and(|i| i >= row.row_idx) {
                        return Err(index::Error::Invalid.into());
                    }
                    previous = Some(row.row_idx);
                }
                if view.is_none() && row.row_idx != job.plan.offset + matched as u64 {
                    return Err(index::Error::Invalid.into());
                }
                serde_json::to_writer(&mut body, &row.row).map_err(index::Error::from)?;
                body.push(b'\n');
                matched += 1;
                if body.len() as u64 > limit(job) && part.is_some() {
                    return Ok((body, matched));
                }
                if body.len() as u64 > limit(job) || matched > job.plan.count {
                    return Err(Problem::Budget);
                }
            }
            if end.is_some_and(|stop| next_offset.is_some_and(|next| next >= stop)) {
                return Ok((body, matched));
            }
            if view.is_none() && matched == job.plan.count {
                return Ok((body, matched));
            }
            match (next_cursor, next_offset) {
                (Some(Some(token)), _) => cursor = Some(token),
                (None, Some(next)) if next > offset => offset = next,
                (Some(None), _) | (None, None) if view.is_some() => return Ok((body, matched)),
                _ => return Err(index::Error::Invalid.into()),
            }
        }
        Err(Problem::Budget)
    }
    .await;
    data.operation.finish(Ok(())).await?;
    let (body, matched) = result?;
    // Split only a measured JSONL overflow, before creating any object.
    // Storage failures and malformed pages must not fan out into retries.
    if body.len() as u64 > limit(job) {
        return Ok(Action::Split(lease));
    }
    if part.is_some() && matched == 0 {
        queries::actor(server, repo, &principal).await?;
        return Ok(Action::Finish(
            lease,
            Some((
                Artifact {
                    bytes: 0,
                    digest: *blake3::hash(&[]).as_bytes(),
                },
                0,
            )),
        ));
    }
    let output = format(job);
    let body = if output == Format::Jsonl {
        body
    } else {
        let stop = cancel.clone();
        let schema = job.plan.schema.clone();
        if part.is_some() && schema.is_none() {
            return Err(index::Error::Invalid.into());
        }
        tokio::task::spawn_blocking(move || {
            let text = std::str::from_utf8(&body).map_err(|_| index::Error::Invalid)?;
            match output {
                Format::Csv => index::export_csv(text, VIEW_BYTES, &stop, schema.as_ref()),
                Format::Parquet => index::export_parquet(text, VIEW_BYTES, &stop, schema.as_ref()),
                Format::Jsonl => Err(index::Error::Invalid),
            }
        })
        .await
        .map_err(index::Error::from)??
    };
    let body = bytes::Bytes::from(body);
    queries::actor(server, repo, &principal).await?;
    let artifact = Artifact {
        bytes: body.len() as u64,
        digest: *blake3::hash(&body).as_bytes(),
    };
    let path = path(repo, job, part);
    match repo.store.create_strict(&path, body).await {
        Ok(()) => {}
        Err(StorageError::StateConflict { .. }) => {
            let prior = repo
                .store
                .get_immutable_bounded(&path, limit(job))
                .await
                .map_err(index::Error::from)?;
            if blake3::hash(&prior).as_bytes() != &artifact.digest {
                return Err(index::Error::Invalid.into());
            }
        }
        Err(error) => return Err(index::Error::from(error).into()),
    }
    Ok(Action::Finish(lease, Some((artifact, matched))))
}

pub(super) async fn run(server: &Server, repo: &Repository, id: Uuid) -> Result<bool, Problem> {
    let lease = Uuid::now_v7();
    let job = match change(server, repo, id, Action::Claim(lease)).await? {
        Outcome::Task(job) => job,
        Outcome::Accepted => return Ok(true),
        _ => return Ok(false),
    };
    let action = if job.state == ExportState::Running {
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        match tokio::time::timeout(
            Duration::from_secs(150),
            produce(server, repo, &job, lease, &cancel),
        )
        .await
        {
            Ok(Ok(action)) => action,
            Ok(Err(Problem::Busy | Problem::Index(index::Error::Storage(_)))) | Err(_) => {
                return Ok(false);
            }
            Ok(Err(error)) => {
                tracing::debug!(%id,%error,"Dataset export failed");
                Action::Finish(lease, None)
            }
        }
    } else {
        for i in 0..job.parts.len().max(1) {
            let part = (!job.parts.is_empty()).then_some(i);
            match repo.store.delete(&path(repo, &job, part)).await {
                Ok(()) | Err(StorageError::NotFound { .. }) => {}
                Err(error) => return Err(index::Error::from(error).into()),
            }
        }
        Action::Remove(lease)
    };
    Ok(matches!(
        change(server, repo, id, action).await?,
        Outcome::Accepted
    ))
}
