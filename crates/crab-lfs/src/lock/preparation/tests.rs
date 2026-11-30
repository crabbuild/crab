#![expect(clippy::unwrap_used)]
use super::*;
use object_store::{ObjectStoreExt, memory::InMemory};
use std::sync::Arc;

fn manager() -> LfsLockManager {
    LfsLockManager::lfs(
        crab_storage::Store::new(Arc::new(InMemory::new())).with_target_identity([3; 32]),
        "retained",
    )
}
fn operator() -> Operator {
    Operator {
        authority: LockAuthority::Local,
        reason: "Explicitly retire ambiguous advisory ownership".into(),
    }
}
async fn certify(manager: &LfsLockManager) {
    crate::lock::tests::prepared(manager).await;
}
async fn seed(manager: &LfsLockManager) -> (Path, Bytes) {
    // Frozen v2.0.0-alpha.1 bytes, not a serialization of the new owner model.
    let bytes = Bytes::from_static(br#"{ "path":"asset.bin", "owner":"alice", "locked_at":42, "id":"retained-id", "expires_at":4000000000 }"#);
    let path = Path::from(manager.lock_path("asset.bin"));
    manager
        .store
        .create_strict(&path, bytes.clone())
        .await
        .unwrap();
    (path, bytes)
}
async fn input(manager: &LfsLockManager) -> Retire {
    let frame = manager.inspect_preparation(None).await.unwrap();
    Retire {
        source: frame.source,
        after: None,
        expected_frame: frame.digest,
        operator: operator(),
        writers_drained: true,
    }
}

#[tokio::test]
async fn ambiguous_legacy_owner_never_claims_an_account_and_ordinary_reads_preserve_source() {
    let manager = manager();
    let (path, bytes) = seed(&manager).await;
    let source = manager.preparation_source().unwrap();
    assert!(matches!(
        manager
            .lock(
                "asset.bin",
                &LockAuthority::Account {
                    account: uuid::Uuid::from_u128(1)
                },
                "alice"
            )
            .await,
        Err(LfsLockError::PreparationRequired)
    ));
    let frame = manager.inspect_preparation(None).await.unwrap();
    assert_eq!(
        (frame.source, frame.entries[0].state.clone()),
        (source, EntryState::RetirementRequired)
    );
    assert_eq!(manager.store.get_with_etag(&path).await.unwrap().0, bytes);
}

#[tokio::test]
async fn explicit_retirement_preserves_identity_times_expiry_and_exact_original_evidence() {
    let manager = manager();
    let (path, original) = seed(&manager).await;
    let input = input(&manager).await;
    let retired = manager.retire_preparation(input.clone()).await.unwrap();
    let record = &retired.records[0];
    assert_eq!(
        (
            &record.path,
            &record.id,
            &record.owner,
            record.locked_at,
            record.expires_at
        ),
        (
            &"asset.bin".to_owned(),
            &"retained-id".to_owned(),
            &"alice".to_owned(),
            42,
            Some(4000000000)
        )
    );
    let LockAuthority::Retired { source_digest } = record.authority else {
        panic!("retirement must never invent a live owner");
    };
    let evidence_path = manager.preparation_path(&format!(
        "evidence/{}.json",
        blake3::Hash::from_bytes(source_digest).to_hex()
    ));
    let evidence: Evidence =
        serde_json::from_slice(&manager.store.get_with_etag(&evidence_path).await.unwrap().0)
            .unwrap();
    assert_eq!(
        (evidence.key, evidence.original),
        (path.to_string(), original.to_vec())
    );
    assert_eq!(manager.retire_preparation(input).await.unwrap(), retired);
    certify(&manager).await;
    assert!(manager.list().await.unwrap().is_empty());
    assert!(
        manager
            .lock("asset.bin", &LockAuthority::Local, "operator")
            .await
            .unwrap()
            .id
            != "retained-id"
    );
}

#[tokio::test]
async fn undrained_or_changed_review_refuses_retirement_without_rewriting_source() {
    let manager = manager();
    let (path, original) = seed(&manager).await;
    let mut input = input(&manager).await;
    input.writers_drained = false;
    assert!(matches!(
        manager.retire_preparation(input.clone()).await,
        Err(Error::Invalid(_))
    ));
    input.writers_drained = true;
    input.expected_frame = [0; 32];
    assert!(matches!(
        manager.retire_preparation(input).await,
        Err(Error::Changed)
    ));
    assert_eq!(
        manager.store.get_with_etag(&path).await.unwrap().0,
        original
    );
}

#[tokio::test]
async fn interrupted_completion_recovers_the_same_retirement_without_releasing_reissued_lock() {
    let manager = manager();
    seed(&manager).await;
    let input = input(&manager).await;
    let retired = manager.retire_preparation(input.clone()).await.unwrap();
    let name = blake3::Hash::from_bytes(retired.digest).to_hex();
    // Lose only the completion write; immutable intent/evidence and CAS release remain.
    manager
        .store
        .inner()
        .delete(&manager.preparation_path(&format!("completed/{name}.json")))
        .await
        .unwrap();
    assert_eq!(
        manager.retire_preparation(input.clone()).await.unwrap(),
        retired
    );
    certify(&manager).await;
    let current = manager
        .lock("asset.bin", &LockAuthority::Local, "operator")
        .await
        .unwrap();
    assert_eq!(manager.retire_preparation(input).await.unwrap(), retired);
    assert_eq!(manager.find_by_path("asset.bin").await.unwrap(), current);
}

#[tokio::test]
async fn both_complete_passes_are_required_and_restart_closes_admission_first() {
    let manager = manager();
    let source = manager.preparation_source().unwrap();
    let first = manager
        .certify_preparation(Certify {
            source,
            expected_revision: 0,
            action: CertificationAction::Advance,
            operator: operator(),
            writers_drained: true,
        })
        .await
        .unwrap();
    assert!(matches!(first.phase, Phase::Verifying { .. }));
    assert!(matches!(
        manager.list().await,
        Err(LfsLockError::PreparationRequired)
    ));
    certify(&manager).await;
    seed(&manager).await;
    let current = manager.preparation_status().await.unwrap().unwrap();
    let restarted = manager
        .certify_preparation(Certify {
            source,
            expected_revision: current.revision,
            action: CertificationAction::Restart,
            operator: operator(),
            writers_drained: true,
        })
        .await
        .unwrap();
    assert!(matches!(restarted.phase, Phase::Capturing { .. }));
    assert!(matches!(
        manager.list().await,
        Err(LfsLockError::PreparationRequired)
    ));
}

#[tokio::test]
async fn storage_target_and_namespace_cannot_share_a_certificate() {
    let manager = manager();
    certify(&manager).await;
    let native = LfsLockManager::native(manager.store.clone(), "retained");
    assert!(matches!(
        native.list().await,
        Err(LfsLockError::PreparationRequired)
    ));
    let other = LfsLockManager::lfs(
        manager.store.clone().with_target_identity([4; 32]),
        "retained",
    );
    assert!(matches!(
        other.preparation_status().await,
        Err(Error::Changed)
    ));
    let raw = LfsLockManager::lfs(
        crab_storage::Store::new(Arc::new(InMemory::new())),
        "retained",
    );
    assert!(matches!(
        raw.preparation_status().await,
        Err(Error::UnboundStore)
    ));
}

#[tokio::test]
async fn inventory_pages_cover_every_retained_key_before_certification_can_open_serving() {
    let manager = manager();
    for index in 0..11 {
        let path = format!("asset-{index}.bin");
        let body = format!(
            "{{\"path\":\"{path}\",\"owner\":\"alice\",\"locked_at\":1,\"id\":\"old-{index}\",\"released_at\":2}}"
        );
        manager
            .store
            .create_strict(&Path::from(manager.lock_path(&path)), Bytes::from(body))
            .await
            .unwrap();
    }
    let mut after = None;
    let mut retired = 0;
    loop {
        let frame = manager.inspect_preparation(after.as_deref()).await.unwrap();
        assert!(frame.entries.len() <= PAGE_SIZE);
        let result = manager
            .retire_preparation(Retire {
                source: frame.source,
                after: frame.after,
                expected_frame: frame.digest,
                operator: operator(),
                writers_drained: true,
            })
            .await
            .unwrap();
        retired += result.records.len();
        after = frame.next;
        if after.is_none() {
            break;
        }
    }
    certify(&manager).await;
    assert_eq!(retired, 11);
    assert!(matches!(
        manager.preparation_status().await.unwrap().unwrap().phase,
        Phase::Complete { records: 11, .. }
    ));
}

#[tokio::test]
async fn a_new_key_between_inventory_passes_refuses_certification() {
    let manager = manager();
    let source = manager.preparation_source().unwrap();
    let first = manager
        .certify_preparation(Certify {
            source,
            expected_revision: 0,
            action: CertificationAction::Advance,
            operator: operator(),
            writers_drained: true,
        })
        .await
        .unwrap();
    let record = LockRecord {
        format: 2,
        path: "racing.bin".into(),
        authority: LockAuthority::Local,
        owner: "operator".into(),
        locked_at: 1,
        id: "racing-id".into(),
        expires_at: None,
        released_at: None,
    };
    manager
        .store
        .create_strict(
            &Path::from(manager.lock_path(&record.path)),
            Bytes::from(serde_json::to_vec(&record).unwrap()),
        )
        .await
        .unwrap();
    assert!(matches!(
        manager
            .certify_preparation(Certify {
                source,
                expected_revision: first.revision,
                action: CertificationAction::Advance,
                operator: operator(),
                writers_drained: true
            })
            .await,
        Err(Error::Changed)
    ));
    assert!(matches!(
        manager.list().await,
        Err(LfsLockError::PreparationRequired)
    ));
}

#[tokio::test]
async fn certification_recovers_only_the_exact_latest_checkpoint_intent() {
    let manager = manager();
    let input = Certify {
        source: manager.preparation_source().unwrap(),
        expected_revision: 0,
        action: CertificationAction::Advance,
        operator: operator(),
        writers_drained: true,
    };
    let first = manager.certify_preparation(input.clone()).await.unwrap();
    assert_eq!(
        manager.certify_preparation(input.clone()).await.unwrap(),
        first
    );
    let mut changed = input.clone();
    changed.action = CertificationAction::Restart;
    assert!(matches!(
        manager.certify_preparation(changed).await,
        Err(Error::Changed)
    ));
    let mut changed = input.clone();
    changed.operator.reason = "Another reviewed reason".into();
    assert!(matches!(
        manager.certify_preparation(changed).await,
        Err(Error::Changed)
    ));
    let mut changed = input.clone();
    changed.operator.authority = LockAuthority::Account {
        account: uuid::Uuid::from_u128(1),
    };
    assert!(matches!(
        manager.certify_preparation(changed).await,
        Err(Error::Changed)
    ));
    let mut changed = input.clone();
    changed.writers_drained = false;
    assert!(matches!(
        manager.certify_preparation(changed).await,
        Err(Error::Invalid(_))
    ));
    let complete = manager
        .certify_preparation(Certify {
            expected_revision: first.revision,
            ..input.clone()
        })
        .await
        .unwrap();
    assert!(matches!(complete.phase, Phase::Complete { .. }));
    assert!(matches!(
        manager.certify_preparation(input.clone()).await,
        Err(Error::Changed)
    ));
    let restart = Certify {
        expected_revision: complete.revision,
        action: CertificationAction::Restart,
        ..input
    };
    let closed = manager.certify_preparation(restart.clone()).await.unwrap();
    assert_eq!(manager.certify_preparation(restart).await.unwrap(), closed);
    assert!(matches!(
        manager.list().await,
        Err(LfsLockError::PreparationRequired)
    ));
}

#[tokio::test]
async fn malformed_inventory_certificates_refuse_serving_and_preserve_exact_metadata() {
    let manager = manager();
    certify(&manager).await;
    let complete = manager.preparation_status().await.unwrap().unwrap();
    let seed = manager.seed().unwrap();
    let path = manager.preparation_path("inventory.json");
    let mut invalid = Vec::new();
    let mut value = complete.clone();
    value.intent = [0; 32];
    invalid.push(value);
    let mut value = complete.clone();
    value.revision = 0;
    invalid.push(value);
    let mut value = complete.clone();
    value.revision = certificate::MAX_REVISION + 1;
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Complete {
        digest: [9; 32],
        records: 0,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Complete {
        digest: [9; 32],
        records: 9,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Capturing {
        after: None,
        digest: seed,
        records: 8,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Capturing {
        after: Some("other/namespace/key".into()),
        digest: [9; 32],
        records: 8,
    };
    invalid.push(value);
    let mut value = complete.clone();
    value.phase = Phase::Verifying {
        after: Some(manager.lock_path("asset.bin")),
        digest: [9; 32],
        records: 8,
        captured: [9; 32],
        captured_records: 8,
    };
    invalid.push(value);
    for value in invalid {
        let bytes = Bytes::from(serde_json::to_vec(&value).unwrap());
        manager
            .store
            .inner()
            .put(&path, bytes.clone().into())
            .await
            .unwrap();
        assert!(matches!(
            manager.preparation_status().await,
            Err(Error::Changed)
        ));
        assert!(matches!(
            manager.list().await,
            Err(LfsLockError::Preparation(_))
        ));
        assert_eq!(manager.store.get_with_etag(&path).await.unwrap().0, bytes);
    }
    let mut missing_intent = serde_json::to_value(complete).unwrap();
    missing_intent.as_object_mut().unwrap().remove("intent");
    manager
        .store
        .inner()
        .put(
            &path,
            Bytes::from(serde_json::to_vec(&missing_intent).unwrap()).into(),
        )
        .await
        .unwrap();
    assert!(matches!(
        manager.preparation_status().await,
        Err(Error::Json(_))
    ));
}
