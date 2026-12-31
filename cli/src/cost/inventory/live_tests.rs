use super::*;
use object_store::{ObjectStoreExt, PutPayload};

#[test]
fn insert_top_k_maintains_descending_order() {
    let mut top_k = Vec::new();
    let make_item = |size: u64| InventoryItem {
        key: format!("key-{size}"),
        size,
        storage_class: StorageClass::S3GlacierDeepArchive,
        last_modified: "2026-01-01T00:00:00Z".to_string(),
        etag: None,
        restore_status: None,
    };

    insert_top_k(&mut top_k, make_item(100), 3);
    insert_top_k(&mut top_k, make_item(300), 3);
    insert_top_k(&mut top_k, make_item(200), 3);
    insert_top_k(&mut top_k, make_item(50), 3);
    insert_top_k(&mut top_k, make_item(400), 3);

    assert_eq!(top_k.len(), 3);
    assert_eq!(top_k[0].size, 400);
    assert_eq!(top_k[1].size, 300);
    assert_eq!(top_k[2].size, 200);
}

#[test]
fn insert_top_k_zero_capacity() {
    let mut top_k = Vec::new();
    let item = InventoryItem {
        key: "key".to_string(),
        size: 100,
        storage_class: StorageClass::S3Standard,
        last_modified: "2026-01-01T00:00:00Z".to_string(),
        etag: None,
        restore_status: None,
    };
    insert_top_k(&mut top_k, item, 0);
    assert!(top_k.is_empty());
}

#[test]
fn infer_default_class_per_provider() {
    assert_eq!(infer_default_class(Provider::S3), StorageClass::S3Standard);
    assert_eq!(
        infer_default_class(Provider::Gcs),
        StorageClass::GcsStandard
    );
    assert_eq!(infer_default_class(Provider::Azure), StorageClass::AzureHot);
}

#[test]
fn sample_scaling_rounds_aggregate_values() {
    assert_eq!(scale_sample_value(25, 0.25).unwrap(), 100);
    assert_eq!(scale_sample_value(1, 0.3).unwrap(), 3);
}

#[test]
fn sample_scaling_rejects_counter_overflow() {
    assert!(scale_sample_value(u64::MAX, f64::MIN_POSITIVE).is_err());
}

#[tokio::test]
async fn live_walk_rejects_invalid_concurrency() {
    let store: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let result = walk_live(
        store,
        LiveWalkConfig {
            list_concurrency: 0,
            ..LiveWalkConfig::default()
        },
        &CancellationToken::new(),
    )
    .await;

    assert!(matches!(result, Err(CrabError::Configuration { .. })));
}

#[tokio::test]
async fn live_walk_includes_only_the_configured_repository_prefix() {
    let store = Arc::new(object_store::memory::InMemory::new());
    for (path, body) in [
        (".crab/xorbs/aa/shared", b"shared".as_slice()),
        ("org/repo/v2/root", b"root".as_slice()),
        ("org/repo/v2/refs/main", b"head".as_slice()),
        ("other/repo/v2/root", b"other".as_slice()),
    ] {
        store
            .put(
                &ObjectPath::from(path),
                PutPayload::from(bytes::Bytes::copy_from_slice(body)),
            )
            .await
            .unwrap();
    }

    let inventory = walk_live(
        store,
        LiveWalkConfig {
            repository_prefix: Some("org/repo".to_owned()),
            ..LiveWalkConfig::default()
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(inventory.total_objects, 3);
    assert_eq!(inventory.per_prefix["org/repo/"].objects, 2);
    assert_eq!(inventory.per_prefix[".crab/xorbs/"].objects, 1);
}

#[test]
fn walk_progress_rps_zero_at_start() {
    let progress = WalkProgress::new();
    // RPS should be 0 or very small at the start.
    assert!(progress.list_rps() < 1.0);
}

#[test]
fn walk_progress_eta_none_when_no_objects() {
    let progress = WalkProgress::new();
    assert!(progress.eta_secs(1000).is_none());
}

#[test]
fn chrono_now_rfc3339_format() {
    let ts = chrono_now_rfc3339();
    // Should match YYYY-MM-DDTHH:MM:SSZ pattern.
    assert!(ts.ends_with('Z'));
    assert_eq!(ts.len(), 20);
    assert_eq!(&ts[4..5], "-");
    assert_eq!(&ts[7..8], "-");
    assert_eq!(&ts[10..11], "T");
}
