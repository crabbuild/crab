use super::*;
use crate::auth::tests::{drain_account_audit, shared_auth};
use std::sync::Arc;

#[tokio::test]
async fn two_negative_authorities_fit_while_sink_is_unavailable_and_reopen_preserves_events() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let auth = shared_auth(store.clone());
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
    let reopened = shared_auth(store);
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
    let auth = shared_auth(crab_storage::Store::new(Arc::new(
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
    assert_eq!(
        auth.prepare_account_audit().await.unwrap(),
        Preparation::Ready
    );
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
    let auth = shared_auth(store.clone());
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
    let restarted = shared_auth(store);
    let progress = restarted
        .reconcile_account_audit(&node.client)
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
        .reconcile_account_audit(&node.client)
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
    let auth = shared_auth(crab_storage::Store::new(Arc::new(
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
        let progress = auth.reconcile_account_audit(&node.client).await.unwrap();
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
        assert!(frames < 10);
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
    let auth = shared_auth(store.clone());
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
    let restarted = shared_auth(store);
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
