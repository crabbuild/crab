use super::fixture::Fixture;
use crate::{
    auth::{PersonalCredential, Principal},
    tests::http::{Harness, management, organizations::bootstrap},
};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

async fn bind(f: &Fixture, organization: Uuid) {
    let (status, body) = management::request(
        &f.h.server,
        "POST",
        &format!(
            "/internal/tenants/{}/organizations/{organization}",
            f.tenant.tenant
        ),
        json!({"actor":f.tenant.alice}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
async fn approve(f: &Fixture, credential: PersonalCredential, ceiling: &str) -> Value {
    let mut input = f.input(credential);
    input["ceiling"] = json!(ceiling);
    let response =
        f.h.write(
            Method::POST,
            &format!("{}/requests", f.root()),
            &f.parent,
            input,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["state"], "recorded");
    body["authorization"].clone()
}
async fn github(f: &Fixture, token: &str, path: &str) -> Value {
    let response =
        f.h.http
            .get(format!("{}/api/v3{path}", f.h.origin))
            .header(header::AUTHORIZATION, format!("token {token}"))
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}
async fn graphql_organization(f: &Fixture, token: &str, handle: &str) -> Value {
    let response=f.h.http.post(format!("{}/api/graphql",f.h.origin))
        .header(header::AUTHORIZATION,format!("token {token}"))
        .json(&json!({"query":"query($login:String!){organization(login:$login){login repositories(first:10){totalCount}}}","variables":{"login":handle}}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn read_org_only_pat_needs_tenant_approval_without_borrowing_a_repository_ceiling() {
    let f = Fixture::new().await;
    let (bound, _, _) = bootstrap(&f.h).await;
    let (unbound, _, _) = bootstrap(&f.h).await;
    let handle =
        f.h.json(&format!("/api/organizations/{bound}"), &f.parent)
            .await["organization"]["handle"]
            .as_str()
            .unwrap()
            .to_owned();
    let unbound_handle =
        f.h.json(&format!("/api/organizations/{unbound}"), &f.parent)
            .await["organization"]["handle"]
            .as_str()
            .unwrap()
            .to_owned();
    // These addresses must select distinct native Organizations; a shared
    // handle would query the first Directory claim instead of the other Tenant.
    assert_ne!(handle, unbound_handle);
    bind(&f, bound).await;
    let response =
        f.h.write(
            Method::POST,
            "/api/personal-access-tokens",
            &f.parent,
            json!({"name":"Organization reads only","scopes":["read:org"],"expires_in_days":90}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: Value = response.json().await.unwrap();
    let token = created["token"].as_str().unwrap();
    let credential = PersonalCredential::PersonalToken {
        id: serde_json::from_value(created["id"].clone()).unwrap(),
    };
    let before = github(&f, token, "/user/orgs").await;
    assert_eq!(before.as_array().unwrap().len(), 1);
    assert_eq!(before[0]["login"], unbound_handle);
    let hidden = graphql_organization(&f, token, &handle).await;
    assert!(hidden["data"]["organization"].is_null(), "{hidden}");
    assert_eq!(hidden["errors"][0]["type"], "NOT_FOUND");

    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    let approval = approve(&f, credential, "read").await;
    let principal = f.principal(token).await;
    let selected =
        crate::auth::tenant_credentials::admission::current(f.auth(), f.tenant.tenant, &principal)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(selected.repository_ceiling, None);
    assert!(selected.organization_read);
    let visible = github(&f, token, "/user/orgs").await;
    assert_eq!(visible.as_array().unwrap().len(), 2);
    let direct = graphql_organization(&f, token, &handle).await;
    assert!(direct.get("errors").is_none(), "{direct}");
    assert_eq!(direct["data"]["organization"]["login"], handle);
    assert_eq!(
        direct["data"]["organization"]["repositories"]["totalCount"],
        0
    );

    // Approval in one customer does not qualify a second customer's scope.
    // This customer has SSO policy but no personal-family policy at all.
    let other = f.h.configure_tenant_sso().await;
    let (status, body) = management::request(
        &f.h.server,
        "POST",
        &format!("/internal/tenants/{}/organizations/{unbound}", other.tenant),
        json!({"actor": other.alice}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let own = github(&f, token, "/user/orgs").await;
    assert_eq!(own.as_array().unwrap().len(), 1);
    assert_eq!(own[0]["login"], handle);
    let other_hidden = graphql_organization(&f, token, &unbound_handle).await;
    assert!(
        other_hidden["data"]["organization"].is_null(),
        "{other_hidden}"
    );
    assert_eq!(other_hidden["errors"][0]["type"], "NOT_FOUND");

    let response=f.h.write(Method::POST,
        &format!("{}/authorizations/{}/revoke",f.root(),approval["id"].as_str().unwrap()),
        &f.parent,json!({"request_id":approval["request"],"revocation_revision":approval["revocation_revision"],"reason":"Remove this customer's organization-read approval"})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let hidden = github(&f, token, "/user/orgs").await;
    assert_eq!(hidden, json!([]));
    let hidden = graphql_organization(&f, token, &handle).await;
    assert!(hidden["data"]["organization"].is_null(), "{hidden}");
    assert_eq!(hidden["errors"][0]["type"], "NOT_FOUND");
    assert_eq!(
        f.h.json(&format!("/api/organizations/{bound}"), &f.parent)
            .await["role"],
        "owner"
    );
    f.h.close().await;
}

// This is the exact in-process credential delegation used by GitHub Native.
// Clones model sibling reads of one request, retaining its selected approval.
async fn delegated(h: &Harness, principal: &Principal, path: &str) -> (StatusCode, Value) {
    let origin: axum::http::Uri = h.origin.parse().unwrap();
    let mut request = Request::builder()
        .uri(path)
        .header(header::HOST, origin.authority().unwrap().as_str())
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(crate::github::Delegated(principal.clone()));
    let response = crate::server::http::router(Arc::clone(&h.server))
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn organization_and_team_request_views_keep_exact_approval_pins_and_never_treat_s3_as_read_org()
 {
    let f = Fixture::new().await;
    let (organization, _, bob) = bootstrap(&f.h).await;
    let root = format!("/api/organizations/{organization}");
    f.h.write(
        Method::PUT,
        &format!("{root}/invitations/{bob}"),
        &f.parent,
        json!({"version":0,"role":"member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    *f.h.provider.mode.lock().await = "member".into();
    let bob_cookie = f.h.login().await;
    *f.h.provider.mode.lock().await = String::new();
    f.h.write(
        Method::POST,
        &format!("{root}/invitation"),
        &bob_cookie,
        json!({"version":1,"accept":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let parent = Uuid::now_v7();
    let child = Uuid::now_v7();
    for (id, cookie, name) in [
        (parent, f.parent.as_str(), "Receiving team"),
        (child, bob_cookie.as_str(), "Requesting team"),
    ] {
        f.h.write(Method::POST,&format!("{root}/teams/commands"),cookie,json!({"request_id":id,"command":{"kind":"create","name":name,"description":"","visibility":"closed"}})).await.error_for_status().unwrap();
    }
    let request = Uuid::now_v7();
    f.h.write(Method::POST,&format!("{root}/teams/commands"),&bob_cookie,json!({"request_id":request,"command":{"kind":"propose_hierarchy","team":child,"parent":parent,"version":1,"side":"child"}})).await.error_for_status().unwrap();
    bind(&f, organization).await;
    let (credential, secret) = f.pat(&f.parent).await;
    let (key, access) = f.s3(&f.parent).await;
    let unapproved = f.principal(&secret).await;
    assert_eq!(
        delegated(&f.h, &unapproved, &root).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        delegated(&f.h, &unapproved, "/api/notifications/team-requests")
            .await
            .1["items"],
        json!([])
    );
    f.sso(&f.parent, f.tenant.binding, "alice-id").await;
    approve(&f, credential, "read").await;
    approve(&f, key, "read").await;
    assert_eq!(
        delegated(&f.h, &unapproved, &root).await.0,
        StatusCode::NOT_FOUND
    );
    let selected = f.principal(&secret).await;
    assert_eq!(delegated(&f.h, &selected, &root).await.0, StatusCode::OK);
    let inbox = delegated(&f.h, &selected, "/api/notifications/team-requests").await;
    assert_eq!(inbox.0, StatusCode::OK);
    assert_eq!(inbox.1["items"].as_array().unwrap().len(), 1);
    assert_eq!(inbox.1["items"][0]["request"]["id"], json!(request));
    let (_, s3) = f.auth().s3_credential(&access).await.unwrap().unwrap();
    assert_eq!(delegated(&f.h, &s3, &root).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        delegated(&f.h, &s3, "/api/notifications/team-requests")
            .await
            .1["items"],
        json!([])
    );

    let response = f.h.write(Method::POST, "/api/personal-access-tokens", &f.parent,
        json!({"name":"Repository scope is not organization scope", "scopes":["repo"], "expires_in_days":90})).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let repository_only: Value = response.json().await.unwrap();
    let repository_token = repository_only["token"].as_str().unwrap();
    let repository_credential = PersonalCredential::PersonalToken {
        id: serde_json::from_value(repository_only["id"].clone()).unwrap(),
    };
    approve(&f, repository_credential, "read").await;
    let repository_principal = f.principal(repository_token).await;
    assert_eq!(
        delegated(&f.h, &repository_principal, &root).await.0,
        StatusCode::NOT_FOUND
    );
    let handle = f.h.json(&root, &f.parent).await["organization"]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let hidden = graphql_organization(&f, repository_token, &handle).await;
    assert_eq!(hidden["errors"][0]["type"], "NOT_FOUND");

    // A newer approval is current for a fresh request only. Sibling work must
    // reject the captured predecessor rather than reselecting that successor.
    approve(&f, credential, "read").await;
    assert_eq!(
        delegated(&f.h, &selected.clone(), &root).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        delegated(&f.h, &selected, "/api/notifications/team-requests")
            .await
            .1["items"],
        json!([])
    );
    let fresh = f.principal(&secret).await;
    assert_eq!(delegated(&f.h, &fresh, &root).await.0, StatusCode::OK);
    assert_eq!(
        delegated(&f.h, &fresh, "/api/notifications/team-requests")
            .await
            .1["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    f.h.close().await;
}
