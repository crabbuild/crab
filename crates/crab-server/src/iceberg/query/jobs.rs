//! Actor-scoped status and cancellation for background SQL runs.
use super::*;
use crate::cells::repository::iceberg_history::{Cancel, State as RunState, Status};
use axum::http::Method;
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
pub(in crate::iceberg) struct Registry(Mutex<HashMap<Uuid, CancellationToken>>);

pub(super) struct Active<'a>(&'a Registry, Uuid);

impl Registry {
    pub(super) fn track(&self, lease: Uuid, token: &CancellationToken) -> Active<'_> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(lease, token.clone());
        Active(self, lease)
    }

    fn remove(&self, lease: Uuid) -> Option<CancellationToken> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&lease)
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.remove(self.1);
    }
}

pub(in crate::iceberg) async fn handle(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    method: Method,
) -> Result<Response, CatalogError> {
    let repo =
        app::repository(&server, &principal, &(owner, name)).map_err(super::super::app_failure)?;
    let _ticket = server.iceberg.admit()?;
    let permit = read_admission::acquire_history(&server)
        .await
        .map_err(|_| busy())?;
    let principal = access::require(&server, &repo, &principal).await?;
    let actor = app::actor(&principal).map_err(super::super::app_failure)?;
    let input = (history::owner(&repo, &actor)?, id);
    let run = if method == Method::DELETE {
        let cell = app::repository_cell(&server, &repo).map_err(super::super::app_failure)?;
        let (run, cleanup) = app::command_output(
            cell.client
                .command::<Cancel>(
                    &cell.target,
                    app::mutation_identity().map_err(super::super::app_failure)?,
                    input,
                )
                .await,
        )
        .map_err(super::super::app_failure)?;
        // Only signal after the Cell fenced publication. Remote workers also
        // observe the revoked lease at their next check or checkpoint.
        if let (Some(run), Some((lease, spills))) = (&run, cleanup) {
            if let Some(token) = server.iceberg.jobs.remove(lease) {
                token.cancel();
            }
            scheduler::shuffle::reclaim(&repo, run.request_id, Outcome::Reclaim(spills)).await;
        }
        run
    } else {
        super::read::<Status>(&server, &repo, input).await?
    }
    .ok_or_else(|| CatalogError::NotFound("Background query not found".into()))?;
    let catalog = Catalog {
        server,
        repository: repo,
        principal,
        reference: String::new(),
    };
    authorize(&catalog).await?;
    if method == Method::DELETE {
        catalog.audit("cancel_query", None, run.state == RunState::Cancelled);
    }
    let running = run.state == RunState::Running;
    let mut response = ([(header::CACHE_CONTROL, "no-store")], Json(run)).into_response();
    if running {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("2"),
        );
    }
    Ok(read_admission::retain(response, permit))
}

#[cfg(test)]
#[path = "jobs_tests.rs"]
mod tests;
