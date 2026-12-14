use super::*;
use object_store::memory::InMemory;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn counted(retain: bool, bound: bool) -> (Store, Path, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    let mut store = Store::new(Arc::new(InMemory::new()));
    if bound {
        store = store.with_target_identity([3; 32]);
    }
    if retain {
        store = store.with_verified_read_cache(VerifiedReadCache::new(1 << 20));
    }
    let path = Path::from("repo/v2/capsules/aa/object");
    store
        .put(&path, Bytes::from_static(b"0123456789"))
        .await
        .unwrap();
    let store = store.with_read_request_observer(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    (store, path, reads)
}

async fn accept(bytes: Bytes) -> std::result::Result<Bytes, StorageError> {
    Ok(bytes)
}

#[tokio::test]
async fn verified_ranges_reach_the_origin_once() {
    let (store, path, reads) = counted(true, true).await;
    for _ in 0..2 {
        store
            .read_verified(&path, 10, Some(2..6), accept)
            .await
            .unwrap();
        store.read_retained(&path, 2..6, accept).await.unwrap();
    }
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn retained_bytes_failing_verification_fall_back_to_the_origin() {
    let (store, path, reads) = counted(true, true).await;
    // Simulate retained bytes that no longer match the origin.
    store
        .verify_and_retain(&path, 2..6, Bytes::from_static(b"XXXX"), &accept)
        .await
        .unwrap();
    let expect = |bytes: Bytes| async move {
        if bytes == "2345" {
            Ok(bytes)
        } else {
            Err(StorageError::Internal("unexpected bytes".to_owned()))
        }
    };
    for _ in 0..2 {
        store.read_retained(&path, 2..6, expect).await.unwrap();
    }
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn reads_reach_the_origin_without_retention() {
    let cases = [
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ];
    let mut origin_reads = Vec::new();
    for (retain, bound, strict) in cases {
        let (store, path, reads) = counted(retain, bound).await;
        let store = if strict {
            store.without_cdn_route()
        } else {
            store
        };
        for _ in 0..2 {
            store.read_retained(&path, 2..6, accept).await.unwrap();
        }
        origin_reads.push(reads.load(Ordering::Relaxed));
    }
    assert_eq!(origin_reads, [2, 2, 2]);
}

#[tokio::test]
async fn rejected_or_partial_bytes_are_not_retained() {
    let (store, path, _) = counted(true, true).await;
    let reject =
        |_: Bytes| async { Err::<Bytes, _>(StorageError::Internal("rejected".to_owned())) };
    let full = Bytes::from_static(b"2345");
    let partial = Bytes::from_static(b"23");
    assert!(
        store
            .verify_and_retain(&path, 2..6, full, &reject)
            .await
            .is_err()
    );
    store
        .verify_and_retain(&path, 2..6, partial, &accept)
        .await
        .unwrap();
    let retained = store.reuse_verified(&path, 2..6, &accept).await.unwrap();
    assert_eq!(retained, None);
}

fn key(path: &str, range: Range<u64>) -> Key {
    Key {
        transport: (1, [7; 32]),
        path: Path::from(path),
        unit: Unit::Range(range),
    }
}

#[test]
fn eviction_keeps_recently_used_entries_within_capacity() {
    let body = Bytes::from(vec![1; 1024]);
    let cache = VerifiedReadCache::new(3 * weight(&key("a", 0..1024), body.len(), None));
    cache.insert(key("a", 0..1024), &body, None);
    cache.insert(key("b", 0..1024), &body, None);
    cache.insert(key("c", 0..1024), &body, None);
    assert!(cache.get(&key("a", 0..1024)).is_some());
    cache.insert(key("d", 0..1024), &body, None);

    let retained = ["a", "b", "c", "d"].map(|path| cache.get(&key(path, 0..1024)).is_some());
    assert_eq!(retained, [true, false, true, true]);
}

#[test]
fn entries_bind_the_exact_range_and_transport() {
    let cache = VerifiedReadCache::new(1 << 20);
    cache.insert(key("a", 0..4), &Bytes::from_static(b"body"), None);
    let other_transport = Key {
        transport: (2, [7; 32]),
        ..key("a", 0..4)
    };
    let lookups =
        [key("a", 0..4), key("a", 0..3), other_transport].map(|key| cache.get(&key).is_some());
    assert_eq!(lookups, [true, false, false]);
}

#[test]
fn oversized_units_are_not_retained() {
    let cache = VerifiedReadCache::new(64);
    cache.insert(key("a", 0..128), &Bytes::from(vec![0; 128]), None);
    assert!(cache.get(&key("a", 0..128)).is_none());
}

#[tokio::test]
async fn retained_bodies_bind_the_receipt_and_do_not_alias_ranges_or_other_scopes() {
    let (store, path, reads) = counted(true, true).await;
    let (bytes, receipt) = store.get_with_etag(&path).await.unwrap();
    let matches = |size, token: &ETag| size == bytes.len() as u64 && token == &receipt;
    let verify = |data: &[u8]| Ok::<_, StorageError>(Bytes::copy_from_slice(data));
    store.read_retained(&path, 0..10, accept).await.unwrap();
    for scope in [[1; 32], [1; 32], [2; 32]] {
        let loaded = store
            .read_retained_body(&path, scope, matches, verify)
            .await
            .unwrap();
        assert_eq!(loaded, (bytes.clone(), receipt.clone()));
    }
    assert_eq!(reads.load(Ordering::Relaxed), 4);

    let strict = store.without_cdn_route();
    strict
        .read_retained_body(&path, [1; 32], matches, verify)
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 5);
}

#[tokio::test]
async fn retained_bodies_recheck_authority_before_reuse() {
    struct Denied;
    #[async_trait::async_trait]
    impl crate::ReadAuthorization for Denied {
        async fn check(&self) -> crate::Result<()> {
            Err(StorageError::Forbidden {
                path: "expired".into(),
            })
        }
    }
    let (store, path, reads) = counted(true, true).await;
    let matches = |size, token: &ETag| size == 10 && token.e_tag.is_some();
    let verify = |_: &[u8]| Ok::<_, StorageError>(());
    store
        .read_retained_body(&path, [1; 32], matches, verify)
        .await
        .unwrap();
    let denied = store
        .with_read_authorization(Arc::new(Denied), "repo")
        .unwrap();
    assert!(matches!(
        denied
            .read_retained_body(&path, [1; 32], matches, verify)
            .await,
        Err(StorageError::ReadRejected { .. })
    ));
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}
