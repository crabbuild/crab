use super::*;
use crate::{
    cells::{Address, directory::security_audit as events},
    tests::auth_state::{DelayedAuth, PausedPut},
};
use axum::http::StatusCode;
use crab_storage::Store;
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;

fn ack(pending: &audit::PendingDeletion) -> events::Ack {
    events::Ack {
        id: pending.delta.id,
        digest: pending.digest,
        sequence: 1,
    }
}

async fn remove(h: &Harness, id: Uuid) -> reqwest::Response {
    scim(h, Method::DELETE, &format!("/Users/{id}"), Value::Null).await
}

#[tokio::test(flavor = "multi_thread")]
async fn deletion_audits_active_and_inactive_users_without_inventing_account_transitions() {
    let h = Harness::scim().await;
    let auth = h.server.auth.as_ref().unwrap();
    for active in [true, false] {
        let subject = if active {
            "active-delete"
        } else {
            "inactive-delete"
        };
        let created: Value = scim(&h, Method::POST, "/Users", json!({
            "schemas":[USER],"externalId":subject,"userName":"user@example.test","active":active,
        })).await.error_for_status().unwrap().json().await.unwrap();
        let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
        let path = format!("/Users/{id}");
        let before = auth.account_state(subject).await.unwrap();
        let stale = h
            .http
            .delete(format!("{}{ROOT}{path}", h.origin))
            .bearer_auth(TEST_SCIM_TOKEN)
            .header(header::IF_MATCH, "W/\"0\"")
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::PRECONDITION_FAILED);
        assert!(
            auth.scim_snapshot().await.unwrap().0.users[&id]
                .deletion
                .is_none()
        );
        assert_eq!(remove(&h, id).await.status(), StatusCode::NO_CONTENT);
        let state = auth.scim_snapshot().await.unwrap().0;
        let row = &state.users[&id];
        let pending = row.deletion.as_ref().unwrap();
        let event = pending.event(&state.issuer, &row.resource);
        assert_eq!(event.source, events::Source::ScimUser);
        assert_eq!(event.target.as_ref().unwrap().subject, subject);
        assert!(
            matches!(event.delta.change,events::Change::ScimUserDeleted{resource_id,version:2} if resource_id==id)
        );
        assert_eq!(event.delta.previous_revision, 1);
        let account = auth.account_state(subject).await.unwrap();
        assert!(account.suspended);
        if !active {
            assert_eq!(account, before);
        }
        assert_eq!(remove(&h, id).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::to_value(&state).unwrap(),
            serde_json::to_value(auth.scim_snapshot().await.unwrap().0).unwrap()
        );
        // The only pending slot is reserved for this delete, even for inactive
        // users. Recreating the same UUID cannot overwrite it during sink outage.
        let recreate =
            || json!({"schemas":[USER],"externalId":subject,"userName":"again@example.test"});
        assert_eq!(
            scim(&h, Method::POST, "/Users", recreate()).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        auth.ack_scim_deletion(id, &ack(pending)).await.unwrap();
        h.drain_account_audit().await;
        let recreated: Value = scim(&h, Method::POST, "/Users", recreate())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(recreated["id"], created["id"]);
        assert_eq!(remove(&h, id).await.status(), StatusCode::NO_CONTENT);
        let later = auth.scim_snapshot().await.unwrap().0;
        assert_ne!(
            later.users[&id].deletion.as_ref().unwrap().delta.id,
            pending.delta.id
        );
        auth.ack_scim_deletion(id, &ack(pending)).await.unwrap();
        assert_eq!(
            serde_json::to_value(&later).unwrap(),
            serde_json::to_value(auth.scim_snapshot().await.unwrap().0).unwrap()
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deletion_ack_is_metadata_only_at_counter_limit_and_fences_delayed_old_save() {
    let delayed = Arc::new(DelayedAuth::default());
    let h = Harness::scim_with_store(Store::new(delayed.clone())).await;
    let id = user(&h, "ack-delete").await;
    assert_eq!(remove(&h, id).await.status(), StatusCode::NO_CONTENT);
    let other = user(&h, "max-counter-delete").await;
    assert_eq!(remove(&h, other).await.status(), StatusCode::NO_CONTENT);
    let auth = h.server.auth.as_ref().unwrap();
    let (mut original, etag) = auth.scim_snapshot().await.unwrap();
    original.revision = u64::MAX - 1;
    assert!(auth.write_scim_snapshot(&original, etag).await.unwrap());
    let (mut stale, etag) = auth.scim_snapshot().await.unwrap();
    let pending = stale.users[&id].deletion.as_ref().unwrap().clone();
    let (entered, ready) = oneshot::channel();
    let (release, resume) = oneshot::channel();
    *delayed.next.lock().unwrap() = Some(PausedPut {
        path: auth.scim_path("directory"),
        entered,
        release: resume,
    });
    let server = h.server.clone();
    let old = tokio::spawn(async move {
        server
            .auth
            .as_ref()
            .unwrap()
            .save_scim_snapshot(&mut stale, etag)
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), ready)
        .await
        .unwrap()
        .unwrap();
    auth.ack_scim_deletion(id, &ack(&pending)).await.unwrap();
    release.send(()).unwrap();
    assert!(
        !tokio::time::timeout(Duration::from_secs(10), old)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    );
    original.users.get_mut(&id).unwrap().deletion = None;
    let (settled, etag) = auth.scim_snapshot().await.unwrap();
    assert_eq!(
        serde_json::to_value(&settled).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    // A maximum provisioning counter does not prevent exact audit ACK. No
    // ordinary worker save is claimed to remain possible at that finite limit.
    let mut limit = settled;
    limit.revision = u64::MAX;
    let pending = limit.users[&other].deletion.as_ref().unwrap().clone();
    assert!(auth.write_scim_snapshot(&limit, etag).await.unwrap());
    let mut invalid = ack(&pending);
    invalid.sequence = 0;
    assert!(auth.ack_scim_deletion(other, &invalid).await.is_err());
    invalid.sequence = 1;
    invalid.digest = [0; 32];
    assert!(auth.ack_scim_deletion(other, &invalid).await.is_err());
    auth.ack_scim_deletion(other, &ack(&pending)).await.unwrap();
    limit.users.get_mut(&other).unwrap().deletion = None;
    assert_eq!(
        serde_json::to_value(limit).unwrap(),
        serde_json::to_value(auth.scim_snapshot().await.unwrap().0).unwrap()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn committed_delete_with_lost_reply_survives_sink_outage_and_lost_ack() {
    let delayed = Arc::new(DelayedAuth::default());
    let h = Harness::scim_with_store(Store::new(delayed.clone())).await;
    let id = user(&h, "lost-delete").await;
    let auth = h.server.auth.as_ref().unwrap();
    *delayed.fail_update_reply.lock().unwrap() = Some(auth.scim_path("directory"));
    assert_eq!(
        remove(&h, id).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (state, _) = auth.scim_snapshot().await.unwrap();
    let row = &state.users[&id];
    let pending = row.deletion.as_ref().unwrap();
    assert_eq!(remove(&h, id).await.status(), StatusCode::NOT_FOUND);
    let directory = tempfile::tempdir().unwrap();
    let node =
        crate::cells::runtime::test_node(directory.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let cells = &node.client;
    cells.initialize(Address::Directory).await.unwrap();
    let unavailable = auth
        .reconcile_scim_deletions(cells, &mut audit::Scan::default(), 3)
        .await
        .unwrap();
    assert_eq!(unavailable.failed, 1);
    assert!(
        auth.scim_snapshot().await.unwrap().0.users[&id]
            .deletion
            .is_some()
    );
    cells
        .command::<events::Prepare>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            (),
        )
        .await
        .unwrap();
    // The sink permanently commits first; losing the source ACK does not
    // allocate another event or depend on projection work reaching its target.
    let input = || events::AppendInput {
        event: pending.event(&state.issuer, &row.resource),
        digest: pending.digest,
    };
    let append = || {
        cells.command::<events::Append>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            input(),
        )
    };
    let first = append().await.unwrap().output;
    let replay = append().await.unwrap().output;
    assert_eq!(first, replay);
    *delayed.fail_update_reply.lock().unwrap() = Some(auth.scim_path("directory"));
    let progress = auth
        .reconcile_scim_deletions(cells, &mut audit::Scan::default(), 3)
        .await
        .unwrap();
    assert_eq!(progress.failed, 1);
    assert!(
        auth.scim_snapshot().await.unwrap().0.users[&id]
            .deletion
            .is_none()
    );
    let progress = auth
        .reconcile_scim_deletions(cells, &mut audit::Scan::default(), 3)
        .await
        .unwrap();
    assert_eq!((progress.failed, progress.acknowledged), (0, 0));
    let replay = append().await.unwrap().output;
    assert_eq!(replay, first);
    crate::cells::runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn preparation_preserves_complete_snapshot_work_and_refuses_unreservable_sources() {
    let f = transitions::Fixture::new().await;
    f.capture().await;
    let issuer = Issuer::new(&f.h.server).unwrap();
    let auth = issuer.auth;
    let (original, etag) = auth.scim_snapshot().await.unwrap();
    assert!(original.groups[&f.group].work.is_some());
    let mut legacy = serde_json::to_value(&original).unwrap();
    legacy["format"] = json!(1);
    for row in legacy["users"].as_object_mut().unwrap().values_mut() {
        row.as_object_mut().unwrap().remove("deletion");
    }
    let path = auth.scim_path("directory");
    let etag = auth
        .state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&legacy).unwrap()),
            etag.unwrap(),
        )
        .await
        .unwrap();
    assert!(auth.scim_snapshot().await.is_err());
    assert!(!issuer.preparation_status().await.unwrap().ready);
    assert_eq!(
        auth.state.store.head(&path).await.unwrap().e_tag,
        etag.e_tag
    );
    assert!(
        issuer
            .prepare(preparation::Prepare::Begin)
            .await
            .unwrap()
            .ready
    );
    let prepared = auth.scim_snapshot().await.unwrap().0;
    assert_eq!(
        serde_json::to_value(&prepared).unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    assert!(prepared.users.values().all(|row| row.deletion.is_none()));
    // Reserving a future deletion is required even for an inactive undeleted
    // resource; preparation never trims it or manufactures past events.
    legacy["users"][f.owner_user.to_string()]["resource"]["version"] = json!(u64::MAX);
    let (_, etag) = auth.scim_snapshot().await.unwrap();
    let body = Bytes::from(serde_json::to_vec(&legacy).unwrap());
    auth.state
        .store
        .update(&path, body.clone(), etag.unwrap())
        .await
        .unwrap();
    let before = auth
        .state
        .store
        .get_with_etag_bounded(&path, SNAPSHOT_BYTES as u64)
        .await
        .unwrap();
    assert!(issuer.prepare(preparation::Prepare::Begin).await.is_err());
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, SNAPSHOT_BYTES as u64)
            .await
            .unwrap(),
        before
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inactive_user_admission_reserves_largest_deletion_and_section_headroom() {
    let h = Harness::scim().await;
    let id = user(&h, "capacity-delete").await;
    let mut state = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .scim_snapshot()
        .await
        .unwrap()
        .0;
    let mut row = state.users.remove(&id).unwrap();
    row.resource.profile.active = false;
    row.resource.profile.user_name = "u".repeat(256);
    row.resource.external_id = "🦀".repeat(1024);
    row.resource.version = u64::MAX - 1;
    row.work = None;
    row.negative = None;
    state.groups.clear();
    state.issuer = "🦀".repeat(4096);
    let mut future = row.clone();
    future.resource.deleted = true;
    future.resource.version = u64::MAX;
    future.deletion =
        Some(audit::PendingDeletion::reserved(&state.issuer, &future.resource).unwrap());
    let pending = future.deletion.as_ref().unwrap();
    assert!(
        pending
            .event(&state.issuer, &future.resource)
            .bytes()
            .unwrap()
            .len()
            <= 32 * 1024
    );
    state.users.insert(id, row.clone());
    assert!(state.reserve().is_ok());
    state.users.get_mut(&id).unwrap().resource.version = u64::MAX;
    assert!(state.reserve().is_err());
    // Find the actual byte boundary using valid-size profiles. Reserve must
    // refuse before the undeleted source itself reaches the 8-MiB limit.
    let mut low = 0;
    let mut high = MAX_RECORDS;
    while low < high {
        let count = (low + high).div_ceil(2);
        state.users = (1..=count)
            .map(|n| {
                let id = Uuid::from_u128(n as u128);
                let mut row = row.clone();
                row.resource.id = id;
                row.resource.external_id = format!("{n:08}{}", "🦀".repeat(1016));
                (id, row)
            })
            .collect();
        if state.reserve().is_ok() {
            low = count;
        } else {
            high = count - 1;
        }
    }
    assert!(low > 0 && low < MAX_RECORDS);
    state.users = (1..=low + 1)
        .map(|n| {
            let id = Uuid::from_u128(n as u128);
            let mut row = row.clone();
            row.resource.id = id;
            row.resource.external_id = format!("{n:08}{}", "🦀".repeat(1016));
            (id, row)
        })
        .collect();
    assert!(serde_json::to_vec(&state.users).unwrap().len() < SECTION_BYTES);
    assert!(state.reserve().is_err());
    let auth = h.server.auth.as_ref().unwrap();
    state.issuer = auth.issuer().into();
    let mut legacy = serde_json::to_value(&state).unwrap();
    legacy["format"] = json!(1);
    for row in legacy["users"].as_object_mut().unwrap().values_mut() {
        row.as_object_mut().unwrap().remove("deletion");
    }
    let path = auth.scim_path("directory");
    let (_, etag) = auth.scim_snapshot().await.unwrap();
    auth.state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&legacy).unwrap()),
            etag.unwrap(),
        )
        .await
        .unwrap();
    let before = auth
        .state
        .store
        .get_with_etag_bounded(&path, SNAPSHOT_BYTES as u64)
        .await
        .unwrap();
    assert!(
        Issuer::new(&h.server)
            .unwrap()
            .prepare(preparation::Prepare::Begin)
            .await
            .is_err()
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, SNAPSHOT_BYTES as u64)
            .await
            .unwrap(),
        before
    );
    state.users.remove(&Uuid::from_u128((low + 1) as u128));
    assert!(state.reserve().is_ok());
    for row in state.users.values_mut() {
        row.resource.version = u64::MAX;
        row.resource.deleted = true;
        row.deletion =
            Some(audit::PendingDeletion::reserved(&state.issuer, &row.resource).unwrap());
    }
    assert!(state.reserve().is_ok());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_deletion_discovery_services_late_arrivals_and_rotates_failed_events() {
    let h = Harness::scim().await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    let mut scan = audit::Scan::default();
    assert!(
        auth.reconcile_scim_deletions(cells, &mut scan, 3)
            .await
            .unwrap()
            .sweep_complete
    );
    for n in 0..5 {
        let id = user(&h, &format!("fair-delete-{n}")).await;
        assert_eq!(remove(&h, id).await.status(), StatusCode::NO_CONTENT);
    }
    let snapshot = auth.scim_snapshot().await.unwrap().0;
    let (first, row) = snapshot.users.first_key_value().unwrap();
    let pending = row.deletion.as_ref().unwrap();
    let mut conflicting = pending.event(&snapshot.issuer, &row.resource);
    conflicting.target.as_mut().unwrap().subject = "different-qualified-target".into();
    cells
        .command::<events::Append>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            events::AppendInput {
                digest: conflicting.digest().unwrap(),
                event: conflicting,
            },
        )
        .await
        .unwrap();
    let progress = auth
        .reconcile_scim_deletions(cells, &mut scan, 3)
        .await
        .unwrap();
    assert_eq!(
        (
            progress.attempted,
            progress.acknowledged,
            progress.failed,
            progress.sweep_complete
        ),
        (3, 2, 1, false)
    );
    let progress = auth
        .reconcile_scim_deletions(cells, &mut scan, 3)
        .await
        .unwrap();
    assert_eq!(
        (
            progress.attempted,
            progress.acknowledged,
            progress.failed,
            progress.sweep_complete
        ),
        (2, 2, 0, true)
    );
    let current = auth.scim_snapshot().await.unwrap().0;
    assert!(current.users[first].deletion.is_some());
    assert!(
        current
            .users
            .iter()
            .all(|(id, row)| id == first || row.deletion.is_none())
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fresh_preparation_status_is_read_only_and_refuses_legacy_groups() {
    let h = Harness::scim().await;
    let auth = h.server.auth.as_ref().unwrap();
    let prefix = auth.scim_path("");
    let before = auth.state.store.list_prefix(&prefix).await.unwrap();
    assert!(before.is_empty());
    let status = crate::auth::scim::issuer_preparation_status(&h.server)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(status).unwrap(),
        json!({
            "ready":true,"prepared_users":0,"prepared_groups":0,"review":[],
        })
    );
    assert_eq!(auth.state.store.list_prefix(&prefix).await.unwrap(), before);
    let groups = auth.scim_path("groups");
    let body = Bytes::from_static(br#"{"groups":{},"pending":null}"#);
    auth.state.store.create_strict(&groups, body).await.unwrap();
    let before = auth
        .state
        .store
        .get_with_etag_bounded(&groups, SECTION_BYTES as u64)
        .await
        .unwrap();
    assert!(
        crate::auth::scim::issuer_preparation_status(&h.server)
            .await
            .is_err()
    );
    assert!(auth.scim_snapshot().await.is_err());
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&groups, SECTION_BYTES as u64)
            .await
            .unwrap(),
        before
    );
    assert_eq!(
        auth.state.store.list_prefix(&prefix).await.unwrap().len(),
        1
    );
    h.close().await;
}
