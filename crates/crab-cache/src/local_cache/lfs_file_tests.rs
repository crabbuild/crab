use super::*;
use tokio_util::sync::CancellationToken;

fn cache(directory: &tempfile::TempDir) -> Arc<LocalCache> {
    Arc::new(LocalCache::new(directory.path().join("cache")))
}

async fn retain(cache: &Arc<LocalCache>, body: &[u8]) -> [u8; 32] {
    let oid = Sha256::digest(body).into();
    let mut fill = cache
        .begin_lfs_fill(&oid, body.len() as u64)
        .await
        .unwrap()
        .unwrap();
    fill.write(body).await.unwrap();
    fill.commit().await.unwrap();
    oid
}

#[tokio::test]
async fn lfs_read_and_reservation_report_the_same_physical_root() {
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let root = cache(&first_dir);
    let cache_a = Arc::new(root.for_authorized_reads(&[1; 32]));
    let cache_b = Arc::new(root.for_authorized_reads(&[2; 32]));
    let independent = cache(&second_dir);
    let body = b"same LFS object";
    let oid = Sha256::digest(body).into();
    let size = body.len() as u64;
    let mut fill = cache_a.begin_lfs_fill(&oid, size).await.unwrap().unwrap();
    let root = fill.root_fingerprint().unwrap();
    fill.write(body).await.unwrap();
    fill.commit().await.unwrap();

    let read = cache_a.open_lfs_file(&oid, size).await.unwrap().unwrap();
    assert_eq!(read.root_fingerprint().unwrap(), root);
    let other_namespace = cache_b.begin_lfs_fill(&oid, size).await.unwrap().unwrap();
    assert_eq!(other_namespace.root_fingerprint().unwrap(), root);
    other_namespace.abort().await.unwrap();
    let other_root = independent
        .begin_lfs_fill(&oid, size)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(other_root.root_fingerprint().unwrap(), root);
    other_root.abort().await.unwrap();
}

#[tokio::test]
async fn complete_lfs_uses_native_sha256_accounting_and_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let cache = cache(&directory);
    let body = b"complete LFS retained bytes";
    let oid = retain(&cache, body).await;
    let source = cache
        .open_lfs_file(&oid, body.len() as u64)
        .await
        .unwrap()
        .unwrap();
    let mut file = source.reader().unwrap();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).unwrap();
    drop(file);
    source.finish::<CacheError>(Ok(())).await.unwrap();
    assert_eq!(bytes, body);
    let stats = cache.stats().await.unwrap();
    assert_eq!((stats.lfs_count, stats.lfs_bytes), (1, body.len() as u64));
    assert_eq!(cache.verify().await.unwrap().valid, 1);
    let report = crate::health::inspect_cache(cache.root(), None, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        report.families["lfs"].usage.logical_bytes,
        body.len() as u64
    );
    let removed = crate::clean_cache(cache.root(), false, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        (removed.files_removed, removed.bytes_reclaimed),
        (1, body.len() as u64)
    );
}

#[tokio::test]
async fn incomplete_wrong_hash_and_cancelled_fills_never_publish() {
    let directory = tempfile::tempdir().unwrap();
    let cache = cache(&directory);
    let oid = Sha256::digest(b"right").into();
    for body in [b"short".as_slice(), b"wrong".as_slice()] {
        let size = if body == b"short" { 6 } else { 5 };
        let mut fill = cache.begin_lfs_fill(&oid, size).await.unwrap().unwrap();
        fill.write(body).await.unwrap();
        assert!(fill.commit().await.is_err());
        assert!(!cache.lfs_path(&oid).exists());
    }
    let mut fill = cache.begin_lfs_fill(&oid, 5).await.unwrap().unwrap();
    fill.write(b"ri").await.unwrap();
    fill.abort().await.unwrap();
    cache.catalog().maintain().await.unwrap();
    assert_eq!(
        crate::CacheCatalog::read_only_stats(cache.catalog().root())
            .unwrap()
            .temporary_bytes,
        0
    );
    assert!(!cache.lfs_path(&oid).exists());
}

#[tokio::test]
async fn corruption_is_verified_and_a_caller_size_disagreement_is_non_destructive() {
    let directory = tempfile::tempdir().unwrap();
    let cache = cache(&directory);
    let body = b"same declared length";
    let oid = retain(&cache, body).await;
    assert!(
        cache
            .open_lfs_file(&oid, body.len() as u64 + 1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(cache.lfs_path(&oid).exists());
    tokio::fs::write(cache.lfs_path(&oid), vec![0; body.len()])
        .await
        .unwrap();
    assert_eq!(cache.verify().await.unwrap().corrupt, 1);
    assert!(!cache.lfs_path(&oid).exists());
}

#[tokio::test]
async fn shared_root_policy_controls_namespaced_lfs_and_rejects_zero_retention() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let catalog = crate::CacheCatalog::new(root.clone(), None);
    let cache = Arc::new(LocalCache::namespaced(catalog.clone(), &"a".repeat(64)).unwrap());
    let oid = retain(&cache, b"retained LFS").await;
    let reading = cache.open_lfs_file(&oid, 12).await.unwrap().unwrap();
    catalog.set_retention_budget(Some(0)).await.unwrap();
    catalog.maintain().await.unwrap();
    assert!(
        cache.lfs_path(&oid).exists(),
        "an active captured read must survive pressure"
    );
    reading.finish::<CacheError>(Ok(())).await.unwrap();
    catalog.maintain().await.unwrap();
    assert!(!cache.lfs_path(&oid).exists());
    assert!(cache.begin_lfs_fill(&oid, 12).await.unwrap().is_none());
    assert_eq!(
        crate::CacheCatalog::read_only_stats(&root)
            .unwrap()
            .temporary_bytes,
        0
    );
}
