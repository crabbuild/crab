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
    process::{Child, ChildStdin, ChildStdout, Command},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, Namespace, TableName,
    scan_plan::{BOUNDS, DONE, ScanPlan},
    scheduler::Assignment,
    snapshot::{InputScan, Pinned},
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

pub(super) fn busy() -> CatalogError {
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
    let catalog = Catalog {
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
            let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
            let candidate = tokio::select! {
                _ = cancel.cancelled() => return Err(busy()),
                _ = tokio::time::sleep_until(deadline) => return Err(busy()),
                opened = Pinned::open(&catalog) => opened,
            };
            // Resolve first so admission and commit binding share one Cell
            // transaction. No table lookup can precede the winning binding.
            let commit = candidate.as_ref().ok().map(Pinned::commit);
            let claimed = change(&catalog, lease, Action::Claim { digest, commit }).await;
            let bound = match claimed {
                Ok(Outcome::Claimed(commit)) => commit,
                other => {
                    if let Ok(reader) = candidate {
                        reader.finish(Ok(())).await?;
                    }
                    return Err(other.err().unwrap_or_else(busy));
                }
            };
            let result = async {
                let reader = match bound {
                    Some(commit)
                        if !candidate.as_ref().is_ok_and(|view| view.commit() == commit) =>
                    {
                        if let Ok(current) = candidate {
                            current.finish(Ok(())).await?;
                        }
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(busy()),
                            _ = tokio::time::sleep_until(deadline) => return Err(busy()),
                            reader = Pinned::at(&catalog, &commit) => reader?,
                        }
                    }
                    _ => candidate?,
                };
                run(
                    &catalog, reader, &request, &tables, &cancel, deadline, lease,
                )
                .await
            }
            .await;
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
    reader: Pinned<'_>,
    request: &Request,
    tables: &[(TableName, Option<i64>)],
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    lease: Attempt,
) -> Result<(String, String, Vec<u8>), CatalogError> {
    let commit = reader.commit();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Failure::Catalog(busy())),
        _ = tokio::time::sleep_until(deadline) => Err(Failure::Catalog(busy())),
        error = reader.expired() => Err(error.into()),
        result = async {
            let mut worker = Worker::spawn()?;
            let mut bindings = Vec::new();
            for (table, snapshot) in tables {
                bindings.push(reader.bind(table, *snapshot).await?);
            }
            authorize(catalog).await?;
            let aliases = request.inputs.iter().map(|s| &s.alias).collect::<Vec<_>>();
            let statement = super::tree::canonical(&(&request.sql, aliases))?;
            worker.send(&statement).await?;
            for bound in &bindings {
                worker.send(&bound.schema_bytes()?).await?;
            }
            let plans = worker.plans().await?;
            if plans.len() != bindings.len() {
                return Err(busy().into());
            }
            let schema = match (plans.as_slice(), bindings.as_slice()) {
                ([plan], [binding]) if plan.additive && catalog.server.iceberg.fleet.is_some() => Some(binding.schema_bytes()?),
                _ => None,
            };
            let mut inputs = Vec::new();
            for (bound, plan) in bindings.into_iter().zip(plans) {
                inputs.push(reader.scan(bound, &plan).await?);
            }
            authorize(catalog).await?;
            let assignment = match (inputs.as_slice(), schema) {
                ([input], Some(schema)) => Assignment::plan(catalog, input, lease, &commit, &statement, &schema).await,
                _ => None,
            };
            let output = worker.execute(catalog, &mut inputs, assignment).await?;
            Ok::<_, Failure>((inputs, output))
        } => result,
    };
    // A decoder may pull another group until the worker finishes. End the
    // retention claim only after the worker exits or is cancelled.
    let (rows, bytes) = reader.finish(result).await?;
    let inputs = request
        .inputs
        .iter()
        .zip(rows)
        .map(|(source, rows)| {
            serde_json::json!({
                "alias": source.alias, "uuid": rows.table, "schema": rows.schema,
                "scan": rows.scan.metrics(), "snapshot": rows.snapshot.map(|s| s.to_string())
            })
        })
        .collect();
    Ok((commit, serde_json::Value::Array(inputs).to_string(), bytes))
}

pub(super) struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

const MAX_RESULT: u64 = 4 << 20;

impl Worker {
    pub(super) fn spawn() -> Result<Self, CatalogError> {
        #[cfg(test)]
        let exe =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/crab-server");
        #[cfg(not(test))]
        let exe = std::env::current_exe().map_err(|_| busy())?;
        let path = exe.with_file_name(format!(
            "crab-iceberg-query{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut child = Command::new(path)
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
        let stdin = child.stdin.take().ok_or_else(busy)?;
        let stdout = child.stdout.take().ok_or_else(busy)?;
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    pub(super) async fn send(&mut self, bytes: &[u8]) -> Result<(), CatalogError> {
        self.stdin
            .write_u32_le(bytes.len() as u32)
            .await
            .map_err(|_| busy())?;
        self.stdin.write_all(bytes).await.map_err(|_| busy())
    }

    async fn exit(&mut self) -> Result<(), CatalogError> {
        match self.child.wait().await.map_err(|_| busy())?.code() {
            Some(0) => Ok(()),
            Some(2) => Err(CatalogError::BadRequest(
                "Unsupported SQL, table projection or query limit exceeded".into(),
            )),
            _ => Err(busy()),
        }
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

    async fn execute(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        mut assignment: Option<Assignment>,
    ) -> Result<Vec<u8>, CatalogError> {
        let store = catalog.repository.layout.store();
        loop {
            let Ok(request) = self.stdout.read_u8().await else {
                self.exit().await?;
                return Err(busy());
            };
            if request == DONE {
                break;
            }
            if let Some(task) = assignment.take() {
                if request != 0 {
                    return Err(busy());
                }
                task.run(self, store, &mut inputs[0].scan).await?;
                continue;
            }
            let input = inputs.get_mut(usize::from(request & 1)).ok_or_else(busy)?;
            if request & BOUNDS != 0 {
                let lower = self.stdout.read_i64_le().await.map_err(|_| busy())?;
                let upper = self.stdout.read_i64_le().await.map_err(|_| busy())?;
                input.scan.restrict(lower, upper)?;
            }
            let bytes = input
                .scan
                .next(store, usize::from((request & !BOUNDS) >> 1))
                .await?;
            self.send(&bytes).await?;
        }
        self.output().await
    }

    pub(super) async fn control(&mut self, expected: u8) -> Result<(), CatalogError> {
        if self.stdout.read_u8().await.map_err(|_| busy())? != expected {
            return Err(busy());
        }
        Ok(())
    }

    pub(super) async fn output(&mut self) -> Result<Vec<u8>, CatalogError> {
        let mut output = Vec::new();
        (&mut self.stdout)
            .take(MAX_RESULT + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| busy())?;
        if output.is_empty() || output.len() as u64 > MAX_RESULT {
            return Err(busy());
        }
        self.exit().await?;
        Ok(output)
    }
}
