use super::*;
use crate::cells::{
    Address,
    directory::{
        LookupIdentities,
        identities::{self, preparation::Status},
    },
};
use serde_json::json;
use std::sync::atomic::Ordering;

async fn draft(h: &Harness) -> Uuid {
    let original = h.initial_connection().await;
    let connection = Uuid::now_v7();
    let actor = h.operator();
    let (status,_)=management::request(&h.server,"PUT",&format!("/internal/directory/platform-connections/{connection}"),json!({"actor":actor,"expected_version":0,"name":"Second browser connection","client":super::distinct_application(original.evidence.client),"reason":"Qualify a separate native connection through real OAuth"})).await;
    assert_eq!(status, StatusCode::OK);
    connection
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_tests_do_not_enroll_and_equal_claims_on_an_independent_connection_get_a_distinct_account()
 {
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let initial = h.initial_connection().await;
        let first = h.login_connection(initial.connection).await;
        let before = h.json("/api/session", &first).await;
        let connection = draft(&h).await;
        let subject = before["user"]["subject"].as_str().unwrap();
        let identity = identities::Identity {
            connection,
            identity: crate::cells::directory::IdentityKey {
                issuer: before["user"]["issuer"].as_str().unwrap().into(),
                subject: subject.into(),
            },
        };
        let cells = h.server.cells().unwrap();
        let binding = || {
            cells.query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
        };
        assert!(binding().await.unwrap().output.is_none());
        let (test, url) = h.start_connection_test(connection).await;
        let (callback, cookie) = h.begin_connection_test(&url).await;
        let replay = h.http.get(&url).send().await.unwrap();
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
        assert!(!replay.headers().contains_key(header::SET_COOKIE));

        let response = h
            .http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            !response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|value| value.to_str().unwrap().starts_with("crab_session="))
        );
        assert!(binding().await.unwrap().output.is_none());
        h.activate_tested_connection(connection, test).await;
        let second = h.login_connection(connection).await;
        let after = h.json("/api/session", &second).await;
        assert_eq!(before["user"], after["user"]);
        assert_ne!(before["account"], after["account"]);
        let account: Uuid = serde_json::from_value(after["account"].clone()).unwrap();
        assert_eq!(binding().await.unwrap().output.unwrap().account, account);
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
        assert!(
            h.json("/api/repos", &second).await["repositories"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_an_active_connection_denies_its_browser_session_pat_and_pending_callback_immediately()
 {
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let initial = h.initial_connection().await;
        let cookie = h.login().await;
        let token: Value = h
            .write(
                reqwest::Method::POST,
                "/api/personal-access-tokens",
                &cookie,
                json!({"name":"Connection retirement","scopes":["repo"],"expires_in_days":30}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let url = format!(
            "{}/git/team/private.git/info/refs?service=git-upload-pack",
            h.origin
        );
        assert_eq!(
            h.http
                .get(&url)
                .header("git-protocol", "version=2")
                .basic_auth("crab", token["token"].as_str())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let (callback, flow_cookie) = h.start_login().await;
        let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
        h.disable_connection(initial.connection).await;
        assert_eq!(
            h.json("/api/session", &cookie).await["authenticated"],
            false
        );
        assert_eq!(
            h.http
                .get(&url)
                .header("git-protocol", "version=2")
                .basic_auth("crab", token["token"].as_str())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let response = h
            .http
            .get(callback)
            .header(header::COOKIE, flow_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/-/sign-in?auth_error=sign_in_failed"
        );
        assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
        let response = h
            .http
            .get(format!(
                "{}/auth/connections/{}/login",
                h.origin, initial.connection
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/-/sign-in?auth_error=connection_unavailable"
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_client_test_cannot_exchange_or_record_evidence_and_a_replaced_draft_cannot_bind_a_browser()
 {
    let h = Harness::new(false).await;
    let connection = draft(&h).await;
    let (_test, url) = h.start_connection_test(connection).await;
    let (callback, cookie) = h.begin_connection_test(&url).await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    h.disable_connection(connection).await;
    let response = h
        .http
        .get(callback)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::LOCATION],
        "/-/sign-in?auth_error=sign_in_failed"
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    let (status, state) = management::request(
        &h.server,
        "GET",
        &format!("/internal/directory/platform-connections/{connection}/lifecycle"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(state["tested"].is_null());
    let other = draft(&h).await;
    let (_test, url) = h.start_connection_test(other).await;
    let initial = h.initial_connection().await;
    let mut client = initial.evidence.client;
    let crate::auth::connections::ClientConfig::Oidc { client_id, .. } = &mut client else {
        unreachable!()
    };
    *client_id = "replacement-client".into();
    let actor = h.operator();
    let (status,_)=management::request(&h.server,"PUT",&format!("/internal/directory/platform-connections/{other}"),json!({"actor":actor,"expected_version":1,"name":"Replaced candidate","client":client,"reason":"Fence the captured draft before public browser binding"})).await;
    assert_eq!(status, StatusCode::OK);
    let response = h.http.get(url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn advertised_response_issuer_is_checked_before_exchange_and_a_rejected_duplicate_does_not_consume_the_flow()
 {
    let h = Harness::new(false).await;
    h.provider.metadata.lock().await.insert(
        "authorization_response_iss_parameter_supported".into(),
        json!(true),
    );
    let initial = h.initial_connection().await;
    h.test_and_activate_connection(initial.connection).await;
    let (callback, cookie) = h.start_login().await;
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    let mut duplicate = Url::parse(&callback).unwrap();
    duplicate
        .query_pairs_mut()
        .append_pair("iss", &h.provider.issuer);
    let response = h
        .http
        .get(duplicate)
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    let response = h
        .http
        .get(callback)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()[header::LOCATION], "/team/private");
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    assert!(
        h.server
            .cells()
            .unwrap()
            .query::<Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .unwrap()
            .complete
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_control_hostname_cannot_bind_the_public_browser_test_cookie() {
    use axum::{Router, body::Body, extract::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let h = Harness::new(false).await;
    let connection = draft(&h).await;
    let actor = h.operator();
    let private_host = "control.internal.example";
    let response=crate::server::management::router(h.server.clone(),Router::new()).oneshot(
        Request::builder().method("POST")
            .uri(format!("http://{private_host}/internal/directory/platform-connections/{connection}/test"))
            .header(header::HOST,private_host).header(header::CONTENT_TYPE,"application/json")
            .body(Body::from(json!({"actor":actor,"expected_version":0,"expected_draft_version":1,"reason":"Begin provider qualification from a different private hostname"}).to_string())).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    let started: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let public = Url::parse(started["authorization_url"].as_str().unwrap()).unwrap();
    assert_ne!(public.host_str(), Some(private_host));
    assert_eq!(public.origin(), Url::parse(&h.origin).unwrap().origin());
    let response = h.http.get(public).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = super::cookie_pair(&response, "crab_login");
    assert!(
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .all(|v| !v.to_str().unwrap().contains("Domain="))
    );
    let authorized = h
        .http
        .get(response.headers()[header::LOCATION].to_str().unwrap())
        .send()
        .await
        .unwrap();
    let callback = authorized.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let exchanges = h.provider.exchanges.load(Ordering::SeqCst);
    let refused = h.http.get(&callback).send().await.unwrap();
    assert_eq!(
        refused.headers()[header::LOCATION],
        "/-/sign-in?auth_error=sign_in_failed"
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges);
    let completed = h
        .http
        .get(callback)
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::OK);
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), exchanges + 1);
    h.activate_tested_connection(
        connection,
        serde_json::from_value(started["test"].clone()).unwrap(),
    )
    .await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_original_source_fence_survives_real_login_without_creating_a_retained_origin() {
    use crate::cells::directory::{
        GetDirectoryRevision, IdentityKey, LookupAccounts, RegisterAccounts,
    };
    for github in [false, true] {
        let h = if github {
            Harness::new_github().await
        } else {
            Harness::new(false).await
        };
        let subject = if github {
            "7777"
        } else {
            "new-after-preparation"
        };
        let cells = h.server.cells().unwrap();
        let identity = IdentityKey {
            issuer: h
                .server
                .auth
                .as_ref()
                .unwrap()
                .original_client()
                .issuer()
                .into(),
            subject: subject.into(),
        };
        let revision = cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output;
        assert!(matches!(
            cells
                .command::<RegisterAccounts>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    vec![identity.clone()]
                )
                .await,
            Err(crate::cells::Error::Invalid(_))
        ));
        assert_eq!(
            cells
                .query::<GetDirectoryRevision>(Address::Directory, None, ())
                .await
                .unwrap()
                .output,
            revision
        );
        let cookie = h.login_identity(subject, "New verified user").await;
        let session = h.json("/api/session", &cookie).await;
        let account = h.account_id(subject).await;
        assert_eq!(session["account"], json!(account));
        assert_eq!(
            cells
                .query::<LookupAccounts>(Address::Directory, None, vec![identity.clone()])
                .await
                .unwrap()
                .output,
            vec![None]
        );
        assert_eq!(
            cells
                .query::<LookupIdentities>(Address::Directory, None, vec![account])
                .await
                .unwrap()
                .output,
            vec![None]
        );
        h.disable_connection(h.initial_connection().await.connection)
            .await;
        // Fixed identity lookup is not a claim of active session authority.
        assert_eq!(h.account_id(subject).await, account);
        assert_eq!(
            h.json("/api/session", &cookie).await["authenticated"],
            false
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_connection_test_uses_the_seeded_operator_after_repository_membership_is_removed() {
    let h = Harness::new(false).await;
    let actor = h.operator();
    let client = h.initial_connection().await.evidence.client;
    let catalog = h.server.catalog().unwrap();
    let previous = catalog.membership("team", "private").await.unwrap();
    assert!(
        previous
            .members
            .iter()
            .any(|member| member.account == actor)
    );
    let updated = catalog
        .set_members("team", "private", vec![], false)
        .await
        .unwrap();
    assert_eq!(updated.id, previous.repository_id);
    let (document, _) = crate::catalog::CatalogStore::new(catalog.root().clone())
        .load()
        .await
        .unwrap();
    let retained = document
        .repositories
        .iter()
        .find(|record| record.id == updated.id)
        .unwrap();
    assert_eq!(
        (retained.owner.as_str(), retained.name.as_str()),
        ("team", "private")
    );
    assert!(retained.members.is_empty());
    assert_eq!(
        retained.application,
        crate::catalog::RepositoryApplicationState::EmptyCellPending
    );
    h.server.install_catalog(document).await.unwrap();
    assert!(h.server.repositories.by_id(updated.id).is_none());
    let runtime = h
        .configure_connection(super::distinct_application(client))
        .await;
    let receipt = h
        .server
        .cells()
        .unwrap()
        .query::<crate::cells::directory::connections::platform::lifecycle::GetTestReceipt>(
            Address::Directory,
            None,
            crate::cells::directory::connections::platform::lifecycle::TestKey {
                connection: runtime.connection,
                test: runtime.test,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(receipt.actor, actor);
    assert_eq!(h.operator(), actor);
    assert_ne!(runtime.connection, h.initial_connection().await.connection);
    h.close().await;
}
