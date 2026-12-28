//! Advisory turns before clients build manifests. Repository routing brings
//! independent producers to the same owner. Publication still checks every
//! Iceberg requirement, including after expiry or an owner change.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use tokio::{
    sync::{Notify, Semaphore},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

use super::{Catalog, CatalogError, Namespace, TableName, writable};
use crate::{auth::Principal, cells::directory::IdentityKey, server::Server};

const CAPACITY: usize = 128;
const LIFETIME: Duration = Duration::from_secs(60);
const WAIT: Duration = Duration::from_secs(120);

type Scope = (Uuid, String, TableName);

struct Grant {
    id: Uuid,
    actor: IdentityKey,
    expires: Instant,
    released: Arc<Notify>,
}

#[derive(Default)]
struct Lane {
    queue: Arc<tokio::sync::Mutex<()>>,
    grant: Option<Grant>,
}

pub(super) struct Turns {
    lanes: Mutex<HashMap<Scope, Lane>>,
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

impl Turns {
    async fn acquire(&self, scope: Scope, actor: IdentityKey) -> Result<Uuid, CatalogError> {
        let _permit = self.waiters.try_acquire().map_err(|_| busy())?;
        let queue = {
            let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            lanes.retain(|_, lane| {
                Arc::strong_count(&lane.queue) > 1
                    || lane.grant.as_ref().is_some_and(|grant| grant.expires > now)
            });
            if lanes.len() >= CAPACITY && !lanes.contains_key(&scope) {
                return Err(busy());
            }
            Arc::clone(&lanes.entry(scope.clone()).or_default().queue)
        };
        // Only the FIFO head waits on a grant. Cancelling a waiter drops
        // its position without consuming a turn or losing the next wakeup.
        let _head = queue.lock_owned().await;
        loop {
            let (expires, released) = {
                let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
                let lane = lanes.get_mut(&scope).ok_or_else(busy)?;
                let now = Instant::now();
                match &lane.grant {
                    Some(grant) if grant.expires > now => {
                        (grant.expires, Arc::clone(&grant.released))
                    }
                    _ => {
                        let id = Uuid::now_v7();
                        lane.grant = Some(Grant {
                            id,
                            actor,
                            expires: now + LIFETIME,
                            released: Arc::default(),
                        });
                        return Ok(id);
                    }
                }
            };
            let _ = timeout_at(expires, released.notified()).await;
        }
    }

    fn release(&self, scope: &Scope, actor: &IdentityKey, id: Uuid) {
        let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lane) = lanes.get_mut(scope)
            && let Some(grant) = &lane.grant
            && grant.id == id
            && &grant.actor == actor
        {
            grant.released.notify_one();
            lane.grant = None;
        }
    }
}

async fn writer(
    server: &Arc<Server>,
    principal: &Principal,
    prefix: &str,
    namespace: &str,
    name: &str,
) -> Result<(Scope, IdentityKey), CatalogError> {
    let _permit = server.iceberg.admit()?;
    let table = TableName::new(Namespace::from_path(namespace)?, name)?;
    let catalog = Catalog::open(Arc::clone(server), principal, prefix).await?;
    let branch = catalog.branch()?;
    writable(server, &catalog.principal, &catalog.repository).await?;
    let actor = catalog.principal.identity().ok_or_else(|| {
        CatalogError::Forbidden("Use an account to reserve an append turn".into())
    })?;
    Ok((
        (catalog.repository.id, branch.to_owned(), table),
        IdentityKey {
            issuer: actor.issuer,
            subject: actor.subject,
        },
    ))
}

pub(super) async fn acquire(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name)): Path<(String, String, String)>,
) -> Result<Json<serde_json::Value>, CatalogError> {
    // Do not occupy a catalog slot while queued. The current producer
    // needs those slots to refresh, commit and release its turn.
    let (scope, actor) = writer(&server, &principal, &prefix, &namespace, &name).await?;
    let id = timeout(WAIT, server.iceberg.append_turns.acquire(scope, actor))
        .await
        .map_err(|_| busy())??;
    Ok(Json(
        serde_json::json!({"turn": id, "lifetime-ms": LIFETIME.as_millis()}),
    ))
}

pub(super) async fn release(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((prefix, namespace, name, id)): Path<(String, String, String, String)>,
) -> Result<StatusCode, CatalogError> {
    let id = Uuid::parse_str(&id)
        .map_err(|_| CatalogError::BadRequest("Invalid append turn ID".into()))?;
    let (scope, actor) = writer(&server, &principal, &prefix, &namespace, &name).await?;
    server.iceberg.append_turns.release(&scope, &actor, id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn abandoned_turn_expires_and_late_release_cannot_unlock_successor() {
        let turns = Turns::default();
        let scope = (
            Uuid::now_v7(),
            "refs/heads/main".into(),
            TableName::new(Namespace::from_path("analytics").unwrap(), "events").unwrap(),
        );
        let actor = IdentityKey {
            issuer: "local".into(),
            subject: "first".into(),
        };
        let other = IdentityKey {
            subject: "second".into(),
            ..actor.clone()
        };
        let first = turns.acquire(scope.clone(), actor.clone()).await.unwrap();
        turns.release(&scope, &other, first);
        {
            let mut cancelled = std::pin::pin!(turns.acquire(scope.clone(), other.clone()));
            assert!(futures_util::poll!(&mut cancelled).is_pending());
        }
        let start = Instant::now();
        let next = turns.acquire(scope.clone(), actor.clone()).await.unwrap();
        assert_eq!(start.elapsed(), LIFETIME);
        turns.release(&scope, &actor, first);
        let mut waiting = std::pin::pin!(turns.acquire(scope.clone(), other));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        turns.release(&scope, &actor, next);
        assert_ne!(waiting.await.unwrap(), next);
        assert_eq!(start.elapsed(), LIFETIME);
    }
}
