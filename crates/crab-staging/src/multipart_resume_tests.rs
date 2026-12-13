use super::*;

const LEASE: Duration = Duration::from_secs(60);

fn target() -> MultipartTarget {
    MultipartTarget {
        provider: "s3".into(),
        host: "endpoint".into(),
        container: "bucket".into(),
        key: "repo/xorb".into(),
    }
}

fn open_in_memory() -> MultipartRegistry {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    let mut registry = MultipartRegistry { conn };
    registry.run_migrations().unwrap();
    registry
}

fn acquire(registry: &mut MultipartRegistry, owner: &str, now: i64) -> MultipartClaim {
    match registry
        .claim(&target(), b"payload", &[7; 32], 10, 4, owner, now, LEASE)
        .unwrap()
    {
        ClaimOutcome::Acquired(claim) => claim,
        ClaimOutcome::Busy => panic!("claim unexpectedly busy"),
    }
}

#[test]
fn active_lease_excludes_other_owner() {
    let mut registry = open_in_memory();
    acquire(&mut registry, "owner-1", 100);
    let outcome = registry
        .claim(
            &target(),
            b"payload",
            &[7; 32],
            10,
            4,
            "owner-2",
            101,
            LEASE,
        )
        .unwrap();
    assert_eq!(outcome, ClaimOutcome::Busy);
}

#[test]
fn expired_lease_is_taken_over_with_parts_preserved() {
    let mut registry = open_in_memory();
    let first = acquire(&mut registry, "owner-1", 100);
    assert!(
        registry
            .bind_upload(&first.lease, "upload", 100, LEASE)
            .unwrap()
    );
    assert!(
        registry
            .record_part(
                &first.lease,
                &CompletedPart {
                    part_number: 0,
                    etag: "etag".into(),
                    size: 4,
                },
                100,
                LEASE,
            )
            .unwrap()
    );
    let second = acquire(&mut registry, "owner-2", 161);
    assert_eq!(second.upload_id.as_deref(), Some("upload"));
    assert_eq!(second.completed_parts.len(), 1);
    assert_eq!(second.lease.owner_token, "owner-2");
}

#[test]
fn stale_owner_cannot_record_complete_or_delete() {
    let mut registry = open_in_memory();
    let first = acquire(&mut registry, "owner-1", 100);
    let _second = acquire(&mut registry, "owner-2", 161);
    assert!(
        !registry
            .bind_upload(&first.lease, "stale", 161, LEASE)
            .unwrap()
    );
    assert!(
        !registry
            .record_part(
                &first.lease,
                &CompletedPart {
                    part_number: 0,
                    etag: "stale".into(),
                    size: 4,
                },
                161,
                LEASE,
            )
            .unwrap()
    );
    assert!(!registry.complete_owned(&first.lease, 161).unwrap());
}

#[test]
fn expired_owner_cannot_complete_without_reacquiring_lease() {
    let mut registry = open_in_memory();
    let claim = acquire(&mut registry, "owner", 100);

    assert!(!registry.complete_owned(&claim.lease, 161).unwrap());
    let resumed = acquire(&mut registry, "owner", 161);
    assert!(registry.complete_owned(&resumed.lease, 161).unwrap());
}

#[test]
fn abandoned_scan_rejects_a_clock_before_epoch() {
    let mut registry = open_in_memory();
    let claim = acquire(&mut registry, "owner", 100);
    let invalid_now = UNIX_EPOCH - Duration::from_secs(1);
    let error = registry
        .find_abandoned(invalid_now, Duration::ZERO)
        .expect_err("invalid time must not turn an active lease into an abandoned upload");
    let StagingError::Io(source) = error else {
        panic!("unexpected error: {error}")
    };
    assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
    assert!(source.get_ref().unwrap().is::<std::time::SystemTimeError>());
    assert!(registry.renew(&claim.lease, 101, LEASE).unwrap());
}

#[test]
fn heartbeat_keeps_old_upload_out_of_fsck() {
    let mut registry = open_in_memory();
    let claim = acquire(&mut registry, "owner", 100);
    assert!(registry.renew(&claim.lease, 150, LEASE).unwrap());
    let abandoned = registry
        .find_abandoned(
            UNIX_EPOCH + Duration::from_secs(190),
            Duration::from_secs(30),
        )
        .unwrap();
    assert!(abandoned.is_empty());
}

#[test]
fn fsck_claim_loses_race_to_resumed_owner() {
    let mut registry = open_in_memory();
    let first = acquire(&mut registry, "owner-1", 100);
    assert!(registry.release_owned(&first.lease, 100).unwrap());
    let observed = registry
        .find_abandoned(UNIX_EPOCH + Duration::from_secs(101), Duration::ZERO)
        .unwrap()
        .pop()
        .expect("released upload is visible to fsck");
    let _resumed = acquire(&mut registry, "owner-2", 101);
    let fsck = registry
        .claim_abandoned("owner-1", observed.revision, "fsck", 101, LEASE)
        .unwrap();
    assert!(fsck.is_none());
}

#[test]
fn fsck_claim_refuses_replacement_after_resume_race() {
    let mut registry = open_in_memory();
    let first = acquire(&mut registry, "owner-1", 100);
    assert!(
        registry
            .bind_upload(&first.lease, "old-upload", 100, LEASE)
            .unwrap()
    );
    assert!(registry.release_owned(&first.lease, 100).unwrap());
    let observed = registry
        .find_abandoned(UNIX_EPOCH + Duration::from_secs(101), Duration::ZERO)
        .unwrap()
        .pop()
        .expect("released upload is visible to fsck");

    let resumed = acquire(&mut registry, "owner-2", 101);
    assert!(
        registry
            .reset_owned(&resumed.lease, b"payload", &[7; 32], 10, 4, 101, LEASE,)
            .unwrap()
    );
    assert!(
        registry
            .bind_upload(&resumed.lease, "new-upload", 101, LEASE)
            .unwrap()
    );
    assert!(registry.release_owned(&resumed.lease, 101).unwrap());

    let claim = registry
        .claim_abandoned("owner-1", observed.revision, "fsck", 102, LEASE)
        .unwrap();

    assert!(claim.is_none());
}

#[test]
fn exact_destination_distinguishes_provider_and_host() {
    let mut registry = open_in_memory();
    acquire(&mut registry, "owner-1", 100);
    let mut other = target();
    other.host = "other-endpoint".into();
    let outcome = registry
        .claim(&other, b"payload", &[7; 32], 10, 4, "owner-2", 100, LEASE)
        .unwrap();
    assert!(matches!(outcome, ClaimOutcome::Acquired(_)));
}

#[test]
fn prototype_schema_is_replaced_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("multipart.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE multipart_uploads (
                upload_id TEXT PRIMARY KEY,
                xorb_hash BLOB NOT NULL,
                bucket TEXT NOT NULL,
                key TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                completed INTEGER NOT NULL
             );",
    )
    .unwrap();
    drop(conn);
    let mut registry = MultipartRegistry::open(&path).unwrap();
    acquire(&mut registry, "owner", 100);
    drop(registry);
    MultipartRegistry::open(&path).unwrap();
}

#[test]
fn concurrent_resumers_on_independent_connections_have_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("multipart.db");
    let mut registry = MultipartRegistry::open(&path).unwrap();
    let original = acquire(&mut registry, "original", 100);
    assert!(
        registry
            .bind_upload(&original.lease, "existing-upload", 100, LEASE)
            .unwrap()
    );
    let part = CompletedPart {
        part_number: 0,
        etag: "existing-part".into(),
        size: 4,
    };
    assert!(
        registry
            .record_part(&original.lease, &part, 100, LEASE)
            .unwrap()
    );
    drop(registry);

    // Separate SQLite connections share only the on-disk database, not a
    // process-local mutex. Both contenders resume the same expired session.
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let contenders = ["resumer-a", "resumer-b"].map(|owner| {
        let path = path.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        std::thread::spawn(move || {
            let mut registry = MultipartRegistry::open(&path).unwrap();
            barrier.wait();
            registry
                .claim(&target(), b"payload", &[7; 32], 10, 4, owner, 161, LEASE)
                .unwrap()
        })
    });
    let outcomes = contenders.map(|thread| thread.join().unwrap());
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, ClaimOutcome::Busy))
            .count(),
        1
    );
    let winner = outcomes
        .into_iter()
        .find_map(|outcome| match outcome {
            ClaimOutcome::Acquired(claim) => Some(claim),
            ClaimOutcome::Busy => None,
        })
        .unwrap();
    assert_eq!(winner.upload_id.as_deref(), Some("existing-upload"));
    assert_eq!(winner.completed_parts, vec![part]);
    let registry = MultipartRegistry::open(&path).unwrap();
    assert!(!registry.complete_owned(&original.lease, 162).unwrap());
    assert!(registry.complete_owned(&winner.lease, 162).unwrap());
}

#[test]
fn concurrent_initializer_rechecks_schema_after_acquiring_write_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};

    static WAITING_FOR_MIGRATION: AtomicBool = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("multipart.db");
    let mut registry = MultipartRegistry::open(&path).unwrap();
    let claim = acquire(&mut registry, "owner", 100);
    registry
        .conn
        .pragma_update(None, "user_version", 0)
        .unwrap();
    let tx = registry
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .unwrap();

    // The second initializer sees the old committed version until this
    // transaction commits, exactly as during prototype retirement.
    let other = std::thread::spawn(move || {
        let conn = Connection::open(path).unwrap();
        conn.busy_handler(Some(|_| {
            WAITING_FOR_MIGRATION.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
            true
        }))
        .unwrap();
        let mut other = MultipartRegistry { conn };
        other.run_migrations().unwrap();
        other
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !WAITING_FOR_MIGRATION.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "initializer did not reach the write lock"
        );
        std::thread::yield_now();
    }
    tx.commit().unwrap();
    let other = other.join().unwrap();

    assert!(other.renew(&claim.lease, 101, LEASE).unwrap());
}
