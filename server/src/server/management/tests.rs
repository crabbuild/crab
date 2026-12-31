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
            cellule::sdk::ShutdownMode::Handoff
        ),
    );
    crate::tests::server::close(&server).await;
    assert_eq!(observed, (StatusCode::ACCEPTED, true, true));
}
