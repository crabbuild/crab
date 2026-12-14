use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

use super::Server;
use crate::{
    app::{self, Error, Result},
    auth::ReconcileProgress,
    catalog::{CatalogDocument, RepositoryApplicationState},
    cells::{Address, CellClient, directory::security_audit as sink, repository::deploy_tokens},
};

#[derive(Default)]
pub(crate) struct Scan {
    repositories: VecDeque<Uuid>,
    auth_complete: bool,
    repositories_complete: bool,
}

pub(super) type Refresh = Option<(Instant, Arc<CatalogDocument>)>;

pub(super) enum Trigger<'a> {
    Background(&'a mut watch::Receiver<Refresh>),
    Manual,
}

impl Trigger<'_> {
    async fn recent_refresh(self) -> Option<Arc<CatalogDocument>> {
        let Self::Background(updates) = self else {
            return None;
        };
        if !updates.has_changed().ok()? {
            return None;
        }
        let interval = super::background::CATALOG_INTERVAL;
        let (started, document) = updates.borrow_and_update().clone()?;
        if started.elapsed() < interval {
            return Some(document);
        }
        // The refresh worker sleeps for a full interval after finishing its
        // read. An audit tick at expiry can duplicate every partition read.
        // Bound the wait so stalled refreshes cannot block outbox discovery.
        tokio::time::timeout(Duration::from_millis(250), updates.changed())
            .await
            .ok()?
            .ok()?;
        let (started, document) = updates.borrow_and_update().clone()?;
        (started.elapsed() < interval).then_some(document)
    }
}

pub(super) async fn reconcile(server: &Server, trigger: Trigger<'_>) -> Result<ReconcileProgress> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let mut scan = server
        .security_audit_scan
        .try_lock()
        .map_err(|_| Error::IdentityAuthority(Box::new(crate::auth::AuthError::Busy)))?;
    let mut progress = ReconcileProgress::default();
    // Six authentication lanes share fifteen bounded visits; one repository
    // visit keeps the total at sixteen. Source failures never block negatives.
    let result = async {
        if scan.repositories.is_empty() {
            let catalog = server.catalog().ok_or(Error::NotFound)?;
            // Compare against the installed version after waiting. A concurrent
            // installation may already have made this snapshot obsolete.
            let document = match trigger.recent_refresh().await {
                Some(document) if document.version >= server.repositories.version() => document,
                _ => {
                    catalog
                        .load_snapshot()
                        .await
                        .map_err(app::repository_access_error)?
                        .0
                }
            };
            // The bounded catalog owns identity, including hidden personal-fork
            // tombstones. Expired restore windows do not prove native data purge.
            scan.repositories = document
                .repositories
                .iter()
                .filter(|r| r.application == RepositoryApplicationState::CellReady)
                .chain(document.deleted_repositories.iter().map(|r| &r.repository))
                .map(|r| r.id)
                .collect();
        }
        let Some(repository) = scan.repositories.pop_front() else {
            scan.repositories_complete = true;
            return Ok(());
        };
        // Advance before any await, including failure or cancellation. One delta
        // per visit avoids a busy repository starving the rest of the fleet.
        scan.repositories_complete |= scan.repositories.is_empty();
        progress.attempted += 1;
        let pending = app::query_output(
            cells
                .query::<deploy_tokens::PendingAudit>(Address::Repository(repository), None, ())
                .await,
        )?;
        if let Some(pending) = pending {
            let expected = (pending.event.delta.id, pending.digest);
            let ack = app::command_output(
                cells
                    .command::<sink::Append>(
                        Address::Directory,
                        app::mutation_identity()?,
                        sink::AppendInput {
                            event: pending.event,
                            digest: pending.digest,
                        },
                    )
                    .await,
            )?;
            acknowledge(cells.as_ref(), repository, expected, ack).await?;
            progress.acknowledged += 1;
        }
        Ok::<_, Error>(())
    }
    .await;
    if let Err(error) = result {
        progress.failed += 1;
        tracing::warn!(error = %error, "repository security audit delivery will retry");
    }
    if let Some(auth) = &server.auth {
        match auth
            .reconcile_account_audit(cells.as_ref(), scan.repositories_complete)
            .await
        {
            Ok(p) => {
                scan.auth_complete |= p.sweep_complete;
                progress.attempted += p.attempted;
                progress.acknowledged += p.acknowledged;
                progress.failed += p.failed;
            }
            Err(error) => {
                progress.failed += 1;
                tracing::warn!(error = %error, "authentication security audit delivery will retry");
            }
        }
    } else {
        scan.auth_complete = true;
    }
    progress.sweep_complete = scan.auth_complete && scan.repositories_complete;
    if progress.sweep_complete {
        scan.auth_complete = false;
        scan.repositories_complete = false;
    }
    Ok(progress)
}

async fn acknowledge(
    cells: &CellClient,
    repository: Uuid,
    expected: (Uuid, [u8; 32]),
    ack: sink::Ack,
) -> Result<()> {
    // A reply for another queued delta cannot acknowledge the captured request,
    // even if its ID/digest would independently match this source ledger.
    if ack.id != expected.0 || ack.digest != expected.1 || ack.sequence == 0 {
        return Err(Error::CellContract(
            "security audit acknowledgement differs from its captured event",
        ));
    }
    app::command_output(
        cells
            .command::<deploy_tokens::Acknowledge>(
                Address::Repository(repository),
                app::mutation_identity()?,
                ack,
            )
            .await,
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "security_audit_tests.rs"]
mod tests;
