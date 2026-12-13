use std::sync::Arc;

use object_store::memory::InMemory;
use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TestManifest {
    generation: u64,
    entries: Vec<String>,
}

fn memory_store() -> Store {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    Store::new(inner)
}

#[tokio::test]
async fn cas_creates_new_json_object() {
    let store = memory_store();
    let result = cas_update::<TestManifest, _>(&store, "repo/shard-list", 5, |manifest| {
        manifest.generation += 1;
        manifest.entries.push("shard-aaa".to_owned());
    })
    .await
    .unwrap();

    assert_eq!(result.generation, 1);
    assert_eq!(result.entries, vec!["shard-aaa"]);
}

#[tokio::test]
async fn cas_updates_existing_json_object() {
    let store = memory_store();

    let _: TestManifest = cas_update::<TestManifest, _>(&store, "repo/shard-list", 5, |manifest| {
        manifest.generation += 1;
        manifest.entries.push("shard-aaa".to_owned());
    })
    .await
    .unwrap();

    let result = cas_update::<TestManifest, _>(&store, "repo/shard-list", 5, |manifest| {
        manifest.generation += 1;
        manifest.entries.push("shard-bbb".to_owned());
    })
    .await
    .unwrap();

    assert_eq!(result.generation, 2);
    assert_eq!(result.entries.len(), 2);
}

#[tokio::test]
async fn bounded_cas_rejects_oversized_existing_object() {
    let store = memory_store();
    let path = Path::from("repo/oversized-cas");
    store
        .put(&path, Bytes::from_static(b"0123456789"))
        .await
        .unwrap();

    let error = cas_update_bounded::<TestManifest, _>(&store, path.as_ref(), 3, 9, |_| {})
        .await
        .expect_err("bounded CAS must reject an oversized existing object");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn bounded_cas_rejects_oversized_serialized_update() {
    let store = memory_store();
    let path = "repo/oversized-cas-write";

    let error = cas_update_bounded::<TestManifest, _>(&store, path, 3, 8, |manifest| {
        manifest.entries.push("0123456789".to_owned())
    })
    .await
    .expect_err("bounded CAS must reject an oversized serialized update");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert!(matches!(
        store.get_with_etag(&Path::from(path)).await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn cas_jitter_bounded_by_cap() {
    for attempt in 0..20 {
        let delay = cas_jitter(attempt);
        assert!(
            delay <= CAS_BACKOFF_CAP,
            "attempt {attempt}: {delay:?} exceeds cap"
        );
    }
}
