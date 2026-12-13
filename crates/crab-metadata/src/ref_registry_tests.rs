use super::*;

#[test]
fn default_registry_is_empty() {
    let reg = RefRegistry::default();
    assert_eq!(reg.schema_version, REF_REGISTRY_SCHEMA_VERSION);
    assert!(!reg.coverage_complete);
    assert_eq!(reg.generation, 0);
    assert!(reg.repos.is_empty());
    assert!(reg.all_referenced_shards().is_empty());
}

#[test]
fn register_adds_repo_entry() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into(), "bbb".into()]);

    assert_eq!(reg.repos.len(), 1);
    assert_eq!(
        reg.repos["org/models"],
        vec!["aaa".to_string(), "bbb".to_string()]
    );
}

#[test]
fn register_replaces_existing_entry() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into()]);
    reg.register("org/models", vec!["bbb".into(), "ccc".into()]);

    assert_eq!(reg.repos.len(), 1);
    assert_eq!(
        reg.repos["org/models"],
        vec!["bbb".to_string(), "ccc".to_string()]
    );
}

#[test]
fn ordinary_push_union_never_removes_concurrent_roots() {
    let mut reg = RefRegistry::default();
    reg.register_union("org/models", vec!["base".into(), "writer-a".into()]);
    reg.register_union("org/models", vec!["base".into(), "writer-b".into()]);

    assert_eq!(
        reg.repos["org/models"],
        vec![
            "base".to_owned(),
            "writer-a".to_owned(),
            "writer-b".to_owned()
        ]
    );
    assert!(reg.complete_repos.contains("org/models"));
}

#[test]
fn destructive_gc_requires_explicit_bucket_coverage() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["shard".into()]);
    assert!(!reg.is_complete_for_destructive_gc());

    reg.mark_coverage_complete();
    assert!(reg.is_complete_for_destructive_gc());
}

#[test]
fn deregister_removes_repo_entry() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into()]);
    reg.register("org/datasets", vec!["bbb".into()]);

    reg.deregister("org/models");

    assert_eq!(reg.repos.len(), 1);
    assert!(!reg.repos.contains_key("org/models"));
    assert!(reg.repos.contains_key("org/datasets"));
}

#[test]
fn deregister_nonexistent_repo_is_noop() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into()]);

    reg.deregister("org/nonexistent");

    assert_eq!(reg.repos.len(), 1);
    assert!(reg.repos.contains_key("org/models"));
}

#[test]
fn all_referenced_shards_returns_union() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into(), "bbb".into()]);
    reg.register("org/datasets", vec!["bbb".into(), "ccc".into()]);

    let all = reg.all_referenced_shards();

    assert_eq!(all.len(), 3);
    assert!(all.contains("aaa"));
    assert!(all.contains("bbb"));
    assert!(all.contains("ccc"));
}

#[test]
fn all_referenced_shards_empty_after_full_deregister() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["aaa".into()]);
    reg.deregister("org/models");

    assert!(reg.all_referenced_shards().is_empty());
}

#[test]
fn deregister_exclusive_shards_removed_from_union() {
    let mut reg = RefRegistry::default();
    reg.register("repo-a", vec!["shared".into(), "only-a".into()]);
    reg.register("repo-b", vec!["shared".into(), "only-b".into()]);

    reg.deregister("repo-a");

    let all = reg.all_referenced_shards();
    assert!(all.contains("shared"));
    assert!(all.contains("only-b"));
    assert!(!all.contains("only-a"));
}

// Workflow extension behavior.

#[test]
fn register_workflow_stages_replaces_entire_set() {
    let mut reg = RefRegistry::default();
    reg.register_workflow_stages("org/models", vec!["aaa".into(), "bbb".into()]);
    reg.register_workflow_stages("org/models", vec!["ccc".into()]);

    assert_eq!(reg.workflow_stage_hashes.len(), 1);
    assert_eq!(
        reg.workflow_stage_hashes["org/models"],
        vec!["ccc".to_string()]
    );
}

#[test]
fn register_experiments_replaces_entire_set() {
    let mut reg = RefRegistry::default();
    reg.register_experiments("org/models", vec!["exp-1".into(), "exp-2".into()]);
    reg.register_experiments("org/models", vec!["exp-3".into()]);

    assert_eq!(reg.workflow_experiment_ids.len(), 1);
    assert_eq!(
        reg.workflow_experiment_ids["org/models"],
        vec!["exp-3".to_string()]
    );
}

#[test]
fn workflow_union_preserves_concurrent_roots_and_is_idempotent() {
    let mut reg = RefRegistry::default();
    assert!(reg.register_workflow_union(
        "org/models",
        vec!["stage-b".to_owned(), "stage-a".to_owned()],
        vec!["exp-2".to_owned()],
    ));
    assert!(reg.register_workflow_union(
        "org/models",
        vec!["stage-c".to_owned(), "stage-a".to_owned()],
        vec!["exp-1".to_owned(), "exp-2".to_owned()],
    ));
    assert!(!reg.register_workflow_union(
        "org/models",
        vec!["stage-a".to_owned()],
        vec!["exp-1".to_owned()],
    ));
    assert_eq!(
        reg.workflow_stage_hashes["org/models"],
        vec!["stage-a", "stage-b", "stage-c"]
    );
    assert_eq!(
        reg.workflow_experiment_ids["org/models"],
        vec!["exp-1", "exp-2"]
    );
}

#[test]
fn all_referenced_workflow_stages_returns_union() {
    let mut reg = RefRegistry::default();
    reg.register_workflow_stages("org/a", vec!["sh1".into(), "sh2".into()]);
    reg.register_workflow_stages("org/b", vec!["sh2".into(), "sh3".into()]);

    let all = reg.all_referenced_workflow_stages();
    assert_eq!(all.len(), 3);
    assert!(all.contains("sh1"));
    assert!(all.contains("sh2"));
    assert!(all.contains("sh3"));
}

#[test]
fn all_referenced_experiments_returns_union() {
    let mut reg = RefRegistry::default();
    reg.register_experiments("org/a", vec!["exp-1".into(), "exp-2".into()]);
    reg.register_experiments("org/b", vec!["exp-2".into(), "exp-3".into()]);

    let all = reg.all_referenced_experiments();
    assert_eq!(all.len(), 3);
    assert!(all.contains("exp-1"));
    assert!(all.contains("exp-2"));
    assert!(all.contains("exp-3"));
}

#[test]
fn deregister_workflow_clears_only_workflow_state() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["shard-1".into()]);
    reg.register_workflow_stages("org/models", vec!["stage-1".into()]);
    reg.register_experiments("org/models", vec!["exp-1".into()]);

    reg.deregister_workflow("org/models");

    // Shard list survives — only workflow fields cleared.
    assert!(reg.repos.contains_key("org/models"));
    assert!(!reg.workflow_stage_hashes.contains_key("org/models"));
    assert!(!reg.workflow_experiment_ids.contains_key("org/models"));
}

#[test]
fn deregister_also_clears_workflow_state() {
    let mut reg = RefRegistry::default();
    reg.register("org/models", vec!["shard-1".into()]);
    reg.register_workflow_stages("org/models", vec!["stage-1".into()]);
    reg.register_experiments("org/models", vec!["exp-1".into()]);
    reg.register_active_active_coordinator(
        "org/models",
        ActiveActiveCoordinatorRegistration {
            provider: "dynamodb".into(),
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
        },
    );

    reg.deregister("org/models");

    assert!(!reg.repos.contains_key("org/models"));
    assert!(!reg.workflow_stage_hashes.contains_key("org/models"));
    assert!(!reg.workflow_experiment_ids.contains_key("org/models"));
    assert!(!reg.active_active_coordinators.contains_key("org/models"));
}

#[test]
fn active_active_coordinator_registration_is_indexed() {
    let mut reg = RefRegistry::default();
    reg.register_active_active_coordinator(
        "org/models",
        ActiveActiveCoordinatorRegistration {
            provider: "spanner".into(),
            url: "spanner://crab-coordinator".into(),
            region: "nam3".into(),
            failover_regions: vec!["eur3".into()],
        },
    );

    assert_eq!(
        reg.active_active_coordinators["org/models"].url,
        "spanner://crab-coordinator"
    );
    assert!(reg.active_active_repos().contains("org/models"));
}

#[test]
fn active_active_missing_gc_proof_is_sorted() {
    let mut reg = RefRegistry::default();
    for repo in ["org/z", "org/a"] {
        reg.register_active_active_coordinator(
            repo,
            ActiveActiveCoordinatorRegistration {
                provider: "cosmosdb".into(),
                url: "cosmosdb://crab-coordinator".into(),
                region: "eastus".into(),
                failover_regions: Vec::new(),
            },
        );
    }
    let proven = ["org/z".to_owned()].into_iter().collect();

    assert_eq!(
        reg.active_active_repos_missing_gc_proof(&proven),
        vec!["org/a".to_owned()]
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn register_active_active_coordinator_persists_to_ref_registry() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    let registration = ActiveActiveCoordinatorRegistration {
        provider: "dynamodb".into(),
        url: "dynamodb://crab-coordinator".into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
    };

    register_active_active_coordinator_for_repo(&store, &router, registration.clone())
        .await
        .unwrap();

    let registry = load_ref_registry(&store, &router).await.unwrap();
    assert_eq!(registry.generation, 1);
    assert_eq!(
        registry.active_active_coordinators["org/models"],
        registration
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn workflow_union_persists_conservative_roots() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    let first = union_register_workflow_roots(
        &store,
        &router,
        vec!["stage-b".to_owned(), "stage-a".to_owned()],
        vec!["exp-1".to_owned()],
    )
    .await
    .unwrap();
    let second = union_register_workflow_roots(
        &store,
        &router,
        vec!["stage-c".to_owned()],
        vec!["exp-2".to_owned()],
    )
    .await
    .unwrap();
    assert!(second > first);

    let registry = load_ref_registry(&store, &router).await.unwrap();
    assert_eq!(
        registry.workflow_stage_hashes["org/models"],
        vec!["stage-a", "stage-b", "stage-c"]
    );
    assert_eq!(
        registry.workflow_experiment_ids["org/models"],
        vec!["exp-1", "exp-2"]
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn targeted_shard_root_status_reads_only_the_repo_partition() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    let generation = union_register_repo_shards(
        &store,
        &router,
        vec!["root-a".to_owned(), "root-b".to_owned()],
    )
    .await
    .unwrap();

    assert_eq!(
        load_repo_shard_root_status(&store, &router, "org/models", "root-b")
            .await
            .unwrap(),
        Some(RepoShardRootStatus {
            generation,
            complete: true,
            rooted: true,
        })
    );
    assert_eq!(
        load_repo_shard_root_status(&store, &router, "org/models", "missing")
            .await
            .unwrap(),
        Some(RepoShardRootStatus {
            generation,
            complete: true,
            rooted: false,
        })
    );
    assert_eq!(
        load_repo_shard_root_status(&store, &router, "org/absent", "root-b")
            .await
            .unwrap(),
        None
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn targeted_repo_status_ignores_an_unrelated_corrupt_record() {
    use std::sync::Arc;

    use bytes::Bytes;
    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    union_register_repo_shards(&store, &router, Vec::new())
        .await
        .unwrap();
    let unrelated = registry_record_path(&router, "org/unrelated");
    store
        .put_exact(
            &unrelated,
            Bytes::from_static(
                br#"{"schema_version":2,"repo_prefix":"org/unrelated","generation":1,"complete":true,"workflow_stage_hashes":[],"workflow_experiment_ids":[],"active_active_coordinator":null}"#,
            ),
        )
        .await
        .unwrap();

    assert!(
        repo_ref_registry_complete(&store, &router, "org/models")
            .await
            .unwrap()
    );
    assert!(load_ref_registry_summary(&store, &router).await.is_err());
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn registered_prefixes_do_not_require_coverage_or_shard_bodies() {
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), String::new());
    for repo in ["org/a", "org/b"] {
        let repo_router = StoreLayout::new(store.clone(), repo.to_owned());
        union_register_repo_shards(&store, &repo_router, vec!["a".repeat(64)])
            .await
            .unwrap();
    }
    store
        .put_overwrite(
            &registry_coverage_path(&router),
            Bytes::from_static(b"corrupt coverage"),
        )
        .await
        .unwrap();
    for object in store
        .list_prefix(&registry_shard_roots_prefix(&router))
        .await
        .unwrap()
    {
        store
            .put_overwrite(
                &object.location,
                Bytes::from_static(b"corrupt shard partition"),
            )
            .await
            .unwrap();
    }

    let mut repos = registered_repo_prefixes(&store, &router).await.unwrap();
    repos.sort_unstable();
    assert_eq!(repos, vec!["org/a", "org/b"]);
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn registered_prefixes_reject_invalid_coordination_records() {
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let wrong_identity = serde_json::to_vec(&RepoRefRecord {
        repo_prefix: "org/other".to_owned(),
        ..RepoRefRecord::default()
    })
    .unwrap();
    for body in [
        Bytes::from_static(b"invalid JSON"),
        Bytes::from(wrong_identity),
    ] {
        let store = Store::new(Arc::new(InMemory::new()));
        let router = StoreLayout::new(store.clone(), String::new());
        let path = registry_record_path(&router, "org/registered");
        store.put_overwrite(&path, body).await.unwrap();

        assert!(matches!(registered_repo_prefixes(&store, &router).await,
            Err(MetadataError::CorruptObject { path: actual, .. }) if actual == path.as_ref()));
    }
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn repository_root_repair_replaces_stale_roots_exactly() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    union_register_repo_shards(&store, &router, vec!["candidate".to_owned()])
        .await
        .unwrap();

    replace_ref_registry_from_repository_roots(
        &store,
        &router,
        HashMap::from([("org/models".to_owned(), vec!["base".to_owned()])]),
    )
    .await
    .unwrap();

    let registry = load_ref_registry(&store, &router).await.unwrap();
    assert_eq!(registry.repos["org/models"], vec!["base".to_owned()]);
    assert!(registry.is_complete_for_destructive_gc());
    assert!(
        load_ref_registry_coverage_marker(&store, &router)
            .await
            .unwrap()
    );
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn repo_updates_do_not_rewrite_unrelated_registry_state() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    for index in 0..256 {
        let router = StoreLayout::new(store.clone(), format!("org/repo-{index:04}"));
        union_register_repo_shards(&store, &router, vec![format!("shard-{index:04}")])
            .await
            .unwrap();
    }
    let unrelated = StoreLayout::new(store.clone(), "org/repo-0000".to_owned());
    let unrelated_path = registry_record_path(&unrelated, unrelated.repo_prefix());
    let (unrelated_before, _) = store.get_with_etag(&unrelated_path).await.unwrap();
    let target = StoreLayout::new(store.clone(), "org/target".to_owned());
    union_register_repo_shards(&store, &target, vec!["first".to_owned()])
        .await
        .unwrap();
    let path = registry_record_path(&target, target.repo_prefix());
    let (before, _) = store.get_with_etag(&path).await.unwrap();

    union_register_repo_shards(&store, &target, vec!["second".to_owned()])
        .await
        .unwrap();
    let (after, _) = store.get_with_etag(&path).await.unwrap();
    let (unrelated_after, _) = store.get_with_etag(&unrelated_path).await.unwrap();
    let root_objects = store
        .list_prefix(&repo_shard_roots_prefix(&target, target.repo_prefix()))
        .await
        .unwrap();

    assert!(before.len() < 1024);
    assert!(after.len() < 1024);
    assert_eq!(unrelated_before, unrelated_after);
    assert_eq!(root_objects.len(), 2);
    assert!(root_objects.iter().all(|object| object.size < 1024));
    assert!(matches!(
        store.get_with_etag(&target.ref_registry_path()).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
}

#[cfg(feature = "storage")]
#[tokio::test]
async fn compaction_reconciliation_preserves_concurrent_candidates() {
    use std::sync::Arc;

    use object_store::ObjectStore;
    use object_store::memory::InMemory;

    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/models".to_owned());
    union_register_repo_shards(
        &store,
        &router,
        vec!["source-a".to_owned(), "source-b".to_owned()],
    )
    .await
    .unwrap();
    union_register_repo_shards(&store, &router, vec!["concurrent".to_owned()])
        .await
        .unwrap();

    reconcile_compacted_repo_shards(
        &store,
        &router,
        HashSet::from(["source-a".to_owned(), "source-b".to_owned()]),
        vec!["replacement".to_owned()],
    )
    .await
    .unwrap();

    let registry = load_ref_registry(&store, &router).await.unwrap();
    assert_eq!(
        registry.repos["org/models"],
        vec!["concurrent".to_owned(), "replacement".to_owned()]
    );
}
