pub(crate) mod appends;
pub(crate) mod compact;
mod controls;

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{StreamExt as _, stream};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Failure, Reader,
    commit::{Change, Outcome},
    metadata::{RefKind, TableMetadata},
    names::TableName,
    replay::Key,
};
use crate::{
    app,
    auth::Principal,
    cells::repository::iceberg_maintenance::{
        self as jobs, IcebergMaintenanceView, IcebergRetention, Scope,
    },
    repository::Repository,
    server::Server,
};

const POLL: Duration = Duration::from_secs(10);
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
const REPOSITORIES_PER_POLL: usize = 8;
const CONCURRENT_REPOSITORIES: usize = 2;
const MAX_TABLES: usize = 256;
const MAX_NAMESPACES: usize = 256;

pub(crate) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/tables/operations",
            get(operations),
        )
        .route(
            "/api/repos/{owner}/{name}/tables/monitors",
            get(controls::monitors),
        )
        .route(
            "/api/repos/{owner}/{name}/tables/controls",
            get(controls::status).put(controls::configure),
        )
        .route(
            "/api/repos/{owner}/{name}/tables/optimization",
            get(controls::optimization),
        )
        .route(
            "/api/repos/{owner}/{name}/tables/maintenance",
            get(status).put(configure),
        )
}

pub(super) fn scope(repo: &Repository) -> Scope {
    Scope {
        ownership: repo.ownership_epoch,
        placement: repo.identity.placement_generation(),
    }
}

fn no_store(view: impl serde::Serialize) -> Response {
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(view),
    )
        .into_response()
}

async fn operations(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, CatalogError> {
    let _permit = server.iceberg.admit()?;
    let repository = app::repository(&server, &principal, &address).map_err(super::app_failure)?;
    let require_admin = async || {
        let current = super::admit(&server, &principal, &repository).await?;
        if server.s3.is_none() || !current.can_admin(repository.id) {
            return Err(CatalogError::Forbidden(
                "Table operations require repository administration".into(),
            ));
        }
        Ok(())
    };
    require_admin().await?;
    let view =
        super::query::read::<jobs::Operations>(&server, &repository, scope(&repository)).await?;
    require_admin().await?;
    Ok(no_store(view))
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, CatalogError> {
    let repository = app::repository(&server, &principal, &address).map_err(super::app_failure)?;
    super::admit(&server, &principal, &repository).await?;
    let cell = app::repository_cell(&server, &repository).map_err(super::app_failure)?;
    let (view, _, _, _) = app::query_output(
        cell.client
            .query::<jobs::Status>(&cell.target, None, scope(&repository))
            .await,
    )
    .map_err(super::app_failure)?;
    super::admit(&server, &principal, &repository).await?;
    Ok(no_store(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    retention: Option<IcebergRetention>,
    #[serde(default)]
    compact: bool,
    reference: Option<String>,
}

async fn configure(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(request): Json<Configuration>,
) -> Result<Response, CatalogError> {
    let repository = app::repository(&server, &principal, &address).map_err(super::app_failure)?;
    let principal = super::admit(&server, &principal, &repository).await?;
    if server.s3.is_none() || !principal.can_admin(repository.id) {
        return Err(CatalogError::Forbidden(
            "An administrator must configure table maintenance".into(),
        ));
    }
    super::writable(&server, &principal, &repository).await?;
    let actor = app::actor(&principal).map_err(super::app_failure)?;
    if request
        .retention
        .is_some_and(|retention| !retention.valid())
    {
        return Err(CatalogError::BadRequest(
            "Use 1–10,000 snapshots and 1–87,600 hours".into(),
        ));
    }
    if let Some(reference) = &request.reference
        && ((request.retention.is_none() && !request.compact)
            || crab_s3_gateway::namespace::resolve_reference(reference)
                .ok()
                .and_then(|(_, branch)| branch)
                .as_deref()
                != Some(reference.as_str())
            || repository
                .ref_oid(reference)
                .await
                .map_err(super::service_failure)?
                .is_none())
    {
        return Err(CatalogError::BadRequest(
            "Choose an existing branch for table maintenance".into(),
        ));
    }
    let cell = app::repository_cell(&server, &repository).map_err(super::app_failure)?;
    let view = app::command_output(
        cell.client
            .command::<jobs::Configure>(
                &cell.target,
                app::mutation_identity().map_err(super::app_failure)?,
                jobs::ConfigureInput {
                    scope: scope(&repository),
                    actor,
                    retention: request.retention,
                    compact: request.compact,
                    reference: request.reference,
                },
            )
            .await,
    )
    .map_err(super::app_failure)?;
    Ok(no_store(view))
}

pub(super) async fn schedule(catalog: &Catalog, targets: Vec<jobs::Target>) -> app::Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let repository = &catalog.repository;
    let cell = app::repository_cell(&catalog.server, repository)?;
    let default_reference = repository.default_ref().await.map_err(app::Error::from)?;
    app::command_output(
        cell.client
            .command::<jobs::Schedule>(
                &cell.target,
                app::mutation_identity()?,
                jobs::ScheduleInput {
                    scope: scope(repository),
                    reference: catalog.reference.clone(),
                    default_reference,
                    targets,
                },
            )
            .await,
    )
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let mut cursor = None;
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(POLL) => {}
        }
        let repositories = server
            .owned_repositories(&mut cursor, REPOSITORIES_PER_POLL)
            .await;
        let batch = stream::iter(repositories).for_each_concurrent(CONCURRENT_REPOSITORIES, |repository| {
            let server = &server;
            async move {
                if let Err(error) = run_repository(server, &repository).await {
                    tracing::debug!(repository = %repository.id, %error, "Iceberg maintenance deferred");
                }
            }
        });
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = batch => {}
        }
    }
}

pub(super) async fn run_repository(
    server: &Arc<Server>,
    repository: &Arc<Repository>,
) -> app::Result<()> {
    let cell = app::repository_cell(server, repository)?;
    let scope = scope(repository);
    let (state, recovery, monitor, sweep) = app::query_output(
        cell.client
            .query::<jobs::Status>(&cell.target, None, scope)
            .await,
    )?;
    // A query restart can take minutes. Never put replay reclamation and
    // compaction takeover behind the worker's final result.
    let resume = async {
        if let Some(request) = recovery {
            super::query::recover(server, repository, request).await;
        }
    };
    let checks = async {
        if let Some(id) = monitor {
            controls::run(server, repository, id).await?;
        }
        Ok(())
    };
    let cleanup = async {
        if let Some(sweep) = sweep {
            let result = tokio::time::timeout(
                POLL,
                super::replay::reclaim(&cell, &repository.layout, scope, sweep),
            )
            .await;
            if !matches!(result, Ok(Ok(()))) {
                tracing::warn!(repository = %repository.id, ?result, "Deferred Iceberg replay cleanup");
            }
        }
    };
    let (checks, maintenance, (), ()) =
        tokio::join!(checks, maintain(server, repository, state), cleanup, resume);
    checks.and(maintenance)
}

async fn maintain(
    server: &Arc<Server>,
    repository: &Arc<Repository>,
    state: IcebergMaintenanceView,
) -> app::Result<()> {
    let scope = scope(repository);
    let cell = app::repository_cell(server, repository)?;
    let now = crate::cells::unix_now_ms().map_err(app::Error::Cell)?;
    if state.due_ms.is_none_or(|due| now < due) {
        return Ok(());
    }
    let reference = repository.default_ref().await.map_err(app::Error::from)?;
    let Some(run) = app::command_output(
        cell.client
            .command::<jobs::Claim>(
                &cell.target,
                app::mutation_identity()?,
                jobs::ClaimInput {
                    scope,
                    lease: Uuid::now_v7(),
                    reference,
                },
            )
            .await,
    )?
    else {
        return Ok(());
    };
    let result = match tokio::time::timeout(RUN_TIMEOUT, execute(server, repository, &run)).await {
        // An admitted publication may still complete. Resume its native receipt.
        Err(_)
        | Ok(Err(
            CatalogError::StateUnknown(_)
            | CatalogError::Unavailable(_)
            | CatalogError::Internal(_),
        )) => return Ok(()),
        Ok(result) => result.map_err(|error| error.to_string()),
    };
    app::command_output(
        cell.client
            .command::<jobs::Finish>(
                &cell.target,
                app::mutation_identity()?,
                jobs::FinishInput {
                    scope,
                    lease: run.lease,
                    result,
                },
            )
            .await,
    )
}

async fn execute(
    server: &Arc<Server>,
    repository: &Arc<Repository>,
    run: &jobs::Run,
) -> Result<jobs::Counts, CatalogError> {
    let principal = Principal::table_maintenance(repository.id, run.actor.clone());
    let principal = super::admit(server, &principal, repository).await?;
    if principal.write_role(repository.id) != Some(crate::RepositoryAccess::Admin) {
        return Err(CatalogError::Forbidden(
            "The scheduling account needs current administrator access".into(),
        ));
    }
    let catalog = Catalog {
        server: Arc::clone(server),
        repository: Arc::clone(repository),
        principal,
        reference: run.reference.clone(),
    };
    let outcome = catalog
        .publish(
            Change::Maintain {
                retention: run.retention,
                compact: run.compact,
                compact_turn: run.compact_turn,
                target: run.target.clone(),
                as_of_ms: run.started_ms,
            },
            Some(Key::maintenance(run.id)),
        )
        .await?;
    match outcome {
        Outcome::Expired(count) => Ok(jobs::Counts {
            expired_snapshots: Some(count),
            compacted_files: None,
            follow_up: None,
            rewrite: None,
        }),
        Outcome::Maintained(counts) => Ok(counts),
        _ => Err(CatalogError::Internal(
            "Invalid table maintenance receipt".into(),
        )),
    }
}

pub(super) async fn tables(reader: &Reader, compact_turn: u32) -> Result<Vec<TableName>, Failure> {
    let mut namespaces = reader.namespaces(None).await?;
    let mut tables = Vec::new();
    let mut next = 0;
    while next < namespaces.len() {
        if namespaces.len() > MAX_NAMESPACES {
            return Err(CatalogError::BadRequest(format!(
                "Table maintenance supports at most {MAX_NAMESPACES} namespaces per repository"
            ))
            .into());
        }
        let namespace = &namespaces[next];
        tables.extend(reader.tables(namespace).await?);
        if tables.len() > MAX_TABLES {
            return Err(CatalogError::BadRequest(format!(
                "Table maintenance supports at most {MAX_TABLES} tables per repository"
            ))
            .into());
        }
        let children = reader.namespaces(Some(namespace)).await?;
        namespaces.extend(children);
        next += 1;
    }
    // The planner stops after the first eligible table. Give each table
    // first choice once per cycle, independent of provider traversal order.
    tables.sort_unstable();
    if !tables.is_empty() {
        let start = compact_turn as usize % tables.len();
        tables.rotate_left(start);
    }
    Ok(tables)
}

pub(super) fn expire(
    metadata: &TableMetadata,
    policy: IcebergRetention,
    as_of_ms: i64,
) -> Result<Vec<i64>, CatalogError> {
    let age = i64::from(policy.max_snapshot_age_hours) * 60 * 60 * 1000;
    let min_keep = i64::from(policy.min_snapshots);
    let cutoff = as_of_ms.saturating_sub(age);
    let snapshots = metadata
        .snapshots
        .iter()
        .map(|snapshot| (snapshot.snapshot_id, snapshot))
        .collect::<HashMap<_, _>>();
    if snapshots.len() != metadata.snapshots.len()
        || metadata
            .refs
            .values()
            .any(|reference| !snapshots.contains_key(&reference.snapshot_id))
        || metadata
            .current_snapshot_id
            .is_some_and(|id| !snapshots.contains_key(&id))
    {
        return Err(CatalogError::BadRequest(
            "Snapshot metadata has invalid references".into(),
        ));
    }
    let mut retain = snapshots
        .values()
        .filter(|snapshot| snapshot.timestamp_ms >= cutoff)
        .map(|snapshot| snapshot.snapshot_id)
        .collect::<HashSet<_>>();
    // Refs extend the repository retention floor. The job never expires a ref
    // itself, even if an engine's max-ref-age would have dropped it.
    let branches = metadata
        .refs
        .values()
        .filter_map(|reference| {
            retain.insert(reference.snapshot_id);
            (reference.kind == RefKind::Branch).then_some((
                reference.snapshot_id,
                as_of_ms.saturating_sub(reference.max_snapshot_age_ms.unwrap_or(age).max(age)),
                i64::from(reference.min_snapshots_to_keep.unwrap_or(1)).max(min_keep),
            ))
        })
        .collect::<Vec<_>>();
    let mut budget = 200_000;
    for (id, branch_cutoff, branch_keep) in branches.into_iter().chain(
        metadata
            .current_snapshot_id
            .map(|id| (id, cutoff, min_keep)),
    ) {
        let mut current = Some(id);
        let mut seen = HashSet::new();
        while let Some(snapshot) = current.and_then(|id| snapshots.get(&id).copied()) {
            if budget == 0 || !seen.insert(snapshot.snapshot_id) {
                return Err(CatalogError::BadRequest(
                    "Snapshot history exceeds the expiration traversal limit".into(),
                ));
            }
            budget -= 1;
            if seen.len() as i64 <= branch_keep || snapshot.timestamp_ms >= branch_cutoff {
                retain.insert(snapshot.snapshot_id);
            }
            current = snapshot.parent_snapshot_id;
        }
    }
    Ok(metadata
        .snapshots
        .iter()
        .filter(|snapshot| !retain.contains(&snapshot.snapshot_id))
        .map(|snapshot| snapshot.snapshot_id)
        .collect())
}
