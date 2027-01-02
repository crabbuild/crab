use super::*;
use axum::{body::Body, http::Request};
use cellule::sdk::{ExecutionDomain, ShutdownMode};
use futures_util::FutureExt;
use tower::ServiceExt;

#[test]
fn only_a_confirmed_fence_shortens_the_shutdown_budget() {
    use crate::server::{SHUTDOWN_DEADLINE, shutdown_budget};
    use cellule::sdk::{FenceReason, NodeOutcome};

    let fenced = crate::Error::CellStopped(NodeOutcome::Fenced {
        code: 3,
        reason: FenceReason::NodeLeaseExpired,
    });
    assert_eq!(
        shutdown_budget(&Err(fenced)),
        std::time::Duration::from_secs(15)
    );
    for primary in [
        Ok(()),
        Err(crate::Error::CellStopped(NodeOutcome::Cancelled)),
        Err(crate::Error::Config("listener failed")),
    ] {
        assert_eq!(shutdown_budget(&primary), SHUTDOWN_DEADLINE);
    }
}

#[test]
fn explicit_node_fence_survives_a_racing_failure_and_cleanup_timeout() {
    use crate::server::{serving_result, serving_shutdown};
    use cellule::sdk::{FenceReason, NodeOutcome};

    let fence = NodeOutcome::Fenced {
        code: 3,
        reason: FenceReason::NodeLeaseExpired,
    };
    for (primary, cells) in [
        (Err(crate::Error::CellStopped(fence.clone())), Ok(())),
        (
            Err(crate::Error::Config("background task stopped")),
            serving_shutdown(fence.clone()),
        ),
    ] {
        let result = serving_result(primary, cells, Err(crate::Error::ShutdownTimeout));
        assert!(matches!(result, Err(crate::Error::CellStopped(outcome)) if outcome == fence));
    }
}

#[test]
fn a_failed_drain_without_a_fence_cannot_authorize_a_restart() {
    use crate::server::{serving_result, serving_shutdown};
    use cellule::sdk::NodeOutcome;

    let cells = serving_shutdown(NodeOutcome::Cancelled);
    assert!(matches!(
        serving_result(Ok(()), cells, Ok(())),
        Err(crate::Error::Cell(_))
    ));
    let primary = Err(crate::Error::Config("listener failed"));
    let timeout = Err(crate::Error::ShutdownTimeout);
    assert!(matches!(
        serving_result(primary, Ok(()), timeout),
        Err(crate::Error::ShutdownTimeout)
    ));
}

async fn probe(server: &Arc<Server>, path: &str) -> StatusCode {
    super::super::router(Arc::clone(server), Router::new())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_domain_is_unhealthy_before_held_blocking_work_joins_even_after_graceful_request() {
    let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
    let mut server = crate::tests::server::fixture_without_cells().await;
    Arc::get_mut(&mut server).unwrap().native_services = Some(domain.services());
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let work = domain
        .blocking(move || {
            let _ = entered.send(());
            // Dropping the sender also releases this owned worker on cancellation.
            let _ = blocked.recv();
        })
        .unwrap();
    // Always release and join real SDK work before propagating an assertion
    // panic; an async timeout alone would not stop an entered blocking task.
    let assertions = std::panic::AssertUnwindSafe(async {
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(probe(&server, "/healthz").await, StatusCode::OK);
        domain.close();
        let mut joining = std::pin::pin!(domain.shutdown());
        assert!(futures_util::poll!(joining.as_mut()).is_pending());
        assert_eq!(
            probe(&server, "/healthz").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        server
            .request_graceful_shutdown(ShutdownMode::Preserve)
            .unwrap();
        assert_eq!(
            probe(&server, "/healthz").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(futures_util::poll!(joining.as_mut()).is_pending());
    })
    .catch_unwind()
    .await;
    drop(release);
    domain.shutdown().await;
    let completed = work.await;
    crate::tests::server::close(&server).await;
    if let Err(panic) = assertions {
        std::panic::resume_unwind(panic);
    }
    completed.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn live_native_domain_survives_readiness_failure_and_closed_admission_but_not_error_cancellation()
 {
    let temp = tempfile::tempdir().unwrap();
    let node =
        crate::cells::runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let mut server = crate::tests::server::fixture_without_cells().await;
    let mutable = Arc::get_mut(&mut server).unwrap();
    mutable.native_services = Some(node.node.services());
    mutable.cells = Some(Arc::clone(&node.client));
    mutable.node_healthy.store(true, Ordering::Release);
    let assertions = std::panic::AssertUnwindSafe(async {
        assert_eq!(
            probe(&server, "/readyz").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(probe(&server, "/healthz").await, StatusCode::OK);
        node.client.close_admission();
        assert!(node.client.is_closed());
        assert!(!node.node.services().is_closed());
        assert_eq!(probe(&server, "/healthz").await, StatusCode::OK);
        server.cancellation.cancel();
        assert_eq!(
            probe(&server, "/healthz").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let late_stop = super::super::router(Arc::clone(&server), Router::new())
            .oneshot(
                Request::post("/internal/cells/v1/scale-down")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(late_stop.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            probe(&server, "/healthz").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    })
    .catch_unwind()
    .await;
    let stopped = node.node.shutdown(ShutdownMode::Preserve).await;
    crate::tests::server::close(&server).await;
    if let Err(panic) = assertions {
        std::panic::resume_unwind(panic);
    }
    crate::cells::runtime::finish_shutdown(stopped.unwrap()).unwrap();
}

#[tokio::test]
async fn explicit_preserve_and_handoff_keep_live_domains_healthy_until_actual_closure() {
    for mode in [ShutdownMode::Preserve, ShutdownMode::Handoff] {
        let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
        let mut server = crate::tests::server::fixture_without_cells().await;
        Arc::get_mut(&mut server).unwrap().native_services = Some(domain.services());
        let assertions = std::panic::AssertUnwindSafe(async {
            server.request_graceful_shutdown(mode).unwrap();
            assert!(server.cancellation.is_cancelled());
            assert_eq!(probe(&server, "/healthz").await, StatusCode::OK);
            // A later SIGTERM must not downgrade an already requested handoff.
            server
                .request_graceful_shutdown(ShutdownMode::Preserve)
                .unwrap();
            assert_eq!(*server.shutdown_mode.borrow(), mode);
            domain.close();
            assert_eq!(
                probe(&server, "/healthz").await,
                StatusCode::SERVICE_UNAVAILABLE
            );
        })
        .catch_unwind()
        .await;
        domain.shutdown().await;
        crate::tests::server::close(&server).await;
        if let Err(panic) = assertions {
            std::panic::resume_unwind(panic);
        }
    }
}
