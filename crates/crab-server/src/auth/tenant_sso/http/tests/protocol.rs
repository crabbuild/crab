use super::fixture::Fixture;
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn actual_sso_earns_session_scoped_authority_without_replacing_platform_state_or_enrolling() {
    let f = Fixture::new().await;
    let base = f.h.json("/api/session", &f.parent).await;
    let parent = f.parent(&f.parent).await;
    let revision = f.directory_revision().await;
    let choices =
        f.h.json(&format!("{}/connections", f.root()), &f.parent)
            .await;
    assert_eq!(
        choices,
        json!({"items":[{"id":f.binding,"connection":f.connection,"name":"Work identity","protocol":"oidc"}],"next":null})
    );
    let chooser = f.h.json("/auth/connections", &f.parent).await;
    assert!(
        !chooser["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == json!(f.connection))
    );
    let login =
        f.h.http
            .get(format!(
                "{}/auth/connections/{}/login",
                f.h.origin, f.connection
            ))
            .send()
            .await
            .unwrap();
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert!(
        login.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/-/sign-in?auth_error=")
    );
    let request = Uuid::now_v7();
    let first = f.start(&f.parent, f.binding, request).await;
    let repeat = f.start(&f.parent, f.binding, request).await;
    assert_eq!(
        (
            repeat.request,
            repeat.binding,
            repeat.authorization.as_str(),
            repeat.expires_at,
            repeat.cookie.as_str()
        ),
        (
            first.request,
            first.binding,
            first.authorization.as_str(),
            first.expires_at,
            first.cookie.as_str()
        )
    );
    assert_eq!(
        f.status(&f.parent, request).await["state"],
        "awaiting_provider"
    );
    let exchanges = f.provider_requests().0;
    let response = f.finish(&f.parent, &first, "alice-id").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        format!(
            "/-/settings/account?tenant={}&tenant_sso={request}",
            f.tenant
        )
    );
    assert!(
        !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.to_str().unwrap().starts_with("crab_session="))
    );
    assert_eq!(f.provider_requests().0, exchanges + 1);
    let recorded = f.status(&f.parent, request).await;
    assert_eq!(recorded["state"], "recorded");
    assert_eq!(
        (
            recorded["revision"].clone(),
            recorded["revocation_revision"].clone(),
            recorded["revoked"].clone(),
            recorded["current"].clone()
        ),
        (json!(1), json!(1), json!(false), json!(true))
    );
    let reference = f.current(&f.parent).await.unwrap();
    assert_eq!(recorded["authorization"], json!(reference.authorization));
    assert!(f.checked(&f.parent, &reference).await);
    assert_eq!(
        f.h.json(&format!("{}/session", f.root()), &f.parent).await,
        json!({"authorization":{"authorization":reference.authorization,"revision":reference.revision,"expires_at":reference.expires_at,
            "request_id":request,"revocation_revision":recorded["revocation_revision"]}})
    );
    let native = f.native_result(f.alice, request).await.unwrap();
    assert_eq!(
        (native.id, native.revision, native.revocation_revision),
        (reference.authorization, 1, 1)
    );
    assert_eq!(f.h.json("/api/session", &f.parent).await, base);
    assert_eq!(f.parent(&f.parent).await, parent);
    assert_eq!(f.directory_revision().await, revision);
    for private in [
        "subject",
        "sid",
        "parent",
        "binding",
        "evidence",
        "proof",
        "session_key",
        "secret_version",
    ] {
        assert!(recorded.get(private).is_none());
    }
    // A recorded current pointer is a historical fact, never proof of usable
    // authority after policy/runtime changes. Late core14 must reject this ref.
    f.disable().await;
    assert_eq!(f.status(&f.parent, request).await, recorded);
    assert!(f.current(&f.parent).await.is_none());
    assert_eq!(
        f.h.json(&format!("{}/session", f.root()), &f.parent).await,
        json!({"authorization":null})
    );
    assert!(!f.checked(&f.parent, &reference).await);
    let other_parent = f.h.login().await;
    assert_eq!(f.status(&other_parent, request).await, recorded);
    assert!(f.current(&other_parent).await.is_none());
    let path = format!(
        "{}/authorizations/{}/revoke",
        f.root(),
        reference.authorization
    );
    let before_revoke = f.provider_requests().0;
    let stale = f.h.write(Method::POST, &path, &other_parent,
        json!({"request_id":request,"revocation_revision":0,"reason":"Remove my recorded Tenant authorization"})).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(f.status(&other_parent, request).await, recorded);
    let revoked = f.h.write(Method::POST, &path, &other_parent,
        json!({"request_id":request,"revocation_revision":1,"reason":"Remove my recorded Tenant authorization"})).await;
    assert_eq!(revoked.status(), StatusCode::OK);
    assert_eq!(
        revoked.json::<Value>().await.unwrap(),
        json!({"authorization":reference.authorization,"revocation_revision":2,"revoked":true})
    );
    let result = f.status(&other_parent, request).await;
    assert_eq!(
        (
            result["revoked"].clone(),
            result["current"].clone(),
            result["revocation_revision"].clone()
        ),
        (json!(true), json!(false), json!(2))
    );
    assert_eq!(f.provider_requests().0, before_revoke);
    assert_eq!(f.h.json("/api/session", &f.parent).await, base);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_choices_keep_empty_pages_pageable_and_return_only_own_approved_bindings() {
    let f = Fixture::with_unrelated_bindings(51).await;
    let path = format!("{}/connections", f.root());
    let first = f.h.json(&path, &f.parent).await;
    assert_eq!(first["items"], json!([]));
    let after = first["next"].as_str().unwrap();
    let next = f.h.json(&format!("{path}?after={after}"), &f.parent).await;
    assert_eq!(
        next,
        json!({"items":[{"id":f.binding,"connection":f.connection,"name":"Work identity","protocol":"oidc"}],"next":null})
    );
    let bob = f.h.login_identity("bob-id", "Bob").await;
    assert_eq!(f.h.json(&path, &bob).await, json!({"items":[],"next":null}));
    let invalid =
        f.h.http
            .get(format!("{}{path}?after={}", f.h.origin, Uuid::nil()))
            .header(header::COOKIE, &f.parent)
            .send()
            .await
            .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn public_begin_requires_csrf_strict_body_and_shared_provider_admission_for_new_and_retry_intents()
 {
    let f = Fixture::new().await;
    let path = format!("{}/requests", f.root());
    let request = Uuid::now_v7();
    let body = json!({"request_id":request,"binding":f.binding});
    let before = f.provider_requests();
    let no_csrf =
        f.h.http
            .post(format!("{}{path}", f.h.origin))
            .header(header::COOKIE, &f.parent)
            .header(header::ORIGIN, &f.h.origin)
            .json(&body)
            .send()
            .await
            .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let mut spoofed = body.clone();
    spoofed["actor"] = json!(f.bob);
    assert_eq!(
        f.h.write(Method::POST, &path, &f.parent, spoofed)
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let auth = f.h.server.auth.as_ref().unwrap();
    let permits = auth.admission.acquire_many(8).await.unwrap();
    let busy = f.h.write(Method::POST, &path, &f.parent, body).await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        f.status(&f.parent, request).await,
        json!({"state":"not_found"})
    );
    assert_eq!(f.provider_requests(), before);
    drop(permits);
    let flow = f.start(&f.parent, f.binding, request).await;
    let before_retry = f.provider_requests();
    let permits = auth.admission.acquire_many(8).await.unwrap();
    let busy =
        f.h.write(
            Method::POST,
            &path,
            &f.parent,
            json!({"request_id":request,"binding":f.binding}),
        )
        .await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(f.provider_requests(), before_retry);
    assert_eq!(
        f.status(&f.parent, request).await,
        json!({"state":"awaiting_provider","expires_at":flow.expires_at})
    );
    assert!(f.native_result(f.alice, request).await.is_none());
    drop(permits);
    let response = f.finish(&f.parent, &flow, "alice-id").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(f.provider_requests().0, before_retry.0 + 1);
    assert!(f.current(&f.parent).await.is_some());
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn current_session_checks_actual_source_logout_supersession_and_tenant_scope_without_adopting_facts()
 {
    use crate::tests::http::{KEY_ONE, management};
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    use std::time::{SystemTime, UNIX_EPOCH};

    let f = Fixture::new().await;
    let path = format!("{}/session", f.root());
    assert_eq!(
        f.h.json(&path, &f.parent).await,
        json!({"authorization":null})
    );
    let first = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &first, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let first_ref = f.current(&f.parent).await.unwrap();
    let fact = f.status(&f.parent, first.request).await;
    assert_eq!(
        f.h.json(&path, &f.parent).await["authorization"]["authorization"],
        json!(first_ref.authorization)
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let selected =
        f.h.server
            .cells()
            .unwrap()
            .query::<crate::cells::tenant::connections::runtime::GetRuntime>(
                crate::cells::Address::Tenant(f.tenant),
                None,
                f.connection,
            )
            .await
            .unwrap()
            .output
            .unwrap();
    let crate::auth::connections::ClientConfig::Oidc { client_id, .. } = selected.evidence.client
    else {
        panic!("Tenant fixture requires OIDC")
    };
    let claims = json!({"iss":f.h.provider.issuer,"sub":"alice-id","aud":client_id,"iat":now,"exp":now+300,
        "jti":Uuid::now_v7(),"events":{"http://schemas.openid.net/event/backchannel-logout":{}}});
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".into());
    header.typ = Some("logout+jwt".into());
    // Same deterministic key as the real controlled IdP's JWKS. The public
    // logout driver must verify this signature before changing native source.
    let signed = jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap(),
    )
    .unwrap();
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("logout_token", &signed)
        .finish();
    let logout_url = format!(
        "{}/auth/connections/{}/backchannel-logout",
        f.h.origin, f.connection
    );
    let response =
        f.h.http
            .post(&logout_url)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.clone())
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        f.h.json(&path, &f.parent).await,
        json!({"authorization":null})
    );
    assert!(!f.checked(&f.parent, &first_ref).await);
    assert_eq!(f.status(&f.parent, first.request).await, fact);
    assert_eq!(
        f.h.json("/api/session", &f.parent).await["authenticated"],
        true
    );
    let second = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &second, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let second_ref = f.current(&f.parent).await.unwrap();
    assert_ne!(second_ref.authorization, first_ref.authorization);
    assert_eq!(
        f.h.json(&path, &f.parent).await["authorization"]["authorization"],
        json!(second_ref.authorization)
    );
    assert_eq!(f.status(&f.parent, first.request).await["current"], false);
    assert!(!f.checked(&f.parent, &first_ref).await);
    let response =
        f.h.http
            .post(&logout_url)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(f.checked(&f.parent, &second_ref).await);
    assert_eq!(
        f.h.json(&path, &f.parent).await["authorization"]["authorization"],
        json!(second_ref.authorization)
    );
    let other = Uuid::now_v7();
    let (status, _) = management::request(
        &f.h.server,
        "POST",
        &format!("/internal/tenants/{other}"),
        json!({"owner":{"issuer":f.h.provider.issuer,"subject":"alice-id"},"name":"Other Tenant"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        f.h.json(&format!("/api/tenants/{other}/sso/session"), &f.parent)
            .await,
        json!({"authorization":null})
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn independent_zero_origin_platform_account_can_earn_only_its_explicit_tenant_binding() {
    use crate::{
        cells::{Address, directory::LookupIdentities},
        tests::http::management,
    };

    let f = Fixture::new().await;
    let initial = f.h.initial_connection().await;
    let independent =
        f.h.configure_connection(crate::tests::http::distinct_application(
            initial.evidence.client,
        ))
        .await;
    let independent_cookie = f.h.login_connection(independent.connection).await;
    let platform = f.h.json("/api/session", &independent_cookie).await;
    let account: Uuid = serde_json::from_value(platform["account"].clone()).unwrap();
    assert_ne!(account, f.alice);
    assert_eq!(
        f.h.server
            .cells()
            .unwrap()
            .query::<LookupIdentities>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    let (status, _) = management::request(
        &f.h.server,
        "PUT",
        &format!("/internal/tenants/{}/accounts/{account}", f.tenant),
        json!({"actor":f.alice,"expected_version":0,"active":true,"administrator":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let binding = f.bind(account, "independent-at-work").await;
    let choices =
        f.h.json(&format!("{}/connections", f.root()), &independent_cookie)
            .await;
    assert_eq!(
        choices["items"],
        json!([{"id":binding,"connection":f.connection,"name":"Work identity","protocol":"oidc"}])
    );
    let flow = f.start(&independent_cookie, binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&independent_cookie, &flow, "independent-at-work")
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    let reference = f.current(&independent_cookie).await.unwrap();
    assert!(f.checked(&independent_cookie, &reference).await);
    assert!(f.current(&f.parent).await.is_none());
    assert_eq!(
        f.h.json("/api/session", &independent_cookie).await,
        platform
    );
    assert_eq!(
        f.h.server
            .cells()
            .unwrap()
            .query::<LookupIdentities>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    assert_eq!(
        f.h.json("/api/repos", &independent_cookie).await["repositories"],
        json!([])
    );
    f.h.close().await;
}
