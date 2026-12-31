use super::*;
use crate::storage::store::BucketIdentity;
use crate::tier::StorageClass;
use object_store::ObjectStoreExt;

/// Warm class returns Ok immediately without needing an orchestrator.
#[tokio::test]
async fn warm_class_returns_ok() {
    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem.clone());
    let path = Path::from("test/warm-xorb");
    let data = bytes::Bytes::from_static(b"xorb-data");
    mem.put(&path, data.into()).await.unwrap();

    // head_with_class returns Unknown (warm) for in-memory store.
    let result = resolve_xorb_with_class_probe(&store, &path, None, true).await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap().class, StorageClass::Unknown);
}

/// Missing object returns an error.
#[tokio::test]
async fn missing_object_returns_error() {
    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem);
    let path = Path::from("does/not/exist");

    let result = resolve_xorb_with_class_probe(&store, &path, None, true).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn local_store_does_not_require_archive_backend() {
    let mut config = Config::default();
    config.tier.enabled = true;
    let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));

    let availability = build_restore_availability(&config, &store, "org/repo", true)
        .await
        .unwrap();

    assert!(availability.is_none());
}

#[tokio::test]
async fn no_restore_gate_does_not_initialize_provider_backend() {
    let mut config = Config::default();
    config.tier.enabled = true;
    let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
        .with_bucket_identity(BucketIdentity::new(
            crab_types::storage::StorageProviderKind::Gcs,
            "storage.example",
            "repo",
        ));

    let availability = build_restore_availability(&config, &store, "org/repo", false)
        .await
        .unwrap();

    assert!(availability.is_some());
}

// ── RestoreFlags tests ──────────────────────────────────────────

#[test]
fn no_restore_flag_overrides_config() {
    let flags = RestoreFlags {
        no_restore: true,
        restore: true, // --restore is set too, but --no-restore wins
        ..Default::default()
    };
    assert!(!flags.resolve_auto_restore(true));
}

#[test]
fn restore_flag_overrides_config_false() {
    let flags = RestoreFlags {
        restore: true,
        ..Default::default()
    };
    assert!(flags.resolve_auto_restore(false));
}

#[test]
fn neither_flag_uses_config() {
    let flags = RestoreFlags::default();
    assert!(flags.resolve_auto_restore(true));
    assert!(!flags.resolve_auto_restore(false));
}
