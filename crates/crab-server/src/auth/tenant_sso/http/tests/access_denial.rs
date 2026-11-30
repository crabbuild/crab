use super::fixture::Fixture;
use crate::{
    cells::{Address, tenant},
    tests::http::management,
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn tenant_stop_and_inactive_membership_are_explicit_denials_without_provider_or_issuance_effects()
 {
    for deactivate_member in [false, true] {
        let f = Fixture::new().await;
        let inspector = if deactivate_member {
            let (status, _) = management::request(
                &f.h.server,
                "PUT",
                &format!("/internal/tenants/{}/accounts/{}", f.tenant, f.bob),
                json!({"actor":f.alice,"expected_version":1,"active":true,"administrator":true}),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (status, _) = management::request(
                &f.h.server,
                "PUT",
                &format!("/internal/tenants/{}/accounts/{}", f.tenant, f.alice),
                json!({"actor":f.bob,"expected_version":1,"active":false,"administrator":false}),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            f.bob
        } else {
            let (status, current) = management::request(
                &f.h.server,
                "GET",
                &format!("/internal/tenants/{}?actor={}", f.tenant, f.alice),
                Value::Null,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (status, _) = management::request(&f.h.server, "PUT", &format!("/internal/tenants/{}/availability", f.tenant),
                json!({"actor":f.alice,"expected_revision":current["revision"],"enabled":false,"reason":"Explicitly stop this Tenant"})).await;
            assert_eq!(status, StatusCode::OK);
            f.alice
        };
        let cells = f.h.server.cells().unwrap();
        let before = cells
            .query::<tenant::Get>(
                Address::Tenant(f.tenant),
                None,
                tenant::Caller { actor: inspector },
            )
            .await
            .unwrap()
            .output;
        let requests = f.provider_requests();
        let request = Uuid::now_v7();
        let choices =
            f.h.http
                .get(format!("{}{}/connections", f.h.origin, f.root()))
                .header(axum::http::header::COOKIE, &f.parent)
                .send()
                .await
                .unwrap();
        assert_eq!(choices.status(), StatusCode::FORBIDDEN);
        let denied: Value = choices.json().await.unwrap();
        assert_eq!(denied["error"]["code"], "tenant_access_denied");
        assert_eq!(
            denied["error"]["message"],
            "This account cannot access this tenant."
        );
        let begin =
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                json!({"request_id":request,"binding":f.binding}),
            )
            .await;
        assert_eq!(begin.status(), StatusCode::FORBIDDEN);
        let denied: Value = begin.json().await.unwrap();
        assert_eq!(denied["error"]["code"], "tenant_access_denied");
        assert_eq!(
            f.h.json(&format!("{}/session", f.root()), &f.parent).await,
            json!({"authorization":null})
        );
        assert_eq!(f.provider_requests(), requests);
        assert!(f.native_result(f.alice, request).await.is_none());
        assert_eq!(
            f.status(&f.parent, request).await,
            json!({"state":"not_found"})
        );
        assert_eq!(
            cells
                .query::<tenant::Get>(
                    Address::Tenant(f.tenant),
                    None,
                    tenant::Caller { actor: inspector }
                )
                .await
                .unwrap()
                .output,
            before
        );
        assert_eq!(
            f.h.json("/api/session", &f.parent).await["authenticated"],
            true
        );
        f.h.close().await;
    }
}
