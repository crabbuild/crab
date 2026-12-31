use super::*;
use crate::auth::tests::{drain_account_audit, unprepared_auth};
use crab_storage::{StorageObservation, StorageObserver, StorageOperation, Store};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Lists(AtomicUsize);

impl StorageObserver for Lists {
    fn started(&self, operation: StorageOperation) {
        if operation == StorageOperation::List {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finished(&self, _: StorageObservation) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_audit_probes_empty_directories_only_after_a_quiet_single_frame() {
    let lists = Arc::new(Lists::default());
    let reads = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let store = Store::new(reads.clone()).with_storage_observer(lists.clone());
    let h = crate::tests::http::Harness::with_ci_key_store("audit-budget", store).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    for (repositories_complete, complete, expected) in [
        (true, true, 6),
        (true, true, 2),
        (true, true, 2),
        (false, false, 5),
        (true, true, 5),
        (true, true, 6),
    ] {
        reads.reset();
        lists.0.store(0, Ordering::Relaxed);
        let progress = auth
            .reconcile_account_audit(&cells, repositories_complete)
            .await
            .unwrap();
        assert_eq!(progress.failed, 0);
        assert_eq!(progress.sweep_complete, complete);
        assert_eq!(lists.0.load(Ordering::Relaxed), expected);
        assert_eq!(
            reads
                .requests()
                .iter()
                .filter(|read| read
                    .location
                    .ends_with("/security-audit/account-credentials-v2"))
                .count(),
            1
        );
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_audit_does_not_hide_arrivals_in_any_source_directory() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h = crate::tests::http::Harness::with_ci_key_store("audit-arrivals", store).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    assert!(
        auth.reconcile_account_audit(&cells, true)
            .await
            .unwrap()
            .sweep_complete
    );
    // Malformed records must surface as failures on the very next sweep.
    let sources = [
        "identity-sessions",
        "git-tokens",
        "credential-authorities/personal-tokens",
        "credential-authorities/s3-keys",
        "flows",
    ];
    for source in sources {
        let path = ObjectPath::from(format!("{}/{source}/broken", auth.state.prefix));
        auth.state
            .store
            .create_strict(&path, Bytes::from_static(b"invalid"))
            .await
            .unwrap();
    }
    let progress = auth.reconcile_account_audit(&cells, true).await.unwrap();
    assert_eq!(progress.failed as usize, sources.len());
    h.close().await;
}

#[tokio::test]
async fn two_negative_authorities_fit_while_sink_is_unavailable_and_reopen_preserves_events() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = unprepared_auth(store.clone());
    let managed = Managed {
        id: Uuid::new_v4(),
        version: 1,
        active: true,
    };
    auth.apply_managed("unknown", managed).await.unwrap();
    let held = auth
        .set_account_suspended([3; 32], "unknown", 1, true)
        .await
        .unwrap();
    let inactive = Managed {
        version: 2,
        active: false,
        ..managed
    };
    auth.apply_managed("unknown", inactive).await.unwrap();
    let before = auth.account_state("unknown").await.unwrap();
    assert!(before.suspended);
    assert_eq!(auth.account_audit_pending("unknown").await.unwrap(), 3);
    assert!(matches!(
        auth.set_account_suspended([4; 32], "unknown", before.revision, false)
            .await,
        Err(AuthError::Busy)
    ));
    let reopened = unprepared_auth(store);
    assert_eq!(reopened.account_state("unknown").await.unwrap(), before);
    assert_eq!(reopened.account_audit_pending("unknown").await.unwrap(), 3);
    // Repeating the same lifecycle and advancing an inactive source version are
    // not new credential revocations and consume no additional negative slot.
    reopened
        .apply_managed(
            "unknown",
            Managed {
                version: 3,
                ..inactive
            },
        )
        .await
        .unwrap();
    assert_eq!(reopened.account_state("unknown").await.unwrap(), before);
    assert_eq!(reopened.account_audit_pending("unknown").await.unwrap(), 3);
    assert_eq!(held.revision + 1, before.revision);
    drain_account_audit(&reopened).await;
    reopened
        .set_account_suspended([4; 32], "unknown", before.revision, false)
        .await
        .unwrap();
    assert!(reopened.account_state("unknown").await.unwrap().suspended);
}

#[tokio::test]
async fn explicit_legacy_preparation_preserves_zero_revision_and_binds_without_fake_events() {
    let auth = unprepared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let path = auth.state.account_path(auth.issuer(), "legacy");
    auth.state
        .store
        .create_strict(
            &path,
            Bytes::from_static(br#"{"revision":0,"suspended":false}"#),
        )
        .await
        .unwrap();
    assert!(auth.account_state("legacy").await.is_err());
    assert_eq!(prepare_all(&auth).await, Preparation::Ready);
    let (unbound, _) = auth.state.read_record(&path).await.unwrap();
    assert!(unbound.target.is_none() && unbound.outbox.is_empty());
    let state = auth
        .set_account_suspended([5; 32], "legacy", 0, false)
        .await
        .unwrap();
    let (bound, _) = auth.state.read_record(&path).await.unwrap();
    assert_eq!(state.revision, 0);
    assert_eq!(
        bound.target.unwrap(),
        IdentityKey {
            issuer: auth.issuer().into(),
            subject: "legacy".into()
        }
    );
    assert!(bound.outbox.is_empty());
}

#[test]
fn maximum_unicode_identity_and_all_three_reserved_events_fit_the_source_and_sink_bounds() {
    let target = IdentityKey {
        issuer: "😀".repeat(4096),
        subject: "𐀀".repeat(1024),
    };
    let active = Managed {
        id: Uuid::new_v4(),
        version: 1,
        active: true,
    };
    let inactive = Managed {
        version: 2,
        active: false,
        ..active
    };
    let mut record = AccountRecord {
        revision: 1,
        managed: Some(active),
        ..AccountRecord::default()
    };
    record
        .event(
            target.clone(),
            0,
            Initiator::Provisioning,
            Change::ManagedState {
                before: None,
                after: active,
            },
            true,
        )
        .unwrap();
    record.revision = 2;
    record.suspended = true;
    record
        .event(
            target.clone(),
            1,
            Initiator::Operator {
                certificate_sha256: [9; 32],
            },
            Change::OperatorHold {
                before: false,
                after: true,
            },
            false,
        )
        .unwrap();
    record.revision = 3;
    record.managed = Some(inactive);
    record
        .event(
            target.clone(),
            2,
            Initiator::Provisioning,
            Change::ManagedState {
                before: Some(active),
                after: inactive,
            },
            false,
        )
        .unwrap();
    record.validate().unwrap();
    assert!(serde_json::to_vec(&record).unwrap().len() <= MAX_ACCOUNT_BYTES);
    for pending in &record.outbox {
        assert!(pending.event(&target).bytes().unwrap().len() <= 32 * 1024);
    }
    // A structurally valid positive event may not consume a reserved negative
    // slot after another pending authority transition.
    record.revision = 4;
    assert!(matches!(
        record.event(
            target,
            3,
            Initiator::Operator {
                certificate_sha256: [9; 32]
            },
            Change::OperatorHold {
                before: true,
                after: false
            },
            true
        ),
        Err(AuthError::Busy)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_append_ack_reopens_once_and_stale_ack_cannot_clear_changed_digest() {
    use crate::cells::{Address, directory::security_audit, runtime};
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = unprepared_auth(store.clone());
    auth.set_account_suspended([4; 32], "outsider", 0, true)
        .await
        .unwrap();
    let path = auth.state.account_path(auth.issuer(), "outsider");
    let (source, _) = auth.state.read_record(&path).await.unwrap();
    let original = source.outbox[0].clone();
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    node.client.initialize(Address::Directory).await.unwrap();
    node.client
        .command::<security_audit::Prepare>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            (),
        )
        .await
        .unwrap();
    let ack = node
        .client
        .command::<security_audit::Append>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            security_audit::AppendInput {
                event: original.event(source.target.as_ref().unwrap()),
                digest: original.digest,
            },
        )
        .await
        .unwrap()
        .output;
    let restarted = unprepared_auth(store);
    let progress = restarted
        .reconcile_account_audit(&node.client, true)
        .await
        .unwrap();
    let recovered_pending = restarted.account_audit_pending("outsider").await.unwrap();
    let status = node
        .client
        .query::<security_audit::GetStatus>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    restarted
        .set_account_suspended([5; 32], "outsider", 1, false)
        .await
        .unwrap();
    restarted
        .reconcile_account_audit(&node.client, true)
        .await
        .unwrap();
    restarted
        .set_account_suspended([6; 32], "outsider", 2, true)
        .await
        .unwrap();
    let (mut current, etag) = restarted.state.read_record(&path).await.unwrap();
    current.outbox[0].delta.id = ack.id;
    current.outbox[0].digest = current.outbox[0]
        .event(current.target.as_ref().unwrap())
        .digest()
        .unwrap();
    restarted
        .state
        .write_record(&path, &current, etag)
        .await
        .unwrap();
    let before = serde_json::to_vec(&current).unwrap();
    let stale = restarted.state.acknowledge_account_event(&path, &ack).await;
    let (after, _) = restarted.state.read_record(&path).await.unwrap();
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!((progress.acknowledged, recovered_pending), (1, 0));
    assert_eq!(
        status,
        security_audit::Status::Ready {
            format: 1,
            through: 1
        }
    );
    assert!(matches!(stale, Err(AuthError::Invalid)));
    assert_eq!(before, serde_json::to_vec(&after).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn exhaustive_discovery_advances_past_failed_objects_to_unregistered_subjects() {
    use crate::cells::{Address, directory::security_audit, runtime};
    let auth = unprepared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    // InMemory deliberately lists its BTreeMap in order; place clean objects
    // ahead of pending ones to prove repeated operator frames retain the stream.
    for i in 1..=12 {
        let clean = ObjectPath::from(format!("{}/{i:064x}", auth.state.account_prefix));
        auth.state
            .store
            .create_strict(
                &clean,
                Bytes::from(serde_json::to_vec(&AccountRecord::default()).unwrap()),
            )
            .await
            .unwrap();
    }
    for i in 0..19 {
        auth.set_account_suspended([2; 32], &format!("unregistered-{i}"), 0, true)
            .await
            .unwrap();
    }
    let corrupt = ObjectPath::from(format!("{}/000-unreadable", auth.state.account_prefix));
    auth.state
        .store
        .create_strict(&corrupt, Bytes::from_static(br#"{"format":99}"#))
        .await
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    node.client.initialize(Address::Directory).await.unwrap();
    node.client
        .command::<security_audit::Prepare>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            (),
        )
        .await
        .unwrap();
    let mut acknowledged = 0;
    let mut failed = 0;
    let mut frames = 0;
    loop {
        let progress = auth
            .reconcile_account_audit(&node.client, true)
            .await
            .unwrap();
        acknowledged += progress.acknowledged;
        failed += progress.failed;
        frames += 1;
        if frames == 1 {
            assert_eq!(progress.acknowledged, 0);
        }
        assert!(progress.attempted <= 8);
        if progress.sweep_complete {
            break;
        }
        // Thirty-two account rows, three visits per coordinator frame.
        assert!(frames < 12);
    }
    let status = node
        .client
        .query::<security_audit::GetStatus>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let retained = auth
        .state
        .store
        .get_with_etag_bounded(&corrupt, 64)
        .await
        .unwrap()
        .0;
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(frames >= 3);
    assert_eq!((acknowledged, failed), (19, 1));
    assert_eq!(
        status,
        security_audit::Status::Ready {
            format: 1,
            through: 19
        }
    );
    assert_eq!(retained.as_ref(), br#"{"format":99}"#);
}

#[tokio::test]
async fn preparation_bounds_already_converted_reads_and_reopens_without_skipping_legacy() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_read_request_observer(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
    let auth = unprepared_auth(store.clone());
    for i in 1..=17 {
        let path = ObjectPath::from(format!("{}/{i:064x}", auth.state.account_prefix));
        auth.state
            .store
            .create_strict(
                &path,
                Bytes::from(serde_json::to_vec(&AccountRecord::default()).unwrap()),
            )
            .await
            .unwrap();
    }
    let legacy = auth
        .state
        .account_path(auth.issuer(), "legacy-after-converted");
    let original = br#"{"revision":0,"suspended":false}"#;
    auth.state
        .store
        .create_strict(&legacy, Bytes::from_static(original))
        .await
        .unwrap();
    reads.store(0, Ordering::Relaxed);
    assert_eq!(
        auth.prepare_account_audit().await.unwrap(),
        Preparation::Preparing
    );
    assert!(reads.load(Ordering::Relaxed) <= 10); // two control reads + eight objects
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&legacy, 1024)
            .await
            .unwrap()
            .0
            .as_ref(),
        original
    );
    // Process replacement loses the iterator, not migration authority. It safely
    // rereads converted records in bounded frames before reaching the old object.
    let restarted = unprepared_auth(store);
    let mut frames = 0;
    loop {
        reads.store(0, Ordering::Relaxed);
        let status = restarted.prepare_account_audit().await.unwrap();
        let count = reads.load(Ordering::Relaxed);
        assert!(
            count <= 10,
            "{count} provider reads in one preparation frame"
        );
        frames += 1;
        if status == Preparation::Ready {
            break;
        }
        assert!(frames < 10);
    }
    assert!(frames >= 3);
    let (record, _) = restarted.state.read_record(&legacy).await.unwrap();
    assert_eq!(record.revision, 0);
    assert!(record.target.is_none() && record.outbox.is_empty());
}

async fn prepare_all(auth: &Authentication) -> Preparation {
    for _ in 0..100 {
        let state = auth.prepare_account_audit().await.unwrap();
        if state == Preparation::Ready {
            return state;
        }
    }
    panic!("bounded preparation did not finish");
}

#[tokio::test]
async fn session_fence_fits_with_all_account_slots_without_changing_account_authority() {
    let auth = unprepared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let active = Managed {
        id: Uuid::new_v4(),
        version: 1,
        active: true,
    };
    auth.apply_managed("alice", active).await.unwrap();
    auth.set_account_suspended([255; 32], "alice", 1, true)
        .await
        .unwrap();
    auth.apply_managed(
        "alice",
        Managed {
            version: 2,
            active: false,
            ..active
        },
    )
    .await
    .unwrap();
    let before = auth.account_state("alice").await.unwrap();
    let intent = super::super::sessions::FenceIntent::new(
        IdentityKey {
            issuer: auth.issuer().into(),
            subject: "alice".into(),
        },
        Uuid::new_v4(),
        0,
    )
    .unwrap();
    auth.state.install_session_fence(&intent).await.unwrap();
    assert_eq!(auth.account_state("alice").await.unwrap(), before);
    assert_eq!(auth.account_audit_pending("alice").await.unwrap(), 4);
    assert!(matches!(
        auth.state
            .install_session_fence(
                &super::super::sessions::FenceIntent::new(intent.target.clone(), Uuid::new_v4(), 1)
                    .unwrap()
            )
            .await,
        Err(AuthError::AccountChanged)
    ));
    let (record, _) = auth
        .state
        .read_record(&auth.state.account_path(auth.issuer(), "alice"))
        .await
        .unwrap();
    assert_eq!(record.session_generation, 1);
    assert!(serde_json::to_vec(&record).unwrap().len() <= MAX_ACCOUNT_BYTES);
    for pending in &record.outbox {
        assert!(
            pending
                .event(record.target.as_ref().unwrap())
                .bytes()
                .unwrap()
                .len()
                <= 32 * 1024
        );
    }
}

#[tokio::test]
async fn account_v2_preparation_preserves_pending_event_bodies_and_digests() {
    let auth = unprepared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    auth.set_account_suspended([7; 32], "alice", 0, true)
        .await
        .unwrap();
    let path = auth.state.account_path(auth.issuer(), "alice");
    let (record, _) = auth.state.read_record(&path).await.unwrap();
    let before = record
        .outbox
        .iter()
        .map(|v| {
            (
                v.event(record.target.as_ref().unwrap()).bytes().unwrap(),
                v.digest,
            )
        })
        .collect::<Vec<_>>();
    let mut old = serde_json::to_value(&record).unwrap();
    let object = old.as_object_mut().unwrap();
    object.insert("format".into(), serde_json::json!(2));
    object.remove("session_generation");
    object.remove("pending_session_logout");
    for event in object.get_mut("outbox").unwrap().as_array_mut().unwrap() {
        event.as_object_mut().unwrap().remove("source");
    }
    auth.state
        .store
        .put_overwrite(&path, Bytes::from(serde_json::to_vec(&old).unwrap()))
        .await
        .unwrap();
    assert!(auth.account_state("alice").await.is_err());
    assert_eq!(prepare_all(&auth).await, Preparation::Ready);
    let (after, _) = auth.state.read_record(&path).await.unwrap();
    assert!(after.suspended);
    assert_eq!(after.revision, record.revision);
    assert_eq!(after.session_generation, 0);
    assert_eq!(
        after
            .outbox
            .iter()
            .map(|v| (
                v.event(after.target.as_ref().unwrap()).bytes().unwrap(),
                v.digest
            ))
            .collect::<Vec<_>>(),
        before
    );
}

#[tokio::test]
async fn late_session_event_is_delivered_while_the_account_stream_is_unfinished() {
    use crate::auth::{
        key,
        tests::{active_session, shared_auth},
    };
    use crate::cells::{Address, directory::security_audit, runtime};
    use futures_util::FutureExt;
    let auth = shared_auth(crab_storage::Store::new(Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    for i in 1..=128 {
        let path = ObjectPath::from(format!("{}/{i:064x}", auth.state.account_prefix));
        auth.state
            .store
            .create_strict(
                &path,
                Bytes::from(serde_json::to_vec(&AccountRecord::default()).unwrap()),
            )
            .await
            .unwrap();
    }
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    let outcome = std::panic::AssertUnwindSafe(tokio::time::timeout(
        std::time::Duration::from_secs(15),
        async {
            node.client.initialize(Address::Directory).await.unwrap();
            node.client
                .command::<security_audit::Prepare>(
                    Address::Directory,
                    app::mutation_identity().unwrap(),
                    (),
                )
                .await
                .unwrap();
            for _ in 0..2 {
                let progress = auth
                    .reconcile_account_audit(&node.client, true)
                    .await
                    .unwrap();
                assert_eq!(progress.acknowledged, 0);
                assert!(!progress.sweep_complete);
            }
            {
                let scan = auth.state.account_audit_scan.lock().await;
                assert!(scan.sessions_complete);
                assert!(!scan.accounts_complete);
            }
            let session = active_session(key("late-during-account-scan"));
            auth.store_session(session.clone()).await.unwrap();
            let progress = auth
                .reconcile_account_audit(&node.client, true)
                .await
                .unwrap();
            assert_eq!(progress.acknowledged, 1);
            assert_eq!(progress.failed, 0);
            assert!(!progress.sweep_complete);
            assert!(!auth.state.account_audit_scan.lock().await.accounts_complete);
            let path = auth.state.identity_session_path(
                &session.identity.issuer,
                &session.identity.subject,
                &session.session_key,
            );
            let marker = auth.state.marker(&path).await.unwrap().0;
            assert_eq!(
                serde_json::to_value(marker).unwrap()["outbox"],
                serde_json::json!([])
            );
            assert_eq!(
                node.client
                    .query::<security_audit::GetStatus>(Address::Directory, None, ())
                    .await
                    .unwrap()
                    .output,
                security_audit::Status::Ready {
                    format: 1,
                    through: 1
                }
            );
        },
    ))
    .catch_unwind()
    .await;
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
    outcome.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn continuing_audit_rechecks_scim_after_a_missing_directory() {
    let reads = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let store = crab_storage::Store::new(reads.clone());
    let h = crate::tests::http::Harness::with_ci_key_store("audit-long", store).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    let issuer_reads = || {
        reads
            .requests()
            .into_iter()
            .filter(|r| r.location.contains("/scim/"))
            .collect::<Vec<_>>()
    };
    reads.reset();
    auth.reconcile_account_audit(&cells, false).await.unwrap();
    let initial = issuer_reads();
    assert_eq!(initial.len(), 2);
    reads.reset();
    let quiet = auth.reconcile_account_audit(&cells, false).await.unwrap();
    assert_eq!(quiet.failed, 0);
    assert!(issuer_reads().is_empty());

    let path = initial
        .iter()
        .find(|r| r.location.ends_with("/directory"))
        .unwrap();
    auth.state
        .store
        .create_strict(
            &ObjectPath::from(path.location.clone()),
            Bytes::from_static(b"invalid"),
        )
        .await
        .unwrap();
    let arrival = auth.reconcile_account_audit(&cells, false).await.unwrap();
    assert_eq!(arrival.failed, 1);
    assert_eq!(issuer_reads().len(), 1);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_audit_listing_is_bounded_and_never_hides_a_credential() {
    let lists = Arc::new(Lists::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(lists.clone());
    let h = crate::tests::http::Harness::with_ci_key_store("audit-bounded", store).await;
    let auth = h.server.auth.as_ref().unwrap();
    let cells = h.server.cells().unwrap();
    let prefix = &auth.state.prefix;
    let path = ObjectPath::from(format!(
        "{prefix}/credential-authorities/personal-tokens/broken"
    ));
    auth.state
        .store
        .create_strict(&path, Bytes::from_static(b"invalid"))
        .await
        .unwrap();
    for (frame, expected) in [(0, 5), (1, 2), (2, 6), (3, 5)] {
        if frame == 2 {
            for i in 0..33 {
                let path = ObjectPath::from(format!("{prefix}/unrelated/{i}"));
                auth.state
                    .store
                    .create_strict(&path, Bytes::new())
                    .await
                    .unwrap();
            }
        }
        lists.0.store(0, Ordering::Relaxed);
        let result = auth.reconcile_account_audit(&cells, false).await.unwrap();
        assert_eq!(result.failed, 1, "frame {frame}");
        assert_eq!(lists.0.load(Ordering::Relaxed), expected, "frame {frame}");
    }
    h.close().await;
}
