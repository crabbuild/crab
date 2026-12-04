use super::*;
use crate::{
    catalog::CatalogStore,
    cells::{
        Address,
        organization::{GetMember, MemberKey},
    },
    storage_root::StorageRoot,
    tests::http::{organizations, rustfs_store},
};
use axum::http::StatusCode;

// Auth, catalog and issuer snapshots use RustFS. Organization/Directory commands
// use the existing native TestRuntime; this is provider-component qualification.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires isolated local RustFS via CRAB_HTTP_CELL_TEST_* and AWS credentials"]
async fn rustfs_enrollment_disable_and_exact_consent_replay_preserve_revocation() {
    let store = rustfs_store("scim-issuer");
    let h = Harness::scim_with_store(store.clone()).await;
    user(&h, "alice-id").await;
    let bob_user = user(&h, "bob-id").await;
    let (organization, owner, bob_actor) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let issued: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &bob,
            json!({"owner":"team","repository":"private","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = issued["token"].as_str().unwrap();
    let git_access = async || {
        h.http
            .get(format!(
                "{}/git/team/private.git/info/refs?service=git-upload-pack",
                h.origin
            ))
            .header("git-protocol", "version=2")
            .basic_auth("crab", Some(token))
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(git_access().await, StatusCode::OK);
    let group: Value = scim(
        &h,
        Method::POST,
        "/Groups",
        json!({
            "schemas":[crate::auth::scim::groups::GROUP],"displayName":"Provider engineers",
            "members":[{"value":bob_user}],
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let group = Uuid::parse_str(group["id"].as_str().unwrap()).unwrap();
    let base = format!("/api/organizations/{organization}");
    let team = Uuid::now_v7();
    h.write(Method::POST, &format!("{base}/teams/commands"), &alice, json!({
        "request_id":team,"command":{"kind":"create","name":"Provider engineers","description":"","visibility":"closed"},
    })).await.error_for_status().unwrap();
    let binding = format!("{base}/teams/{team}/identity-group");
    let selected = h.json(&binding, &alice).await;
    let original = json!({
        "request_id":Uuid::now_v7(),"version":selected["version"],
        "change":{"kind":"link","group":group,"enrollment":"enroll_members"},
    });
    let outcome: Value = h
        .write(Method::PUT, &binding, &alice, original.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(outcome["state"], "applied");
    let enrolled = h.json(&format!("{base}/members"), &alice).await;
    assert!(
        enrolled["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["actor"] == json!(bob_actor))
    );
    let roster_path = format!("{base}/teams/{team}/members");
    let roster = h.json(&roster_path, &alice).await;
    assert_eq!(roster["items"].as_array().unwrap().len(), 1);
    assert_eq!(roster["items"][0]["actor"], json!(bob_actor));
    let linked = h.json(&binding, &alice).await;
    assert_eq!(linked["group"]["id"], json!(group));
    assert_eq!(linked["group"]["enrollment"], "enroll_members");
    assert_eq!(linked["diagnostics"]["pending"], false);

    let directory = Issuer::new(&h.server).unwrap();
    let snapshot_path = directory.auth.scim_path("directory");
    let account_path = directory
        .auth
        .state
        .account_path(directory.auth.issuer(), "bob-id");
    let before_snapshot = store
        .get_with_etag_bounded(&snapshot_path, SNAPSHOT_BYTES as u64)
        .await
        .unwrap();
    let persisted: Snapshot = serde_json::from_slice(&before_snapshot.0).unwrap();
    assert_eq!(
        persisted.groups[&group].links[0]
            .current
            .as_ref()
            .unwrap()
            .generation
            .to_string(),
        linked["group"]["generation"].as_str().unwrap()
    );
    assert!(persisted.groups[&group].work.is_none());
    let before_account = store
        .get_with_etag_bounded(&account_path, 64 * 1024)
        .await
        .unwrap();
    let independent_catalog = CatalogStore::new(StorageRoot::memory(store.clone(), ""));
    assert!(
        !independent_catalog
            .load()
            .await
            .unwrap()
            .0
            .repositories
            .is_empty()
    );

    let user_path = format!("/Users/{bob_user}");
    let disabled = scim(
        &h,
        Method::PATCH,
        &user_path,
        json!({
            "schemas":[crate::auth::scim::groups::PATCH],
            "Operations":[{"op":"replace","path":"active","value":false}],
        }),
    )
    .await;
    assert!(disabled.status().is_success() || disabled.status() == StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(h.json("/api/session", &bob).await["authenticated"], false);
    assert!(matches!(
        git_access().await,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    // New worker owners reload the committed provider snapshot, without another
    // IdP mutation or rebuilding the original Owner request from current state.
    for _ in 0..8 {
        crate::auth::scim::reconcile_pending(&h.server).await;
    }
    let reopened = Issuer::new(&h.server).unwrap();
    let settled = reopened.auth.scim_snapshot().await.unwrap().0;
    assert!(settled.users[&bob_user].work.is_none() && settled.users[&bob_user].negative.is_none());
    assert!(settled.groups[&group].work.is_none());
    let member_key = MemberKey {
        actor: owner,
        member: bob_actor,
    };
    let member = h
        .server
        .cells()
        .unwrap()
        .query::<GetMember>(
            Address::Organization(organization),
            None,
            member_key.clone(),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(!member.active);
    let departed = h.json(&format!("{base}/members"), &alice).await;
    assert!(
        !departed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["actor"] == json!(bob_actor))
    );
    assert_eq!(h.json(&roster_path, &alice).await["items"], json!([]));
    let status = h.json(&binding, &alice).await;
    assert_eq!(status["diagnostics"]["pending"], false);
    assert_eq!(status["group"]["generation"], linked["group"]["generation"]);
    let persisted_user: Value = scim(&h, Method::GET, &user_path, Value::Null)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(persisted_user["active"], false);

    let after_snapshot = store
        .get_with_etag_bounded(&snapshot_path, SNAPSHOT_BYTES as u64)
        .await
        .unwrap();
    assert_ne!(after_snapshot.1, before_snapshot.1);
    assert_ne!(after_snapshot.0, before_snapshot.0);
    let after_account = store
        .get_with_etag_bounded(&account_path, 64 * 1024)
        .await
        .unwrap();
    assert_ne!(after_account.1, before_account.1);
    assert!(
        reopened
            .auth
            .account_state("bob-id")
            .await
            .unwrap()
            .suspended
    );
    let catalog_before_replay = independent_catalog.load().await.unwrap();
    let audit_path = format!("{base}/audit-log?action=team_group_sync");
    let audit_before_replay = h.json(&audit_path, &alice).await;
    let replay: Value = h
        .write(Method::PUT, &binding, &alice, original)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, outcome);
    assert_eq!(
        store
            .get_with_etag_bounded(&snapshot_path, SNAPSHOT_BYTES as u64)
            .await
            .unwrap(),
        after_snapshot
    );
    assert_eq!(
        store
            .get_with_etag_bounded(&account_path, 64 * 1024)
            .await
            .unwrap(),
        after_account
    );
    assert_eq!(
        independent_catalog.load().await.unwrap(),
        catalog_before_replay
    );
    assert_eq!(h.json(&audit_path, &alice).await, audit_before_replay);
    assert_eq!(
        h.server
            .cells()
            .unwrap()
            .query::<GetMember>(Address::Organization(organization), None, member_key,)
            .await
            .unwrap()
            .output,
        Some(member)
    );
    assert!(matches!(
        git_access().await,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    h.close().await;
}
