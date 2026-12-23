use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    Capsule, CapsuleRefEdit, CapsuleRun, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
    LayeredCheckpoint, PointerCatalog, RootRecord,
};

const LEGACY_CATALOG: &[u8] = include_bytes!("fixtures/capsule-v1/catalog.bin");
const LEGACY_ROOT: &[u8] = include_bytes!("fixtures/capsule-v1/root.bin");
const LEGACY_RUN: &[u8] = include_bytes!("fixtures/capsule-v1/run.bin");
const LEGACY_CHECKPOINT: &[u8] = include_bytes!("fixtures/capsule-v1/checkpoint.bin");

#[test]
fn tagged_catalog_retains_native_bindings_without_literal_evidence() {
    let catalog = PointerCatalog::decode(LEGACY_CATALOG).unwrap();
    assert_eq!(catalog.files()[&"6".repeat(64)].size(), 7);
    assert!(catalog.literals().is_empty());
}

#[test]
fn tagged_root_run_and_checkpoint_remain_readable() {
    let root = RootRecord::decode(Bytes::from_static(LEGACY_ROOT)).unwrap();
    let run = CapsuleRun::decode(Bytes::from_static(LEGACY_RUN)).unwrap();
    let checkpoint = LayeredCheckpoint::decode(Bytes::from_static(LEGACY_CHECKPOINT)).unwrap();
    assert_eq!(root.root().repository_id(), "1".repeat(64));
    assert_eq!(run.transaction_ids().len(), 1);
    assert!(checkpoint.catalog().is_some());
}

#[test]
fn literal_blob_evidence_round_trips_with_exact_sizes() {
    let mut catalog = PointerCatalog::new();
    catalog.insert_literal("a".repeat(40), 120).unwrap();
    catalog.insert_literal("b".repeat(40), 200).unwrap();
    assert_eq!(
        PointerCatalog::decode(&catalog.encode().unwrap()).unwrap(),
        catalog
    );
}

#[test]
fn literal_blob_evidence_rejects_aliases_invalid_sizes_and_conflicts() {
    let mut catalog = PointerCatalog::new();
    for (oid, size) in [
        ("A".repeat(40), 100),
        ("a".repeat(64), 100),
        ("a".repeat(40), 0),
        ("a".repeat(40), 1024),
    ] {
        assert!(catalog.insert_literal(oid, size).is_err());
    }
    catalog.insert_literal("a".repeat(40), 100).unwrap();
    assert!(catalog.insert_literal("a".repeat(40), 101).is_err());
}

#[test]
fn tagged_root_reencoding_preserves_bytes_and_digest() {
    let original = RootRecord::decode(Bytes::from_static(LEGACY_ROOT)).unwrap();
    let encoded = RootRecord::encode(original.root().clone()).unwrap();
    assert_eq!(encoded.bytes(), original.bytes());
    assert_eq!(encoded.digest(), original.digest());
}

#[test]
fn new_root_writes_explicit_version_two() {
    let record = RootRecord::encode(
        crab_metadata::capsule_protocol::RepositoryRoot::initial(
            &"1".repeat(64),
            "refs/heads/main",
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(record.root().format(), 2);
    assert_eq!(&record.bytes()[8..12], &2_u32.to_be_bytes());
}

#[test]
fn tagged_and_current_root_lengths_reject_overflow_without_panicking() {
    let current = RootRecord::encode(
        crab_metadata::capsule_protocol::RepositoryRoot::initial(
            &"1".repeat(64),
            "refs/heads/main",
        )
        .unwrap(),
    )
    .unwrap();
    for envelope in [LEGACY_ROOT, current.bytes().as_ref()] {
        for declared in [u64::MAX, u64::MAX - 30] {
            let mut bytes = envelope.to_vec();
            bytes[12..20].copy_from_slice(&declared.to_be_bytes());
            assert!(RootRecord::decode(Bytes::from(bytes)).is_err());
        }
    }
}

#[test]
fn supported_root_header_and_payload_versions_must_agree() {
    let current = RootRecord::encode(
        crab_metadata::capsule_protocol::RepositoryRoot::initial(
            &"1".repeat(64),
            "refs/heads/main",
        )
        .unwrap(),
    )
    .unwrap();
    let current = current.bytes().as_ref();
    for (envelope, other) in [(LEGACY_ROOT, current), (current, LEGACY_ROOT)] {
        let mut bytes = envelope.to_vec();
        // Each version has its own marker. Swap both, or the marker check
        // rejects the root before its payload version is compared.
        bytes[..12].copy_from_slice(&other[..12]);
        let payload_end = bytes.len() - 32;
        let digest = blake3::hash(&bytes[..payload_end]);
        bytes[payload_end..].copy_from_slice(digest.as_bytes());
        let error = RootRecord::decode(Bytes::from(bytes)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("payload and envelope versions differ")
        );
    }
}

#[test]
fn tagged_root_blocks_every_ordinary_mutation_constructor() {
    use crab_metadata::capsule_protocol::{GcFence, HistorySegment, HistorySegmentState};
    use std::collections::BTreeMap;
    let record = RootRecord::decode(Bytes::from_static(LEGACY_ROOT)).unwrap();
    let root = record.root();
    let digest = record.digest();
    let checkpoint = LayeredCheckpoint::decode(Bytes::from_static(LEGACY_CHECKPOINT))
        .unwrap()
        .pointer()
        .unwrap();
    let history = HistorySegment::build(
        checkpoint.clone(),
        None,
        HistorySegmentState::new(
            BTreeMap::new(),
            BTreeMap::new(),
            root.head().to_owned(),
            BTreeMap::new(),
            vec![],
        ),
    )
    .unwrap()
    .pointer()
    .unwrap();
    let fence = GcFence::new("f".repeat(64), 1).unwrap();
    for (name, result) in [
        (
            "advance",
            root.advance(
                digest,
                BTreeMap::new(),
                BTreeMap::new(),
                vec![],
                &"a".repeat(64),
            ),
        ),
        (
            "checkpoint",
            root.install_checkpoint(digest, checkpoint.clone(), None),
        ),
        (
            "ref checkpoint",
            root.install_ref_checkpoint(
                digest,
                checkpoint.clone(),
                history.clone(),
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::new(),
            ),
        ),
        (
            "HEAD",
            root.retarget_head(digest, root.head(), "refs/heads/other"),
        ),
        ("GC begin", root.begin_gc(digest, fence.clone())),
        ("GC end", root.end_gc(digest, fence.id())),
        (
            "restore begin",
            root.begin_restore(digest, fence, "b".repeat(64)),
        ),
        ("history", root.replace_history(digest, history)),
        (
            "restore",
            root.restore_checkpoint(
                digest,
                checkpoint,
                BTreeMap::new(),
                BTreeMap::new(),
                root.head().to_owned(),
            ),
        ),
    ] {
        let error = result.unwrap_err();
        assert!(
            matches!(
                error,
                crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                    found: 1,
                    supported: 2
                }
            ),
            "{name}: {error}"
        );
    }
}

#[test]
fn public_json_reader_distinguishes_tagged_v1_and_explicit_v2_columns() {
    let legacy = serde_json::json!({"version":1, "files":{}, "shards":{}, "xorbs":{}});
    let parsed: PointerCatalog = serde_json::from_value(legacy.clone()).unwrap();
    assert!(parsed.literals().is_empty());
    let mut current = serde_json::to_value(parsed).unwrap();
    assert_eq!(current["version"], 2);
    assert_eq!(current["literals"], serde_json::json!({}));
    current.as_object_mut().unwrap().remove("literals");
    assert!(serde_json::from_value::<PointerCatalog>(current).is_err());
    for version in [1, 2, 3] {
        let mut malformed = legacy.clone();
        malformed["version"] = version.into();
        malformed["literals"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<PointerCatalog>(malformed).is_err());
    }
}

#[cfg(feature = "storage")]
mod storage {
    use super::*;
    use crab_metadata::capsule_protocol::{
        fold_checkpoint_catalog, inspect_pointer_catalog, merge_checkpoint_catalogs,
    };
    use crab_storage::{Store, StoreLayout};
    use object_store::memory::InMemory;
    use std::sync::Arc;

    async fn legacy_checkpoint() -> (StoreLayout<Store>, LayeredCheckpoint) {
        let layout = StoreLayout::new(
            Store::new(Arc::new(InMemory::new())),
            "legacy-literals".into(),
        );
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/capsule-v1/objects");
        for object in std::fs::read_dir(directory).unwrap() {
            let object = object.unwrap();
            let name = object.file_name();
            let hash = name.to_str().unwrap();
            let bytes = std::fs::read(object.path()).unwrap();
            assert_eq!(blake3::hash(&bytes).to_hex().as_str(), hash);
            layout
                .store()
                .put_overwrite(&layout.capsule_catalog_path(hash), bytes.into())
                .await
                .unwrap();
        }
        (
            layout,
            LayeredCheckpoint::decode(Bytes::from_static(LEGACY_CHECKPOINT)).unwrap(),
        )
    }

    fn literal(size: u64) -> PointerCatalog {
        let mut catalog = PointerCatalog::new();
        catalog.insert_literal("a".repeat(40), size).unwrap();
        catalog
    }

    async fn run(layout: &StoreLayout<Store>, catalogs: &[PointerCatalog]) -> CapsuleRun {
        let root = RootRecord::decode(Bytes::from_static(LEGACY_ROOT)).unwrap();
        let mut leaves: Vec<CapsuleRun> = catalogs
            .iter()
            .enumerate()
            .map(|(index, catalog)| {
                let tx = CapsuleTransaction::new(
                    root.digest(),
                    vec![CapsuleRefEdit::new(
                        format!("refs/tags/{index}"),
                        None,
                        Some("7".repeat(40)),
                        None,
                    )],
                )
                .unwrap();
                CapsuleRun::leaf(
                    Capsule::build(
                        &tx,
                        vec![],
                        vec![CapsuleSection::new(
                            CapsuleSectionKind::CatalogDelta,
                            catalog.encode_delta().unwrap(),
                        )],
                    )
                    .unwrap(),
                )
                .unwrap()
            })
            .collect();
        let run = if leaves.len() == 1 {
            leaves.remove(0)
        } else {
            CapsuleRun::compact(leaves).unwrap()
        };
        layout
            .store()
            .put_overwrite(&layout.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        run
    }

    #[cfg(feature = "file-index-reader")]
    #[tokio::test]
    async fn synchronous_literal_queries_require_the_same_captured_catalog() {
        use crab_metadata::file_index_lookup::SharedFileIndexLookup;
        let (layout, checkpoint) = legacy_checkpoint().await;
        let run = run(&layout, &[literal(120)]).await;
        let lookup = checkpoint
            .catalog()
            .unwrap()
            .lookup(&layout, 1024 * 1024)
            .unwrap()
            .with_run_sources(
                vec![run.catalog_source(&layout).unwrap().unwrap()],
                &run.capsules()
                    .iter()
                    .map(|capsule| capsule.hash().to_owned())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let captured = SharedFileIndexLookup::for_pointer_catalog(layout, lookup);
        assert!(captured.is_literal_blob(&"a".repeat(40), 120).is_err());
        captured.capture_literal_blobs().await.unwrap();
        assert!(captured.is_literal_blob(&"a".repeat(40), 120).unwrap());
        assert!(captured.is_literal_blob(&"a".repeat(40), 121).is_err());
        assert!(!captured.is_literal_blob(&"b".repeat(40), 120).unwrap());
        let surviving = captured.clone();
        captured.close().await.unwrap();
        assert!(surviving.is_literal_blob(&"a".repeat(40), 120).is_err());
        assert!(surviving.has_literal_blobs().is_err());
        assert!(surviving.capture_literal_blobs().await.is_err());
    }

    #[cfg(feature = "file-index-reader")]
    #[tokio::test]
    async fn current_lookup_pins_literal_intent_with_native_recipe_authority() {
        use crab_metadata::capsule_protocol::RepositoryRoot;
        use crab_metadata::file_index_lookup::SharedFileIndexLookup;
        use std::collections::BTreeMap;
        let (layout, _) = legacy_checkpoint().await;
        let initial = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        let tx = CapsuleTransaction::new(
            initial.digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("7".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let run = CapsuleRun::leaf(
            Capsule::build(
                &tx,
                vec![],
                vec![CapsuleSection::new(
                    CapsuleSectionKind::CatalogDelta,
                    literal(120).encode_delta().unwrap(),
                )],
            )
            .unwrap(),
        )
        .unwrap();
        layout
            .store()
            .put_overwrite(&layout.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        let root = RootRecord::encode(
            initial
                .root()
                .advance(
                    initial.digest(),
                    BTreeMap::from([("refs/heads/main".into(), "7".repeat(40))]),
                    BTreeMap::new(),
                    vec![
                        crab_metadata::capsule_protocol::CapsulePointer::new(
                            run.hash(),
                            run.bytes().len() as u64,
                            run.control_offset(),
                            run.control_size(),
                            run.footer_hash(),
                            run.level(),
                            run.transaction_ids(),
                            run.newest_base_root_digest(),
                        )
                        .unwrap(),
                    ],
                    &tx.id().unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        layout
            .store()
            .put_overwrite(&layout.capsule_root_path(), root.bytes().clone())
            .await
            .unwrap();
        let captured = SharedFileIndexLookup::new_for_storage(layout.store(), layout.repo_prefix());
        captured.capture_literal_blobs().await.unwrap();
        // Moving current authority cannot make a literal candidate native within
        // an already exposed lookup generation.
        layout
            .store()
            .put_overwrite(&layout.capsule_root_path(), initial.bytes().clone())
            .await
            .unwrap();
        assert!(captured.is_literal_blob(&"a".repeat(40), 120).unwrap());
        captured.close().await.unwrap();
    }

    #[tokio::test]
    async fn selected_literals_merge_tagged_checkpoint_and_new_run_without_losing_native_files() {
        let (layout, checkpoint) = legacy_checkpoint().await;
        let run = run(&layout, &[literal(120)]).await;
        let lookup = checkpoint
            .catalog()
            .unwrap()
            .lookup(&layout, 1024 * 1024)
            .unwrap()
            .with_run_sources(
                vec![run.catalog_source(&layout).unwrap().unwrap()],
                &run.capsules()
                    .iter()
                    .map(|capsule| capsule.hash().to_owned())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let selected = lookup
            .literals(layout.store(), &["a".repeat(40), "b".repeat(40)])
            .await
            .unwrap();
        assert_eq!(selected, literal(120).literals().clone());
        assert_eq!(lookup.all_literals(layout.store()).await.unwrap(), selected);
        let native = lookup
            .files(layout.store(), &["6".repeat(64)])
            .await
            .unwrap();
        assert_eq!(native.files()[&"6".repeat(64)].size(), 7);
    }

    #[tokio::test]
    async fn selected_literals_reject_conflicting_run_evidence() {
        let (layout, checkpoint) = legacy_checkpoint().await;
        let run = run(&layout, &[literal(120), literal(121)]).await;
        let lookup = checkpoint
            .catalog()
            .unwrap()
            .lookup(&layout, 1024 * 1024)
            .unwrap()
            .with_run_sources(
                vec![run.catalog_source(&layout).unwrap().unwrap()],
                &run.capsules()
                    .iter()
                    .map(|capsule| capsule.hash().to_owned())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        assert!(
            lookup
                .literals(layout.store(), &["a".repeat(40)])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn literal_evidence_survives_checkpoint_fold_merge_and_descriptor_inspection() {
        let (layout, checkpoint) = legacy_checkpoint().await;
        let folded =
            fold_checkpoint_catalog(&layout, checkpoint.catalog(), &[literal(120)], 1024 * 1024)
                .await
                .unwrap()
                .unwrap();
        let merged =
            merge_checkpoint_catalogs(&layout, Some(&folded), checkpoint.catalog(), 1024 * 1024)
                .await
                .unwrap()
                .unwrap();
        let lookup = merged.lookup(&layout, 1024 * 1024).unwrap();
        assert_eq!(
            lookup
                .literals(layout.store(), &["a".repeat(40)])
                .await
                .unwrap(),
            literal(120).literals().clone()
        );
        let mut inspection = inspect_pointer_catalog(&layout, Some(&merged), &[], &[], 1024 * 1024)
            .await
            .unwrap();
        let proof = async {
            let mut count = 0;
            while inspection.next_object().await?.is_some() {
                count += 1;
            }
            Ok::<_, crab_metadata::error::MetadataError>(count)
        }
        .await;
        assert_eq!(inspection.finish(proof).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn literal_queries_retain_the_existing_aggregate_input_budget() {
        let (layout, checkpoint) = legacy_checkpoint().await;
        let lookup = checkpoint.catalog().unwrap().lookup(&layout, 1024).unwrap();
        assert!(
            lookup
                .literals(layout.store(), &vec!["a".repeat(40); 1000])
                .await
                .is_err()
        );
    }
}
