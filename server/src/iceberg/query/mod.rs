//! Authorized foreground and background execution of retained table scans and native SQL.
pub(super) mod access;
pub(super) mod admission;
pub(super) mod batch;
pub(super) mod compare;
mod explain;
pub(super) mod history;
pub(super) mod jobs;
pub(super) mod monitor;
pub(crate) mod output;
mod queued;
mod quota;
mod result_pages;
pub(super) mod retention;
pub(super) mod streaming;
pub(super) mod timing;

use crab_server_sql_protocol::{BOUNDS, DONE, Operation, ScanPlan, WORKER_HELLO, WorkerFailure};
use std::{process::Stdio, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use timing::Phase;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, Namespace, TableName, scheduler,
    snapshot::{Bound, InputScan, Pinned},
};
use crate::{
    api::read_admission,
    app,
    auth::Principal,
    cells::OperationId,
    cells::directory::sql_quota::Reservation,
    cells::repository::iceberg_query::{Action, Attempt, Change, Input, Job, Outcome, Part},
    metrics::SqlPhase,
    repository::Repository,
    server::Server,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "IcebergQuery"))]
pub(crate) struct Request {
    #[serde(skip)]
    pub(super) background: bool,
    request_id: Uuid,
    rev: String,
    inputs: Vec<Source>,
    sql: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "IcebergSource"))]
pub(crate) struct Source {
    alias: String,
    namespace: Vec<String>,
    table: String,
    snapshot: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct IcebergQueryInput<'a> {
    alias: &'a str,
    uuid: Uuid,
    schema: i32,
    snapshot: Option<String>,
    scan: super::dependencies::scan::Metrics,
}

#[cfg(test)]
pub(crate) use super::dependencies::scan::Metrics;

impl Request {
    fn deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::now()
            + Duration::from_secs(if self.background {
                crab_server_sql_protocol::BACKGROUND_SECONDS
            } else {
                45
            })
    }

    fn tables(&self) -> Result<Vec<(TableName, Option<i64>)>, CatalogError> {
        self.inputs
            .iter()
            .map(|input| {
                let table = TableName::new(Namespace::new(input.namespace.clone())?, &input.table)?;
                // Match the repository UI's decimal strings. Snapshot IDs need
                // more precision than JavaScript numbers can represent.
                let snapshot = input
                    .snapshot
                    .as_deref()
                    .map(str::parse::<i64>)
                    .transpose()
                    .map_err(|_| CatalogError::BadRequest("Choose a retained snapshot".into()))?;
                Ok((table, snapshot))
            })
            .collect::<Result<Vec<_>, CatalogError>>()
    }
}

pub(super) fn busy() -> CatalogError {
    CatalogError::Unavailable("Table query capacity is unavailable".into())
}

#[derive(Deserialize, Default)]
pub(super) struct Options {
    #[serde(default)]
    background: bool,
    #[serde(default)]
    recover: bool,
    #[serde(default)]
    explain: bool,
}

pub(super) async fn execute(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    axum::extract::Query(options): axum::extract::Query<Options>,
    Json(mut request): Json<Request>,
) -> Result<Response, CatalogError> {
    if options.explain && (options.background || options.recover) {
        return Err(CatalogError::BadRequest(
            "Explain cannot submit or retain a query".into(),
        ));
    }
    request.background = options.background;
    submit(server, principal, address, request, None, options).await
}

async fn submit(
    server: Arc<Server>,
    principal: Principal,
    address: (String, String),
    request: Request,
    comparison: Option<compare::Spec>,
    options: Options,
) -> Result<Response, CatalogError> {
    let Options {
        recover, explain, ..
    } = options;
    let background = request.background;
    let started = tokio::time::Instant::now();
    let repository = app::repository(&server, &principal, &address).map_err(super::app_failure)?;
    let principal = access::require(&server, &repository, &principal).await?;
    let actor = app::actor(&principal).map_err(super::app_failure)?;
    let (reference, _) = crab_s3_gateway::namespace::resolve_reference(&request.rev)
        .map_err(|_| CatalogError::BadRequest("Choose a Git branch, tag, or commit".into()))?;
    let mut aliases = std::collections::HashSet::new();
    if !(1..=2).contains(&request.inputs.len())
        || request.sql.len() > 8192
        || request.inputs.iter().any(|input| {
            let name = &input.alias;
            name.len() > 64
                || !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                || !aliases.insert(name)
        })
    {
        return Err(CatalogError::BadRequest(
            "Use one or two unique lowercase aliases and at most 8 KiB of SQL".into(),
        ));
    }
    request.tables()?;
    let account = blake3::hash(&super::tree::canonical(&(&actor.issuer, &actor.subject))?);
    let mut submission = crate::cells::repository::iceberg_history::Submission {
        restart: (background && recover).then(|| {
            crate::cells::repository::iceberg_query::Restart {
                reader: None,
                actor: actor.clone(),
                ownership: repository.ownership_epoch,
                placement: repository.identity.placement_generation(),
            }
        }),
        comparison: comparison
            .as_ref()
            .filter(|_| background)
            .map(|spec| serde_json::to_string(&(spec, &request)))
            .transpose()
            .map_err(|_| busy())?,
        owner: history::owner(&repository, &actor)?,
        statement_hash: blake3::hash(request.sql.as_bytes()).to_hex().to_string(),
        statement: if recover {
            let bytes = super::tree::canonical(&request)?;
            if bytes.len() > 64 << 10 {
                return Err(CatalogError::BadRequest(
                    "Statement exceeds the recovery limit".into(),
                ));
            }
            Some(Box::new(request.clone()))
        } else {
            None
        },
        background,
    };
    let digest = blake3::hash(&super::tree::canonical(&(
        repository.ownership_epoch,
        repository.identity.placement_generation(),
        actor.issuer,
        actor.subject,
        &request,
    ))?)
    .to_hex()
    .to_string();
    let digest = if recover {
        format!("recover/{digest}")
    } else {
        digest
    };
    let digest = if let Some(spec) = &comparison {
        blake3::hash(&super::tree::canonical(&("compare", digest, spec))?)
            .to_hex()
            .to_string()
    } else if background {
        format!("background/{digest}")
    } else {
        digest
    };
    let lease = Attempt {
        request: request.request_id,
        lease: Uuid::now_v7(),
    };
    if background && recover && comparison.is_none() {
        let catalog = Catalog {
            server,
            repository,
            principal,
            reference,
        };
        return queued::submit(catalog, lease, *account.as_bytes(), submission, digest).await;
    }
    let ticket = server
        .iceberg
        .coordinators
        .enter(account, repository.organization)?;
    let comparison = comparison
        .map(|spec| {
            server.iceberg.comparisons.register(
                &server,
                submission.owner.clone(),
                request.request_id,
                spec,
                background.then_some(lease.lease),
            )
        })
        .transpose()?;
    let cancel = comparison.as_ref().map_or_else(
        || server.cancellation.child_token(),
        |c| c.stop.child_token(),
    );
    let reservation = Reservation {
        account: *account.as_bytes(),
        organization: repository.organization,
        attempt: lease.lease,
    };
    let catalog = Catalog {
        server: Arc::clone(&server),
        repository,
        principal,
        reference,
    };
    let _disconnect = (!background).then(|| cancel.clone().drop_guard());
    let (ack, accepted) = tokio::sync::oneshot::channel();
    // Keep cleanup tracked after a client disconnect. The Cell lease bounds
    // recovery if the process dies before it can release its attempt.
    let host = server.clone();
    let work = timing::scope(started, async move {
        let queued = catalog.server.metrics.start_sql(SqlPhase::Admission);
        let admission = tokio::select! {
            _ = cancel.cancelled() => Err(busy()),
            result = ticket.acquire(&catalog.server, background) => result,
        };
        let (permit, bulk, class) = admission?;
        ticket.opening(catalog.repository.id)?;
        queued.finish(true);

        Phase::Admit.end();
        let _bulk = bulk;
        let _class = class;
        let deadline = request.deadline();
        let candidate = tokio::select! {
            _ = cancel.cancelled() => return Err(busy()),
            _ = tokio::time::sleep_until(deadline) => return Err(busy()),
            opened = Pinned::acquire(&catalog, &catalog.reference, background, submission.restart.as_mut()) => opened,
        };
        if explain {
            // Planning is a foreground read. It must never claim a run ID,
            // retain a statement or evict a receipt from query history.
            let reader = candidate?;
            let _ = ticket.submitting()?;
            let result = explain::plan(&catalog, reader, &request, &cancel, deadline).await;
            catalog.audit("explain", None, result.is_ok());
            return result;
        }
        // Resolve first so admission and commit binding share one Cell
        // transaction. No table lookup can precede the winning binding.
        let commit = candidate.as_ref().ok().map(Pinned::commit);
        let pending_reader = submission.restart.as_ref().and_then(|s| s.reader.clone());
        let input = Input {
            attempt: lease,
            action: Action::Begin {
                digest,
                commit,
                submission,
            },
        };
        // Register before the Cell makes this run visible to DELETE.
        let _active = background.then(|| catalog.server.iceberg.jobs.track(lease.lease, &cancel));
        let shared = candidate.as_ref().is_ok_and(Pinned::shared);
        let claimed = batch::submit(&catalog.server, &catalog.repository, input, || {
            Ok(batch::Window::claim(
                &catalog.server,
                shared,
                ticket.submitting()?,
            ))
        })
        .await;
        let (bound, resume, window) = match claimed {
            Ok((Outcome::Unresolved, _)) => return Err(candidate.err().unwrap_or_else(busy)),
            Ok((Outcome::Claimed(commit), window)) => (commit, None, window),
            Ok((Outcome::Resumed(job), _)) => (
                Some(job.commit.clone()),
                Some(job),
                batch::Window::default(),
            ),
            other => {
                if let Ok(reader) = candidate {
                    reader.finish(Ok(())).await?;
                }
                if let Ok((Outcome::Existing(id), _)) = other {
                    if let Some(reader) = pending_reader {
                        retention::release(&catalog.repository, reader).await;
                    }
                    let _ = ack.send(id);
                    return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
                }
                return Err(other.err().unwrap_or_else(busy));
            }
        };
        // A 202 is safe only after the Cell has atomically pinned the
        // revision and recorded this actor's run. Lost replies reuse its ID.
        let _ = ack.send(lease.lease);
        #[cfg(test)]
        if background
            && catalog
                .server
                .iceberg
                .stop_after_sql_acceptance
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            // Simulate coordinator loss before plan registration. Release
            // the local reader but leave the accepted Cell lease untouched.
            candidate?.finish(Ok(())).await?;
            return Err(busy());
        }
        let result = async {
            let reader = match bound {
                Some(commit) if !candidate.as_ref().is_ok_and(|view| view.commit() == commit) => {
                    if let Ok(current) = candidate {
                        current.finish(Ok(())).await?;
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(busy()),
                        _ = tokio::time::sleep_until(deadline) => return Err(busy()),
                        reader = Pinned::at(&catalog, &commit, background) => reader?,
                    }
                }
                _ => candidate?,
            };
            if let Some(session) = &comparison {
                return session
                    .run(&catalog, reader, &request, &cancel, deadline, lease)
                    .await
                    .map(|(commit, inputs, bytes)| (commit, inputs, Payload::Buffered(bytes)));
            }
            run(&catalog, reader, &request, &cancel, deadline, lease, resume).await
        }
        .await;
        let result = async {
            // Preserve a distributed job on transient storage or capacity
            // failures. Explicit disconnects still discard the attempt.
            let mut object = None;
            let result = match result {
                Ok((commit, inputs, payload)) if background => {
                    history::stage(&catalog, lease, payload, &cancel, comparison.is_some())
                        .await
                        .map(|(bytes, manifest)| {
                            object = manifest;
                            (commit, inputs, bytes)
                        })
                }
                Ok((_, _, Payload::Stored(_))) => Err(busy()),
                Ok((commit, inputs, Payload::Buffered(bytes))) => Ok((commit, inputs, bytes)),
                Err(e) => Err(e),
            };
            let defer = comparison.is_none()
                && !background
                && !cancel.is_cancelled()
                && matches!(result, Err(CatalogError::Unavailable(_)));
            let done = history::completion(
                &result,
                background,
                cancel.is_cancelled(),
                comparison.is_some(),
                object,
            );
            let input = Input {
                attempt: lease,
                action: Action::Finish { done, defer },
            };
            let window = if result.is_ok() {
                window
            } else {
                batch::Window::default()
            };
            let publication = catalog.server.metrics.start_sql(SqlPhase::Publication);
            let (outcome, _) =
                batch::submit(&catalog.server, &catalog.repository, input, || Ok(window)).await?;
            if scheduler::shuffle::reclaim(&catalog.repository, lease.request, outcome).await
                != Outcome::Accepted
            {
                return Err(busy());
            }
            publication.finish(true);
            let output = result?;
            if !background {
                authorize(&catalog).await?;
                Phase::Authorize.end();
            }
            Ok(output)
        }
        .await;
        catalog.audit("query", None, result.is_ok());
        let (commit, inputs, bytes) = result?;
        if let Some(session) = comparison
            && !background
        {
            return session.publish(&catalog.server, bytes);
        }
        if background {
            return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
        }
        let timing = timing::header();
        Ok((
            Extension(crate::server::http::HandlerTiming {
                started: started.into_std(),
                finished: timing::finished(),
            }),
            [
                ("server-timing", timing.as_str()),
                (header::CACHE_CONTROL.as_str(), "no-store"),
                (
                    header::CONTENT_TYPE.as_str(),
                    "application/vnd.apache.arrow.stream",
                ),
                ("x-crab-commit", commit.as_str()),
                ("x-crab-table-inputs", inputs.as_str()),
            ],
            super::snapshot::body(bytes, permit),
        )
            .into_response())
    });
    let task = server
        .receives
        .spawn(async move { quota::run(&host, reservation, false, work).await });
    if background && let Ok(id) = accepted.await {
        return Ok(acknowledgement(id));
    }
    task.await.map_err(|_| busy())?
}

fn acknowledgement(id: Uuid) -> Response {
    (
        axum::http::StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({"id":id})),
    )
        .into_response()
}

pub(super) async fn authorize(catalog: &Catalog) -> Result<(), CatalogError> {
    authorize_inputs(catalog, &[]).await
}

// Check both inputs together after resolving UUIDs at the pinned commit.
// Repository grants still govern retained results and in-flight work.
async fn authorize_inputs(catalog: &Catalog, bindings: &[Bound]) -> Result<(), CatalogError> {
    let repo = &catalog.repository;
    let current = catalog
        .server
        .repositories
        .by_id(repo.id)
        .ok_or_else(super::missing_repository)?;
    if current.ownership_epoch != repo.ownership_epoch || current.identity != repo.identity {
        return Err(super::missing_repository());
    }
    let principal = access::require(&catalog.server, &current, &catalog.principal).await?;
    if !bindings.is_empty() && !principal.table_query_admin(current.id) {
        let tables = bindings
            .iter()
            .map(|bound| bound.identity().map(|id| id.0))
            .collect::<Result<Vec<_>, _>>()?;
        let scope = super::maintenance::scope(&current);
        if read::<crate::cells::repository::iceberg_controls::Overview>(
            &catalog.server,
            &current,
            (scope, tables, false),
        )
        .await?
        .restricted
        {
            return Err(CatalogError::Forbidden(
                "A table policy limits new SQL runs to repository administrators".into(),
            ));
        }
    }
    Ok(())
}

// Only repeat read-only Cell lookups during transient unavailability.
// Mutations have a separate identity-bound retry in the Cell client.
pub(super) async fn read<Q: crate::cells::application::Read>(
    server: &Server,
    repo: &Repository,
    input: Q::Input,
) -> Result<Q::Output, CatalogError>
where
    Q::Input: Clone,
{
    let cell = app::repository_cell(server, repo).map_err(super::app_failure)?;
    let attempt = || cell.client.query::<Q>(&cell.target, None, input.clone());
    let mut result = attempt().await;
    if matches!(result, Err(crate::cells::Error::Unavailable)) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        for delay in [250, 1000] {
            // Closed ingress belongs to a draining or fenced node. Only
            // another owner can recover it, so stop retrying on this client.
            if cell.client.is_closed() {
                break;
            }
            let retry = async {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if cell.client.is_closed() {
                    return Err(crate::cells::Error::Unavailable);
                }
                attempt().await
            };
            result = tokio::select! {
                biased;
                _ = server.cancellation.cancelled() => return Err(busy()),
                _ = tokio::time::sleep_until(deadline) => break,
                value = retry => value,
            };
            if !matches!(result, Err(crate::cells::Error::Unavailable)) {
                break;
            }
        }
    }
    if matches!(result, Err(crate::cells::Error::Unavailable)) {
        tracing::warn!(repository=%repo.id, operation=Q::ID, closed=cell.client.is_closed(),
            "Iceberg Cell read unavailable");
    }
    app::query_output(result).map_err(super::app_failure)
}

pub(super) async fn change(
    server: &Server,
    repo: &Repository,
    attempt: Attempt,
    action: Action,
) -> Result<Outcome, CatalogError> {
    let (outcome, _) = batch::submit(server, repo, Input { attempt, action }, || {
        Ok(batch::Window::default())
    })
    .await?;
    Ok(scheduler::shuffle::reclaim(repo, attempt.request, outcome).await)
}

fn accepted(outcome: Outcome) -> Result<Outcome, CatalogError> {
    match outcome {
        Outcome::Busy => Err(busy()),
        Outcome::QueueFull => Err(CatalogError::QuotaExceeded),
        Outcome::OutputFull => Err(CatalogError::Worker(WorkerFailure::ResourceLimit)),
        Outcome::Conflict => Err(CatalogError::CommitFailed(
            "Query ID already bound to different inputs".into(),
        )),
        Outcome::Expired => Err(CatalogError::BadRequest(
            "Use a fresh UUIDv7 query ID within 15 minutes of issuance".into(),
        )),
        accepted => Ok(accepted),
    }
}

pub(super) enum Payload {
    Buffered(Vec<u8>),
    Stored(crate::cells::repository::iceberg_outputs::Manifest),
}

async fn run(
    catalog: &Catalog,
    reader: Pinned<'_>,
    request: &Request,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    lease: Attempt,
    resume: Option<Job>,
) -> Result<(String, String, Payload), CatalogError> {
    let execution = catalog.server.metrics.start_sql(SqlPhase::Execution);
    let commit = reader.commit();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Failure::Catalog(busy())),
        _ = tokio::time::sleep_until(deadline) => {
            tracing::warn!(repository=%catalog.repository.id, request=%lease.request,
                background=request.background, "Iceberg execution deadline reached");
            Err(Failure::Catalog(CatalogError::Unavailable("Table query execution deadline reached".into())))
        },
        error = scheduler::maintain(catalog,lease,true), if request.background => Err(error.into()),
        error = reader.expired() => Err(error.into()),
        result = async {
            let planning = catalog.server.metrics.start_sql(SqlPhase::Planning);
            let prepared = Prepared::open(catalog, &reader, request).await?;
            planning.finish(true);
            let inputs = prepared.inputs.iter().map(|i| (i.table, i.schema, i.snapshot)).collect::<Vec<_>>();
            let (metrics, bytes) = scheduler::execute(catalog, &reader, request, lease, resume, prepared).await?;
            Phase::Execute.end();
            Ok::<_, Failure>((inputs.into_iter().zip(metrics).collect::<Vec<_>>(), bytes))
        } => result,
    };
    // A decoder may pull another group until the worker finishes. Drop
    // the read pin only after the worker exits or is cancelled.
    let output = reader.finish(result).await;
    execution.finish(output.is_ok());
    let (rows, bytes) = output?;
    let inputs = request
        .inputs
        .iter()
        .zip(rows)
        .map(
            |(source, ((table, schema, snapshot), metrics))| IcebergQueryInput {
                alias: &source.alias,
                uuid: table,
                schema,
                snapshot: snapshot.map(|s| s.to_string()),
                scan: metrics,
            },
        )
        .collect::<Vec<_>>();
    let inputs = serde_json::to_string(&inputs).map_err(|_| busy())?;
    Phase::Finish.end();
    Ok((commit, inputs, bytes))
}

pub(super) async fn persisted(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    job: &Job,
) -> Result<(Catalog, Request), CatalogError> {
    let catalog = restore_catalog(
        server,
        repo,
        &job.actor,
        job.ownership,
        job.placement,
        &job.commit,
    )
    .await?;
    let mut request: Request = serde_json::from_str(&job.request).map_err(|_| busy())?;
    request.background = job.background;
    Ok((catalog, request))
}

async fn restore_catalog(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    identity: &crate::auth::Identity,
    ownership: u32,
    placement: u64,
    commit: &str,
) -> Result<Catalog, CatalogError> {
    if server.s3.is_none()
        || repo.ownership_epoch != ownership
        || repo.identity.placement_generation() != placement
    {
        return Err(busy());
    }
    // Peer and recovery work must recheck the durable grant without borrowing
    // the scheduling browser session or the maintenance worker's write ceiling.
    let actor = Principal::table_query(repo.id, identity.clone());
    let principal = access::require(server, repo, &actor).await?;
    Ok(Catalog {
        server: server.clone(),
        repository: repo.clone(),
        principal,
        reference: commit.to_owned(),
    })
}

pub(crate) async fn dispatch(
    server: Arc<Server>,
    mut wakes: tokio::sync::mpsc::Receiver<crate::cells::repository::iceberg_wakes::Wake>,
) -> crate::Result<()> {
    use futures_util::{StreamExt, future::join_all, stream::FuturesUnordered};
    use std::collections::HashSet;

    let mut active = HashSet::new();
    let mut pending = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            () = server.cancellation.cancelled() => break,
            Some((repo, requests)) = pending.next(), if !pending.is_empty() => {
                for request in requests {
                    active.remove(&(repo, request));
                }
            }
            message = wakes.recv(), if pending.len() < 4 => {
                let Some(mut wake) = message else { break };
                if server.s3.is_none() {
                    wake.work.requests.clear();
                    wake.work.queued.clear();
                }
                let Some(repo) = server.repositories.by_id(wake.repository) else { continue };
                // Coalesce duplicate jobs without blocking a later expired
                // lease in the same repository behind a long recovery.
                let requests: Vec<_> = wake.work.requests.into_iter().filter(|&id| active.insert((repo.id, id))).collect();
                if requests.is_empty() && wake.work.cleanup.is_empty() && wake.work.queued.is_empty() {
                    continue;
                }
                let server = &server;
                pending.push(async move {
                    // Delivery can outlive the owner. A successful lookup
                    // still needs a fenced Resume for each expired lease.
                    if matches!(server.local_repository_owner(&repo).await, Ok(true)) {
                        tokio::join!(
                            join_all(requests.iter().map(|&id| recover(server, &repo, id))),
                            output::cleanup(server, &repo, wake.work.cleanup),
                            join_all(wake.work.queued.into_iter().map(|entry| queued::start(server, &repo, entry.attempt, entry.account, entry.share, None)))
                        );
                    }
                    (repo.id, requests)
                });
            }
        }
    }
    // Let cancelled attempts release their pins and settle the ledger.
    while pending.next().await.is_some() {}
    Ok(())
}

pub(super) async fn recover(server: &Arc<Server>, repo: &Arc<Repository>, request: Uuid) {
    if server.iceberg.pressure.stalled()
        || !server.accepts_new_cells()
        || !scheduler::has_capacity(server)
    {
        return;
    }
    let Ok(_class) = server.iceberg.background.clone().try_acquire_owned() else {
        return;
    };
    let Ok(_permit) = server.iceberg.queries.clone().try_acquire_owned() else {
        return;
    };
    let Ok(_bulk) = read_admission::acquire_bulk(server) else {
        return;
    };
    let lease = Attempt {
        request,
        lease: Uuid::now_v7(),
    };
    let cancel = server.cancellation.child_token();
    let _active = server.iceberg.jobs.track(lease.lease, &cancel);
    let Ok(outcome) = change(server, repo, lease, Action::Resume).await else {
        return;
    };
    // Resume can also sweep an expired job. Only a lease takeover
    // starts a recovery attempt.
    if !matches!(
        outcome,
        Outcome::Resumed(_) | Outcome::RecoverBackground(_) | Outcome::Restart { .. }
    ) {
        return;
    }
    execute_attempt(server, repo, lease, outcome, cancel, false).await;
}

async fn execute_attempt(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    lease: Attempt,
    outcome: Outcome,
    cancel: CancellationToken,
    reserved: bool,
) {
    let request = lease.request;
    let recovery = server.metrics.start_sql(SqlPhase::Recovery);
    let background = !matches!(outcome, Outcome::Resumed(_));
    let mut object = None;
    let result = async {
        let (catalog, request, resume, deadline) = match outcome {
            Outcome::Restart {
                scope,
                commit,
                statement,
                remaining_ms,
            } => {
                let deadline = tokio::time::Instant::now() + Duration::from_millis(remaining_ms);
                let catalog = restore_catalog(
                    server,
                    repo,
                    &scope.actor,
                    scope.ownership,
                    scope.placement,
                    &commit,
                )
                .await?;
                let mut input: Request = serde_json::from_str(&statement).map_err(|_| busy())?;
                if input.request_id != request {
                    return Err(CatalogError::Internal(
                        "SQL restart binding mismatch".into(),
                    ));
                }
                input.background = true;
                (catalog, input, None, deadline)
            }
            Outcome::Resumed(job) | Outcome::RecoverBackground(job) => {
                let (catalog, input) = persisted(server, repo, &job).await?;
                let deadline = input.deadline();
                (catalog, input, Some(job), deadline)
            }
            _ => return Ok(None),
        };
        let actor = app::actor(&catalog.principal).map_err(super::app_failure)?;
        let account = blake3::hash(&super::tree::canonical(&(&actor.issuer, &actor.subject))?);
        let reservation = Reservation {
            account: *account.as_bytes(),
            organization: repo.organization,
            attempt: lease.lease,
        };
        let execution = async {
            if request.background {
                retention::renew(&catalog, lease).await?;
            }
            let reader = Pinned::at(&catalog, &catalog.reference, request.background).await?;
            let (commit, inputs, payload) =
                run(&catalog, reader, &request, &cancel, deadline, lease, resume).await?;
            let bytes = if background {
                let (bytes, manifest) =
                    history::stage(&catalog, lease, payload, &cancel, false).await?;
                object = manifest;
                bytes
            } else {
                authorize(&catalog).await?;
                let Payload::Buffered(bytes) = payload else {
                    return Err(busy());
                };
                bytes
            };
            Ok(Some((commit, inputs, bytes)))
        };
        if reserved {
            execution.await
        } else {
            quota::run(server, reservation, false, execution).await
        }
    }
    .await;
    let result = match result {
        Ok(None) => return,
        Ok(Some(output)) => Ok(output),
        Err(error) => Err(error),
    };
    let action = match &result {
        Err(CatalogError::Unavailable(_) | CatalogError::QuotaExceeded) => Action::Defer,
        _ if background => Action::Finish {
            done: history::completion(&result, true, false, false, object),
            defer: false,
        },
        Ok(_) => Action::Seal,
        Err(_) => Action::Release,
    };
    let publication = server.metrics.start_sql(SqlPhase::Publication);
    // A successful RPC can still report a fenced attempt.
    let accepted = matches!(
        change(server, repo, lease, action).await,
        Ok(Outcome::Accepted)
    );
    publication.finish(accepted);
    recovery.finish(result.is_ok() && accepted);
    tracing::info!(repository=%repo.id,request=%request,success=result.is_ok() && accepted,
        deferred=matches!(result, Err(CatalogError::Unavailable(_) | CatalogError::QuotaExceeded)) && accepted, "Iceberg query recovery");
}

pub(super) struct Prepared {
    pub plan: Logical,
    pub inputs: Vec<InputScan>,
}

pub(super) struct Logical {
    pub worker: Worker,
    pub plans: Vec<ScanPlan>,
    pub statement: Vec<u8>,
    pub schemas: Vec<Vec<u8>>,
}

impl Logical {
    pub async fn bind(
        catalog: &Catalog,
        reader: &Pinned<'_>,
        request: &Request,
    ) -> Result<(Self, Vec<Bound>), Failure> {
        Phase::Execute.end();
        let mut worker = Worker::iceberg(&catalog.server).await?;
        Phase::Plan.end();
        let mut bindings = Vec::new();
        for (table, snapshot) in request.tables()? {
            bindings.push(reader.bind(&table, snapshot).await?);
        }
        Phase::Bind.end();
        authorize_inputs(catalog, &bindings).await?;
        Phase::Authorize.end();
        let aliases = request.inputs.iter().map(|s| &s.alias).collect::<Vec<_>>();
        use crab_server_sql_protocol::InputKind;
        let kind = if request.background {
            InputKind::BackgroundIceberg
        } else {
            InputKind::Iceberg
        };
        let statement = super::tree::canonical(&(&request.sql, aliases, kind))?;
        let schemas = bindings
            .iter()
            .map(|b| b.schema_bytes())
            .collect::<Result<Vec<_>, _>>()?;
        let plans = worker.prepare(&statement, &schemas).await?;
        Phase::Plan.end();
        Ok((
            Self {
                worker,
                statement,
                schemas,
                plans,
            },
            bindings,
        ))
    }

    pub fn fingerprint(&self) -> Result<String, CatalogError> {
        let mut hash = blake3::Hasher::new();
        // Page-bound mappers and reducers also need the bucket protocol
        // version. They do not reconstruct the coordinator's physical plan.
        hash.update(b"grouped-join-merge-v8");
        hash.update(&self.statement);
        hash.update(&super::tree::canonical(&self.plans)?);
        for schema in &self.schemas {
            hash.update(schema);
        }
        Ok(hash.finalize().to_hex().to_string())
    }
}

impl Prepared {
    pub async fn open(
        catalog: &Catalog,
        reader: &Pinned<'_>,
        request: &Request,
    ) -> Result<Self, Failure> {
        let (plan, bindings) = Logical::bind(catalog, reader, request).await?;
        // Both inputs share one retained Git view but independent I/O budgets.
        let mut inputs = futures_util::future::try_join_all(
            bindings
                .into_iter()
                .zip(&plan.plans)
                .map(|(bound, scan)| reader.scan(bound, scan, None)),
        )
        .await?;
        if let [left, right] = inputs.as_mut_slice()
            && plan.plans.iter().all(|p| p.join_key.is_some())
        {
            left.scan.join_limit(&right.scan);
            right.scan.join_limit(&left.scan);
        }
        if let [input] = inputs.as_mut_slice()
            && plan.plans[0].independent()
            && (!plan.plans[0].ordered || request.background)
            && catalog.server.iceberg.fleet.is_some()
        {
            input
                .scan
                .split_groups(catalog.repository.layout.store())
                .await?;
        }
        Phase::Manifests.end();
        authorize(catalog).await?;
        Phase::Authorize.end();
        Ok(Self { plan, inputs })
    }

    pub fn fingerprint(&self) -> Result<String, CatalogError> {
        let mut hash = blake3::Hasher::new();
        hash.update(self.plan.fingerprint()?.as_bytes());
        for input in &self.inputs {
            hash.update(&super::tree::canonical(&(
                input.table,
                input.schema,
                input.snapshot,
            ))?);
            input.scan.fingerprint(&mut hash);
        }
        Ok(hash.finalize().to_hex().to_string())
    }
}

pub(crate) struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    // Retain the private spill directory and its budget through child exit.
    scratch: Option<crate::local_disk::StagingDirectory>,
}

const MAX_RESULT: u64 = 4 << 20;

impl Worker {
    pub(super) async fn iceberg(server: &Server) -> Result<Self, CatalogError> {
        let scratch = server
            .local_staging
            .create(crab_server_sql_protocol::SPILL_BYTES, &server.cancellation)
            .await
            .map_err(|_| busy())?;
        Self::spawn(Some(scratch)).await
    }

    pub(crate) async fn spawn(
        scratch: Option<crate::local_disk::StagingDirectory>,
    ) -> Result<Self, CatalogError> {
        #[cfg(test)]
        let exe = std::env::var_os("CRAB_HTTP_CELL_TEST_BINARY")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../target/debug")
                    .join(format!("crab-server{}", std::env::consts::EXE_SUFFIX))
            });
        #[cfg(not(test))]
        let exe = std::env::current_exe().map_err(|_| busy())?;
        let mut command = Command::new(exe);
        if let Some(directory) = &scratch {
            command.current_dir(directory.path());
        }
        let mut child = command
            .arg("--sql-worker")
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                tracing::error!(%error,"could not start SQL worker");
                busy()
            })?;
        let stdin = child.stdin.take().ok_or_else(busy)?;
        let mut stdout = child.stdout.take().ok_or_else(busy)?;
        let mut hello = [0; WORKER_HELLO.len()];
        tokio::time::timeout(Duration::from_secs(5), stdout.read_exact(&mut hello))
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())?;
        if &hello != WORKER_HELLO {
            return Err(CatalogError::Unavailable(
                "Incompatible SQL worker protocol".into(),
            ));
        }
        Ok(Self {
            child,
            stdin,
            stdout,
            scratch,
        })
    }

    pub(crate) async fn send(&mut self, bytes: &[u8]) -> Result<(), CatalogError> {
        self.stdin
            .write_u32_le(bytes.len() as u32)
            .await
            .map_err(|_| busy())?;
        self.stdin.write_all(bytes).await.map_err(|_| busy())
    }

    async fn exit(&mut self) -> Result<(), CatalogError> {
        let status = self.child.wait().await.map_err(|_| busy())?;
        if status.success() {
            return Ok(());
        }
        let failures = [
            WorkerFailure::UnsupportedSql,
            WorkerFailure::ResultLimit,
            WorkerFailure::ResourceLimit,
            WorkerFailure::SpillLimit,
            WorkerFailure::ExecutionFailed,
        ];
        if let Some(reason) = failures
            .into_iter()
            .find(|reason| status.code() == Some(*reason as i32))
        {
            tracing::debug!(?reason, "SQL worker rejected execution");
            return Err(CatalogError::Worker(reason));
        }
        tracing::warn!(%status, "SQL worker exited unexpectedly");
        Err(CatalogError::Unavailable("SQL worker was lost".into()))
    }

    pub(super) async fn plans(&mut self) -> Result<Vec<ScanPlan>, CatalogError> {
        let Ok(len) = self.stdout.read_u32_le().await else {
            self.exit().await?;
            return Err(busy());
        };
        if u64::from(len) > MAX_RESULT {
            return Err(busy());
        }
        let mut hints = vec![0; len as usize];
        self.stdout
            .read_exact(&mut hints)
            .await
            .map_err(|_| busy())?;
        serde_json::from_slice(&hints).map_err(|_| busy())
    }

    pub(crate) async fn prepare(
        &mut self,
        statement: &[u8],
        schemas: &[Vec<u8>],
    ) -> Result<Vec<ScanPlan>, CatalogError> {
        self.send(statement).await?;
        for schema in schemas {
            self.send(schema).await?;
        }
        let plans = self.plans().await?;
        if plans.len() != schemas.len() {
            return Err(busy());
        }
        Ok(plans)
    }

    pub(super) async fn combine(
        &mut self,
        operation: Operation,
        local: Option<&[u8]>,
        parts: &[Part],
    ) -> Result<Vec<u8>, CatalogError> {
        self.feed(operation, local, parts.iter(), None).await?;
        self.control(DONE).await?;
        self.output().await
    }

    pub(super) async fn reduce(
        &mut self,
        catalog: &Catalog,
        attempt: Attempt,
        job: &Job,
        bucket: usize,
        maps: &[Part],
    ) -> Result<streaming::Partition, CatalogError> {
        // Reserve worst-case skew through worker exit, including blocked
        // checkpoint writes while the reducer still owns its IPC files.
        let bytes = (maps.len() * crab_server_sql_protocol::MAP_BYTES) as u64;
        let _reservation = catalog
            .server
            .local_staging
            .create(bytes, &catalog.server.cancellation)
            .await
            .map_err(|_| busy())?;
        let (split, extra) = scheduler::join_split(catalog, attempt, job, bucket, maps).await?;
        let op = Operation::Reduce {
            split,
            partitions: job.partitions,
            bucket,
            stream: job.paged,
        };
        self.feed(
            op,
            None,
            maps.iter().chain(&extra),
            Some((catalog, attempt.request)),
        )
        .await?;
        if job.paged {
            return self
                .checkpoint_pages(catalog, attempt.request, job, &mut [])
                .await;
        }
        self.control(DONE).await?;
        self.output().await.map(streaming::Partition::Inline)
    }

    async fn feed<'a>(
        &mut self,
        operation: Operation,
        local: Option<&[u8]>,
        parts: impl Iterator<Item = &'a Part>,
        source: Option<(&Catalog, Uuid)>,
    ) -> Result<(), CatalogError> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        self.send(&super::tree::canonical(&operation)?).await?;
        if let Some(bytes) = local {
            self.send(bytes).await?;
        }
        for part in parts {
            if let Some((id, offset, block)) = &part.external {
                let (catalog, request) = source.ok_or_else(busy)?;
                let bytes =
                    scheduler::shuffle::read(&catalog.repository, request, *id, *offset, block)
                        .await?;
                self.send(&bytes).await?;
            } else {
                self.send(&STANDARD.decode(&part.data).map_err(|_| busy())?)
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn execute(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        operation: Operation,
    ) -> Result<Vec<u8>, CatalogError> {
        self.execute_with_progress(catalog, inputs, operation, None)
            .await
    }

    async fn execute_with_progress(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        operation: Operation,
        comparison: Option<&compare::Session>,
    ) -> Result<Vec<u8>, CatalogError> {
        self.send(&super::tree::canonical(&operation)?).await?;
        while let Some(request) = self.request().await? {
            self.supply(catalog, inputs, &operation, comparison, request)
                .await?;
        }
        let limit = match operation {
            Operation::Map { partitions, .. } => {
                (crab_server_sql_protocol::MAP_BYTES + 16 * partitions) as u64
            }
            _ if comparison.is_some() => crab_server_sql_protocol::DIFF_BYTES as u64,
            _ => MAX_RESULT,
        };
        self.output_limited(limit).await
    }

    async fn supply(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        operation: &Operation,
        comparison: Option<&compare::Session>,
        request: u8,
    ) -> Result<(), CatalogError> {
        let store = catalog.repository.layout.store();
        if request & !(BOUNDS | 3) != 0 {
            return Err(busy());
        }
        let input = inputs.get_mut(usize::from(request & 1)).ok_or_else(busy)?;
        if request & BOUNDS != 0 {
            let lower = self.stdout.read_i64_le().await.map_err(|_| busy())?;
            let upper = self.stdout.read_i64_le().await.map_err(|_| busy())?;
            // A mapper sees just one shard of the build side. Its bounds
            // cannot exclude probe rows that will join after the exchange.
            if !matches!(operation, Operation::Map { .. }) {
                input.scan.restrict(lower, upper)?;
            }
        }
        Phase::Execute.end();
        let bytes = input
            .scan
            .next(store, usize::from((request & !BOUNDS) >> 1))
            .await?;
        Phase::Read.end();
        if let Some(session) = comparison {
            session.transferred(bytes.len());
        }
        self.send(&bytes).await?;
        Ok(())
    }

    pub(crate) async fn request(&mut self) -> Result<Option<u8>, CatalogError> {
        let Ok(request) = self.stdout.read_u8().await else {
            self.exit().await?;
            return Err(busy());
        };
        Ok((request != DONE).then_some(request))
    }

    pub(super) async fn control(&mut self, expected: u8) -> Result<(), CatalogError> {
        let Ok(control) = self.stdout.read_u8().await else {
            self.exit().await?;
            return Err(busy());
        };
        if control != expected {
            return Err(busy());
        }
        Ok(())
    }

    pub(crate) async fn output(&mut self) -> Result<Vec<u8>, CatalogError> {
        self.output_limited(MAX_RESULT).await
    }

    async fn output_limited(&mut self, limit: u64) -> Result<Vec<u8>, CatalogError> {
        let mut output = Vec::new();
        (&mut self.stdout)
            .take(limit + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| busy())?;
        if output.is_empty() || output.len() as u64 > limit {
            return Err(busy());
        }
        self.exit().await?;
        Ok(output)
    }
}
