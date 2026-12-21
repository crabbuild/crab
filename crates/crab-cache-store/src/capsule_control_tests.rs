use super::*;
use crab_storage::{
    ReadAuthorization, StorageError, StoreLayout,
    cdn::{
        CdnAccess, CdnConsumer, CdnCredential, CdnCredentials, CdnProfile, CdnRoute, CdnTransport,
    },
};
use object_store::{memory::InMemory, path::Path};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

struct Grant(AtomicBool);

#[async_trait::async_trait]
impl ReadAuthorization for Grant {
    async fn check(&self) -> crab_storage::Result<()> {
        if self.0.load(Ordering::Relaxed) {
            Ok(())
        } else {
            Err(StorageError::Forbidden {
                path: "view expired".into(),
            })
        }
    }
}

#[async_trait::async_trait]
impl CdnCredentials for Grant {
    async fn credential(
        &self,
        _: &Path,
        _: Option<u64>,
    ) -> crab_storage::Result<Option<CdnCredential>> {
        self.check().await?;
        Ok(Some(CdnCredential::cookie(1, "viewer=fixture".into())))
    }
}

#[tokio::test]
async fn capsule_control_reopens_verified_edge_bytes_and_rechecks_the_view() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let grant = Arc::new(Grant(AtomicBool::new(true)));
    let dir = tempfile::tempdir().unwrap();
    let create_store = || {
        let target = [9; 32];
        let origin = Store::new(Arc::new(InMemory::new()))
            .with_target_identity(target)
            .with_read_authorization(grant.clone(), "org/repo")
            .unwrap()
            .with_cdn_route(
                CdnRoute::new(
                    target,
                    "org/repo".into(),
                    None,
                    CdnAccess::Private(grant.clone()),
                    CdnTransport::loopback_fixture(address).unwrap(),
                    Duration::from_secs(6),
                )
                .for_consumer(CdnConsumer::Cli, CdnProfile::Direct),
            )
            .unwrap();
        super::super::CachingStore::new_with_local_cache(
            origin,
            super::super::CacheConfig::default(),
            Arc::new(LocalCache::new(dir.path().join("cache"))),
        )
        .unwrap()
        .cache_aware_storage()
    };
    let serve = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
        }
        assert!(
            request
                .to_ascii_lowercase()
                .contains("range: bytes=3-9\r\n")
        );
        stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-9/12\r\nContent-Length: 7\r\nConnection: close\r\n\r\ncontrol").await.unwrap();
    });
    let path = StoreLayout::with_global_prefix((), "org/repo".into(), ".crab".into())
        .capsule_path(&"a".repeat(64));
    let verify = |body: Bytes| async move {
        assert_eq!(&body[..], b"control");
        Ok::<_, StorageError>(body)
    };
    assert_eq!(
        create_store()
            .read_verified(&path, 12, Some(3..10), verify)
            .await
            .unwrap(),
        "control"
    );
    tokio::time::timeout(Duration::from_secs(3), serve)
        .await
        .unwrap()
        .unwrap();
    // A second reader opens the disk entry after the one-request edge closes.
    assert_eq!(
        create_store()
            .read_verified(&path, 12, Some(3..10), verify)
            .await
            .unwrap(),
        "control"
    );
    grant.0.store(false, Ordering::Relaxed);
    assert!(matches!(
        create_store()
            .read_verified(&path, 12, Some(3..10), verify)
            .await,
        Err(StorageError::ReadRejected { .. })
    ));
}

#[tokio::test]
async fn direct_history_reopens_verified_ranges_but_never_reuses_authority() {
    use std::sync::atomic::AtomicUsize;
    let dir = tempfile::tempdir().unwrap();
    let grant = Arc::new(Grant(AtomicBool::new(true)));
    let reads = Arc::new(AtomicUsize::new(0));
    let origin = Store::new(Arc::new(InMemory::new()));
    let path = StoreLayout::new(origin.clone(), "org/repo".into()).capsule_path(&"a".repeat(64));
    origin
        .put(&path, Bytes::from_static(b"editfooter"))
        .await
        .unwrap();
    let open = |target| {
        let count = reads.clone();
        let store = origin
            .clone()
            .with_target_identity([target; 32])
            .with_read_authorization(grant.clone(), "org/repo")
            .unwrap();
        let (store, history) = super::super::CachingStore::new_with_local_cache(
            store,
            super::super::CacheConfig::default(),
            Arc::new(LocalCache::new(dir.path().join("cache"))),
        )
        .unwrap()
        .fetch_session("org/repo");
        (
            store
                .with_read_request_observer(Arc::new(move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                }))
                .with_verified_read_cache(
                    crab_storage::VerifiedReadCache::new(1 << 20).with_local_capsules("org/repo"),
                ),
            history.unwrap(),
        )
    };
    let verify = |body: Bytes| async move { Ok::<_, StorageError>(body) };
    for target in [1, 1, 2] {
        let (store, history) = open(target);
        assert_eq!(
            store
                .read_verified(&path, 10, Some(4..10), verify)
                .await
                .unwrap(),
            "footer"
        );
        assert_eq!(
            store.read_retained(&path, 0..4, verify).await.unwrap(),
            "edit"
        );
        history.finish().await;
    }
    assert_eq!(reads.load(Ordering::Relaxed), 4);
    open(1)
        .0
        .without_cdn_route()
        .read_retained(&path, 0..4, verify)
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 5);
    grant.0.store(false, Ordering::Relaxed);
    assert!(matches!(
        open(1).0.read_retained(&path, 0..4, verify).await,
        Err(StorageError::ReadRejected { .. })
    ));
}

#[tokio::test]
async fn rejected_disk_range_is_repaired_from_origin() {
    let dir = tempfile::tempdir().unwrap();
    let origin = Store::new(Arc::new(InMemory::new())).with_target_identity([3; 32]);
    let path = StoreLayout::new(origin.clone(), "repo".into()).capsule_path(&"b".repeat(64));
    origin
        .put(&path, Bytes::from_static(b"good"))
        .await
        .unwrap();
    let open = || {
        let (store, history) = super::super::CachingStore::new_with_local_cache(
            origin.clone(),
            super::super::CacheConfig::default(),
            Arc::new(LocalCache::new(dir.path().join("cache"))),
        )
        .unwrap()
        .fetch_session("repo");
        (
            store.with_verified_read_cache(
                crab_storage::VerifiedReadCache::new(4096).with_local_capsules("repo"),
            ),
            history.unwrap(),
        )
    };
    let (store, history) = open();
    store
        .verify_and_retain(&path, 0..4, Bytes::from_static(b"fake"), &|_| async {
            Ok::<_, StorageError>(())
        })
        .await
        .unwrap();
    history.finish().await;
    let (store, _) = open();
    assert_eq!(
        store
            .reuse_verified(&path, 0..4, &|body| async { Ok::<_, StorageError>(body) })
            .await
            .unwrap(),
        Some(Bytes::from_static(b"fake"))
    );
    let verify = |body: Bytes| async move {
        if body != "good" {
            return Err(StorageError::Internal("wrong section hash".into()));
        }
        Ok(body)
    };
    let (store, history) = open();
    assert_eq!(
        store.read_retained(&path, 0..4, verify).await.unwrap(),
        "good"
    );
    history.finish().await;
    assert_eq!(
        open()
            .0
            .reuse_verified(&path, 0..4, &verify)
            .await
            .unwrap()
            .unwrap(),
        "good"
    );
}
