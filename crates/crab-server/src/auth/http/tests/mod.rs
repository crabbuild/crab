use crate::tests::http::Harness;
use crate::tests::http::start_provider;
use axum::http::StatusCode;
use axum::http::header;
use serde_json::json;
use std::sync::atomic::Ordering;

mod accounts;

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_flow_cannot_exchange_through_another_connections_callback() {
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let initial = h.initial_connection().await;
        let other = h
            .configure_connection(crate::tests::http::distinct_application(
                initial.evidence.client,
            ))
            .await;
        let (callback, cookie) = h.start_login().await;
        let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
        let mut wrong = url::Url::parse(&callback).unwrap();
        let state = wrong
            .query_pairs()
            .find(|(name, _)| name == "state")
            .map(|(_, value)| super::super::OAuthState::parse(&value).unwrap())
            .unwrap();
        let auth = h.server.auth.as_ref().unwrap();
        let path = auth
            .state
            .path(super::super::state::flows::FLOW_KIND, &state.key());
        let (before, etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, super::super::state::flows::FLOW_BYTES)
            .await
            .unwrap();
        let before = blake3::hash(&before);
        wrong.set_path(&format!("/auth/connections/{}/callback", other.connection));
        let response = h
            .http
            .get(wrong)
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/-/sign-in?auth_error=sign_in_failed"
        );
        assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
        let (after, current_etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, super::super::state::flows::FLOW_BYTES)
            .await
            .unwrap();
        assert_eq!(blake3::hash(&after), before);
        assert_eq!(current_etag, etag);
        let response = h
            .http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/team/private");
        assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
        h.close().await;
    }
}

#[tokio::test]
async fn signup_requires_an_advertised_registration_prompt() {
    let h = Harness::new(false).await;
    assert_eq!(
        h.json("/auth/connections", "").await["items"][0]["can_sign_up"],
        false
    );
    let refused = h
        .http
        .get(format!(
            "{}/auth/connections/{}/login?sign_up=true",
            h.origin,
            h.initial_connection().await.connection
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        refused.headers()[header::LOCATION],
        "/-/sign-in?auth_error=sign_in_failed"
    );
    assert!(!refused.headers().contains_key(header::SET_COOKIE));
    let cookie = h.login().await;
    assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
    h.close().await;
}

#[tokio::test]
async fn browser_sign_in_enforces_membership_csrf_logout_and_rotated_signing_keys() {
    let h = Harness::new(false).await;
    let anonymous = h.json("/api/session", "").await;
    assert_eq!(anonymous["authenticated"], false);
    assert!(anonymous["account"].is_null());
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
    assert_eq!(session["account"], json!(h.account_id("alice-id").await));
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
    assert_eq!(session["mode"], "account");
    assert_eq!(session["user"]["issuer"], h.provider.issuer.as_str());
    assert_eq!(session["user"]["subject"], "4242");
    assert_eq!(session["user"]["name"], "Octo Cat");
    assert_eq!(session["account"], json!(h.account_id("4242").await));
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
        "/-/sign-in?auth_error=sign_in_failed"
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
        "/-/sign-in?auth_error=sign_in_failed"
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
            "/-/sign-in?auth_error=sign_in_failed",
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
            .get(format!(
                "{}/auth/connections/{}/login",
                h.origin,
                h.initial_connection().await.connection
            ))
            .query(&[("return_to", target)])
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/-/sign-in?auth_error=sign_in_failed",
            "{target}"
        );
        assert!(!response.headers().contains_key(header::SET_COOKIE));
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

#[tokio::test(flavor = "multi_thread")]
async fn private_git_discovery_challenges_before_credentials_and_admits_current_credentials() {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let token: serde_json::Value = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"private","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for path in [
        "/git/team/private.git/info/refs?service=git-upload-pack",
        "/team/private.git/info/refs?service=git-upload-pack",
    ] {
        let url = format!("{}{path}", h.origin);
        let challenge = h
            .http
            .get(&url)
            .header("git-protocol", "version=2")
            .send()
            .await
            .unwrap();
        assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            challenge.headers()[header::WWW_AUTHENTICATE],
            "Basic realm=\"Crab Git\", charset=\"UTF-8\""
        );
        let allowed = h
            .http
            .get(&url)
            .header("git-protocol", "version=2")
            .basic_auth("crab", token["token"].as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(
            allowed.headers()[header::CONTENT_TYPE],
            "application/x-git-upload-pack-advertisement"
        );
    }
    h.close().await;
}
