//! Private management routes, health checks, and runtime metrics.

use super::{
    APP_ADMISSION_CAPACITY, BULK_READ_CAPACITY, DATASET_READ_CAPACITY, GIT_ADMISSION_CAPACITY,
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
use uuid::Uuid;

mod accounts;
mod assignments;
mod directory;
mod lifecycle;
mod liveness;
mod organizations;
mod provisioning;
mod search;
mod security_audit;
mod tenants;

fn admit(server: &Server) -> crate::app::Result<tokio::sync::SemaphorePermit<'_>> {
    if server.cancellation.is_cancelled() {
        return Err(crate::app::Error::CellUnavailable);
    }
    // Operator frames are bounded Cell commands. Sharing Git maintenance slots
    // lets long indexing passes prevent preparation of another repository.
    server
        .app_admission
        .try_acquire()
        .map_err(|_| crate::app::Error::CellUnavailable)
}

pub(crate) fn router(server: Arc<Server>, peers: Router) -> Router {
    Router::new()
        .merge(accounts::routes())
        .merge(tenants::routes())
        .merge(security_audit::routes())
        .merge(search::routes())
        .merge(assignments::routes())
        .merge(directory::routes())
        .merge(lifecycle::routes())
        .merge(organizations::routes())
        .merge(provisioning::routes())
        .route("/healthz", get(liveness::status))
        .route("/readyz", get(readiness))
        .route("/capacity", get(render_capacity))
        .route("/integrityz", get(integrity_status))
        .route("/metrics", get(render_metrics))
        .route(
            "/internal/billing/collection",
            get(collection_status)
                .put(set_collection_status)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/billing/deployment",
            get(billing_deployment)
                .put(approve_billing_deployment)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/recover-invoice/{period}",
            post(recover_invoice).layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/storage",
            get(storage_limit)
                .put(set_storage_limit)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/uploads",
            get(upload_limits)
                .put(set_upload_limits)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/recover-upload",
            get(pending_upload)
                .put(recover_upload)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/egress",
            get(egress_limit)
                .put(set_egress_limit)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/delivery-waiver/{period}",
            get(pending_delivery)
                .post(waive_delivery_tail)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/delivery-coverage",
            post(approve_delivery_coverage).layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/organizations/{organization}/billing/delivery-coverage/{period}",
            get(delivery_coverage_status),
        )
        .route(
            "/internal/organizations/{organization}/billing/storage-coverage",
            post(approve_storage_coverage).layer(axum::extract::DefaultBodyLimit::max(1_048_576)),
        )
        .route(
            "/internal/organizations/{organization}/billing/storage-coverage/{period}",
            get(storage_coverage_status),
        )
        .route(
            "/internal/repositories/{repository}/history-retirement",
            get(history_retirement_status)
                .post(queue_history_retirement)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/internal/repositories/{owner}/{name}/cell",
            get(cell_status),
        )
        .route("/internal/cells/v1/scale-down", post(perform_scale_down))
        .with_state(server)
        .fallback_service(peers)
}

fn coverage_error(error: crate::billing::Error) -> crate::app::Error {
    match error {
        crate::billing::Error::InvalidPeriod => {
            crate::app::Error::Invalid("A UTC month start and a valid audit digest are required")
        }
        crate::billing::Error::Conflict => crate::app::Error::Conflict,
        error => crate::app::Error::RepositoryBilling(Box::new(error)),
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct CollectionStatus {
    paused: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InvoiceRecovery {
    invoice: String,
}

async fn recover_invoice(
    State(server): State<Arc<Server>>,
    axum::extract::Path((organization, period)): axum::extract::Path<(Uuid, i64)>,
    Json(input): Json<InvoiceRecovery>,
) -> crate::app::Result<StatusCode> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .recover_invoice(organization, period, &input.invoice)
        .await
        .map_err(coverage_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn billing_deployment(
    State(server): State<Arc<Server>>,
) -> crate::app::Result<Json<crate::billing::activation::Deployment>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(
        billing.deployment(&server).await.map_err(coverage_error)?,
    ))
}

async fn approve_billing_deployment(
    State(server): State<Arc<Server>>,
    Json(input): Json<crate::billing::activation::Approval>,
) -> crate::app::Result<Json<crate::billing::activation::Deployment>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(
        billing
            .approve_deployment(&server, input)
            .await
            .map_err(coverage_error)?,
    ))
}

async fn collection_status(
    State(server): State<Arc<Server>>,
) -> crate::app::Result<Json<CollectionStatus>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(CollectionStatus {
        paused: billing
            .collection_paused()
            .await
            .map_err(|error| crate::app::Error::RepositoryBilling(Box::new(error)))?,
    }))
}

async fn set_collection_status(
    State(server): State<Arc<Server>>,
    Json(status): Json<CollectionStatus>,
) -> crate::app::Result<Json<CollectionStatus>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .set_collection_paused(status.paused)
        .await
        .map_err(|error| crate::app::Error::RepositoryBilling(Box::new(error)))?;
    tracing::info!(
        paused = status.paused,
        "Stripe collection state set by private management"
    );
    Ok(Json(status))
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct EgressLimit {
    bytes_per_second: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageLimit {
    max_bytes: i64,
}

async fn storage_limit(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
) -> crate::app::Result<Json<crate::billing::capacity::Status>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .storage_limit(organization)
        .await
        .map(Json)
        .map_err(coverage_error)
}

async fn set_storage_limit(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(limit): Json<StorageLimit>,
) -> crate::app::Result<Json<crate::billing::capacity::Status>> {
    let _permit = admit(&server)?;
    if limit.max_bytes <= 0 {
        return Err(crate::app::Error::Invalid("Storage limit must be positive"));
    }
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .set_storage_limit(organization, limit.max_bytes)
        .await
        .map(Json)
        .map_err(coverage_error)
}

async fn upload_limits(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
) -> crate::app::Result<Json<Option<crate::billing::uploads::Status>>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .upload_limits(organization)
        .await
        .map(Json)
        .map_err(coverage_error)
}

async fn set_upload_limits(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(limits): Json<crate::billing::uploads::Limits>,
) -> crate::app::Result<Json<crate::billing::uploads::Limits>> {
    let _permit = admit(&server)?;
    if limits.max_concurrent <= 0 || limits.staging_bytes <= 0 {
        return Err(crate::app::Error::Invalid("Upload limits must be positive"));
    }
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .set_upload_limits(organization, &limits)
        .await
        .map_err(coverage_error)?;
    Ok(Json(limits))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadFilter {
    worker: Option<Uuid>,
}

async fn pending_upload(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    axum::extract::Query(UploadFilter { worker }): axum::extract::Query<UploadFilter>,
) -> crate::app::Result<Json<Option<crate::billing::uploads::Pending>>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .pending_upload(organization, worker)
        .await
        .map(Json)
        .map_err(coverage_error)
}

async fn recover_upload(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(review): Json<crate::billing::uploads::Review>,
) -> crate::app::Result<Json<crate::billing::uploads::Review>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .recover_upload(organization, review)
        .await
        .map(Json)
        .map_err(coverage_error)
}

async fn egress_limit(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
) -> crate::app::Result<Json<Option<EgressLimit>>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let rate = billing
        .egress_limit(organization)
        .await
        .map_err(coverage_error)?;
    Ok(Json(
        rate.map(|bytes_per_second| EgressLimit { bytes_per_second }),
    ))
}

async fn set_egress_limit(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(limit): Json<EgressLimit>,
) -> crate::app::Result<Json<EgressLimit>> {
    let _permit = admit(&server)?;
    if limit.bytes_per_second <= 0 {
        return Err(crate::app::Error::Invalid(
            "Egress bytes per second must be positive",
        ));
    }
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    billing
        .set_egress_limit(organization, limit.bytes_per_second)
        .await
        .map_err(coverage_error)?;
    Ok(Json(limit))
}

async fn pending_delivery(
    State(server): State<Arc<Server>>,
    axum::extract::Path((organization, period)): axum::extract::Path<(Uuid, i64)>,
) -> crate::app::Result<Json<Option<crate::billing::delivery_waiver::Pending>>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(
        billing
            .pending_delivery(organization, period)
            .await
            .map_err(coverage_error)?,
    ))
}

async fn waive_delivery_tail(
    State(server): State<Arc<Server>>,
    axum::extract::Path((organization, period)): axum::extract::Path<(Uuid, i64)>,
    Json(review): Json<crate::billing::delivery_waiver::Review>,
) -> crate::app::Result<Json<crate::billing::delivery_waiver::Review>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(
        billing
            .waive_delivery_tail(organization, period, review)
            .await
            .map_err(coverage_error)?,
    ))
}

async fn approve_delivery_coverage(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(input): Json<crate::billing::delivery_coverage::Approval>,
) -> crate::app::Result<Json<crate::billing::delivery_coverage::Coverage>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    Ok(Json(
        billing
            .approve_delivery_coverage(organization, input)
            .await
            .map_err(coverage_error)?,
    ))
}

async fn delivery_coverage_status(
    State(server): State<Arc<Server>>,
    axum::extract::Path((organization, period)): axum::extract::Path<(Uuid, i64)>,
) -> crate::app::Result<Json<crate::billing::delivery_coverage::Coverage>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let status = billing
        .delivery_coverage(organization, period)
        .await
        .map_err(coverage_error)?;
    Ok(Json(status.ok_or(crate::app::Error::NotFound)?))
}

async fn approve_storage_coverage(
    State(server): State<Arc<Server>>,
    axum::extract::Path(organization): axum::extract::Path<Uuid>,
    Json(input): Json<crate::billing::storage_coverage::Approval>,
) -> crate::app::Result<Json<crate::billing::storage_coverage::Coverage>> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let coverage = billing
        .approve_storage_coverage(&server, organization, input)
        .await
        .map_err(coverage_error)?;
    Ok(Json(coverage))
}

async fn storage_coverage_status(
    State(server): State<Arc<Server>>,
    axum::extract::Path((organization, period)): axum::extract::Path<(Uuid, i64)>,
) -> crate::app::Result<Json<crate::billing::storage_coverage::Coverage>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let status = billing
        .storage_coverage(organization, period)
        .await
        .map_err(coverage_error)?;
    Ok(Json(status.ok_or(crate::app::Error::NotFound)?))
}

async fn history_retirement_status(
    State(server): State<Arc<Server>>,
    axum::extract::Path(repository): axum::extract::Path<Uuid>,
) -> crate::app::Result<Json<crate::billing::history_retirement::Status>> {
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let repo = server
        .repositories
        .by_id(repository)
        .ok_or(crate::app::Error::NotFound)?;
    Ok(Json(billing.history_retirement_status(&repo).await?))
}

async fn queue_history_retirement(
    State(server): State<Arc<Server>>,
    axum::extract::Path(repository): axum::extract::Path<Uuid>,
    Json(request): Json<crate::billing::history_retirement::Request>,
) -> crate::app::Result<(
    StatusCode,
    Json<crate::billing::history_retirement::JobStatus>,
)> {
    let _permit = admit(&server)?;
    let billing = server.billing.as_ref().ok_or(crate::app::Error::NotFound)?;
    let repo = server
        .repositories
        .by_id(repository)
        .ok_or(crate::app::Error::NotFound)?;
    let status = billing
        .queue_history_retirement(&server, &repo, request)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn perform_scale_down(State(server): State<Arc<Server>>) -> Response {
    match server.request_graceful_shutdown(cellar::sdk::ShutdownMode::Handoff) {
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({"status": "draining"}))).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status": "unavailable"})),
        )
            .into_response(),
    }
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
            server.dataset_reads.available_permits(),
            server.dataset_projections.available_permits(),
        ],
        admission_capacity: [
            READ_ADMISSION_CAPACITY,
            GIT_ADMISSION_CAPACITY,
            APP_ADMISSION_CAPACITY,
            MAINTENANCE_ADMISSION_CAPACITY,
            BULK_READ_CAPACITY,
            DATASET_READ_CAPACITY,
            server.dataset_projections.local_capacity(),
        ],
    });
    if server.huggingface.is_some() {
        let (capacity, reserved) = server.hub_writes.bytes();
        body.push_str(&format!(
            "# TYPE crab_server_hub_write_memory_capacity_bytes gauge\ncrab_server_hub_write_memory_capacity_bytes {capacity}\n\
             # TYPE crab_server_hub_write_memory_reserved_bytes gauge\ncrab_server_hub_write_memory_reserved_bytes {reserved}\n"
        ));
    }
    if let Some(services) = &server.native_services {
        body.push_str(&services.metrics());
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

    #[tokio::test]
    async fn account_inventory_prepares_checked_grants_and_supports_uuid_administration() {
        use crate::tests::http::Harness;
        let h = Harness::new(false).await;
        let owner = h.login().await;
        let api = router(Arc::clone(&h.server), Router::new()).layer(axum::Extension(
            axum::extract::ConnectInfo(crate::peer::tls::PeerTlsIdentity::test_identity()),
        ));
        let post = |path: &'static str, body: serde_json::Value| {
            let api = api.clone();
            async move {
                let request = Request::post(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let response = api.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                )
            }
        };
        let path = "/internal/accounts/members";
        let (status, page) = post(path, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let revision = page["revision"].as_u64().unwrap();
        let prepare = json!({"expected_revision":revision,"prepare_for_issuer":page["issuer"]});
        for wrong in [
            json!({"expected_revision":revision+1,"prepare_for_issuer":page["issuer"]}),
            json!({"expected_revision":revision,"prepare_for_issuer":"unrelated"}),
        ] {
            assert_eq!(post(path, wrong).await.0, StatusCode::CONFLICT);
        }
        assert_eq!(post(path, json!({})).await.1, page);
        let (status, prepared) = post(path, prepare.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(post(path, prepare).await.1, prepared);
        let accounts = prepared["members"].as_array().unwrap();
        let account = |subject: &str| {
            accounts.iter().find(|v| v["subject"] == subject).unwrap()["account"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let alice = account("alice-id");
        let bob = account("bob-id");
        assert_ne!(alice, bob);
        let grants = |other: &str| {
            json!({"expected_revision":revision,"groups":[],"accounts":[
                {"account":alice,"name":"Alice","access":"admin"},
                {"account":other,"name":"Bob","access":"write"}
            ]})
        };
        let members = "/api/repos/team/private/members";
        for (id, status) in [
            (
                uuid::Uuid::now_v7().to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (bob.clone(), StatusCode::OK),
        ] {
            let response = h
                .write(reqwest::Method::PUT, members, &owner, grants(&id))
                .await;
            assert_eq!(response.status(), status);
        }
        let roster = h.json(members, &owner).await;
        assert!(
            roster["members"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["subject"] == "bob-id" && m["access"] == "write")
        );
        *h.provider.mode.lock().await = "member".into();
        let cookie = h.login().await;
        let status = "/internal/accounts/status";
        assert_eq!(
            post(status, json!({"account":bob,"subject":"alice-id"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(status, json!({"account":bob})).await,
            post(status, json!({"subject":"bob-id"})).await
        );
        assert_eq!(
            post(
                "/internal/accounts/state",
                json!({"account":bob,"suspended":true,"expected_revision":0})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            h.json("/api/session", &cookie).await["authenticated"],
            false
        );
        assert_eq!(h.json("/api/session", &owner).await["authenticated"], true);
        h.close().await;
    }

    #[tokio::test]
    async fn private_account_suspension_rejects_browser_and_git_requests() {
        use crate::tests::http::Harness;

        let h = Harness::new(false).await;
        let cookie = h.login().await;
        let signed_in = h.json("/api/session", &cookie).await;
        let subject = signed_in["user"]["subject"].as_str().unwrap();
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

        let private = router(Arc::clone(&h.server), Router::new()).layer(axum::Extension(
            axum::extract::ConnectInfo(crate::peer::tls::PeerTlsIdentity::test_identity()),
        ));
        let suspend = Request::post("/internal/accounts/state")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"subject":subject,"expected_revision":0,"suspended":true}).to_string(),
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
        h.drain_account_audit().await;
        let export = router(Arc::clone(&h.server), Router::new())
            .oneshot(
                Request::post("/internal/security-audit/export")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"filter":{"target":null},"continuation":null}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(export.status(), StatusCode::OK);
        let exported: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(export.into_body(), 512 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let account_events: Vec<_> = exported["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["event"])
            .filter(|event| event["source"] == "account")
            .collect();
        assert_eq!(account_events.len(), 1);
        let event = account_events[0];
        assert_eq!(event["target"]["subject"], subject);
        assert_eq!(
            event["delta"]["initiator"],
            json!({"kind":"operator","certificate_sha256":vec![1;32]})
        );
        assert_eq!(
            event["delta"]["change"],
            json!({"kind":"operator_hold","before":false,"after":true})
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
