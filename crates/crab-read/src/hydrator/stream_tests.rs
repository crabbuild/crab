use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crab_cache_store::XorbReadMode;
use crab_coordination::read_retention::{ReadRetentionLease, RetainedReadRoot};
use crab_coordination::read_retention_runtime::ReadRetentionSession;
use futures_util::StreamExt as _;

use super::*;
use crate::hydrator::tests::{reconstruction_fixture, reconstruction_fixture_with_origin};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_retention_drains_a_backpressured_range_and_denies_queued_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let (hydrator, pointer, _) =
        reconstruction_fixture(&directory.path().join("cache"), false).await;
    let session = ReadRetentionSession::default();
    let root = RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap();
    let lease = ReadRetentionLease::create(
        Arc::new(object_store::memory::InMemory::new()),
        "repo/v2/readers/owner/claim".into(),
        root,
    )
    .await
    .unwrap();
    let hydrator = hydrator.with_read_retention(session.capture().unwrap().retain(lease).unwrap());
    assert!(pointer.size > OUTPUT_CHUNK_BYTES as u64);
    let range = 0..pointer.size;
    let cancellation = CancellationToken::new();
    let (receive, work) = start_range(
        hydrator.clone(),
        pointer,
        range,
        None,
        cancellation.clone(),
        tokio::runtime::Handle::current(),
        XorbReadMode::SelectiveCdn,
    );
    let worker = tokio::spawn(work);
    wait_for_queued_bytes(&receive).await;
    let mut stream = stream_output(&hydrator, receive, cancellation);

    tokio::time::timeout(Duration::from_secs(5), session.shutdown())
        .await
        .expect("retention shutdown must drain without polling the stream")
        .unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Err(ReadError::Retention(_)))
    ));
    assert!(stream.next().await.is_none());
    worker.await.unwrap();
}

#[tokio::test]
async fn rejected_grant_denies_queued_range_bytes_and_verification_eof() {
    #[derive(Default)]
    struct ReadGrant(AtomicBool);

    #[async_trait::async_trait]
    impl crab_storage::ReadAuthorization for ReadGrant {
        async fn check(&self) -> crab_storage::Result<()> {
            if self.0.load(Ordering::SeqCst) {
                return Err(crab_storage::StorageError::Forbidden {
                    path: "closed test grant".into(),
                });
            }
            Ok(())
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let grant = Arc::new(ReadGrant::default());
    let origin = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([1; 32])
        .with_read_authorization(grant.clone(), "runtime-test")
        .unwrap();
    let (hydrator, pointer, _) =
        reconstruction_fixture_with_origin(&directory.path().join("cache"), false, origin).await;
    for read_before_denial in [false, true] {
        grant.0.store(false, Ordering::SeqCst);
        let cancellation = CancellationToken::new();
        let (receive, work) = start_range(
            hydrator.clone(),
            pointer.clone(),
            0..512,
            None,
            cancellation.clone(),
            tokio::runtime::Handle::current(),
            XorbReadMode::SelectiveCdn,
        );
        let worker = tokio::spawn(work);
        wait_for_queued_bytes(&receive).await;
        let mut stream = stream_output(&hydrator, receive, cancellation);
        if read_before_denial {
            assert_eq!(stream.next().await.unwrap().unwrap().len(), 512);
        }

        grant.0.store(true, Ordering::SeqCst);
        let error = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(
            error,
            ReadError::Storage(crab_storage::StorageError::ReadRejected { source })
                if matches!(
                    source.downcast_ref::<crab_storage::StorageError>(),
                    Some(crab_storage::StorageError::Forbidden { path }) if path == "closed test grant"
                )
        ));
        assert!(stream.next().await.is_none());
        worker.await.unwrap();
    }
}

async fn wait_for_queued_bytes(receive: &mpsc::Receiver<Result<Bytes>>) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while receive.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
