use super::*;
use bytes::Bytes;
use object_store::ObjectStoreExt;
use object_store::memory::InMemory;
use object_store::path::Path;

#[test]
fn checksum_bytes_and_producer_starts_do_not_count_completion_twice() {
    let counters = Measurements::default();
    for (kind, value, duration) in [
        (
            MetricKind::CacheVerification,
            53,
            Some(std::time::Duration::from_micros(59)),
        ),
        (MetricKind::BlameProducer, 1, None),
        (
            MetricKind::BlameProducer,
            1,
            Some(std::time::Duration::from_micros(61)),
        ),
    ] {
        counters.record(MetricObservation {
            kind,
            value,
            duration,
            outcome: None,
            cache: None,
        });
    }
    let snapshot = counters.snapshot();
    assert_eq!(
        (snapshot.cache_verification, snapshot.blame_producers),
        ([53, 59], 1)
    );
}

#[test]
fn decoder_counts_ignore_unrelated_events() {
    let counters = Arc::new(Measurements::default());
    let subscriber = tracing_subscriber::registry().with(DecodeLayer(counters.clone()));
    tracing::subscriber::with_default(subscriber, || {
        tracing::debug!(target:"crab_metadata::index_decode", index_format="commit_graph", decoded_bytes=41_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="path_state", decoded_bytes=123_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="git_object_index", decoded_bytes=67_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="capsule_admission", decoded_bytes=29_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="capsule_visibility", decoded_bytes=31_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="checkpoint_visibility", decoded_bytes=37_u64);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="checkpoint_visibility_pages", decoded_bytes=43_u64);
        tracing::debug!(target:"crab_remote_git::blame_comparison", cache_hit=false);
        tracing::debug!(target:"crab_remote_git::blame_comparison", cache_hit=true);
        tracing::debug!(target:"crab_metadata::index_decode", index_format="pointer_catalog_pages", decoded_bytes=47_u64);
        tracing::debug!(target:"unrelated", index_format="path_state", decoded_bytes=999_u64);
    });
    let snapshot = counters.snapshot();
    assert_eq!(snapshot.comparison_work, [1, 1]);
    assert_eq!(
        (snapshot.decoded_blocks, snapshot.decoded_bytes),
        ([1, 1, 1, 1, 1, 1, 1, 1], [41, 123, 67, 29, 31, 37, 43, 47])
    );
}

#[tokio::test]
async fn observation_includes_reads_through_inner_store_and_missing_objects() {
    let counters = Arc::new(Measurements::default());
    let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(counters.clone());
    store
        .put(&Path::from("body"), Bytes::from_static(b"payload"))
        .await
        .unwrap();
    let before = counters.snapshot();
    // SlateDB uses inner(), bypassing canonical Store read callbacks.
    let body = store
        .inner()
        .get(&Path::from("body"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len(), 7);
    assert!(store.inner().get(&Path::from("missing")).await.is_err());
    let after = counters.snapshot();
    assert_eq!(
        after.requests[StorageOperation::Get.index()]
            - before.requests[StorageOperation::Get.index()],
        2
    );
    assert_eq!(after.read_bytes - before.read_bytes, 7);
    assert_eq!(after.outcomes[StorageOutcome::NotFound.index()], 1);
    assert_eq!(counters.active.load(Ordering::Relaxed), 0);
}
