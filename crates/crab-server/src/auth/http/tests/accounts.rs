use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn retained_credentials_cannot_borrow_grants_when_their_account_row_is_missing() {
    use crate::cells::{
        Address,
        directory::{
            AccountsExist, LookupIdentities, LookupProfiles, identities, testing::RemoveAccountRow,
        },
    };
    use reqwest::Method;
    use serde_json::Value;
    let h = Harness::with_ci_key("account-admission").await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let catalog = h.server.catalog().unwrap();
    let native = h.server.cells().unwrap();
    *h.provider.mode.lock().await = "outsider".into();
    let cookie = h.login().await;
    let session = h.json("/api/session", &cookie).await;
    let account = serde_json::from_value(session["account"].clone()).unwrap();
    assert_eq!(
        native
            .query::<LookupIdentities>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    assert!(
        native
            .query::<LookupProfiles>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output[0]
            .is_none()
    );
    let mut members = h.server.repositories.values()[0].config.members.clone();
    members.push(crate::RepositoryMember {
        account,
        name: "Retained owner".into(),
        access: crate::RepositoryAccess::Admin,
    });
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let route = "/api/repos/team/private/members";
    assert!(h.json(route, &cookie).await["members"].is_array());
    let issued: Value = h
        .write(
            Method::POST,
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
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let binding_id = principal.identity_context().unwrap().binding.id;
    let before = native
        .query::<identities::GetBinding>(Address::Directory, None, binding_id)
        .await
        .unwrap()
        .output
        .unwrap();
    let record_path = auth.state.path(
        "connection-sessions",
        &principal.user_session().unwrap().session_key,
    );
    let record = auth
        .state
        .store
        .get_with_etag_bounded(&record_path, 128 * 1024)
        .await
        .unwrap()
        .0;
    let catalog_before = catalog.load().await.unwrap().0;
    let retained = native
        .command::<RemoveAccountRow>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            binding_id,
        )
        .await
        .unwrap()
        .output;
    assert_eq!(retained, before);
    assert_eq!(
        native
            .query::<identities::GetBinding>(Address::Directory, None, binding_id)
            .await
            .unwrap()
            .output,
        Some(before)
    );
    assert_eq!(
        native
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output,
        vec![false]
    );
    assert!(!auth.principal(&headers).await.unwrap().authenticated());
    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    // A retired session receives the ordinary anonymous representation:
    // membership stays hidden while the public-only catalog remains readable.
    for (path, expected) in [
        (route, StatusCode::NOT_FOUND),
        ("/api/repos", StatusCode::OK),
        ("/api/personal-access-tokens", StatusCode::UNAUTHORIZED),
        ("/api/s3-access-keys", StatusCode::UNAUTHORIZED),
    ] {
        let response = h
            .http
            .get(format!("{}{path}", h.origin))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
        if path == "/api/repos" {
            let public: Value = response.json().await.unwrap();
            let repositories = public["repositories"].as_array().unwrap();
            assert!(!repositories.is_empty());
            assert!(
                repositories
                    .iter()
                    .all(|repo| repo["visibility"] == "public")
            );
        }
    }
    assert_eq!(
        h.write(
            Method::POST,
            "/api/repos/creation",
            &cookie,
            json!({"request_id":uuid::Uuid::now_v7(),"name":"must-not-publish","description":""})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        h.http
            .get(format!(
                "{}/git/team/private.git/info/refs?service=git-upload-pack",
                h.origin
            ))
            .basic_auth("crab", issued["token"].as_str())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(catalog.load().await.unwrap().0, catalog_before);
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&record_path, 128 * 1024)
            .await
            .unwrap()
            .0,
        record
    );
    assert_eq!(
        native
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await
            .unwrap()
            .output,
        vec![false]
    );
    assert_eq!(
        h.json("/api/session", &original).await["authenticated"],
        true
    );
    h.close().await;
}

#[tokio::test]
async fn account_preferences_follow_the_session_uuid_across_distinct_login_provenance() {
    use reqwest::Method;
    use serde_json::Value;

    let h = Harness::new(false).await;
    let original = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, original.parse().unwrap());
    let account = auth
        .principal(&headers)
        .await
        .unwrap()
        .account_id()
        .unwrap();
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
    let linked = h
        .login_bound_account(account, "another-login-subject", "Another login")
        .await;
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
async fn verified_oidc_and_github_relogin_reuses_the_native_binding_without_adding_an_origin() {
    use crate::cells::{
        Address,
        directory::{LookupIdentities, identities},
    };
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let initial = h.initial_connection().await;
        let independent = h.configure_connection(initial.evidence.client).await;
        let auth = h.server.auth.as_ref().unwrap();
        let mut previous = None;
        for _ in 0..2 {
            let cookie = h.login_connection(independent.connection).await;
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            let principal = auth.principal(&headers).await.unwrap();
            let account = principal.account_id().unwrap();
            let binding = h
                .server
                .cells()
                .unwrap()
                .query::<identities::LookupIdentity>(
                    Address::Directory,
                    None,
                    identities::Identity {
                        connection: independent.connection,
                        identity: crate::cells::directory::IdentityKey {
                            issuer: independent.evidence.client.issuer().into(),
                            subject: if github { "4242" } else { "alice-id" }.into(),
                        },
                    },
                )
                .await
                .unwrap()
                .output
                .unwrap();
            assert_eq!(binding.account, account);
            assert_eq!(
                h.server
                    .cells()
                    .unwrap()
                    .query::<LookupIdentities>(Address::Directory, None, vec![account])
                    .await
                    .unwrap()
                    .output,
                vec![None]
            );
            if let Some(previous) = previous {
                assert_eq!(account, previous);
            }
            previous = Some(account);
        }
        h.close().await;
    }
}
