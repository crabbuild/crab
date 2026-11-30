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
    h.set_participant_access(&[account, other_account], RepositoryAccess::Read)
        .await;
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
    // Reaction revisions order the whole Cell, so later authorized comment
    // writes advance the issue view too. Compare complete current snapshots
    // across denied edits, including that revision and immutable attribution.
    let issue_before = h.json(&issue_path, &original).await;
    let comment_before = h.json(&comment_path, &original).await;
    assert_eq!(issue_before["version"], updated["version"]);
    assert_eq!(comment_before["version"], changed["version"]);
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
    assert_eq!(h.json(&issue_path, &original).await, issue_before);
    assert_eq!(h.json(&comment_path, &original).await, comment_before);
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

#[tokio::test(flavor = "multi_thread")]
async fn private_issue_views_follow_account_aliases_and_never_enroll_provider_claims() {
    use crate::cells::{
        Address,
        directory::{IdentityKey, LookupAccounts},
    };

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
    h.set_participant_access(&[account, other_account], RepositoryAccess::Read)
        .await;
    let alias_identity = Identity {
        issuer: identity.issuer.clone(),
        subject: "approved-issue-view-alias".into(),
        name: "Alias display".into(),
    };
    let alias_key = IdentityKey {
        issuer: alias_identity.issuer.clone(),
        subject: alias_identity.subject.clone(),
    };
    let cells = h.server.cells().unwrap();
    assert_eq!(
        cells
            .query::<LookupAccounts>(Address::Directory, None, vec![alias_key.clone()])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    // Controlled durable aliases isolate UUID ownership; this is not proof of
    // provider linking and must not create a Directory origin while saving views.
    let alias = stored_session(&h, "issue-view-account-alias", account, alias_identity).await;
    let other = stored_session(
        &h,
        "issue-view-colliding-provenance",
        other_account,
        identity,
    )
    .await;
    let route = "/api/repos/team/private/issue-views";
    let item = json!({"id":Uuid::now_v7(),"name":"Account-owned view","query":"is:issue is:open","sort":"updated","direction":"desc"});
    let create = json!({"version":0,"items":[item]});
    let saved: Value = h
        .write(Method::PUT, route, &original, create.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, json!({"version":1,"items":[item]}));
    assert_eq!(h.json(route, &alias).await, saved);
    assert_eq!(
        h.write(Method::PUT, route, &alias, create)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        saved
    );
    assert_eq!(h.json(route, &other).await, json!({"version":0,"items":[]}));
    let mut other_item = item.clone();
    other_item["name"] = json!("Other account's view");
    let separate: Value = h
        .write(
            Method::PUT,
            route,
            &other,
            json!({"version":0,"items":[other_item]}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(separate, json!({"version":1,"items":[other_item]}));
    assert_eq!(h.json(route, &original).await, saved);
    let mut edited = item.clone();
    edited["name"] = json!("Alias visible view effect");
    let changed: Value = h
        .write(
            Method::PUT,
            route,
            &alias,
            json!({"version":1,"items":[edited]}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(changed, json!({"version":2,"items":[edited]}));
    assert_eq!(h.json(route, &original).await, changed);
    assert_eq!(h.json(route, &other).await, separate);
    assert_eq!(
        h.write(
            Method::PUT,
            route,
            &other,
            json!({"version":changed["version"],"items":[edited]})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(route, &original).await, changed);
    assert_eq!(h.json(route, &other).await, separate);
    assert_eq!(
        cells
            .query::<LookupAccounts>(Address::Directory, None, vec![alias_key])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    h.close().await;
}
