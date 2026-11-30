use super::*;
use crate::tests::http::{Harness, management::request};
use axum::{
    body::Body,
    extract::Request,
    http::{StatusCode, header},
};
use reqwest::Method;
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;

#[tokio::test(flavor = "multi_thread")]
async fn private_policy_keeps_explicit_nullable_rules_cas_and_current_administrator_pins() {
    let server = crate::tests::server::fixture().await;
    let tenant = Uuid::now_v7();
    let (status,created)=request(&server,"POST",&format!("/internal/tenants/{tenant}"),
        json!({"owner":{"issuer":"urn:crab:local","subject":"personal-policy-operator"},"name":"Personal policy tenant"})).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor = created["administrator"].as_str().unwrap();
    let path = format!("/internal/tenants/{tenant}/personal-credential-policy");
    assert_eq!(
        request(
            &server,
            "GET",
            &format!("{path}?actor={actor}"),
            Value::Null
        )
        .await,
        (StatusCode::OK, Value::Null)
    );
    let input = json!({"actor":actor,"expected_version":0,"expected_operator_version":1,"expected_operator_incarnation":1,
        "personal_tokens":{"max_lifetime_secs":7776000,"ceiling":"write"},"s3_keys":null,
        "reason":"Explicit operator-chosen personal approval bounds"});
    for field in ["s3_keys", "expected_operator_incarnation"] {
        let mut missing = input.clone();
        missing.as_object_mut().unwrap().remove(field);
        let response = crate::server::management::router(Arc::clone(&server), Router::new())
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&path)
                    .header("content-type", "application/json")
                    .body(Body::from(missing.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}"
        );
    }
    let mut unsupported = input.clone();
    unsupported["required"] = json!(true);
    let response = crate::server::management::router(Arc::clone(&server), Router::new())
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&path)
                .header("content-type", "application/json")
                .body(Body::from(unsupported.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let mut stale = input.clone();
    stale["expected_operator_version"] = json!(2);
    assert_eq!(
        request(&server, "PUT", &path, stale).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, saved) = request(&server, "PUT", &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved,
        json!({"tenant":tenant,"revision":1,"personal_tokens":{"max_lifetime_secs":7776000,"ceiling":"write"},"s3_keys":null})
    );
    let native = server
        .cells()
        .unwrap()
        .query::<policy::GetPersonalPolicy>(
            Address::Tenant(tenant),
            None,
            Caller {
                actor: actor.parse().unwrap(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(serde_json::to_value(native).unwrap(), saved);
    let mut deny = input.clone();
    deny["expected_version"] = json!(1);
    deny["personal_tokens"] = Value::Null;
    let (status, current) = request(&server, "PUT", &path, deny).await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["revision"], 2);
    assert_eq!(
        request(&server, "PUT", &path, input).await,
        (StatusCode::OK, saved)
    );
    assert_eq!(
        request(
            &server,
            "GET",
            &format!("{path}?actor={actor}"),
            Value::Null
        )
        .await,
        (StatusCode::OK, current)
    );
    // An unavailable native owner remains unavailable, never a policy denial
    // or an implicit absent policy. Shutdown is idempotent in the shared owner.
    server
        .cell_test_runtime
        .as_ref()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    let (status, failure) = request(
        &server,
        "GET",
        &format!("{path}?actor={actor}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{failure}");
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn current_administrators_inspect_and_revoke_an_earned_approval_without_changing_the_pat() {
    let h = Harness::with_ci_key("private-personal-administration").await;
    let parent = h.login().await;
    let tenant = h.configure_tenant_sso().await;
    let root = format!("/internal/tenants/{}", tenant.tenant);
    let (status,_) = request(&h.server,"PUT",&format!("{root}/personal-credential-policy"),json!({
        "actor":tenant.alice,"expected_version":0,"expected_operator_version":1,"expected_operator_incarnation":1,
        "personal_tokens":{"max_lifetime_secs":7776000,"ceiling":"write"},"s3_keys":null,
        "reason":"Explicit native personal policy through private management"})).await;
    assert_eq!(status, StatusCode::OK);
    let response=h.write(Method::POST,"/api/personal-access-tokens",&parent,
        json!({"name":"Private administrator removal target","scopes":["repo"],"expires_in_days":90})).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let token: Value = response.json().await.unwrap();
    let credential = crate::auth::PersonalCredential::PersonalToken {
        id: serde_json::from_value(token["id"].clone()).unwrap(),
    };
    let auth = h.server.auth.as_ref().unwrap();
    let tokens_before = h.json("/api/personal-access-tokens", &parent).await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {}", token["token"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let verified = auth.api_principal(&headers).await.unwrap().unwrap();
    assert_eq!(
        (verified.account_id(), verified.personal_credential()),
        (Some(tenant.alice), Some(credential))
    );
    let response = h
        .write(
            Method::POST,
            &format!("/api/tenants/{}/sso/requests", tenant.tenant),
            &parent,
            json!({"request_id":Uuid::now_v7(),"binding":tenant.binding}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let flow_cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .find_map(|v| {
            v.to_str()
                .ok()
                .filter(|v| v.starts_with("crab_login="))
                .map(|v| v.split(';').next().unwrap().to_owned())
        })
        .unwrap();
    let started: Value = response.json().await.unwrap();
    let destination = h
        .http
        .get(started["authorization_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(destination.status(), StatusCode::SEE_OTHER);
    let callback = destination.headers()[header::LOCATION].to_str().unwrap();
    let previous = h.provider.claims.lock().await.clone();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    h.provider
        .claims
        .lock()
        .await
        .insert("auth_time".into(), json!(now));
    let response = h
        .http
        .get(callback)
        .header(header::COOKIE, format!("{parent}; {flow_cookie}"))
        .send()
        .await
        .unwrap();
    *h.provider.claims.lock().await = previous;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let request_id = Uuid::now_v7();
    let response=h.write(Method::POST,&format!("/api/tenants/{}/credentials/requests",tenant.tenant),&parent,
        json!({"request_id":request_id,"credential":credential,"ceiling":"write","expires_at":now+86400,
            "reason":"Explicit own record approval after actual signed Tenant SSO"})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let granted: Value = response.json().await.unwrap();
    let summary = granted["authorization"].clone();
    let authorization = summary["id"].as_str().unwrap();
    let list = format!("{root}/accounts/{}/credential-authorizations", tenant.alice);
    let result = format!("{list}/requests/{request_id}");
    assert_eq!(
        request(
            &h.server,
            "GET",
            &format!("{result}?actor={}", tenant.alice),
            Value::Null
        )
        .await,
        (StatusCode::OK, summary.clone())
    );
    let (status, page) = request(
        &h.server,
        "GET",
        &format!("{list}?actor={}", tenant.alice),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page, json!({"items":[summary],"next":null}));
    for secret in [
        "binding",
        "identity",
        "parent",
        "authority",
        "application",
        "proof",
    ] {
        assert!(page["items"][0].get(secret).is_none());
    }
    // Bob's own-history exception must not expose a private administration API.
    assert_eq!(
        request(
            &h.server,
            "GET",
            &format!(
                "{root}/accounts/{}/credential-authorizations?actor={}",
                tenant.bob, tenant.bob
            ),
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let path = format!("{root}/credential-authorizations/{authorization}/revoke");
    let input = json!({"actor":tenant.alice,"authorization":authorization,"expected_version":1,
        "expected_operator_version":1,"expected_operator_incarnation":1,"reason":"Retire exact approval through private administration"});
    let mut mismatch = input.clone();
    mismatch["authorization"] = json!(Uuid::now_v7());
    assert_eq!(
        request(&h.server, "POST", &path, mismatch).await.0,
        StatusCode::BAD_REQUEST
    );
    for (account, change) in [
        (
            tenant.bob,
            json!({"actor":tenant.alice,"expected_version":1,"active":true,"administrator":true}),
        ),
        (
            tenant.alice,
            json!({"actor":tenant.bob,"expected_version":1,"active":false,"administrator":false}),
        ),
    ] {
        let (status, body) = request(
            &h.server,
            "PUT",
            &format!("{root}/accounts/{account}"),
            change,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(
        request(
            &h.server,
            "GET",
            &format!("{list}?actor={}", tenant.alice),
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&h.server, "POST", &path, input.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let mut operator = input;
    operator["actor"] = json!(tenant.bob);
    operator["expected_operator_version"] = json!(2);
    let mut stale = operator.clone();
    stale["expected_version"] = json!(2);
    assert_eq!(
        request(&h.server, "POST", &path, stale).await.0,
        StatusCode::CONFLICT
    );
    let (status, revoked) = request(&h.server, "POST", &path, operator.clone()).await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(
        (revoked["revoked"].clone(), revoked["revision"].clone()),
        (json!(true), json!(2))
    );
    assert_eq!(
        request(&h.server, "POST", &path, operator).await,
        (StatusCode::OK, revoked)
    );
    let (status, current) = request(
        &h.server,
        "GET",
        &format!("{result}?actor={}", tenant.bob),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["revoked"], true);
    assert_eq!(
        h.json("/api/personal-access-tokens", &parent).await,
        tokens_before
    );
    let verified = auth.api_principal(&headers).await.unwrap().unwrap();
    assert_eq!(
        (verified.account_id(), verified.personal_credential()),
        (Some(tenant.alice), Some(credential))
    );
    h.close().await;
}
