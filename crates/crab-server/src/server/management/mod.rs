//! Private management routes, health checks, and runtime metrics.

use super::{
    APP_ADMISSION_CAPACITY, BULK_READ_CAPACITY, GIT_ADMISSION_CAPACITY,
    MAINTENANCE_ADMISSION_CAPACITY, READ_ADMISSION_CAPACITY, Server,
};
use crate::Result;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

mod accounts;
mod assignments;
mod directory;
mod import_jobs;
mod lifecycle;
mod organizations;
mod resource_identities;
mod search;
mod tenants;
mod worker_accounts;

// Private identity controls preserve authentication conflicts and denials;
// resource admission separately projects authority failures as unavailable.
#[derive(Debug, thiserror::Error)]
enum IdentityError {
    #[error(transparent)]
    Application(Box<crate::app::Error>),
    #[error(transparent)]
    Authentication(Box<crate::auth::AuthError>),
}

impl From<crate::app::Error> for IdentityError {
    fn from(error: crate::app::Error) -> Self {
        Self::Application(Box::new(error))
    }
}

impl From<crate::auth::AuthError> for IdentityError {
    fn from(error: crate::auth::AuthError) -> Self {
        Self::Authentication(Box::new(error))
    }
}

impl IntoResponse for IdentityError {
    fn into_response(self) -> Response {
        match self {
            Self::Application(error) => (*error).into_response(),
            Self::Authentication(error) => (*error).into_response(),
        }
    }
}

fn admit(server: &Server) -> crate::app::Result<tokio::sync::SemaphorePermit<'_>> {
    if server.cancellation.is_cancelled() {
        return Err(crate::app::Error::CellUnavailable);
    }
    // Operator preparation has bounded frames. Sharing Git maintenance slots
    // lets long indexing passes prevent preparation of another repository.
    server
        .app_admission
        .try_acquire()
        .map_err(|_| crate::app::Error::CellUnavailable)
}

pub(crate) fn router(server: Arc<Server>, peers: Router) -> Router {
    Router::new()
        .merge(accounts::routes())
        .merge(resource_identities::routes())
        .merge(search::routes())
        .merge(assignments::routes())
        .merge(directory::routes())
        .merge(lifecycle::routes())
        .merge(organizations::routes())
        .merge(tenants::routes())
        .merge(worker_accounts::routes())
        .merge(import_jobs::routes())
        .route("/healthz", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/readyz", get(readiness))
        .route("/capacity", get(render_capacity))
        .route("/integrityz", get(integrity_status))
        .route("/metrics", get(render_metrics))
        .route(
            "/internal/repositories/{owner}/{name}/cell",
            get(cell_status),
        )
        .route("/internal/cells/v1/scale-down", post(perform_scale_down))
        .with_state(server)
        .fallback_service(peers)
}

async fn perform_scale_down(State(server): State<Arc<Server>>) -> Response {
    server
        .shutdown_mode
        .send_replace(cellar::sdk::ShutdownMode::Handoff);
    server.cancellation.cancel();
    (StatusCode::ACCEPTED, Json(json!({"status": "draining"}))).into_response()
}

async fn cell_status(
    State(server): State<Arc<Server>>,
    axum::extract::Path(key): axum::extract::Path<(String, String)>,
) -> Response {
    let Some(repository) = server.repositories.get(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(router) = server.cells() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let started = std::time::Instant::now();
    let result: Result<_> = async {
        let cell = router.repository(repository.id)?;
        let state = cell.client.query::<crate::cells::repository::GetRepositoryLifecycle>(&repository.id, None, ()).await?;
        let projects = cell.client.query::<crate::cells::repository::projects::preparation::GetState>(&repository.id, None, ()).await?;
        let projection = cell.client.query::<crate::cells::repository::projection::preparation::GetState>(&repository.id, None, ()).await?;
        Ok(json!({"runtime": "cellar", "version": "0.1.2", "repository": repository.id, "revision": state.receipt.revision, "lifecycle": state.output, "projects":projects.output, "projection":projection.output, "elapsed_ms":started.elapsed().as_millis()}))
    }.await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => {
            tracing::warn!(repository = %repository.id, error = ?error, "repository Cell status failed");
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"repository":repository.id,"status":"verification_failed","elapsed_ms":started.elapsed().as_millis(),"action":"Inspect cell_verification and Cellar cell_route_timing/durable_wait logs for this repository; use private preparation status commands after recovery succeeds."}))).into_response()
        }
    }
}

async fn render_capacity(State(server): State<Arc<Server>>) -> Response {
    let capacity = server.cell_capacity.clone();
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(capacity),
    )
        .into_response()
}

async fn integrity_status(State(server): State<Arc<Server>>) -> Response {
    let mut failed = false;
    let mut complete = true;
    let repositories = server
        .repositories
        .values()
        .into_iter()
        .map(|repository| {
            let snapshot = repository.integrity.snapshot();
            failed |= snapshot.state == crate::integrity::State::Failed;
            complete &= snapshot.state == crate::integrity::State::Complete;
            json!({
                "owner": repository.config.owner,
                "name": repository.config.name,
                "proof": snapshot,
            })
        })
        .collect::<Vec<_>>();
    let (status, state) = if failed {
        (StatusCode::SERVICE_UNAVAILABLE, "failed")
    } else if complete {
        (StatusCode::OK, "complete")
    } else {
        (StatusCode::ACCEPTED, "pending")
    };
    (
        status,
        Json(json!({"status": state, "repositories": repositories})),
    )
        .into_response()
}

async fn render_metrics(State(server): State<Arc<Server>>) -> Response {
    server
        .metrics
        .update_git_cache_occupancy(server.runtime.snapshot().await);
    let mut body = server.metrics.render(crate::metrics::RuntimeSnapshot {
        repositories: server.repositories.len(),
        catalog_healthy: server.catalog_healthy.load(Ordering::Acquire),
        draining: server.cancellation.is_cancelled(),
        receive_workers: server.receives.len(),
        admission_available: [
            server.admission.available_permits(),
            server.transfer_admission.available_permits(),
            server.app_admission.available_permits(),
            server.maintenance_admission.available_permits(),
            server.bulk_reads.available_permits(),
        ],
        admission_capacity: [
            READ_ADMISSION_CAPACITY,
            GIT_ADMISSION_CAPACITY,
            APP_ADMISSION_CAPACITY,
            MAINTENANCE_ADMISSION_CAPACITY,
            BULK_READ_CAPACITY,
        ],
    });
    if let Some(metrics) = &server.cell_metrics {
        body.push_str(&metrics());
    }
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

async fn readiness(State(server): State<Arc<Server>>) -> Response {
    match tokio::time::timeout(Duration::from_secs(10), check_readiness(&server)).await {
        Ok(Ok(())) => Json(json!({"status":"ready"})).into_response(),
        Ok(Err(error)) => {
            tracing::warn!(error = ?error, "repository readiness check failed");
            readiness_unavailable()
        }
        Err(_) => {
            tracing::warn!("repository readiness check timed out");
            readiness_unavailable()
        }
    }
}

async fn check_readiness(server: &Server) -> Result<()> {
    if server.cancellation.is_cancelled() {
        return Err(crate::Error::Config("server is draining"));
    }
    if !server.accepts_new_cells() {
        return Err(crate::Error::Config("Cellar is not accepting requests"));
    }
    if !server.catalog_healthy.load(Ordering::Acquire) {
        return Err(crate::Error::Config("catalog refresh is unhealthy"));
    }
    if !server.preparation.ready() {
        return Err(crate::Error::Config(
            "server identity preparation is required",
        ));
    }
    if server.auth.is_some() {
        // Repository recovery does not prepare the shared account authority.
        // Keep authenticated nodes out of routing until operators finish that
        // explicit upgrade through the still-available private listener.
        let directory = server
            .cells()
            .ok_or(crate::Error::Config("Directory routing is unavailable"))?
            .query::<crate::cells::directory::GetDirectoryState>(
                crate::cells::Address::Directory,
                None,
                (),
            )
            .await?;
        if !matches!(
            directory.output,
            crate::cells::directory::DirectoryState::Ready { .. }
        ) {
            return Err(crate::Error::Config(
                "Directory requires explicit preparation",
            ));
        }
    }
    let catalog = server
        .catalog()
        .ok_or(crate::Error::Config("catalog is unavailable"))?;
    catalog.load().await?;
    for repository in server.repositories.values() {
        let cell = server
            .cells()
            .ok_or(crate::Error::Config("repository Cells are unavailable"))?
            .repository(repository.id)?;
        let assignments = cell
            .client
            .query::<crate::cells::repository::assignments::GetAssignmentBatch>(
                &cell.target,
                None,
                None,
            )
            .await?;
        if assignments.output.state != crate::cells::repository::assignments::AssignmentState::Ready
        {
            return Err(crate::Error::Config(
                "repository assignments require explicit preparation",
            ));
        }
        let index = cell
            .client
            .query::<crate::cells::repository::search::index::GetSearchIndexStatus>(
                &cell.target,
                None,
                (),
            )
            .await?;
        if !matches!(index.output, crate::SearchIndexStatus::Ready { .. }) {
            return Err(crate::Error::Config(
                "discussion index requires preparation",
            ));
        }
        // A pod must not enter endpoint routing while a fresh process would
        // reject Git reads and trigger shared index maintenance on first use.
        repository
            .open_current(server, server.options, &server.cancellation)
            .await?;
    }
    Ok(())
}

fn readiness_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [("retry-after", "5")],
        Json(json!({"status":"unavailable"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::Request};
    use tower::ServiceExt;

    #[tokio::test(flavor = "multi_thread")]
    async fn authenticated_readiness_waits_for_private_directory_preparation() {
        let h = crate::tests::http::Harness::new_unprepared(false, false).await;
        // The pending fixture repository is not yet published. Match production
        // materialization and verified-node state before probing identity readiness.
        let document = h.server.catalog().unwrap().load().await.unwrap().0;
        h.server.install_catalog(document).await.unwrap();
        h.server.node_healthy.store(true, Ordering::Release);
        h.server.catalog_healthy.store(true, Ordering::Release);
        let private = router(Arc::clone(&h.server), Router::new());
        let probe = || Request::get("/readyz").body(Body::empty()).unwrap();
        assert_eq!(
            private.clone().oneshot(probe()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let (status, directory) = crate::tests::http::management::request(
            &h.server,
            "GET",
            "/internal/directory",
            json!(null),
        )
        .await;
        assert_eq!(
            (status, directory["state"].as_str()),
            (StatusCode::OK, Some("missing"))
        );
        let (status, directory) = crate::tests::http::management::request(
            &h.server,
            "POST",
            "/internal/directory",
            json!(null),
        )
        .await;
        assert_eq!(
            (status, directory["state"].as_str()),
            (StatusCode::OK, Some("ready"))
        );
        assert_eq!(
            private.clone().oneshot(probe()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let issuer = h.server.auth.as_ref().unwrap().original_client().issuer();
        let (status, registered) = crate::tests::http::management::request(
            &h.server,
            "POST",
            "/internal/directory/accounts",
            json!([{"issuer":issuer,"subject":"alice-id"}]),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{registered}");
        let actor: uuid::Uuid = serde_json::from_value(registered["ids"][0].clone()).unwrap();
        let connection = uuid::Uuid::now_v7();
        let base = format!("/internal/directory/platform-connections/{connection}");
        let (status, draft) = crate::tests::http::management::request(
            &h.server,
            "POST",
            &format!("{base}/import"),
            json!({"actor":actor,"expected_version":0,"name":"Original login","reason":"Prepare original sign-in before routing traffic"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{draft}");
        let (status, progress) = crate::tests::http::management::request(
            &h.server,
            "POST",
            "/internal/directory/identity-preparation",
            json!({"actor":actor,"connection":connection,"connection_version":draft["version"],"reason":"Preserve the registered operator before login"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{progress}");
        assert_eq!(progress["complete"], true);
        let source_path = "/internal/accounts/original-source";
        let (status, source) =
            crate::tests::http::management::request(&h.server, "GET", source_path, json!(null))
                .await;
        assert_eq!(status, StatusCode::OK, "{source}");
        let (status, qualified) = crate::tests::http::management::request(
            &h.server,
            "PUT",
            source_path,
            json!({"expected_source":source["source"],"expected_preparation_digest":source["preparation_digest"],"connection":connection,"actor":actor,"reason":"Qualify this physical original namespace","writers_drained":true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{qualified}");
        // A prepared Directory alone cannot certify repository owner domains.
        // The public listener stays closed until their actual two-pass inventory.
        assert_eq!(
            private.clone().oneshot(probe()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        crate::tests::storage::prepare_resources(&h.server, actor).await;
        assert_eq!(
            private.oneshot(probe()).await.unwrap().status(),
            StatusCode::OK
        );
        let (status, test) = crate::tests::http::management::request(
            &h.server,
            "POST",
            &format!("{base}/test"),
            json!({"actor":actor,"expected_version":0,"expected_draft_version":draft["version"],"reason":"Verify the configured provider before activation"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{test}");
        let (callback, login_cookie) = h
            .begin_connection_test(test["authorization_url"].as_str().unwrap())
            .await;
        let response = h
            .http
            .get(callback)
            .header(axum::http::header::COOKIE, login_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            !response
                .headers()
                .get_all(axum::http::header::SET_COOKIE)
                .iter()
                .any(|value| value.to_str().unwrap().starts_with("crab_session="))
        );
        let (status, activated) = crate::tests::http::management::request(
            &h.server,
            "POST",
            &format!("{base}/activate"),
            json!({"actor":actor,"expected_version":1,"test":test["test"],"reason":"Activate the verified original login"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{activated}");
        let cookie = h.login_connection(connection).await;
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
        h.close().await;
    }

    #[tokio::test]
    async fn private_account_suspension_rejects_browser_and_git_requests() {
        use crate::tests::http::Harness;

        let h = Harness::new(false).await;
        let cookie = h.login().await;
        let signed_in = h.json("/api/session", &cookie).await;
        let account = signed_in["account"].as_str().unwrap();
        let issued: serde_json::Value = h
            .write(
                reqwest::Method::POST,
                "/api/git-token",
                &cookie,
                json!({"owner":"team","repository":"private","access":"read"}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let url = format!(
            "{}/git/team/private.git/info/refs?service=git-upload-pack",
            h.origin
        );
        let git_request = || {
            h.http
                .get(&url)
                .header("Git-Protocol", "version=2")
                .basic_auth("crab", issued["token"].as_str())
                .send()
        };
        assert_eq!(git_request().await.unwrap().status(), StatusCode::OK);

        let private = router(Arc::clone(&h.server), Router::new());
        let suspend = Request::post("/internal/accounts/state")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"account":account,"expected_revision":0,"suspended":true}).to_string(),
            ))
            .unwrap();
        assert_eq!(
            private.oneshot(suspend).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            h.json("/api/session", &cookie).await["authenticated"],
            false
        );
        assert_eq!(
            git_request().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        h.close().await;
    }

    async fn prepare_projection(server: &Arc<Server>, version: u64) -> Response {
        router(Arc::clone(server), Router::new())
            .oneshot(
                Request::post("/internal/repositories/team/repo/projection-state")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"version":version}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn operator_preparation_advances_while_git_maintenance_is_saturated() {
        use crate::cells::repository::projection::{preparation, tests::Historical};
        let server = crate::tests::server::fixture().await;
        let cell = server
            .cells()
            .unwrap()
            .repository(
                server
                    .repositories
                    .get(&("team".into(), "repo".into()))
                    .unwrap()
                    .id,
            )
            .unwrap();
        cell.client
            .command::<Historical>(&cell.target, crate::app::mutation_identity().unwrap(), 0)
            .await
            .unwrap();
        let _indexing = server
            .maintenance_admission
            .acquire_many(MAINTENANCE_ADMISSION_CAPACITY as u32)
            .await
            .unwrap();
        let response = prepare_projection(&server, 0).await;
        let persisted = cell
            .client
            .query::<preparation::GetState>(&cell.target, None, ())
            .await
            .unwrap()
            .output;
        crate::tests::server::close(&server).await;
        assert_eq!(
            (response.status(), persisted),
            (
                StatusCode::OK,
                crate::LifecycleStatus::Migrating {
                    version: 1,
                    copied: 1
                }
            )
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn operator_preparation_respects_application_capacity_and_shutdown() {
        let server = crate::tests::server::fixture().await;
        let occupied = server
            .app_admission
            .acquire_many(APP_ADMISSION_CAPACITY as u32)
            .await
            .unwrap();
        let busy = prepare_projection(&server, 0).await.status();
        drop(occupied);
        let available = prepare_projection(&server, 0).await.status();
        server.cancellation.cancel();
        let draining = prepare_projection(&server, 0).await.status();
        crate::tests::server::close(&server).await;
        assert_eq!(
            (busy, available, draining),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                StatusCode::OK,
                StatusCode::SERVICE_UNAVAILABLE
            )
        );
    }

    #[tokio::test]
    async fn scale_down_requests_native_handoff_and_cancels_admission() {
        let server = crate::tests::server::fixture_without_cells().await;
        let response = router(Arc::clone(&server), Router::new())
            .oneshot(
                Request::post("/internal/cells/v1/scale-down")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let observed = (
            response.status(),
            server.cancellation.is_cancelled(),
            matches!(
                *server.shutdown_mode.borrow(),
                cellar::sdk::ShutdownMode::Handoff
            ),
        );
        crate::tests::server::close(&server).await;
        assert_eq!(observed, (StatusCode::ACCEPTED, true, true));
    }
}
