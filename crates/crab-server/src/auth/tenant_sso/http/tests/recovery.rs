use super::fixture::Fixture;
use crate::tests::http::management;
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn accepted_proof_recovers_before_or_after_native_commit_without_code_reexchange_or_parent_adoption()
 {
    for fault in [1, 2] {
        let f = Fixture::new().await;
        let flow = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
        f.h.server
            .auth
            .as_ref()
            .unwrap()
            .tenant_sso_commit_fault
            .store(fault, Ordering::SeqCst);
        let before = f.provider_requests().0;
        let response = f.finish(&f.parent, &flow, "alice-id").await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(f.provider_requests().0, before + 1);
        let captured = f.native_result(f.alice, flow.request).await;
        assert_eq!(captured.is_some(), fault == 2);
        let pending = f.status(&f.parent, flow.request).await;
        assert_eq!(
            pending["state"],
            if fault == 1 { "committing" } else { "recorded" }
        );
        let other_parent = f.h.login().await;
        let exchanges = f.provider_requests().0;
        assert_eq!(f.status(&other_parent, flow.request).await, pending);
        let path = format!("{}/requests/{}", f.root(), flow.request);
        let refused =
            f.h.write(Method::POST, &path, &other_parent, Value::Null)
                .await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(f.provider_requests().0, exchanges);
        assert_eq!(f.native_result(f.alice, flow.request).await, captured);
        let finished = f.h.write(Method::POST, &path, &f.parent, Value::Null).await;
        assert_eq!(finished.status(), StatusCode::OK);
        let result: Value = finished.json().await.unwrap();
        assert_eq!(result["state"], "recorded");
        assert_eq!(
            (
                result["revision"].clone(),
                result["revocation_revision"].clone()
            ),
            (json!(1), json!(1))
        );
        assert_eq!(f.provider_requests().0, exchanges);
        let native = f.native_result(f.alice, flow.request).await.unwrap();
        if let Some(captured) = captured {
            assert_eq!(native, captured);
        }
        assert_eq!(result["authorization"], json!(native.id));
        let reference = f.current(&f.parent).await.unwrap();
        assert!(f.checked(&f.parent, &reference).await);
        assert!(f.current(&other_parent).await.is_none());
        let repeat = f.h.write(Method::POST, &path, &f.parent, Value::Null).await;
        assert_eq!(repeat.status(), StatusCode::OK);
        assert_eq!(repeat.json::<Value>().await.unwrap(), result);
        assert_eq!(f.provider_requests().0, exchanges);
        f.h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_then_reapproved_binding_cannot_rebase_an_already_accepted_committing_intent() {
    let f = Fixture::new().await;
    let flow = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    f.h.server
        .auth
        .as_ref()
        .unwrap()
        .tenant_sso_commit_fault
        .store(1, Ordering::SeqCst);
    let response = f.finish(&f.parent, &flow, "alice-id").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        f.status(&f.parent, flow.request).await["state"],
        "committing"
    );
    let before = f.provider_requests();
    let mut change = json!({"actor":f.alice,"connection_version":1,"account":f.alice,
        "identity":{"connection":f.connection,"identity":{"issuer":f.h.provider.issuer,"subject":"alice-id"}},
        "expected_version":1,"active":false,"reason":"Explicitly retire the accepted identity proof"});
    for (version, active) in [(1, false), (2, true)] {
        change["expected_version"] = json!(version);
        change["active"] = json!(active);
        let (status, _) = management::request(
            &f.h.server,
            "POST",
            "/internal/directory/identity-bindings",
            change.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let refused =
            f.h.write(
                Method::POST,
                &format!("{}/requests/{}", f.root(), flow.request),
                &f.parent,
                Value::Null,
            )
            .await;
        assert!(matches!(
            refused.status(),
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT
        ));
        assert!(f.native_result(f.alice, flow.request).await.is_none());
        assert_eq!(f.provider_requests(), before);
    }
    assert_eq!(
        f.status(&f.parent, flow.request).await["state"],
        "committing"
    );
    assert!(f.current(&f.parent).await.is_none());
    f.h.close().await;
}
