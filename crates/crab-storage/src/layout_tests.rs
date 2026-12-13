use super::*;

#[derive(Clone, Default)]
struct TestStore {
    scope: Option<StorageScope>,
}

impl StorageScopeProvider for TestStore {
    fn storage_scope(&self) -> Option<&StorageScope> {
        self.scope.as_ref()
    }
}

fn test_layout() -> StoreLayout<TestStore> {
    StoreLayout::new(TestStore::default(), "org/models".to_string())
}

#[test]
fn global_path_routes_to_crab_prefix() {
    let layout = test_layout();
    let hash = format!("ab{}", "1".repeat(62));
    let path = layout.global_path("xorbs", &hash);
    assert_eq!(path.as_ref(), format!(".crab/xorbs/ab/{hash}"));
}

#[test]
fn repo_path_routes_to_repo_prefix() {
    let layout = test_layout();
    let path = layout.repo_path("refs/heads/main");
    assert_eq!(path.as_ref(), "org/models/refs/heads/main");
}

#[test]
fn table_paths_stay_inside_repository_prefix() {
    let layout = test_layout();
    assert_eq!(
        layout
            .table_path("t/metadata/00000-a.metadata.json")
            .as_ref(),
        "org/models/tables/t/metadata/00000-a.metadata.json"
    );
    assert_eq!(layout.table_path("").as_ref(), "org/models/tables");
}

#[test]
fn capsule_protocol_paths_stay_inside_repository_prefix() {
    let layout = test_layout();
    let hash = format!("ab{}", "1".repeat(62));

    assert_eq!(layout.capsule_root_path().as_ref(), "org/models/v2/root");
    assert_eq!(
        layout.capsule_path(&hash).as_ref(),
        format!("org/models/v2/capsules/ab/{hash}")
    );
    assert_eq!(
        layout.capsule_checkpoint_path(&hash).as_ref(),
        format!("org/models/v2/checkpoints/ab/{hash}")
    );
    assert_eq!(
        layout.capsule_pack_layer_path(&hash).as_ref(),
        format!("org/models/v2/pack-layers/ab/{hash}")
    );
    assert_eq!(
        layout.capsule_history_segment_path(&hash).as_ref(),
        format!("org/models/v2/history/ab/{hash}")
    );
    assert_eq!(
        layout.capsule_ref_heads_prefix().as_ref(),
        "org/models/v2/refs/heads"
    );
    assert_eq!(
        layout.capsule_ref_head_path("deadbeef").as_ref(),
        "org/models/v2/refs/heads/deadbeef.json"
    );
    assert_eq!(
        layout.capsule_transactions_prefix().as_ref(),
        "org/models/v2/transactions/records"
    );
    assert_eq!(
        layout.capsule_transaction_path(&hash).as_ref(),
        format!("org/models/v2/transactions/records/{hash}.json")
    );
    assert_eq!(
        layout.capsule_committed_transactions_prefix().as_ref(),
        "org/models/v2/transactions/committed"
    );
    assert_eq!(
        layout.capsule_committed_transaction_path(&hash).as_ref(),
        format!("org/models/v2/transactions/committed/{hash}.json")
    );
    assert_eq!(
        layout.capsule_plan_intent_path(&hash).as_ref(),
        format!("org/models/v2/plans/{hash}/intent.json")
    );
    assert_eq!(
        layout.capsule_plan_receipt_path(&hash).as_ref(),
        format!("org/models/v2/plans/{hash}/terminal.json")
    );
}

#[test]
fn classify_content_addressed_kinds_as_global() {
    assert_eq!(
        StoreLayout::<TestStore>::classify("xorbs"),
        ObjectType::Global
    );
    assert_eq!(
        StoreLayout::<TestStore>::classify("shards"),
        ObjectType::Global
    );
}

#[test]
fn classify_mutable_kinds_as_repo_local() {
    assert_eq!(
        StoreLayout::<TestStore>::classify("refs"),
        ObjectType::RepoLocal
    );
    assert_eq!(
        StoreLayout::<TestStore>::classify("manifests"),
        ObjectType::RepoLocal
    );
    assert_eq!(
        StoreLayout::<TestStore>::classify("packs"),
        ObjectType::RepoLocal
    );
    assert_eq!(
        StoreLayout::<TestStore>::classify("locks"),
        ObjectType::RepoLocal
    );
}

#[test]
fn xorb_path_uses_hex_hash() {
    let layout = test_layout();
    let hash = "a".repeat(64);
    let path = layout.xorb_path(&hash);
    assert_eq!(path.as_ref(), format!(".crab/xorbs/aa/{hash}"));
}

#[test]
fn shard_path_uses_hex_hash() {
    let layout = test_layout();
    let hash = "b".repeat(64);
    let path = layout.shard_path(&hash);
    assert_eq!(path.as_ref(), format!(".crab/shards/bb/{hash}"));
}

#[test]
fn content_path_parser_requires_matching_lowercase_fanout() {
    let hash = format!("ab{}", "3".repeat(62));

    assert_eq!(
        content_hash_from_path(&format!(".crab/xorbs/ab/{hash}"), "xorbs"),
        Some(hash.as_str())
    );
    assert!(content_hash_from_path(&format!(".crab/xorbs/ac/{hash}"), "xorbs").is_none());
    assert!(content_hash_from_path(&format!(".crab/xorbs/AB/{hash}"), "xorbs").is_none());
    assert!(content_hash_from_path(&format!(".crab/xorbs/ab/{hash}"), "shards").is_none());
    assert!(content_hash_from_path(&format!(".crab/xorbs/{hash}"), "xorbs").is_none());
}

#[test]
fn manifest_path_is_per_repo() {
    let layout = test_layout();
    assert_eq!(layout.manifest_path().as_ref(), "org/models/manifest");
}

#[test]
fn replica_discovery_path_is_per_repo() {
    let layout = test_layout();
    assert_eq!(
        layout.replica_discovery_path().as_ref(),
        "org/models/metadata/replica-discovery.json"
    );
}

#[test]
fn manifest_history_paths_are_stable_and_sortable() {
    let layout = test_layout();
    let digest = "a".repeat(64);

    assert_eq!(
        layout.manifest_history_prefix().as_ref(),
        "org/models/manifests/history"
    );
    assert_eq!(
        layout.manifest_history_generation_prefix(42).as_ref(),
        "org/models/manifests/history/00000000000000000042-"
    );
    assert_eq!(
        layout.manifest_history_path(42, &digest).as_ref(),
        format!("org/models/manifests/history/00000000000000000042-{digest}.json")
    );
}

#[test]
fn ref_journal_plan_paths_are_versioned_and_repo_local() {
    let layout = test_layout();
    let plan_id = "d".repeat(64);

    assert_eq!(
        layout.ref_journal_plan_attempts_prefix(&plan_id).as_ref(),
        format!("org/models/refs/journal/plans/v1/{plan_id}/attempts")
    );
    assert_eq!(
        layout.ref_journal_plan_intent_path(&plan_id, 7).as_ref(),
        format!("org/models/refs/journal/plans/v1/{plan_id}/attempts/00000007.json")
    );
    assert_eq!(
        layout.ref_journal_plan_receipt_path(&plan_id).as_ref(),
        format!("org/models/refs/journal/plans/v1/{plan_id}/terminal.json")
    );
}

#[test]
fn bulk_manifest_path_builds_correct_key() {
    let layout = test_layout();
    let path = layout.bulk_manifest_path("shard-list", "deadbeef1234");
    assert_eq!(
        path.as_ref(),
        "org/models/manifests/shard-list-deadbeef1234"
    );
}

#[test]
fn bulk_manifest_path_works_for_pack_list() {
    let layout = test_layout();
    let path = layout.bulk_manifest_path("pack-list", "cafebabe5678");
    assert_eq!(path.as_ref(), "org/models/manifests/pack-list-cafebabe5678");
}

#[test]
fn pack_paths_are_repo_local() {
    let layout = test_layout();
    let pack_id = "a".repeat(64);

    assert_eq!(
        layout.pack_path(&pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.pack")
    );
    assert_eq!(
        layout.pack_index_path(&pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.idx")
    );
    assert_eq!(
        layout.pack_reverse_index_path(&pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.rev")
    );
    assert_eq!(
        layout.pack_metadata_path(&pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.meta")
    );
    assert_eq!(
        layout.pack_kind_metadata_path(&pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.kinds")
    );
    assert_eq!(
        layout.ref_journal_recovery_pack_path(&pack_id).as_ref(),
        format!("org/models/refs/journal/recovery/v1/{pack_id}.pack")
    );
    assert_eq!(
        layout.pack_origin_receipt_path(&pack_id).as_ref(),
        format!("org/models/metadata/pack-origin/{pack_id}.json")
    );
}

#[test]
fn generated_pack_paths_are_request_and_content_addressed() {
    let layout = test_layout();
    let request = format!("ab{}", "1".repeat(62));
    let content = format!("cd{}", "2".repeat(62));

    assert_eq!(
        layout.generated_pack_artifact_path(&content).as_ref(),
        format!("org/models/generated-packs/v1/artifacts/cd/{content}.pack")
    );
    assert_eq!(
        layout.generated_pack_descriptor_path(&request).as_ref(),
        format!("org/models/generated-packs/v1/requests/ab/{request}.json")
    );
}

#[test]
fn repo_pack_paths_work_without_layout_instance() {
    let pack_id = "b".repeat(64);

    assert_eq!(
        repo_pack_path("org/models", &pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.pack")
    );
    assert_eq!(
        repo_pack_index_path("org/models", &pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.idx")
    );
    assert_eq!(
        repo_pack_reverse_index_path("org/models", &pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.rev")
    );
    assert_eq!(
        repo_pack_metadata_path("org/models", &pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.meta")
    );
    assert_eq!(
        repo_pack_kind_metadata_path("org/models", &pack_id).as_ref(),
        format!("org/models/packs/pack-{pack_id}.kinds")
    );
}

#[test]
fn ref_registry_path_is_global() {
    let layout = test_layout();
    assert_eq!(layout.ref_registry_path().as_ref(), ".crab/ref-registry");
}

#[test]
fn layout_descriptor_is_repo_local() {
    let layout = test_layout();
    assert_eq!(
        layout.layout_descriptor_path().as_ref(),
        "org/models/layout"
    );
}

#[test]
fn store_accessor_returns_inner_store() {
    let layout = test_layout();
    let _store = layout.store();
}

#[test]
fn repo_prefix_accessor() {
    let layout = test_layout();
    assert_eq!(layout.repo_prefix(), "org/models");
}

#[test]
fn scoped_store_routes_repo_and_global_objects_to_view_prefix() {
    let scope_hash = "a".repeat(64);
    let view_prefix = format!("org/models/acl-views/v1/{scope_hash}/7-deadbeef");
    let store = TestStore {
        scope: Some(StorageScope {
            repo_prefix: view_prefix.clone(),
            global_prefix: format!("{view_prefix}/.crab"),
            source_repo: "org/models".to_owned(),
            scope_hash,
        }),
    };
    let layout = StoreLayout::new(store, "org/models".to_owned());
    let hash = "c".repeat(64);

    assert_eq!(layout.repo_prefix(), view_prefix);
    assert_eq!(layout.global_prefix(), format!("{view_prefix}/.crab"));
    assert_eq!(
        layout.manifest_path().as_ref(),
        format!("{view_prefix}/manifest")
    );
    assert!(
        layout
            .xorb_path(&hash)
            .as_ref()
            .starts_with(&format!("{view_prefix}/.crab/xorbs/cc/"))
    );
    assert_eq!(
        layout.ref_registry_path().as_ref(),
        format!("{view_prefix}/.crab/ref-registry")
    );
}

#[test]
fn explicit_global_prefix_routes_service_built_view_objects() {
    let view_prefix = "org/models/acl-views/v1/scope/7-deadbeef".to_owned();
    let layout = StoreLayout::with_global_prefix(
        TestStore::default(),
        view_prefix.clone(),
        format!("{view_prefix}/.crab"),
    );
    let hash = "d".repeat(64);

    assert_eq!(layout.repo_prefix(), view_prefix);
    assert_eq!(layout.global_prefix(), format!("{view_prefix}/.crab"));
    assert!(
        layout
            .xorb_path(&hash)
            .as_ref()
            .starts_with(&format!("{view_prefix}/.crab/xorbs/dd/"))
    );
    assert!(
        layout
            .shard_path(&hash)
            .as_ref()
            .starts_with(&format!("{view_prefix}/.crab/shards/dd/"))
    );
}
