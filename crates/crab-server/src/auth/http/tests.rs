use crate::tests::http::Harness;
use crate::tests::http::start_provider;
use axum::http::StatusCode;
use axum::http::header;
use serde_json::json;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn signup_requires_an_advertised_registration_prompt() {
    let h = Harness::new(false).await;
    assert_eq!(h.json("/api/session", "").await["can_sign_up"], false);
    let refused = h
        .http
        .get(format!("{}/auth/login?sign_up=true", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(!refused.headers().contains_key(header::SET_COOKIE));
    let cookie = h.login().await;
    assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    h.close().await;
}

#[tokio::test]
async fn browser_sign_in_enforces_membership_csrf_logout_and_rotated_signing_keys() {
    let h = Harness::new(false).await;
    assert_eq!(h.json("/api/session", "").await["authenticated"], false);
    let response = h
        .http
        .get(format!("{}/api/repos", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // Rotation happens after startup discovery; callbacks must obtain the new key.
    h.provider.rotated.store(true, Ordering::SeqCst);
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    assert_eq!(session["user"]["subject"], "alice-id");
    assert_eq!(
        h.json("/api/repos", &cookie).await["repositories"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (origin, csrf) in [
        ("http://evil.invalid", session["csrf"].as_str().unwrap()),
        (h.origin.as_str(), "wrong"),
    ] {
        let response = h
            .http
            .post(format!("{}/auth/logout", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, origin)
            .header("x-csrf-token", csrf)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = h
        .http
        .post(format!("{}/auth/logout", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    *h.provider.mode.lock().await = "outsider".into();
    let outsider = h.login().await;
    assert!(
        h.json("/api/repos", &outsider).await["repositories"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    for action in [
        "refs", "commit", "commits", "tree", "search", "file", "blob", "asset", "changes", "diff",
        "blame",
    ] {
        let response = h
            .http
            .get(format!("{}/api/repos/team/private/{action}", h.origin))
            .header(header::COOKIE, &outsider)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{action}");
    }
    h.close().await;
}

#[tokio::test]
async fn github_sign_in_uses_pkce_and_a_stable_provider_subject() {
    let h = Harness::new_github().await;
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    assert_eq!(session["authenticated"], true);
    assert_eq!(session["mode"], "github");
    assert_eq!(session["user"]["issuer"], h.provider.issuer.as_str());
    assert_eq!(session["user"]["subject"], "4242");
    assert_eq!(session["user"]["name"], "Octo Cat");
    h.close().await;
}

#[tokio::test]
async fn non_members_cannot_trigger_repository_publication() {
    let h = Harness::new(false).await;
    *h.provider.mode.lock().await = "outsider".into();
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let response = h
        .http
        .post(format!("{}/api/git-token", h.origin))
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"owner":"team","repository":"private","access":"read"}).to_string())
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for (method, body) in [
        (
            reqwest::Method::POST,
            json!({
                "request_id": uuid::Uuid::new_v4(),
                "branch": "refs/heads/main",
                "expected_head": "1111111111111111111111111111111111111111",
                "path_hex": "524541444d452e6d64",
                "content": "created",
                "message": "Create README"
            }),
        ),
        (
            reqwest::Method::PATCH,
            json!({
                "request_id": uuid::Uuid::new_v4(),
                "branch": "refs/heads/main",
                "expected_head": "1111111111111111111111111111111111111111",
                "expected_blob": "2222222222222222222222222222222222222222",
                "path_hex": "524541444d452e6d64",
                "content": "updated",
                "message": "Update README"
            }),
        ),
        (
            reqwest::Method::DELETE,
            json!({
                "request_id": uuid::Uuid::new_v4(),
                "branch": "refs/heads/main",
                "expected_head": "1111111111111111111111111111111111111111",
                "expected_blob": "2222222222222222222222222222222222222222",
                "path_hex": "524541444d452e6d64",
                "message": "Delete README"
            }),
        ),
    ] {
        let response = h
            .http
            .request(
                method.clone(),
                format!("{}/api/repos/team/private/contents", h.origin),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method}");
    }
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let before = crab_metadata::capsule_protocol::load_root(&repo.layout)
        .await
        .unwrap();
    let api = h
        .http
        .get(format!("{}/api/repos/team/private/refs", h.origin))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    let git = h
        .http
        .post(format!("{}/git/team/private.git/git-upload-pack", h.origin))
        .basic_auth("crab", Some("denied-token"))
        .header("git-protocol", "version=2")
        .header(
            header::CONTENT_TYPE,
            "application/x-git-upload-pack-request",
        )
        .body("0014command=ls-refs\n00010000")
        .send()
        .await
        .unwrap();
    assert_eq!(
        (api.status(), git.status()),
        (StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        before.record().digest(),
        crab_metadata::capsule_protocol::load_root(&repo.layout)
            .await
            .unwrap()
            .record()
            .digest()
    );
    assert_eq!(
        repo.store
            .list_prefix(&repo.layout.capsule_ref_heads_prefix())
            .await
            .unwrap()
            .len(),
        0
    );
    h.close().await;
}

#[tokio::test]
async fn callback_rejects_unbound_browser_replays_and_invalid_signed_claims() {
    let h = Harness::new(false).await;
    let (callback, cookie) = h.start_login().await;
    let response = h.http.get(&callback).send().await.unwrap();
    assert_eq!(
        response.headers()[header::LOCATION],
        "/?auth_error=sign_in_failed"
    );
    // An unbound request cannot consume the original browser's transaction.
    let response = h
        .http
        .get(&callback)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()[header::LOCATION], "/team/private");
    let response = h
        .http
        .get(&callback)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::LOCATION],
        "/?auth_error=sign_in_failed"
    );
    for mode in [
        "nonce",
        "issuer",
        "audience",
        "authorized_party",
        "expired",
        "future",
        "signature",
        "access_hash",
    ] {
        *h.provider.mode.lock().await = mode.into();
        let (callback, cookie) = h.start_login().await;
        let response = h
            .http
            .get(&callback)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/?auth_error=sign_in_failed",
            "{mode}"
        );
        assert!(
            response.headers().get(header::SET_COOKIE).is_none(),
            "{mode}"
        );
    }
    for target in [
        "//evil.invalid",
        "/\\evil.invalid",
        "https://evil.invalid",
        "/auth/logout",
    ] {
        let response = h
            .http
            .get(format!("{}/auth/login", h.origin))
            .query(&[("return_to", target)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{target}");
    }
    h.close().await;
}

#[tokio::test]
#[ignore = "manual browser qualification identity provider; never part of the production binary"]
async fn browser_identity_fixture() {
    let (provider, task) = start_provider(8790).await;
    println!(
        "Local test identity issuer: {} (public test subject alice-id)",
        provider.issuer
    );
    tokio::signal::ctrl_c().await.unwrap();
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn confidential_client_uses_secret_file_and_authenticated_token_exchange() {
    let h = Harness::new(true).await;
    let cookie = h.login().await;
    assert_eq!(
        h.json("/api/session", &cookie).await["user"]["subject"],
        "alice-id"
    );
    h.close().await;
}

#[tokio::test]
async fn sign_in_identity_is_self_only_and_git_issue_waits_for_exact_audit_delivery() {
    let h = Harness::new(false).await;
    assert!(h.json("/api/session", "").await["sign_in_id"].is_null());
    let (callback, login_cookie) = h.start_login().await;
    let response = h
        .http
        .get(callback)
        .header(header::COOKIE, login_cookie)
        .send()
        .await
        .unwrap();
    let cookie = crate::tests::http::cookie_pair(&response, "crab_session");
    let session = h.json("/api/session", &cookie).await;
    let id = uuid::Uuid::parse_str(session["sign_in_id"].as_str().unwrap()).unwrap();
    assert!(!id.is_nil());
    let body = json!({"owner":"team","repository":"private","access":"read"}).to_string();
    let request = || {
        h.http
            .post(format!("{}/api/git-token", h.origin))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
    };
    let rejected = request().send().await.unwrap();
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(rejected.headers()[header::RETRY_AFTER], "1");
    h.drain_account_audit().await;
    assert_eq!(request().send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        h.json("/api/session", &cookie).await["sign_in_id"],
        session["sign_in_id"]
    );
    let replacement = h.login().await;
    assert_ne!(
        h.json("/api/session", &replacement).await["sign_in_id"],
        session["sign_in_id"]
    );
    h.close().await;
}

#[tokio::test]
async fn cold_registration_uses_verified_metadata_without_blocking_session_reads() {
    let h = Harness::new(false).await;
    h.provider.registration.store(true, Ordering::SeqCst);
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), 0);
    assert_eq!(h.json("/api/session", "").await["can_sign_up"], false);
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), 0);
    let response = h
        .http
        .get(format!("{}/auth/login?sign_up=true", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let url = url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert!(
        url.query_pairs()
            .any(|(key, value)| key == "prompt" && value == "create")
    );
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), 1);
    assert_eq!(h.provider.keys_requests.load(Ordering::SeqCst), 1);
    assert_eq!(h.json("/api/session", "").await["can_sign_up"], true);
    assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), 1);
    h.close().await;
}

#[tokio::test]
async fn cold_discovery_failure_is_not_cached_and_recovery_needs_no_restart() {
    for keys_only in [false, true] {
        let h = Harness::new(false).await;
        let unavailable = if keys_only {
            &h.provider.keys_unavailable
        } else {
            &h.provider.metadata_unavailable
        };
        unavailable.store(true, Ordering::SeqCst);
        let response = h
            .http
            .get(format!("{}/auth/login", h.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let auth = h.server.auth.as_ref().unwrap();
        assert!(auth.oidc.get().is_none());
        assert_eq!(auth.admission.available_permits(), 8);
        unavailable.store(false, Ordering::SeqCst);
        let cookie = h.login().await;
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
        assert!(auth.oidc.get().is_some());
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_cold_logins_share_discovery_and_cancelled_initialization_can_retry() {
    use std::{sync::Arc, time::Duration};
    use tokio::sync::Semaphore;
    for cancel_first in [false, true] {
        let h = Harness::new(false).await;
        let gate = Arc::new(crate::tests::http::MetadataGate {
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
        });
        *h.provider.metadata_gate.lock().await = Some(gate.clone());
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let server = h.server.clone();
            let first = tokio::spawn(async move {
                super::login_oidc(
                    server.auth.as_ref().unwrap(),
                    super::Destination::Login("/".into()),
                    false,
                    false,
                )
                .await
                .map(|response| response.status())
            });
            gate.entered.acquire().await.unwrap().forget();
            let auth = h.server.auth.as_ref().unwrap();
            let mut waiting = Box::pin(super::login_oidc(
                auth,
                super::Destination::Login("/".into()),
                false,
                false,
            ));
            assert!(futures_util::poll!(waiting.as_mut()).is_pending());
            assert_eq!(auth.admission.available_permits(), 6);
            assert_eq!(h.provider.metadata_requests.load(Ordering::SeqCst), 1);
            if cancel_first {
                first.abort();
                assert!(first.await.unwrap_err().is_cancelled());
                assert!(auth.oidc.get().is_none());
                let release = async {
                    gate.entered.acquire().await.unwrap().forget();
                    gate.release.add_permits(2);
                };
                let (response, ()) = tokio::join!(waiting, release);
                assert_eq!(response.unwrap().status(), StatusCode::SEE_OTHER);
            } else {
                gate.release.add_permits(1);
                assert_eq!(first.await.unwrap().unwrap(), StatusCode::SEE_OTHER);
                assert_eq!(waiting.await.unwrap().status(), StatusCode::SEE_OTHER);
            }
            assert_eq!(
                h.provider.metadata_requests.load(Ordering::SeqCst),
                if cancel_first { 2 } else { 1 }
            );
            assert_eq!(h.provider.keys_requests.load(Ordering::SeqCst), 1);
            assert_eq!(auth.admission.available_permits(), 8);
        })
        .await;
        h.close().await;
        result.unwrap();
    }
}

#[tokio::test]
async fn callback_requires_fresh_discovery_and_keys_even_with_warm_login_metadata() {
    use futures_util::TryStreamExt;
    for keys_only in [false, true] {
        let h = Harness::new(false).await;
        let existing = h.login().await;
        let (callback, login_cookie) = h.start_login().await;
        let auth = h.server.auth.as_ref().unwrap();
        assert!(auth.oidc.get().is_some());
        let sessions = object_store::path::Path::from(format!("{}/sessions", auth.state.prefix));
        let before = auth
            .state
            .store
            .list_stream(&sessions)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let unavailable = if keys_only {
            &h.provider.keys_unavailable
        } else {
            &h.provider.metadata_unavailable
        };
        unavailable.store(true, Ordering::SeqCst);
        let rejected = h
            .http
            .get(callback)
            .header(header::COOKIE, login_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            rejected.headers()[header::LOCATION],
            "/?auth_error=sign_in_failed"
        );
        assert!(!rejected.headers().contains_key(header::SET_COOKIE));
        assert_eq!(
            auth.state
                .store
                .list_stream(&sessions)
                .try_collect::<Vec<_>>()
                .await
                .unwrap(),
            before
        );
        assert_eq!(
            h.json("/api/session", &existing).await["authenticated"],
            true
        );
        unavailable.store(false, Ordering::SeqCst);
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_qualification_verifies_the_exchange_without_replacing_a_session() {
    for h in [Harness::new(true).await, Harness::new_github().await] {
        let session = h.login().await;
        let before = h.json("/api/session", &session).await;
        let start = h
            .http
            .get(format!("{}/auth/qualify", h.origin))
            .header(header::COOKIE, &session)
            .send()
            .await
            .unwrap();
        assert_eq!(start.status(), StatusCode::SEE_OTHER);
        let login = crate::tests::http::cookie_pair(&start, "crab_login");
        let provider = h
            .http
            .get(start.headers()[header::LOCATION].to_str().unwrap())
            .send()
            .await
            .unwrap();
        let callback = provider.headers()[header::LOCATION].to_str().unwrap();
        let finish = || {
            h.http
                .get(callback)
                .header(header::COOKIE, format!("{login}; {session}"))
        };
        let response = finish().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .all(|value| value.to_str().unwrap().starts_with("crab_login="))
        );
        let result: serde_json::Value = response.json().await.unwrap();
        assert_eq!(result, json!({"provider":before["mode"],"verified":true}));
        assert_eq!(
            finish().send().await.unwrap().status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            h.json("/api/session", &session).await["sign_in_id"],
            before["sign_in_id"]
        );
        h.close().await;
    }
}
