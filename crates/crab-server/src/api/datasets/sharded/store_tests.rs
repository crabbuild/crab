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
