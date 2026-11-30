use super::super::{Identity, Session, key, now_epoch};
use crate::tests::http::Harness;
use axum::http::{HeaderMap, StatusCode, header};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

async fn stored_session(h: &Harness, token: &str, account: Uuid, identity: Identity) -> String {
    let auth = h.server.auth.as_ref().unwrap();
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: vec![],
        csrf: format!("{token}-csrf"),
        expires_at: now_epoch().unwrap() + 600,
        session_key: key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}
async fn aliases(h: &Harness, cookie: &str, prefix: &str) -> (String, String) {
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = h.server.auth.as_ref().unwrap().principal(&headers).await;
    let account = principal.account_id().unwrap();
    let original = principal.identity().unwrap();
    let other = h.account_id("bob-id").await;
    assert_ne!(account, other);
    let alias = stored_session(
        h,
        &format!("{prefix}-same-account"),
        account,
        Identity {
            issuer: format!("{}/approved-alias", original.issuer),
            subject: "another-cursor-login".into(),
            name: "Approved alias".into(),
        },
    )
    .await;
    let foreign = stored_session(h, &format!("{prefix}-other-account"), other, original).await;
    (alias, foreign)
}
async fn response(h: &Harness, cookie: &str, path: &str) -> reqwest::Response {
    h.http
        .get(format!("{}{path}", h.origin))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_browse_cursor_follows_account_alias_and_refuses_identical_provenance_from_another_account()
 {
    let h = Harness::new(false).await;
    let original = h.login().await;
    h.add_repository("cursor-extra").await;
    let (alias, foreign) = aliases(&h, &original, "repository-cursor").await;
    let path = "/api/repos?owner=team&limit=1&q=sort%3Aname-asc";
    let first = h.json(path, &original).await;
    let cursor = first["next"].as_str().unwrap();
    let continued = format!("{path}&after={cursor}");
    let expected = h.json(&continued, &original).await;
    let actual = h.json(&continued, &alias).await;
    assert_eq!(actual, expected);
    assert_ne!(
        actual["repositories"][0]["id"],
        first["repositories"][0]["id"]
    );
    assert_eq!(
        response(&h, &foreign, &continued).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert!(
        !h.json(path, &foreign).await["repositories"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_code_search_cursor_follows_account_alias_and_refuses_another_account_even_with_the_same_provenance()
 {
    let h = Harness::new(false).await;
    let original = h.login().await;
    let (_source, _remote, head) = crate::tests::http::search::searchable_repository(
        &h,
        &original,
        "team",
        "private",
        (0..21).map(|index| {
            (
                format!("src/cursor-{index:02}.rs"),
                "canonical_cursor_marker\n".into(),
            )
        }),
    )
    .await;
    let (alias, foreign) = aliases(&h, &original, "workspace-cursor").await;
    let path = "/api/code-search?q=canonical_cursor_marker&kind=content";
    let first = h.json(path, &original).await;
    assert_eq!(first["groups"][0]["commit"], head);
    assert_eq!(first["groups"][0]["files"].as_array().unwrap().len(), 20);
    let continued = format!("{path}&cursor={}", first["next"].as_str().unwrap());
    let expected = h.json(&continued, &original).await;
    let actual = h.json(&continued, &alias).await;
    assert_eq!(actual["groups"], expected["groups"]);
    assert_eq!(actual["next"], expected["next"]);
    assert_eq!(actual["groups"][0]["files"].as_array().unwrap().len(), 1);
    assert_eq!(actual["groups"][0]["files"][0]["path"], "src/cursor-20.rs");
    assert_eq!(
        response(&h, &foreign, &continued).await.status(),
        StatusCode::BAD_REQUEST
    );
    let fresh = h.json(path, &foreign).await;
    assert_eq!(fresh["groups"][0]["commit"], head);
    assert!(!fresh["groups"][0]["files"].as_array().unwrap().is_empty());
    h.close().await;
}
