use super::*;

pub(crate) fn queue() -> (tempfile::TempDir, PrefetchQueue) {
    let directory = tempfile::tempdir().unwrap();
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let local = Arc::new(crate::cache::LocalCache::new(
        directory.path().join("cache"),
    ));
    let caching = crab_cache_store::CachingStore::new_with_local_cache(
        origin.clone(),
        crab_cache_store::CacheConfig::default(),
        local,
    )
    .unwrap();
    let layout = crab_read::ReadStoreLayout::new(origin, "prefetch-test".into());
    let hydrator = crab_read::ReadRuntimeBuilder::new(caching, layout, 2)
        .with_buffer_budget(1024 * 1024)
        .build()
        .unwrap();
    let queue = PrefetchQueue::new(hydrator, CancellationToken::new(), Handle::current());
    (directory, queue)
}

fn missing_pointer() -> Pointer {
    Pointer {
        file_hash: *blake3::hash(b"missing").as_bytes(),
        size: 7,
        shard_hint: None,
    }
}

#[tokio::test]
async fn submit_records_task_in_flight() {
    let (_directory, queue) = queue();
    queue.submit("a.bin".into(), missing_pointer()).await;
    let in_flight_or_ready = queue.in_flight_count().await;
    let polled = queue.poll_completed().await;
    assert!(
        in_flight_or_ready > 0 || !polled.is_empty(),
        "submit must register the pending or completed task"
    );
    queue.drain_for_shutdown().await;
}

#[tokio::test]
async fn wait_completed_reports_failed_path_before_empty_list() {
    let (_directory, queue) = queue();
    queue.submit("a.bin".into(), missing_pointer()).await;
    assert_eq!(queue.wait_completed().await, vec!["a.bin".to_owned()]);
    assert!(queue.take_result("a.bin").await.is_err());
    assert!(queue.wait_completed().await.is_empty());
    queue.drain_for_shutdown().await;
}

#[tokio::test]
async fn cancellation_remains_typed_after_completion_polling() {
    let (_directory, queue) = queue();
    queue.cancel_token().cancel();
    queue.submit("a.bin".into(), missing_pointer()).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while queue.poll_completed().await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled task finishes");
    assert!(matches!(
        queue.take_result("a.bin").await,
        Err(CrabError::Cancelled)
    ));
    queue.drain_for_shutdown().await;
}

#[tokio::test]
async fn take_result_unknown_path_returns_not_found() {
    let (_directory, queue) = queue();
    assert!(matches!(
        queue.take_result("never-submitted.bin").await,
        Err(CrabError::NotFound { .. })
    ));
    queue.drain_for_shutdown().await;
}

#[tokio::test]
async fn drain_for_shutdown_releases_tasks_and_completed_outputs() {
    let (_directory, queue) = queue();
    queue.submit("a.bin".into(), missing_pointer()).await;
    let temporary = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    let output_path = temporary.to_path_buf();
    queue.state.lock().await.results.insert(
        "completed.bin".into(),
        PrefetchedFile {
            path: temporary,
            size: 0,
        },
    );
    queue.drain_for_shutdown().await;
    assert_eq!(queue.in_flight_count().await, 0);
    assert!(queue.cancel_token().is_cancelled());
    assert!(!output_path.exists());
}
