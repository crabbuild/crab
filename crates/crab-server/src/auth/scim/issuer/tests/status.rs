use super::transitions::Fixture;
use super::*;
use crate::{
    auth::scim::issuer::status::ProvisioningTarget,
    cells::{Address, organization::membership},
    tests::http::organizations,
};
use axum::{http::StatusCode, response::IntoResponse};

fn binding(f: &Fixture) -> String {
    format!(
        "/api/organizations/{}/teams/{}/identity-group",
        f.organization, f.team
    )
}

async fn target(f: &Fixture) -> ProvisioningTarget {
    let state = f.h.json(&binding(f), &f.cookie).await;
    serde_json::from_value(state["diagnostics"]["target"].clone()).unwrap()
}

async fn retry(f: &Fixture, target: ProvisioningTarget) -> reqwest::Response {
    f.h.write(
        Method::POST,
        &format!("{}/retry", binding(f)),
        &f.cookie,
        json!(target),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn local_trust_owner_reads_native_status_without_scim_or_retry_authority() {
    let h = Harness::local().await;
    let (organization, _) = organizations::bootstrap_local(&h, "local-status").await;
    let team = Uuid::now_v7();
    h.write(Method::POST, &format!("/api/organizations/{organization}/teams/commands"), "", json!({
        "request_id":team,"command":{"kind":"create","name":"Local team","description":"","visibility":"closed"},
    })).await.error_for_status().unwrap();
    let path = format!("/api/organizations/{organization}/teams/{team}/identity-group");
    let status = h.json(&path, "").await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["can_link"], true);
    assert_eq!(status["group"], Value::Null);
    assert_eq!(status["applied_revision"], Value::Null);
    assert_eq!(status["diagnostics"], json!({"state":"unavailable"}));
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let store = &repository.store;
    let mut before = store
        .list_prefix(&object_store::path::Path::default())
        .await
        .unwrap();
    before.sort_by(|a, b| a.location.cmp(&b.location));
    let rejected = h
        .write(
            Method::POST,
            &format!("{path}/retry"),
            "",
            json!({
                "group":Uuid::now_v7(),"generation":Uuid::now_v7(),"projection_revision":1,
            }),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    let mut after = store
        .list_prefix(&object_store::path::Path::default())
        .await
        .unwrap();
    after.sort_by(|a, b| a.location.cmp(&b.location));
    assert_eq!(after, before);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn applied_status_survives_unavailable_desired_source_without_claiming_health() {
    let counted = std::sync::Arc::new(crab_storage::test_support::CountingObjectStore::new(
        std::sync::Arc::new(object_store::memory::InMemory::new()),
    ));
    let f = Fixture::with_harness(
        Harness::scim_with_store(crab_storage::Store::new(counted.clone())).await,
    )
    .await;
    f.capture().await;
    let selected = target(&f).await;
    let applied: Value = retry(&f, selected)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(applied["state"], "applied");
    let before = f.h.json(&binding(&f), &f.cookie).await;
    assert!(before["applied_at_ms"].as_u64().is_some());
    let issuer = Issuer::new(&f.h.server).unwrap();
    let path = issuer.auth.scim_path("directory");
    counted.block_body_reads_for(&path);
    let unavailable = f.h.json(&binding(&f), &f.cookie).await;
    assert_eq!(unavailable["diagnostics"], json!({"state":"unavailable"}));
    assert!(unavailable.get("pending").is_none());
    for key in ["group", "version", "applied_revision", "applied_at_ms"] {
        assert_eq!(unavailable[key], before[key]);
    }
    counted.unblock_body_reads_for(&path);
    let (mut snapshot, etag) = issuer.auth.scim_snapshot().await.unwrap();
    snapshot.phase = Phase::Preparing {
        users_after: None,
        groups_after: None,
    };
    assert!(
        issuer
            .auth
            .save_scim_snapshot(&mut snapshot, etag)
            .await
            .unwrap()
    );
    let preparing = f.h.json(&binding(&f), &f.cookie).await;
    assert_eq!(
        preparing["diagnostics"],
        json!({"state":"preparation_required"})
    );
    assert_eq!(preparing["applied_at_ms"], before["applied_at_ms"]);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_target_retry_checkpoints_once_and_leaves_other_targets_pending() {
    let f = Fixture::new().await;
    let request = f.capture().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let (mut state, etag) = issuer.auth.scim_snapshot().await.unwrap();
    let work = state
        .groups
        .get_mut(&f.group)
        .unwrap()
        .work
        .as_mut()
        .unwrap();
    let mut unavailable = work.targets[0].clone();
    unavailable.target.organization = Uuid::from_u128(1);
    let untouched = serde_json::to_value(&unavailable).unwrap();
    work.targets.push(unavailable);
    work.targets.sort_by_key(|row| row.target);
    for person in &mut work.people {
        person.actor = None;
    }
    assert!(
        issuer
            .auth
            .save_scim_snapshot(&mut state, etag)
            .await
            .unwrap()
    );
    let selected = target(&f).await;
    let pending: Value = retry(&f, selected)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pending, json!({"state":"pending","target":selected}));
    assert!(!f.active().await);
    let first: Value = retry(&f, selected)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first, json!({"state":"applied","target":selected}));
    assert!(f.active().await);
    let applied_status = f.h.json(&binding(&f), &f.cookie).await;
    assert!(applied_status["applied_at_ms"].as_u64().is_some());
    let (_, etag_before) = issuer.auth.scim_snapshot().await.unwrap();
    let catalog_before = f.h.server.catalog().unwrap().load().await.unwrap();
    let audit_path = format!(
        "/api/organizations/{}/audit-log?action=team_group_sync",
        f.organization
    );
    let audit = f.h.json(&audit_path, &f.cookie).await;
    // Simulate a lost acknowledgement: a fresh owner reloads durable source
    // and the identical target returns only its verified completed result.
    let reopened = Issuer::new(&f.h.server).unwrap();
    let repeated: Value = retry(&f, selected)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeated, first);
    let (after, etag_after) = reopened.auth.scim_snapshot().await.unwrap();
    assert_eq!(etag_before, etag_after);
    assert_eq!(
        f.h.server.catalog().unwrap().load().await.unwrap(),
        catalog_before
    );
    assert_eq!(f.h.json(&audit_path, &f.cookie).await, audit);
    let work = after.groups[&f.group].work.as_ref().unwrap();
    assert_eq!(
        serde_json::to_value(
            work.targets
                .iter()
                .find(|row| row.target.organization == Uuid::from_u128(1))
                .unwrap()
        )
        .unwrap(),
        untouched
    );
    let receipt =
        f.h.server
            .cells()
            .unwrap()
            .query::<membership::OwnerRequestStatus>(
                Address::Organization(f.organization),
                None,
                request,
            )
            .await
            .unwrap()
            .output;
    assert!(
        matches!(receipt, membership::OwnerRequestState::Saved(saved) if matches!(saved.as_ref(), membership::OwnerOutcome::Admitted { complete:true, .. }))
    );
    let status = f.h.json(&binding(&f), &f.cookie).await;
    assert_eq!(status["applied_at_ms"], applied_status["applied_at_ms"]);
    assert_eq!(
        status["applied_revision"],
        applied_status["applied_revision"]
    );
    assert_eq!(status["diagnostics"]["pending"], false);
    assert_eq!(status["diagnostics"]["target"], Value::Null);
    assert!(!status.to_string().contains("outsider-id"));
    assert!(!status.to_string().contains(&f.h.provider.issuer));
    *f.h.provider.mode.lock().await = "outsider".into();
    let member = f.h.login().await;
    let member_status = f.h.json(&binding(&f), &member).await;
    assert_eq!(
        member_status["diagnostics"],
        json!({"state":"not_authorized"})
    );
    assert_eq!(
        member_status["applied_revision"],
        status["applied_revision"]
    );
    let denied =
        f.h.write(
            Method::POST,
            &format!("{}/retry", binding(&f)),
            &member,
            json!(selected),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_target_and_cross_organization_retry_cannot_rebase_onto_current_work() {
    let f = Fixture::new().await;
    f.capture().await;
    let selected = target(&f).await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let before = issuer.auth.scim_snapshot().await.unwrap().1;
    for stale in [
        ProvisioningTarget {
            generation: Uuid::now_v7(),
            ..selected
        },
        ProvisioningTarget {
            projection_revision: selected.projection_revision + 1,
            ..selected
        },
    ] {
        let response: Value = retry(&f, stale)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(response, json!({"state":"superseded","target":stale}));
        assert_eq!(issuer.auth.scim_snapshot().await.unwrap().1, before);
    }
    assert!(!f.active().await);
    let (other, _) = organizations::bootstrap_local(&f.h, "another-org").await;
    let denied =
        f.h.write(
            Method::POST,
            &format!(
                "/api/organizations/{other}/teams/{}/identity-group/retry",
                f.team
            ),
            &f.cookie,
            json!(selected),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    assert_eq!(issuer.auth.scim_snapshot().await.unwrap().1, before);
    // Account fencing invalidates the session before a saved retry can act.
    let auth = f.h.server.auth.as_ref().unwrap();
    let revision = auth.account_state("alice-id").await.unwrap().revision;
    auth.set_account_suspended([1; 32], "alice-id", revision, true)
        .await
        .unwrap();
    let denied = retry(&f, selected).await;
    assert!(!denied.status().is_success());
    assert_eq!(issuer.auth.scim_snapshot().await.unwrap().1, before);
    assert!(!f.active().await);
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_failure_survives_worker_reopen_and_does_not_complete_work() {
    let f = Fixture::new().await;
    f.capture().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let (mut snapshot, etag) = issuer.auth.scim_snapshot().await.unwrap();
    let group = snapshot.groups.get_mut(&f.group).unwrap();
    let work = group.work.as_mut().unwrap();
    let through = work.through;
    let mut unavailable = work.targets[0].clone();
    unavailable.target.organization = Uuid::from_u128(1);
    let selected = unavailable.target;
    work.targets.push(unavailable);
    work.targets.sort_by_key(|row| row.target);
    assert!(
        issuer
            .auth
            .save_scim_snapshot(&mut snapshot, etag)
            .await
            .unwrap()
    );
    assert!(
        issuer
            .advance_target(f.group, through, selected)
            .await
            .is_err()
    );
    let reopened = Issuer::new(&f.h.server).unwrap();
    let saved = reopened.auth.scim_snapshot().await.unwrap().0;
    let work = saved.groups[&f.group].work.as_ref().unwrap();
    let failed = work
        .targets
        .iter()
        .find(|row| row.target == selected)
        .unwrap();
    assert!(failed.outcome.is_none());
    let diagnostic = failed.error.as_ref().unwrap();
    assert!(diagnostic.at > 0);
    assert!(matches!(
        diagnostic.code,
        Failure::PreparationRequired | Failure::AuthorityUnavailable
    ));
    assert!(!f.active().await);
    let source = Error::unavailable(crate::cells::Error::SchemaUnavailable);
    assert_eq!(Failure::from_error(&source), Failure::PreparationRequired);
    let public = source.into_response();
    assert_eq!(public.status(), StatusCode::SERVICE_UNAVAILABLE);
    f.h.close().await;
}
