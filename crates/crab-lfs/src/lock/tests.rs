#![expect(clippy::unwrap_used)]
use super::*;
use object_store::memory::InMemory;
use std::sync::Arc;

pub(super) async fn prepared(manager: &LfsLockManager) {
    use super::preparation::{CertificationAction, Certify, Operator, Phase};
    loop {
        let current = manager.preparation_status().await.unwrap();
        if current
            .as_ref()
            .is_some_and(|value| matches!(value.phase, Phase::Complete { .. }))
        {
            return;
        }
        manager
            .certify_preparation(Certify {
                source: manager.preparation_source().unwrap(),
                expected_revision: current.map_or(0, |value| value.revision),
                action: CertificationAction::Advance,
                operator: Operator {
                    authority: LockAuthority::Local,
                    reason: "Prepare isolated lock fixture".into(),
                },
                writers_drained: true,
            })
            .await
            .unwrap();
    }
}
pub(super) async fn manager() -> LfsLockManager {
    let manager = LfsLockManager::lfs(
        Store::new(Arc::new(InMemory::new())).with_target_identity([1; 32]),
        "repo",
    );
    prepared(&manager).await;
    manager
}
fn advisory(identity: &str) -> LockAuthority {
    LockAuthority::DirectStorageAdvisory {
        identity: identity.into(),
    }
}
fn account(id: u128) -> LockAuthority {
    LockAuthority::Account {
        account: uuid::Uuid::from_u128(id),
    }
}

#[tokio::test]
async fn malformed_lock_retains_json_source_for_point_and_page_reads() {
    use std::error::Error;

    let manager = manager().await;
    let path = Path::from(manager.lock_path("model.bin"));
    manager
        .store
        .put(&path, Bytes::from_static(b"{\n"))
        .await
        .unwrap();
    for result in [
        manager
            .find_by_path("model.bin")
            .await
            .map(|record| vec![record]),
        manager.list_page(None, None, None, 10).await,
    ] {
        let error = result.unwrap_err();
        assert!(
            matches!(&error, LfsLockError::Corrupt { path: stored, .. } if stored == path.as_ref())
        );
        let source = error
            .source()
            .and_then(|source| source.downcast_ref::<serde_json::Error>())
            .unwrap();
        assert_eq!(source.classify(), serde_json::error::Category::Eof);
        assert_eq!(source.line(), 2);
    }
}

#[tokio::test]
async fn lock_cycle_and_conflict_are_cas_backed() {
    let manager = manager().await;
    let first = manager
        .lock("model.bin", &advisory("alice"), "alice")
        .await
        .unwrap();
    assert_eq!(
        manager
            .lock("model.bin", &advisory("alice"), "alice")
            .await
            .unwrap(),
        first
    );
    assert!(matches!(
        manager.lock("model.bin", &advisory("bob"), "bob").await,
        Err(LfsLockError::Conflict { owner, .. }) if owner == "alice"
    ));
    manager
        .unlock_with_id("model.bin", &advisory("alice"), Some(&first.id))
        .await
        .unwrap();
    assert!(
        manager
            .lock("model.bin", &advisory("bob"), "bob")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn force_unlock_id_mismatch_preserves_replacement_lock() {
    let manager = manager().await;
    let first = manager
        .lock("model.bin", &advisory("alice"), "alice")
        .await
        .unwrap();
    manager
        .unlock_with_id("model.bin", &advisory("alice"), Some(&first.id))
        .await
        .unwrap();
    let replacement = manager
        .lock("model.bin", &advisory("bob"), "bob")
        .await
        .unwrap();

    assert!(matches!(
        manager.force_unlock_with_id("model.bin", &first.id).await,
        Err(LfsLockError::IdMismatch { .. })
    ));
    assert_eq!(
        manager.find_by_path("model.bin").await.unwrap(),
        replacement
    );
}

#[tokio::test]
async fn list_filters_released_records() {
    let manager = manager().await;
    let record = manager
        .lock("model.bin", &advisory("alice"), "alice")
        .await
        .unwrap();
    manager
        .unlock_with_id("model.bin", &advisory("alice"), Some(&record.id))
        .await
        .unwrap();
    assert!(manager.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn matching_unlock_retry_returns_the_existing_tombstone() {
    let manager = manager().await;
    let record = manager
        .lock("model.bin", &advisory("alice"), "alice")
        .await
        .unwrap();
    let first = manager
        .unlock_with_id("model.bin", &advisory("alice"), Some(&record.id))
        .await
        .unwrap();
    let retried = manager
        .unlock_with_id("model.bin", &advisory("alice"), Some(&record.id))
        .await
        .unwrap();

    assert_eq!(retried, first);
    assert!(retried.released_at.is_some());
    assert_eq!(
        manager
            .find_by_id_including_released(&record.id)
            .await
            .unwrap(),
        retried
    );
}
#[tokio::test]
async fn account_authority_survives_display_changes_without_sharing_advisory_or_other_accounts() {
    let manager = manager().await;
    let first = manager
        .lock("account.bin", &account(1), "Alice")
        .await
        .unwrap();
    assert_eq!(
        manager
            .lock("account.bin", &account(1), "Another login")
            .await
            .unwrap(),
        first
    );
    for authority in [
        account(2),
        advisory("Alice"),
        LockAuthority::Local,
        LockAuthority::Automation {
            organization: uuid::Uuid::from_u128(1),
            identity: uuid::Uuid::from_u128(1),
        },
    ] {
        assert!(matches!(
            manager.lock("account.bin", &authority, "Alice").await,
            Err(LfsLockError::Conflict { .. })
        ));
    }
}

#[tokio::test]
async fn expiration_replacement_and_missing_authority_keep_foreign_lock_checks_strict() {
    let manager = manager().await;
    manager
        .lock_with_expiry("expired.bin", &account(1), "Alice", Some(Duration::ZERO))
        .await
        .unwrap();
    let first = manager
        .lock("live.bin", &account(1), "Alice")
        .await
        .unwrap();
    let paths = vec!["expired.bin".into(), "live.bin".into()];
    assert_eq!(
        manager.check_conflicts(&paths, None).await.unwrap(),
        vec![first]
    );
    assert!(
        manager
            .check_conflicts(&paths, Some(&account(1)))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        manager
            .lock("expired.bin", &account(2), "Bob")
            .await
            .is_ok()
    );
}

#[test]
fn retired_active_and_unversioned_records_never_decode_as_live_authority() {
    let active = serde_json::json!({"format":2,"path":"asset.bin","authority":{"kind":"retired","source_digest":vec![0u8;32]},"owner":"old","locked_at":1,"id":"old"});
    assert!(serde_json::from_value::<LockRecord>(active).is_err());
    let retained = br#"{"path":"asset.bin","owner":"alice","locked_at":1,"id":"old"}"#;
    assert!(serde_json::from_slice::<LockRecord>(retained).is_err());
}
