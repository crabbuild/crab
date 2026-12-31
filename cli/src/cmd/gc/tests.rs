use super::*;

struct FailingDeleter {
    fail_delete_for: Option<String>,
    fail_reconcile: bool,
}

impl ObjectDeleter for FailingDeleter {
    fn delete(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        let should_fail = self.fail_delete_for.as_deref() == Some(key);
        Box::pin(async move {
            if should_fail {
                return Err(CrabError::Internal("injected delete failure".to_owned()));
            }
            Ok(())
        })
    }

    fn reconcile_manifest(
        &self,
        _deleted_keys: &[String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        let should_fail = self.fail_reconcile;
        Box::pin(async move {
            if should_fail {
                return Err(CrabError::Internal(
                    "injected reconciliation failure".to_owned(),
                ));
            }
            Ok(())
        })
    }
}

fn make_obj(key: &str, size: u64, age: Duration) -> ObjectMeta {
    ObjectMeta {
        key: key.to_string(),
        size,
        last_modified: SystemTime::now() - age,
        e_tag: None,
        version: None,
        storage_class: None,
        transitioned_at: None,
    }
}

#[tokio::test]
async fn parallel_delete_normalizes_zero_concurrency() {
    use std::sync::Arc;

    let objects = vec![
        make_obj("packs/aa/pack", 10, Duration::from_secs(7200)),
        make_obj("xorbs/bb/xorb", 20, Duration::from_secs(7200)),
        make_obj("shards/cc/shard", 30, Duration::from_secs(7200)),
    ];
    let deleter: Arc<dyn ObjectDeleter> = Arc::new(FailingDeleter {
        fail_delete_for: None,
        fail_reconcile: false,
    });

    let (mut deleted_keys, stats) =
        execute_deletes_parallel(&objects, &CancellationToken::new(), 0, deleter).await;

    deleted_keys.sort_unstable();
    assert_eq!(
        deleted_keys,
        vec![
            "packs/aa/pack".to_owned(),
            "shards/cc/shard".to_owned(),
            "xorbs/bb/xorb".to_owned(),
        ]
    );
    assert_eq!(stats.packs, 1);
    assert_eq!(stats.xorbs, 1);
    assert_eq!(stats.shards, 1);
    assert_eq!(stats.bytes, 60);
}

fn make_obj_at(key: &str, size: u64, time: SystemTime) -> ObjectMeta {
    ObjectMeta {
        key: key.to_string(),
        size,
        last_modified: time,
        e_tag: None,
        version: None,
        storage_class: None,
        transitioned_at: None,
    }
}

// --- Grace-period filter ---

#[test]
fn grace_filter_retains_recent_objects() {
    let t0 = SystemTime::now();
    let grace = Duration::from_secs(24 * 3600);
    let recent = make_obj_at("xorbs/ab/obj1", 100, t0 - Duration::from_secs(3600));
    let result = apply_grace_filter(vec![recent], t0, grace, false);
    assert!(result.is_empty(), "recent object should be retained");
}

#[test]
fn grace_filter_deletes_old_objects() {
    let t0 = SystemTime::now();
    let grace = Duration::from_secs(24 * 3600);
    let old = make_obj_at("xorbs/ab/obj2", 200, t0 - Duration::from_secs(48 * 3600));
    let result = apply_grace_filter(vec![old], t0, grace, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].key, "xorbs/ab/obj2");
}

#[test]
fn grace_filter_force_bypasses_grace() {
    let t0 = SystemTime::now();
    let grace = Duration::from_secs(24 * 3600);
    let recent = make_obj_at("xorbs/ab/obj3", 50, t0 - Duration::from_secs(1));
    let result = apply_grace_filter(vec![recent], t0, grace, true);
    assert_eq!(result.len(), 1, "force should bypass grace period");
}

#[test]
fn grace_filter_clamps_to_minimum_one_hour() {
    let t0 = SystemTime::now();
    let grace = Duration::from_secs(10);
    let obj = make_obj_at("xorbs/ab/obj4", 100, t0 - Duration::from_secs(1800));
    let result = apply_grace_filter(vec![obj], t0, grace, false);
    assert!(result.is_empty(), "should be retained by clamped 1h grace");
}

#[test]
fn grace_filter_empty_input() {
    let t0 = SystemTime::now();
    let result = apply_grace_filter(vec![], t0, Duration::from_secs(3600), false);
    assert!(result.is_empty());
}

// --- Unreachable set computation ---

#[test]
fn unreachable_excludes_reachable_keys() {
    let reachable: HashSet<String> = ["xorbs/ab/obj1", "packs/cd/pack1"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: HashSet::new(),
    };
    let protected: HashSet<String> = HashSet::new();
    let listed = vec![
        make_obj("xorbs/ab/obj1", 100, Duration::from_secs(3600)),
        make_obj("xorbs/ef/obj2", 200, Duration::from_secs(3600)),
        make_obj("packs/cd/pack1", 300, Duration::from_secs(3600)),
    ];
    let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
    assert_eq!(unreachable.len(), 1);
    assert_eq!(unreachable[0].key, "xorbs/ef/obj2");
}

#[test]
fn unreachable_excludes_post_t0_shards() {
    let reachable: HashSet<String> = HashSet::new();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: ["shards/ab/shard1"].iter().map(|s| s.to_string()).collect(),
    };
    let protected: HashSet<String> = HashSet::new();
    let listed = vec![
        make_obj("shards/ab/shard1", 100, Duration::from_secs(3600)),
        make_obj("shards/cd/shard2", 200, Duration::from_secs(60)),
    ];
    let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
    assert_eq!(unreachable.len(), 1);
    assert_eq!(unreachable[0].key, "shards/ab/shard1");
}

#[test]
fn unreachable_non_shard_objects_not_filtered_by_snapshot() {
    let reachable: HashSet<String> = HashSet::new();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: HashSet::new(),
    };
    let protected: HashSet<String> = HashSet::new();
    let listed = vec![
        make_obj("xorbs/ab/obj1", 100, Duration::from_secs(60)),
        make_obj("packs/cd/pack1", 200, Duration::from_secs(60)),
    ];
    let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);
    assert_eq!(unreachable.len(), 2);
}

#[test]
fn unreachable_excludes_coordinator_protected_keys() {
    let reachable: HashSet<String> = HashSet::new();
    let protected: HashSet<String> = ["xorbs/ab/pending", "packs/cd/committed"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: HashSet::new(),
    };
    let listed = vec![
        make_obj("xorbs/ab/pending", 100, Duration::from_secs(3600)),
        make_obj("packs/cd/committed", 200, Duration::from_secs(3600)),
        make_obj("xorbs/ef/free", 300, Duration::from_secs(3600)),
    ];

    let unreachable = compute_unreachable(listed, &reachable, &protected, &snapshot);

    assert_eq!(unreachable.len(), 1);
    assert_eq!(unreachable[0].key, "xorbs/ef/free");
}

// --- Key categorization ---

#[test]
fn categorize_key_identifies_dimensions() {
    assert_eq!(categorize_key("packs/ab/pack1"), ObjectCategory::Pack);
    assert_eq!(categorize_key("xorbs/cd/xorb1"), ObjectCategory::Xorb);
    assert_eq!(categorize_key("shards/ef/shard1"), ObjectCategory::Shard);
    assert_eq!(categorize_key("file-index/gh/fi1"), ObjectCategory::Other);
}

#[test]
fn pack_storage_classes_separate_active_history_grace_and_collectible() {
    let objects = vec![
        make_obj("packs/aa/active.pack", 10, Duration::from_secs(48 * 3600)),
        make_obj("packs/bb/history.pack", 20, Duration::from_secs(48 * 3600)),
        make_obj("packs/cc/grace.pack", 30, Duration::from_secs(30)),
        make_obj("packs/dd/collect.pack", 40, Duration::from_secs(48 * 3600)),
    ];
    let current = HashSet::from(["packs/aa/active.pack".to_owned()]);
    let reachable = HashSet::from([
        "packs/aa/active.pack".to_owned(),
        "packs/bb/history.pack".to_owned(),
    ]);

    let classes = classify_pack_storage(
        &objects,
        &current,
        &reachable,
        &HashSet::new(),
        Duration::from_secs(3600),
        false,
    );

    assert_eq!(
        classes,
        PackStorageClasses {
            active: 10,
            retained: 20,
            grace: 30,
            collectible: 40,
        }
    );
}

// --- Dry-run ---

#[tokio::test]
async fn dry_run_produces_zero_actual_deletes() {
    let args = GcArgs {
        dry_run: true,
        force: false,
        yes: false,
        ..GcArgs::default()
    };
    let objects = vec![
        make_obj("xorbs/ab/obj1", 100, Duration::from_secs(48 * 3600)),
        make_obj("packs/cd/pack1", 200, Duration::from_secs(48 * 3600)),
        make_obj("shards/ef/shard1", 300, Duration::from_secs(48 * 3600)),
    ];
    let reachable: HashSet<String> = HashSet::new();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: ["shards/ef/shard1"].iter().map(|s| s.to_string()).collect(),
    };
    let protected: HashSet<String> = HashSet::new();
    let cancel = CancellationToken::new();
    let list_outcome = ListOutcome {
        requests: 256,
        parallelism: 32,
        wall_seconds: 1.5,
        failed_prefixes: Vec::new(),
    };
    let deleter = NullDeleter;

    let outcome = run_gc(
        &args,
        objects,
        &reachable,
        &protected,
        &snapshot,
        &cancel,
        64,
        Duration::from_secs(24 * 3600),
        list_outcome,
        &deleter,
        None,
    )
    .await
    .expect("dry-run should succeed");

    assert!(outcome.dry_run);
    assert_eq!(outcome.xorbs_deleted, 1);
    assert_eq!(outcome.packs_deleted, 1);
    assert_eq!(outcome.shards_deleted, 1);
    assert_eq!(outcome.bytes_reclaimed, 600);
}

// --- Cancellation ---

#[tokio::test]
async fn cancellation_before_delete_returns_cancelled() {
    let args = GcArgs::default();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let reachable: HashSet<String> = HashSet::new();
    let protected: HashSet<String> = HashSet::new();

    let result = run_gc(
        &args,
        vec![],
        &reachable,
        &protected,
        &ShardListSnapshot {
            generation: 0,
            shard_keys: HashSet::new(),
        },
        &cancel,
        64,
        Duration::from_secs(3600),
        ListOutcome::default(),
        &NullDeleter,
        None,
    )
    .await;

    assert!(matches!(result, Err(CrabError::Cancelled)));
}

// --- GcOutcome ---

#[test]
fn outcome_default_is_zeroed() {
    let o = GcOutcome::default();
    assert_eq!(o.packs_deleted, 0);
    assert_eq!(o.xorbs_deleted, 0);
    assert_eq!(o.shards_deleted, 0);
    assert_eq!(o.bytes_reclaimed, 0);
    assert!(!o.dry_run);
    assert!(!o.cancelled);
}

// --- Force confirmation ---

#[test]
fn confirm_force_returns_true_when_not_force() {
    let args = GcArgs::default();
    assert!(confirm_force(&args).expect("should succeed"));
}

#[test]
fn confirm_force_with_yes_flag() {
    let args = GcArgs {
        force: true,
        yes: true,
        ..GcArgs::default()
    };
    assert!(confirm_force(&args).expect("should succeed with --yes"));
}

// --- Full GC flow with deletes ---

#[tokio::test]
async fn gc_deletes_unreachable_objects() {
    let args = GcArgs::default();
    let objects = vec![
        make_obj("xorbs/ab/obj1", 100, Duration::from_secs(48 * 3600)),
        make_obj("xorbs/ab/obj2", 200, Duration::from_secs(48 * 3600)),
        make_obj("packs/cd/pack1", 300, Duration::from_secs(48 * 3600)),
    ];
    let reachable: HashSet<String> = ["xorbs/ab/obj1"].iter().map(|s| s.to_string()).collect();
    let protected: HashSet<String> = HashSet::new();
    let snapshot = ShardListSnapshot {
        generation: 1,
        shard_keys: HashSet::new(),
    };
    let cancel = CancellationToken::new();
    let deleter = NullDeleter;

    let outcome = run_gc(
        &args,
        objects,
        &reachable,
        &protected,
        &snapshot,
        &cancel,
        64,
        Duration::from_secs(24 * 3600),
        ListOutcome::default(),
        &deleter,
        None,
    )
    .await
    .expect("gc should succeed");

    assert!(!outcome.dry_run);
    assert_eq!(outcome.xorbs_deleted, 1);
    assert_eq!(outcome.packs_deleted, 1);
    assert_eq!(outcome.bytes_reclaimed, 500);
}

#[tokio::test]
async fn gc_returns_error_when_any_delete_fails() {
    let objects = vec![
        make_obj("xorbs/ab/good", 100, Duration::from_secs(48 * 3600)),
        make_obj("xorbs/ab/bad", 200, Duration::from_secs(48 * 3600)),
    ];
    let deleter = FailingDeleter {
        fail_delete_for: Some("xorbs/ab/bad".to_owned()),
        fail_reconcile: false,
    };

    let result = run_gc(
        &GcArgs::default(),
        objects,
        &HashSet::<String>::new(),
        &HashSet::<String>::new(),
        &ShardListSnapshot {
            generation: 0,
            shard_keys: HashSet::new(),
        },
        &CancellationToken::new(),
        2,
        Duration::from_secs(3600),
        ListOutcome::default(),
        &deleter,
        None,
    )
    .await;

    assert!(matches!(
        result,
        Err(CrabError::GcPartialFailure {
            objects_deleted: 1,
            delete_failures: 1,
            reconciliation_failed: false,
            ..
        })
    ));
}

#[tokio::test]
async fn gc_returns_error_when_reconciliation_fails() {
    let deleter = FailingDeleter {
        fail_delete_for: None,
        fail_reconcile: true,
    };

    let result = run_gc(
        &GcArgs::default(),
        vec![make_obj(
            "packs/ab/good",
            100,
            Duration::from_secs(48 * 3600),
        )],
        &HashSet::<String>::new(),
        &HashSet::<String>::new(),
        &ShardListSnapshot {
            generation: 0,
            shard_keys: HashSet::new(),
        },
        &CancellationToken::new(),
        1,
        Duration::from_secs(3600),
        ListOutcome::default(),
        &deleter,
        None,
    )
    .await;

    assert!(matches!(
        result,
        Err(CrabError::GcPartialFailure {
            objects_deleted: 1,
            delete_failures: 0,
            reconciliation_failed: true,
            ..
        })
    ));
}

// --- Manifest-aware GC reachability (Task 8.4) ---

#[tokio::test]
async fn gc_identifies_unreachable_objects_via_manifest() {
    use crate::metadata::manifest::{
        BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
        create_manifest, read_manifest, upload_segmented_bulk, write_manifest_cas,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use crab_metadata::path_state::{
        PathStateCheckpoint, load_path_state_descriptor, path_state_checkpoint_path,
    };
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_string());

    // Create a manifest with known shard and pack hashes.
    let shard_hashes = vec!["a".repeat(64), "b".repeat(64)];
    let pack_id = "c".repeat(64);
    let packs = vec![PackManifestEntry {
        pack_id: pack_id.clone(),
        size: 1024,
        content_hash: pack_id.clone(),
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }];
    let (shard_hash, _shard_index, shard_write) = compact_shard_index(1, &shard_hashes).unwrap();
    let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
    let bulk = BulkData {
        shard_index: shard_write,
        pack_index: pack_write,
    };
    let shard_segment_path = bulk.shard_index.segments[0].reference.path.clone();
    let pack_segment_path = bulk.pack_index.segments[0].reference.path.clone();

    upload_segmented_bulk(&store, &router, &bulk).await.unwrap();

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.shard_index_hash = shard_hash.clone();
    manifest.pack_index_hash = pack_hash.clone();
    manifest.generation = 1;
    manifest
        .refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    manifest.seal_git_validation();
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let (_, descriptor_hash, _, _) = write_browse_indexes(
        store.as_storage(),
        &layout,
        manifest.generation,
        &manifest.pack_index_hash,
        &manifest.git_validation_digest,
        [0xaa; 20],
        [0xbb; 20],
    )
    .await;
    let descriptor = load_path_state_descriptor(
        store.as_storage(),
        &layout,
        &descriptor_hash,
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let path_layer = descriptor.layers[0].path.clone();
    manifest.path_state_hash = Some(descriptor_hash.clone());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();

    // Read reachable bulk objects.
    let (_m, reachable) = reachable_bulk_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    // The reachable set should contain both segmented index objects and
    // the immutable segments they reference.
    assert_eq!(reachable.len(), 9);
    assert!(reachable.contains(&format!(
        "org/repo/metadata/shard/indexes/{shard_hash}.json"
    )));
    assert!(reachable.contains(&format!("org/repo/{shard_segment_path}")));
    assert!(reachable.contains(&format!("org/repo/metadata/pack/indexes/{pack_hash}.json")));
    assert!(reachable.contains(&format!("org/repo/{pack_segment_path}")));
    assert!(reachable.contains(&format!(
        "org/repo/metadata/git-visibility/v1/digest/{}.json",
        manifest.git_validation_digest
    )));
    assert!(reachable.contains(&format!(
        "org/repo/metadata/git-visibility/v1/catalog/{}.json",
        manifest.git_validation_digest
    )));
    assert!(reachable.contains(&format!(
        "org/repo/metadata/git-visibility-pending/v1/{}.json",
        manifest.git_validation_digest
    )));
    assert!(
        reachable.contains(
            router
                .bulk_manifest_path("path-state", &descriptor_hash)
                .as_ref()
        )
    );
    assert!(reachable.contains(&format!("org/repo/{path_layer}")));

    let work_path = path_state_checkpoint_path(&manifest.git_validation_digest);
    let checkpoint = PathStateCheckpoint {
        version: 1,
        generation: manifest.generation,
        pack_index_hash: manifest.pack_index_hash.clone(),
        git_validation_digest: manifest.git_validation_digest.clone(),
        commit_ordinal_digest: descriptor.commit_ordinal_digest.clone(),
        commit_count: descriptor.commit_count,
        descriptor_hash: descriptor_hash.clone(),
    };
    store
        .put(
            &router.repo_path(&work_path),
            Bytes::from(serde_json::to_vec(&checkpoint).unwrap()),
        )
        .await
        .unwrap();
    let (mut building, etag) = read_manifest(&store, &router).await.unwrap();
    building.path_state_hash = None;
    write_manifest_cas(&store, &router, &building, &etag)
        .await
        .unwrap();
    let (_, building_reachable) = reachable_bulk_objects_from_manifest(&store, &router)
        .await
        .unwrap();
    assert_eq!(building_reachable.len(), 10);
    assert!(building_reachable.contains(&format!("org/repo/{work_path}")));
    assert!(
        building_reachable.contains(
            router
                .bulk_manifest_path("path-state", &descriptor_hash)
                .as_ref()
        )
    );
    assert!(building_reachable.contains(&format!("org/repo/{path_layer}")));

    // An object NOT in the reachable set is unreachable.
    assert!(!reachable.contains("org/repo/metadata/shard/indexes/deadbeef.json"));
}

#[tokio::test]
async fn repo_gc_candidates_include_only_repo_local_immutable_prefixes() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use object_store::path::Path as ObjectPath;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_string());
    for key in [
        "org/repo/packs/pack-old.pack",
        "org/repo/generated-packs/v1/artifacts/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack",
        "org/repo/generated-packs/v1/requests/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.json",
        "org/repo/metadata/pack/indexes/old.json",
        "org/repo/manifests/pack-list-old",
        "org/repo/manifest",
        "org/repo/locks/refs/heads/main/lock",
        "org/repo/locks/internal/repack/lock",
        ".crab/xorbs/abc",
    ] {
        store
            .put(&ObjectPath::from(key), Bytes::from_static(b"data"))
            .await
            .unwrap();
    }

    let (candidates, outcome) = list_repo_gc_candidates(&store, &router).await.unwrap();
    let keys: HashSet<_> = candidates.into_iter().map(|object| object.key).collect();

    assert_eq!(outcome.requests, REPO_GC_PREFIXES.len() as u64);
    assert_eq!(outcome.parallelism, REPO_GC_PREFIXES.len());
    assert!(keys.contains("org/repo/packs/pack-old.pack"));
    assert!(keys.contains(
        "org/repo/generated-packs/v1/artifacts/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.pack"
    ));
    assert!(keys.contains(
        "org/repo/generated-packs/v1/requests/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.json"
    ));
    assert!(keys.contains("org/repo/metadata/pack/indexes/old.json"));
    assert!(keys.contains("org/repo/manifests/pack-list-old"));
    assert!(!keys.contains("org/repo/manifest"));
    assert!(!keys.contains("org/repo/locks/refs/heads/main/lock"));
    assert!(!keys.contains("org/repo/locks/internal/repack/lock"));
    assert!(!keys.contains(".crab/xorbs/abc"));
}

#[tokio::test]
async fn reachable_repo_objects_retain_recent_generated_pack_pairs() {
    use crate::metadata::manifest::{Manifest, create_manifest};
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();

    let content_hash = "a".repeat(64);
    let request_hash = "b".repeat(64);
    let descriptor = serde_json::json!({
        "version": crab_remote_git::GENERATED_PACK_CACHE_VERSION,
        "request_hash": request_hash,
        "content_hash": content_hash,
        "checksum": "c".repeat(40),
        "size": 64,
        "object_count": 1,
        "selection_object_count": 1,
    });
    store
        .put(
            &router.generated_pack_descriptor_path(&request_hash),
            Bytes::from(serde_json::to_vec(&descriptor).unwrap()),
        )
        .await
        .unwrap();
    store
        .put(
            &router.generated_pack_artifact_path(&content_hash),
            Bytes::from_static(b"generated pack"),
        )
        .await
        .unwrap();

    let (_manifest, reachable) = reachable_repo_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    assert!(
        reachable.contains(
            router
                .generated_pack_descriptor_path(&request_hash)
                .as_ref()
        )
    );
    assert!(reachable.contains(router.generated_pack_artifact_path(&content_hash).as_ref()));

    let args = GcArgs {
        force: true,
        yes: true,
        ..GcArgs::default()
    };
    run_repo_remote_gc_under_maintenance(
        &args,
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap();

    assert!(store.head(&router.manifest_path()).await.is_ok());
    assert!(matches!(
        store
            .head(&router.generated_pack_descriptor_path(&request_hash))
            .await,
        Err(CrabError::NotFound { .. })
    ));
    assert!(matches!(
        store
            .head(&router.generated_pack_artifact_path(&content_hash))
            .await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test]
async fn repo_gc_candidate_listing_honors_concurrency_limit() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());

    let (_, serial) = list_repo_gc_candidates_with_concurrency(&store, &router, 1)
        .await
        .unwrap();
    let (_, bounded) = list_repo_gc_candidates_with_concurrency(&store, &router, 2)
        .await
        .unwrap();

    assert_eq!(serial.parallelism, 1);
    assert_eq!(bounded.parallelism, 2);
}

#[tokio::test]
async fn repo_gc_retains_referenced_artifacts_and_reclaims_orphan_payloads() {
    use crate::metadata::manifest::{Manifest, create_manifest};
    use bytes::Bytes;
    use crab_workflow::{
        ArtifactDecl, manifest_from_path, promote_remote_artifact, publish_remote_artifact,
    };
    use object_store::memory::InMemory;
    use object_store::path::Path as ObjectPath;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("model.bin");
    std::fs::write(&source, b"retained-model").unwrap();
    let declaration = ArtifactDecl {
        name: "model".to_owned(),
        path: "model.bin".to_owned(),
        kind: "model".to_owned(),
        description: None,
        labels: Vec::new(),
        metadata: std::collections::BTreeMap::new(),
    };
    let (artifact, source_path) = manifest_from_path(temp.path(), &declaration, None).unwrap();
    let workflow_store = crab_workflow::WorkflowStore::from_storage(store.clone().into());
    publish_remote_artifact(&workflow_store, "org/repo", &artifact, &source_path)
        .await
        .unwrap();
    promote_remote_artifact(
        &workflow_store,
        "org/repo",
        "model",
        &artifact.version_id,
        "production",
        None,
    )
    .await
    .unwrap();

    let orphan = ObjectPath::from("org/repo/workflow/artifacts/payloads/dead/file");
    store
        .put(&orphan, Bytes::from_static(b"orphan"))
        .await
        .unwrap();
    let args = GcArgs {
        force: true,
        yes: true,
        ..GcArgs::default()
    };
    let outcome = run_repo_remote_gc_under_maintenance(
        &args,
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap();

    assert!(outcome.bytes_reclaimed >= b"orphan".len() as u64);
    assert!(store.head(&orphan).await.is_err());
    let live_payload = ObjectPath::from(format!(
        "org/repo/workflow/artifacts/payloads/{}/file",
        artifact.content_hash.trim_start_matches("b3:")
    ));
    assert!(store.head(&live_payload).await.is_ok());
}

#[tokio::test]
async fn reachable_repo_objects_include_live_pack_objects() {
    use crate::metadata::manifest::{
        BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
        create_manifest, upload_segmented_bulk,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_string());
    let pack_id = "c".repeat(64);
    let packs = vec![PackManifestEntry {
        pack_id: pack_id.clone(),
        size: 1024,
        content_hash: pack_id.clone(),
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }];
    let (shard_hash, _shard_index, shard_write) = compact_shard_index(1, &[]).unwrap();
    let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
    upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: shard_write,
            pack_index: pack_write,
        },
    )
    .await
    .unwrap();

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.shard_index_hash = shard_hash;
    manifest.pack_index_hash = pack_hash;
    manifest.generation = 1;
    manifest.seal_git_validation();
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();

    let (_manifest, reachable) = reachable_repo_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    assert!(reachable.contains("org/repo/manifest"));
    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.pack")));
    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.idx")));
    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.rev")));
    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.meta")));
    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.kinds")));
}

#[tokio::test]
async fn reachable_repo_objects_include_uncompacted_journal_pack_objects() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use object_store::memory::InMemory;

    use crate::metadata::manifest::{
        Manifest, PackManifestEntry, RefJournalEdit, RefJournalTransaction,
        commit_ref_journal_transaction, create_manifest, read_ref_journal_head,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest
        .refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    manifest.seal_git_validation();
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();
    let head = read_ref_journal_head(&store, &router, "refs/heads/side")
        .await
        .unwrap();
    let storage_router =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    let visibility_evidence_hash = crab_metadata::git_visibility::upload_edit(
        store.as_storage(),
        &storage_router,
        &crab_metadata::git_visibility::GitVisibilityEdit::replacement(
            None,
            "b".repeat(40),
            &BTreeSet::from(["b".repeat(40)]),
        ),
    )
    .await
    .unwrap();
    let pack_id = "c".repeat(64);
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([("refs/heads/side".to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/side".to_owned(),
            old_oid: None,
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(visibility_evidence_hash.clone()),
        }],
        None,
        vec![PackManifestEntry {
            pack_id: pack_id.clone(),
            size: 1024,
            content_hash: pack_id.clone(),
            ref_tips: vec!["b".repeat(40)],
            object_count: 1,
        }],
        Vec::new(),
    )
    .unwrap();
    commit_ref_journal_transaction(&store, &router, &transaction, &[head])
        .await
        .unwrap();

    let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    assert!(reachable.contains(&format!("org/repo/packs/pack-{pack_id}.pack")));
    assert!(
        reachable.contains(
            router
                .git_visibility_edit_path(&visibility_evidence_hash)
                .as_ref()
        )
    );
}

#[tokio::test]
async fn repo_gc_retains_plan_recovery_after_compaction_and_restart() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use object_store::memory::InMemory;

    use crate::metadata::manifest::{
        Manifest, RefJournalEdit, RefJournalTransaction, commit_ref_journal_transaction_for_plan,
        create_manifest, read_ref_journal_head,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;

    const ROOT: &str = "CRAB_TEST_GC_RECEIPT_REOPEN_ROOT";
    let plan_id = "b".repeat(64);
    if let Some(root) = std::env::var_os(ROOT) {
        let store = crab_storage::Store::new(Arc::new(
            object_store::local::LocalFileSystem::new_with_prefix(root).unwrap(),
        ));
        let router = crab_storage::StoreLayout::new(store.clone(), "org/repo".to_owned());
        let receipt = crab_metadata::plan_receipt::read_plan_receipt(&store, &router, &plan_id)
            .await
            .unwrap()
            .unwrap();
        println!("{}", serde_json::to_string(&receipt).unwrap());
        return;
    }
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    let ref_name = "refs/heads/main";
    let head = read_ref_journal_head(&store, &router, ref_name)
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([(ref_name.to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: ref_name.to_owned(),
            old_oid: None,
            new_oid: Some("a".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_journal_transaction_for_plan(&store, &router, &transaction, &[head], &plan_id)
        .await
        .unwrap();

    let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    assert!(
        [
            router.ref_journal_plan_intent_path(&plan_id, 1),
            router.ref_journal_plan_receipt_path(&plan_id),
        ]
        .iter()
        .all(|path| reachable.contains(path.as_ref()))
    );

    let storage_router =
        crab_storage::StoreLayout::new(store.as_storage().clone(), router.repo_prefix().to_owned());
    store
        .delete(&router.ref_journal_plan_receipt_path(&plan_id))
        .await
        .unwrap();
    for generation in 1..=2 {
        crab_metadata::manifest_store::compact_ref_journal(
            store.as_storage(),
            &storage_router,
            format!("2026-09-07T00:00:0{generation}Z"),
            Some("test".to_owned()),
            "gc-recovery".to_owned(),
        )
        .await
        .unwrap()
        .unwrap();
        if generation == 1 {
            let head = read_ref_journal_head(&store, &router, ref_name)
                .await
                .unwrap();
            let successor = RefJournalTransaction::new(
                BTreeMap::from([(ref_name.to_owned(), head.visible_transaction.clone())]),
                vec![RefJournalEdit {
                    old_oid: Some("a".repeat(40)),
                    new_oid: Some("c".repeat(40)),
                    ..transaction.edits[0].clone()
                }],
                None,
                Vec::new(),
                Vec::new(),
            )
            .unwrap();
            crate::metadata::manifest::commit_ref_journal_transaction(
                &store,
                &router,
                &successor,
                &[head],
            )
            .await
            .unwrap();
        }
    }
    assert!(
        !crab_metadata::ref_journal::transaction_is_active(
            store.as_storage(),
            &storage_router,
            &transaction.id().unwrap(),
        )
        .await
        .unwrap()
    );
    let (current, _) = crate::metadata::manifest::read_manifest(&store, &router)
        .await
        .unwrap();
    assert_eq!(current.refs[ref_name], "c".repeat(40));
    let garbage = router.repo_path("packs/pack-unreferenced.pack");
    store
        .put(&garbage, bytes::Bytes::from_static(b"unreferenced"))
        .await
        .unwrap();
    let outcome = run_repo_remote_gc_under_maintenance(
        &GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        },
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.packs_deleted, 1);
    assert!(matches!(
        store.head(&garbage).await,
        Err(CrabError::NotFound { .. })
    ));

    // Export recovery metadata after the conditional-store sweep. Local
    // files cannot represent transient lock keys that are also prefixes;
    // the new process needs neither those keys nor publication CAS support.
    let directory = tempfile::tempdir().unwrap();
    let persisted = crab_storage::Store::new(Arc::new(
        object_store::local::LocalFileSystem::new_with_prefix(directory.path()).unwrap(),
    ));
    for prefix in [
        router.repo_path("refs/journal"),
        router.repo_path("manifests"),
        router.manifest_path(),
    ] {
        for object in store.list_prefix(&prefix).await.unwrap() {
            let (bytes, _) = store.get_with_etag(&object.location).await.unwrap();
            persisted.put_exact(&object.location, bytes).await.unwrap();
        }
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "cmd::gc::tests::repo_gc_retains_plan_recovery_after_compaction_and_restart",
            "--nocapture",
        ])
        .env(ROOT, directory.path());
    let output = tokio::task::spawn_blocking(move || child.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .find_map(|line| {
            serde_json::from_str::<crab_metadata::plan_receipt::PlanReceipt>(line).ok()
        })
        .unwrap();
    assert!(matches!(receipt.commit,
        crab_metadata::plan_receipt::PlanCommit::RefJournal { transaction_id, .. }
        if transaction_id == transaction.id().unwrap()
    ));
    assert!(matches!(
        persisted
            .get_with_etag(&router.ref_journal_plan_receipt_path(&plan_id))
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn reachable_repo_objects_include_history_only_pack_objects() {
    use crate::metadata::manifest::{
        BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
        create_manifest, read_manifest, upload_segmented_bulk, write_manifest_cas,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    let old_pack_id = "c".repeat(64);
    let old_packs = vec![PackManifestEntry {
        pack_id: old_pack_id.clone(),
        size: 1024,
        content_hash: old_pack_id.clone(),
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }];
    let (old_shard_hash, _, old_shard_write) = compact_shard_index(1, &[]).unwrap();
    let (old_pack_hash, _, old_pack_write) = compact_pack_index(1, &old_packs).unwrap();
    upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: old_shard_write,
            pack_index: old_pack_write,
        },
    )
    .await
    .unwrap();
    let mut old = Manifest::default_for_repo("refs/heads/main");
    old.generation = 1;
    old.shard_index_hash = old_shard_hash;
    old.pack_index_hash = old_pack_hash;
    old.seal_git_validation();
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &old).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();

    let (new_shard_hash, _, new_shard_write) = compact_shard_index(2, &[]).unwrap();
    let (new_pack_hash, _, new_pack_write) = compact_pack_index(2, &[]).unwrap();
    upload_segmented_bulk(
        &store,
        &router,
        &BulkData {
            shard_index: new_shard_write,
            pack_index: new_pack_write,
        },
    )
    .await
    .unwrap();
    let mut current = old.clone();
    current.generation = 2;
    current.shard_index_hash = new_shard_hash;
    current.pack_index_hash = new_pack_hash;
    current.seal_git_validation();
    write_manifest_cas(&store, &router, &current, &etag)
        .await
        .unwrap();

    let (_, reachable) = reachable_repo_objects_from_manifest(&store, &router)
        .await
        .unwrap();

    assert!(reachable.contains(&format!("org/repo/packs/pack-{old_pack_id}.pack")));
    assert!(
        reachable
            .iter()
            .any(|path| path.contains("manifests/history/"))
    );
}

#[tokio::test]
async fn reachable_repo_objects_reject_corrupt_history() {
    use crate::metadata::manifest::{Manifest, create_manifest};
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    store
        .put(
            &router.repo_path(&format!(
                "manifests/history/{:020}-{}.json",
                0,
                "0".repeat(64)
            )),
            Bytes::from_static(b"corrupt"),
        )
        .await
        .unwrap();

    assert!(
        reachable_repo_objects_from_manifest(&store, &router)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn repo_remote_gc_retains_coordinator_protected_orphans() {
    use crate::metadata::manifest::{Manifest, create_manifest};
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use object_store::path::Path as ObjectPath;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_string());
    let manifest = Manifest::default_for_repo("refs/heads/main");
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();

    let protected_key = "org/repo/packs/pack-protected.pack";
    let free_key = "org/repo/packs/pack-free.pack";
    store
        .put(
            &ObjectPath::from(protected_key),
            Bytes::from_static(b"protected"),
        )
        .await
        .unwrap();
    store
        .put(&ObjectPath::from(free_key), Bytes::from_static(b"free"))
        .await
        .unwrap();

    let args = GcArgs {
        force: true,
        yes: true,
        ..GcArgs::default()
    };
    let protected: HashSet<String> = [protected_key.to_owned()].into_iter().collect();
    let cancel = CancellationToken::new();

    let outcome = run_repo_remote_gc_under_maintenance(
        &args,
        &store,
        &router,
        &protected,
        &cancel,
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap();

    assert_eq!(outcome.packs_deleted, 1);
    assert!(store.head(&ObjectPath::from(protected_key)).await.is_ok());
    assert!(matches!(
        store.head(&ObjectPath::from(free_key)).await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test]
async fn gc_writer_fence_blocks_destructive_repo_gc_but_not_preview() {
    use crate::metadata::manifest::{Manifest, create_manifest};
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use crab_coordination::{DEFAULT_GC_FENCE_TTL, GcFenceLease};
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    let writer =
        GcFenceLease::acquire_writer(store.inner(), router.repo_prefix(), DEFAULT_GC_FENCE_TTL)
            .await
            .unwrap();

    let error = run_repo_remote_gc_under_maintenance(
        &GcArgs::default(),
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CrabError::PushLockHeld { .. }));

    let preview = run_repo_remote_gc_under_maintenance(
        &GcArgs {
            dry_run: true,
            ..GcArgs::default()
        },
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(preview.dry_run);
    writer.release().await.unwrap();
}

#[tokio::test]
async fn capsule_protocol_gc_retains_visible_runs_and_fresh_orphans() {
    use bytes::Bytes;
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use object_store::memory::InMemory;
    use object_store::path::Path as ObjectPath;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/v2-gc".to_owned());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_view(
        &layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 8 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    let live = layout.capsule_path(view.capsule_run_pointers()[0].hash());
    let orphan = layout.capsule_path(&"f".repeat(64));
    store
        .put(
            &ObjectPath::from(orphan.to_string()),
            Bytes::from_static(b"orphan"),
        )
        .await
        .unwrap();

    let outcome = run_repo_remote_gc(
        &GcArgs {
            force: true,
            yes: true,
            ..GcArgs::default()
        },
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
    )
    .await
    .unwrap();

    assert_eq!(outcome.packs_deleted, 0);
    assert!(store.head(&live).await.is_ok());
    assert!(store.head(&orphan).await.is_ok());
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    assert!(root.record().root().gc_fence().is_none());
    let view = crab_read::capsule_protocol::open_view_from_root(
        &layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 8 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    assert_eq!(view.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
}

#[tokio::test]
async fn capsule_protocol_gc_retains_layered_checkpoint_history_and_sources() {
    use bytes::Bytes;
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleTransaction, LayeredCheckpoint, PackLayer,
        PointerCatalog,
    };
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/v2-layer-gc".to_owned());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    let captured = crab_read::capsule_protocol::open_view(
        &layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 8 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    let layer = PackLayer::build(
        &CapsuleGitPack::new(
            Bytes::from_static(b"PACK"),
            Bytes::from_static(b"index"),
            Bytes::from_static(b"reverse"),
            Bytes::from_static(b"locator"),
            "3".repeat(40),
            1,
        )
        .unwrap(),
    )
    .unwrap();
    let source = layer.source_descriptor().unwrap();
    let checkpoint = LayeredCheckpoint::build(
        captured.root().root().generation(),
        captured.root().digest(),
        vec![source],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let live_layer = layout.capsule_pack_layer_path(layer.hash());
    store.put(&live_layer, layer.bytes().clone()).await.unwrap();
    let root = crab_write::capsule_protocol::publish_ref_layered_checkpoint(
        &layout,
        captured.root_snapshot().clone(),
        &checkpoint,
        captured.refs().clone(),
        captured.peeled_refs().clone(),
        captured.visible_ref_transactions().clone(),
        captured.capsule_run_pointers().to_vec(),
    )
    .await
    .unwrap();
    let current_view = crab_read::capsule_protocol::open_view_from_root(
        &layout,
        root.clone(),
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 1024 * 1024,
            max_frontier_bytes: 8 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    let snapshot = current_view.git_snapshot().unwrap();
    assert_eq!(
        root.record().root().compacted_ref_transactions(),
        captured.visible_ref_transactions()
    );
    let history = root.record().root().history().unwrap();
    let history_path = layout.capsule_history_segment_path(history.hash());
    let run_path = layout.capsule_path(captured.capsule_run_pointers()[0].hash());
    let checkpoint_path = layout.capsule_checkpoint_path(checkpoint.hash());
    let orphans = [
        layout.capsule_pack_layer_path(&"f".repeat(64)),
        layout.capsule_checkpoint_path(&"e".repeat(64)),
        layout.capsule_path(&"a".repeat(64)),
        layout.capsule_history_segment_path(&"c".repeat(64)),
    ];
    for path in &orphans {
        store
            .put(path, Bytes::from_static(b"orphan"))
            .await
            .unwrap();
    }

    let protected_layer = layout.capsule_pack_layer_path(&"b".repeat(64));
    store
        .put(&protected_layer, Bytes::from_static(b"protected"))
        .await
        .unwrap();
    let protected = HashSet::from([protected_layer.to_string()]);
    let active_bytes = layer.bytes().len() as u64;
    let retained_bytes = captured.capsule_run_pointers()[0].size() + 9;
    for force in [false, true] {
        let preview = sweep_capsule_objects(
            &GcArgs {
                dry_run: true,
                force,
                ..GcArgs::default()
            },
            &layout,
            root.record().root(),
            &[],
            &snapshot.manifest,
            &protected,
            &CancellationToken::new(),
            SystemTime::now(),
            Duration::from_secs(3600),
            Instant::now(),
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            (
                preview.active_pack_bytes,
                preview.retained_history_pack_bytes,
                preview.grace_period_pack_bytes,
                preview.collectible_pack_bytes,
            ),
            (active_bytes, retained_bytes, 12, 0),
        );
        assert_eq!(preview.packs_deleted, 0);
    }

    let outcome = sweep_capsule_objects(
        &GcArgs::default(),
        &layout,
        root.record().root(),
        &[],
        &snapshot.manifest,
        &protected,
        &CancellationToken::new(),
        SystemTime::now() + Duration::from_secs(2 * 3600),
        Duration::from_secs(3600),
        Instant::now(),
        None,
        Default::default(),
    )
    .await
    .unwrap();

    assert_eq!(
        (
            outcome.active_pack_bytes,
            outcome.retained_history_pack_bytes,
            outcome.grace_period_pack_bytes,
            outcome.collectible_pack_bytes,
        ),
        (active_bytes, retained_bytes, 0, 12),
    );
    assert_eq!(outcome.packs_deleted, 4);
    for path in [
        live_layer,
        history_path,
        run_path,
        checkpoint_path,
        protected_layer,
    ] {
        assert!(store.head(&path).await.is_ok());
    }
    for path in orphans {
        assert!(matches!(
            store.head(&path).await,
            Err(CrabError::NotFound { .. })
        ));
    }
}

async fn write_browse_indexes(
    store: &crab_storage::Store,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    generation: u64,
    pack_index_hash: &str,
    git_validation_digest: &str,
    oid: [u8; 20],
    tree_oid: [u8; 20],
) -> (
    String,
    String,
    crab_metadata::split_commit_graph::SplitCommitGraph,
    u32,
) {
    use crab_metadata::path_state::{
        PathStateInput, PathStateMutation, append_path_state, upload_path_state,
    };
    use crab_metadata::split_commit_graph::{
        CommitGraphInput, append_split_commit_graph, load_split_commit_graph,
        upload_split_commit_graph,
    };
    let graph_write = append_split_commit_graph(
        None,
        generation,
        pack_index_hash.to_owned(),
        git_validation_digest.to_owned(),
        &[oid],
        vec![CommitGraphInput {
            oid,
            tree_oid,
            commit_time: i64::try_from(generation).unwrap(),
            parents: Vec::new(),
        }],
    )
    .unwrap()
    .unwrap();
    let graph_hash = graph_write.descriptor_hash.clone();
    upload_split_commit_graph(store, layout, &graph_write)
        .await
        .unwrap();
    let graph = load_split_commit_graph(
        store,
        layout,
        &graph_hash,
        crab_metadata::split_commit_graph::DEFAULT_MAX_SPLIT_COMMIT_GRAPH_BYTES,
    )
    .await
    .unwrap();
    let path_state = append_path_state(
        None,
        &graph,
        vec![PathStateInput {
            oid,
            first_parent: None,
            author: b"author".to_vec(),
            author_seconds: i64::try_from(generation).unwrap(),
            message: b"change".to_vec(),
            mutations: vec![PathStateMutation {
                path: b"file".to_vec(),
                present: true,
                reset: true,
            }],
        }],
    )
    .unwrap();
    let path_state_hash = path_state.descriptor_hash.clone();
    let commit_count = path_state.commit_count();
    upload_path_state(
        store,
        layout,
        &path_state,
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    (graph_hash, path_state_hash, graph, commit_count)
}

#[tokio::test]
async fn capsule_protocol_gc_retains_current_indexes_and_collects_stale_index_generations() {
    use crab_metadata::capsule_protocol::BrowseIndexes;
    use crab_metadata::git_object_locator::{
        GitObjectLocation, GitObjectLocator, GitPackInventoryEntry, PagedGitObjectIndex,
        PagedGitObjectIndexWrite,
    };
    use crab_metadata::path_state::publish_path_state_checkpoint;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/gc-derived-indexes".to_owned());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let mut manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
    manifest.generation = root.record().root().generation();
    let pack_id = crab_xet::hash::MerkleHash::from([8; 32]);
    let inventory = GitPackInventoryEntry {
        pack_id,
        object_count: 1,
        pack_size: 42,
    };
    let pack_index_hash = |generation| {
        crab_metadata::manifests::compact_pack_index(
            generation,
            &[crab_metadata::manifests::PackManifestEntry {
                pack_id: pack_id.to_string(),
                content_hash: pack_id.to_string(),
                size: 42,
                object_count: 1,
                ref_tips: Vec::new(),
            }],
        )
        .unwrap()
        .0
    };
    manifest.pack_index_hash = pack_index_hash(manifest.generation);
    manifest.seal_git_validation();
    let state_digest = "a".repeat(64);
    let physical_entries = [(
        [7; 20],
        GitObjectLocator {
            ordinal: 0,
            pack_id,
            location: GitObjectLocation {
                pack_offset: 12,
                entry_len: 10,
                crc32: 0,
            },
            metadata: Default::default(),
        },
    )];
    let physical =
        PagedGitObjectIndexWrite::build(&state_digest, &manifest, &[inventory], &physical_entries)
            .unwrap();
    let physical_hash = physical.upload(store.as_storage(), &layout).await.unwrap();
    let physical_reader = PagedGitObjectIndex::load(
        store.as_storage(),
        &layout,
        &physical_hash,
        &state_digest,
        &manifest,
        128 * 1024,
    )
    .await
    .unwrap();
    let physical_body = physical_reader.body_path().clone();
    let (current_graph_hash, current_path_state_hash, current_graph, current_count) =
        write_browse_indexes(
            store.as_storage(),
            &layout,
            manifest.generation,
            &manifest.pack_index_hash,
            &manifest.git_validation_digest,
            [3; 20],
            [4; 20],
        )
        .await;
    publish_path_state_checkpoint(
        store.as_storage(),
        &layout,
        &current_graph,
        &current_path_state_hash,
        current_count,
        None,
    )
    .await
    .unwrap();
    let page = |message: &[u8]| {
        crab_metadata::capsule_protocol::FirstPage::new(
            "03".repeat(20),
            vec![crab_metadata::capsule_protocol::FirstPageEntry {
                path: b"file".to_vec(),
                oid: "04".repeat(20),
                mode: 0o100644,
                commit: 0,
            }],
            vec![crab_metadata::capsule_protocol::FirstPageCommit {
                oid: "03".repeat(20),
                author: b"author".to_vec(),
                author_seconds: 1,
                message: message.to_vec(),
            }],
        )
        .unwrap()
    };
    let first_page_hash =
        crab_metadata::capsule_protocol::store_first_page(&layout, &page(b"change"))
            .await
            .unwrap();
    // Stored but never named by a record, as after a failed publication.
    let unnamed_page_hash =
        crab_metadata::capsule_protocol::store_first_page(&layout, &page(b"unnamed"))
            .await
            .unwrap();
    let graph_ready = BrowseIndexes::new(state_digest.clone(), current_graph_hash.clone(), None)
        .unwrap()
        .with_object_index(physical_hash.clone())
        .unwrap();
    let mut index_etag = None;
    // Production publishes graph readiness, then the early first page, then
    // complete path state, retaining each record before it becomes current.
    for (named_first_page, indexes) in [
        (false, graph_ready.clone()),
        (
            true,
            graph_ready
                .with_first_page(first_page_hash.clone())
                .unwrap(),
        ),
        (
            true,
            BrowseIndexes::new(
                state_digest.clone(),
                current_graph_hash.clone(),
                Some(current_path_state_hash.clone()),
            )
            .unwrap()
            .with_object_index(physical_hash.clone())
            .unwrap(),
        ),
    ] {
        crab_metadata::capsule_protocol::retain_browse_indexes(
            &layout,
            &indexes,
            manifest.generation,
            None,
            &[],
        )
        .await
        .unwrap();
        let index_path = layout.capsule_browse_indexes_path();
        let bytes = indexes.encode().unwrap();
        index_etag = Some(match index_etag {
            Some(etag) => store.update(&index_path, bytes, etag).await.unwrap(),
            None => store
                .create_strict_with_etag(&index_path, bytes)
                .await
                .unwrap(),
        });
        let preview = repository_gc::plan(
            &layout,
            repository_gc::Snapshot {
                root: root.record().root(),
                capsule_runs: &[],
                manifest: &manifest,
                protected_keys: &HashSet::new(),
                snapshot_at: SystemTime::now() + Duration::from_secs(7200),
                grace_period: MIN_GRACE_PERIOD,
                reader_retirement_time: None,
                additional_objects: Vec::new(),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap()
        .preview();
        // Both uploaded first pages start as orphaned, then readiness
        // pins the named page without dropping the graph or its layers.
        assert_eq!(
            preview.derived_objects,
            if named_first_page { 1 } else { 2 }
        );
    }

    let stale_git_validation_digest = "f".repeat(64);
    let mut stale_manifest = manifest.clone();
    stale_manifest.generation += 1;
    stale_manifest.pack_index_hash = pack_index_hash(stale_manifest.generation);
    stale_manifest.git_validation_digest = stale_git_validation_digest.clone();
    let stale_physical = PagedGitObjectIndexWrite::build(
        &"f".repeat(64),
        &stale_manifest,
        &[inventory],
        &physical_entries,
    )
    .unwrap();
    let stale_physical_hash = stale_physical
        .upload(store.as_storage(), &layout)
        .await
        .unwrap();
    let stale_physical_reader = PagedGitObjectIndex::load(
        store.as_storage(),
        &layout,
        &stale_physical_hash,
        &"f".repeat(64),
        &stale_manifest,
        128 * 1024,
    )
    .await
    .unwrap();
    // Rebinding unchanged physical entries shares the immutable body; an
    // obsolete descriptor must not make that current body's pages collectible.
    assert_eq!(stale_physical_reader.body_path(), &physical_body);
    let (stale_graph_hash, stale_path_state_hash, stale_graph, stale_count) = write_browse_indexes(
        store.as_storage(),
        &layout,
        manifest.generation + 1,
        &"f".repeat(64),
        &stale_git_validation_digest,
        [5; 20],
        [6; 20],
    )
    .await;
    publish_path_state_checkpoint(
        store.as_storage(),
        &layout,
        &stale_graph,
        &stale_path_state_hash,
        stale_count,
        None,
    )
    .await
    .unwrap();

    let current_graph_descriptor = layout.bulk_manifest_path("commit-graph", &current_graph_hash);
    let current_graph_layer = layout.repo_path(&current_graph.descriptor.layers[0].path);
    let current_path_state_descriptor =
        layout.bulk_manifest_path("path-state", &current_path_state_hash);
    let current_path_state = crab_metadata::path_state::load_path_state_descriptor(
        store.as_storage(),
        &layout,
        &current_path_state_hash,
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let current_path_state_layer = layout.repo_path(&current_path_state.layers[0].path);
    let current_checkpoint = layout.repo_path(
        &crab_metadata::path_state::path_state_checkpoint_path(&manifest.git_validation_digest),
    );
    let stale_graph_descriptor = layout.bulk_manifest_path("commit-graph", &stale_graph_hash);
    let stale_graph_layer = layout.repo_path(&stale_graph.descriptor.layers[0].path);
    let stale_path_state_descriptor =
        layout.bulk_manifest_path("path-state", &stale_path_state_hash);
    let stale_path_state = crab_metadata::path_state::load_path_state_descriptor(
        store.as_storage(),
        &layout,
        &stale_path_state_hash,
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let stale_path_state_layer = layout.repo_path(&stale_path_state.layers[0].path);
    let stale_checkpoint = layout.repo_path(
        &crab_metadata::path_state::path_state_checkpoint_path(&stale_git_validation_digest),
    );
    let current_indexes = [
        layout.bulk_manifest_path("git-object-index", &physical_hash),
        layout.bulk_manifest_path("first-page", &first_page_hash),
        physical_body,
        current_graph_descriptor.clone(),
        current_graph_layer.clone(),
        current_path_state_descriptor.clone(),
        current_path_state_layer.clone(),
        current_checkpoint.clone(),
    ];
    let stale_indexes = [
        layout.bulk_manifest_path("git-object-index", &stale_physical_hash),
        layout.bulk_manifest_path("first-page", &unnamed_page_hash),
        stale_graph_descriptor.clone(),
        stale_graph_layer.clone(),
        stale_path_state_descriptor.clone(),
        stale_path_state_layer.clone(),
        stale_checkpoint.clone(),
    ];
    for path in current_indexes.iter().chain(stale_indexes.iter()) {
        assert!(store.head(path).await.is_ok(), "expected object at {path}");
    }

    let preview = sweep_capsule_objects(
        &GcArgs {
            dry_run: true,
            ..GcArgs::default()
        },
        &layout,
        root.record().root(),
        &[],
        &manifest,
        &HashSet::new(),
        &CancellationToken::new(),
        SystemTime::now(),
        Duration::from_secs(3600),
        Instant::now(),
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(preview.derived_index_objects_deleted, 0);

    let outcome = sweep_capsule_objects(
        &GcArgs::default(),
        &layout,
        root.record().root(),
        &[],
        &manifest,
        &HashSet::new(),
        &CancellationToken::new(),
        SystemTime::now() + Duration::from_secs(2 * 3600),
        Duration::from_secs(3600),
        Instant::now(),
        None,
        Default::default(),
    )
    .await
    .unwrap();

    for path in current_indexes {
        assert!(store.head(&path).await.is_ok());
    }
    // Authenticated pages live inside the layer marked by both readiness
    // and construction roots; sweeping other generations must retain them.
    let reader = crab_metadata::path_state::PathStateReader::load(
        store.as_storage(),
        &layout,
        &current_path_state_hash,
        crab_metadata::split_commit_graph::CommitGraphView::Materialized(&current_graph),
        crab_metadata::path_state::DEFAULT_MAX_PATH_STATE_BYTES,
    )
    .await
    .unwrap();
    let attribution = reader
        .latest(
            store.as_storage(),
            crab_metadata::split_commit_graph::CommitGraphView::Materialized(&current_graph),
            &[3; 20],
            &[b"file"],
        )
        .await
        .unwrap();
    assert_eq!(attribution[0].oid, [3; 20]);
    // Open afresh after sweeping: a cached page would conceal accidental deletion.
    let physical_reader = PagedGitObjectIndex::load(
        store.as_storage(),
        &layout,
        &physical_hash,
        &state_digest,
        &manifest,
        128 * 1024,
    )
    .await
    .unwrap();
    let locations = physical_reader
        .lookup(
            store.as_storage(),
            &[[7; 20]],
            &crab_metadata::shared_collections::SharedMap::from_iter([(pack_id, inventory)]),
        )
        .await
        .unwrap();
    assert_eq!(locations, vec![Some(physical_entries[0].1)]);
    for path in stale_indexes {
        let head = store.head(&path).await;
        assert!(
            matches!(head, Err(CrabError::NotFound { .. })),
            "expected stale index object to be deleted at {path}: {head:?}"
        );
    }
    assert_eq!(outcome.packs_deleted, 0);
    assert_eq!(outcome.derived_index_objects_deleted, 7);
}

#[tokio::test]
async fn resumed_delete_retains_recreated_object_inside_grace_period() {
    use std::sync::Arc;

    use bytes::Bytes;
    use object_store::memory::InMemory;

    use crate::storage::store::Store;

    let store = Store::new(Arc::new(InMemory::new()));
    let key = "repo/packs/recreated.pack";
    let path = ObjectPath::from(key);
    store.put(&path, Bytes::from_static(b"old")).await.unwrap();
    let original = store.head(&path).await.unwrap();

    let snapshot_at = SystemTime::now();
    let mut journal = journal::GcRunJournal::start(
        store.clone(),
        "repo",
        "repo",
        "repo",
        snapshot_at,
        Duration::from_secs(3600),
        false,
    )
    .await
    .unwrap();
    journal.set_root_identity("root").await.unwrap();
    journal
        .plan(&[ObjectMeta {
            key: key.to_owned(),
            size: original.size,
            last_modified: snapshot_at - Duration::from_secs(7200),
            e_tag: original.e_tag,
            version: original.version,
            storage_class: None,
            transitioned_at: None,
        }])
        .await
        .unwrap();

    // Model a crash after the provider accepted DELETE but before the
    // journal outcome advanced. A writer may then recreate the same key.
    store.delete(&path).await.unwrap();
    store.put(&path, Bytes::from_static(b"new")).await.unwrap();

    let mut outcome = GcOutcome::default();
    let deleter = StoreObjectDeleter::new(store.clone());
    let seal = crate::maintenance::GcSweepLease::acquire(&store, "repo", &CancellationToken::new())
        .await
        .unwrap();
    journal.seal_fence_epoch(seal.epoch()).await.unwrap();
    seal.release().await.unwrap();
    let delete_outcome = execute_journaled_deletes(
        &mut journal,
        &CancellationToken::new(),
        1,
        &deleter,
        &mut outcome,
        None,
        Some((&store, "repo")),
    )
    .await;

    assert!(delete_outcome.first_error.is_none());
    assert!(store.head(&path).await.is_ok());
}

// --- GC compaction (Task 8.5) ---

#[tokio::test]
async fn gc_compaction_reduces_bulk_list_size() {
    use crate::metadata::manifest::{
        BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
        create_manifest, read_bulk_pack_list, read_bulk_shard_list, read_manifest,
        upload_segmented_bulk,
    };
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/repo".to_string());

    // Create a manifest with 3 shards and 2 packs.
    let shard_hashes = vec!["a".repeat(64), "b".repeat(64), "c".repeat(64)];
    let pack_1 = "d".repeat(64);
    let pack_2 = "e".repeat(64);
    let packs = vec![
        PackManifestEntry {
            pack_id: pack_1.clone(),
            size: 1024,
            content_hash: pack_1.clone(),
            ref_tips: vec!["a".repeat(40)],
            object_count: 1,
        },
        PackManifestEntry {
            pack_id: pack_2.clone(),
            size: 2048,
            content_hash: pack_2.clone(),
            ref_tips: vec!["b".repeat(40)],
            object_count: 2,
        },
    ];
    let (shard_hash, _shard_index, shard_write) = compact_shard_index(1, &shard_hashes).unwrap();
    let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).unwrap();
    let bulk = BulkData {
        shard_index: shard_write,
        pack_index: pack_write,
    };

    upload_segmented_bulk(&store, &router, &bulk).await.unwrap();

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.shard_index_hash = shard_hash;
    manifest.pack_index_hash = pack_hash;
    manifest.generation = 1;
    manifest.seal_git_validation();
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();

    // Compact: only keep shard "a" and pack "pack_1".
    let reachable_shards: HashSet<String> = ["a".repeat(64)].into_iter().collect();
    let reachable_packs: HashSet<String> = [pack_1.clone()].into_iter().collect();

    let result = compact_bulk_lists(&store, &router, &reachable_shards, &reachable_packs)
        .await
        .unwrap();

    assert!(result.manifest_updated);
    assert_eq!(result.shards_removed, 2); // removed "b" and "c"
    assert_eq!(result.packs_removed, 1); // removed "pack_2"

    // Verify the manifest now points to smaller bulk lists.
    let (new_manifest, _etag) = read_manifest(&store, &router).await.unwrap();
    let new_shards = read_bulk_shard_list(&store, &router, &new_manifest.shard_index_hash)
        .await
        .unwrap();
    assert_eq!(new_shards.len(), 1);
    assert_eq!(new_shards[0], "a".repeat(64));

    let new_packs = read_bulk_pack_list(&store, &router, &new_manifest.pack_index_hash)
        .await
        .unwrap();
    assert_eq!(new_packs.len(), 1);
    assert_eq!(new_packs[0].pack_id, pack_1);
}
