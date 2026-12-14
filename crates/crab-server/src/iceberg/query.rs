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
    scan_plan::{BOUNDS, DONE, Operation, ScanPlan},
    scheduler,
    snapshot::{Bound, InputScan, Pinned},
};
use crate::{
    api::read_admission,
    app,
    auth::Principal,
    cells::repository::iceberg_query::{Action, Attempt, Change, Input, Job, Outcome, Part},
    repository::Repository,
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

impl Request {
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
    request.tables()?;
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
    // Local execution shares the node with peer and recovery workers. A
    // pressured node must not convert refused remote work into more local load.
    if !server.accepts_query_work() {
        return Err(busy());
    }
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
            let claimed = change(
                &catalog.server,
                &catalog.repository,
                lease,
                Action::Claim { digest, commit },
            )
            .await;
            let (bound, resume) = match claimed {
                Ok(Outcome::Claimed(commit)) => (commit, None),
                Ok(Outcome::Resumed(job)) => (Some(job.commit.clone()), Some(job)),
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
                run(&catalog, reader, &request, &cancel, deadline, lease, resume).await
            }
            .await;
            let result = async {
                // Preserve a distributed job on transient storage or capacity
                // failures. Explicit disconnects still discard the attempt.
                let action = if !cancel.is_cancelled()
                    && matches!(result, Err(CatalogError::Unavailable(_)))
                {
                    Action::Defer
                } else {
                    Action::Release
                };
                if change(&catalog.server, &catalog.repository, lease, action).await?
                    != Outcome::Accepted
                {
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

pub(super) async fn authorize(catalog: &Catalog) -> Result<(), CatalogError> {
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
    // Persisted table actors have a write ceiling even when the current
    // durable account role is Admin. Only the public caller needs full
    // credential authority to submit and receive results.
    let allowed = if principal.is_persisted_actor() {
        principal.write_role(repo.id) == Some(crate::RepositoryAccess::Admin)
    } else {
        principal.can_admin(repo.id)
    };
    if principal.identity().is_none() || !allowed {
        return Err(CatalogError::Forbidden("Table query access changed".into()));
    }
    Ok(())
}

pub(super) async fn change(
    server: &Server,
    repo: &Repository,
    attempt: Attempt,
    action: Action,
) -> Result<Outcome, CatalogError> {
    let cell = app::repository_cell(server, repo).map_err(super::app_failure)?;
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
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    lease: Attempt,
    resume: Option<Job>,
) -> Result<(String, String, Vec<u8>), CatalogError> {
    let commit = reader.commit();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Failure::Catalog(busy())),
        _ = tokio::time::sleep_until(deadline) => Err(Failure::Catalog(busy())),
        error = reader.expired() => Err(error.into()),
        result = async {
            let prepared=Prepared::open(catalog,&reader,request).await?;
            let inputs=prepared.inputs.iter().map(|i|(i.table,i.schema,i.snapshot)).collect::<Vec<_>>();
            let (metrics,bytes)=scheduler::execute(catalog, &reader, request, lease, resume, prepared).await?;
            Ok::<_,Failure>((inputs.into_iter().zip(metrics).collect::<Vec<_>>(),bytes))
        }=>result,
    };
    // A decoder may pull another group until the worker finishes. End the
    // retention claim only after the worker exits or is cancelled.
    let (rows, bytes) = reader.finish(result).await?;
    let inputs = request
        .inputs
        .iter()
        .zip(rows)
        .map(|(source, ((table, schema, snapshot), metrics))| {
            serde_json::json!({
                "alias": source.alias, "uuid": table, "schema": schema,
                "scan": metrics, "snapshot": snapshot.map(|s| s.to_string())
            })
        })
        .collect();
    Ok((commit, serde_json::Value::Array(inputs).to_string(), bytes))
}

pub(super) async fn persisted(
    server: &Arc<Server>,
    repo: &Arc<Repository>,
    job: &Job,
) -> Result<(Catalog, Request), CatalogError> {
    if server.s3.is_none()
        || repo.ownership_epoch != job.ownership
        || repo.identity.placement_generation() != job.placement
    {
        return Err(busy());
    }
    // A task carries no session, object path or storage credential. Restore
    // only the scheduling account and require its current administrator grant.
    let actor = Principal::table_maintenance(repo.id, job.actor.clone());
    let principal = super::admit(server, &actor, repo).await?;
    if principal.write_role(repo.id) != Some(crate::RepositoryAccess::Admin) {
        return Err(super::missing_repository());
    }
    let request = serde_json::from_str(&job.request).map_err(|_| busy())?;
    Ok((
        Catalog {
            server: server.clone(),
            repository: repo.clone(),
            principal,
            reference: job.commit.clone(),
        },
        request,
    ))
}

pub(super) async fn recover(server: &Arc<Server>, repo: &Arc<Repository>, request: Uuid) {
    if server.iceberg.fleet.is_none()
        || !server.accepts_new_cells()
        || !scheduler::has_capacity(server)
    {
        return;
    }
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
    let Ok(Outcome::Resumed(job)) = change(server, repo, lease, Action::Resume).await else {
        return;
    };
    let result = async {
        let (catalog, request) = persisted(server, repo, &job).await?;
        let reader = Pinned::open(&catalog).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        run(
            &catalog,
            reader,
            &request,
            &server.cancellation,
            deadline,
            lease,
            Some(job),
        )
        .await?;
        authorize(&catalog).await
    }
    .await;
    let action = match result {
        Ok(()) => Action::Seal,
        Err(CatalogError::Unavailable(_)) => Action::Defer,
        Err(_) => Action::Release,
    };
    let finished = change(server, repo, lease, action).await;
    tracing::info!(repository=%repo.id,request=%request,success=result.is_ok() && finished.is_ok(),
        deferred=matches!(result, Err(CatalogError::Unavailable(_))) && finished.is_ok(), "Iceberg query recovery");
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
        let mut worker = Worker::spawn(None)?;
        let mut bindings = Vec::new();
        for (table, snapshot) in request.tables()? {
            bindings.push(reader.bind(&table, snapshot).await?);
        }
        authorize(catalog).await?;
        let aliases = request.inputs.iter().map(|s| &s.alias).collect::<Vec<_>>();
        let statement =
            super::tree::canonical(&(&request.sql, aliases, super::scan_plan::InputKind::Iceberg))?;
        let schemas = bindings
            .iter()
            .map(|b| b.schema_bytes())
            .collect::<Result<Vec<_>, _>>()?;
        let plans = worker.prepare(&statement, &schemas).await?;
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
        let mut inputs = Vec::new();
        for (bound, scan) in bindings.into_iter().zip(&plan.plans) {
            inputs.push(reader.scan(bound, scan).await?);
        }
        authorize(catalog).await?;
        Ok(Self { plan, inputs })
    }

    pub fn fingerprint(&self) -> Result<String, CatalogError> {
        let mut hash = blake3::Hasher::new();
        // Placement and bucket encoding must agree before reusing a slot
        // written by a different process.
        hash.update(b"weighted-files-lz4-v1");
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
}

const MAX_RESULT: u64 = 4 << 20;

impl Worker {
    pub(crate) fn spawn(scratch: Option<&std::path::Path>) -> Result<Self, CatalogError> {
        #[cfg(test)]
        let exe = std::env::var_os("CRAB_HTTP_CELL_TEST_BINARY")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/debug")
                    .join(format!("crab-server{}", std::env::consts::EXE_SUFFIX))
            });
        #[cfg(not(test))]
        let exe = std::env::current_exe().map_err(|_| busy())?;
        let mut command = Command::new(exe);
        if let Some(path) = scratch {
            command.current_dir(path);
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
        let stdout = child.stdout.take().ok_or_else(busy)?;
        Ok(Self {
            child,
            stdin,
            stdout,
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
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        self.send(&super::tree::canonical(&operation)?).await?;
        if let Some(bytes) = local {
            self.send(bytes).await?;
        }
        for part in parts {
            self.send(&STANDARD.decode(&part.data).map_err(|_| busy())?)
                .await?;
        }
        self.control(DONE).await?;
        self.output().await
    }

    pub(super) async fn execute(
        &mut self,
        catalog: &Catalog,
        inputs: &mut [InputScan],
        operation: Operation,
    ) -> Result<Vec<u8>, CatalogError> {
        self.send(&super::tree::canonical(&operation)?).await?;
        let store = catalog.repository.layout.store();
        while let Some(request) = self.request().await? {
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
            let bytes = input
                .scan
                .next(store, usize::from((request & !BOUNDS) >> 1))
                .await?;
            self.send(&bytes).await?;
        }
        self.output().await
    }

    pub(crate) async fn request(&mut self) -> Result<Option<u8>, CatalogError> {
        let Ok(request) = self.stdout.read_u8().await else {
            self.exit().await?;
            return Err(busy());
        };
        Ok((request != DONE).then_some(request))
    }

    pub(super) async fn control(&mut self, expected: u8) -> Result<(), CatalogError> {
        if self.stdout.read_u8().await.map_err(|_| busy())? != expected {
            return Err(busy());
        }
        Ok(())
    }

    pub(crate) async fn output(&mut self) -> Result<Vec<u8>, CatalogError> {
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
