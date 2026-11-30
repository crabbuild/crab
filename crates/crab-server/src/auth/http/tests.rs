use crate::tests::http::Harness;
use crate::tests::http::start_provider;
use axum::http::StatusCode;
use axum::http::header;
use serde_json::json;
use std::sync::atomic::Ordering;

#[tokio::test(flavor = "multi_thread")]
async fn retained_credentials_cannot_borrow_grants_when_their_account_is_missing() {
    use crate::cells::{Address, directory::GetDirectoryRevision};
    use reqwest::Method;
    use std::sync::{Arc, atomic::AtomicBool};
    use uuid::Uuid;

    let h = Harness::with_ci_key("account-admission").await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let catalog = h.server.catalog().unwrap();
    let seed = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap()
        .id;
    // Creation refreshes routing from ready records; publish the initialized
    // fixture seed so that refresh cannot discard the later Git control.
    catalog.mark_cell_ready(seed).await.unwrap();
    let route = "/api/repos/team/private/members";
    assert_eq!(
        h.http
            .get(format!("{}{route}", h.origin))
            .header(header::COOKIE, &original)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    h.choose_username(&original, "account-owner").await;
    let personal: serde_json::Value = h
        .write(
            Method::POST,
            "/api/repos/creation",
            &original,
            json!({"request_id":Uuid::now_v7(),"name":"recovered","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repository = personal["id"].as_str().unwrap();
    let visibility = format!("/api/repositories/{repository}/visibility");
    let transfer = format!("/api/repositories/{repository}/transfer");
    let setting = h.json(&visibility, &original).await;
    assert_eq!(setting["can_change"], true);
    assert_eq!(h.json(&transfer, &original).await["can_transfer"], true);
    let before = catalog.load().await.unwrap().0;
    let cells = h.server.cells().unwrap();
    let revision = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let identity = auth.principal(&headers).await.identity().unwrap();
    // A retained credential can outlive its Directory account after recovery.
    // Keep valid durable session/marker records and write-capable provenance;
    // the missing UUID alone must prevent resource and credential authority.
    let token = "retained-missing-account";
    let session = Arc::new(super::super::Session {
        account: Uuid::now_v7(),
        identity,
        groups: Vec::new(),
        csrf: "missing-account-csrf".into(),
        expires_at: super::super::now_epoch().unwrap() + 60,
        session_key: super::super::key(token),
        revoked: AtomicBool::new(false),
    });
    auth.store_session(Arc::clone(&session)).await.unwrap();
    let cookie = format!("{}={token}", auth.cookie_name(false));
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    assert_eq!(
        auth.principal(&headers).await.account_id(),
        Some(session.account)
    );
    for path in [
        route,
        "/api/repos",
        visibility.as_str(),
        transfer.as_str(),
        "/api/repository-transfers/incoming",
    ] {
        assert_eq!(
            h.http
                .get(format!("{}{path}", h.origin))
                .header(header::COOKIE, &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        h.write(
            Method::PUT,
            &visibility,
            &cookie,
            json!({"version":setting["setting"]["version"],"value":"public","confirmation":"account-owner/recovered"}),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(catalog.load().await.unwrap().0, before);
    for (path, input) in [
        (
            "/api/personal-access-tokens",
            json!({"name":"Retained client","scopes":["repo"]}),
        ),
        (
            "/api/s3-access-keys",
            json!({"name":"Retained client","scope":"write"}),
        ),
    ] {
        assert_eq!(
            h.http
                .get(format!("{}{path}", h.origin))
                .header(header::COOKIE, &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        assert_eq!(
            h.write(Method::POST, path, &cookie, input).await.status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        assert_eq!(
            h.write(
                Method::DELETE,
                &format!("{path}/{}", Uuid::now_v7()),
                &cookie,
                json!(null)
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let git_token = "retained-missing-account-git";
    auth.store_git_token(
        super::super::key(git_token),
        Arc::new(super::super::GitToken {
            repository_id: repository.id,
            session,
            owner: "team".into(),
            repository: "private".into(),
            access: crate::RepositoryAccess::Read,
            close_related_issues: false,
            revoked: AtomicBool::new(false),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        h.http
            .get(format!(
                "{}/git/team/private.git/info/refs?service=git-upload-pack",
                h.origin
            ))
            .basic_auth("crab", Some(git_token))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        revision
    );
    assert_eq!(
        h.http
            .get(format!("{}{route}", h.origin))
            .header(header::COOKIE, &original)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    h.close().await;
}

#[tokio::test]
async fn account_preferences_follow_the_session_uuid_across_distinct_login_provenance() {
    use reqwest::Method;
    use serde_json::Value;
    use std::sync::{Arc, atomic::AtomicBool};

    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let account = auth.principal(&headers).await.account_id().unwrap();
    let profile: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &original,
            json!({"request_id":uuid::Uuid::now_v7(),"handle":"alice","name":"Alice"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.write(
        Method::POST,
        "/api/repos/creation",
        &original,
        json!({"request_id":uuid::Uuid::now_v7(),"name":"profile-data","description":""}),
    )
    .await
    .error_for_status()
    .unwrap();
    let renamed: Value = h
        .write(
            Method::PATCH,
            "/api/profile",
            &original,
            json!({"version":1,"handle":"alice-renamed","name":"Alice"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    // A controlled session isolates account ownership from login provenance.
    // Provider linking itself still needs its independent fresh-proof flow.
    let token = "distinct-preference-session";
    auth.store_session(Arc::new(super::super::Session {
        account,
        identity: super::super::Identity {
            issuer: auth.issuer().into(),
            subject: "another-login-subject".into(),
            name: "Another login".into(),
        },
        groups: Vec::new(),
        csrf: "preference-csrf".into(),
        expires_at: super::super::now_epoch().unwrap() + 60,
        session_key: super::super::key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    let linked = format!("{}={token}", auth.cookie_name(false));
    assert_eq!(h.json("/api/profile", &linked).await["profile"], renamed);
    let edited: Value = h
        .write(
            Method::PATCH,
            "/api/profile",
            &linked,
            json!({"version":2,"handle":"alice","name":"Alice linked login"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited["id"], profile["id"]);
    assert_eq!(h.json("/api/profile", &original).await["profile"], edited);
    let avatar = json!({"variant":"beam","seed":"Alice","colors":["#123456"]});
    let reply = format!("/api/profile/saved-replies/{}", uuid::Uuid::now_v7());
    let filter = json!({
        "id":uuid::Uuid::now_v7(),"name":"Reviews","criteria":{"view":"unread","kind":"pull"}
    });
    let saved_filter: Value = h
        .write(
            Method::PUT,
            "/api/notifications/filters",
            &original,
            json!({"revision":0,"change":{"kind":"save","filter":filter}}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        h.json("/api/notifications/filters", &linked).await,
        saved_filter
    );
    for (route, body) in [
        ("/api/profile/avatar", json!({"avatar":avatar})),
        (
            "/api/profile/review-availability",
            json!({"version":0,"choice":"until_cleared"}),
        ),
        (
            reply.as_str(),
            json!({"version":0,"title":"Reply","body":"Hello"}),
        ),
        (
            "/api/notifications/filters",
            json!({"revision":1,"change":{"kind":"delete","id":filter["id"]}}),
        ),
    ] {
        h.write(Method::PUT, route, &linked, body)
            .await
            .error_for_status()
            .unwrap();
    }
    for route in [
        "/api/profile",
        "/api/profile/avatar",
        "/api/profile/review-availability",
        "/api/profile/saved-replies",
        "/api/notifications/filters",
    ] {
        assert_eq!(
            h.json(route, &original).await,
            h.json(route, &linked).await,
            "{route}"
        );
    }
    assert_eq!(h.json("/api/session", &linked).await["avatar"], avatar);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_oidc_and_github_logins_register_the_same_stable_account_on_relogin() {
    for github in [false, true] {
        let h = Harness::new_unprepared(github, github).await;
        h.server
            .cells()
            .unwrap()
            .initialize(crate::cells::Address::Directory)
            .await
            .unwrap();
        let auth = h.server.auth.as_ref().unwrap();
        let mut account = None;
        for _ in 0..2 {
            let cookie = h.login().await;
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            let principal = auth.principal(&headers).await;
            let current = principal.account_id().unwrap();
            assert!(!current.is_nil());
            let registered = h
                .server
                .cells()
                .unwrap()
                .query::<crate::cells::directory::LookupAccounts>(
                    crate::cells::Address::Directory,
                    None,
                    vec![crate::cells::directory::IdentityKey {
                        issuer: auth.issuer().into(),
                        subject: if github { "4242" } else { "alice-id" }.into(),
                    }],
                )
                .await
                .unwrap()
                .output;
            assert_eq!(registered, vec![Some(current)]);
            if let Some(previous) = account {
                assert_eq!(current, previous);
            }
            account = Some(current);
        }
        h.close().await;
    }
}

#[tokio::test]
async fn shared_flow_cannot_exchange_a_code_through_another_replicas_login_client() {
    for github in [false, true] {
        let store =
            crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
        let original = Harness::new_with_store(github, github, store.clone()).await;
        let auth = original.server.auth.as_ref().unwrap();
        let mut config = auth.config.clone();
        config.client_id.push_str("-replacement");
        // This probes the durable guard, not a second deployable source. A
        // different client cannot certify the original resource namespace.
        let secret_file = config.client_secret_file.as_ref().map(|_| {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), "fixture-only-secret\r\n").unwrap();
            file
        });
        config.client_secret_file = secret_file.as_ref().map(|file| file.path().to_owned());
        let catalog = original.server.catalog().unwrap();
        let replacement = super::super::Authentication::new(config, catalog.root())
            .await
            .unwrap();
        let (callback, cookie) = original.start_login().await;
        let url = url::Url::parse(&callback).unwrap();
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .map(|(_, value)| value.into_owned())
            .unwrap();
        let key = super::super::key(&state);
        let path = auth.state.path("flows", &key);
        let (before, etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, 64 * 1024)
            .await
            .unwrap();
        let before = blake3::hash(&before);
        assert!(matches!(
            replacement.take_flow(key).await,
            Err(super::super::AuthError::Invalid)
        ));
        let (after, current_etag) = auth
            .state
            .store
            .get_with_etag_bounded(&path, 64 * 1024)
            .await
            .unwrap();
        assert_eq!(blake3::hash(&after), before);
        assert_eq!(current_etag, etag);
        assert_eq!(original.provider.exchanges.load(Ordering::SeqCst), 0);
        let response = original
            .http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/team/private");
        let session_cookie = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .find(|value| value.starts_with("crab_session="))
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(
            original.json("/api/session", session_cookie).await["authenticated"],
            true
        );
        assert_eq!(original.provider.exchanges.load(Ordering::SeqCst), 1);
        original.close().await;
    }
}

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
    assert_eq!(session["mode"], "github");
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
