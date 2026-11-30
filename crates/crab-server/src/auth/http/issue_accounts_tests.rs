use super::super::{Identity, Session, key, now_epoch};
use crate::{RepositoryAccess, tests::http::Harness};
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
async fn issue_and_comment_http_self_permissions_follow_accounts_and_preserve_history() {
    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let other_account = h.account_id("bob-id").await;
    assert_ne!(account, other_account);
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut members = repository.config.members.clone();
    for member in &mut members {
        member.access = RepositoryAccess::Read;
    }
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let path = "/api/repos/team/private/issues";
    let input = json!({"request_id":Uuid::now_v7(),"title":"Account-owned discussion","body":"Original issue"});
    let first: Value = h
        .write(Method::POST, path, &original, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let issue_path = format!("{path}/{}", first["number"]);
    // These durable aliases test authority, not live provider linking.
    let alias = stored_session(
        &h,
        "issue-same-account-alias",
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "another-issue-login".into(),
            name: "Alias display".into(),
        },
    )
    .await;
    let other = stored_session(
        &h,
        "issue-other-account-colliding-provenance",
        other_account,
        identity,
    )
    .await;
    assert_eq!(h.json(&issue_path, &alias).await["can_edit"], true);
    assert_eq!(h.json(&issue_path, &other).await["can_edit"], false);
    assert_eq!(h.json(&issue_path, &other).await["can_close"], false);
    let replay: Value = h
        .write(Method::POST, path, &alias, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(
        h.write(Method::POST, path, &other, input).await.status(),
        StatusCode::CONFLICT
    );
    let updated: Value = h
        .write(
            Method::PATCH,
            &issue_path,
            &alias,
            json!({"version":first["version"],"body":"Alias visible issue effect"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["body"], "Alias visible issue effect");
    assert_eq!(updated["author"], first["author"]);
    let comments_path = format!("{issue_path}/comments");
    let input = json!({"request_id":Uuid::now_v7(),"body":"Original comment"});
    let comment: Value = h
        .write(Method::POST, &comments_path, &original, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let comment_path = format!("{comments_path}/{}", comment["number"]);
    let replay: Value = h
        .write(Method::POST, &comments_path, &alias, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, comment);
    assert_eq!(
        h.write(Method::POST, &comments_path, &other, input)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(&comment_path, &alias).await["can_edit"], true);
    assert_eq!(h.json(&comment_path, &other).await["can_edit"], false);
    let changed: Value = h
        .write(
            Method::PATCH,
            &comment_path,
            &alias,
            json!({"version":comment["version"],"body":"Alias visible comment effect"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(changed["body"], "Alias visible comment effect");
    assert_eq!(changed["author"], comment["author"]);
    let history_path = format!("{issue_path}/activity");
    let history = h.json(&history_path, &original).await;
    assert_eq!(
        h.write(
            Method::PATCH,
            &issue_path,
            &other,
            json!({"version":updated["version"],"body":"Must not replace issue"})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.write(
            Method::PATCH,
            &comment_path,
            &other,
            json!({"version":changed["version"],"body":"Must not replace comment"})
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.json(&issue_path, &original).await, updated);
    assert_eq!(h.json(&comment_path, &original).await, changed);
    assert_eq!(h.json(&history_path, &original).await, history);
    assert_eq!(
        h.json(&comments_path, &original).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    h.close().await;
}
