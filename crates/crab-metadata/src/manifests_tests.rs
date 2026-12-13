use super::*;

fn valid_pack_entry() -> PackManifestEntry {
    PackManifestEntry {
        pack_id: "a".repeat(64),
        size: 42,
        content_hash: "a".repeat(64),
        ref_tips: vec!["b".repeat(40)],
        object_count: 3,
    }
}

fn segment_ref(kind: SegmentKind, records: u64) -> segmented::SegmentRef {
    let hash = "c".repeat(64);
    segmented::SegmentRef {
        path: segmented::segment_relative_path(kind, &hash),
        hash,
        generation: 1,
        records,
        bytes: 100,
        snapshot: false,
    }
}

#[test]
fn default_pack_list_is_generation_zero() {
    let m: PackList = PackList::default();
    assert_eq!(m.generation, 0);
    assert!(m.entries.is_empty());
}

#[test]
fn shard_list_serialize_deserialize_round_trip() {
    let m = ShardList {
        generation: 42,
        entries: vec!["abc123".to_string(), "def456".to_string()],
    };
    let json = serde_json::to_string(&m).unwrap();
    let parsed: ShardList = serde_json::from_str(&json).unwrap();
    assert_eq!(m, parsed);
}

#[test]
fn empty_pack_list_serializes_cleanly() {
    let m: PackList = PackList::default();
    let json = serde_json::to_string(&m).unwrap();
    assert!(json.contains("\"generation\":0"));
    assert!(json.contains("\"entries\":[]"));
}

#[test]
fn pack_entry_without_filter_tips() {
    let entry = PackEntry::new("abc123", 1024, Vec::new());
    assert_eq!(entry.pack_id, "abc123");
    assert_eq!(entry.size, 1024);
    assert!(entry.ref_tips.is_empty());
}

#[test]
fn pack_entry_with_ref_tips_constructor() {
    let entry = PackEntry::new(
        "def456",
        2048,
        vec!["tip_a".to_string(), "tip_b".to_string()],
    );
    assert_eq!(entry.pack_id, "def456");
    assert_eq!(entry.size, 2048);
    assert_eq!(
        entry.ref_tips,
        vec!["tip_a".to_string(), "tip_b".to_string()]
    );
}

#[test]
fn pack_list_round_trip_with_ref_tips() {
    let m = PackList {
        generation: 5,
        entries: vec![
            PackEntry::new("pack1", 100, vec!["sha_a".to_string()]),
            PackEntry::new("pack2", 200, Vec::new()),
        ],
    };
    let json = serde_json::to_string(&m).unwrap();
    let parsed: PackList = serde_json::from_str(&json).unwrap();
    assert_eq!(m, parsed);
}

#[test]
fn canonical_pack_entry_serializes_empty_ref_tips() {
    let entry = PackEntry::new("abc", 512, Vec::new());
    let json = serde_json::to_string(&entry).unwrap();
    assert!(json.contains("\"ref_tips\":[]"));
}

#[test]
fn pack_entry_without_ref_tips_is_rejected() {
    let json = r#"{"pack_id":"old_pack","size":4096}"#;
    assert!(serde_json::from_str::<PackEntry>(json).is_err());
}

#[test]
fn default_manifest_is_generation_zero() {
    let manifest = Manifest::default_for_repo("refs/heads/main");

    assert_eq!(manifest.version, MANIFEST_VERSION);
    assert_eq!(manifest.generation, 0);
    assert_eq!(manifest.head, "refs/heads/main");
    assert!(manifest.refs.is_empty());
    assert!(manifest.peeled_refs.is_empty());
}

#[test]
fn manifest_ref_serialization_is_deterministic() {
    let mut first = Manifest::default_for_repo("refs/heads/main");
    first.refs.insert("refs/heads/z".into(), "z".repeat(40));
    first.refs.insert("refs/heads/a".into(), "a".repeat(40));

    let json = serde_json::to_string(&first).unwrap();
    let a = json.find("refs/heads/a").unwrap();
    let z = json.find("refs/heads/z").unwrap();

    assert!(a < z);
}

#[test]
fn manifest_serialization_includes_empty_peeled_refs() {
    let manifest = Manifest::default_for_repo("refs/heads/main");

    let json = serde_json::to_value(manifest).unwrap();

    assert_eq!(json["peeled_refs"], serde_json::json!({}));
}

#[test]
fn manifest_payload_validation_accepts_default_manifest() {
    validate_manifest_payload(&Manifest::default_for_repo("refs/heads/main")).unwrap();
}

#[test]
fn manifest_decode_requires_git_validation_digest() {
    let manifest = Manifest::default_for_repo("refs/heads/main");
    let mut json = serde_json::to_value(manifest).unwrap();
    json.as_object_mut()
        .unwrap()
        .remove("git_validation_digest");

    assert!(serde_json::from_value::<Manifest>(json).is_err());
}

#[test]
fn manifest_without_unpublished_path_state_decodes_as_not_indexed() {
    let manifest = Manifest::default_for_repo("refs/heads/main");
    let mut json = serde_json::to_value(manifest).unwrap();
    json.as_object_mut().unwrap().remove("path_state_hash");

    let decoded = serde_json::from_value::<Manifest>(json).unwrap();

    assert!(decoded.path_state_hash.is_none());
}

#[test]
fn git_validation_digest_binds_complete_git_state() {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest
        .refs
        .insert("refs/heads/main".into(), "a".repeat(40));
    manifest
        .peeled_refs
        .insert("refs/tags/v1".into(), "b".repeat(40));
    manifest.pack_index_hash = "c".repeat(64);
    manifest.seal_git_validation();
    validate_manifest_payload(&manifest).unwrap();

    let mut mutations = Vec::new();
    let mut changed = manifest.clone();
    changed.generation += 1;
    mutations.push(changed);
    let mut changed = manifest.clone();
    changed.head = "refs/heads/other".into();
    mutations.push(changed);
    let mut changed = manifest.clone();
    changed.refs.insert("refs/heads/dev".into(), "d".repeat(40));
    mutations.push(changed);
    let mut changed = manifest.clone();
    changed
        .peeled_refs
        .insert("refs/tags/v2".into(), "e".repeat(40));
    mutations.push(changed);
    let mut changed = manifest;
    changed.pack_index_hash = "f".repeat(64);
    mutations.push(changed);

    for mut changed in mutations {
        assert!(validate_manifest_payload(&changed).is_err());
        changed.seal_git_validation();
        if changed.refs.contains_key(&changed.head) {
            validate_manifest_payload(&changed).unwrap();
        }
    }
}

#[test]
fn manifest_payload_validation_rejects_malformed_fields() {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest
        .refs
        .insert("refs/heads/main".into(), "a".repeat(40));
    manifest.shard_index_hash = "b".repeat(64);
    manifest.pack_index_hash = "c".repeat(64);

    let mut bad_version = manifest.clone();
    bad_version.version = MANIFEST_VERSION + 1;
    assert!(validate_manifest_payload(&bad_version).is_err());

    let mut bad_ref = manifest.clone();
    bad_ref
        .refs
        .insert("refs/heads/dev".into(), "not-a-sha".into());
    assert!(validate_manifest_payload(&bad_ref).is_err());

    let mut bad_head = manifest.clone();
    bad_head.head = "refs/tags/missing".into();
    bad_head.seal_git_validation();
    assert!(validate_manifest_payload(&bad_head).is_err());

    let mut bad_index_hash = manifest;
    bad_index_hash.pack_index_hash = "bad-index".into();
    assert!(validate_manifest_payload(&bad_index_hash).is_err());
}

#[test]
fn sealed_manifests_allow_unborn_branches_with_existing_refs() {
    for name in ["refs/tags/v1", "refs/heads/other"] {
        let mut manifest = Manifest::default_for_repo("refs/heads/unborn");
        manifest.refs.insert(name.into(), "a".repeat(40));
        manifest.seal_git_validation();
        validate_manifest_payload(&manifest).unwrap();
    }
}

#[test]
fn pack_manifest_entry_round_trips() {
    let entry = PackManifestEntry {
        pack_id: "pack-1".to_owned(),
        size: 42,
        content_hash: "a".repeat(64),
        ref_tips: vec!["b".repeat(40)],
        object_count: 3,
    };

    let json = serde_json::to_string(&entry).unwrap();
    let parsed: PackManifestEntry = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed, entry);
}

#[test]
fn pack_manifest_entry_validation_accepts_content_addressed_pack() {
    let entry = valid_pack_entry();

    validate_pack_manifest_entry(&entry).unwrap();
}

#[test]
fn pack_manifest_entry_validation_rejects_malformed_fields() {
    let valid = valid_pack_entry();

    let mut bad_pack_id = valid.clone();
    bad_pack_id.pack_id = "../manifest".to_owned();
    assert!(validate_pack_manifest_entry(&bad_pack_id).is_err());

    let mut mismatched_content_hash = valid.clone();
    mismatched_content_hash.content_hash = "c".repeat(64);
    assert!(validate_pack_manifest_entry(&mismatched_content_hash).is_err());

    let mut empty_pack = valid.clone();
    empty_pack.object_count = 0;
    assert!(validate_pack_manifest_entry(&empty_pack).is_err());

    let mut bad_ref_tip = valid;
    bad_ref_tip.ref_tips = vec!["not-a-sha".to_owned()];
    assert!(validate_pack_manifest_entry(&bad_ref_tip).is_err());
}

#[test]
fn shard_list_parser_rejects_malformed_hashes() {
    assert!(parse_shard_list(b"not-a-hash\n").is_err());
}

#[test]
fn pack_list_parser_validates_entries() {
    let mut invalid = valid_pack_entry();
    invalid.content_hash = "d".repeat(64);
    let bytes = serialize_pack_list(&[invalid]);

    assert!(parse_pack_list(&bytes).is_err());
}

#[test]
fn pack_segment_parser_validates_count_and_entries() {
    let valid = valid_pack_entry();
    let bytes = segmented::to_jsonl(std::slice::from_ref(&valid)).unwrap();
    let parsed =
        parse_pack_segment_entries(&segment_ref(SegmentKind::Pack, 1), &bytes, "pack").unwrap();
    assert_eq!(parsed, vec![valid]);

    assert!(
        parse_pack_segment_entries(&segment_ref(SegmentKind::Pack, 2), &bytes, "pack").is_err()
    );
}
