use super::*;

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
    row.fence = Some(ManagedProof::Exact {
        id,
        version: u64::MAX - 1,
        active: false,
        account_revision: 1,
    });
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
                row.resource.profile.user_name = format!("{n:08}{}", "u".repeat(248));
                row.fence = Some(ManagedProof::Exact {
                    id,
                    version: u64::MAX - 1,
                    active: false,
                    account_revision: 1,
                });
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
            row.resource.profile.user_name = format!("{n:08}{}", "u".repeat(248));
            row.fence = Some(ManagedProof::Exact {
                id,
                version: u64::MAX - 1,
                active: false,
                account_revision: 1,
            });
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
        row.work = Some(UserWork {
            version: u64::MAX,
            active: false,
            groups: BTreeMap::new(),
        });
        row.deletion =
            Some(audit::PendingDeletion::reserved(&state.issuer, &row.resource).unwrap());
    }
    assert!(state.reserve().is_ok());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn inactive_delete_at_section_boundary_preserves_queued_work_and_finishes_checkpoint() {
    use crate::tests::auth_state::{DelayedAuth, PausedGet, PausedPut};
    use axum::http::StatusCode;
    use std::{sync::Arc, time::Duration};
    use tokio::sync::oneshot;

    let largest = ManagedProof::InactiveCoverage {
        id: Uuid::max(),
        requested_version: u64::MAX - 1,
        applied_version: u64::MAX,
        account_revision: u64::MAX,
    };
    let exact = ManagedProof::Exact {
        id: Uuid::max(),
        version: u64::MAX,
        active: false,
        account_revision: u64::MAX,
    };
    let proof_bytes = serde_json::to_vec(&Some(largest)).unwrap().len();
    assert!(proof_bytes >= serde_json::to_vec(&Some(exact)).unwrap().len());
    // Existing active-row padding covers both None→Some transitions. Inactive
    // continuation now reserves their concrete shapes instead of dropping it.
    assert!(
        proof_bytes + serde_json::to_vec(&Some(Uuid::max())).unwrap().len() - 2 * "null".len()
            <= 256
    );

    for pending in [false, true] {
        let delayed = Arc::new(DelayedAuth::default());
        let f = transitions::Fixture::with_harness(
            Harness::scim_with_store(crab_storage::Store::new(delayed.clone())).await,
        )
        .await;
        f.capture().await;
        let issuer = Issuer::new(&f.h.server).unwrap();
        for _ in 0..4 {
            issuer.sweep().await.unwrap();
        }
        assert!(f.active().await);
        let auth = issuer.auth;
        let path = auth.scim_path("directory");
        // Capture an actual active→inactive desired CAS before its worker
        // checkpoint. Its group requirements were admitted by the real owner.
        let (entered, ready) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        *delayed.next.lock().unwrap() = Some(PausedPut {
            path: path.clone(),
            entered,
            release: resume,
        });
        let client = f.h.http.clone();
        let url = format!("{}{ROOT}/Users/{}", f.h.origin, f.outsider_user);
        let update = tokio::spawn(async move {
            client.patch(url).bearer_auth(TEST_SCIM_TOKEN)
            .header(header::CONTENT_TYPE,"application/scim+json")
            .json(&json!({"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"replace","path":"active","value":false}]}))
            .send().await.unwrap()
        });
        tokio::time::timeout(Duration::from_secs(30), ready)
            .await
            .unwrap()
            .unwrap();
        let (entered, ready) = oneshot::channel();
        let (resume, release_get) = oneshot::channel();
        *delayed.next_get.lock().unwrap() = Some(PausedGet {
            path: path.clone(),
            entered,
            release: release_get,
        });
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(30), ready)
            .await
            .unwrap()
            .unwrap();
        let captured = auth.scim_snapshot().await.unwrap().0.users[&f.outsider_user].clone();
        assert!(!captured.resource.profile.active);
        assert!(!captured.work.as_ref().unwrap().groups.is_empty());
        resume.send(()).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(30), update)
            .await
            .unwrap()
            .unwrap();
        assert!(
            response.status().is_success() || response.status() == StatusCode::SERVICE_UNAVAILABLE
        );
        for _ in 0..4 {
            issuer.sweep().await.unwrap();
        }
        assert!(!f.active().await);
        let (mut state, etag) = auth.scim_snapshot().await.unwrap();
        assert!(state.users[&f.outsider_user].work.is_none());
        // Restore only this genuine pending checkpoint, modeling reply loss
        // after its native effects. Use the legal final resource-version range
        // so maximum-width fields cannot incidentally pad the missing slot.
        if pending {
            state.users.insert(f.outsider_user, captured);
        }
        let target = state.users.get_mut(&f.outsider_user).unwrap();
        target.resource.version = u64::MAX - 1;
        if let Some(work) = &mut target.work {
            work.version = u64::MAX - 1;
        }
        let proof = auth
            .apply_managed(
                &target.resource.external_id,
                crate::auth::accounts::Managed {
                    id: f.outsider_user,
                    version: u64::MAX - 1,
                    active: false,
                },
            )
            .await
            .unwrap();
        if !pending {
            target.fence = Some(proof);
        }
        let old_work = serde_json::to_value(&target.work).unwrap();
        let original_users = state.users.clone();
        let filler = |n: usize| {
            let id = Uuid::from_u128(n as u128);
            let mut row = original_users[&f.outsider_user].clone();
            row.resource.id = id;
            row.resource.external_id = format!("{n:08}{}", "🦀".repeat(1016));
            row.resource.profile.user_name = format!("{n:08}{}", "🦀".repeat(248));
            row.resource.profile.display_name = Some("a".repeat(256));
            row.resource.version = 2;
            row.resource.deleted = true;
            row.actor = Some(id);
            row.fence = Some(ManagedProof::Exact {
                id,
                version: 2,
                active: false,
                account_revision: 1,
            });
            row.work = None;
            row.negative = None;
            row.deletion = None;
            (id, row)
        };
        // Prepared historical tombstones have valid bounded profiles and no
        // pending effects. They occupy real section bytes, not invalid padding.
        let mut low = 0;
        let mut high = MAX_RECORDS - original_users.len();
        while low < high {
            let count = (low + high).div_ceil(2);
            state.users = original_users.clone();
            state.users.extend((1..=count).map(filler));
            if state.reserve().is_ok() {
                low = count;
            } else {
                high = count - 1;
            }
        }
        assert!(low > 8);
        state.users = original_users.clone();
        state.users.extend((1..=low).map(filler));
        let mut low = 0_usize;
        let mut high = 8 * 768;
        while low < high {
            let total = (low + high).div_ceil(2);
            for n in 0..8 {
                let extra = total.saturating_sub(n * 768).min(768);
                let remainder = extra % 3;
                let middle = match remainder {
                    0 => "",
                    1 => "é",
                    _ => "€",
                };
                let name = format!(
                    "{}{}{}",
                    "🦀".repeat(extra / 3),
                    middle,
                    "a".repeat(256 - extra / 3 - usize::from(remainder != 0))
                );
                state
                    .users
                    .get_mut(&Uuid::from_u128((n + 1) as u128))
                    .unwrap()
                    .resource
                    .profile
                    .display_name = Some(name);
            }
            if state.reserve().is_ok() {
                low = total;
            } else {
                high = total - 1;
            }
        }
        assert!(low < 8 * 768);
        // The last failed binary-search candidate is not the admitted state.
        for n in 0..8 {
            let extra = low.saturating_sub(n * 768).min(768);
            let remainder = extra % 3;
            let middle = match remainder {
                0 => "",
                1 => "é",
                _ => "€",
            };
            state
                .users
                .get_mut(&Uuid::from_u128((n + 1) as u128))
                .unwrap()
                .resource
                .profile
                .display_name = Some(format!(
                "{}{}{}",
                "🦀".repeat(extra / 3),
                middle,
                "a".repeat(256 - extra / 3 - usize::from(remainder != 0))
            ));
        }
        assert!(state.validate(auth.issuer()).is_ok());
        assert!(state.reserve().is_ok());
        assert!(auth.write_scim_snapshot(&state, etag).await.unwrap());
        let (entered, ready) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        *delayed.next.lock().unwrap() = Some(PausedPut {
            path: path.clone(),
            entered,
            release: resume,
        });
        let client = f.h.http.clone();
        let url = format!("{}{ROOT}/Users/{}", f.h.origin, f.outsider_user);
        let delete = tokio::spawn(async move {
            client
                .delete(url)
                .bearer_auth(TEST_SCIM_TOKEN)
                .send()
                .await
                .unwrap()
        });
        tokio::time::timeout(Duration::from_secs(30), ready)
            .await
            .unwrap()
            .unwrap();
        let (entered, ready) = oneshot::channel();
        let (resume, release_get) = oneshot::channel();
        *delayed.next_get.lock().unwrap() = Some(PausedGet {
            path: path.clone(),
            entered,
            release: release_get,
        });
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(30), ready)
            .await
            .unwrap()
            .unwrap();
        let committed = auth.scim_snapshot().await.unwrap().0;
        let row = &committed.users[&f.outsider_user];
        assert!(row.resource.deleted && row.resource.version == u64::MAX && row.deletion.is_some());
        if pending {
            assert_eq!(serde_json::to_value(&row.work).unwrap(), old_work);
            assert!(
                row.negative
                    .as_ref()
                    .is_some_and(|work| work.version == u64::MAX
                        && !work.active
                        && work.groups.is_empty())
            );
        } else {
            assert!(
                row.work
                    .as_ref()
                    .is_some_and(|work| work.version == u64::MAX
                        && !work.active
                        && work.groups.is_empty())
            );
        }
        assert!(committed.reserve().is_ok());
        resume.send(()).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(30), delete)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let finished = auth.scim_snapshot().await.unwrap().0;
        let row = &finished.users[&f.outsider_user];
        assert!(row.work.is_none() && row.negative.is_none() && row.deletion.is_some());
        assert!(matches!(
            row.fence,
            Some(ManagedProof::Exact {
                version: u64::MAX,
                active: false,
                ..
            })
        ));
        assert!(finished.reserve().is_ok());
        assert!(!f.active().await);
        f.h.close().await;
    }
}
