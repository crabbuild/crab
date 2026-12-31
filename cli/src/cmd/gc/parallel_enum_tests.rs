use super::*;
use std::collections::HashMap;
use std::time::SystemTime;
use tokio_util::sync::CancellationToken;

/// Mock lister that returns a fixed set of objects per (dimension, prefix).
struct MockLister {
    objects: HashMap<(String, String), Vec<ObjectMeta>>,
}

impl MockLister {
    fn new() -> Self {
        Self {
            objects: HashMap::new(),
        }
    }

    fn add(&mut self, dimension: &str, prefix: &str, objects: Vec<ObjectMeta>) {
        self.objects
            .insert((dimension.to_string(), prefix.to_string()), objects);
    }
}

impl ObjectLister for MockLister {
    fn list_prefix(
        &self,
        dimension: &str,
        prefix: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<ObjectMeta>>> + Send + '_>>
    {
        let key = (dimension.to_string(), prefix.to_string());
        let result = self.objects.get(&key).cloned().unwrap_or_default();
        Box::pin(async move { Ok(result) })
    }
}

#[test]
fn hex_prefixes_generates_256_entries() {
    let prefixes = hex_prefixes();
    assert_eq!(prefixes.len(), 256);
    assert_eq!(prefixes[0], "00");
    assert_eq!(prefixes[255], "ff");
    assert_eq!(prefixes[0x0a], "0a");
    assert_eq!(prefixes[0xab], "ab");
}

#[tokio::test]
async fn enumerate_empty_store_returns_empty() {
    let lister = Arc::new(MockLister::new());
    let cancel = CancellationToken::new();

    let (objects, outcome) = enumerate_candidates(lister, 32, &cancel, false)
        .await
        .expect("should succeed");

    assert!(objects.is_empty());
    // 3 dimensions × 256 prefixes = 768 requests.
    assert_eq!(outcome.requests, 768);
    assert_eq!(outcome.parallelism, 32);
}

#[tokio::test]
async fn enumerate_returns_objects_from_lister() {
    let mut mock = MockLister::new();
    let t = SystemTime::now() - std::time::Duration::from_secs(3600);

    mock.add(
        "xorbs",
        "ab",
        vec![ObjectMeta {
            key: "xorbs/ab/obj1".to_string(),
            size: 100,
            last_modified: t,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }],
    );
    mock.add(
        "shards",
        "cd",
        vec![ObjectMeta {
            key: "shards/cd/shard1".to_string(),
            size: 200,
            last_modified: t,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }],
    );

    let lister = Arc::new(mock);
    let cancel = CancellationToken::new();

    let (objects, _outcome) = enumerate_candidates(lister, 8, &cancel, false)
        .await
        .expect("should succeed");

    assert_eq!(objects.len(), 2);
    let keys: std::collections::HashSet<&str> = objects.iter().map(|o| o.key.as_str()).collect();
    assert!(keys.contains("xorbs/ab/obj1"));
    assert!(keys.contains("shards/cd/shard1"));
}

#[tokio::test]
async fn enumerate_respects_cancellation() {
    let lister = Arc::new(MockLister::new());
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = enumerate_candidates(lister, 32, &cancel, false).await;
    assert!(
        matches!(result, Err(crate::core::error::CrabError::Cancelled)),
        "should return Cancelled"
    );
}

#[tokio::test]
async fn class_aware_false_leaves_fields_none() {
    let mut mock = MockLister::new();
    let t = SystemTime::now() - std::time::Duration::from_secs(7200);

    mock.add(
        "xorbs",
        "ab",
        vec![ObjectMeta {
            key: "xorbs/ab/obj1".to_string(),
            size: 100,
            last_modified: t,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }],
    );

    let lister = Arc::new(mock);
    let cancel = CancellationToken::new();

    let (objects, _) = enumerate_candidates(lister, 8, &cancel, false)
        .await
        .expect("should succeed");

    assert_eq!(objects.len(), 1);
    assert!(
        objects[0].storage_class.is_none(),
        "class_aware=false must leave storage_class as None"
    );
    assert!(
        objects[0].transitioned_at.is_none(),
        "class_aware=false must leave transitioned_at as None"
    );
}

#[tokio::test]
async fn class_aware_true_populates_fields() {
    let mut mock = MockLister::new();
    let t = SystemTime::now() - std::time::Duration::from_secs(7200);

    mock.add(
        "xorbs",
        "cd",
        vec![ObjectMeta {
            key: "xorbs/cd/obj2".to_string(),
            size: 500,
            last_modified: t,
            e_tag: None,
            version: None,
            storage_class: None,
            transitioned_at: None,
        }],
    );

    let lister = Arc::new(mock);
    let cancel = CancellationToken::new();

    let (objects, _) = enumerate_candidates(lister, 8, &cancel, true)
        .await
        .expect("should succeed");

    assert_eq!(objects.len(), 1);
    assert_eq!(
        objects[0].storage_class,
        Some(crate::tier::classes::StorageClass::Unknown),
        "class_aware=true must populate storage_class"
    );
    assert_eq!(
        objects[0].transitioned_at,
        Some(t),
        "class_aware=true must set transitioned_at to last_modified as fallback"
    );
}
