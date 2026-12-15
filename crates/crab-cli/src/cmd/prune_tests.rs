use super::*;
use crate::cache::CacheKey;
use crab_xet::hash::compute_data_hash;

#[tokio::test]
async fn prune_missing_cache_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(dir.path().join("missing"));
    let args = PruneArgs {
        dry_run: true,
        verbose: false,
        mode: OutputMode::Text,
    };

    let summary = run_prune_with_cache(&cache, &args, None).await.unwrap();

    assert_eq!(summary.objects_pruned, 0);
    assert_eq!(summary.bytes_freed, 0);
    assert!(summary.dry_run);
}

#[tokio::test]
async fn prune_honors_cancellation_before_cache_resolution() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let args = PruneArgs {
        dry_run: true,
        verbose: false,
        mode: OutputMode::Text,
    };

    let error = run_prune_with_cancel(&args, None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(error, CrabError::Cancelled));
}

#[tokio::test]
async fn dry_run_reports_current_cache_without_deleting() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(dir.path().join("cache"));
    seed_chunks(&cache).await;
    seed_shards(&cache).await;
    // Model a budget reduction after valid writes; write-time admission
    // would already evict entries if seeded with the final small budget.
    let cache = LocalCache::with_limits(cache.root().to_path_buf(), 100, Some(50));
    let args = PruneArgs {
        dry_run: true,
        verbose: false,
        mode: OutputMode::Json,
    };

    let summary = run_prune_with_cache(&cache, &args, None).await.unwrap();
    let stats = cache.stats().await.unwrap();

    assert!(summary.objects_pruned > 0);
    assert!(summary.bytes_freed > 0);
    assert!(stats.chunk_bytes > 100);
    assert!(stats.shard_bytes > 50);
}

#[tokio::test]
async fn prune_evicts_current_cache_to_budget() {
    let dir = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(dir.path().join("cache"));
    seed_chunks(&cache).await;
    seed_shards(&cache).await;
    let cache = LocalCache::with_limits(cache.root().to_path_buf(), 100, Some(50));
    let args = PruneArgs {
        dry_run: false,
        verbose: false,
        mode: OutputMode::Json,
    };

    let summary = run_prune_with_cache(&cache, &args, None).await.unwrap();
    let stats = cache.stats().await.unwrap();

    assert!(summary.chunks_pruned > 0);
    assert!(summary.shards_pruned > 0);
    assert!(stats.chunk_bytes <= 100);
    assert!(stats.shard_bytes <= 50);
}

async fn seed_chunks(cache: &LocalCache) {
    for i in 0u8..5 {
        let data = vec![i; 50];
        let hash = compute_data_hash(&data);
        cache.put(&CacheKey::Chunk(hash), &data).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

async fn seed_shards(cache: &LocalCache) {
    for i in 10u8..14 {
        let data = vec![i; 40];
        let hash = compute_data_hash(&data);
        cache.put(&CacheKey::Shard(hash), &data).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}
