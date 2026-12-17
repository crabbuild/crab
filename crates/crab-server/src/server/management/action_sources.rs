use crate::{
    app::{self, Error, Result},
    cells::repository::actions::{
        Lookup,
        retention::{Expire, Source},
    },
    git::receive::{ActionSource, ReceiveError, fence::Fence},
    repository::Repository,
    server::Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn expire(
    State(server): State<Arc<Server>>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let repo = server
        .repositories
        .get(&(owner, name))
        .ok_or(Error::NotFound)?;
    cleanup(server, repo, id).await
}

pub(crate) async fn run(
    server: Arc<Server>,
    mut work: tokio::sync::mpsc::Receiver<crate::cells::actions::Key>,
) -> crate::Result<()> {
    loop {
        let key = tokio::select! {
            biased;
            _ = server.cancellation.cancelled() => return Ok(()),
            item = work.recv() => match item {
                Some(key) => key,
                None => return Ok(()),
            }
        };
        // The alarm conveys a hint, never repository authority. Resolve the
        // current catalog and accept only its original UUID and owner epoch.
        if let Some(repo) = server.repositories.by_id(key.repository)
            && let Err(error) = cleanup(server.clone(), repo, key.run).await
        {
            tracing::warn!(run=%key.run, %error, "Actions source expiration pending");
        }
    }
}

async fn cleanup(server: Arc<Server>, repo: Arc<Repository>, id: Uuid) -> Result<StatusCode> {
    let permit = server
        .maintenance_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::CellUnavailable)?;
    let cell = app::repository_cell(&server, &repo)?;
    let row = app::query_output(cell.client.query::<Lookup>(repo.id, None, id).await)?
        .filter(|row| {
            row.run.key.repository == repo.id && row.run.owner_epoch == repo.ownership_epoch
        })
        .ok_or(Error::NotFound)?;
    if matches!(row.source, Source::Expired { .. }) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let run = row.run;
    // Publication must drain leases even if the operator disconnects.
    let tracker = server.receives.clone();
    tracker
        .spawn(async move {
            let _permit = permit;
            let change = async |transaction| {
                let input = Expire {
                    run: run.clone(),
                    transaction,
                };
                let output = cell
                    .client
                    .command::<Expire>(repo.id, app::mutation_identity()?, input)
                    .await;
                if !app::command_output(output)? {
                    return Err(Error::Conflict);
                }
                Ok(())
            };
            change(None).await?;
            let transaction = remove(&server, &repo, &run)
                .await
                .map_err(|error| Error::ActionSource(Box::new(error)))?;
            change(Some(transaction)).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
        .map_err(|_| Error::CellUnavailable)?
}

async fn remove(
    server: &Server,
    repo: &Repository,
    run: &crate::cells::actions::Run,
) -> std::result::Result<String, ReceiveError> {
    let removal = ActionSource::removal(repo, run).await?;
    if let Some(transaction) = removal.receipt(repo).await? {
        return Ok(transaction);
    }
    let fence = Fence::start(server, None, repo, &server.cancellation).await?;
    let removal = &removal;
    removal
        .with_leases(
            server,
            repo,
            Default::default(),
            |writers, cancel| async move {
                let current = server
                    .repositories
                    .by_id(repo.id)
                    .ok_or(ReceiveError::NotFound)?;
                if current.identity != repo.identity || current.ownership_epoch != run.owner_epoch {
                    return Err(ReceiveError::BranchChanged);
                }
                removal
                    .publish(server, repo, fence.as_ref(), &writers, &cancel)
                    .await
            },
        )
        .await
}
