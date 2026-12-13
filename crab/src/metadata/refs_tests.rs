use super::*;
use object_store::memory::InMemory;
use std::sync::Arc;

fn test_ref_store() -> ObjectStoreRefStore {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    ObjectStoreRefStore::new(store, "repo".to_string())
}

#[tokio::test]
async fn create_and_get_ref() {
    let rs = test_ref_store();
    rs.create("heads/main", "abc123").await.unwrap();

    let entry = rs
        .get("heads/main")
        .await
        .unwrap()
        .expect("ref should exist");
    assert_eq!(entry.name, "heads/main");
    assert_eq!(entry.sha, "abc123");
    assert!(entry.etag.is_some());
}

#[tokio::test]
async fn get_missing_ref_returns_none() {
    let rs = test_ref_store();
    assert!(rs.get("heads/nonexistent").await.unwrap().is_none());
}

#[tokio::test]
async fn create_duplicate_ref_fails() {
    let rs = test_ref_store();
    rs.create("heads/main", "abc123").await.unwrap();
    let err = rs.create("heads/main", "def456").await.unwrap_err();
    assert!(
        matches!(err, CrabError::RefAlreadyExists { .. }),
        "expected RefAlreadyExists, got {err:?}"
    );
}

#[tokio::test]
async fn update_ref_with_correct_sha() {
    let rs = test_ref_store();
    rs.create("heads/main", "abc123").await.unwrap();
    rs.update("heads/main", "abc123", "def456").await.unwrap();

    let entry = rs.get("heads/main").await.unwrap().unwrap();
    assert_eq!(entry.sha, "def456");
}

#[tokio::test]
async fn update_ref_with_wrong_sha_fails() {
    let rs = test_ref_store();
    rs.create("heads/main", "abc123").await.unwrap();
    let err = rs
        .update("heads/main", "wrong", "def456")
        .await
        .unwrap_err();
    assert!(
        matches!(err, CrabError::NonFastForward { .. }),
        "expected NonFastForward, got {err:?}"
    );
}

#[tokio::test]
async fn delete_ref() {
    let rs = test_ref_store();
    rs.create("heads/main", "abc123").await.unwrap();
    rs.delete("heads/main").await.unwrap();
    assert!(rs.get("heads/main").await.unwrap().is_none());
}

#[tokio::test]
async fn list_refs() {
    let rs = test_ref_store();
    rs.create("heads/main", "aaa").await.unwrap();
    rs.create("heads/dev", "bbb").await.unwrap();
    rs.create("tags/v1", "ccc").await.unwrap();

    let mut refs = rs.list().await.unwrap();
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(refs.len(), 3);
    assert_eq!(refs[0].name, "heads/dev");
    assert_eq!(refs[1].name, "heads/main");
    assert_eq!(refs[2].name, "tags/v1");
}
