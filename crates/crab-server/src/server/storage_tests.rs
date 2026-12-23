use super::*;
use crab_storage::Store;
use std::sync::Arc;

#[tokio::test]
async fn storage_preflight_leaves_no_live_probe_object() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
        store.clone(),
        "repositories",
    ));
    let admission = dataset_projections(&catalog, 1);

    probe_storage_contract(&catalog, &admission).await.unwrap();
    probe_storage_contract(&catalog, &admission).await.unwrap();

    let objects = store
        .list_prefix(&catalog.root().path(".crab/http-server/v1/auth/preflight"))
        .await
        .unwrap();
    assert!(objects.is_empty());
}

#[cfg(feature = "provider-cdn-qualification")]
#[tokio::test]
async fn read_layout_selects_exact_catalog_placement_and_keeps_control_on_origin() {
    use object_store::path::Path;

    let directory = tempfile::tempdir().unwrap();
    let prefix = "repositories/org/models";
    let hash = "a".repeat(64);
    let relative = format!("v2/history/aa/{hash}");
    let approval = crab_storage::cdn::write_publication_fixture(
        directory.path().join("receipt.json"),
        "gs://fixture-bucket",
        "gs://approved-export",
        prefix,
        "https://downloads.example.com",
        &relative,
        6,
    )
    .unwrap();
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([9; 32])
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            crab_storage::StorageProviderKind::Gcs,
            "fixture-bucket",
            "fixture-bucket",
        ))
        .with_native_cdn_origin(Some("gs://fixture-bucket".into()));
    let mut root = crate::storage_root::StorageRoot::memory(store, "repositories");
    root.cdn = Arc::new(
        toml::from_str(&format!(
            r#"
["repositories/org/models"]
origin = "gs://fixture-bucket"
export_origin = "gs://approved-export"
base_url = "https://downloads.example.com"
access = "public"
publication = {{ path = {path:?}, sha256 = {digest:?} }}
"#,
            path = approval.path,
            digest = approval.sha256,
        ))
        .unwrap(),
    );
    let key = |prefix: &str| Path::from(format!("{prefix}/{relative}"));
    let origin = root.repository_layout(prefix.into());
    let route = repository_read_layout(&root, &origin)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(route.global_prefix(), "repositories/.crab");
    assert!(origin.store().cdn_attempt(&key(prefix)).is_none());
    assert!(route.store().cdn_attempt(&key(prefix)).is_some());
    assert!(
        route
            .store()
            .cdn_attempt(&Path::from(format!("{prefix}/v2/root")))
            .is_none()
    );
    assert!(
        route
            .store()
            .cdn_attempt(&Path::from(format!("repositories/.crab/xorbs/aa/{hash}")))
            .is_none()
    );

    let sibling = "repositories/org/models-archive";
    let unrelated = repository_read_layout(&root, &root.repository_layout(sibling.into()))
        .await
        .unwrap();
    assert!(unrelated.is_none());
}
