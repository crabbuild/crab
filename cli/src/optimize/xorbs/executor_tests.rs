use super::*;
use bytes::Bytes;
use object_store::ObjectStoreExt as _;
use object_store::memory::InMemory;
use std::sync::Arc;

#[test]
fn executor_config_defaults() {
    let config = ExecutorConfig::default();
    assert!(config.include_cold);
    assert_eq!(config.restore_tier, "standard");
    assert_eq!(config.output_class, "STANDARD");
    assert_eq!(config.budget_factor, 2);
}

#[test]
fn check_gc_not_running_passes_when_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    check_gc_not_running(dir.path()).unwrap();
}

#[test]
fn check_gc_not_running_fails_when_lock_exists() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gc.lock"), "locked").unwrap();
    let err = check_gc_not_running(dir.path()).unwrap_err();
    assert!(err.to_string().contains("E0333"));
}

#[test]
fn zstd_profile_uses_xet_lz4_scheme() {
    let mut profile = Profile::code();
    profile.compression = crate::core::config::CompressionConfig::Zstd { level: 3 };
    assert_eq!(
        resolve_compression(&profile).unwrap(),
        CompressionScheme::LZ4
    );
}

#[tokio::test]
async fn execute_cancellation_stops_before_first_page() {
    let dir = tempfile::tempdir().unwrap();
    let journal = OptimizeXorbsJournal::open(&dir.path().join("journal.db")).unwrap();
    journal.start_run("run", "{}").unwrap();
    journal.insert_source("run", "xorb-a").unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/cancelled".to_owned());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = execute(
        &journal,
        "run",
        &Profile::code(),
        &ExecutorConfig::default(),
        &cancel,
        &store,
        &router,
        None,
    )
    .await;
    assert!(matches!(result, Err(CrabError::Cancelled)));
    assert_eq!(journal.count_by_status("run").unwrap().pending, 1);
}

#[tokio::test]
async fn destination_upload_uses_scoped_global_layout() {
    use crab_xet::xorb::format::Chunk;

    let inner = Arc::new(InMemory::new());
    let store = Store::new(inner.clone())
        .with_bucket_identity(crab_types::storage::BucketIdentity::new(
            crab_types::storage::StorageProviderKind::S3,
            "bucket",
            "bucket",
        ))
        .with_storage_scope(crab_types::storage::StorageScope {
            repo_prefix: "scoped/repo".to_owned(),
            global_prefix: "scoped/repo/.crab".to_owned(),
            source_repo: "org/repo".to_owned(),
            scope_hash: "a".repeat(64),
        });
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let chunk = Chunk::new(Bytes::from_static(b"scoped xorb"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).unwrap();
    let destination = builder.finalize().unwrap().remove(0);
    let hash = destination.hash;

    upload_destination(
        &store,
        &router,
        destination,
        "STANDARD_IA",
        &mut HashMap::new(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(store.head(&router.xorb_path(&hash)).await.is_ok());
    assert_eq!(
        inner
            .get(&router.xorb_path(&hash))
            .await
            .unwrap()
            .attributes
            .get(&Attribute::StorageClass),
        Some(&"STANDARD_IA".to_owned().into())
    );
    assert!(matches!(
        store
            .head(&crab_storage::canonical_global_content_path(
                "xorbs",
                &hash.hex()
            ))
            .await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test]
async fn destination_upload_omits_storage_class_for_local_store() {
    use crab_xet::xorb::format::Chunk;

    let inner = Arc::new(InMemory::new());
    let store = Store::new(inner.clone());
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let mut builder = XorbBuilder::new();
    builder
        .push(&Chunk::new(Bytes::from_static(b"local xorb")), RunId(0))
        .unwrap();
    let destination = builder.finalize().unwrap().remove(0);
    let hash = destination.hash;

    upload_destination(
        &store,
        &router,
        destination,
        "STANDARD_IA",
        &mut HashMap::new(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(
        inner
            .get(&router.xorb_path(&hash))
            .await
            .unwrap()
            .attributes
            .is_empty()
    );
}
