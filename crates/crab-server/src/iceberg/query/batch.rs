//! Coalesce overlapping admissions and releases into one Repository Cell
//! commit. Task payloads and recovery transitions always travel individually.
use std::{collections::HashMap, sync::Mutex};

use super::*;
use crate::cells::{RepositoryCell, repository::iceberg_query::MAX_ACTIVE};
use tokio::sync::oneshot;

type Pending = (Input, oneshot::Sender<Outcome>);

#[derive(Default)]
pub(in crate::iceberg) struct Batches(Mutex<HashMap<Uuid, Vec<Pending>>>);

pub(super) async fn submit(
    server: &Server,
    repo: &Repository,
    input: Input,
) -> Result<Outcome, CatalogError> {
    let pressure = server.iceberg.pressure.clone();
    let cell = app::repository_cell(server, repo).map_err(super::super::app_failure)?;
    if !matches!(
        input.action,
        Action::Claim { .. } | Action::Release | Action::Begin { .. } | Action::Finish { .. }
    ) {
        return pressure
            .observe(send(&cell, vec![input]))
            .await?
            .pop()
            .ok_or_else(busy);
    }
    let (tx, rx) = oneshot::channel();
    let mut pending = Some((input, tx));
    let first = {
        let mut batches = server.iceberg.batches.0.lock().map_err(|_| busy())?;
        let first = !batches.contains_key(&repo.id);
        let batch = batches.entry(repo.id).or_default();
        if batch.len() < MAX_ACTIVE {
            batch.extend(pending.take());
        }
        first
    };
    if let Some((input, _)) = pending {
        return pressure
            .observe(send(&cell, vec![input]))
            .await?
            .pop()
            .ok_or_else(busy);
    }
    if first {
        // The first HTTP request may disconnect. Flush its siblings under
        // the server tracker, without holding a lock across the Cell call.
        let batches = server.iceberg.batches.clone();
        server.receives.spawn(async move {
            loop {
                // The Cell serializes commits. Collect arrivals during that
                // round trip, with no batching timer on the isolated path.
                let batch = {
                    let Ok(mut pending) = batches.0.lock() else {
                        return;
                    };
                    let Some(queued) = pending.get_mut(&cell.target) else {
                        return;
                    };
                    if queued.is_empty() {
                        pending.remove(&cell.target);
                        return;
                    }
                    std::mem::take(queued)
                };
                let (inputs, replies): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
                if let Ok(outcomes) = pressure.observe(send(&cell, inputs)).await {
                    for (reply, outcome) in replies.into_iter().zip(outcomes) {
                        let _ = reply.send(outcome);
                    }
                }
            }
        });
    }
    rx.await.map_err(|_| busy())
}

async fn send(cell: &RepositoryCell, inputs: Vec<Input>) -> Result<Vec<Outcome>, CatalogError> {
    let identity = app::mutation_identity().map_err(super::super::app_failure)?;
    app::command_output(
        cell.client
            .command::<Change>(&cell.target, identity, inputs)
            .await,
    )
    .map_err(super::super::app_failure)
}
