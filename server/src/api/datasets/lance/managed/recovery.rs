//! Reconcile only frozen commands against the currently installed storage.
use super::*;
use crate::{
    cells::repository::lance::{Pending, Publication, Reconcile, Unsettled},
    git::receive,
};

pub(in crate::api::datasets) async fn current_placement(
    server: &Server,
    repo: &Repository,
) -> Result<(), Problem> {
    let catalog = server.catalog().ok_or(app::Error::NotFound)?;
    let snapshot = catalog
        .membership_for_repository(repo.id, &repo.config.owner, &repo.config.name)
        .await
        .map_err(app::repository_access_error)?;
    if snapshot.ownership_epoch != repo.ownership_epoch
        || !repo.matches_catalog_origin(
            catalog.root(),
            snapshot.placement_generation,
            &snapshot.storage_prefix,
        )
    {
        return Err(app::Error::RepositoryChanged.into());
    }
    Ok(())
}

async fn pending(
    server: &Server,
    repo: &Repository,
    id: Option<Uuid>,
    after: u64,
) -> Result<(Vec<Publication>, Option<u64>), Problem> {
    let cell = app::repository_cell(server, repo)?;
    Ok(cell
        .client
        .query::<Pending>(cell.target, None, (index::scope(repo), id, after))
        .await
        .map_err(app::Error::Cell)?
        .output)
}

async fn settle(
    server: &Server,
    repo: &Repository,
    publication: Publication,
) -> Result<Entry, Problem> {
    let Publication {
        entry,
        binding,
        intended,
    } = publication;
    let _permit = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    current_placement(server, repo).await?;
    if !receive::frozen_file_committed(server, repo, &binding, &intended)
        .await
        .map_err(|source| Error::Publication(Box::new(source)))?
    {
        return Err(Problem::LanceConflict);
    }
    // A copied Git log proves the ref update, not that every private part
    // made it to this placement. Never follow the original storage prefix.
    let scope = index::scope(repo);
    if entry.scope.placement_generation != scope.placement_generation {
        for (i, part) in entry.plan.parts().enumerate() {
            overlay::read(repo, &entry, i, part).await?;
        }
    }
    current_placement(server, repo).await?;
    let cell = app::repository_cell(server, repo)?;
    let command = (scope, entry.plan.request_id, intended.new);
    let saved = cell
        .client
        .command::<Reconcile>(cell.target, app::mutation_identity()?, command)
        .await
        .map_err(app::Error::Cell)?
        .output
        .ok_or(Problem::LanceConflict)?;
    tracing::info!(repository = %repo.id, request = %entry.plan.request_id,
        placement = scope.placement_generation, "verified managed Lance publication");
    Ok(saved)
}

pub(super) async fn one(access: &Access) -> Result<Entry, Problem> {
    access.actor(None).await?;
    let saved = tokio::time::timeout(DEADLINE, async {
        let mut saved = None;
        for publication in pending(&access.server, &access.repo, Some(access.id), 0)
            .await?
            .0
        {
            saved = Some(settle(&access.server, &access.repo, publication).await?);
        }
        saved
            .filter(|e| e.plan.request_id == access.id)
            .ok_or(Problem::LanceConflict)
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    access.actor(None).await?;
    Ok(saved)
}

pub(in crate::api::datasets) async fn reconcile(
    server: &Server,
    repo: &Repository,
) -> Result<(), Problem> {
    let mut failure = None;
    let mut cursor = 0;
    loop {
        let (page, next) = pending(server, repo, None, cursor).await?;
        for publication in page {
            // One incomplete copy must not hide other independent publications.
            if let Err(error) = bounded_settle(server, repo, publication).await {
                failure = Some(error);
            }
        }
        let Some(after) = next else { break };
        cursor = after;
    }
    failure.map_or(Ok(()), Err)
}

async fn bounded_settle(
    server: &Server,
    repo: &Repository,
    publication: Publication,
) -> Result<Entry, Problem> {
    tokio::time::timeout(DEADLINE, settle(server, repo, publication))
        .await
        .map_err(|_| Problem::Timeout)?
}

// A worker may already have visited this placement when another owner
// disappears. The queue is durable and independent of the catalog version.
async fn drain(server: &Server, repo: &Repository) -> Result<(), Problem> {
    let cell = app::repository_cell(server, repo)?;
    let mut cursor = None;
    loop {
        let ids = cell
            .client
            .query::<Unsettled>(&cell.target, None, (index::scope(repo), cursor))
            .await
            .map_err(app::Error::Cell)?
            .output;
        for &id in &ids {
            let attempt = async {
                for publication in pending(server, repo, Some(id), 0).await?.0 {
                    if publication.entry.state == Stage::Publishing
                        || publication.entry.scope != index::scope(repo)
                    {
                        bounded_settle(server, repo, publication).await?;
                    }
                }
                Ok::<_, Problem>(())
            }
            .await;
            if let Err(error) = attempt {
                tracing::warn!(repository = %repo.id, request = %id, ?error, "Managed Lance receipt deferred");
            }
        }
        if ids.len() < 32 {
            return Ok(());
        }
        cursor = ids.last().copied();
    }
}

// Preparation can be disabled. Only startup and placement changes require
// walking historical receipts. Steady state reads just the outstanding IDs.
pub(crate) async fn recover_lance_publications(server: Arc<Server>) -> crate::Result<()> {
    use std::collections::HashMap;
    if server.catalog().is_none() || server.cells().is_none() {
        return Ok(());
    }
    let mut settled = HashMap::<Uuid, dataset_jobs::Scope>::new();
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            _ = tick.tick() => {}
        }
        let server = &*server;
        let work = stream::iter(server.repositories.values()).map(|repo| {
            let scope = index::scope(&repo);
            let done = settled.get(&repo.id) == Some(&scope);
            async move {
                let result = if done {
                    drain(server, &repo).await
                } else {
                    reconcile(server, &repo).await
                };
                if let Err(error) = result {
                    tracing::warn!(repository = %repo.id, ?error, "Managed Lance recovery deferred");
                    return None;
                }
                Some((repo.id, scope))
            }
        }).buffer_unordered(4);
        let outcomes = tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            batch = work.collect::<Vec<_>>() => batch,
        };
        settled = outcomes.into_iter().flatten().collect();
    }
}
