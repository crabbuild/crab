use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;

#[cfg(unix)]
mod maintenance;
mod namespaces;
#[cfg(unix)]
mod read_repair;
mod read_through;

fn temp_cache() -> (tempfile::TempDir, LocalCache) {
    let dir = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(dir.path().join("cache"));
    (dir, cache)
}

#[test]
fn prepare_proves_private_cache_writes_and_catalog_readiness() {
    let (_dir, cache) = temp_cache();

    cache.prepare().unwrap();

    assert!(cache.root().is_dir());
    assert!(cache.root().join(".catalog.sqlite").is_file());
    assert_eq!(
        crate::CacheCatalog::read_only_stats(cache.root()).unwrap(),
        crate::CacheCatalogStats::default()
    );
    assert!(std::fs::read_dir(cache.root()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".write-probe-")
    }));
}

#[tokio::test]
async fn clean_bloom_is_private_budgeted_and_disposable() {
    let (_dir, cache) = temp_cache();
    assert!(cache.read_clean_bloom().unwrap().is_none());
    assert!(!cache.root.exists());
    cache.put_clean_bloom(b"hint").unwrap();
    let reopened = LocalCache::new(cache.root.clone());
    assert_eq!(reopened.read_clean_bloom().unwrap().unwrap(), b"hint");
    assert_eq!(
        crate::CacheCatalog::read_only_stats(&cache.root)
            .unwrap()
            .total_bytes,
        4
    );
    let report = crate::clean_cache(
        &cache.root,
        false,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.bytes_reclaimed, 4);
    assert!(reopened.read_clean_bloom().unwrap().is_none());
}

#[tokio::test]
async fn ref_transaction_hits_coalesce_recent_recency_writes() {
    let (_dir, cache) = temp_cache();
    let body: &[u8] = b"transaction";
    let key = CacheKey::RefTransaction(blake3::hash(body));
    cache.put(&key, body).await.unwrap();
    let path = cache.hash_path(&key);
    let recent = std::fs::metadata(&path).unwrap().modified().unwrap();

    assert_eq!(
        cache
            .get_or_fetch(&key, || async { unreachable!() })
            .await
            .unwrap(),
        body
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        recent
    );

    let stale = std::time::UNIX_EPOCH + Duration::from_secs(1);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stale)
        .unwrap();
    assert_eq!(
        cache
            .get_or_fetch(&key, || async { unreachable!() })
            .await
            .unwrap(),
        body
    );
    assert!(std::fs::metadata(path).unwrap().modified().unwrap() > stale);
}

#[test]
fn clean_bloom_over_budget_does_not_create_a_root() {
    let (dir, _cache) = temp_cache();
    let cache = LocalCache::with_limits(dir.path().join("tiny"), 1, None);
    cache.put_clean_bloom(b"hint").unwrap();
    assert!(!cache.root.exists());
}

#[cfg(unix)]
#[test]
fn clean_bloom_never_follows_unsafe_roots_or_leaf_links() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let (dir, cache) = temp_cache();
    let target = dir.path().join("target");
    std::fs::write(&target, b"retained").unwrap();
    symlink(dir.path(), &cache.root).unwrap();
    assert!(cache.put_clean_bloom(b"hint").is_err());
    assert!(cache.read_clean_bloom().is_err());
    std::fs::remove_file(&cache.root).unwrap();

    std::fs::create_dir(&cache.root).unwrap();
    std::fs::set_permissions(&cache.root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(cache.put_clean_bloom(b"hint").is_err());
    assert!(cache.read_clean_bloom().is_err());
    assert_eq!(
        std::fs::metadata(&cache.root).unwrap().permissions().mode() & 0o777,
        0o755
    );
    std::fs::remove_dir(&cache.root).unwrap();

    cache.put_clean_bloom(b"hint").unwrap();
    let path = cache.root.join("hints/clean-bloom.bin");
    std::fs::remove_file(&path).unwrap();
    symlink(&target, &path).unwrap();
    assert!(cache.read_clean_bloom().is_err());
    // Descriptor-relative rename replaces the link itself, never its
    // target. Reads reject the link; a fresh private publication is safe.
    cache.put_clean_bloom(b"replacement").unwrap();
    assert_eq!(cache.read_clean_bloom().unwrap().unwrap(), b"replacement");
    assert_eq!(std::fs::read(&target).unwrap(), b"retained");
}

#[test]
fn clean_bloom_rejects_oversized_reads_and_writes() {
    let (_dir, cache) = temp_cache();
    let oversized = vec![0; 1024 * 1024 + 1];
    assert!(cache.put_clean_bloom(&oversized).is_err());
    assert!(!cache.root.exists());
    cache.put_clean_bloom(b"hint").unwrap();
    let path = cache.root.join("hints/clean-bloom.bin");
    std::fs::write(path, &oversized).unwrap();
    assert!(matches!(
        cache.read_clean_bloom(),
        Err(CacheError::CorruptObject { .. })
    ));
}

fn test_xorb(data: &[u8]) -> (MerkleHash, Bytes) {
    let chunk = Chunk::new(Bytes::copy_from_slice(data));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).unwrap();
    let mut xorbs = builder.finalize().unwrap();
    let xorb = xorbs.pop().unwrap();
    (xorb.hash, xorb.bytes)
}

fn test_xorb_with_chunks(chunks: &[&[u8]]) -> (Vec<MerkleHash>, MerkleHash, Bytes) {
    let mut builder = XorbBuilder::new();
    let mut chunk_hashes = Vec::new();
    for data in chunks {
        let chunk = Chunk::new(Bytes::copy_from_slice(data));
        chunk_hashes.push(chunk.hash);
        builder.push(&chunk, RunId(0)).unwrap();
    }
    let mut xorbs = builder.finalize().unwrap();
    let xorb = xorbs.pop().unwrap();
    (chunk_hashes, xorb.hash, xorb.bytes)
}

#[tokio::test]
async fn put_and_get_chunk() {
    let (_dir, cache) = temp_cache();
    let data = b"hello chunk";
    let hash = compute_data_hash(data);
    let key = CacheKey::Chunk(hash);

    cache.put(&key, data).await.unwrap();
    assert!(cache.contains(&key).await);

    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(&fetched[..], data);
}

#[cfg(unix)]
#[tokio::test]
async fn put_creates_private_directories_and_file() {
    use std::os::unix::fs::MetadataExt as _;

    let (_dir, cache) = temp_cache();
    let data = b"private cache bytes";
    let key = CacheKey::Chunk(compute_data_hash(data));

    cache.put(&key, data).await.unwrap();

    let path = cache.hash_path(&key);
    assert_eq!(
        std::fs::symlink_metadata(path.parent().unwrap())
            .unwrap()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::symlink_metadata(path).unwrap().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn put_and_get_shard() {
    let (_dir, cache) = temp_cache();
    let data = b"shard payload";
    let hash = compute_data_hash(data);
    let key = CacheKey::Shard(hash);

    cache.put(&key, data).await.unwrap();
    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(&fetched[..], data);
}

#[tokio::test]
async fn get_or_fetch_calls_fetch_on_miss() {
    let (_dir, cache) = temp_cache();
    let data = b"fetched data";
    let hash = compute_data_hash(data);
    let key = CacheKey::Chunk(hash);

    let result = cache
        .get_or_fetch(&key, || async { Ok(Bytes::from_static(data)) })
        .await
        .unwrap();
    assert_eq!(&result[..], data);

    // Second call should hit cache.
    let result2 = cache
        .get_or_fetch(&key, || async { panic!("should not fetch again") })
        .await
        .unwrap();
    assert_eq!(&result2[..], data);
}

#[tokio::test]
async fn bounded_read_does_not_serve_an_oversized_cached_body() {
    let (_dir, cache) = temp_cache();
    let data = Bytes::from_static(b"oversized cached body");
    let key = CacheKey::Shard(compute_data_hash(&data));
    let path = cache.hash_path(&key);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&path, &data).await.unwrap();

    let error = cache
        .get_or_fetch_bounded_with(&key, 4, || async {
            Err::<Bytes, CacheError>(CacheError::CorruptObject {
                path: "fetch sentinel".to_owned(),
                reason: "oversized cache must not be served".to_owned(),
            })
        })
        .await
        .unwrap_err();

    assert!(matches!(error, CacheError::CorruptObject { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_cold_misses_fetch_one_object_once() {
    let (_dir, cache) = temp_cache();
    let cache = Arc::new(cache);
    let data = Bytes::from_static(b"single flight payload");
    let key = CacheKey::Chunk(compute_data_hash(&data));
    let fetches = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();

    for _ in 0..8 {
        let cache = Arc::clone(&cache);
        let key = key.clone();
        let data = data.clone();
        let fetches = Arc::clone(&fetches);
        tasks.push(tokio::spawn(async move {
            cache
                .get_or_fetch(&key, || async move {
                    fetches.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    Ok(data)
                })
                .await
        }));
    }

    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap(), data);
    }
    assert_eq!(fetches.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn get_or_fetch_rejects_hash_mismatch_on_miss() {
    let (_dir, cache) = temp_cache();
    let good_data = b"correct fetched data";
    let bad_data = b"wrong fetched data";
    let key = CacheKey::Shard(compute_data_hash(good_data));

    let err = cache
        .get_or_fetch(&key, || async { Ok(Bytes::from_static(bad_data)) })
        .await
        .unwrap_err();

    assert!(matches!(err, CacheError::HashMismatch { .. }));
    assert!(!cache.contains(&key).await);
}

#[tokio::test]
async fn put_rejects_hash_mismatch_for_hash_verified_entries() {
    let (_dir, cache) = temp_cache();
    let key = CacheKey::Shard(compute_data_hash(b"expected shard bytes"));

    let err = cache.put(&key, b"different shard bytes").await.unwrap_err();

    assert!(matches!(err, CacheError::HashMismatch { .. }));
    assert!(!cache.contains(&key).await);
}

#[tokio::test]
async fn hash_mismatch_evicts_and_refetches() {
    let (_dir, cache) = temp_cache();
    let good_data = b"correct bytes";
    let hash = compute_data_hash(good_data);
    let key = CacheKey::Chunk(hash);

    // Write wrong data directly to the cache path.
    cache
        .put_unchecked_for_test(&key, b"corrupted")
        .await
        .unwrap();

    // get_or_fetch should detect mismatch, evict, and refetch.
    let result = cache
        .get_or_fetch(&key, || async { Ok(Bytes::from_static(good_data)) })
        .await
        .unwrap();
    assert_eq!(&result[..], good_data);
}

#[tokio::test]
async fn copied_xorb_cannot_exceed_its_reserved_bytes() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"source is longer than its advertised size");
    let source = dir.path().join("source.xorb");
    tokio::fs::write(&source, &data).await.unwrap();
    let result = cache.put_xorb_file(&hash, &source, 8).await;
    assert!(matches!(result, Err(CacheError::CorruptObject { .. })));
    let destination = cache.hash_path(&CacheKey::Xorb(hash));
    assert_eq!(
        std::fs::read_dir(destination.parent().unwrap())
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn manifest_etag_cache() {
    let (_dir, cache) = temp_cache();
    let data = b"manifest content";
    let key = CacheKey::Manifest {
        name: "pack-list".to_string(),
        etag: Some("etag-v1".to_string()),
    };

    cache.put(&key, data).await.unwrap();
    assert!(cache.contains(&key).await);

    // Same ETag → cache hit.
    let result = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(&result[..], data);

    // Different ETag → refetch.
    let key_v2 = CacheKey::Manifest {
        name: "pack-list".to_string(),
        etag: Some("etag-v2".to_string()),
    };
    let new_data = b"updated manifest";
    let result = cache
        .get_or_fetch(&key_v2, || async { Ok(Bytes::from_static(new_data)) })
        .await
        .unwrap();
    assert_eq!(&result[..], new_data);
    assert_eq!(cache.stats().await.unwrap().manifest_count, 1);
}

#[tokio::test]
async fn prune_evicts_oldest_chunks() {
    let (_dir, cache) = temp_cache();
    // Set a tiny limit so we can trigger eviction.
    let cache = LocalCache::with_limits(cache.root.clone(), 100, None);

    // Write several chunks totaling more than 100 bytes.
    let mut keys = Vec::new();
    for i in 0u8..5 {
        let data = vec![i; 50]; // 50 bytes each = 250 total
        let hash = compute_data_hash(&data);
        let key = CacheKey::Chunk(hash);
        cache.put(&key, &data).await.unwrap();
        keys.push(key);
        // Small sleep to ensure distinct mtimes.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Write-time maintenance keeps the product budget bounded; an
    // explicit prune is idempotent after quiescence.
    let _ = cache.prune().await.unwrap();
    let cache_stats = cache.stats().await.unwrap();
    assert!(cache_stats.chunk_bytes <= 100);
    assert!(!cache.contains(&keys[0]).await);
}

#[tokio::test]
async fn shard_lru_eviction() {
    let (_dir, cache) = temp_cache();
    let cache = LocalCache::with_limits(cache.root.clone(), None, Some(80));

    for i in 0u8..4 {
        let data = vec![i; 40]; // 40 bytes each = 160 total
        let hash = compute_data_hash(&data);
        let key = CacheKey::Shard(hash);
        cache.put(&key, &data).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let stats = cache.prune().await.unwrap();
    assert!(stats.shards_evicted > 0);
    assert!(stats.bytes_freed > 0);
}

#[tokio::test]
async fn xorb_lru_eviction() {
    let (_dir, cache) = temp_cache();

    for i in 0u8..4 {
        let data = vec![i; 40];
        let (hash, data) = test_xorb(&data);
        let key = CacheKey::Xorb(hash);
        cache.put(&key, data.as_ref()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let cache = LocalCache::with_limits(cache.root.clone(), 1, None);
    let stats = cache.prune().await.unwrap();
    assert!(stats.xorbs_evicted > 0);
    assert!(stats.bytes_freed > 0);

    let cache_stats = cache.stats().await.unwrap();
    assert!(cache_stats.xorb_bytes <= 1);
}

#[tokio::test]
async fn evict_bytes_removes_oldest_entries_until_target_is_met() {
    let (_dir, cache) = temp_cache();

    let chunk_data = vec![1; 30];
    let chunk_key = CacheKey::Chunk(compute_data_hash(&chunk_data));
    cache.put(&chunk_key, &chunk_data).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let shard_data = vec![2; 40];
    let shard_key = CacheKey::Shard(compute_data_hash(&shard_data));
    cache.put(&shard_key, &shard_data).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let (xorb_hash, xorb_data) = test_xorb(&[3; 50]);
    let xorb_key = CacheKey::Xorb(xorb_hash);
    cache.put(&xorb_key, xorb_data.as_ref()).await.unwrap();

    let target = u64::try_from(chunk_data.len() + shard_data.len() + 1).unwrap();
    let stats = cache.evict_bytes(target).await.unwrap();

    assert_eq!(stats.chunks_evicted, 1);
    assert_eq!(stats.shards_evicted, 1);
    assert_eq!(stats.xorbs_evicted, 1);
    assert_eq!(
        stats.bytes_freed,
        u64::try_from(chunk_data.len() + shard_data.len() + xorb_data.len()).unwrap()
    );
    assert!(!cache.contains(&chunk_key).await);
    assert!(!cache.contains(&shard_key).await);
    assert!(!cache.contains(&xorb_key).await);
}

#[tokio::test]
async fn chunk_and_xorb_lru_share_large_object_budget() {
    let (_dir, cache) = temp_cache();

    let chunk_data = vec![1u8; 80];
    let chunk_hash = compute_data_hash(&chunk_data);
    cache
        .put(&CacheKey::Chunk(chunk_hash), &chunk_data)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let (xorb_hash, xorb_data) = test_xorb(&[2u8; 80]);
    let max_bytes = xorb_data.len() as u64 + 1;
    cache
        .put(&CacheKey::Xorb(xorb_hash), xorb_data.as_ref())
        .await
        .unwrap();

    let cache = LocalCache::with_limits(cache.root.clone(), max_bytes, None);
    let stats = cache.prune().await.unwrap();
    assert_eq!(stats.chunks_evicted, 1);
    assert_eq!(stats.xorbs_evicted, 0);

    let cache_stats = cache.stats().await.unwrap();
    assert!(cache_stats.chunk_bytes + cache_stats.xorb_bytes <= max_bytes);
}

#[tokio::test]
async fn verify_detects_corruption() {
    let (_dir, cache) = temp_cache();
    let data = b"valid data";
    let hash = compute_data_hash(data);
    let key = CacheKey::Chunk(hash);
    cache.put(&key, data).await.unwrap();

    // Corrupt the file in place.
    let path = cache.hash_path(&key);
    tokio::fs::write(&path, b"bad").await.unwrap();

    let report = cache.verify().await.unwrap();
    assert_eq!(report.total, 1);
    assert_eq!(report.corrupt, 1);
    assert_eq!(report.valid, 0);

    // Corrupt file should have been removed.
    assert!(!path.exists());
}

#[tokio::test]
async fn verify_accepts_valid_xorb_identity() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"valid cached xorb");
    let key = CacheKey::Xorb(hash);
    cache.put(&key, data.as_ref()).await.unwrap();

    let report = cache.verify().await.unwrap();

    assert_eq!(report.total, 1);
    assert_eq!(report.valid, 1);
    assert_eq!(report.corrupt, 0);
}

#[tokio::test]
async fn verify_evicts_corrupt_xorb_payload() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"corrupt cached xorb");
    let key = CacheKey::Xorb(hash);
    cache.put(&key, data.as_ref()).await.unwrap();

    let path = cache.hash_path(&key);
    let mut corrupt = data.to_vec();
    corrupt[0] ^= 0xFF;
    tokio::fs::write(&path, corrupt).await.unwrap();

    let report = cache.verify().await.unwrap();

    assert_eq!(report.total, 1);
    assert_eq!(report.valid, 0);
    assert_eq!(report.corrupt, 1);
    assert!(!path.exists());
}

#[tokio::test]
async fn clean_removes_payloads_but_preserves_other_owners() {
    let (_dir, cache) = temp_cache();
    let data = b"some data";
    let hash = compute_data_hash(data);
    let (xorb_hash, xorb_data) = test_xorb(data);
    cache.put(&CacheKey::Chunk(hash), data).await.unwrap();
    cache
        .put(&CacheKey::Xorb(xorb_hash), xorb_data.as_ref())
        .await
        .unwrap();
    cache
        .put(
            &CacheKey::Stage(crab_types::workflow::StageHash([3u8; 32])),
            data,
        )
        .await
        .unwrap();
    cache
        .put(
            &CacheKey::Manifest {
                name: "test".to_string(),
                etag: None,
            },
            data,
        )
        .await
        .unwrap();
    let repo_index = cache.root().join("repos/test/chunk-index.sqlite");
    tokio::fs::create_dir_all(repo_index.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&repo_index, b"sqlite").await.unwrap();
    tokio::fs::write(cache.root().join("bloom.bin"), b"bloom")
        .await
        .unwrap();

    let report = crate::clean_cache(
        cache.root(),
        false,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.files_removed, 4);

    let stats = cache.stats().await.unwrap();
    assert_eq!(stats.chunk_bytes, 0);
    assert_eq!(stats.xorb_bytes, 0);
    assert_eq!(stats.stage_bytes, 0);
    assert_eq!(stats.manifest_count, 0);
    assert_eq!(tokio::fs::read(repo_index).await.unwrap(), b"sqlite");
    assert_eq!(
        tokio::fs::read(cache.root().join("bloom.bin"))
            .await
            .unwrap(),
        b"bloom"
    );
}

#[tokio::test]
async fn stats_counts_correctly() {
    let (_dir, cache) = temp_cache();

    for i in 0u8..3 {
        let data = vec![i; 100];
        let hash = compute_data_hash(&data);
        cache.put(&CacheKey::Chunk(hash), &data).await.unwrap();
    }
    for i in 10u8..12 {
        let data = vec![i; 200];
        let hash = compute_data_hash(&data);
        cache.put(&CacheKey::Shard(hash), &data).await.unwrap();
    }
    for i in 20u8..22 {
        let data = vec![i; 150];
        let (hash, xorb_data) = test_xorb(&data);
        cache
            .put(&CacheKey::Xorb(hash), xorb_data.as_ref())
            .await
            .unwrap();
    }
    cache
        .put(
            &CacheKey::Stage(crab_types::workflow::StageHash([0xef; 32])),
            b"stage",
        )
        .await
        .unwrap();
    cache
        .put(
            &CacheKey::Manifest {
                name: "m1".to_string(),
                etag: None,
            },
            b"{}",
        )
        .await
        .unwrap();

    let stats = cache.stats().await.unwrap();
    assert_eq!(stats.chunk_count, 3);
    assert_eq!(stats.chunk_bytes, 300);
    assert_eq!(stats.shard_count, 2);
    assert_eq!(stats.shard_bytes, 400);
    assert_eq!(stats.xorb_count, 2);
    assert!(stats.xorb_bytes > 0);
    assert_eq!(stats.stage_count, 1);
    assert_eq!(stats.stage_bytes, 5);
    assert_eq!(stats.manifest_count, 1);
}

#[tokio::test]
async fn contains_returns_false_for_missing() {
    let (_dir, cache) = temp_cache();
    let hash = compute_data_hash(b"nonexistent");
    assert!(!cache.contains(&CacheKey::Chunk(hash)).await);
}

#[tokio::test]
async fn xorb_hash_path_uses_xorbs_directory() {
    let (_dir, cache) = temp_cache();
    let hash = compute_data_hash(b"xorb bytes");
    let hex = hash.hex();
    let key = CacheKey::Xorb(hash);

    let path = cache.hash_path(&key);
    let expected = cache.root().join("xorbs").join(&hex[..2]).join(&hex);
    assert_eq!(path, expected);
}

#[tokio::test]
async fn stage_hash_path_uses_stages_directory() {
    let (_dir, cache) = temp_cache();
    let stage_hash = crab_types::workflow::StageHash([0xab; 32]);
    let hex = stage_hash.as_hex();
    let key = CacheKey::Stage(stage_hash);

    let path = cache.hash_path(&key);
    let expected = cache.root().join("stages").join(&hex[..2]).join(&hex);
    assert_eq!(path, expected);
}

#[tokio::test]
async fn put_and_contains_stage_roundtrip() {
    let (_dir, cache) = temp_cache();
    let stage_hash = crab_types::workflow::StageHash([0xcd; 32]);
    let key = CacheKey::Stage(stage_hash);

    assert!(!cache.contains(&key).await);
    cache.put(&key, br#"{"schema_version":1}"#).await.unwrap();
    assert!(cache.contains(&key).await);
}

#[tokio::test]
async fn put_and_get_xorb_roundtrip() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"packed xorb payload");
    let key = CacheKey::Xorb(hash);

    assert!(!cache.contains(&key).await);
    cache.put(&key, data.as_ref()).await.unwrap();
    assert!(cache.contains(&key).await);
    assert!(cache.contains_verified(&key).await);

    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(fetched, data);
}

#[tokio::test]
async fn xorb_index_rejects_non_v1_schema_without_mutation() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"strict v1 xorb index");
    cache
        .record_remote_xorb_proof(
            &hash,
            blake3::hash(&data).as_bytes(),
            data.len() as u64,
            Some("origin-etag"),
            None,
        )
        .unwrap();
    let index_path = cache.xorb_index_path();
    let conn = Connection::open(&index_path).unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    drop(conn);

    assert!(open_xorb_index(&index_path).is_err());
    let conn = Connection::open(&index_path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let rows: i64 = conn
        .query_row("SELECT COUNT(1) FROM remote_xorb_proof", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(rows > 0);
}

#[tokio::test]
async fn every_xorb_writer_leaves_local_placements_unused_and_remote_proofs_reusable() {
    let (temp, cache) = temp_cache();
    let proof_hash = MerkleHash::from([0x42; 32]);
    let proof_digest = [0x24; 32];
    assert!(
        cache
            .record_remote_xorb_proof(&proof_hash, &proof_digest, 41, Some("origin-etag"), None,)
            .unwrap()
    );
    let conn = open_xorb_index(&cache.xorb_index_path()).unwrap();
    let placements = || {
        conn.query_row("SELECT COUNT(*) FROM xorb_index", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(placements(), 0);

    let (put_hash, put) = test_xorb(b"put");
    cache.put(&CacheKey::Xorb(put_hash), &put).await.unwrap();
    let (bytes_hash, bytes) = test_xorb(b"put bytes");
    cache
        .put_bytes(&CacheKey::Xorb(bytes_hash), bytes)
        .await
        .unwrap();
    let (fetch_hash, fetch) = test_xorb(b"fetch");
    cache
        .get_or_fetch(&CacheKey::Xorb(fetch_hash), || async { Ok(fetch) })
        .await
        .unwrap();
    let (file_hash, file) = test_xorb(b"file");
    let file_path = temp.path().join("file.xorb");
    std::fs::write(&file_path, &file).unwrap();
    cache
        .put_xorb_file(&file_hash, &file_path, file.len() as u64)
        .await
        .unwrap();
    let (verified_hash, verified) = test_xorb(b"preverified file");
    let verified_path = temp.path().join("verified.xorb");
    std::fs::write(&verified_path, &verified).unwrap();
    cache
        .put_preverified_xorb_file(
            &verified_hash,
            &verified_path,
            verified.len() as u64,
            *blake3::hash(&verified).as_bytes(),
        )
        .await
        .unwrap();
    let (read_hash, read) = test_xorb(b"read-through");
    cache.put_read_xorb(&read_hash, read).await.unwrap();

    assert_eq!(placements(), 0);
    assert!(
        cache
            .remote_xorb_proof_matches(&proof_hash, &proof_digest, 41, Some("origin-etag"), None,)
            .unwrap()
    );
}

#[tokio::test]
async fn concurrent_xorb_writers_without_placement_metadata_remain_present() {
    let (_temp, cache) = temp_cache();
    let xorbs = (0..4)
        .map(|index| test_xorb(format!("concurrent xorb {index}").as_bytes()))
        .collect::<Vec<_>>();
    let keys = xorbs
        .iter()
        .map(|(hash, _)| CacheKey::Xorb(*hash))
        .collect::<Vec<_>>();

    tokio::try_join!(
        cache.put_bytes(&keys[0], xorbs[0].1.clone()),
        cache.put_bytes(&keys[1], xorbs[1].1.clone()),
        cache.put_bytes(&keys[2], xorbs[2].1.clone()),
        cache.put_bytes(&keys[3], xorbs[3].1.clone()),
    )
    .unwrap();

    for (hash, _) in xorbs {
        assert!(cache.contains(&CacheKey::Xorb(hash)).await);
    }
}

#[cfg(unix)]
#[test]
fn xorb_index_rejects_database_links_without_changing_the_target() {
    use std::os::unix::fs::PermissionsExt as _;
    let (temp, cache) = temp_cache();
    let index = cache.xorb_index_path();
    crate::ensure_private_cache_directory(index.parent().unwrap()).unwrap();
    let target = temp.path().join("sentinel");
    std::fs::write(&target, b"not disposable").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&target, &index).unwrap();
    assert!(matches!(
        open_xorb_index(&index),
        Err(CacheError::UnsafeRoot { .. })
    ));
    assert_eq!(std::fs::read(&target).unwrap(), b"not disposable");
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn remote_xorb_proof_requires_matching_identity_token() {
    let (_dir, cache) = temp_cache();
    let hash = MerkleHash::from([0x42; 32]);
    let payload_digest = [0x24; 32];

    assert!(
        !cache
            .record_remote_xorb_proof(&hash, &payload_digest, 100, None, None)
            .unwrap()
    );
    assert!(
        !cache
            .remote_xorb_proof_matches(&hash, &payload_digest, 100, Some("etag-a"), None)
            .unwrap()
    );

    assert!(
        cache
            .record_remote_xorb_proof(&hash, &payload_digest, 100, Some("etag-a"), None,)
            .unwrap()
    );
    assert!(
        cache
            .remote_xorb_proof_matches(&hash, &payload_digest, 100, Some("etag-a"), None)
            .unwrap()
    );
    assert!(
        !cache
            .remote_xorb_proof_matches(&hash, &payload_digest, 101, Some("etag-a"), None)
            .unwrap()
    );
    assert!(
        !cache
            .remote_xorb_proof_matches(&hash, &payload_digest, 100, Some("etag-b"), None)
            .unwrap()
    );
    assert!(
        !cache
            .remote_xorb_proof_matches(&hash, &payload_digest, 100, None, None)
            .unwrap()
    );
}

#[test]
fn remote_xorb_proof_cache_tolerates_concurrent_open() {
    let (_dir, cache) = temp_cache();
    let cache = std::sync::Arc::new(cache);
    let handles = (0u8..64)
        .map(|seed| {
            let cache = std::sync::Arc::clone(&cache);
            std::thread::spawn(move || {
                let hash = MerkleHash::from([seed; 32]);
                let payload_digest = [seed.wrapping_add(1); 32];
                let e_tag = format!("etag-{seed}");
                for round in 0u64..8 {
                    let xorb_bytes = 1024 + round;
                    assert!(
                        cache
                            .record_remote_xorb_proof(
                                &hash,
                                &payload_digest,
                                xorb_bytes,
                                Some(e_tag.as_str()),
                                None
                            )
                            .unwrap()
                    );
                    assert!(
                        cache
                            .remote_xorb_proof_matches(
                                &hash,
                                &payload_digest,
                                xorb_bytes,
                                Some(e_tag.as_str()),
                                None
                            )
                            .unwrap()
                    );
                }
            })
        })
        .collect::<Vec<_>>();

    for handle in handles {
        handle.join().unwrap();
    }
}

#[tokio::test]
async fn remote_xorb_index_requires_matching_identity_token() {
    let (dir, cache) = temp_cache();
    let (_chunk_hashes, xorb_hash, data) =
        test_xorb_with_chunks(&[b"remote index one", b"remote index two"]);
    let path = dir.path().join("remote-index.xorb");
    tokio::fs::write(&path, &data).await.unwrap();
    let file = tokio::fs::File::open(&path).await.unwrap();
    let (chunks, actual_hash) = read_xorb_file_metadata(file, &path, data.len() as u64)
        .await
        .unwrap();
    assert_eq!(actual_hash, xorb_hash);
    let payload_digest = XorbParser::parse(data.clone()).unwrap().payload_digest();

    assert!(
        !cache
            .record_remote_xorb_index(
                &xorb_hash,
                &payload_digest,
                data.len() as u64,
                None,
                None,
                &chunks,
            )
            .unwrap()
    );
    assert!(
        cache
            .cached_remote_xorb_index(&xorb_hash, data.len() as u64, Some("etag-a"), None)
            .unwrap()
            .is_none()
    );

    assert!(
        cache
            .record_remote_xorb_index(
                &xorb_hash,
                &payload_digest,
                data.len() as u64,
                Some("etag-a"),
                None,
                &chunks,
            )
            .unwrap()
    );
    let cached = cache
        .cached_remote_xorb_index(&xorb_hash, data.len() as u64, Some("etag-a"), None)
        .unwrap()
        .unwrap();
    assert_eq!(cached.xorb_hash, xorb_hash);
    assert_eq!(cached.payload_digest, payload_digest);
    assert_eq!(cached.chunks, chunks);
    assert!(
        cache
            .cached_remote_xorb_index(&xorb_hash, data.len() as u64 + 1, Some("etag-a"), None)
            .unwrap()
            .is_none()
    );
    assert!(
        cache
            .cached_remote_xorb_index(&xorb_hash, data.len() as u64, Some("etag-b"), None)
            .unwrap()
            .is_none()
    );
    assert!(
        cache
            .cached_remote_xorb_index(&xorb_hash, data.len() as u64, None, None)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn put_bytes_and_get_xorb_roundtrip() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"bytes-backed xorb payload");
    let key = CacheKey::Xorb(hash);

    cache.put_bytes(&key, data.clone()).await.unwrap();
    assert!(cache.contains_verified(&key).await);

    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(fetched, data);
}

#[tokio::test]
async fn read_xorb_cache_does_not_initialize_proof_database() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"remote read-through xorb payload");
    cache.put_read_xorb(&hash, data.clone()).await.unwrap();

    let warm = cache
        .get_read_xorb_if_present(&hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(warm, data);
    assert!(!cache.xorb_index_path().exists());
}

#[tokio::test]
async fn read_through_xorb_defers_chunk_validation_to_reconstruction() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"deferred read-through chunk validation");
    let mut corrupt = data.to_vec();
    let footer_start = corrupt.len() - FOOTER_SIZE;
    let payload_len = u64::from_le_bytes(
        corrupt[footer_start + 4..footer_start + 12]
            .try_into()
            .unwrap(),
    ) as usize;
    corrupt[0] ^= 0xFF;
    let payload_digest = blake3::hash(&corrupt[..payload_len]);
    corrupt[footer_start + 12..footer_start + 44].copy_from_slice(payload_digest.as_bytes());
    let corrupt = Bytes::from(corrupt);

    cache.put_read_xorb(&hash, corrupt.clone()).await.unwrap();
    let fetched = cache
        .get_read_xorb_if_present(&hash)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(fetched, corrupt);
    assert!(
        XorbParser::parse(fetched)
            .unwrap()
            .verify_all_chunks()
            .is_err()
    );
}

#[tokio::test]
async fn put_xorb_file_and_get_roundtrip() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"file-backed xorb payload");
    let key = CacheKey::Xorb(hash);
    let source = dir.path().join("prepared.xorb");
    tokio::fs::write(&source, &data).await.unwrap();

    cache
        .put_xorb_file(&hash, &source, data.len() as u64)
        .await
        .unwrap();
    tokio::fs::remove_file(&source).await.unwrap();
    assert!(cache.contains_verified(&key).await);

    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(fetched, data);
}

#[tokio::test]
async fn put_preverified_xorb_file_and_get_roundtrip() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"preverified file-backed xorb payload");
    let key = CacheKey::Xorb(hash);
    let source = dir.path().join("preverified.xorb");
    tokio::fs::write(&source, &data).await.unwrap();
    let payload_hash = *blake3::hash(&data).as_bytes();

    cache
        .put_preverified_xorb_file(&hash, &source, data.len() as u64, payload_hash)
        .await
        .unwrap();
    tokio::fs::remove_file(&source).await.unwrap();
    assert!(cache.contains_verified(&key).await);

    let fetched = cache
        .get_or_fetch(&key, || async { panic!("should not fetch") })
        .await
        .unwrap();
    assert_eq!(fetched, data);
}

#[tokio::test]
async fn put_preverified_xorb_file_rejects_payload_digest_mismatch() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"preverified digest mismatch");
    let source = dir.path().join("preverified-mismatch.xorb");
    tokio::fs::write(&source, &data).await.unwrap();
    let wrong_payload_hash = [0x42u8; 32];

    let err = cache
        .put_preverified_xorb_file(&hash, &source, data.len() as u64, wrong_payload_hash)
        .await
        .unwrap_err();

    assert!(matches!(err, CacheError::CorruptObject { .. }));
    assert!(!cache.contains(&CacheKey::Xorb(hash)).await);
}

#[tokio::test]
async fn put_preverified_xorb_file_rejects_wrong_xorb_hash() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"preverified wrong xorb hash");
    let source = dir.path().join("preverified-wrong-hash.xorb");
    tokio::fs::write(&source, &data).await.unwrap();
    let payload_hash = *blake3::hash(&data).as_bytes();
    let wrong_hash = MerkleHash::from([0x77u8; 32]);
    assert_ne!(wrong_hash, hash);

    let err = cache
        .put_preverified_xorb_file(&wrong_hash, &source, data.len() as u64, payload_hash)
        .await
        .unwrap_err();

    assert!(matches!(err, CacheError::HashMismatch { .. }));
    assert!(!cache.contains(&CacheKey::Xorb(wrong_hash)).await);
}

#[tokio::test]
async fn put_xorb_file_rejects_corrupt_payload() {
    let (dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"corrupt file-backed xorb payload");
    let source = dir.path().join("corrupt-prepared.xorb");
    let mut corrupt = data.to_vec();
    corrupt[0] ^= 0xFF;
    tokio::fs::write(&source, corrupt).await.unwrap();

    let err = cache
        .put_xorb_file(&hash, &source, data.len() as u64)
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        CacheError::CorruptObject { .. } | CacheError::HashMismatch { .. } | CacheError::Xet { .. }
    ));
    assert!(!cache.contains(&CacheKey::Xorb(hash)).await);
}

#[tokio::test]
async fn contains_verified_evicts_corrupt_xorb_payload() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"packed xorb payload");
    let key = CacheKey::Xorb(hash);
    cache.put(&key, data.as_ref()).await.unwrap();

    let path = cache.hash_path(&key);
    let mut corrupt = data.to_vec();
    corrupt[0] ^= 0xFF;
    tokio::fs::write(&path, corrupt).await.unwrap();

    assert!(cache.contains(&key).await);
    assert!(!cache.contains_verified(&key).await);
    assert!(!cache.contains(&key).await);
}

#[tokio::test]
async fn put_rejects_invalid_xorb_body() {
    let (_dir, cache) = temp_cache();
    let key = CacheKey::Xorb(MerkleHash::from([0x42u8; 32]));

    let err = cache.put(&key, b"not a serialized xorb").await.unwrap_err();

    assert!(matches!(err, CacheError::CorruptObject { .. }));
    assert!(!cache.contains(&key).await);
}

#[tokio::test]
async fn put_rejects_corrupt_xorb_payload() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"valid xorb payload");
    let key = CacheKey::Xorb(hash);
    let mut corrupt = data.to_vec();
    corrupt[0] ^= 0xFF;

    let err = cache.put(&key, &corrupt).await.unwrap_err();

    assert!(matches!(
        err,
        CacheError::CorruptObject { .. } | CacheError::Xet { .. }
    ));
    assert!(!cache.contains(&key).await);
}

#[tokio::test]
async fn corrupt_cached_xorb_evicts_and_refetches() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"fresh xorb payload");
    let key = CacheKey::Xorb(hash);
    cache
        .put_unchecked_for_test(&key, b"corrupt xorb")
        .await
        .unwrap();

    let fetched = cache
        .get_or_fetch(&key, || {
            let data = data.clone();
            async move { Ok(data) }
        })
        .await
        .unwrap();

    assert_eq!(fetched, data);
}

#[tokio::test]
async fn get_xorb_range_if_present_reads_requested_bytes() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"packed xorb payload");
    let key = CacheKey::Xorb(hash);
    cache.put(&key, data.as_ref()).await.unwrap();

    let fetched = cache.get_xorb_range_if_present(&hash, 7..11).await.unwrap();
    assert_eq!(fetched.as_ref(), &data[7..11]);
}

#[tokio::test]
async fn corrupt_cached_xorb_range_evicts_and_misses() {
    let (_dir, cache) = temp_cache();
    let (hash, data) = test_xorb(b"packed xorb payload");
    let key = CacheKey::Xorb(hash);
    cache.put(&key, data.as_ref()).await.unwrap();
    let path = cache.hash_path(&key);
    tokio::fs::write(&path, b"bad cached xorb bytes")
        .await
        .unwrap();

    assert!(cache.get_xorb_range_if_present(&hash, 0..3).await.is_none());
    assert!(!cache.contains(&key).await);
}

/// Xorb hashes are aggregated node hashes over the chunk summary,
/// not `compute_data_hash(xorb_bytes)`. The cache must not content-
/// hash xorbs on read, otherwise every warmed entry would evict
/// itself on the first lookup — defeating push-time cache warming.
#[tokio::test]
async fn xorb_cache_hit_does_not_verify_data_hash() {
    let (_dir, cache) = temp_cache();
    let (xorb_hash, bytes) = test_xorb(b"serialized xorb payload");
    assert_ne!(
        compute_data_hash(&bytes),
        xorb_hash,
        "test precondition: aggregated hash must differ from data hash",
    );

    let key = CacheKey::Xorb(xorb_hash);
    cache.put(&key, bytes.as_ref()).await.unwrap();

    // get_or_fetch should serve from disk WITHOUT calling the fetch
    // closure, even though compute_data_hash(bytes) != fake_aggregated_hash.
    let got = cache
        .get_or_fetch(&key, || async {
            panic!("should not fetch - cache should hit")
        })
        .await
        .unwrap();
    assert_eq!(got, bytes);

    // Second call also hits (exercises touch_mtime path).
    let got2 = cache
        .get_or_fetch(&key, || async {
            panic!("should not fetch - cache should hit")
        })
        .await
        .unwrap();
    assert_eq!(got2, bytes);
}
