//! Coordinate manifest preparation. Publication still checks every Iceberg
//! requirement, including after expiry or an owner change.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use tokio::{
    sync::{Notify, Semaphore},
    time::timeout,
};
use uuid::Uuid;

use super::{
    Catalog, CatalogError, Namespace, TableName, app_failure, maintenance, tree, writable,
};
use crate::{
    app,
    auth::Principal,
    cells::{
        RepositoryCell,
        repository::{
            iceberg_append::{Action, CAPACITY, Change, LIFETIME_MS, Reply, Ticket, Wait},
            iceberg_maintenance::Scope,
        },
    },
    server::Server,
};

const WAIT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Lane {
    head: tokio::sync::Mutex<()>,
    released: Notify,
}

pub(super) struct Turns {
    lanes: Mutex<HashMap<[u8; 32], Arc<Lane>>>,
    waiters: Semaphore,
}

impl Default for Turns {
    fn default() -> Self {
        Self {
            lanes: Mutex::default(),
            waiters: Semaphore::new(CAPACITY),
        }
    }
}

fn busy() -> CatalogError {
    CatalogError::Unavailable("Append queue busy. Retry before preparing the batch".into())
}

struct Writer {
    cell: RepositoryCell,
    scope: Scope,
    ticket: Ticket,
}

impl Writer {
    async fn held(&self, request: Option<Uuid>) -> Result<Option<Reply>, CatalogError> {
        let cell = &self.cell;
        app::query_output(
            cell.client
                .query::<Wait>(&cell.target, None, (self.scope, self.ticket, request))
                .await,
        )
        .map_err(app_failure)
    }

    async fn change(&self, action: Action) -> Result<Reply, CatalogError> {
        let identity = app::mutation_identity().map_err(app_failure)?;
        app::command_output(
            self.cell
                .client
                .command::<Change>(&self.cell.target, identity, (self.scope, action))
                .await,
        )
        .map_err(app_failure)
    }
}

impl Turns {
    async fn acquire(
        &self,
        writer: &Writer,
        request: Option<Uuid>,
    ) -> Result<(Uuid, i64), CatalogError> {
        let _permit = self.waiters.try_acquire().map_err(|_| busy())?;
        let key = writer.ticket.lane;
        let lane = {
            let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
            lanes.retain(|_, lane| Arc::strong_count(lane) > 1);
            Arc::clone(lanes.entry(key).or_default())
        };
        // A producer missing the grant reply must not queue behind a waiter
        // that needs that very producer to release. A read never extends it.
        let _head = match lane.head.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                if request.is_some()
                    && let Some(Reply::Resumed(id, ms)) = writer.held(request).await?
                {
                    return Ok((id, ms));
                }
                lane.head.lock().await
            }
        };
        loop {
            let mut remaining = match writer
                .change(Action::Acquire(writer.ticket, request))
                .await?
            {
                Reply::Granted => return Ok((writer.ticket.id, LIFETIME_MS)),
                Reply::Resumed(id, ms) => return Ok((id, ms)),
                Reply::Wait(ms) => ms,
                _ => return Err(busy()),
            };
            // A release on another replica cannot signal this Notify. Check
            // with a read before attempting another durable mutation.
            loop {
                let delay = Duration::from_millis(remaining.min(2000) as u64);
                if timeout(delay, lane.released.notified()).await.is_ok() {
                    break;
                }
                match writer.held(request).await? {
                    Some(Reply::Wait(ms)) => remaining = ms,
                    Some(Reply::Resumed(id, ms)) => return Ok((id, ms)),
                    _ => break,
                }
            }
        }
    }

    async fn release(&self, writer: &Writer) -> Result<(), CatalogError> {
        if matches!(
            writer.change(Action::Release(writer.ticket)).await?,
            Reply::Released
        ) && let Some(lane) = self
            .lanes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&writer.ticket.lane)
        {
            lane.released.notify_one();
        }
        Ok(())
    }
}

async fn writer(
    server: &Arc<Server>,
    principal: &Principal,
    prefix: &str,
    namespace: &str,
    name: &str,
    id: Uuid,
) -> Result<Writer, CatalogError> {
    let _permit = server.iceberg.admit()?;
    let table = TableName::new(Namespace::from_path(namespace)?, name)?;
    let catalog = Catalog::open(Arc::clone(server), principal, prefix).await?;
    let branch = catalog.branch()?;
    writable(server, &catalog.principal, &catalog.repository).await?;
    let actor = catalog.principal.identity().ok_or_else(|| {
        CatalogError::Forbidden("Use an account to reserve an append turn".into())
    })?;
    let repo = &catalog.repository;
    let scope = maintenance::scope(repo);
    let lane = tree::canonical(&(repo.id, scope, branch, table.to_string()))?;
    let actor = tree::canonical(&(actor.issuer, actor.subject))?;
    Ok(Writer {
        cell: app::repository_cell(server, repo).map_err(app_failure)?,
        scope,
        ticket: Ticket {
            lane: blake3::hash(&lane).into(),
            actor: blake3::hash(&actor).into(),
            id,
        },
    })
}

pub(super) async fn acquire(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, CatalogError> {
    // Leave catalog slots free for the current producer's refresh and commit.
    let request = headers
        .get("x-crab-append-request")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|id| !id.is_nil())
                .ok_or_else(|| CatalogError::BadRequest("Expected an append request UUID".into()))
        })
        .transpose()?;
    let writer = writer(
        &server,
        &principal,
        &prefix,
        &namespace,
        &name,
        Uuid::now_v7(),
    )
    .await?;
    let (id, remaining) = timeout(WAIT, server.iceberg.append_turns.acquire(&writer, request))
        .await
        .map_err(|_| busy())??;
    Ok(Json(
        serde_json::json!({"turn": id, "lifetime-ms": remaining}),
    ))
}

pub(super) async fn release(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name, id)): Path<(String, String, String, String)>,
) -> Result<StatusCode, CatalogError> {
    let id = Uuid::parse_str(&id)
        .map_err(|_| CatalogError::BadRequest("Invalid append turn ID".into()))?;
    let writer = writer(&server, &principal, &prefix, &namespace, &name, id).await?;
    server.iceberg.append_turns.release(&writer).await?;
    Ok(StatusCode::NO_CONTENT)
}
