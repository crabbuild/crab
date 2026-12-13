use super::*;

#[tokio::test]
async fn captured_proofs_check_the_new_descriptor_after_operation_close() {
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("source");
    std::fs::write(&key, b"first").unwrap();
    let proofs = LfsReadCache::default();
    let first = LfsReadSession::new(proofs.clone());
    let cancel = CancellationToken::new();
    let oid = Sha256::digest(b"first").into();
    first
        .read_opened_range(&key, File::open(&key).unwrap(), &oid, 5, 0..5, &cancel)
        .await
        .unwrap();
    first.close().await;
    std::fs::remove_file(&key).unwrap();
    std::fs::write(&key, b"other").unwrap();
    let second = LfsReadSession::new(proofs);
    let result = second
        .read_opened_range(&key, File::open(&key).unwrap(), &oid, 5, 0..5, &cancel)
        .await;
    second.close().await;
    assert!(matches!(result, Err(crate::LfsError::ObjectCorrupt { .. })));
}

#[tokio::test]
async fn captured_sources_do_not_reopen_paths_or_reuse_another_oid_proof() {
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("source");
    std::fs::write(&key, b"first").unwrap();
    let captured = File::open(&key).unwrap();
    let replacement = root.path().join("replacement");
    std::fs::write(&replacement, b"other").unwrap();
    #[cfg(unix)]
    std::fs::rename(&replacement, &key).unwrap();
    let session = LfsReadSession::default();
    let cancel = CancellationToken::new();
    let oid = Sha256::digest(b"first").into();
    let bytes = session
        .read_opened_range(&key, captured, &oid, 5, 0..5, &cancel)
        .await
        .unwrap();
    assert_eq!(bytes, b"first".as_slice());
    let wrong_oid = [0; 32];
    let invalid = session
        .read_opened_range(
            &key,
            File::open(&key).unwrap(),
            &wrong_oid,
            5,
            0..5,
            &cancel,
        )
        .await;
    session.close().await;
    assert!(matches!(
        invalid,
        Err(crate::LfsError::ObjectCorrupt { .. })
    ));
}

#[tokio::test]
async fn shared_proofs_survive_operation_close_until_the_cache_owner_releases_them() {
    let root = tempfile::tempdir().unwrap();
    let body = b"retained payload";
    let oid = Sha256::digest(body).into();
    let path = crate::local::object_path(root.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    let cache = LfsReadCache::default();
    let cancel = CancellationToken::new();
    let first = LfsReadSession::new(cache.clone());
    first
        .read_local_range(root.path(), &oid, body.len() as u64, 0..3, &cancel)
        .await
        .unwrap();
    first.close().await;
    std::fs::remove_file(&path).unwrap();
    let source = Arc::downgrade(
        &cache
            .local(path, oid, body.len() as u64, false)
            .unwrap()
            .unwrap(),
    );
    let second = LfsReadSession::new(cache.clone());
    let bytes = second
        .read_local_range(root.path(), &oid, body.len() as u64, 4..8, &cancel)
        .await
        .unwrap();
    second.close().await;
    assert_eq!(bytes, Some(Bytes::from_static(b"ined")));
    assert!(source.upgrade().is_some());
    drop(cache);
    assert!(source.upgrade().is_none());
}

#[tokio::test]
async fn absent_local_objects_do_not_reserve_the_requested_payload() {
    let root = tempfile::tempdir().unwrap();
    let session = LfsReadSession::default();
    let result = session
        .read_local_range(
            root.path(),
            &[0; 32],
            u64::MAX,
            0..u64::MAX,
            &CancellationToken::new(),
        )
        .await;
    session.close().await;
    assert!(result.unwrap().is_none());
}

#[tokio::test]
async fn cached_local_ranges_reject_changed_blocks_and_allow_fresh_repair() {
    let root = tempfile::tempdir().unwrap();
    let body = vec![b'a'; LOCAL_BLOCK_BYTES + 17];
    let oid = Sha256::digest(&body).into();
    let path = crate::local::object_path(root.path(), &oid);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &body).unwrap();
    let session = LfsReadSession::default();
    let cancel = CancellationToken::new();
    session
        .read_local_range(root.path(), &oid, body.len() as u64, 0..1, &cancel)
        .await
        .unwrap();
    let mut changed = body.clone();
    changed[LOCAL_BLOCK_BYTES - 1] = b'X';
    std::fs::write(&path, changed).unwrap();
    let invalid = session
        .read_local_range(root.path(), &oid, body.len() as u64, 0..1, &cancel)
        .await;
    std::fs::write(&path, &body).unwrap();
    let boundary = LOCAL_BLOCK_BYTES as u64;
    let repaired = session
        .read_local_range(
            root.path(),
            &oid,
            body.len() as u64,
            boundary - 2..boundary + 17,
            &cancel,
        )
        .await
        .unwrap();
    session.close().await;
    assert!(
        matches!(invalid, Err(crate::LfsError::ObjectCorrupt { .. }))
            && repaired == Some(Bytes::from(vec![b'a'; 19]))
    );
}

#[tokio::test]
async fn local_proof_retention_evicts_old_sources_and_close_releases_all() {
    let root = tempfile::tempdir().unwrap();
    let session = LfsReadSession::default();
    let cancel = CancellationToken::new();
    let mut identities = Vec::new();
    for value in 0..=MAX_LOCAL_FILES as u64 {
        let body = value.to_le_bytes();
        let oid = Sha256::digest(body).into();
        let path = crate::local::object_path(root.path(), &oid);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        session
            .read_local_range(root.path(), &oid, 8, 0..8, &cancel)
            .await
            .unwrap();
        std::fs::remove_file(path).unwrap();
        identities.push(oid);
    }
    let oldest = session
        .read_local_range(root.path(), &identities[0], 8, 0..8, &cancel)
        .await
        .unwrap();
    let newest = session
        .read_local_range(root.path(), identities.last().unwrap(), 8, 0..8, &cancel)
        .await
        .unwrap();
    session.close().await;
    let closed = session
        .read_local_range(root.path(), identities.last().unwrap(), 8, 0..8, &cancel)
        .await;
    assert!(
        oldest.is_none()
            && newest
                == Some(Bytes::copy_from_slice(
                    &(MAX_LOCAL_FILES as u64).to_le_bytes()
                ))
            && matches!(closed, Err(crate::LfsError::Io { source }) if source.kind() == std::io::ErrorKind::BrokenPipe)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn close_waits_for_detached_verification_and_rejects_new_work() {
    let session = LfsReadSession::default();
    let (release, wait) = std::sync::mpsc::channel();
    let (started, entered) = tokio::sync::oneshot::channel();
    let job = session
        .spawn_blocking(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        })
        .unwrap();
    entered.await.unwrap();
    drop(job);
    let mut close = Box::pin(session.close());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut close)
            .await
            .is_err()
    );
    assert!(session.spawn_blocking(|| ()).is_err());
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), close)
        .await
        .unwrap();
    session.close().await;
}
