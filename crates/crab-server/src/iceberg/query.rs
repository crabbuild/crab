//! Synchronous, admin-only qualification of retained table scans and native SQL.
use std::{process::Stdio, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, Namespace, TableName,
    scan_plan::ScanPlan,
    snapshot::{Pinned, Scan},
};
use crate::{
    api::read_admission,
    app,
    auth::Principal,
    cells::repository::iceberg_query::{Action, Attempt, Change, Input, Outcome},
    server::Server,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    request_id: Uuid,
    rev: String,
    inputs: Vec<Source>,
    sql: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Source {
    alias: String,
    namespace: Vec<String>,
    table: String,
    snapshot: Option<String>,
}

fn busy() -> CatalogError {
    CatalogError::Unavailable("Table query capacity is unavailable".into())
}

pub(super) async fn execute(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(request): Json<Request>,
) -> Result<Response, CatalogError> {
    let repository = app::repository(&server, &principal, &address).map_err(super::app_failure)?;
    let principal = super::admit(&server, &principal, &repository).await?;
    if server.s3.is_none() || principal.is_local() || !principal.can_admin(repository.id) {
        return Err(CatalogError::Forbidden(
            "Table queries require administrator access and S3".into(),
        ));
    }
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
    let tables = request
        .inputs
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
        .collect::<Result<Vec<_>, CatalogError>>()?;
    let digest = blake3::hash(&super::tree::canonical(&(
        repository.ownership_epoch,
        repository.identity.placement_generation(),
        actor.issuer,
        actor.subject,
        &request,
    ))?)
    .to_hex()
    .to_string();
    let lease = Attempt {
        request: request.request_id,
        lease: Uuid::now_v7(),
    };
    let permit = Arc::clone(&server.iceberg.queries)
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let bulk = read_admission::acquire_bulk(&server).map_err(|_| busy())?;
    let mut catalog = Catalog {
        server: Arc::clone(&server),
        repository,
        principal,
        reference,
    };
    let cancel = server.cancellation.child_token();
    let _disconnect = cancel.clone().drop_guard();
    // Keep cleanup tracked after a client disconnect. The Cell lease bounds
    // recovery if the process dies before it can release its attempt.
    server
        .receives
        .spawn(async move {
            let _bulk = bulk;
            match change(&catalog, lease, Action::Claim { digest }).await? {
                Outcome::Claimed(Some(commit)) => catalog.reference = commit,
                Outcome::Claimed(None) => (),
                _ => return Err(busy()),
            }
            let result = run(&catalog, lease, &request, &tables, &cancel).await;
            let result = async {
                if change(&catalog, lease, Action::Release).await? != Outcome::Accepted {
                    return Err(busy());
                }
                let output = result?;
                authorize(&catalog).await?;
                Ok(output)
            }
            .await;
            catalog.audit("query", None, result.is_ok());
            let (commit, inputs, bytes) = result?;
            Ok((
                [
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
        })
        .await
        .map_err(|_| busy())?
}

async fn authorize(catalog: &Catalog) -> Result<(), CatalogError> {
    let repo = &catalog.repository;
    let current = catalog
        .server
        .repositories
        .by_id(repo.id)
        .ok_or_else(super::missing_repository)?;
    if current.ownership_epoch != repo.ownership_epoch || current.identity != repo.identity {
        return Err(super::missing_repository());
    }
    let principal = super::admit(&catalog.server, &catalog.principal, &current).await?;
    if principal.identity().is_none() || !principal.can_admin(repo.id) {
        return Err(CatalogError::Forbidden("Table query access changed".into()));
    }
    Ok(())
}

async fn change(
    catalog: &Catalog,
    attempt: Attempt,
    action: Action,
) -> Result<Outcome, CatalogError> {
    let repo = &catalog.repository;
    let cell = app::repository_cell(&catalog.server, repo).map_err(super::app_failure)?;
    let input = Input { attempt, action };
    let identity = app::mutation_identity().map_err(super::app_failure)?;
    match app::command_output(
        cell.client
            .command::<Change>(&cell.target, identity, input)
            .await,
    )
    .map_err(super::app_failure)?
    {
        Outcome::Busy => Err(busy()),
        Outcome::Conflict => Err(CatalogError::CommitFailed(
            "Query ID already bound to different inputs".into(),
        )),
        Outcome::Expired => Err(CatalogError::BadRequest(
            "Use a fresh UUIDv7 query ID within 15 minutes of issuance".into(),
        )),
        accepted => Ok(accepted),
    }
}

async fn run(
    catalog: &Catalog,
    lease: Attempt,
    request: &Request,
    tables: &[(TableName, Option<i64>)],
    cancel: &CancellationToken,
) -> Result<(String, String, Vec<u8>), CatalogError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    let stop = async {
        tokio::select! {
            _ = cancel.cancelled() => (),
            _ = tokio::time::sleep_until(deadline) => (),
        }
    };
    tokio::pin!(stop);
    let reader = tokio::select! {
        _ = &mut stop => return Err(busy()),
        reader = Pinned::open(catalog) => reader?,
    };
    let commit = reader.commit();
    let result = tokio::select! {
        _ = &mut stop => Err(Failure::Catalog(busy())),
        result = async {
            change(catalog, lease, Action::Bind { commit: commit.clone() }).await?;
            let mut bindings = Vec::new();
            let mut schemas = Vec::new();
            for (table, snapshot) in tables {
                let bound = reader.bind(table, *snapshot).await?;
                schemas.push(bound.frame()?);
                bindings.push(bound);
            }
            authorize(catalog).await?;
            let hints = worker(request, schemas, true).await?;
            let plans: Vec<ScanPlan> = serde_json::from_slice(&hints).map_err(|_| busy())?;
            if plans.len() != bindings.len() {
                return Err(busy().into());
            }
            let mut rows = Vec::new();
            for (bound, plan) in bindings.into_iter().zip(plans) {
                rows.push(reader.capture(bound, &Scan::Query(plan)).await?);
            }
            Ok::<_, Failure>(rows)
        } => result,
    };
    // All file bytes and masks are private now. No further storage access
    // is needed, so GC can resume while the worker computes.
    let rows = reader.finish(result).await?;
    let inputs = request
        .inputs
        .iter()
        .zip(&rows)
        .map(|(source, rows)| {
            serde_json::json!({
                "alias": source.alias,
                "uuid": rows.table,
                "schema": rows.schema,
                "scan": rows.metrics,
                "snapshot": rows.snapshot.map(|s| s.to_string())
            })
        })
        .collect::<Vec<_>>();
    let bytes = tokio::select! {
        biased;
        _ = &mut stop => return Err(busy()),
        output = async {
            authorize(catalog).await?;
            let frames = rows.into_iter().map(|row| row.payload).collect();
            worker(request, frames, false).await
        } => output?,
    };
    Ok((commit, serde_json::Value::Array(inputs).to_string(), bytes))
}

async fn worker(
    request: &Request,
    frames: Vec<Vec<u8>>,
    planning: bool,
) -> Result<Vec<u8>, CatalogError> {
    let aliases = request.inputs.iter().map(|s| &s.alias).collect::<Vec<_>>();
    let header = super::tree::canonical(&(&request.sql, aliases))?;
    #[cfg(test)]
    let exe =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/crab-server");
    #[cfg(not(test))]
    let exe = std::env::current_exe().map_err(|_| busy())?;
    let path = exe.with_file_name(format!(
        "crab-iceberg-query{}",
        std::env::consts::EXE_SUFFIX
    ));
    let mut command = Command::new(path);
    if planning {
        command.arg("--plan");
    }
    let mut child = command
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            tracing::error!(%error,"could not start Iceberg query worker");
            busy()
        })?;
    let mut stdin = child.stdin.take().ok_or_else(busy)?;
    for frame in std::iter::once(header).chain(frames) {
        stdin
            .write_u32_le(frame.len() as u32)
            .await
            .map_err(|_| busy())?;
        stdin.write_all(&frame).await.map_err(|_| busy())?;
    }
    drop(stdin);
    let mut output = Vec::new();
    const MAX_RESULT: u64 = 4 * 1024 * 1024;
    child
        .stdout
        .take()
        .ok_or_else(busy)?
        .take(MAX_RESULT + 1)
        .read_to_end(&mut output)
        .await
        .map_err(|_| busy())?;
    if output.len() as u64 > MAX_RESULT {
        return Err(busy());
    }
    let status = child.wait().await.map_err(|_| busy())?;
    match status.code() {
        Some(0) if !output.is_empty() => Ok(output),
        Some(2) => Err(CatalogError::BadRequest(
            "Unsupported SQL, table projection or query limit exceeded".into(),
        )),
        _ => Err(busy()),
    }
}
