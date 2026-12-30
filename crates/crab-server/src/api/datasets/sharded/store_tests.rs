use super::*;

#[tokio::test]
async fn cancelled_fetch_releases_waiters_and_only_verified_success_is_shared() {
    let server = crate::tests::server::fixture_without_cells().await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let cache = &server.dataset_indexes.sharded;
    let key = || CacheKey::Lfs([7; 32], 8, 0..4);
    let mut cancelled = Box::pin(cache.load::<Error>(&repo, key(), std::future::pending()));
    assert!(futures_util::poll!(&mut cancelled).is_pending());
    let mut waiter = Box::pin(cache.load(&repo, key(), async { Err(Error::Invalid) }));
    assert!(futures_util::poll!(&mut waiter).is_pending());
    drop(cancelled);
    assert!(matches!(waiter.await, Err(Error::Invalid)));
    let expected = Bytes::from_static(b"test");
    let (first, second) = tokio::join!(
        biased;
        cache.load::<Error>(&repo, key(), async { tokio::task::yield_now().await; Ok(expected.clone()) }),
        cache.load(&repo, key(), async { Err(Error::Invalid) })
    );
    assert_eq!(first.unwrap(), expected);
    assert_eq!(second.unwrap(), expected);
}

#[tokio::test]
async fn a_bad_range_cannot_populate_the_verified_posting_cache() {
    let server = crate::tests::server::fixture_without_cells().await;
    let repo = server
        .repositories
        .get(&("team".into(), "repo".into()))
        .unwrap();
    let cache = &server.dataset_indexes.sharded;
    let file = publish(cache, &repo, Bytes::from_static(b"wrongright"), 10)
        .await
        .unwrap();
    let part = Artifact {
        digest: *blake3::hash(b"right").as_bytes(),
        bytes: 5,
    };
    assert!(matches!(
        cache.read_part(&repo, &server, &file, 0, &part).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        cache
            .read_part(&repo, &server, &file, 5, &part)
            .await
            .unwrap()
            .as_ref(),
        b"right"
    );
    cache.evict_memory().await;
    let path = cache.disk.lock().await[0].dir.path().join("block");
    tokio::fs::write(path, b"stale").await.unwrap();
    assert!(cache.posting(&repo, &part).await.is_none());
    assert!(cache.disk.lock().await.is_empty());
    assert!(matches!(
        cache
            .read_part(&repo, &server, &file, u64::MAX, &part)
            .await,
        Err(Error::Invalid)
    ));
}
