use super::*;
use crate::{CacheCatalog, CacheClient, CacheServiceAuth};
use futures_util::TryStreamExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

async fn response(body: Bytes, advertised: usize) -> CacheObjectStream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();
        let header =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {advertised}\r\nConnection: close\r\n\r\n");
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
    });
    let client = CacheClient::new(
        &format!("http://{address}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    let response = client
        .get_stream("repo/packs/pack-test.pack")
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
    response
}

fn reserved(cache: &LocalCache) -> u64 {
    CacheCatalog::read_only_stats(cache.catalog().root())
        .unwrap()
        .reservations_bytes
}

#[tokio::test]
async fn completed_stream_retains_budget_until_consumed_or_dropped() {
    let directory = tempfile::tempdir().unwrap();
    let expected = Bytes::from(vec![0x3d; READ_BYTES * 3 + 1]);
    // The catalog also occupies this root. Leave room for its files while
    // keeping the budget strictly below two complete response bodies.
    let cache = LocalCache::with_limits(
        directory.path().join("cache"),
        expected.len() as u64 * 2 - 1,
        None,
    );
    let mut completed = response(expected.clone(), expected.len())
        .await
        .complete(&cache)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reserved(&cache), expected.len() as u64);
    assert!(
        response(expected.clone(), expected.len())
            .await
            .complete(&cache)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!cache.root().join("responses/.streamed-object").exists());
    assert!(
        std::fs::read_dir(cache.root().join("responses"))
            .unwrap()
            .all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".tmp-")
            })
    );

    let mut actual = Vec::new();
    while let Some(chunk) = completed.next().await {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= READ_BYTES);
        actual.extend_from_slice(&chunk);
    }
    assert_eq!(actual, expected);
    assert_eq!(reserved(&cache), 0);

    let completed = response(expected.clone(), expected.len())
        .await
        .complete(&cache)
        .await
        .unwrap()
        .unwrap();
    drop(completed);
    assert_eq!(reserved(&cache), 0);
}

#[tokio::test]
async fn namespaces_share_anonymous_response_capacity_and_release_the_root_charge() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cache");
    let catalog = CacheCatalog::new(root.clone(), None);
    let expected = Bytes::from(vec![0x3d; READ_BYTES * 3 + 1]);
    catalog
        .set_retention_budget(Some(expected.len() as u64 * 2 - 1))
        .await
        .unwrap();
    let first = LocalCache::namespaced(catalog.clone(), &"a".repeat(64)).unwrap();
    let second = LocalCache::namespaced(catalog, &"b".repeat(64)).unwrap();
    let completed = response(expected.clone(), expected.len())
        .await
        .complete(&first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reserved(&second), expected.len() as u64);
    assert!(
        response(expected.clone(), expected.len())
            .await
            .complete(&second)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!first.root().join(".catalog.sqlite").exists());
    assert!(!second.root().join(".catalog.sqlite").exists());
    drop(completed);
    assert_eq!(reserved(&second), 0);
    let completed = response(expected.clone(), expected.len())
        .await
        .complete(&second)
        .await
        .unwrap()
        .unwrap();
    let actual = completed.try_collect::<Vec<_>>().await.unwrap().concat();
    assert_eq!(actual, expected);
    assert_eq!(reserved(&first), 0);
}

#[tokio::test]
async fn incomplete_response_releases_its_anonymous_file_and_reservation() {
    let directory = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(directory.path().join("cache"));
    let result = response(Bytes::from_static(b"incomplete"), 100)
        .await
        .complete(&cache)
        .await;
    assert!(result.is_err());
    assert_eq!(reserved(&cache), 0);
    assert!(std::fs::read_dir(cache.root()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".tmp-")
    }));
}

#[tokio::test]
async fn over_budget_response_bypasses_without_initializing_disk_state() {
    let directory = tempfile::tempdir().unwrap();
    let cache = LocalCache::with_limits(directory.path().join("cache"), 1, None);
    let result = response(Bytes::from_static(b"large"), 5)
        .await
        .complete(&cache)
        .await
        .unwrap();
    assert!(result.is_none());
    assert!(!cache.root().exists());
}

#[tokio::test]
async fn cancellation_during_body_releases_reserved_capacity() {
    use std::sync::Arc;
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let cache = Arc::new(LocalCache::new(directory.path().join("cache")));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial",
            )
            .await
            .unwrap();
        let _ = released.await;
    });
    let client = CacheClient::new(
        &format!("http://{address}"),
        &CacheServiceAuth::None,
        None,
        None,
        None,
    )
    .unwrap();
    let response = client
        .get_stream("repo/packs/pack-test.pack")
        .await
        .unwrap()
        .unwrap();
    let worker_cache = Arc::clone(&cache);
    let completion = tokio::spawn(async move { response.complete(&worker_cache).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !CacheCatalog::read_only_stats(cache.catalog().root())
            .is_ok_and(|stats| stats.reservations_bytes == 100)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    completion.abort();
    assert!(matches!(completion.await, Err(error) if error.is_cancelled()));
    let _ = release.send(());
    server.await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while reserved(&cache) != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(reserved(&cache), 0);
}
