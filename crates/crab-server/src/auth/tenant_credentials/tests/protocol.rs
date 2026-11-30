use super::fixture::Fixture;
use crate::auth::{PersonalCredential, tenant_credentials::admission};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn actual_oidc_and_owned_pat_and_s3_records_earn_explicit_redacted_native_approvals() {
    let f = Fixture::new().await;
    let base = f.h.json("/api/session", &f.parent).await;
    let (token, secret) = f.pat(&f.parent).await;
    let (key, access) = f.s3(&f.parent).await;
    let token_principal = f.principal(&secret).await;
    let (_, key_principal) = f.auth().s3_credential(&access).await.unwrap().unwrap();
    for principal in [&token_principal, &key_principal] {
        assert!(
            admission::current(f.auth(), f.tenant.tenant, principal)
                .await
                .unwrap()
                .is_none()
        );
    }
    let before = f.exchanges();
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    assert_eq!(f.exchanges(), before + 1);
    for (credential, principal) in [(token, &token_principal), (key, &key_principal)] {
        let input = f.input(credential);
        let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
        let before = f.exchanges();
        let response =
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                input.clone(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["state"], "recorded");
        let native = f.native_result(request).await.unwrap();
        assert_eq!(
            body["authorization"],
            serde_json::to_value(&native).unwrap()
        );
        assert_eq!(
            (native.account, native.credential, native.ceiling),
            (f.tenant.alice, credential, crate::RepositoryAccess::Write)
        );
        assert!(native.expires_at > Fixture::now() + crate::auth::SESSION_LIFETIME.as_secs());
        let reference = admission::current(f.auth(), f.tenant.tenant, principal)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (reference.authorization, reference.repository_ceiling),
            (native.id, Some(crate::RepositoryAccess::Write))
        );
        assert_eq!(
            reference.organization_read,
            matches!(credential, PersonalCredential::PersonalToken { .. })
        );
        assert!(
            admission::check(f.auth(), f.tenant.tenant, principal, &reference)
                .await
                .unwrap()
        );
        assert_eq!(
            f.h.write(
                Method::POST,
                &format!("{}/requests", f.root()),
                &f.parent,
                input
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(f.native_result(request).await.unwrap(), native);
        assert_eq!(f.exchanges(), before);
        for private in [
            "parent",
            "binding",
            "authority",
            "proof",
            "identity",
            "secret_access_key",
            "application",
        ] {
            assert!(body["authorization"].get(private).is_none());
        }
        assert!(!body.to_string().contains(&secret));
    }
    let page =
        f.h.json(&format!("{}/authorizations", f.root()), &f.parent)
            .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert!(page["next"].is_null());
    assert_eq!(f.h.json("/api/session", &f.parent).await, base);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_parent_or_account_cannot_borrow_sso_or_another_accounts_record() {
    let f = Fixture::new().await;
    let (credential, _) = f.pat(&f.parent).await;
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let other = f.h.login().await;
    let input = f.input(credential);
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    let before = f.exchanges();
    let response =
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &other,
            input.clone(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(f.facts(&other, request).await, json!({"state":"not_found"}));
    assert_eq!(f.exchanges(), before);
    let bob = f.h.login_identity("bob-id", "Bob").await;
    // Bob's actual login exchanges a code. The refusal below must not perform
    // any additional provider exchange or borrow Alice's credential.
    assert_eq!(f.exchanges(), before + 1);
    let before = f.exchanges();
    let response =
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &bob,
            input.clone(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.facts(&bob, request).await, json!({"state":"not_found"}));
    assert!(f.native_result(request).await.is_none());
    assert_eq!(f.exchanges(), before);
    f.sso(&other, f.tenant.binding, "alice-id").await;
    assert_eq!(
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &other,
            input
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(f.native_result(request).await.is_some());
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn self_revoke_and_history_use_own_account_facts_without_importing_an_old_parent_authority() {
    let f = Fixture::new().await;
    let (credential, secret) = f.pat(&f.parent).await;
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let input = f.input(credential);
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    assert_eq!(
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &f.parent,
            input
        )
        .await
        .status(),
        StatusCode::OK
    );
    let facts = f.facts(&f.parent, request).await;
    let authorization = f.native_result(request).await.unwrap().id;
    let current = f.h.login().await;
    assert_eq!(f.facts(&current, request).await, facts);
    let bob = f.h.login_identity("bob-id", "Bob").await;
    let bob_binding =
        f.h.bind_tenant_identity(f.tenant.connection, f.tenant.alice, f.tenant.bob, "bob-id")
            .await;
    f.sso(&bob, bob_binding, "bob-id").await;
    let (bob_credential, _) = f.pat(&bob).await;
    let bob_input = f.input(bob_credential);
    let bob_request = bob_input["request_id"].clone();
    let response =
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &bob,
            bob_input,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bob_result: Value = response.json().await.unwrap();
    let bob_authorization = bob_result["authorization"]["id"].as_str().unwrap();
    let forbidden_admin = f.h.write(Method::POST,
        &format!("{}/authorizations/{bob_authorization}/revoke", f.root()), &f.parent,
        json!({"request_id":bob_request,"revocation_revision":1,"reason":"Public self endpoint must not expose native administrator removal"})).await;
    assert_eq!(forbidden_admin.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        f.h.json(
            &format!("{}/requests/{}", f.root(), bob_request.as_str().unwrap()),
            &bob
        )
        .await,
        bob_result
    );
    let path = format!("{}/authorizations/{authorization}/revoke", f.root());
    let reason = "🦀".repeat(512);
    let body = json!({"request_id":request,"revocation_revision":1,"reason":reason});
    assert_eq!(
        f.h.write(Method::POST, &path, &bob, body.clone())
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let before = f.exchanges();
    let response = f.h.write(Method::POST, &path, &current, body.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let revoked: Value = response.json().await.unwrap();
    assert_eq!(
        revoked,
        json!({"authorization":authorization,"revocation_revision":2,"revoked":true})
    );
    assert_eq!(
        f.h.write(Method::POST, &path, &current, body)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.facts(&current, request).await["authorization"]["revoked"],
        true
    );
    let principal = f.principal(&secret).await;
    assert!(
        admission::current(f.auth(), f.tenant.tenant, &principal)
            .await
            .unwrap()
            .is_none()
    );
    // Approval removal does not delete or alter the underlying personal token.
    assert!(
        f.auth()
            .verify_personal_token(&secret)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(f.exchanges(), before);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_endpoints_require_csrf_strict_identity_free_bodies_and_explicit_lifetime_ceilings()
 {
    let f = Fixture::new().await;
    let (credential, _) = f.pat(&f.parent).await;
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let input = f.input(credential);
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    let path = format!("{}/requests", f.root());
    let response =
        f.h.http
            .post(format!("{}{path}", f.h.origin))
            .header(header::COOKIE, &f.parent)
            .header(header::ORIGIN, &f.h.origin)
            .json(&input)
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for field in ["actor", "account", "sso", "parent"] {
        let mut body = input.clone();
        body[field] = json!(f.tenant.alice);
        assert_eq!(
            f.h.write(Method::POST, &path, &f.parent, body)
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    for (field, value) in [
        ("ceiling", json!("admin")),
        ("expires_at", json!(Fixture::now() + 91 * 86400)),
    ] {
        let mut body = input.clone();
        body[field] = value;
        assert!(
            f.h.write(Method::POST, &path, &f.parent, body)
                .await
                .status()
                .is_client_error()
        );
    }
    assert!(f.native_result(request).await.is_none());
    assert_eq!(
        f.facts(&f.parent, request).await,
        json!({"state":"not_found"})
    );
    f.h.close().await;
}
