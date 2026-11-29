use super::*;
use crate::{
    git_import::identity_preparation::{Origin, tests::seed},
    tests::http::{Harness, management::request},
};
use axum::http::{StatusCode, header};
use bytes::Bytes;
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    future::{Future, poll_fn},
    sync::atomic::Ordering,
    task::Poll,
};
use uuid::Uuid;

async fn get(h: &Harness, path: &str, cookie: &str) -> reqwest::Response {
    h.http
        .get(format!("{}{path}", h.origin))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_refresh_cannot_release_pending_imports_and_durable_certification_resumes_native_writes()
 {
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let h = Harness::new_with_store_and_prefix(false, false, store, "identity-admission").await;
    let cookie = h.login().await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let labels = "/api/repos/team/private/labels";
    assert_eq!(get(&h, labels, &cookie).await.status(), StatusCode::OK);
    h.server.node_healthy.store(true, Ordering::Release);
    h.server.catalog_healthy.store(true, Ordering::Release);
    assert_eq!(
        request(&h.server, "GET", "/readyz", json!(null)).await.0,
        StatusCode::OK
    );
    let (query, original, path) = seed(
        catalog.root(),
        Origin::Account {
            identity: crate::cells::directory::IdentityKey {
                issuer: h.provider.issuer.clone(),
                subject: "alice-id".into(),
            },
        },
    )
    .await;
    h.server.preparation.refresh(&h.server).await;
    assert!(!h.server.preparation.ready());
    let mut members = catalog.membership("team", "private").await.unwrap().members;
    members[0].name.push_str(" maintenance");
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    assert!(!h.server.preparation.ready());
    for path in [
        labels,
        "/",
        "/api/repos",
        "/api/session",
        "/auth/login",
        "/git/team/private.git/info/refs?service=git-upload-pack",
    ] {
        let response = get(&h, path, &cookie).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "identity_preparation_required"
        );
    }
    assert_eq!(get(&h, "/livez", &cookie).await.status(), StatusCode::OK);
    assert_eq!(
        request(&h.server, "GET", "/readyz", json!(null)).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (status, report) = request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(query),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let actor = h.account_id("alice-id").await;
    let (status, receipt) = request(&h.server, "PUT", "/internal/identities/imports", json!({
        "query":report["frame"]["query"],"expected":report["frame"]["digest"],
        "expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Prepare the frozen source",
    })).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let endpoint = "/internal/identities/imports/certificate";
    let mut input = json!({
        "expected_source":report["source"]["fingerprint"],"expected_revision":0,
        "actor":actor,"reason":"Certify the frozen source","writers_drained":true,
    });
    let (status, certificate) = request(&h.server, "PUT", endpoint, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{certificate}");
    assert_eq!(certificate["phase"]["state"], "verifying");
    let restored = Preparation::new(true, false, true);
    restored.refresh(&h.server).await;
    assert!(!restored.ready());
    h.server.preparation.set_catalog(false);
    input["expected_revision"] = 1.into();
    let (status, certificate) = request(&h.server, "PUT", endpoint, input).await;
    assert_eq!(status, StatusCode::OK, "{certificate}");
    assert_eq!(certificate["phase"]["state"], "complete");
    assert!(!h.server.preparation.ready());
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    assert!(h.server.preparation.ready());
    restored.refresh(&h.server).await;
    assert!(restored.ready());
    assert_eq!(
        request(&h.server, "GET", "/readyz", json!(null)).await.0,
        StatusCode::OK
    );
    let result = h
        .write(
            Method::POST,
            labels,
            &cookie,
            json!({
                "request_id":Uuid::now_v7(),"name":"After preparation","color":"abcdef",
            }),
        )
        .await;
    assert_eq!(result.status(), StatusCode::CREATED);
    assert!(
        h.json(labels, &cookie).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|label| label["name"] == "After preparation")
    );
    assert_eq!(
        catalog
            .root()
            .store
            .get_with_etag_bounded(&path, 144 * 1024)
            .await
            .unwrap()
            .0,
        original
    );
    catalog
        .root()
        .store
        .put_overwrite(
            &catalog
                .root()
                .path(".crab/http-server/v2/git-imports/inventory.json"),
            Bytes::from_static(b"{\"schema_version\":999}"),
        )
        .await
        .unwrap();
    h.server.preparation.refresh(&h.server).await;
    assert_eq!(
        get(&h, labels, &cookie).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(get(&h, "/livez", &cookie).await.status(), StatusCode::OK);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_readiness_probe_waits_for_the_certificate_operation_before_reopening() {
    let h = Harness::new(false).await;
    {
        let guard = h.server.preparation.import_work.lock().await;
        h.server.preparation.set_imports(false);
        let refresh = h.server.preparation.refresh(&h.server);
        tokio::pin!(refresh);
        let waiting =
            poll_fn(|context| Poll::Ready(matches!(refresh.as_mut().poll(context), Poll::Pending)))
                .await;
        assert!(waiting);
        assert!(!h.server.preparation.ready());
        drop(guard);
        refresh.await;
        assert!(h.server.preparation.ready());
    }
    h.close().await;
}
