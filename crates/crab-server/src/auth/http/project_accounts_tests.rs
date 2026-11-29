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
        groups: Vec::new(),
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
async fn repository_project_retry_ownership_follows_account_uuid_instead_of_login_provenance() {
    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let project = Uuid::now_v7();
    let path = "/api/repos/team/private/projects/commands";
    let input = json!({"request_id":Uuid::now_v7(),"command":{
        "kind":"create","id":project,"name":"Account-owned release","template":"table"
    }});
    let applied: Value = h
        .write(Method::POST, path, &original, input.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(applied["outcome"], "applied");
    let detail_path = format!("/api/repos/team/private/projects/{project}");
    let history_path = format!("{detail_path}/history");
    let detail = h.json(&detail_path, &original).await;
    let history = h.json(&history_path, &original).await;

    // Controlled durable sessions isolate receipt ownership from provenance;
    // they do not qualify provider linking or a new login connection.
    let alias = stored_session(
        &h,
        "project-same-account-alias",
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "another-project-login".into(),
            name: "Alice through another login".into(),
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
    assert_eq!(replay, applied);

    let other_account = h.account_id("bob-id").await;
    assert_ne!(other_account, account);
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
        "project-other-account-colliding-provenance",
        other_account,
        identity,
    )
    .await;
    assert_eq!(h.json(&detail_path, &other).await["can_manage"], true);

    // Another tab can replace the ambient cookie while this tab keeps the
    // original CSRF. The transport must reject that pair before receipt replay.
    let original_session = h.json("/api/session", &original).await;
    let stale_tab = h
        .http
        .post(format!("{}{path}", h.origin))
        .header(header::COOKIE, &other)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", original_session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repository.id.to_string())
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_tab.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        h.write(Method::POST, path, &other, input).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(&detail_path, &original).await, detail);
    assert_eq!(h.json(&history_path, &original).await, history);
    h.close().await;
}
