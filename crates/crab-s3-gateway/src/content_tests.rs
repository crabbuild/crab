use super::*;

#[test]
fn operation_limits_match_s3_general_purpose_buckets() {
    assert_eq!(
        (
            MAX_PUT_OBJECT_BYTES,
            MAX_MULTIPART_PART_BYTES,
            MAX_MULTIPART_OBJECT_BYTES,
        ),
        (
            5 * 1024 * 1024 * 1024,
            5 * 1024 * 1024 * 1024,
            50_000_000_000_000,
        )
    );
}

#[test]
fn completed_object_limit_respects_the_physical_backend() {
    assert_eq!(
        max_multipart_object_bytes(crab_storage::StorageProviderKind::S3),
        MAX_MULTIPART_OBJECT_BYTES
    );
    assert_eq!(
        max_multipart_object_bytes(crab_storage::StorageProviderKind::Azure),
        MAX_MULTIPART_OBJECT_BYTES
    );
    assert_eq!(
        max_multipart_object_bytes(crab_storage::StorageProviderKind::Gcs),
        5 * 1024_u64.pow(4)
    );
}

#[tokio::test]
async fn spool_writer_hashes_chunks_and_enforces_limit() {
    use sha1::Digest as _;

    let metrics = Metrics::new().unwrap();
    let mut writer = SpoolWriter::new(&metrics, None).await.unwrap();
    writer.write(b"streamed ", 16).await.unwrap();
    writer.write(b"content", 16).await.unwrap();
    let spool = writer.finish().await.unwrap();
    let expected_md5: [u8; 16] = <md5::Md5 as md5::Digest>::digest(b"streamed content").into();
    let expected_sha1: [u8; 20] = sha1::Sha1::digest(b"streamed content").into();
    let expected_sha256: [u8; 32] = sha2::Sha256::digest(b"streamed content").into();
    assert_eq!(
        (
            spool.size,
            spool.digests.md5,
            spool.digests.sha1,
            spool.digests.sha256,
        ),
        (16, expected_md5, expected_sha1, expected_sha256)
    );
}

#[test]
fn digester_hashes_without_creating_a_spool() {
    let mut digester = Digester::new();
    digester.write(b"streamed ", 16).unwrap();
    digester.write(b"content", 16).unwrap();
    let (size, digests) = digester.finish().unwrap();
    let expected_sha256: [u8; 32] =
        <sha2::Sha256 as sha2::Digest>::digest(b"streamed content").into();

    assert_eq!(size, 16);
    assert_eq!(digests.sha256, expected_sha256);
}

#[tokio::test]
async fn spool_writer_rejects_content_over_the_operation_limit() {
    let metrics = Metrics::new().unwrap();
    let mut writer = SpoolWriter::new(&metrics, None).await.unwrap();
    assert!(matches!(
        writer.write(b"too large", 8).await,
        Err(Error::TooLarge)
    ));
}

#[tokio::test]
async fn completed_and_abandoned_spools_remove_their_files() {
    let metrics = Metrics::new().unwrap();
    for (finish, size) in [(false, 16), (true, 16), (false, 16384), (true, 16384)] {
        let bytes = vec![b'x'; size];
        let mut writer = SpoolWriter::new(&metrics, Some(size as u64)).await.unwrap();
        let path = writer.path.to_path_buf();
        writer.write(&bytes, size as u64).await.unwrap();
        if finish {
            let spool = writer.finish().await.unwrap();
            assert_eq!(spool.bytes().await.unwrap(), bytes);
            drop(spool);
        } else {
            drop(writer);
        }
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn declared_body_reserves_capacity_before_polling_the_stream() {
    let metrics = Metrics::new().unwrap();
    let body = StreamingBlob::wrap(futures_util::stream::poll_fn(
        |_| -> std::task::Poll<Option<std::result::Result<Bytes, std::io::Error>>> {
            panic!("body must not be polled when its capacity reservation is rejected")
        },
    ));

    let result = spool_body(Some(body), Some(i64::MAX), u64::MAX, &metrics).await;

    assert!(matches!(
        result,
        Err(Error::Capacity(ScratchCapacityError::Exhausted))
    ));
}

#[tokio::test]
async fn idle_body_timeout_releases_the_spool() {
    let metrics = Metrics::new().unwrap();
    let body = StreamingBlob::wrap(futures_util::stream::pending::<
        std::result::Result<Bytes, std::io::Error>,
    >());

    let result = spool_body_with_timeout(
        Some(body),
        None,
        u64::MAX,
        &metrics,
        std::time::Duration::from_millis(1),
    )
    .await;

    assert!(matches!(result, Err(Error::BodyTimeout)));
    assert!(
        metrics
            .render(&crate::admission::Admission::new(
                8,
                tokio_util::sync::CancellationToken::new(),
                metrics.clone(),
            ))
            .contains("crab_s3_gateway_scratch_files{purpose=\"content_spool\"} 0")
    );
}

#[tokio::test]
async fn spool_metrics_follow_the_temporary_file_lifetime() {
    let metrics = Metrics::new().unwrap();
    let admission = crate::admission::Admission::new(
        8,
        tokio_util::sync::CancellationToken::new(),
        metrics.clone(),
    );
    let mut writer = SpoolWriter::new(&metrics, None).await.unwrap();
    writer.write(b"scratch", 16).await.unwrap();
    let spool = writer.finish().await.unwrap();

    let active = metrics.render(&admission);
    assert!(active.contains("crab_s3_gateway_scratch_files{purpose=\"content_spool\"} 1"));
    assert!(active.contains("crab_s3_gateway_scratch_bytes{purpose=\"content_spool\"} 7"));
    drop(spool);
    let released = metrics.render(&admission);
    assert!(released.contains("crab_s3_gateway_scratch_files{purpose=\"content_spool\"} 0"));
    assert!(released.contains("crab_s3_gateway_scratch_bytes{purpose=\"content_spool\"} 0"));
}
