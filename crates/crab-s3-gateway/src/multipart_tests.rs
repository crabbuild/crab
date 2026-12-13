use std::sync::Arc;

use super::*;
use crate::{RepositoryAccess, RepositoryConfig, RepositoryMember};

async fn fixture() -> Repository {
    fixture_with_limits(64, 50_000_000_000_000, 604_800).await
}

async fn fixture_with_limits(
    max_active_multipart_uploads: usize,
    multipart_staging_bytes_per_upload: u64,
    multipart_upload_ttl_seconds: u64,
) -> Repository {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "multipart-test".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    Repository::new(
        RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "repo".to_owned(),
            provider: crab_storage::StorageProviderKind::Local,
            bucket: "memory".to_owned(),
            prefix: "multipart-test".to_owned(),
            default_branch: "main".to_owned(),
            members: vec![RepositoryMember {
                principal: "user".to_owned(),
                access: RepositoryAccess::Write,
            }],
            protected_branches: vec![],
            git_blob_max_bytes: 1024 * 1024,
            max_active_multipart_uploads,
            multipart_staging_bytes_per_upload,
            multipart_upload_ttl_seconds,
        },
        store,
    )
    .unwrap()
}

async fn spool(bytes: &[u8]) -> crate::content::Spool {
    let metrics = crate::metrics::Metrics::new().unwrap();
    let mut writer = crate::content::SpoolWriter::new(&metrics, None)
        .await
        .unwrap();
    writer.write(bytes, u64::MAX).await.unwrap();
    writer.finish().await.unwrap()
}

async fn create_session(repository: &Repository) -> Session {
    create_session_at(repository, "main/file.bin", 10)
        .await
        .unwrap()
}

async fn create_session_at(repository: &Repository, key: &str, now: u64) -> Result<Session> {
    create(
        repository,
        Initiation {
            bucket: "repo",
            key,
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now,
        },
    )
    .await
}

#[tokio::test]
async fn cancelled_state_retry_stops_without_waiting() {
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();

    assert!(matches!(
        wait_for_state_retry("01TESTUPLOAD00000000000000", 1, 5, &cancel).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn capacity_slot_is_reused_without_stale_release() {
    let repository = fixture_with_limits(1, 50_000_000_000_000, 100).await;
    let first = create_session(&repository).await;
    let first_reservation = CapacityReservation {
        number: first.capacity_slot,
        generation: first.capacity_generation,
    };
    let saturated = create_session_at(&repository, "main/second.bin", 11).await;
    abort(&repository, load(&repository, &first.id).await.unwrap())
        .await
        .unwrap();
    let replacement = create_session_at(&repository, "main/replacement.bin", 12)
        .await
        .unwrap();
    release_capacity(&repository, &first.id, &first_reservation)
        .await
        .unwrap();
    let still_saturated = create_session_at(&repository, "main/fourth.bin", 13).await;

    assert!(
        matches!(saturated, Err(Error::Capacity))
            && replacement.capacity_generation > first.capacity_generation
            && matches!(still_saturated, Err(Error::Capacity))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_cannot_exceed_distributed_capacity() {
    let repository = Arc::new(fixture_with_limits(8, 50_000_000_000_000, 100).await);
    let barrier = Arc::new(tokio::sync::Barrier::new(64));
    let mut creates = tokio::task::JoinSet::new();
    for number in 0..64 {
        let repository = Arc::clone(&repository);
        let barrier = Arc::clone(&barrier);
        creates.spawn(async move {
            barrier.wait().await;
            create_session_at(&repository, &format!("main/{number}.bin"), 10).await
        });
    }
    let mut created = 0;
    let mut saturated = 0;
    while let Some(result) = creates.join_next().await {
        match result.unwrap() {
            Ok(_) => created += 1,
            Err(Error::Capacity) => saturated += 1,
            Err(error) => panic!("unexpected create error: {error}"),
        }
    }

    assert_eq!((created, saturated), (8, 56));
}

#[tokio::test]
async fn registered_parts_cannot_exceed_the_persisted_byte_budget() {
    let repository = fixture_with_limits(4, 10, 100).await;
    let session = create_session(&repository).await;
    let first_body = Bytes::from_static(b"12345678");
    let first_spool = spool(&first_body).await;
    register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &first_spool,
        crate::gateway::md5_hex(&first_body),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let second_body = Bytes::from_static(b"four");
    let second_spool = spool(&second_body).await;
    let result = register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        2,
        &second_spool,
        crate::gateway::md5_hex(&second_body),
        crate::attributes::Checksums::default(),
        12,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    let reloaded = load(&repository, &session.id).await.unwrap();
    let prefix = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{}/", session.id));

    assert!(
        matches!(result, Err(Error::Capacity))
            && reloaded.session.parts.len() == 1
            && repository.store.list_prefix(&prefix).await.unwrap().len() == 1
    );
}

#[tokio::test]
async fn pending_transfers_cannot_exceed_the_persisted_byte_budget() {
    let repository = fixture_with_limits(1, 10, 100).await;
    let session = create_session(&repository).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    reserve_transfer(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        8,
        11,
        &cancel,
    )
    .await
    .unwrap();
    let result = reserve_transfer(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        2,
        3,
        12,
        &cancel,
    )
    .await;
    let reloaded = load(&repository, &session.id).await.unwrap();

    assert!(
        matches!(result, Err(Error::Capacity))
            && reloaded.session.pending_transfers.len() == 1
            && pending_bytes(&reloaded.session).unwrap() == 8
    );
}

#[tokio::test]
async fn frozen_session_releases_capacity_after_late_transfer_cleanup() {
    let repository = fixture_with_limits(1, 20, 100).await;
    let session = create_session(&repository).await;
    let selected_body = Bytes::from_static(b"ready");
    let selected_spool = spool(&selected_body).await;
    let selected_etag = crate::gateway::md5_hex(&selected_body);
    register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &selected_spool,
        selected_etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let transfer = reserve_transfer(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        2,
        7,
        12,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let payload = Bytes::from_static(b"pending");
    repository
        .store
        .put_exact(
            &repository.layout.repo_path(&transfer.reservation.path),
            payload.clone(),
        )
        .await
        .unwrap();
    let (frozen, _) = freeze(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        &[(1, selected_etag)],
        20,
    )
    .await
    .unwrap();
    assert_eq!(frozen.pending_transfers.len(), 1);
    complete(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        "completed-etag".to_owned(),
        crate::attributes::Checksums::default(),
    )
    .await
    .unwrap();
    let saturated = create_session_at(&repository, "main/saturated.bin", 13).await;
    let part = Part {
        number: transfer.reservation.number,
        etag: crate::gateway::md5_hex(&payload),
        size: transfer.reservation.size,
        modified_seconds: 12,
        checksums: crate::attributes::Checksums::default(),
        path: transfer.reservation.path.clone(),
    };

    cleanup_failed_transfer(&repository, &transfer, &part).await;

    let terminal = load(&repository, &session.id).await.unwrap();
    let replacement = create_session_at(&repository, "main/replacement.bin", 14).await;
    assert!(
        matches!(saturated, Err(Error::Capacity))
            && terminal.session.pending_transfers.is_empty()
            && matches!(
                repository
                    .store
                    .head(&repository.layout.repo_path(&part.path))
                    .await,
                Err(crab_storage::StorageError::NotFound { .. })
            )
            && replacement.is_ok()
    );
}

#[tokio::test]
async fn sweep_reclaims_crashed_transfer_only_after_provider_grace() {
    let repository = fixture_with_limits(1, 10, 10).await;
    let session = create_session(&repository).await;
    let transfer = reserve_transfer(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        7,
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let path = repository.layout.repo_path(&transfer.reservation.path);
    repository
        .store
        .put_exact(&path, Bytes::from_static(b"pending"))
        .await
        .unwrap();
    abort(&repository, load(&repository, &session.id).await.unwrap())
        .await
        .unwrap();

    let before = sweep(
        &repository,
        session.expires_seconds + TRANSFER_RECLAIM_GRACE_SECONDS - 1,
    )
    .await
    .unwrap();
    let saturated = create_session_at(&repository, "main/saturated.bin", 21).await;
    let after = sweep(
        &repository,
        session.expires_seconds + TRANSFER_RECLAIM_GRACE_SECONDS,
    )
    .await
    .unwrap();
    let replacement = create_session_at(&repository, "main/replacement.bin", 22).await;

    assert!(
        before.terminal_cleanups == 0
            && matches!(saturated, Err(Error::Capacity))
            && after.terminal_cleanups == 1
            && matches!(
                repository.store.head(&path).await,
                Err(crab_storage::StorageError::NotFound { .. })
            )
            && replacement.is_ok()
    );
}

#[tokio::test]
async fn sweep_expires_open_upload_and_releases_its_capacity() {
    let repository = fixture_with_limits(1, 50_000_000_000_000, 10).await;
    let session = create_session(&repository).await;
    let body = Bytes::from_static(b"temporary bytes");
    let body_spool = spool(&body).await;
    register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &body_spool,
        crate::gateway::md5_hex(&body),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let before = sweep(&repository, 19).await.unwrap();
    let after = sweep(&repository, 20).await.unwrap();
    let terminal = load(&repository, &session.id).await.unwrap();
    let replacement = create_session_at(&repository, "main/replacement.bin", 20).await;
    let prefix = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{}/", session.id));

    assert!(
        before.expired == 0
            && after.expired == 1
            && matches!(terminal.session.state, State::Aborted)
            && repository
                .store
                .list_prefix(&prefix)
                .await
                .unwrap()
                .is_empty()
            && replacement.is_ok()
    );
}

#[tokio::test]
async fn sweep_reports_a_corrupt_capacity_record_as_a_failure() {
    let repository = fixture_with_limits(1, 50_000_000_000_000, 10).await;
    create_session(&repository).await;
    let path = capacity_path(&repository, 0);
    let (_, etag) = repository.store.get_with_etag(&path).await.unwrap();
    repository
        .store
        .update(&path, Bytes::from_static(b"not-json"), etag)
        .await
        .unwrap();

    let stats = sweep(&repository, 20).await.unwrap();

    assert_eq!(stats.reconciliation_failures, 1);
}

#[tokio::test]
async fn configuration_change_does_not_shorten_an_existing_upload() {
    let mut repository = fixture_with_limits(1, 50_000_000_000_000, 100).await;
    let session = create_session(&repository).await;
    repository.config.multipart_upload_ttl_seconds = 1;

    let stats = sweep(&repository, 20).await.unwrap();
    let loaded = load_open(&repository, &session.id, 20).await;

    assert!(stats.expired == 0 && loaded.is_ok());
}

#[tokio::test]
async fn sweep_never_expires_a_frozen_completion() {
    let repository = fixture_with_limits(1, 50_000_000_000_000, 10).await;
    let session = create_session(&repository).await;
    let body = Bytes::from_static(b"frozen bytes");
    let body_spool = spool(&body).await;
    let etag = crate::gateway::md5_hex(&body);
    register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &body_spool,
        etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    freeze(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        &[(1, etag)],
        u64::MAX,
    )
    .await
    .unwrap();

    let mut stats = sweep(&repository, 20).await.unwrap();
    let completing = stats.take_completing();
    let frozen = load(&repository, &session.id).await.unwrap();
    let saturated = create_session_at(&repository, "main/replacement.bin", 20).await;

    assert!(
        stats.expired == 0
            && completing.len() == 1
            && matches!(frozen.session.state, State::Completing)
            && matches!(saturated, Err(Error::Capacity))
    );
}

#[tokio::test]
async fn sweep_reclaims_a_slot_and_payload_without_a_session_record() {
    let repository = fixture_with_limits(1, 50_000_000_000_000, 10).await;
    let upload_id = ulid::Ulid::new().to_string();
    acquire_capacity(&repository, &upload_id, 10, 20)
        .await
        .unwrap();
    let payload = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{upload_id}/1/orphan/transfer"));
    repository
        .store
        .put_exact(&payload, Bytes::from_static(b"orphan"))
        .await
        .unwrap();

    let stats = sweep(&repository, 20).await.unwrap();
    let replacement = create_session_at(&repository, "main/replacement.bin", 20).await;

    assert!(
        stats.missing_cleanups == 1
            && matches!(
                repository.store.head(&payload).await,
                Err(crab_storage::StorageError::NotFound { .. })
            )
            && replacement.is_ok()
    );
}

#[tokio::test]
async fn parts_and_abort_survive_fresh_catalog_reads() {
    let repository = fixture().await;
    let session = create(
        &repository,
        Initiation {
            bucket: "repo",
            key: "main/file.bin",
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    let loaded = load(&repository, &session.id).await.unwrap();
    let body = Bytes::from_static(b"part bytes");
    let etag = crate::gateway::md5_hex(&body);
    let spool = spool(&body).await;
    register_part(
        &repository,
        loaded,
        1,
        &spool,
        etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();

    let reloaded = load(&repository, &session.id).await.unwrap();
    assert_eq!(reloaded.session.parts[&1].etag, etag);
    assert_eq!(
        part_bytes(&repository, &reloaded.session.parts[&1])
            .await
            .unwrap(),
        body
    );
    let listed = list(&repository, 11).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0],
        ListedUpload {
            id: session.id.clone(),
            key: session.key.clone(),
            principal: "user".to_owned(),
            created_seconds: session.created_seconds,
            checksum_algorithm: None,
            checksum_type: None,
        }
    );

    abort(&repository, reloaded).await.unwrap();
    assert!(list(&repository, 12).await.unwrap().is_empty());
    let terminal = load(&repository, &session.id).await.unwrap();
    assert!(
        matches!(terminal.session.state, State::Aborted)
            && matches!(
                load_open(&repository, &session.id, 12).await,
                Err(Error::NotOpen)
            )
            && matches!(
                load_completion(&repository, &session.id, 12).await,
                Err(Error::NotOpen)
            )
    );
}

#[tokio::test]
async fn replacement_reclaims_the_previous_part_payload() {
    let repository = fixture().await;
    let session = create_session(&repository).await;
    let first_body = Bytes::from_static(b"first version");
    let first_spool = spool(&first_body).await;
    let first = register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &first_spool,
        crate::gateway::md5_hex(&first_body),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let second_body = Bytes::from_static(b"second version");
    let second_spool = spool(&second_body).await;
    let second = register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &second_spool,
        crate::gateway::md5_hex(&second_body),
        crate::attributes::Checksums::default(),
        12,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();

    let old = repository
        .store
        .head(&repository.layout.repo_path(&first.path))
        .await;
    let new_exists = repository
        .store
        .head(&repository.layout.repo_path(&second.path))
        .await
        .is_ok();
    assert_eq!(
        (
            matches!(old, Err(crab_storage::StorageError::NotFound { .. })),
            new_exists,
        ),
        (true, true)
    );
}

#[tokio::test]
async fn sweep_reclaims_a_replacement_left_retired_by_process_exit() {
    let repository = fixture_with_limits(1, 100, 100).await;
    let session = create_session(&repository).await;
    let old_body = Bytes::from_static(b"old payload");
    let old_spool = spool(&old_body).await;
    let old = register_part(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        &old_spool,
        crate::gateway::md5_hex(&old_body),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let new_body = Bytes::from_static(b"new payload");
    let transfer = reserve_transfer(
        &repository,
        load(&repository, &session.id).await.unwrap(),
        1,
        new_body.len() as u64,
        12,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    repository
        .store
        .put_exact(
            &repository.layout.repo_path(&transfer.reservation.path),
            new_body.clone(),
        )
        .await
        .unwrap();
    let new = Part {
        number: 1,
        etag: crate::gateway::md5_hex(&new_body),
        size: new_body.len() as u64,
        modified_seconds: 12,
        checksums: crate::attributes::Checksums::default(),
        path: transfer.reservation.path.clone(),
    };
    let mut registered = load(&repository, &session.id).await.unwrap();
    registered.session.parts.insert(1, new.clone());
    registered.session.pending_transfers.remove(&transfer.id);
    registered
        .session
        .retired_parts
        .insert(old.path.clone(), old.clone());
    registered.session.revision = registered.session.revision.saturating_add(1);
    save(&repository, &registered).await.unwrap();

    sweep(&repository, 12).await.unwrap();

    let reloaded = load(&repository, &session.id).await.unwrap();
    assert!(
        reloaded.session.parts[&1] == new
            && reloaded.session.retired_parts.is_empty()
            && matches!(
                repository
                    .store
                    .head(&repository.layout.repo_path(&old.path))
                    .await,
                Err(crab_storage::StorageError::NotFound { .. })
            )
            && repository
                .store
                .head(&repository.layout.repo_path(&new.path))
                .await
                .is_ok()
    );
}

#[tokio::test]
async fn late_registration_reclaims_its_rejected_payload() {
    let repository = fixture().await;
    let session = create_session(&repository).await;
    let stale = load(&repository, &session.id).await.unwrap();
    abort(&repository, load(&repository, &session.id).await.unwrap())
        .await
        .unwrap();
    let body = Bytes::from_static(b"late payload");
    let body_spool = spool(&body).await;

    let error = register_part(
        &repository,
        stale,
        1,
        &body_spool,
        crate::gateway::md5_hex(&body),
        crate::attributes::Checksums::default(),
        12,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap_err();
    let prefix = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{}/", session.id));

    assert!(
        matches!(error, Error::NotOpen)
            && repository
                .store
                .list_prefix(&prefix)
                .await
                .unwrap()
                .is_empty()
    );
}

#[tokio::test]
async fn parts_stream_replays_selected_parts_in_order() {
    use futures_util::TryStreamExt as _;

    let repository = fixture().await;
    let session = create(
        &repository,
        Initiation {
            bucket: "repo",
            key: "main/file.bin",
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    for (number, body) in [(1, b"first ".as_slice()), (2, b"second".as_slice())] {
        let loaded = load(&repository, &session.id).await.unwrap();
        let spool = spool(body).await;
        register_part(
            &repository,
            loaded,
            number,
            &spool,
            crate::gateway::md5_hex(body),
            crate::attributes::Checksums::default(),
            10 + number as u64,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    let loaded = load(&repository, &session.id).await.unwrap();
    let parts = loaded.session.parts.into_values().collect::<Vec<_>>();
    let chunks = parts_stream(&repository, &parts)
        .try_collect::<Vec<_>>()
        .await
        .unwrap();

    assert_eq!(chunks.concat(), b"first second");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_fanout_distinct_parts_merge_without_client_retries() {
    let repository = Arc::new(fixture().await);
    let session = create(
        &repository,
        Initiation {
            bucket: "repo",
            key: "main/file.bin",
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(64));
    let mut writes = tokio::task::JoinSet::new();
    for number in 1..=64 {
        let repository = Arc::clone(&repository);
        let upload_id = session.id.clone();
        let barrier = Arc::clone(&barrier);
        writes.spawn(async move {
            let body = Bytes::from(format!("part-{number}"));
            let spool = spool(&body).await;
            let loaded = load(&repository, &upload_id).await.unwrap();
            barrier.wait().await;
            register_part(
                &repository,
                loaded,
                number,
                &spool,
                crate::gateway::md5_hex(&body),
                crate::attributes::Checksums::default(),
                10 + number as u64,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
        });
    }
    while let Some(result) = writes.join_next().await {
        result.unwrap().unwrap();
    }
    let reloaded = load(&repository, &session.id).await.unwrap();
    assert_eq!(
        reloaded.session.parts.keys().copied().collect::<Vec<_>>(),
        (1..=64).collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_replacements_retain_only_the_winning_payload() {
    let repository = Arc::new(fixture().await);
    let session = create_session(&repository).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(32));
    let mut writes = tokio::task::JoinSet::new();
    for replacement in 0..32 {
        let repository = Arc::clone(&repository);
        let upload_id = session.id.clone();
        let barrier = Arc::clone(&barrier);
        writes.spawn(async move {
            let body = Bytes::from(format!("replacement-{replacement}"));
            let body_spool = spool(&body).await;
            let loaded = load(&repository, &upload_id).await.unwrap();
            barrier.wait().await;
            register_part(
                &repository,
                loaded,
                1,
                &body_spool,
                crate::gateway::md5_hex(&body),
                crate::attributes::Checksums::default(),
                10 + replacement,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
        });
    }
    while let Some(result) = writes.join_next().await {
        result.unwrap().unwrap();
    }
    let reloaded = load(&repository, &session.id).await.unwrap();
    let winner = &reloaded.session.parts[&1];
    let prefix = repository
        .layout
        .repo_path(&format!("s3/multipart/parts/{}/", session.id));
    let objects = repository.store.list_prefix(&prefix).await.unwrap();

    assert_eq!(
        objects
            .iter()
            .map(|object| object.location.clone())
            .collect::<Vec<_>>(),
        vec![repository.layout.repo_path(&winner.path)]
    );
}

#[tokio::test]
async fn identical_completion_can_resume_and_return_recorded_outcome() {
    let repository = fixture().await;
    let session = create(
        &repository,
        Initiation {
            bucket: "repo",
            key: "main/file.bin",
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    let body = Bytes::from_static(b"final part");
    let etag = crate::gateway::md5_hex(&body);
    let loaded = load(&repository, &session.id).await.unwrap();
    let spool = spool(&body).await;
    register_part(
        &repository,
        loaded,
        1,
        &spool,
        etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    let selected = vec![(1, etag)];
    let loaded = load(&repository, &session.id).await.unwrap();
    freeze(&repository, loaded, &selected, 1024).await.unwrap();
    let loaded = load(&repository, &session.id).await.unwrap();
    freeze(&repository, loaded, &selected, 1024).await.unwrap();
    let checksums = crate::attributes::Checksums::default();
    record_completion_outcome(&repository, &session.id, "result-etag", &checksums)
        .await
        .unwrap();
    record_completion_outcome(&repository, &session.id, "result-etag", &checksums)
        .await
        .unwrap();
    let loaded = load(&repository, &session.id).await.unwrap();
    complete(&repository, loaded, "result-etag".to_owned(), checksums)
        .await
        .unwrap();

    let loaded = load_completion(&repository, &session.id, u64::MAX)
        .await
        .unwrap();
    assert_eq!(
        completed_etag(&loaded.session, &selected).unwrap(),
        Some("result-etag")
    );
    assert!(completed_etag(&loaded.session, &[(2, "other".to_owned())]).is_err());
}
