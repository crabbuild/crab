use std::io::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use object_store::ObjectStoreExt;
use object_store::memory::InMemory;
use sha2::{Digest, Sha256};

use super::*;
use crab_storage::RetryPolicy;
use crab_storage::test_support::{CountingObjectStore, ObjectReadCounts};

fn test_store() -> LfsObjectStore {
    LfsObjectStore::new(test_base_store(), "repo")
}

#[tokio::test]
async fn missing_upload_file_retains_os_error_source() {
    use std::error::Error;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing-upload");
    let error = test_store().put_stream(&[0; 32], &path).await.unwrap_err();
    let original = error
        .source()
        .and_then(Error::source)
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .expect("original file open error");

    assert_eq!(original.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn upload_read_error_keeps_file_context_and_error_kind() {
    let original = std::io::Error::from_raw_os_error(13);
    let expected_kind = original.kind();
    let error = annotate_io_error(original, StdPath::new("upload.bin"));
    let LfsError::Io { source } = error else {
        panic!("expected I/O error")
    };

    assert!(source.kind() == expected_kind && source.to_string().contains("reading upload.bin"));
}

fn test_base_store() -> Store {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    Store::with_retry(inner, policy)
}

fn sha256_oid(data: &[u8]) -> [u8; 32] {
    let hash = Sha256::digest(data);
    let mut oid = [0u8; 32];
    oid.copy_from_slice(&hash);
    oid
}

#[test]
fn object_path_format() {
    let store = test_store();
    // OID where first two bytes are 0xab, 0xcd
    let mut oid = [0u8; 32];
    oid[0] = 0xab;
    oid[1] = 0xcd;
    let path = store.object_path(&oid);
    let path_str = path.to_string();
    let hex = hex_encode(&oid);
    assert!(path_str.starts_with("repo/lfs/objects/ab/cd/"));
    assert!(path_str.ends_with(&hex));
}

#[test]
fn object_path_for_prefix_matches_store_layout() {
    let store = test_store();
    let mut oid = [0u8; 32];
    oid[0] = 0xab;
    oid[1] = 0xcd;

    assert_eq!(
        LfsObjectStore::object_path_for_prefix("repo", &oid),
        store.object_path_for(&oid)
    );
}

#[test]
fn object_path_for_empty_prefix_has_no_leading_slash() {
    let mut oid = [0u8; 32];
    oid[0] = 0xab;
    oid[1] = 0xcd;

    assert_eq!(
        LfsObjectStore::object_path_for_prefix("", &oid).as_ref(),
        "lfs/objects/ab/cd/abcd000000000000000000000000000000000000000000000000000000000000"
    );
}

#[test]
fn upload_plan_covers_provider_object_limits_without_exceeding_part_limits() {
    let s3 = crab_storage::multipart::upload_limits(crab_storage::StorageProviderKind::S3);
    let threshold = (MIN_STREAM_PART_SIZE as u64) * s3.max_parts;
    let small = upload_plan(threshold, s3).unwrap();
    assert_eq!(small.part_size, MIN_STREAM_PART_SIZE);
    assert_eq!(small.max_pending_parts, MAX_IN_FLIGHT_PARTS);

    let larger = upload_plan(threshold + 1, s3).unwrap();
    assert_eq!(larger.part_size, MIN_STREAM_PART_SIZE * 2);
    assert_eq!(larger.max_pending_parts, MAX_IN_FLIGHT_PARTS / 2);

    for provider in [
        crab_storage::StorageProviderKind::S3,
        crab_storage::StorageProviderKind::Gcs,
        crab_storage::StorageProviderKind::Azure,
    ] {
        let limits = crab_storage::multipart::upload_limits(provider);
        let maximum = upload_plan(limits.max_object_size, limits).unwrap();
        assert!(maximum.part_size as u64 <= limits.max_part_size);
        assert!(limits.max_object_size.div_ceil(maximum.part_size as u64) <= limits.max_parts);
        assert_eq!(maximum.max_pending_parts, 0);
        assert_eq!(
            upload_plan(limits.max_object_size + 1, limits)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    let azure = crab_storage::multipart::upload_limits(crab_storage::StorageProviderKind::Azure);
    let azure_maximum = upload_plan(azure.max_object_size, azure).unwrap();
    assert!(azure_maximum.part_size as u64 <= 4_000 * 1024 * 1024);
}

#[tokio::test]
async fn older_unbound_receipts_cannot_certify_unhashed_head_metadata() {
    let store = test_base_store().with_target_identity([1; 32]);
    let oid = sha256_oid(b"hello");
    let path = LfsObjectStore::object_path_for_prefix("repo", &oid);
    store
        .put(&path, Bytes::from_static(b"wrong"))
        .await
        .unwrap();
    let meta = store.head(&path).await.unwrap();
    let lfs = LfsObjectStore::new(store.clone(), "repo");
    for verifier in ["crab-lfs/1", "crab-lfs/2"] {
        // v2.0.0-alpha.1 used this wire layout without transport identity.
        // Upgrade must rehash rather than trust a receipt bound only to tokens.
        let mut body = b"crab-lfs-receipt\0\x01".to_vec();
        body.extend_from_slice(&oid);
        body.extend_from_slice(&meta.size.to_be_bytes());
        append_receipt_field(&mut body, path.as_ref().as_bytes()).unwrap();
        append_receipt_option(&mut body, meta.e_tag.as_deref()).unwrap();
        append_receipt_option(&mut body, meta.version.as_deref()).unwrap();
        append_receipt_field(&mut body, verifier.as_bytes()).unwrap();
        store
            .put_overwrite(&receipt_path_at("repo", &oid), body.into())
            .await
            .unwrap();
        assert!(matches!(
            lfs.verify_size(&oid, 5).await,
            Err(LfsError::ObjectCorrupt { .. })
        ));
    }
}

#[test]
fn verification_receipt_round_trip_is_versioned_and_exact() {
    let oid = [0x42u8; 32];
    let receipt = VerificationReceipt {
        oid,
        target_identity: [1; 32],
        size: 17,
        object_path: "repo/lfs/objects/42/42/object".to_owned(),
        e_tag: Some("etag-value".to_owned()),
        version: Some("version-value".to_owned()),
        verifier: RECEIPT_VERIFIER.to_owned(),
    };

    let encoded = encode_receipt(&receipt).unwrap();
    assert_eq!(&encoded[..RECEIPT_MAGIC.len()], RECEIPT_MAGIC);
    assert_eq!(
        decode_receipt(&encoded).map(|receipt| receipt.target_identity),
        Some([1; 32])
    );

    let mut trailing = encoded;
    trailing.push(0);
    assert!(decode_receipt(&trailing).is_none());
}

#[tokio::test]
async fn put_get_roundtrip() {
    let store = test_store();
    let data = b"hello LFS world";
    let oid = sha256_oid(data);
    let bytes = Bytes::from_static(data);

    store.put(&oid, bytes.clone()).await.unwrap();
    let got = store.get(&oid).await.unwrap();
    assert_eq!(got, bytes);
}

#[tokio::test]
async fn put_rejects_mismatched_hash() {
    let store = test_store();
    let wrong_oid = [0xffu8; 32];
    let bytes = Bytes::from_static(b"content");

    let err = store
        .put(&wrong_oid, bytes)
        .await
        .expect_err("mismatched hash must be rejected");
    assert!(matches!(err, LfsError::ObjectCorrupt { .. }));
}

#[tokio::test]
async fn put_is_idempotent() {
    let store = test_store();
    let data = b"idempotent content";
    let oid = sha256_oid(data);
    let bytes = Bytes::from(data.to_vec());

    store.put(&oid, bytes.clone()).await.unwrap();
    store.put(&oid, bytes).await.unwrap();
}

#[tokio::test]
async fn put_conditionally_repairs_corrupt_existing_object() {
    let store = test_store();
    let data = Bytes::from_static(b"correct object");
    let oid = sha256_oid(&data);
    let path = store.object_path_for(&oid);
    store
        .store()
        .inner()
        .put(&path, Bytes::from_static(b"corrupt").into())
        .await
        .unwrap();

    store.put(&oid, data.clone()).await.unwrap();

    assert_eq!(store.verify(&oid).await.unwrap(), data);
}

#[tokio::test]
async fn get_missing_returns_lfs_object_missing() {
    let store = test_store();
    let oid = [0x42u8; 32];

    let err = store
        .get(&oid)
        .await
        .expect_err("missing object must error");
    assert!(matches!(err, LfsError::ObjectMissing { .. }));
}

#[tokio::test]
async fn get_uses_primary_fallback_after_selected_remote_miss() {
    let selected = test_base_store();
    let primary = test_base_store();
    let primary_lfs = LfsObjectStore::new(primary.clone(), "repo");
    let data = Bytes::from_static(b"primary fallback LFS object");
    let oid = sha256_oid(&data);
    primary_lfs.put(&oid, data.clone()).await.unwrap();

    let store = LfsObjectStore::new_with_primary_fallback(selected, "repo", primary, "repo");

    let got = store.get(&oid).await.unwrap();
    assert_eq!(got, data);
}

#[tokio::test]
async fn get_stream_uses_primary_fallback_after_selected_remote_corruption() {
    let selected = test_base_store();
    let primary = test_base_store();
    let primary_lfs = LfsObjectStore::new(primary.clone(), "repo");
    let data = Bytes::from_static(b"primary stream integrity fallback");
    let oid = sha256_oid(&data);
    primary_lfs.put(&oid, data.clone()).await.unwrap();

    let selected_lfs = LfsObjectStore::new(selected.clone(), "repo");
    let selected_path = selected_lfs.object_path_for(&oid);
    selected
        .inner()
        .put(&selected_path, Bytes::from(vec![b'x'; data.len()]).into())
        .await
        .unwrap();

    let store = LfsObjectStore::new_with_primary_fallback(selected, "repo", primary, "repo");
    let (_, range, mut stream) = store
        .get_stream(&oid, data.len() as u64, None)
        .await
        .unwrap();
    let mut got = Vec::new();
    while let Some(chunk) = stream.next().await {
        got.extend_from_slice(&chunk.unwrap());
    }

    assert_eq!(range, 0..data.len() as u64);
    assert_eq!(got, data);
}

#[tokio::test]
async fn exists_returns_false_for_missing() {
    let store = test_store();
    let oid = [0x42u8; 32];
    assert!(!store.exists(&oid).await.unwrap());
}

#[tokio::test]
async fn exists_returns_true_after_put() {
    let store = test_store();
    let data = b"exists check";
    let oid = sha256_oid(data);

    store.put(&oid, Bytes::from(data.to_vec())).await.unwrap();
    assert!(store.exists(&oid).await.unwrap());
}

#[tokio::test]
async fn verify_succeeds_for_valid_object() {
    let store = test_store();
    let data = b"verify me";
    let oid = sha256_oid(data);
    let bytes = Bytes::from(data.to_vec());

    store.put(&oid, bytes.clone()).await.unwrap();
    let got = store.verify(&oid).await.unwrap();
    assert_eq!(got, bytes);
}

#[tokio::test]
async fn verify_size_backfills_validator_receipt_for_external_object() {
    let raw_store = test_base_store().with_target_identity([1; 32]);
    let store = LfsObjectStore::new(raw_store.clone(), "repo");
    let data = Bytes::from_static(b"external object");
    let oid = sha256_oid(&data);
    let object_path = store.object_path_for(&oid);
    raw_store
        .inner()
        .put(&object_path, data.clone().into())
        .await
        .unwrap();

    store.verify_size(&oid, data.len() as u64).await.unwrap();

    let receipt_path = receipt_path_at("repo", &oid);
    assert!(raw_store.head(&receipt_path).await.is_ok());
}

fn assert_receipt_requests(store: &CountingObjectStore, heads: usize, gets: usize, puts: usize) {
    let expected = ObjectReadCounts {
        heads,
        full: gets,
        ranges: 0,
    };
    assert_eq!(
        (
            store.counts(),
            store.put_requests(),
            store.multipart_starts()
        ),
        (expected, puts, 0)
    );
}

#[tokio::test]
async fn warm_receipt_batch_reads_only_metadata_and_receipts() {
    let requests = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let store = Store::new(requests.clone()).with_target_identity([1; 32]);
    let lfs = LfsObjectStore::new(store, "repo");
    let mut oids = Vec::new();
    for byte in 0..100 {
        let data = Bytes::from(vec![byte; 1024]);
        let oid = sha256_oid(&data);
        lfs.put(&oid, data).await.unwrap();
        lfs.verify_size(&oid, 1024).await.unwrap();
        requests.block_body_reads_for(&lfs.object_path_for(&oid));
        oids.push(oid);
    }

    requests.reset();
    for oid in &oids {
        lfs.verify_size(oid, 1024).await.unwrap();
    }
    assert_receipt_requests(&requests, 100, 100, 0);
}

#[tokio::test]
async fn existing_uploads_reuse_receipts_without_writes() {
    let requests = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let store = Store::new(requests.clone()).with_target_identity([1; 32]);
    let lfs = LfsObjectStore::new(store, "repo");
    let data = Bytes::from_static(b"verified");
    let oid = sha256_oid(&data);
    lfs.put(&oid, data.clone()).await.unwrap();
    lfs.verify_size(&oid, 8).await.unwrap();

    requests.reset();
    lfs.put(&oid, data).await.unwrap();
    lfs.put_byte_stream_with_size(&oid, 8, futures_util::stream::empty())
        .await
        .unwrap();
    assert_receipt_requests(&requests, 2, 2, 0);
}

#[tokio::test]
async fn primary_fallback_refreshes_a_changed_validator_only_once() {
    let requests = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let primary = Store::new(requests.clone()).with_target_identity([1; 32]);
    let lfs = LfsObjectStore::new_with_primary_fallback(
        test_base_store(),
        "replica",
        primary.clone(),
        "primary",
    );
    let data = Bytes::from_static(b"verified");
    let oid = sha256_oid(&data);
    let path = LfsObjectStore::object_path_for_prefix("primary", &oid);
    primary.put(&path, data.clone()).await.unwrap();
    lfs.verify_size(&oid, 8).await.unwrap();
    primary.put_overwrite(&path, data).await.unwrap();

    requests.reset();
    lfs.verify_size(&oid, 8).await.unwrap();
    lfs.verify_size(&oid, 8).await.unwrap();
    assert_receipt_requests(&requests, 2, 3, 1);
}

#[tokio::test]
async fn download_to_file_streams_and_verifies_object() {
    let store = test_store();
    let data = b"stream this object to disk";
    let oid = sha256_oid(data);
    store.put(&oid, Bytes::from_static(data)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("nested").join("object");

    store
        .download_to_file(&oid, data.len() as u64, &destination)
        .await
        .unwrap();

    assert_eq!(std::fs::read(destination).unwrap(), data);
}

#[tokio::test]
async fn cdn_file_reads_verify_sha256_and_do_not_retry_a_denied_view() {
    use crab_storage::cdn::{CdnAccess, CdnRoute, CdnTransport};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let good = b"good";
    let oid = sha256_oid(good);
    for (response, body_at_origin, success) in [
        (
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/4\r\nContent-Length: 4\r\n\r\ngood",
            b"bad!",
            true,
        ),
        (
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/4\r\nContent-Length: 4\r\n\r\nbad!",
            good,
            true,
        ),
        (
            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n",
            good,
            false,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(stream.read_line(&mut request).await.unwrap() != 0);
            }
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let target = [4; 32];
        let selected = test_base_store()
            .with_target_identity(target)
            .with_cdn_route(CdnRoute::new(
                target,
                "repo".into(),
                None,
                CdnAccess::Public,
                transport,
                Duration::from_secs(10),
            ))
            .unwrap();
        let primary = test_base_store();
        let path = LfsObjectStore::object_path_for_prefix("repo", &oid);
        selected
            .inner()
            .put(&path, Bytes::from_static(body_at_origin).into())
            .await
            .unwrap();
        primary
            .inner()
            .put(&path, Bytes::from_static(good).into())
            .await
            .unwrap();
        let lfs = LfsObjectStore::new_with_primary_fallback(selected, "repo", primary, "repo");
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("object");
        let result = lfs.download_to_file(&oid, 4, &destination).await;
        if success {
            result.unwrap();
            assert_eq!(std::fs::read(destination).unwrap(), good);
        } else {
            let error = result.unwrap_err();
            assert!(matches!(
                crab_storage::store::cdn_read_rejection(&error),
                Some(StorageError::Forbidden { .. })
            ));
            assert!(!destination.exists());
        }
        server.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cdn_file_reads_stop_when_a_denied_range_cannot_renew_its_viewer() {
    use crab_storage::cdn::{CdnAccess, CdnCredential, CdnCredentials, CdnRoute, CdnTransport};
    use crab_storage::store::StorageReadKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[derive(Default)]
    struct Viewer(AtomicUsize);

    #[async_trait::async_trait]
    impl CdnCredentials for Viewer {
        async fn credential(
            &self,
            _: &Path,
            rejected: Option<u64>,
        ) -> crab_storage::Result<Option<CdnCredential>> {
            if let Some(generation) = rejected {
                assert_eq!(generation, 0);
                self.0.fetch_add(1, Ordering::Relaxed);
                return Err(StorageError::NetworkTransient {
                    source: object_store::Error::Generic {
                        store: "fixture issuer",
                        source: "issuer temporarily unavailable".into(),
                    },
                });
            }
            Ok(Some(CdnCredential::cookie(0, "viewer=fixture".into())))
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
    let server = tokio::spawn(async move {
        let mut ranges = Vec::new();
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(stream.read_line(&mut request).await.unwrap() != 0);
            }
            assert!(request.lines().any(|line| line == "cookie: viewer=fixture"));
            let range = request
                .lines()
                .find_map(|line| line.strip_prefix("range: bytes="))
                .unwrap();
            ranges.push((range.to_owned(), stream));
        }
        ranges.sort_by(|(left, _), (right, _)| left.cmp(right));
        for ((range, mut stream), (expected, status)) in ranges.into_iter().zip([
            ("0-8388607", "503 Service Unavailable"),
            ("8388608-8388608", "403 Forbidden"),
        ]) {
            assert_eq!(range, expected);
            stream
                .write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let target = [4; 32];
    let viewer = Arc::new(Viewer::default());
    let non_edge_reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&non_edge_reads);
    let selected = test_base_store()
        .with_target_identity(target)
        .with_read_request_observer(Arc::new(move |kind| {
            if kind != StorageReadKind::Range {
                observed.fetch_add(1, Ordering::Relaxed);
            }
        }))
        .with_cdn_route(CdnRoute::new(
            target,
            "repo".into(),
            None,
            CdnAccess::Private(viewer.clone()),
            transport,
            Duration::from_secs(10),
        ))
        .unwrap();
    let observed = Arc::clone(&non_edge_reads);
    let primary = test_base_store().with_read_request_observer(Arc::new(move |_| {
        observed.fetch_add(1, Ordering::Relaxed);
    }));
    let data = Bytes::from(vec![b'x'; 8 * 1024 * 1024 + 1]);
    let oid = sha256_oid(&data);
    let path = LfsObjectStore::object_path_for_prefix("repo", &oid);
    for store in [&selected, &primary] {
        store.inner().put(&path, data.clone().into()).await.unwrap();
    }
    let lfs = LfsObjectStore::new_with_primary_fallback(selected, "repo", primary, "repo");
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("object");
    let result = lfs
        .download_to_file(&oid, data.len() as u64, &destination)
        .await;
    tokio::time::timeout(Duration::from_secs(12), server)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        crab_storage::store::cdn_read_rejection(&result.unwrap_err()),
        Some(StorageError::NetworkTransient { .. })
    ));
    assert_eq!(viewer.0.load(Ordering::Relaxed), 1);
    assert_eq!(non_edge_reads.load(Ordering::Relaxed), 0);
    assert!(!destination.exists());
}

#[tokio::test]
async fn download_to_file_rejects_wrong_declared_size() {
    let store = test_store();
    let data = b"size matters";
    let oid = sha256_oid(data);
    store.put(&oid, Bytes::from_static(data)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();

    let error = store
        .download_to_file(&oid, data.len() as u64 + 1, &dir.path().join("object"))
        .await
        .unwrap_err();

    assert!(matches!(error, LfsError::ObjectCorrupt { .. }));
}

#[tokio::test]
async fn download_to_file_falls_back_after_replica_corruption() {
    let selected = test_base_store();
    let primary = test_base_store();
    let primary_lfs = LfsObjectStore::new(primary.clone(), "repo");
    let data = Bytes::from_static(b"primary streaming fallback");
    let oid = sha256_oid(&data);
    primary_lfs.put(&oid, data.clone()).await.unwrap();

    let selected_lfs = LfsObjectStore::new(selected.clone(), "repo");
    let selected_path = selected_lfs.object_path_for(&oid);
    selected
        .inner()
        .put(&selected_path, Bytes::from_static(b"corrupt").into())
        .await
        .unwrap();
    let store = LfsObjectStore::new_with_primary_fallback(selected, "repo", primary, "repo");
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("object");

    store
        .download_to_file(&oid, data.len() as u64, &destination)
        .await
        .unwrap();

    assert_eq!(std::fs::read(destination).unwrap(), data);
}

#[tokio::test]
async fn verify_missing_returns_lfs_object_missing() {
    let store = test_store();
    let oid = [0x42u8; 32];

    let err = store
        .verify(&oid)
        .await
        .expect_err("missing object must error");
    assert!(matches!(err, LfsError::ObjectMissing { .. }));
}

#[tokio::test]
async fn delete_removes_object() {
    let store = test_store();
    let data = b"delete me";
    let oid = sha256_oid(data);

    store.put(&oid, Bytes::from(data.to_vec())).await.unwrap();
    store.delete(&oid).await.unwrap();
    assert!(!store.exists(&oid).await.unwrap());
}

#[tokio::test]
async fn delete_missing_is_backend_dependent() {
    let store = test_store();
    let oid = [0x42u8; 32];

    // InMemory backend treats delete as idempotent — no error for
    // missing keys. Real backends (S3) may return NotFound which
    // gets mapped to LfsError::ObjectMissing.
    let result = store.delete(&oid).await;
    assert!(result.is_ok());
}

// ---- streaming upload (put_stream) ----

/// Build a file of the requested size whose contents are the
/// repeating byte `fill`. Returns the temp file handle so the
/// caller controls cleanup; the path is accessible via
/// `.path()` for as long as the handle is alive.
pub(super) fn temp_file_of_size(size: usize, fill: u8) -> (tempfile::NamedTempFile, [u8; 32]) {
    use std::io::Write as _;
    let mut tmp = tempfile::NamedTempFile::new().expect("create tempfile");
    // Write in 1 MiB chunks so we don't hold size bytes in memory
    // at once during test-fixture setup for big-file tests.
    const CHUNK: usize = 1024 * 1024;
    let buf = vec![fill; CHUNK.min(size)];
    let mut remaining = size;
    let mut hasher = Sha256::new();
    while remaining > 0 {
        let n = remaining.min(CHUNK);
        tmp.write_all(&buf[..n]).expect("write tempfile");
        hasher.update(&buf[..n]);
        remaining -= n;
    }
    tmp.flush().expect("flush tempfile");
    let mut oid = [0u8; 32];
    oid.copy_from_slice(&hasher.finalize());
    (tmp, oid)
}

#[tokio::test]
async fn put_stream_round_trip_small() {
    // Even though the streaming path is designed for large files,
    // it must also be correct for small files — transfer_agent
    // routes based on declared size, but put_stream itself should
    // never care.
    let store = test_store();
    let (tmp, oid) = temp_file_of_size(1024, 0x7a);

    store
        .put_stream(&oid, tmp.path())
        .await
        .expect("small put_stream succeeds");

    let got = store.get(&oid).await.expect("download");
    assert_eq!(got.len(), 1024);
    assert_eq!(Sha256::digest(&got).as_slice(), oid.as_slice());
}

#[tokio::test]
async fn put_stream_round_trip_multipart() {
    // Size > MIN_STREAM_PART_SIZE forces at least two parts, exercising
    // the in-flight-part concurrency path. Kept at ~18 MiB so the
    // test stays fast; the bound-checking logic doesn't care about
    // absolute size, only that multiple parts are emitted.
    let store = test_store();
    let size = MIN_STREAM_PART_SIZE * 2 + 128; // 3 parts: 8, 8, 128 B
    let (tmp, oid) = temp_file_of_size(size, 0x55);

    store
        .put_stream(&oid, tmp.path())
        .await
        .expect("multi-part put_stream succeeds");

    let got = store.get(&oid).await.expect("download");
    assert_eq!(got.len(), size);
    // Full hash verification on the round-trip — proves bytes survived
    // the split/assemble across multiple parts unchanged.
    assert_eq!(Sha256::digest(&got).as_slice(), oid.as_slice());
}

#[tokio::test]
async fn put_byte_stream_round_trip_across_source_and_upload_parts() {
    let store = test_store();
    let chunks = vec![
        Bytes::from(vec![0x11; MIN_STREAM_PART_SIZE - 1]),
        Bytes::from(vec![0x22; MIN_STREAM_PART_SIZE + 2]),
        Bytes::from_static(b"tail"),
    ];
    let expected = chunks.concat();
    let oid = sha256_oid(&expected);
    let source = futures_util::stream::iter(chunks.into_iter().map(Ok::<_, LfsError>));

    store
        .put_byte_stream_with_size(&oid, expected.len() as u64, source)
        .await
        .unwrap();

    assert_eq!(store.get(&oid).await.unwrap(), expected);
}

#[tokio::test]
async fn put_byte_stream_detects_corruption_and_aborts() {
    let store = test_store();
    let fake_oid = [0x11; 32];
    let source = futures_util::stream::iter([
        Ok::<_, LfsError>(Bytes::from(vec![0x33; MIN_STREAM_PART_SIZE])),
        Ok(Bytes::from_static(b"tail")),
    ]);

    let error = store
        .put_byte_stream_with_size(&fake_oid, (MIN_STREAM_PART_SIZE + 4) as u64, source)
        .await
        .unwrap_err();

    assert!(matches!(error, LfsError::ObjectCorrupt { .. }));
    assert!(!store.exists(&fake_oid).await.unwrap());
}

#[tokio::test]
async fn put_byte_stream_aborts_when_source_fails() {
    let store = test_store();
    let oid = [0x22; 32];
    let source = futures_util::stream::iter([
        Ok(Bytes::from(vec![0x33; MIN_STREAM_PART_SIZE])),
        Err(LfsError::Io {
            source: std::io::Error::other("source failed"),
        }),
    ]);

    let error = store
        .put_byte_stream_with_size(&oid, MIN_STREAM_PART_SIZE as u64, source)
        .await
        .unwrap_err();

    assert!(matches!(error, LfsError::Io { .. }));
    assert!(!store.exists(&oid).await.unwrap());
}

#[tokio::test]
async fn put_stream_detects_corruption_and_aborts() {
    // Lie about the OID: the file hashes to something else entirely.
    // The streaming upload should detect the mismatch AFTER parts
    // have been pushed but BEFORE CompleteMultipartUpload, aborting
    // the upload so no object lands on the remote.
    let store = test_store();
    let (tmp, _real_oid) = temp_file_of_size(MIN_STREAM_PART_SIZE + 1, 0x33);
    let fake_oid = [0x11u8; 32]; // won't match any real content

    let err = store
        .put_stream(&fake_oid, tmp.path())
        .await
        .expect_err("hash mismatch must error");
    assert!(
        matches!(err, LfsError::ObjectCorrupt { .. }),
        "expected ObjectCorrupt, got {err:?}"
    );

    // Critical: the object must NOT be visible on the remote. A
    // completed multipart would leave a live object whose hash
    // didn't match the declared OID — silently corrupting the LFS
    // store. The abort path prevents this.
    assert!(
        !store.exists(&fake_oid).await.unwrap(),
        "aborted multipart must not leave a live object"
    );
}

#[tokio::test]
async fn put_stream_is_idempotent_on_existing_object() {
    // put followed by put_stream on the same OID: verifying the existing
    // bytes must accept them without replacing the object.
    let store = test_store();
    let data = b"idempotent streaming";
    let oid = sha256_oid(data);

    // First, put via the small-object path.
    store
        .put(&oid, Bytes::from(data.to_vec()))
        .await
        .expect("initial put");

    // Now write the same bytes to a file and call put_stream. It
    // must succeed without issuing a multipart upload.
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, data).unwrap();
    tmp.flush().unwrap();

    store
        .put_stream(&oid, tmp.path())
        .await
        .expect("idempotent put_stream succeeds");

    // And the content is still what we originally wrote.
    let got = store.get(&oid).await.unwrap();
    assert_eq!(got.as_ref(), data);
}

#[tokio::test]
async fn put_stream_rejects_pointer_size_mismatch_on_existing_object() {
    let store = test_store();
    let data = b"size-bound existing object";
    let oid = sha256_oid(data);
    store.put(&oid, Bytes::from_static(data)).await.unwrap();
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, data).unwrap();
    tmp.flush().unwrap();

    let error = store
        .put_stream_with_size(&oid, Some(data.len() as u64 + 1), tmp.path())
        .await
        .unwrap_err();

    assert!(matches!(error, LfsError::ObjectCorrupt { .. }));
}

#[tokio::test]
async fn put_stream_conditionally_repairs_corrupt_existing_object() {
    let store = test_store();
    let data = b"correct streamed object";
    let oid = sha256_oid(data);
    let path = store.object_path_for(&oid);
    store
        .store()
        .inner()
        .put(&path, Bytes::from_static(b"corrupt").into())
        .await
        .unwrap();
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, data).unwrap();
    tmp.flush().unwrap();

    store.put_stream(&oid, tmp.path()).await.unwrap();

    assert_eq!(store.verify(&oid).await.unwrap().as_ref(), data);
}

#[tokio::test]
async fn put_stream_handles_zero_byte_file() {
    // Zero-byte files are a genuine LFS case: `touch empty.bin`
    // followed by `git add` tracks it through LFS. The streaming
    // path must not emit a zero-byte final part (S3 rejects that
    // in the middle of a multipart, and for the last part it's
    // legal but wasteful) and must still verify the hash.
    let store = test_store();
    let (tmp, oid) = temp_file_of_size(0, 0);

    store
        .put_stream(&oid, tmp.path())
        .await
        .expect("zero-byte streaming succeeds");

    assert!(store.exists(&oid).await.unwrap());
    let got = store.get(&oid).await.unwrap();
    assert_eq!(got.len(), 0);
}

#[tokio::test]
async fn put_stream_part_boundary_exact() {
    // Exactly one part's worth — exercises the "flush final part"
    // path without the "partial final part" code path.
    let store = test_store();
    let (tmp, oid) = temp_file_of_size(MIN_STREAM_PART_SIZE, 0x42);

    store
        .put_stream(&oid, tmp.path())
        .await
        .expect("single-part exact streaming succeeds");

    let got = store.get(&oid).await.unwrap();
    assert_eq!(got.len(), MIN_STREAM_PART_SIZE);
    assert_eq!(Sha256::digest(&got).as_slice(), oid.as_slice());
}

#[tokio::test]
async fn bounded_ranges_require_a_receipt_and_reject_replaced_objects() {
    let counter = Arc::new(CountingObjectStore::new(Arc::new(InMemory::new())));
    let lfs = LfsObjectStore::new(
        Store::new(counter.clone()).with_target_identity([3; 32]),
        "repo",
    );
    let bytes = Bytes::from_static(b"abcdefgh");
    let oid = sha256_oid(&bytes);
    lfs.put(&oid, bytes).await.unwrap();
    counter.reset();
    let unbound = LfsObjectStore::new(Store::new(counter.clone()), "repo");
    assert!(unbound.verified_ranges(&oid, 8).await.is_err());
    assert_eq!(counter.counts().body_requests(), 0);
    counter.reset();
    assert!(lfs.verified_ranges(&oid, 8).await.unwrap().is_none());
    assert_receipt_requests(&counter, 1, 1, 0);
    lfs.verify_size(&oid, 8).await.unwrap();
    counter.reset();
    let ranges = lfs.verified_ranges(&oid, 8).await.unwrap().unwrap();
    for (window, expected) in [(0..2, b"ab"), (6..8, b"gh")] {
        assert_eq!(ranges.read(window).await.unwrap().as_ref(), expected);
    }
    assert_eq!(
        counter.counts(),
        ObjectReadCounts {
            heads: 1,
            ranges: 2,
            full: 1
        }
    );
    assert!(ranges.read(4..9).await.is_err());
    lfs.store
        .put_overwrite(&lfs.object_path_for(&oid), Bytes::from_static(b"replaced"))
        .await
        .unwrap();
    assert!(ranges.read(0..2).await.is_err());
    assert!(lfs.verified_ranges(&oid, 8).await.unwrap().is_none());
}
