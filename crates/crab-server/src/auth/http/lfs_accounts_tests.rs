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

async fn session(h: &Harness, token: &str, account: Uuid, identity: Identity) -> String {
    let auth = h.server.auth.as_ref().unwrap();
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: Vec::new(),
        csrf: format!("{token}-csrf"),
        expires_at: now_epoch().unwrap() + 120,
        session_key: key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}
async fn git_token(h: &Harness, cookie: &str) -> String {
    h.write(
        Method::POST,
        "/api/git-token",
        cookie,
        json!({"owner":"team","repository":"private","access":"write"}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn remote(h: &Harness, token: &str) -> url::Url {
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(Some(token)).unwrap();
    remote
}
async fn lock_request(h: &Harness, token: &str, tail: &str, body: Value) -> reqwest::Response {
    h.http
        .post(format!(
            "{}/git/team/private.git/info/lfs/locks{tail}",
            h.origin
        ))
        .basic_auth("crab", Some(token))
        .header(header::CONTENT_TYPE, "application/vnd.git-lfs+json")
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn lfs_lock_owner_and_git_publication_follow_the_account_across_login_provenance() {
    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let alias = session(
        &h,
        "lfs-alias",
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "another-lfs-login".into(),
            name: "Alice linked login".into(),
        },
    )
    .await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let other_account = h.account_id("bob-id").await;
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
    // Controlled persisted sessions isolate ownership, rather than simulating
    // a completed multi-provider or browser account-linking ceremony.
    let other = session(&h, "lfs-colliding-provenance", other_account, identity).await;
    let original_token = git_token(&h, &original).await;
    let alias_token = git_token(&h, &alias).await;
    let other_token = git_token(&h, &other).await;

    let work = tempfile::tempdir().unwrap();
    let path = work.path();
    git::success(
        path,
        &[
            "init",
            "--initial-branch=lfs-authority",
            "--object-format=sha1",
            ".",
        ],
    )
    .await;
    std::fs::write(path.join("asset.bin"), "original\n").unwrap();
    git::success(path, &["add", "asset.bin"]).await;
    git::success(path, &["commit", "-m", "Seed locked file"]).await;
    let pushed = git::git(
        path,
        &[
            "push",
            remote(&h, &original_token).as_str(),
            "lfs-authority",
        ],
    )
    .await;
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr).replace(&original_token, "[test token]")
    );
    let base = repository
        .ref_oid("refs/heads/lfs-authority")
        .await
        .unwrap()
        .unwrap();
    let created = lock_request(&h, &original_token, "", json!({"path":"asset.bin"})).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    let id = created["lock"]["id"].as_str().unwrap();
    let repeated: Value = lock_request(&h, &alias_token, "", json!({"path":"asset.bin"}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeated, created);
    let ours: Value = lock_request(&h, &alias_token, "/verify", json!({}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ours["ours"][0]["id"], id);
    let theirs: Value = lock_request(&h, &other_token, "/verify", json!({}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(theirs["theirs"][0]["id"], id);
    assert_eq!(
        lock_request(&h, &other_token, &format!("/{id}/unlock"), json!({}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    std::fs::write(path.join("asset.bin"), "changed\n").unwrap();
    git::success(path, &["commit", "-am", "Change locked file"]).await;
    let refused = git::git(
        path,
        &["push", remote(&h, &other_token).as_str(), "lfs-authority"],
    )
    .await;
    assert!(!refused.status.success());
    assert_eq!(
        repository
            .ref_oid("refs/heads/lfs-authority")
            .await
            .unwrap()
            .as_deref(),
        Some(base.as_str())
    );
    let accepted = git::git(
        path,
        &["push", remote(&h, &alias_token).as_str(), "lfs-authority"],
    )
    .await;
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr).replace(&alias_token, "[test token]")
    );
    let head = git::success(path, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        repository
            .ref_oid("refs/heads/lfs-authority")
            .await
            .unwrap()
            .as_deref(),
        Some(head.as_str())
    );
    let released: Value = lock_request(&h, &alias_token, &format!("/{id}/unlock"), json!({}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let retry: Value = lock_request(&h, &original_token, &format!("/{id}/unlock"), json!({}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, released);
    h.close().await;
}
