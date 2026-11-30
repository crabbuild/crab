use super::*;
use axum::{body::Body, extract::Request, http::StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn request(
    server: &Arc<Server>,
    method: &str,
    path: &str,
    input: Value,
) -> (StatusCode, Value) {
    let response = crate::server::management::router(Arc::clone(server), Router::new())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn private_tenant_bootstrap_and_membership_changes_have_visible_native_results() {
    let server = crate::tests::server::fixture().await;
    let tenant = Uuid::now_v7();
    let root = format!("/internal/tenants/{tenant}");
    let input =
        json!({"owner":{"issuer":"urn:crab:local","subject":"operator"},"name":"Private team"});
    let (status, created) = request(&server, "POST", &root, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor = created["administrator"].as_str().unwrap();
    let (status, read) = request(
        &server,
        "GET",
        &format!("{root}?actor={actor}"),
        Value::Null,
    )
    .await;
    assert_eq!((status, read), (StatusCode::OK, created["tenant"].clone()));
    let (_, repeated) = request(&server, "POST", &root, input).await;
    assert_eq!(repeated, created);
    let (status, invalid) = request(
        &server,
        "PUT",
        &format!("{root}/accounts/{actor}"),
        json!({"actor":actor,"expected_version":1,"active":false,"administrator":true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    let (status, audit) = request(
        &server,
        "GET",
        &format!("{root}/audit?actor={actor}"),
        Value::Null,
    )
    .await;
    assert_eq!(
        (status, audit["items"].as_array().unwrap().len()),
        (StatusCode::OK, 1)
    );
    let (status, _) = request(
        &server,
        "GET",
        &format!("{root}?actor={}", Uuid::now_v7()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn binding_requires_both_authorities_and_cannot_move_an_organization() {
    let server = crate::tests::server::fixture().await;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let organization = Uuid::now_v7();
    let mut administrators = Vec::new();
    for (id, subject) in [(first, "first"), (second, "second")] {
        let (status, created) = request(
            &server,
            "POST",
            &format!("/internal/tenants/{id}"),
            json!({"owner":{"issuer":"urn:crab:local","subject":subject},"name":"Private tenant"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        administrators.push(created["administrator"].as_str().unwrap().to_owned());
    }
    let (alice, bob) = (&administrators[0], &administrators[1]);
    let (status, created) = request(
        &server,
        "POST",
        &format!("/internal/organizations/{organization}"),
        json!({"owner":{"issuer":"urn:crab:local","subject":"first"},"name":"Bound organization"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let first_path = format!("/internal/tenants/{first}/organizations/{organization}");
    let second_path = format!("/internal/tenants/{second}/organizations/{organization}");
    for path in [&first_path, &second_path] {
        let (status, denied) = request(&server, "POST", path, json!({"actor":bob})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    }
    let (status, bound) = request(&server, "POST", &first_path, json!({"actor":alice})).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    let (_, repeated) = request(&server, "POST", &first_path, json!({"actor":alice})).await;
    assert_eq!(repeated, bound);
    let (status, read) = request(
        &server,
        "GET",
        &format!("{first_path}?actor={alice}"),
        Value::Null,
    )
    .await;
    assert_eq!((status, read), (StatusCode::OK, bound));
    let (status, changed) = request(
        &server,
        "PUT",
        &format!("/internal/tenants/{second}/accounts/{alice}"),
        json!({"actor":bob,"expected_version":0,"active":true,"administrator":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let (status, conflict) = request(&server, "POST", &second_path, json!({"actor":alice})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    let (status, _) = request(
        &server,
        "GET",
        &format!("{second_path}?actor={alice}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_drafts_have_one_tenant_owner_and_versioned_visible_updates() {
    let server = crate::tests::server::fixture().await;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let mut administrators = Vec::new();
    for (tenant, subject) in [(first, "first"), (second, "second")] {
        let (status, created) = request(
            &server,
            "POST",
            &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":"urn:crab:local","subject":subject},"name":"Tenant"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        administrators.push(created["administrator"].clone());
    }
    let path = format!("/internal/tenants/{first}/connections/{connection}");
    let input = json!({"actor":administrators[0],"expected_version":0,"name":"Work SSO","client":{"protocol":"oidc","issuer":"https://identity.test/tenant","client_id":"crab"}});
    let mut invalid = input.clone();
    invalid["client"]["issuer"] = json!("http://identity.test/tenant");
    let (status, rejected) = request(&server, "PUT", &path, invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    let reservation = server
        .cells()
        .unwrap()
        .query::<crate::cells::directory::connections::GetConnectionOwner>(
            Address::Directory,
            None,
            connection,
        )
        .await
        .unwrap();
    assert!(reservation.output.is_none());
    let (status, created) = request(&server, "PUT", &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["version"], 1);
    let (status, read) = request(
        &server,
        "GET",
        &format!("{path}?actor={}", administrators[0].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!((status, read), (StatusCode::OK, created));
    let (status, _) = request(&server, "PUT", &path, input.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let mut competing = input.clone();
    competing["actor"] = administrators[1].clone();
    let (status, _) = request(
        &server,
        "PUT",
        &format!("/internal/tenants/{second}/connections/{connection}"),
        competing,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let mut edited = input;
    edited["expected_version"] = json!(1);
    edited["client"]["client_id"] = json!("replacement-client");
    let (status, updated) = request(&server, "PUT", &path, edited).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["version"], 2);
    let (status, events) = request(
        &server,
        "GET",
        &format!(
            "/internal/tenants/{first}/audit?actor={}",
            administrators[0].as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        events["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["action"]["kind"] == "connection_draft_changed")
            .count(),
        2
    );
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_mapping_checks_connection_revision_and_cannot_retarget_an_identity() {
    let server = crate::tests::server::fixture().await;
    let tenant = Uuid::now_v7();
    let connection = Uuid::now_v7();
    let (status, created) = request(
        &server,
        "POST",
        &format!("/internal/tenants/{tenant}"),
        json!({"owner":{"issuer":"urn:crab:local","subject":"alice"},"name":"Tenant"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor = created["administrator"].clone();
    let connection_path = format!("/internal/tenants/{tenant}/connections/{connection}");
    let draft = json!({"actor":actor,"expected_version":0,"name":"SSO","client":{"protocol":"oidc","issuer":"https://identity.test","client_id":"crab"}});
    let (status, created) = request(&server, "PUT", &connection_path, draft.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let root = "/internal/directory/identity-bindings";
    let registered = server
        .cells()
        .unwrap()
        .command::<RegisterAccounts>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            vec![IdentityKey {
                issuer: "urn:crab:local".into(),
                subject: "bob".into(),
            }],
        )
        .await
        .unwrap()
        .output;
    let input = json!({"actor":actor,"connection_version":1,"account":actor,"identity":{"connection":connection,"identity":{"issuer":"https://identity.test","subject":"upstream-alice"}},"expected_version":0,"active":true,"reason":"Explicit retained-account migration"});
    let lookup_path = format!("{root}/lookup");
    let identity = input["identity"].clone();
    let (status, absent) = request(&server, "POST", &lookup_path, identity.clone()).await;
    assert_eq!((status, absent), (StatusCode::OK, Value::Null));
    let mut denied = input.clone();
    denied["actor"] = json!(registered[0]);
    let (status, _) = request(&server, "POST", root, denied).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut wrong_issuer = input.clone();
    wrong_issuer["identity"]["identity"]["issuer"] = json!("https://another-issuer.test");
    let (status, _) = request(&server, "POST", root, wrong_issuer).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, mapped) = request(&server, "POST", root, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{mapped}");
    let (status, found) = request(&server, "POST", &lookup_path, identity.clone()).await;
    assert_eq!((status, found), (StatusCode::OK, mapped.clone()));
    let mut different_connection = identity.clone();
    different_connection["connection"] = json!(Uuid::now_v7());
    let (status, unrelated) = request(&server, "POST", &lookup_path, different_connection).await;
    assert_eq!((status, unrelated), (StatusCode::OK, Value::Null));
    let binding = mapped["id"].as_str().unwrap().to_owned();
    let (status, read) = request(&server, "GET", &format!("{root}/{binding}"), Value::Null).await;
    assert_eq!((status, read), (StatusCode::OK, mapped.clone()));
    let (status, listed) = request(
        &server,
        "GET",
        &format!(
            "/internal/directory/accounts/{}/identity-bindings",
            actor.as_str().unwrap()
        ),
        Value::Null,
    )
    .await;
    assert_eq!(
        (status, listed["items"].clone()),
        (StatusCode::OK, json!([mapped]))
    );
    let mut replacement = draft;
    replacement["expected_version"] = json!(1);
    replacement["name"] = json!("Renamed SSO");
    let (status, updated) = request(&server, "PUT", &connection_path, replacement).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    let mut change = input;
    change["expected_version"] = json!(1);
    change["active"] = json!(false);
    let (status, _) = request(&server, "POST", root, change.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    change["connection_version"] = json!(2);
    let (status, retired) = request(&server, "POST", root, change.clone()).await;
    assert_eq!(status, StatusCode::OK, "{retired}");
    assert_eq!(retired["active"], false);
    let (status, reserved) = request(&server, "POST", &lookup_path, identity).await;
    assert_eq!((status, reserved), (StatusCode::OK, retired));
    change["expected_version"] = json!(2);
    change["active"] = json!(true);
    change["account"] = json!(registered[0]);
    let (status, _) = request(&server, "POST", root, change.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    change["account"] = actor.clone();
    let (status, restored) = request(&server, "POST", root, change).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(
        (restored["version"].clone(), restored["incarnation"].clone()),
        (json!(3), json!(2))
    );
    let (status, events) = request(
        &server,
        "GET",
        &format!("{root}/{binding}/audit"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{events}");
    assert_eq!(events["items"].as_array().unwrap().len(), 3);
    assert_eq!(events["items"][0]["operator_actor"], actor);
    crate::tests::server::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn platform_import_preserves_references_and_separates_customer_connection_ownership() {
    for github in [false, true] {
        let harness = if github {
            crate::tests::http::Harness::new_github().await
        } else {
            crate::tests::http::Harness::new(false).await
        };
        let server = &harness.server;
        let issuer = server
            .auth
            .as_ref()
            .unwrap()
            .original_client()
            .issuer()
            .to_owned();
        let subject = if github { "4242" } else { "alice-id" };
        let tenant = Uuid::now_v7();
        let (status, created) = request(
            server,
            "POST",
            &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":issuer,"subject":subject},"name":"Customer"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let actor = created["administrator"].clone();
        let connection = Uuid::now_v7();
        let platform_path = format!("/internal/directory/platform-connections/{connection}");
        let import = json!({"actor":actor,"expected_version":0,"name":"Configured sign-in","reason":"Prepare configured client for explicit cutover"});
        let (status, prepared) =
            request(server, "POST", &format!("{platform_path}/import"), import).await;
        assert_eq!(status, StatusCode::OK, "{prepared}");
        assert_eq!(
            prepared["client"]["protocol"],
            if github { "github" } else { "oidc" }
        );
        assert_eq!(prepared["client"]["issuer"], issuer);
        assert_eq!(prepared["client"]["client_id"], "crab-browser");
        assert!(!prepared.to_string().contains("fixture-only-secret"));
        let (status, read) = request(server, "GET", &platform_path, Value::Null).await;
        assert_eq!((status, read), (StatusCode::OK, prepared));
        let customer = json!({"actor":actor,"expected_version":0,"name":"Customer SSO","client":{"protocol":"oidc","issuer":issuer,"client_id":"customer-client"}});
        let (status, _) = request(
            server,
            "PUT",
            &format!("/internal/tenants/{tenant}/connections/{connection}"),
            customer.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let mapping = json!({"actor":actor,"account":actor,"connection_version":1,"identity":{"connection":connection,"identity":{"issuer":issuer,"subject":subject}},"expected_version":0,"active":true,"reason":"Explicit platform account mapping"});
        let (status, platform_binding) = request(
            server,
            "POST",
            "/internal/directory/identity-bindings",
            mapping.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{platform_binding}");
        assert_eq!(platform_binding["owner"], json!({"scope":"platform"}));
        let customer_connection = Uuid::now_v7();
        let (status, draft) = request(
            server,
            "PUT",
            &format!("/internal/tenants/{tenant}/connections/{customer_connection}"),
            customer,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{draft}");
        let other_subject = if github { "7777" } else { "bob-id" };
        harness.login_identity(other_subject, "Customer Bob").await;
        let bob = harness.account_id(other_subject).await;
        let mut mapping = mapping;
        mapping["account"] = json!(bob);
        mapping["identity"]["connection"] = json!(customer_connection);
        let (status, customer_binding) = request(
            server,
            "POST",
            "/internal/directory/identity-bindings",
            mapping,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{customer_binding}");
        assert_eq!(
            customer_binding["owner"],
            json!({"scope":"tenant","tenant":tenant})
        );
        assert_ne!(customer_binding["account"], platform_binding["account"]);
        let (status, audit) = request(
            server,
            "GET",
            &format!("{platform_path}/audit"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{audit}");
        assert_eq!(audit["items"].as_array().unwrap().len(), 1);
        let preparation_path = "/internal/directory/identity-preparation";
        let original_connection = harness.initial_connection().await.connection;
        let (status, original) = request(server, "GET", preparation_path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{original}");
        assert_eq!(original["complete"], true);
        assert_eq!(original["connection"], json!(original_connection));
        assert_ne!(original_connection, connection);
        let preparation = json!({"actor":actor,"connection":connection,"connection_version":1,"reason":"Copy retained accounts before the coordinated identity cutover"});
        let mut stale = preparation.clone();
        stale["connection_version"] = json!(2);
        let (status, _) = request(server, "POST", preparation_path, stale).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Importing metadata cannot reassign the already prepared original
        // namespace or replace the exact connection recorded by the fixture.
        let (status, conflict) = request(server, "POST", preparation_path, preparation).await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        let (status, observed) = request(server, "GET", preparation_path, Value::Null).await;
        assert_eq!((status, observed), (StatusCode::OK, original));
        let bob_binding = server
            .cells()
            .unwrap()
            .query::<crate::cells::directory::identities::LookupIdentity>(
                Address::Directory,
                None,
                crate::cells::directory::identities::Identity {
                    connection: original_connection,
                    identity: IdentityKey {
                        issuer: issuer.clone(),
                        subject: if github { "7777" } else { "bob-id" }.into(),
                    },
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(bob_binding.account, bob);
        harness.close().await;
    }
}
