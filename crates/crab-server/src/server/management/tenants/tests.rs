use super::*;
use axum::{body::Body, extract::Request, http::StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn request(
    server: &Arc<Server>,
    method: &str,
    path: &str,
    input: Value,
) -> (StatusCode, Value) {
    let response = crate::server::management::router(Arc::clone(server), Router::new())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn private_tenant_bootstrap_and_membership_changes_have_visible_native_results() {
    let server = crate::tests::server::fixture().await;
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let input =
        json!({"owner":{"issuer":"urn:crab:local","subject":"operator"},"name":"Private team"});
    let (status, created) = request(&server, "POST", &root, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor = created["administrator"].as_str().unwrap();
    let (status, read) = request(
        &server,
        "GET",
        &format!("{root}?actor={actor}"),
        Value::Null,
    )
    .await;
    assert_eq!((status, read), (StatusCode::OK, created["tenant"].clone()));
    let (_, repeated) = request(&server, "POST", &root, input).await;
    assert_eq!(repeated, created);
    let (status, invalid) = request(
        &server,
        "PUT",
        &format!("{root}/accounts/{actor}"),
        json!({"actor":actor,"expected_version":1,"active":false,"administrator":true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    let (status, audit) = request(
        &server,
        "GET",
        &format!("{root}/audit?actor={actor}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        (status, audit["items"].as_array().unwrap().len()),
        (StatusCode::OK, 1)
    );
    let (status, _) = request(
        &server,
        "GET",
        &format!("{root}?actor={}", Uuid::now_v7()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn binding_requires_both_authorities_and_cannot_move_an_organization() {
    let server = crate::tests::server::fixture().await;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let organization = Uuid::now_v7();
    let mut administrators = Vec::new();
    for (id, subject) in [(first, "first"), (second, "second")] {
        let (status, created) = request(
            &server,
            "POST",
            &format!("/internal/tenants/{id}"),
            json!({"owner":{"issuer":"urn:crab:local","subject":subject},"name":"Private tenant"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        administrators.push(created["administrator"].as_str().unwrap().to_owned());
    }
    let (alice, bob) = (&administrators[0], &administrators[1]);
    let (status, created) = request(
        &server,
        "POST",
        &format!("/internal/organizations/{organization}"),
        json!({"owner":{"issuer":"urn:crab:local","subject":"first"},"name":"Bound organization"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let first_path = format!("/internal/tenants/{first}/organizations/{organization}");
    let second_path = format!("/internal/tenants/{second}/organizations/{organization}");
    for path in [&first_path, &second_path] {
        let (status, denied) = request(&server, "POST", path, json!({"actor":bob})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    }
    let (status, bound) = request(&server, "POST", &first_path, json!({"actor":alice})).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    let (_, repeated) = request(&server, "POST", &first_path, json!({"actor":alice})).await;
    assert_eq!(repeated, bound);
    let (status, read) = request(
        &server,
        "GET",
        &format!("{first_path}?actor={alice}"),
        Value::Null,
    )
    .await;
    assert_eq!((status, read), (StatusCode::OK, bound));
    let (status, changed) = request(
        &server,
        "PUT",
        &format!("/internal/tenants/{second}/accounts/{alice}"),
        json!({"actor":bob,"expected_version":0,"active":true,"administrator":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let (status, conflict) = request(&server, "POST", &second_path, json!({"actor":alice})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    let (status, _) = request(
        &server,
        "GET",
        &format!("{second_path}?actor={alice}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_a_bound_tenant_hides_organization_access_until_recovery() {
    let h = crate::tests::http::Harness::new(false).await;
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let cookie = h.login().await;
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let (status, created) = request(
        &h.server,
        "POST",
        &root,
        json!({
            "owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Team"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["administrator"], json!(actor));
    assert_eq!(
        request(
            &h.server,
            "POST",
            &format!("{root}/organizations/{organization}"),
            json!({"actor":actor})
        )
        .await
        .0,
        StatusCode::OK
    );
    let url = format!("{}/api/organizations/{organization}", h.origin);
    let visible = || h.http.get(&url).header("cookie", &cookie).send();
    assert_eq!(visible().await.unwrap().status(), StatusCode::OK);
    let mut revision = created["tenant"]["revision"].clone();
    for (enabled, expected) in [(false, StatusCode::NOT_FOUND), (true, StatusCode::OK)] {
        let (status,tenant)=request(&h.server,"PUT",&format!("{root}/availability"),
            json!({"actor":actor,"enabled":enabled,"expected_revision":revision,"reason":"maintenance"})).await;
        assert_eq!(status, StatusCode::OK);
        revision = tenant["revision"].clone();
        assert_eq!(visible().await.unwrap().status(), expected);
        let deleted = h
            .http
            .get(format!("{url}/deleted-repositories"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), expected);
        assert_eq!(
            h.json("/api/organizations", &cookie).await["items"]
                .as_array()
                .unwrap()
                .len(),
            usize::from(enabled)
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_admission_observes_approval_and_revocation_of_issued_credentials() {
    use crate::tests::{
        http::{Harness, organizations},
        s3,
    };
    use axum::http::{HeaderMap, header};
    let h = Harness::with_ci_key("tenant-approvals").await;
    let (organization, actor, _) = organizations::bootstrap(&h).await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let issuance:Value=h.write(reqwest::Method::POST,"/api/personal-access-tokens",&cookie,json!({
        "name":"Team read","scopes":["repo"],"expires_in_days":7,"request_id":Uuid::now_v7(),
        "expected_sign_in_id":session["sign_in_id"]
    })).await.error_for_status().unwrap().json().await.unwrap();
    h.drain_account_audit().await;
    let issued = &issuance["credential"];
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {}", issued["token"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let auth = h.server.auth.as_ref().unwrap();
    let pat = auth.api_principal(&headers).await.unwrap();
    let key = s3::create_key(&h, &cookie, "read").await;
    h.drain_account_audit().await;
    let (_, s3) = auth.s3_credential(&key.id).await.unwrap().unwrap();
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let (status, created) = request(
        &h.server,
        "POST",
        &root,
        json!({
            "owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Team"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        request(
            &h.server,
            "POST",
            &format!("{root}/organizations/{organization}"),
            json!({"actor":actor})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut revision = created["tenant"]["revision"].clone();
    for (current, other, credential) in [
        (&pat, &s3, json!({"kind":"pat","id":issued["id"]})),
        (&s3, &pat, json!({"kind":"s3","access_key_id":key.id})),
    ] {
        assert!(
            !crate::auth::tenant_access::organization(&h.server, current, organization)
                .await
                .unwrap()
        );
        for approved in [true, false] {
            let (status,result)=request(&h.server,"PUT",&format!("{root}/approvals"),json!({
                "actor":actor,"account":actor,"expected_revision":revision,"credential":credential,
                "approved":approved,"reason":"Release window"
            })).await;
            assert_eq!(status, StatusCode::OK);
            revision = result["revision"].clone();
            assert_eq!(
                crate::auth::tenant_access::organization(&h.server, current, organization)
                    .await
                    .unwrap(),
                approved
            );
            assert!(
                !crate::auth::tenant_access::organization(&h.server, other, organization)
                    .await
                    .unwrap()
            );
        }
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_sso_requires_a_linked_secondary_identity_and_the_same_parent_session() {
    use crate::tests::http::{Harness, cookie_pair};
    use reqwest::header;
    let h = Harness::new(false).await;
    let provider = Harness::new(false).await;
    let (organization, actor, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let other = h.login().await;
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let (status, _) = request(
        &h.server,
        "POST",
        &root,
        json!({
            "owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Team"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        request(
            &h.server,
            "POST",
            &format!("{root}/organizations/{organization}"),
            json!({"actor":actor})
        )
        .await
        .0,
        StatusCode::OK
    );
    let policy = format!("{root}/sso");
    let link = json!({"kind":"provision","account":actor,"link":{"identity":{"issuer":provider.provider.issuer,"subject":"alice-id"},"client_id":"crab-browser"}});
    for (revision, operation) in [(1, link), (2, json!({"kind":"require","enabled":true}))] {
        let (status,_)=request(&h.server,"PUT",&policy,json!({"actor":actor,"expected_revision":revision,"operation":operation,"reason":"Company sign-in"})).await;
        assert_eq!(status, StatusCode::OK);
    }
    let url = format!("{}/api/organizations/{organization}", h.origin);
    let access = |cookie: &str| h.http.get(&url).header(header::COOKIE, cookie).send();
    assert_eq!(
        access(&session).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    for (mode, parent, expected) in [
        ("member", &session, StatusCode::SEE_OTHER),
        ("normal", &other, StatusCode::SEE_OTHER),
        ("normal", &session, StatusCode::OK),
    ] {
        *provider.provider.mode.lock().await = mode.into();
        let start = h
            .http
            .get(format!("{}/auth/tenants/{tenant}/sso", h.origin))
            .header(header::COOKIE, &session)
            .send()
            .await
            .unwrap();
        assert_eq!(start.status(), StatusCode::SEE_OTHER);
        let login = cookie_pair(&start, "crab_login");
        let upstream = h
            .http
            .get(start.headers()[header::LOCATION].to_str().unwrap())
            .send()
            .await
            .unwrap();
        let callback = upstream.headers()[header::LOCATION].to_str().unwrap();
        let response = h
            .http
            .get(callback)
            .header(header::COOKIE, format!("{login}; {parent}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected != StatusCode::OK {
            assert_eq!(
                access(&session).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
    }
    assert_eq!(access(&session).await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        access(&other).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(request(&h.server,"PUT",&policy,json!({"actor":actor,"expected_revision":4,"operation":{"kind":"provision","account":actor,"link":null},"reason":"Unlink"})).await.0,StatusCode::OK);
    assert_eq!(
        access(&session).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    provider.close().await;
    h.close().await;
}
