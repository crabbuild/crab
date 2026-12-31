//! Keeps Cells loaded while something on this server depends on them, and tells when
//! the Cell of a repository is unloaded.
use super::{Error, Result};
use cellule::{
    engine_api::RequestBody,
    host_channels::{CallChains, CallOrder, DoCallReq, submit_do_call},
    http_streams::RequestBodyGuard,
    sdk::CellIdentity,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Keeps a Cell loaded until the returned turn is dropped.
///
/// Cellar unloads idle Cells to make room for others. It keeps a Cell whose
/// call still waits for an earlier one, which is the returned turn. Work passed
/// to `Context::wait_until` does not count.
fn occupy(scope: &str) -> Result<CallOrder> {
    let calls = CallChains::default();
    let turn = calls.enter(scope);
    // The Cell gets an empty request after the turn. Nobody needs its answer.
    let body = RequestBody::from(Vec::new());
    let accepted = submit_do_call(DoCallReq {
        request_id: None,
        cancel: None,
        deliver_abort_to_handler: false,
        scope: scope.to_owned(),
        name: None,
        url: "http://crab/".to_owned(),
        method: "POST".to_owned(),
        body_guard: RequestBodyGuard::of(&body),
        body,
        headers: Vec::new(),
        reply: oneshot::channel().0,
        order: Some(calls.enter(scope)),
        parent: None,
    });
    accepted.then_some(turn).ok_or(Error::Unavailable)
}

/// Keeps a Cell loaded until the returned sender is dropped, the server stops
/// or the limit has passed.
pub(super) fn hold(
    scope: &str,
    closing: CancellationToken,
    limit: Duration,
) -> Result<oneshot::Sender<()>> {
    let turn = occupy(scope)?;
    let (release, released) = oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = released => {}
            () = closing.cancelled() => {}
            () = tokio::time::sleep(limit) => {}
        }
        drop(turn);
    });
    Ok(release)
}

/// The repositories that this server publishes to now.
///
/// A Cell gets a new epoch each time it loads, and the Cell refuses a
/// publication that started under an earlier one.
#[derive(Default)]
pub(crate) struct Publications {
    limit: usize,
    repositories: Mutex<HashMap<Uuid, Publication>>,
}

#[derive(Default)]
struct Publication {
    guards: usize,
    turn: Option<(u64, CallOrder)>,
}

/// Lets the Cell of a repository stay loaded until it is dropped.
pub(crate) struct Publishing {
    publications: Arc<Publications>,
    repository: Uuid,
}

impl Publications {
    /// Publications may occupy a quarter of the Cells that fit into memory.
    /// The others stay free for the Cells that a publication asks on its way.
    pub(super) fn new(max_active_cells: usize) -> Self {
        Self {
            limit: (max_active_cells / 4).max(1),
            repositories: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, Publication>> {
        self.repositories
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn enter(self: &Arc<Self>, repository: Uuid) -> Option<Publishing> {
        let mut repositories = self.lock();
        if repositories.len() >= self.limit && !repositories.contains_key(&repository) {
            return None;
        }
        repositories.entry(repository).or_default().guards += 1;
        Some(Publishing {
            publications: self.clone(),
            repository,
        })
    }

    /// The Cell calls this for each request, because only the Cell knows its
    /// scope and epoch.
    pub(super) fn keep(&self, repository: Uuid, cell: &CellIdentity) -> Result<()> {
        let mut repositories = self.lock();
        if let Some(publication) = repositories.get_mut(&repository)
            && !matches!(publication.turn, Some((epoch, _)) if epoch == cell.epoch)
        {
            publication.turn = Some((cell.epoch, occupy(&cell.scope)?));
        }
        Ok(())
    }
}

impl Drop for Publishing {
    fn drop(&mut self) {
        let mut repositories = self.publications.lock();
        if let Some(publication) = repositories.get_mut(&self.repository) {
            publication.guards -= 1;
            if publication.guards == 0 {
                repositories.remove(&self.repository);
            }
        }
    }
}

/// The Repository Cells that are loaded in this process, each with its epoch.
#[derive(Default)]
pub(super) struct LoadedCells(Mutex<HashMap<Uuid, (u64, CancellationToken)>>);

/// Belongs to one instance of a Repository Cell. Cellar drops both when it unloads it.
pub(super) struct Loaded {
    cells: Arc<LoadedCells>,
    repository: Uuid,
    unloaded: CancellationToken,
}

impl LoadedCells {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, (u64, CancellationToken)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn enter(self: &Arc<Self>, repository: Uuid, epoch: u64) -> Loaded {
        let unloaded = CancellationToken::new();
        self.lock().insert(repository, (epoch, unloaded.clone()));
        Loaded {
            cells: self.clone(),
            repository,
            unloaded,
        }
    }

    /// Cancelled once the Cell that was loaded in `epoch` is unloaded.
    pub(super) fn unloaded(&self, repository: Uuid, epoch: u64) -> Option<CancellationToken> {
        let cells = self.lock();
        let (current, unloaded) = cells.get(&repository)?;
        (*current == epoch).then(|| unloaded.clone())
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        self.unloaded.cancel();
        let mut cells = self.cells.lock();
        let current = cells.get(&self.repository);
        // The next instance can have entered before the last one goes away.
        if current.is_some_and(|(_, unloaded)| unloaded.is_cancelled()) {
            cells.remove(&self.repository);
        }
    }
}

#[cfg(test)]
#[path = "loaded_tests.rs"]
mod tests;
