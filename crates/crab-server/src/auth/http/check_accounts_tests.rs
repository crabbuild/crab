use super::super::{Identity, Session, key, now_epoch};
use crate::{
    RepositoryAccess,
    tests::{git, http::Harness},
};
use axum::http::{HeaderMap, StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

async fn stored_session(h: &Harness, token: &str, account: Uuid, identity: Identity) -> String {
    let auth = h.server.auth.as_ref().unwrap();
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: vec![],
        csrf: format!("{token}-csrf"),
        expires_at: now_epoch().unwrap() + 60,
        session_key: key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}

#[tokio::test(flavor = "multi_thread")]
async fn check_http_edits_and_retries_use_account_uuid_and_provider_display_cannot_claim_integration()
 {
    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &original,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let source = tempfile::tempdir().unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let head = git::push_review_branches(source.path(), remote.as_str()).await;
    let path = "/api/repos/team/private/check-runs";
    let input = json!({"request_id":Uuid::now_v7(),"head_sha":head,"name":"Account-owned CI","status":"in_progress","conclusion":null,"details_url":null,"output":{"title":"Running","summary":"Original report","text":null}});
    let first: Value = h
        .write(Method::POST, path, &original, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    // Controlled aliases isolate durable authority; no provider linking is claimed.
    let alias = stored_session(
        &h,
        "check-same-account-alias",
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "another-check-login".into(),
            name: "Alias display".into(),
        },
    )
    .await;
    let replay: Value = h
        .write(Method::POST, path, &alias, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let detail = format!(
        "/api/repos/team/private/commits/{head}/check-runs/{}",
        first["id"]
    );
    let edit = json!({"request_id":Uuid::now_v7(),"version":first["version"],"status":"completed","conclusion":"success","details_url":null,"output":{"title":"Passed","summary":"Alias visible effect","text":null}});
    let updated: Value = h
        .write(Method::PATCH, &detail, &alias, edit.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["author"], first["author"]);
    assert_eq!(updated["output"]["summary"], "Alias visible effect");
    let replay: Value = h
        .write(Method::PATCH, &detail, &original, edit.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, updated);
    let other_account = h.account_id("bob-id").await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut members = repository.config.members.clone();
    members
        .iter_mut()
        .find(|member| member.account == other_account)
        .unwrap()
        .access = RepositoryAccess::Write;
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let other = stored_session(
        &h,
        "check-other-account-colliding-provenance",
        other_account,
        identity,
    )
    .await;
    assert_eq!(
        h.write(Method::POST, path, &other, input).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.write(Method::PATCH, &detail, &other, edit.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut edit = edit;
    edit["request_id"] = json!(Uuid::now_v7());
    edit["version"] = updated["version"].clone();
    assert_eq!(
        h.write(Method::PATCH, &detail, &other, edit).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.json(&detail, &original).await, updated);
    let spoof = stored_session(
        &h,
        "check-spoofed-provider-display",
        account,
        Identity {
            issuer: "urn:crab:integration:github-actions".into(),
            subject: Uuid::now_v7().to_string(),
            name: "GitHub Actions".into(),
        },
    )
    .await;
    let spoofed: Value = h.write(Method::POST,path,&spoof,json!({"request_id":Uuid::now_v7(),"head_sha":head,"name":"Account provider display","status":"completed","conclusion":"success","details_url":null,"output":{"title":"Passed","summary":"Human account","text":null}})).await.error_for_status().unwrap().json().await.unwrap();
    assert_eq!(spoofed["provider"], "crab");
    assert!(spoofed["integration_id"].is_null());
    h.close().await;
}
