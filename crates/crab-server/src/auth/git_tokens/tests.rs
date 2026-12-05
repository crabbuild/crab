use crate::auth;
use crate::server::http::router;
use crate::tests::http::Harness;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

async fn principal(h: &Harness, token: &str) -> auth::Principal {
    let mut headers = axum::http::HeaderMap::new();
    let encoded = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("crab:{token}"),
    );
    headers.insert(
        header::AUTHORIZATION,
        format!("Basic {encoded}").parse().unwrap(),
    );
    h.server
        .auth
        .as_ref()
        .unwrap()
        .git_principal(&h.server, &headers, true)
        .await
}

async fn issue_token(h: &Harness, identity: &str, access: &str) -> String {
    *h.provider.mode.lock().await = identity.into();
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let response = h
        .http
        .post(format!("{}/api/git-token", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"owner":"team","repository":"private","access":access}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let issued: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    issued["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn issues_git_token_before_replica_catalog_refresh() {
    let h = Harness::new(false).await;
    let catalog = h.server.catalog().unwrap();
    let record = catalog
        .create_repository(
            "team".into(),
            "new-repo".into(),
            "team/new-repo".into(),
            "main".into(),
            String::new(),
            vec![crate::RepositoryMember {
                subject: "alice-id".into(),
                name: "Alice".into(),
                access: crate::RepositoryAccess::Admin,
            }],
        )
        .await
        .unwrap();
    let cookie = h.login().await;
    let issue = || {
        h.write(
            reqwest::Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"new-repo","access":"write"}),
        )
    };
    assert_eq!(issue().await.status(), StatusCode::FORBIDDEN);

    // The writer publishes readiness to shared storage before this replica's
    // periodic refresh observes the repository.
    h.server
        .cells()
        .unwrap()
        .repository(record.id)
        .unwrap()
        .client
        .initialize(record.id)
        .await
        .unwrap();
    catalog.mark_cell_ready(record.id).await.unwrap();
    assert!(h.server.repositories.by_id(record.id).is_none());
    assert_eq!(issue().await.status(), StatusCode::OK);
}

#[tokio::test]
async fn token_permissions_intersect_repository_membership_and_requested_scope() {
    let h = Harness::new(false).await;
    for (identity, access, permitted) in [
        ("valid", "read", true),
        ("valid", "write", true),
        ("member", "read", true),
        ("member", "write", false),
        ("outsider", "read", false),
        ("outsider", "write", false),
    ] {
        *h.provider.mode.lock().await = identity.into();
        let cookie = h.login().await;
        let session = h.json("/api/session", &cookie).await;
        let response = h
            .http
            .post(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({"owner":"team","repository":"private","access":access}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if permitted {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            },
            "{identity}/{access}"
        );
        if !permitted {
            continue;
        }
        let issued: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(
            (&issued["owner"], &issued["repository"], &issued["access"]),
            (&json!("team"), &json!("private"), &json!(access))
        );
        let token = issued["token"].as_str().unwrap();
        for (method, route, body) in [
            (
                reqwest::Method::GET,
                "info/refs?service=git-receive-pack",
                Vec::new(),
            ),
            (reqwest::Method::POST, "git-receive-pack", b"0000".to_vec()),
        ] {
            let response = h
                .http
                .request(method, format!("{}/git/team/private.git/{route}", h.origin))
                .basic_auth("crab", Some(token))
                .header(
                    header::CONTENT_TYPE,
                    "application/x-git-receive-pack-request",
                )
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if access == "write" {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                }
            );
        }
        let principal = principal(&h, token).await;
        let repository_id = h.server.repositories.values()[0].id;
        let mut config = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap()
            .config
            .clone();
        let resolved = principal.with_membership(repository_id, &config, &h.provider.issuer, None);
        assert_eq!(
            (
                resolved.can_read(repository_id),
                resolved.can_write(repository_id)
            ),
            (true, access == "write")
        );
        for member in &mut config.members {
            member.access = crate::RepositoryAccess::Read;
        }
        let resolved = principal.with_membership(repository_id, &config, &h.provider.issuer, None);
        assert_eq!(
            (
                resolved.can_read(repository_id),
                resolved.can_write(repository_id)
            ),
            (true, false)
        );
        config.name = "another".into();
        assert!(
            !principal
                .with_membership(repository_id, &config, &h.provider.issuer, None)
                .can_read(repository_id)
        );
        config.name = "private".into();
        config.owner = "another".into();
        assert!(
            !principal
                .with_membership(repository_id, &config, &h.provider.issuer, None)
                .can_read(repository_id)
        );
        config.owner = "team".into();
        config.members.clear();
        assert!(
            !principal
                .with_membership(repository_id, &config, &h.provider.issuer, None)
                .can_read(repository_id)
        );
    }
    h.close().await;
}

#[tokio::test]
async fn lfs_locking_uses_team_identity_and_write_scope() {
    let h = Harness::new(false).await;
    let alice = issue_token(&h, "valid", "write").await;
    let bob = issue_token(&h, "member", "read").await;
    let locks = format!("{}/git/team/private.git/info/lfs/locks", h.origin);
    let content_type = "application/vnd.git-lfs+json";

    let created = h
        .http
        .post(&locks)
        .basic_auth("crab", Some(&alice))
        .header(header::CONTENT_TYPE, content_type)
        .body(json!({"path":"models/team.bin"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = serde_json::from_slice(&created.bytes().await.unwrap()).unwrap();
    let id = created["lock"]["id"].as_str().unwrap();
    assert_eq!(created["lock"]["owner"]["name"], "Alice");

    let listed = h
        .http
        .get(&locks)
        .basic_auth("crab", Some(&bob))
        .header(header::ACCEPT, content_type)
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: Value = serde_json::from_slice(&listed.bytes().await.unwrap()).unwrap();
    assert_eq!(listed["locks"][0]["id"], id);

    for (path, body) in [
        (locks.clone(), json!({"path":"models/bob.bin"})),
        (format!("{locks}/verify"), json!({})),
        (format!("{locks}/{id}/unlock"), json!({})),
    ] {
        let response = h
            .http
            .post(path)
            .basic_auth("crab", Some(&bob))
            .header(header::CONTENT_TYPE, content_type)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    let verified = h
        .http
        .post(format!("{locks}/verify"))
        .basic_auth("crab", Some(&alice))
        .header(header::CONTENT_TYPE, content_type)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(verified.status(), StatusCode::OK);
    let verified: Value = serde_json::from_slice(&verified.bytes().await.unwrap()).unwrap();
    assert_eq!(
        (
            &verified["ours"][0]["id"],
            verified["theirs"].as_array().unwrap().len()
        ),
        (&json!(id), 0)
    );
    h.close().await;
}

#[tokio::test]
async fn token_issuance_requires_explicit_bounded_scope_and_authorized_target() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    for (body, status) in [
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        (
            json!({"owner":"team","repository":"private","access":"admin"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"owner":"team","repository":"absent","access":"read"}),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({"owner":"team","repository":"private","access":"read","extra":true}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            json!({"owner":"team","repository":"a".repeat(3000),"access":"read"}),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let response = h
            .http
            .post(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    h.close().await;
}

#[tokio::test]
async fn git_tokens_are_read_scoped_and_revoked_with_the_browser_session() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let csrf = session["csrf"].as_str().unwrap();
    let git_url = format!(
        "{}/git/team/private.git/info/refs?service=git-upload-pack",
        h.origin
    );
    let response = h
        .http
        .get(&git_url)
        .header(header::COOKIE, &cookie)
        .header("git-protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    let response = h
        .http
        .post(format!("{}/api/git-token", h.origin))
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"owner":"team","repository":"private","access":"read"}).to_string())
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let issued: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let token = issued["token"].as_str().unwrap();
    let authenticated = principal(&h, token).await;
    let repository = h.server.repositories.values()[0].clone();
    let retained = crate::app::membership(&h.server, &authenticated, &repository)
        .await
        .unwrap()
        .principal;
    assert!(retained.can_read(repository.id));
    for authenticated in [false, true] {
        let request = h
            .http
            .post(format!("{}/git/team/private.git/git-upload-pack", h.origin))
            .header(
                header::CONTENT_TYPE,
                "application/x-git-upload-pack-request",
            )
            .body(b"0000".to_vec());
        let response = if authenticated {
            request.basic_auth("crab", Some(token))
        } else {
            request
        }
        .send()
        .await
        .unwrap();
        assert_eq!(
            response.status(),
            if authenticated {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            }
        );
    }
    {
        use tower::ServiceExt as _;
        let _busy = h
            .server
            .transfer_admission
            .local
            .acquire_many(4)
            .await
            .unwrap();
        let authorization = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("crab:{token}"),
        );
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/git/team/private.git/git-upload-pack")
            .header(header::HOST, h.origin.strip_prefix("http://").unwrap())
            .header(header::AUTHORIZATION, format!("Basic {authorization}"))
            .header(
                header::CONTENT_TYPE,
                "application/x-git-upload-pack-request",
            )
            .header("git-protocol", "version=2")
            .body(axum::body::Body::from_stream(
                futures_util::stream::pending::<
                    std::result::Result<axum::body::Bytes, std::io::Error>,
                >(),
            ))
            .unwrap();
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            router(Arc::clone(&h.server)).oneshot(request),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    let response = h
        .http
        .get(&git_url)
        .basic_auth("crab", Some(token))
        .header("git-protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .bytes()
            .await
            .unwrap()
            .starts_with(b"000eversion 2\n")
    );
    let response = h
        .http
        .get(format!("{}/api/repos", h.origin))
        .basic_auth("crab", Some(token))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = b"0014command=ls-refs\n00010000trailing";
    let response = h
        .http
        .post(format!("{}/git/team/private.git/git-upload-pack", h.origin))
        .basic_auth("crab", Some(token))
        .header("git-protocol", "version=2")
        .header(
            header::CONTENT_TYPE,
            "application/x-git-upload-pack-request",
        )
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = h
        .http
        .delete(format!("{}/api/git-token", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!retained.authenticated());
    assert!(!retained.can_read(h.server.repositories.values()[0].id));
    let response = h
        .http
        .get(&git_url)
        .basic_auth("crab", Some(token))
        .header("git-protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // Issuance follows delivery/cleanup of the earlier issue and batch fence.
    h.drain_account_audit().await;
    let response = h
        .http
        .post(format!("{}/api/git-token", h.origin))
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"owner":"team","repository":"private","access":"read"}).to_string())
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let issued: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let token = issued["token"].as_str().unwrap();
    let response = h
        .http
        .post(format!("{}/auth/logout", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = h
        .http
        .get(&git_url)
        .basic_auth("crab", Some(token))
        .header("git-protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    h.close().await;
}

#[tokio::test]
async fn lfs_tokens_enforce_scope_and_revocation_before_upload_publication() {
    use axum::body::{Body, Bytes};
    use tower::ServiceExt;
    const OID: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let batch_url = format!("{}/git/team/private.git/info/lfs/objects/batch", h.origin);
    let object_path = format!("/git/team/private.git/info/lfs/objects/{OID}?size=5");
    let mut read_token = None;
    for access in ["read", "write"] {
        h.drain_account_audit().await;
        let response = h
            .http
            .post(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({"owner":"team","repository":"private","access":access}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let issued: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        let token = issued["token"].as_str().unwrap();
        let response = h
            .http
            .post(&batch_url)
            .basic_auth("crab", Some(token))
            .header(header::CONTENT_TYPE, "application/vnd.git-lfs+json")
            .body(json!({"operation":"upload","objects":[{"oid":OID,"size":5}]}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if access == "write" {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        if access == "read" {
            read_token = Some(token.to_owned());
            assert_eq!(
                h.http
                    .put(format!("{}{object_path}", h.origin))
                    .basic_auth("crab", Some(token))
                    .body("hello")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
            continue;
        }
        let actions: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(
            actions["objects"][0]["actions"]["upload"]["href"],
            format!("{}{object_path}", h.origin)
        );
        let authorization = actions["objects"][0]["actions"]["upload"]["header"]["Authorization"]
            .as_str()
            .unwrap();
        assert_eq!(
            h.http
                .put(format!("{}{object_path}", h.origin))
                .header(header::AUTHORIZATION, authorization)
                .body("hello")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let downloaded = h
            .http
            .get(format!("{}{object_path}", h.origin))
            .basic_auth("crab", read_token.as_deref())
            .send()
            .await
            .unwrap();
        assert_eq!(downloaded.status(), StatusCode::OK);
        assert_eq!(downloaded.bytes().await.unwrap(), "hello");
        let absent = format!(
            "/git/team/private.git/info/lfs/objects/{}?size=5",
            "0".repeat(64)
        );
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        let body = Body::from_stream(futures_util::stream::once(async move {
            receive
                .await
                .map(|()| Bytes::from_static(b"hello"))
                .map_err(std::io::Error::other)
        }));
        let app = router(Arc::clone(&h.server));
        let request = Request::builder()
            .method("PUT")
            .uri(&absent)
            .header("host", h.origin.strip_prefix("http://").unwrap())
            .header(header::AUTHORIZATION, authorization)
            .body(body)
            .unwrap();
        let client = tokio::spawn(app.oneshot(request));
        tokio::time::timeout(Duration::from_secs(2), async {
            while h.server.receives.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let response = h
            .http
            .delete(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        send.send(()).unwrap();
        assert_eq!(
            client.await.unwrap().unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        assert!(
            !crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix)
                .exists(&[0; 32])
                .await
                .unwrap()
        );
        assert_eq!(
            h.http
                .get(format!("{}{object_path}", h.origin))
                .basic_auth("crab", Some(token))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    h.server.receives.close();
    h.server.receives.wait().await;
    h.close().await;
}

#[tokio::test]
async fn tokens_without_current_repository_identity_are_rejected_and_remain_revocable() {
    let h = Harness::new(false).await;
    let token = issue_token(&h, "valid", "write").await;
    let auth = h.server.auth.as_ref().unwrap();
    let token_key = auth::key(&token);
    let path = auth.state.path("git-tokens", &token_key);
    let (bytes, _) = auth
        .state
        .store
        .get_with_etag_bounded(&path, 65536)
        .await
        .unwrap();
    let valid: Value = serde_json::from_slice(&bytes).unwrap();
    let session_key = serde_json::from_value(valid["session_key"].clone()).unwrap();
    assert!(principal(&h, &token).await.authenticated());
    for invalid in ["missing-id", "nil-id", "old-format"] {
        let mut record = valid.clone();
        match invalid {
            "missing-id" => {
                record.as_object_mut().unwrap().remove("repository_id");
            }
            "nil-id" => record["repository_id"] = json!(uuid::Uuid::nil()),
            _ => record["format"] = json!(1),
        }
        let (_, etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, 65536)
            .await
            .unwrap();
        auth.state
            .store
            .update(&path, serde_json::to_vec(&record).unwrap().into(), etag)
            .await
            .unwrap();
        assert!(!principal(&h, &token).await.authenticated(), "{invalid}");
    }
    let session = auth.load_session(session_key).await.unwrap();
    auth.remove_git_tokens(&session).await.unwrap();
    assert!(!principal(&h, &token).await.authenticated());
    h.close().await;
}

#[tokio::test]
async fn pending_git_issue_audit_rejects_without_effect_until_explicit_directory_delivery() {
    use crate::cells::{Address, directory::security_audit};
    use futures_util::TryStreamExt;
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let request = || {
        h.http
            .post(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({"owner":"team","repository":"private","access":"read"}).to_string())
    };
    let first = request().send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let first: Value = first.json().await.unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let session_key = auth::key(cookie.split_once('=').unwrap().1);
    let marker_path = auth.state.identity_session_path(
        session["user"]["issuer"].as_str().unwrap(),
        session["user"]["subject"].as_str().unwrap(),
        &session_key,
    );
    let marker_before = auth
        .state
        .store
        .get_with_etag_bounded(&marker_path, 128 * 1024)
        .await
        .unwrap();
    let children = object_store::path::Path::from(format!("{}/git-tokens", auth.state.prefix));
    let before: std::collections::BTreeMap<_, _> = auth
        .state
        .store
        .list_stream(&children)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(before.len(), 1);
    let blocked = request().send().await.unwrap();
    assert_eq!(blocked.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(blocked.headers()[header::RETRY_AFTER], "1");
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["error"]["code"],
        "security_audit_pending"
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&marker_path, 128 * 1024)
            .await
            .unwrap(),
        marker_before
    );
    let after: std::collections::BTreeMap<_, _> = auth
        .state
        .store
        .list_stream(&children)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect()
        .await
        .unwrap();
    assert_eq!(after, before);
    assert!(
        principal(&h, first["token"].as_str().unwrap())
            .await
            .authenticated()
    );
    h.drain_account_audit().await;
    let second = request().send().await.unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let second: Value = second.json().await.unwrap();
    assert_ne!(first["token"], second["token"]);
    h.drain_account_audit().await;
    let cells = h.server.cells().unwrap();
    let page = cells
        .query::<security_audit::Export>(
            Address::Directory,
            None,
            security_audit::PageInput {
                filter: security_audit::Filter::default(),
                continuation: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        page.entries
            .iter()
            .filter(|entry| matches!(
                entry.event.delta.change,
                security_audit::Change::GitIssued { .. }
            ))
            .count(),
        2
    );
    assert!(page.next.is_none());
    let final_children: Vec<_> = auth
        .state
        .store
        .list_stream(&children)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(final_children.len(), 2);
    h.close().await;
}
