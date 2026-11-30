use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::{
            connections::platform::lifecycle::{
                Disable, DisableInput, GetLifecycle, GetRuntime, Outcome as LifecycleOutcome,
            },
            identities::{
                LookupIdentity, OperatorChange, OperatorSetBinding, Outcome as BindingOutcome,
            },
        },
    },
    tests::http::management,
};
use object_store::path::Path as ObjectPath;

#[tokio::test(flavor = "multi_thread")]
async fn original_scim_namespace_refuses_unqualified_reads_and_restores_without_rewriting_directory()
 {
    let h = Harness::scim().await;
    let created = create(&h, "alice-id", "alice@example.test").await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let user: Value = created.json().await.unwrap();
    let alice = h.account_id("alice-id").await;
    let group = send(
        &h,
        Method::POST,
        "/Groups",
        json!({
            "schemas":[super::super::groups::GROUP],"displayName":"Qualified directory",
            "members":[{"value":user["id"]}]
        }),
    )
    .await;
    assert_eq!(group.status(), StatusCode::CREATED);
    let group: Value = group.json().await.unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let issuer = blake3::hash(auth.original_client().issuer().as_bytes());
    let paths = [
        ObjectPath::from(format!(
            "{}/scim/{issuer}/directory",
            auth.state.scim_prefix
        )),
        ObjectPath::from(format!("{}/scim/{issuer}/groups", auth.state.scim_prefix)),
    ];
    let mut snapshots = Vec::new();
    for path in &paths {
        snapshots.push(
            auth.state
                .store
                .get_with_etag_bounded(path, 8 * 1024 * 1024)
                .await
                .unwrap()
                .0,
        );
    }
    let owner = ObjectPath::from(format!(
        "{}/original-source.json",
        auth.state.account_prefix
    ));
    let original = auth
        .state
        .store
        .get_with_etag_bounded(&owner, 16 * 1024)
        .await
        .unwrap()
        .0;
    auth.state.store.delete(&owner).await.unwrap();
    for path in ["/Users", "/Groups", "/ServiceProviderConfig"] {
        let unavailable = request(&h, Method::GET, path).send().await.unwrap();
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(unavailable.headers()[header::RETRY_AFTER], "1");
    }
    let rejected = create(&h, "unqualified-subject", "unqualified@example.test").await;
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    for (path, bytes) in paths.iter().zip(&snapshots) {
        assert_eq!(
            auth.state
                .store
                .get_with_etag_bounded(path, 8 * 1024 * 1024)
                .await
                .unwrap()
                .0,
            *bytes
        );
    }
    let (status, frame) = management::request(
        &h.server,
        "GET",
        "/internal/accounts/original-source",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = management::request(&h.server, "PUT", "/internal/accounts/original-source", json!({
        "expected_source":frame["source"],"expected_preparation_digest":frame["preparation_digest"],
        "connection":frame["preparation"]["connection"],"actor":alice,
        "reason":"Requalify original SCIM fixture after explicit interruption","writers_drained":true,
    })).await;
    assert_eq!(status, StatusCode::OK);
    for path in [
        format!("/Users/{}", user["id"].as_str().unwrap()),
        format!("/Groups/{}", group["id"].as_str().unwrap()),
    ] {
        assert_eq!(
            request(&h, Method::GET, &path)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    for (path, bytes) in paths.iter().zip(&snapshots) {
        assert_eq!(
            auth.state
                .store
                .get_with_etag_bounded(path, 8 * 1024 * 1024)
                .await
                .unwrap()
                .0,
            *bytes
        );
    }
    // A copied/retargeted receipt is not an empty namespace. It must remain
    // closed and unchanged until operator recovery restores its known owner.
    let mut foreign: Value = serde_json::from_slice(&original).unwrap();
    foreign["source"] = json!("00".repeat(32));
    let foreign = bytes::Bytes::from(serde_json::to_vec(&foreign).unwrap());
    auth.state
        .store
        .put_overwrite(&owner, foreign.clone())
        .await
        .unwrap();
    assert_eq!(
        request(&h, Method::GET, "/Groups")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&owner, 16 * 1024)
            .await
            .unwrap()
            .0,
        foreign
    );
    auth.state
        .store
        .put_overwrite(&owner, original)
        .await
        .unwrap();
    assert_eq!(
        request(&h, Method::GET, "/Users")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scim_preprovisioning_and_deactivation_work_with_login_stopped_without_legacy_origins() {
    let h = Harness::scim().await;
    let initial = h.initial_connection().await;
    let actor = h.account_id("alice-id").await;
    let cells = h.server.cells().unwrap();
    let current = cells
        .query::<GetLifecycle>(Address::Directory, None, initial.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(matches!(
        cells
            .command::<Disable>(
                Address::Directory,
                mutation_identity().unwrap(),
                DisableInput {
                    actor,
                    connection: initial.connection,
                    expected_version: current.version,
                    reason: "Stop login while retaining SCIM provisioning".into(),
                }
            )
            .await
            .unwrap()
            .output,
        LifecycleOutcome::Applied(_)
    ));
    assert!(
        cells
            .query::<GetRuntime>(Address::Directory, None, initial.connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let created = create(&h, "before-first-login", "preprovisioned@example.test").await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let identity = auth.original_identity("before-first-login").await.unwrap();
    let binding = cells
        .query::<LookupIdentity>(Address::Directory, None, identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        cells
            .query::<crate::cells::directory::LookupAccounts>(
                Address::Directory,
                None,
                vec![identity.identity.clone()]
            )
            .await
            .unwrap()
            .output,
        vec![None]
    );
    let resource = format!("/Users/{}", created["id"].as_str().unwrap());
    assert_eq!(
        patch(
            &h,
            &resource,
            json!({"op":"replace","path":"active","value":false})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        auth.provisioning_state(&identity)
            .await
            .unwrap()
            .suspended(true)
    );
    let after = cells
        .query::<LookupIdentity>(Address::Directory, None, identity)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(after, binding);
    assert_eq!(
        request(&h, Method::DELETE, &resource)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn creating_managed_user_does_not_reactivate_an_operator_retired_binding() {
    let h = Harness::scim().await;
    let auth = h.server.auth.as_ref().unwrap();
    let identity = auth.original_identity("alice-id").await.unwrap();
    let cells = h.server.cells().unwrap();
    let initial = h.initial_connection().await;
    let current = cells
        .query::<LookupIdentity>(Address::Directory, None, identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    let retired = cells
        .command::<OperatorSetBinding>(
            Address::Directory,
            mutation_identity().unwrap(),
            OperatorChange {
                actor: current.account,
                account: current.account,
                identity: identity.clone(),
                expected_version: current.version,
                connection_version: initial.draft_version,
                active: false,
                reason: "Retire the external identity independently of SCIM".into(),
            },
        )
        .await
        .unwrap()
        .output;
    let BindingOutcome::Applied(retired) = retired else {
        panic!("retirement must apply");
    };
    assert_eq!(
        create(&h, "alice-id", "alice@example.test").await.status(),
        StatusCode::CREATED
    );
    assert!(
        !auth
            .provisioning_state(&identity)
            .await
            .unwrap()
            .suspended(true)
    );
    assert_eq!(
        cells
            .query::<LookupIdentity>(Address::Directory, None, identity)
            .await
            .unwrap()
            .output,
        Some(retired)
    );
    assert_sign_in_blocked(&h).await;
    h.close().await;
}
