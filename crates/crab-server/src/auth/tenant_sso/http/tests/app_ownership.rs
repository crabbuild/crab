use super::fixture::Fixture;
use crate::{
    auth::connections::ClientConfig,
    cells::{
        Address,
        directory::GetDirectoryRevision,
        tenant::{connections::runtime::GetRuntime, sso::source},
    },
    tests::http::{KEY_ONE, management},
};
use axum::http::{StatusCode, header};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn earned_tenant_test_cannot_reuse_a_platform_app_or_disrupt_existing_tenant_proof() {
    let f = Fixture::new().await;
    let handoff = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &handoff, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let proof = f.current(&f.parent).await.unwrap();
    let initial = f.h.initial_connection().await;
    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let (status,_)=management::request(&f.h.server,"POST",&format!("/internal/tenants/{tenant}"),json!({"owner":{"issuer":f.h.provider.issuer,"subject":"alice-id"},"name":"App reuse must refuse"})).await;
    assert_eq!(status, StatusCode::OK);
    let base = format!("/internal/tenants/{tenant}/connections/{connection}");
    let (status,_)=management::request(&f.h.server,"PUT",&base,json!({"actor":f.alice,"expected_version":0,"name":"Deliberately reused platform app","client":initial.evidence.client})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, state) = management::request(
        &f.h.server,
        "GET",
        &format!("{base}/qualification?actor={}", f.alice),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status,test)=management::request(&f.h.server,"POST",&format!("{base}/test"),json!({"actor":f.alice,"expected_version":state["version"],"expected_draft_version":state["draft_version"],"reason":"Earn a real test before checking app-owner refusal"})).await;
    assert_eq!(status, StatusCode::OK);
    let (callback, cookie) =
        f.h.begin_connection_test(test["authorization_url"].as_str().unwrap())
            .await;
    let response =
        f.h.http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.to_str().unwrap().starts_with("crab_session="))
    );
    let (status, state) = management::request(
        &f.h.server,
        "GET",
        &format!("{base}/qualification?actor={}", f.alice),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cells = f.h.server.cells().unwrap();
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let input = json!({"actor":f.alice,"connection":connection,"expected_version":state["version"],"expected_draft_version":state["draft_version"],"expected_operator_version":1,"expected_operator_incarnation":1,"test":test["test"],"reason":"App ownership must refuse before runtime approval"});
    for _ in 0..2 {
        let (status, _) = management::request(
            &f.h.server,
            "POST",
            &format!("{base}/approve-sso"),
            input.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    assert!(
        cells
            .query::<GetRuntime>(Address::Tenant(tenant), None, connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    assert_eq!(f.h.initial_connection().await, initial);
    assert!(f.checked(&f.parent, &proof).await);
    assert_eq!(
        f.h.json("/api/session", &f.parent).await["account"],
        json!(f.alice)
    );
    f.h.close().await;
}

fn token(claims: &Value) -> String {
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("one".into());
    header.typ = Some("logout+jwt".into());
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_ed_pem(KEY_ONE.as_bytes()).unwrap(),
    )
    .unwrap()
}
async fn logout(f: &Fixture, connection: Uuid, claims: &Value) -> StatusCode {
    f.h.http
        .post(format!(
            "{}/auth/connections/{connection}/backchannel-logout",
            f.h.origin
        ))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("logout_token", &token(claims))
                .finish(),
        )
        .send()
        .await
        .unwrap()
        .status()
}
async fn audits(f: &Fixture) -> usize {
    f.h.server
        .cells()
        .unwrap()
        .query::<source::ListSourceAudit>(
            Address::Tenant(f.tenant),
            None,
            source::AuditQuery {
                actor: f.alice,
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .items
        .len()
}

#[tokio::test(flavor = "multi_thread")]
async fn distinct_app_logout_audiences_refuse_cross_owner_delivery_and_replay_cannot_retire_fresh_proof()
 {
    let f = Fixture::new().await;
    *f.h.provider.claims.lock().await = json!({"sid":"ended-app-session"})
        .as_object()
        .unwrap()
        .clone();
    let first = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &first, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let old = f.current(&f.parent).await.unwrap();
    let cells = f.h.server.cells().unwrap();
    let initial = f.h.initial_connection().await;
    let tenant = cells
        .query::<GetRuntime>(Address::Tenant(f.tenant), None, f.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let ClientConfig::Oidc {
        client_id: platform_app,
        ..
    } = initial.evidence.client
    else {
        panic!("OIDC fixture required")
    };
    let ClientConfig::Oidc {
        client_id: tenant_app,
        ..
    } = tenant.evidence.client
    else {
        panic!("OIDC fixture required")
    };
    assert_ne!(platform_app, tenant_app);
    let now = crate::auth::now_epoch().unwrap();
    let mut claims = json!({"iss":f.h.provider.issuer,"aud":tenant_app,"sub":"alice-id","sid":"ended-app-session","iat":now,"exp":now+300,"jti":Uuid::now_v7(),"events":{"http://schemas.openid.net/event/backchannel-logout":{}}});
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        logout(&f, initial.connection, &claims).await,
        StatusCode::BAD_REQUEST
    );
    claims["aud"] = json!(platform_app);
    assert_eq!(
        logout(&f, f.connection, &claims).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(audits(&f).await, 0);
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    assert!(f.checked(&f.parent, &old).await);
    assert_eq!(
        f.h.json("/api/session", &f.parent).await["account"],
        json!(f.alice)
    );
    claims["aud"] = json!(tenant_app);
    assert_eq!(logout(&f, f.connection, &claims).await, StatusCode::OK);
    assert!(!f.checked(&f.parent, &old).await);
    assert_eq!(audits(&f).await, 1);
    *f.h.provider.claims.lock().await = json!({"sid":"fresh-app-session"})
        .as_object()
        .unwrap()
        .clone();
    let next = f.start(&f.parent, f.binding, Uuid::now_v7()).await;
    assert_eq!(
        f.finish(&f.parent, &next, "alice-id").await.status(),
        StatusCode::SEE_OTHER
    );
    let fresh = f.current(&f.parent).await.unwrap();
    assert_ne!(fresh.authorization, old.authorization);
    assert_eq!(logout(&f, f.connection, &claims).await, StatusCode::OK);
    assert_eq!(audits(&f).await, 1);
    assert!(f.checked(&f.parent, &fresh).await);
    assert_eq!(
        f.h.json("/api/session", &f.parent).await["account"],
        json!(f.alice)
    );
    // A signed token explicitly naming both RP apps intentionally targets both.
    // Registry uniqueness does not override the trusted issuer's audience list.
    claims["aud"] = json!([platform_app, tenant_app]);
    claims["sid"] = json!("fresh-app-session");
    claims["jti"] = json!(Uuid::now_v7());
    assert_eq!(logout(&f, f.connection, &claims).await, StatusCode::OK);
    assert!(!f.checked(&f.parent, &fresh).await);
    assert_eq!(
        logout(&f, initial.connection, &claims).await,
        StatusCode::OK
    );
    assert_eq!(audits(&f).await, 2);
    assert_eq!(
        f.h.json("/api/session", &f.parent).await["authenticated"],
        false
    );
    f.h.close().await;
}
