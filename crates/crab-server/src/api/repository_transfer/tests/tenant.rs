use super::*;
use crate::{
    catalog::{MembershipActor, OrganizationAccess},
    tests::http::management::request,
};

async fn bind(h: &Harness, organization: Uuid) -> (Uuid, Uuid, Uuid) {
    let tenant = Uuid::now_v7();
    let catalog = h.server.catalog().unwrap();
    let current = catalog.membership("team", "private").await.unwrap();
    catalog
        .set_organization_access(
            "team",
            "private",
            current.repository_id,
            current.revision,
            OrganizationAccess {
                id: organization,
                teams: vec![],
            },
            MembershipActor {
                issuer: h.provider.issuer.clone(),
                subject: "test-operator".into(),
            },
        )
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let (status, created) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{tenant}"),
        json!({
            "owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Transfer tenant",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let alice = h.account_id("alice-id").await;
    let bob = h.account_id("bob-id").await;
    let (status, value) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{tenant}/organizations/{organization}"),
        json!({"actor":alice}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (status, value) = request(
        &h.server,
        "PUT",
        &format!("/internal/tenants/{tenant}/accounts/{bob}"),
        json!({
            "actor":alice,"expected_version":0,"active":true,"administrator":false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    (tenant, alice, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deactivated_recipient_cannot_discover_or_accept_a_pending_personal_transfer() {
    let (h, repository) = fixture().await;
    let alice_cookie = h.login().await;
    let bob_cookie = member(&h).await;
    let (organization, _, _) = organizations::bootstrap(&h).await;
    let (tenant, alice, bob) = bind(&h, organization).await;
    let (path, _) = propose(
        &h,
        &alice_cookie,
        repository,
        json!({"kind":"account","handle":"bob"}),
        "transferred",
    )
    .await;
    assert_eq!(
        h.json(INCOMING, &bob_cookie).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(h.json(UNREAD, &bob_cookie).await["pending_transfers"], true);
    let catalog = h.server.catalog().unwrap();
    let before = catalog.load().await.unwrap().0;
    let (status, value) = request(
        &h.server,
        "PUT",
        &format!("/internal/tenants/{tenant}/accounts/{bob}"),
        json!({
            "actor":alice,"expected_version":1,"active":false,"administrator":false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let hidden = h.json(INCOMING, &bob_cookie).await;
    assert_eq!(hidden["items"], json!([]));
    assert!(hidden["next"].is_null());
    assert_ne!(h.json(UNREAD, &bob_cookie).await["pending_transfers"], true);
    assert_eq!(
        get(&h, &path, &bob_cookie).await.status(),
        StatusCode::NOT_FOUND
    );
    let accepted = h
        .write(
            Method::PUT,
            &path,
            &bob_cookie,
            json!({"decision":"accept"}),
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::NOT_FOUND);
    assert_eq!(catalog.load().await.unwrap().0, before);
    assert_eq!(h.json(&path, &alice_cookie).await["state"], "pending");
    let (status, value) = request(
        &h.server,
        "PUT",
        &format!("/internal/tenants/{tenant}/accounts/{bob}"),
        json!({"actor":alice,"expected_version":2,"active":true,"administrator":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (status, value) = request(
        &h.server,
        "PUT",
        &format!("/internal/tenants/{tenant}/accounts/{alice}"),
        json!({"actor":bob,"expected_version":1,"active":false,"administrator":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        get(&h, &path, &alice_cookie).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.json(&path, &bob_cookie).await["state"], "pending");
    assert_eq!(catalog.load().await.unwrap().0, before);
    h.close().await;
}
