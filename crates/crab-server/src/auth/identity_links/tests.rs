use super::*;
use crate::{
    app::mutation_identity,
    cells::directory::{
        GetDirectoryRevision,
        connections::{ClaimConnection, ConnectionClaim},
        identities::{Identity, OperatorChange, OperatorSetBinding, Outcome},
    },
    tests::http::Harness,
};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};

const PATH: &str = "/api/account/identities";

#[tokio::test(flavor = "multi_thread")]
async fn real_browser_identity_lists_are_self_only_redacted_and_read_only() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let alice_id = h.account_id("alice-id").await;
    let bob = h.login_identity("bob-id", "Bob").await;
    let cells = h.server.cells().unwrap();
    let before = cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let first = h.json(PATH, &alice).await;
    let second = h.json(PATH, &bob).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    assert_eq!(first["items"][0]["current"], true);
    assert_eq!(first["items"][0]["connection"]["protocol"], "oidc");
    assert_eq!(first["items"][0]["connection"]["active"], true);
    assert_eq!(first["next"], Value::Null);
    let account_text = alice_id.to_string();
    for forbidden in [
        "issuer",
        "subject",
        "alice-id",
        "bob-id",
        "client_id",
        "secret",
        "snapshot_digest",
        account_text.as_str(),
    ] {
        assert!(!first.to_string().contains(forbidden), "{forbidden}");
    }
    assert_eq!(
        cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        before
    );
    let response = h
        .http
        .get(format!(
            "{}{PATH}?account={}",
            h.origin,
            h.account_id("bob-id").await
        ))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    for query in [
        format!("{PATH}?after={}", Uuid::nil()),
        format!("{PATH}?after=not-a-uuid"),
    ] {
        assert_eq!(
            h.http
                .get(format!("{}{query}", h.origin))
                .header(header::COOKIE, &alice)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filtering_a_whole_tenant_page_keeps_the_scanned_cursor_and_reaches_the_later_platform_identity()
 {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let account = h.account_id("alice-id").await;
    let initial = h.json(PATH, &cookie).await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cells = h.server.cells().unwrap();
    // These are explicit private native reservations, not tenant login proof.
    // The public list must neither expose them nor lose its place after filtering.
    for n in 0..51 {
        let connection = Uuid::now_v7();
        cells
            .command::<ClaimConnection>(
                Address::Directory,
                mutation_identity().unwrap(),
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant {
                        tenant: Uuid::now_v7(),
                    },
                },
            )
            .await
            .unwrap();
        let outcome = cells
            .command::<OperatorSetBinding>(
                Address::Directory,
                mutation_identity().unwrap(),
                OperatorChange {
                    actor: account,
                    connection_version: 1,
                    account,
                    identity: Identity {
                        connection,
                        identity: crate::cells::directory::IdentityKey {
                            issuer: "https://tenant-identity.example".into(),
                            subject: format!("tenant-subject-{n}"),
                        },
                    },
                    expected_version: 0,
                    active: true,
                    reason: "Model an explicit private tenant reservation for filtered paging"
                        .into(),
                },
            )
            .await
            .unwrap()
            .output;
        assert!(matches!(outcome, Outcome::Applied(_)));
    }
    h.login_bound_account(account, "later-platform-method", "Alice alias")
        .await;
    let first = h.json(&format!("{PATH}?after={initial}"), &cookie).await;
    assert_eq!(first["items"], json!([]));
    let next = first["next"].as_str().unwrap();
    let last = h.json(&format!("{PATH}?after={next}"), &cookie).await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["current"], false);
    assert_eq!(last["items"][0]["connection"]["protocol"], "oidc");
    assert_eq!(last["next"], Value::Null);
    assert!(!last.to_string().contains("tenant-identity"));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ambient_or_noninteractive_credentials_cannot_list_private_account_identities() {
    let h = Harness::with_ci_key("identity-list-credential-refusal").await;
    let cookie = h.login().await;
    let token = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            &cookie,
            json!({"name":"api client","scopes":["repo"],"expires_in_days":1}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let git = h
        .write(
            Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"private","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    for request in [
        h.http.get(format!("{}{PATH}", h.origin)),
        h.http
            .get(format!("{}{PATH}", h.origin))
            .bearer_auth(token["token"].as_str().unwrap()),
        h.http
            .get(format!("{}{PATH}", h.origin))
            .basic_auth("crab", git["token"].as_str()),
    ] {
        let response = request.send().await.unwrap();
        assert!(!response.status().is_success());
        assert!(
            !response
                .text()
                .await
                .unwrap()
                .contains("Fixture original connection")
        );
    }
    let s3 = h
        .write(
            Method::POST,
            "/api/s3-access-keys",
            &cookie,
            json!({"name":"s3 client","scope":"read","expires_in_days":1}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let (_, principal) = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .s3_credential(s3["access_key_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        list(
            State(h.server.clone()),
            Extension(principal),
            Query(ListQuery { after: None })
        )
        .await,
        Err(AuthError::Invalid)
    ));
    h.close().await;
    let local = Harness::local().await;
    assert!(
        !local
            .http
            .get(format!("{}{PATH}", local.origin))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    local.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_an_independent_issuer_never_makes_its_old_fixed_method_a_usable_proof_choice() {
    use crate::{
        auth::connections::ClientConfig,
        cells::directory::identities::LookupIdentity,
        tests::http::{management, start_provider},
    };
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let account = h.account_id("alice-id").await;
    let connection = h
        .configure_connection(crate::tests::http::distinct_application(
            h.initial_connection().await.evidence.client,
        ))
        .await;
    let identity = Identity {
        connection: connection.connection,
        identity: crate::cells::directory::IdentityKey {
            issuer: connection.evidence.client.issuer().into(),
            subject: "reserved-external-identity".into(),
        },
    };
    let cells = h.server.cells().unwrap();
    let Outcome::Applied(binding) = cells
        .command::<OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            OperatorChange {
                actor: account,
                connection_version: connection.draft_version,
                account,
                identity: identity.clone(),
                expected_version: 0,
                active: true,
                reason: "Model an explicitly approved fixed external method".into(),
            },
        )
        .await
        .unwrap()
        .output
    else {
        panic!("fixture binding refused")
    };
    let before = h.json(PATH, &cookie).await;
    assert_eq!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(binding.id))
            .unwrap()["connection"]["active"],
        true
    );
    let (provider, task) = start_provider(0).await;
    let (status,_)=management::request(&h.server,"PUT",&format!("/internal/directory/platform-connections/{}",connection.connection),json!({"actor":account,"expected_version":connection.draft_version,"name":"Replacement issuer","client":ClientConfig::Oidc{issuer:provider.issuer.clone(),client_id:"replacement-client".into(),client_secret_file:None},"reason":"Replace the independent registration without retargeting old identities"})).await;
    assert_eq!(status, StatusCode::OK);
    let replacement = h.test_and_activate_connection(connection.connection).await;
    assert_eq!(replacement.evidence.client.issuer(), provider.issuer);
    let page = h.json(PATH, &cookie).await;
    let old = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(binding.id))
        .unwrap();
    assert_eq!(old["active"], true);
    assert_eq!(old["connection"]["active"], false);
    assert_eq!(
        cells
            .query::<LookupIdentity>(Address::Directory, None, identity)
            .await
            .unwrap()
            .output,
        Some(binding)
    );
    h.close().await;
    task.abort();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn original_scim_deactivation_changes_method_eligibility_without_retiring_an_independent_parent()
 {
    use crate::tests::http::{TEST_SCIM_TOKEN, credential_authority::independent_connection};
    let h = Harness::scim().await;
    let user = h
        .http
        .post(format!("{}/scim/v2/Users", h.origin))
        .bearer_auth(TEST_SCIM_TOKEN)
        .header(header::CONTENT_TYPE, "application/scim+json")
        .json(&json!({
            "schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],
            "externalId":"alice-id", "userName":"alice@example.test"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let original_cookie = h.login().await;
    let account = h.account_id("alice-id").await;
    let auth = h.server.auth.as_ref().unwrap();
    let identity = auth.original_identity("alice-id").await.unwrap();
    let cells = h.server.cells().unwrap();
    let binding = cells
        .query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    let headers =
        axum::http::HeaderMap::from_iter([(header::COOKIE, original_cookie.parse().unwrap())]);
    let original_principal = auth.principal(&headers).await.unwrap();
    let connection = independent_connection(
        &h,
        account,
        &original_principal.user_session().unwrap().identity,
    )
    .await;
    let cookie = h.login_connection(connection).await;
    assert_eq!(
        h.json("/api/session", &cookie).await["account"],
        json!(account)
    );
    let row = |page: &Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == json!(binding.id))
            .unwrap()
            .clone()
    };
    assert_eq!(
        row(&h.json(PATH, &cookie).await)["connection"]["active"],
        true
    );
    let resource = format!(
        "{}/scim/v2/Users/{}",
        h.origin,
        user["id"].as_str().unwrap()
    );
    for active in [false, true] {
        let changed = h
            .http
            .patch(&resource)
            .bearer_auth(TEST_SCIM_TOKEN)
            .header(header::CONTENT_TYPE, "application/scim+json")
            .json(&json!({
                "schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
                "Operations":[{"op":"replace","path":"active","value":active}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(changed.status(), StatusCode::OK);
        let before = cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output;
        let page = h.json(PATH, &cookie).await;
        let original = row(&page);
        assert_eq!(original["active"], true);
        assert_eq!(original["connection"]["active"], active);
        let sources: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|identity| {
                identity["active"] == true
                    && identity["connection"]["active"] == true
                    && identity["connection"]["protocol"] == "oidc"
            })
            .map(|identity| identity["id"].clone())
            .collect();
        assert_eq!(sources.contains(&json!(binding.id)), active);
        if !active {
            let request = Uuid::now_v7();
            let refused = h
                .write(
                    Method::POST,
                    PATH,
                    &cookie,
                    json!({
                        "request_id": request,
                        "source_binding": binding.id,
                        "target_connection": connection,
                    }),
                )
                .await;
            assert_eq!(refused.status(), StatusCode::FORBIDDEN);
            assert_eq!(
                refused.json::<Value>().await.unwrap()["error"]["code"],
                "account_suspended"
            );
            let state = crate::auth::OAuthState::for_locator(
                storage::locator(auth, account, request).unwrap(),
            );
            assert!(storage::read(auth, state.key()).await.unwrap().is_none());
        }
        assert_eq!(
            cells
                .query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
                .await
                .unwrap()
                .output,
            Some(binding.clone())
        );
        assert_eq!(
            cells
                .query::<GetDirectoryRevision>(Address::Directory, None, ())
                .await
                .unwrap()
                .output,
            before
        );
        assert_eq!(h.json("/api/session", &cookie).await["authenticated"], true);
        assert!(!auth.account_state(account).await.unwrap().suspended);
    }
    assert_eq!(
        h.json("/api/session", &original_cookie).await["authenticated"],
        false
    );

    // An unreadable original policy must fail the list, never become an
    // unavailable identity choice while this independent session stays valid.
    let path = auth
        .state
        .provisioning_path(&identity.identity.issuer, &identity.identity.subject);
    let (body, version) = auth
        .state
        .store
        .get_with_etag_bounded(&path, 1024)
        .await
        .unwrap();
    let unreadable = auth
        .state
        .store
        .update(&path, bytes::Bytes::from_static(b"{"), version)
        .await
        .unwrap();
    let refused = h
        .http
        .get(format!("{}{PATH}", h.origin))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"]["code"],
        "identity_unavailable"
    );
    auth.state
        .store
        .update(&path, body, unreadable)
        .await
        .unwrap();
    let state = auth.account_state(account).await.unwrap();
    auth.set_account_suspended(account, state.revision, true)
        .await
        .unwrap();
    assert_eq!(
        h.json("/api/session", &cookie).await["authenticated"],
        false
    );
    h.close().await;
}
