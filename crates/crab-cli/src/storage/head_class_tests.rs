use super::*;
use object_store::ObjectStoreExt;

/// Stores built without an explicit identity default to `Local`,
/// which routes to the stub path and returns `Unknown`. This
/// mirrors the old behavior and keeps local filesystem / InMemory
/// tests deterministic regardless of which tier features are on.
#[tokio::test]
async fn local_identity_returns_unknown_class() {
    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem.clone());
    let path = Path::from("test/object");
    let data = bytes::Bytes::from_static(b"hello");
    mem.put(&path, data.into()).await.unwrap();

    let meta = head_with_class(&store, &path).await.unwrap();
    assert_eq!(meta.class, StorageClass::Unknown);
}

#[tokio::test]
async fn missing_object_returns_error() {
    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem);
    let path = Path::from("does/not/exist");

    let result = head_with_class(&store, &path).await;
    assert!(result.is_err());
}

/// When the store's identity reports S3 but `AWS_REGION` is unset,
/// the S3 path must degrade to `Unknown` rather than propagate a
/// configuration error. Class-aware GC needs to keep working
/// pessimistically when the region can't be resolved, not hard-fail.
#[cfg(feature = "tier-s3")]
#[tokio::test]
async fn s3_client_build_missing_region_falls_back_to_unknown() {
    use crate::git::url::Cloud;
    use crate::storage::store::BucketIdentity;

    // Clear both region vars. See SAFETY comment below for the
    // justification of `unsafe` on env mutation in tests.
    let prior_region = std::env::var_os("AWS_REGION");
    let prior_default = std::env::var_os("AWS_DEFAULT_REGION");
    // SAFETY: `remove_var` is unsafe because concurrent readers
    // elsewhere in the process could see a torn value. Tokio's
    // default test runtime is single-threaded and no other task
    // reads AWS_REGION during this test.
    unsafe {
        std::env::remove_var("AWS_REGION");
        std::env::remove_var("AWS_DEFAULT_REGION");
    }

    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem.clone()).with_bucket_identity(BucketIdentity::new(
        Cloud::S3,
        "test-bucket",
        "test-bucket",
    ));

    let result = head_with_class(&store, &Path::from("any/key")).await;
    assert!(result.is_ok(), "must fall back to Ok rather than error");
    assert_eq!(result.unwrap().class, StorageClass::Unknown);

    // SAFETY: restoring prior values is as safe as the initial
    // removal — same concurrency justification.
    unsafe {
        if let Some(v) = prior_region {
            std::env::set_var("AWS_REGION", v);
        }
        if let Some(v) = prior_default {
            std::env::set_var("AWS_DEFAULT_REGION", v);
        }
    }
}

/// Same fallback policy for GCS: without credentials the probe
/// should degrade to `Unknown`, not error. We exercise it by
/// clearing `GOOGLE_APPLICATION_CREDENTIALS` — the SDK's default
/// chain will then fail during client construction.
#[cfg(feature = "tier-gcs")]
#[tokio::test]
async fn gcs_client_build_missing_credentials_falls_back_to_unknown() {
    use crate::git::url::Cloud;
    use crate::storage::store::BucketIdentity;

    let prior = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS");
    // SAFETY: same justification as the S3 test above.
    unsafe {
        std::env::remove_var("GOOGLE_APPLICATION_CREDENTIALS");
    }

    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem.clone()).with_bucket_identity(BucketIdentity::new(
        Cloud::Gcs,
        "test-bucket",
        "test-bucket",
    ));

    let result = head_with_class(&store, &Path::from("any/key")).await;
    assert!(result.is_ok(), "must fall back to Ok rather than error");
    assert_eq!(result.unwrap().class, StorageClass::Unknown);

    // SAFETY: see comment above.
    unsafe {
        if let Some(v) = prior {
            std::env::set_var("GOOGLE_APPLICATION_CREDENTIALS", v);
        }
    }
}

/// Azure path: without `AZURE_STORAGE_ACCESS_KEY` the probe
/// should degrade to `Unknown`, matching S3's behavior.
#[cfg(feature = "tier-azure")]
#[tokio::test]
async fn azure_client_build_missing_key_falls_back_to_unknown() {
    use crate::git::url::Cloud;
    use crate::storage::store::BucketIdentity;

    let prior = std::env::var_os("AZURE_STORAGE_ACCESS_KEY");
    // SAFETY: same justification as the S3 test above.
    unsafe {
        std::env::remove_var("AZURE_STORAGE_ACCESS_KEY");
    }

    let mem = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = Store::new(mem.clone()).with_bucket_identity(BucketIdentity::new(
        Cloud::Azure,
        "testaccount",
        "test-container",
    ));

    let result = head_with_class(&store, &Path::from("any/blob")).await;
    assert!(result.is_ok(), "must fall back to Ok rather than error");
    assert_eq!(result.unwrap().class, StorageClass::Unknown);

    // SAFETY: see comment above.
    unsafe {
        if let Some(v) = prior {
            std::env::set_var("AZURE_STORAGE_ACCESS_KEY", v);
        }
    }
}
