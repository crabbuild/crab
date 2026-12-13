use super::*;
use tokio_util::sync::CancellationToken;

fn private_tempdir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory
}

#[tokio::test]
async fn git_pack_cache_roundtrip_accounting_and_cleanup() {
    let directory = private_tempdir();
    let body = b"authenticated pack bytes";
    let hash = blake3::hash(body);
    let source = directory.path().join("source");
    tokio::fs::write(&source, body).await.unwrap();
    let cache = LocalCache::with_limits(directory.path().join("cache"), Some(1024), None);
    cache
        .put_git_pack_file(&hash, &source, body.len() as u64)
        .await
        .unwrap();
    let destination = directory.path().join("output");
    assert!(
        cache
            .copy_git_pack_if_present(&hash, body.len() as u64, &destination)
            .await
            .unwrap()
    );
    assert_eq!(tokio::fs::read(&destination).await.unwrap(), body);
    let stats = cache.stats().await.unwrap();
    assert_eq!(
        (stats.git_pack_count, stats.git_pack_bytes),
        (1, body.len() as u64)
    );
    let health = crate::health::inspect_cache(&cache.root, Some(1024), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        health.families["git-pack"].usage.logical_bytes,
        body.len() as u64
    );
    assert_eq!(cache.verify().await.unwrap().valid, 1);
    let clean = crate::clean_cache(&cache.root, false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (clean.files_removed, clean.bytes_reclaimed),
        (1, body.len() as u64)
    );
}

#[tokio::test]
async fn git_pack_cache_rejects_corruption_and_respects_capacity() {
    let directory = private_tempdir();
    let body = b"authenticated pack bytes";
    let hash = blake3::hash(body);
    let source = directory.path().join("source");
    tokio::fs::write(&source, body).await.unwrap();
    let bounded = LocalCache::with_limits(directory.path().join("bounded"), Some(1), None);
    bounded
        .put_git_pack_file(&hash, &source, body.len() as u64)
        .await
        .unwrap();
    assert!(!bounded.git_pack_path(&hash).exists());
    let cache = LocalCache::new(directory.path().join("cache"));
    cache
        .put_git_pack_file(&hash, &source, body.len() as u64)
        .await
        .unwrap();
    let corrupt = vec![b'X'; body.len()];
    tokio::fs::write(cache.git_pack_path(&hash), &corrupt)
        .await
        .unwrap();
    let destination = directory.path().join("output");
    assert!(
        !cache
            .copy_git_pack_if_present(&hash, body.len() as u64, &destination)
            .await
            .unwrap()
    );
    assert!(!cache.git_pack_path(&hash).exists());
    tokio::fs::write(&source, &corrupt).await.unwrap();
    assert!(
        cache
            .put_git_pack_file(&hash, &source, body.len() as u64)
            .await
            .is_err()
    );
    assert!(!cache.git_pack_path(&hash).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn copy_on_write_verification_turns_cache_read_errors_into_misses() {
    let directory = private_tempdir();
    let mut input = tokio::fs::File::open(directory.path()).await.unwrap();

    let result = verify_pack_file(
        &mut input,
        &blake3::hash(b"authenticated pack bytes"),
        25,
        directory.path(),
    )
    .await;

    assert!(
        matches!(result, Ok(Err(CacheError::Io(_)))),
        "unexpected verification result: {result:?}"
    );
}

#[tokio::test]
async fn git_pack_request_and_destination_failures_do_not_evict_healthy_bytes() {
    let directory = private_tempdir();
    let body = b"authenticated pack bytes";
    let hash = blake3::hash(body);
    let source = directory.path().join("source");
    tokio::fs::write(&source, body).await.unwrap();
    let cache = LocalCache::new(directory.path().join("cache"));
    cache
        .put_git_pack_file(&hash, &source, body.len() as u64)
        .await
        .unwrap();
    let blocked_destination = directory.path().join("blocked-destination");
    tokio::fs::create_dir(&blocked_destination).await.unwrap();
    assert!(
        !cache
            .copy_git_pack_if_present(
                &hash,
                body.len() as u64 + 1,
                &directory.path().join("wrong-length"),
            )
            .await
            .unwrap()
    );
    assert!(matches!(
        cache
            .copy_git_pack_if_present(&hash, body.len() as u64, &blocked_destination)
            .await,
        Err(CacheError::Io(_))
    ));
    assert_eq!(
        tokio::fs::read(cache.git_pack_path(&hash)).await.unwrap(),
        body
    );
    let destination = directory.path().join("output");
    assert!(
        cache
            .copy_git_pack_if_present(&hash, body.len() as u64, &destination)
            .await
            .unwrap()
    );
    assert_eq!(tokio::fs::read(&destination).await.unwrap(), body);
    let prune = LocalCache::with_limits(cache.root.clone(), Some(0), None)
        .prune()
        .await
        .unwrap();
    assert_eq!(
        (prune.git_packs_evicted, prune.bytes_freed),
        (1, body.len() as u64)
    );
    assert_eq!(cache.stats().await.unwrap().git_pack_count, 0);
}
