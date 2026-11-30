use super::fixture::Fixture;
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::json;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn own_binding_callback_parent_and_request_scope_do_not_borrow_another_accounts_authority() {
    let f = Fixture::new().await;
    let bob_binding = f.bind(f.bob, "bob-id").await;
    let bob = f.h.login_identity("bob-id", "Bob").await;
    let same_request = Uuid::now_v7();
    let start_path = format!("{}/requests", f.root());
    let exchanges = f.provider_requests().0;
    let foreign =
        f.h.write(
            Method::POST,
            &start_path,
            &bob,
            json!({"request_id":same_request,"binding":f.binding}),
        )
        .await;
    assert_eq!(foreign.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.provider_requests().0, exchanges);
    let flow = f.start(&f.parent, f.binding, same_request).await;
    let callback = f.callback_url(&flow).await;
    let before_wrong_parent = f.provider_requests().0;
    let refused = f.callback(&bob, &flow, &callback, "alice-id").await;
    assert!(refused.status().is_client_error() || refused.status() == StatusCode::SEE_OTHER);
    assert_eq!(f.provider_requests().0, before_wrong_parent);
    assert_eq!(
        f.status(&f.parent, same_request).await["state"],
        "awaiting_provider"
    );
    let other_alice = f.h.login().await;
    assert_ne!(other_alice, f.parent);
    let other_parent = f.parent(&other_alice).await;
    assert_eq!(other_parent.account, f.alice);
    assert_ne!(other_parent.key, f.parent(&f.parent).await.key);
    let before_same_account = f.provider_requests().0;
    let refused = f.callback(&other_alice, &flow, &callback, "alice-id").await;
    assert!(refused.status().is_client_error() || refused.status() == StatusCode::SEE_OTHER);
    assert_eq!(f.provider_requests().0, before_same_account);
    assert_eq!(
        f.status(&f.parent, same_request).await["state"],
        "awaiting_provider"
    );
    let accepted = f.callback(&f.parent, &flow, &callback, "alice-id").await;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
    let alice_result = f.status(&f.parent, same_request).await;
    assert_eq!(alice_result["state"], "recorded");
    assert_eq!(
        f.status(&bob, same_request).await,
        json!({"state":"not_found"})
    );
    let bob_flow = f.start(&bob, bob_binding, same_request).await;
    let response = f.finish(&bob, &bob_flow, "bob-id").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let bob_result = f.status(&bob, same_request).await;
    assert_eq!(bob_result["state"], "recorded");
    assert_ne!(bob_result["authorization"], alice_result["authorization"]);
    assert_eq!(f.status(&f.parent, same_request).await, alice_result);
    let bob_ref = f.current(&bob).await.unwrap();
    let alice_ref = f.current(&f.parent).await.unwrap();
    assert!(f.checked(&bob, &bob_ref).await);
    assert!(f.checked(&f.parent, &alice_ref).await);
    // Alice is a native Tenant administrator, but this public endpoint permits
    // only her own request. Private administrative revocation cannot leak here.
    let cross_account = f.h.write(Method::POST,
        &format!("{}/authorizations/{}/revoke", f.root(), bob_ref.authorization), &f.parent,
        json!({"request_id":same_request,"revocation_revision":1,"reason":"Must not remove another account through the self endpoint"})).await;
    assert_eq!(cross_account.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.status(&bob, same_request).await, bob_result);
    assert_eq!(f.status(&f.parent, same_request).await, alice_result);
    assert!(f.checked(&bob, &bob_ref).await);
    assert!(f.checked(&f.parent, &alice_ref).await);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_signed_tenant_subject_cannot_create_a_binding_or_replace_the_platform_session()
{
    let f = Fixture::new().await;
    let before = f.h.json("/api/session", &f.parent).await;
    let revision = f.directory_revision().await;
    let flow = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    let exchanges = f.provider_requests().0;
    let response = f.finish(&f.parent, &flow, "unbound-subject").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.to_str().unwrap().starts_with("crab_session="))
    );
    assert_eq!(f.provider_requests().0, exchanges + 1);
    assert_eq!(
        f.status(&f.parent, flow.request).await,
        json!({"state":"failed"})
    );
    assert!(f.native_result(f.alice, flow.request).await.is_none());
    assert!(f.current(&f.parent).await.is_none());
    assert_eq!(f.directory_revision().await, revision);
    assert_eq!(f.h.json("/api/session", &f.parent).await, before);
    let response =
        f.h.http
            .get(format!("{}{}/connections", f.h.origin, f.root()))
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopped_tenant_runtime_refuses_a_captured_callback_before_code_exchange() {
    let f = Fixture::new().await;
    let flow = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    let callback = f.callback_url(&flow).await;
    f.disable().await;
    let before = f.provider_requests();
    let response = f.callback(&f.parent, &flow, &callback, "alice-id").await;
    assert!(response.status().is_client_error() || response.status() == StatusCode::SEE_OTHER);
    assert_eq!(f.provider_requests(), before);
    assert!(f.native_result(f.alice, flow.request).await.is_none());
    assert!(f.current(&f.parent).await.is_none());
    // No public choice may claim the stopped runtime is still usable.
    let choices =
        f.h.json(&format!("{}/connections", f.root()), &f.parent)
            .await;
    assert_eq!(choices["items"], json!([]));
    f.h.close().await;
}
