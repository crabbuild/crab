use super::*;
use crate::storage::store::Store;
use std::sync::Arc;

#[test]
fn reader_savings_must_pay_for_a_consolidation_until_backlog_is_large() {
    assert!(!due(500, 1, 1));
    assert!(due(500, 1, 2));
    assert!(!due(80, 1, 2));
    assert!(due(80, 1, 3));
    assert!(!due(80, 6, 3));
    assert!(!due(1, 0, u32::MAX));
    assert!(due(1024, 1, 1));
}

#[tokio::test]
async fn empty_linked_repository_never_takes_a_maintenance_fence() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let router = StoreLayout::new(store.clone(), "repo".to_owned());
    let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), "repo".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    for (minimum, reason) in [
        (None, "current"),
        (Some(NonZeroU64::MIN), "checkpoint_required"),
    ] {
        let args = Args {
            action: Action::Run,
            expected_readers: NonZeroU32::MAX,
            max_repack_bytes: NonZeroU64::MAX,
            gc_min_bytes: minimum,
            after_push: None,
            json: false,
        };
        let decision = Box::pin(decide(
            &args,
            &Config::default(),
            &router,
            root.clone(),
            &CancellationToken::new(),
        ))
        .await
        .unwrap();
        assert_eq!(decision.reason, reason);
        assert_eq!(
            crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap()
                .etag(),
            root.etag()
        );
    }
}

#[tokio::test]
async fn preview_never_deletes_and_applied_gc_preserves_fresh_objects_and_checkpoint() {
    use crate::cmd::gc::captured_index_tests::{AgedObjects, publish_blob};
    use std::time::SystemTime;

    let backend = Arc::new(AgedObjects::new(
        Arc::new(object_store::memory::InMemory::new()),
        SystemTime::now() - Duration::from_secs(30 * 86_400),
    ));
    let store = Store::new(backend.clone());
    let router = StoreLayout::new(store.clone(), "org/gc".to_owned());
    let layout =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let oid = publish_blob(&layout, "visible").await;
    let cancel = CancellationToken::new();
    let checkpoint = Box::pin(crab_remote::checkpoint::publish_capsule_checkpoint(
        &layout,
        1,
        8 * 1024 * 1024,
        &cancel,
    ))
    .await
    .unwrap();
    assert!(checkpoint.published);
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let expired = layout.capsule_path(&"a".repeat(64));
    let fresh = layout.capsule_path(&"b".repeat(64));
    for path in [&expired, &fresh] {
        store
            .put(path, bytes::Bytes::from_static(b"orphan"))
            .await
            .unwrap();
    }
    backend.age(std::slice::from_ref(&expired));
    let config = Config {
        gc_grace_period: Duration::from_secs(3600),
        ..Config::default()
    };
    let mut args = Args {
        action: Action::Plan,
        expected_readers: NonZeroU32::MIN,
        max_repack_bytes: NonZeroU64::MAX,
        gc_min_bytes: Some(NonZeroU64::MIN),
        after_push: None,
        json: false,
    };
    let preview = Box::pin(decide(&args, &config, &router, root.clone(), &cancel))
        .await
        .unwrap();
    assert_eq!(preview.reason, "would_sweep");
    assert_eq!(preview.eligible_bytes, Some(6));
    store.head(&expired).await.unwrap();
    args.action = Action::Run;
    let result = Box::pin(decide(&args, &config, &router, root, &cancel))
        .await
        .unwrap();
    assert_eq!(result.reason, "swept");
    assert_eq!(result.reclaimed_bytes, 6);
    assert!(matches!(
        store.head(&expired).await,
        Err(CrabError::NotFound { .. })
    ));
    store.head(&fresh).await.unwrap();
    let refs = crab_read::capsule_protocol::read_visible_refs(&layout)
        .await
        .unwrap();
    assert_eq!(refs["refs/tags/visible"], oid);
}
