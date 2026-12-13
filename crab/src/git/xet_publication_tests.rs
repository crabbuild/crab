use std::cell::Cell;
use std::sync::Arc;
use std::time::Instant;

use crab_metadata::capsule_protocol::{
    Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
    FileCatalogEntry, PointerCatalog, RootSnapshot, ShardCatalogEntry, XorbCatalogEntry,
    XorbChunkEntry,
};
use crab_types::pointer::Pointer;
use crab_xet::hash::compute_data_hash;
use crab_xet::xorb::builder::{CompressionPolicy, FixedCompression};
use crab_xet::xorb::format::CompressionScheme;

use super::*;

thread_local! {
    pub(super) static EXPANDED_CATALOG_CHUNKS: Cell<usize> = const { Cell::new(0) };
}

fn pointer_catalog(xorb_count: usize, chunks_per_xorb: usize) -> (PointerCatalog, Pointer) {
    let pointer = Pointer {
        file_hash: [3; 32],
        size: 9,
        shard_hint: None,
    };
    let mut catalog = PointerCatalog::new();
    let mut xorb_hashes = Vec::new();
    for xorb in 0..xorb_count {
        let hash = compute_data_hash(format!("xorb {xorb}").as_bytes()).hex();
        catalog
            .insert_xorb(
                hash.clone(),
                XorbCatalogEntry::new(
                    100,
                    "4".repeat(64),
                    (0..chunks_per_xorb)
                        .map(|chunk| {
                            let ordinal = xorb * chunks_per_xorb + chunk;
                            XorbChunkEntry::new(
                                compute_data_hash(format!("chunk {ordinal}").as_bytes()).hex(),
                                9,
                            )
                        })
                        .collect(),
                ),
            )
            .unwrap();
        xorb_hashes.push(hash);
    }
    xorb_hashes.sort();
    let shard_hash = "2".repeat(64);
    catalog
        .insert_shard(shard_hash.clone(), ShardCatalogEntry::new(50, xorb_hashes))
        .unwrap();
    catalog
        .insert_file(
            MerkleHash::from(pointer.file_hash).hex(),
            FileCatalogEntry::new(pointer.size, shard_hash),
        )
        .unwrap();
    (catalog, pointer)
}

async fn catalog_publication(
    bytes: Bytes,
) -> (
    crab_storage::StoreLayout<crab_storage::Store>,
    RootSnapshot,
    CapsuleTransaction,
    Capsule,
) {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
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
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(CapsuleSectionKind::CatalogDelta, bytes)],
    )
    .unwrap();
    (layout, base, transaction, capsule)
}

async fn publish_catalog(
    bytes: Bytes,
) -> (crab_storage::StoreLayout<crab_storage::Store>, RootSnapshot) {
    let (layout, base, transaction, capsule) = catalog_publication(bytes).await;
    let base = crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    (layout, base)
}

#[tokio::test]
async fn known_pointers_do_not_expand_catalog_chunk_placements() {
    let (catalog, pointer) = pointer_catalog(64, 1024);
    let (layout, base) = publish_catalog(catalog.encode().unwrap()).await;
    EXPANDED_CATALOG_CHUNKS.set(0);
    let started = Instant::now();
    let mut outcome = None;
    for _ in 0..3 {
        outcome = Some(
            prepare_delta(
                &layout,
                &base,
                std::slice::from_ref(&pointer),
                None,
                None,
                None,
                4,
                true,
                None,
                &CancellationToken::new(),
            )
            .await
            .unwrap(),
        );
    }
    let elapsed = started.elapsed();
    let expanded = EXPANDED_CATALOG_CHUNKS.replace(0);
    eprintln!("known-pointer preparation: {elapsed:?} for three calls, {expanded} expanded chunks");
    let (delta, stats) = outcome.unwrap();
    assert_eq!(
        (
            delta.is_empty(),
            stats.xorbs_uploaded,
            stats.shards_uploaded,
            stats.xorb_bytes_uploaded,
            expanded
        ),
        (true, 0, 0, 0, 0),
    );
}

#[tokio::test]
async fn edited_recipe_expands_only_its_xorb_dependencies() {
    let (catalog, _) = pointer_catalog(64, 1024);
    let (layout, base) = publish_catalog(catalog.encode().unwrap()).await;
    let root = tempfile::tempdir().unwrap();
    let data = b"chunk 100";
    let chunk_hash = compute_data_hash(data);
    let file_bytes = data.repeat(2);
    let file_hash = *blake3::hash(&file_bytes).as_bytes();
    let staging = crab_staging::StagingArea::open(root.path().to_owned())
        .await
        .unwrap();
    staging
        .pre_register_file(&MerkleHash::from(file_hash), 18)
        .unwrap();
    staging
        .stage_chunks_batch(
            &[
                (&chunk_hash, data.as_slice()),
                (&chunk_hash, data.as_slice()),
            ],
            &MerkleHash::from(file_hash),
            0,
        )
        .await
        .unwrap();
    staging.flush_pending().await.unwrap();
    let recipe = crab_staging::recipe::FileRecipe::from_staged_chunks(
        crab_staging::recipe::ChunkingPolicyId::XetGearV1_64KiB,
        MerkleHash::from(file_hash),
        18,
        &[(chunk_hash, 9), (chunk_hash, 9)],
    )
    .unwrap();
    staging.publish_verified_history_recipe(&recipe).unwrap();
    staging.close().await.unwrap();
    let staging = Arc::new(
        StagingAreaReadOnly::open(root.path().to_owned())
            .await
            .unwrap(),
    );
    EXPANDED_CATALOG_CHUNKS.set(0);
    let (delta, stats) = prepare_delta(
        &layout,
        &base,
        &[Pointer {
            file_hash,
            size: 18,
            shard_hint: None,
        }],
        Some(&staging),
        None,
        None,
        4,
        true,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let expanded = EXPANDED_CATALOG_CHUNKS.replace(0);
    let shard_hash = delta.files()[&MerkleHash::from(file_hash).hex()].shard_hash();
    assert_eq!(
        (
            expanded,
            stats.xorbs_uploaded,
            delta.shards()[shard_hash].xorb_hashes().len()
        ),
        (1024, 0, 1),
    );
}

#[tokio::test]
async fn staged_placements_reduce_catalog_reads_without_uploading_reused_bytes() {
    use crab_staging::push_plan::{ExistingChunkCandidate, ExistingChunkLookup};
    use crab_staging::stream::{StreamStageProgress, stage_reader_streaming};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Hint {
        hash: MerkleHash,
        candidate: ExistingChunkCandidate,
    }

    #[async_trait::async_trait]
    impl ExistingChunkLookup for Hint {
        async fn lookup_existing_candidates(
            &self,
            chunks: &[(MerkleHash, u64)],
        ) -> crab_staging::Result<Vec<Option<ExistingChunkCandidate>>> {
            Ok(chunks
                .iter()
                .map(|(hash, _)| (*hash == self.hash).then_some(self.candidate))
                .collect())
        }
    }

    let bytes = b"staged remote data";
    let mut observations = Vec::new();
    for position in [None, Some(0), Some(1)] {
        let xorb = build_xorb(bytes, CompressionScheme::None);
        let (mut catalog, _) = pointer_catalog(64, 64);
        let entry = catalog_xorb_entry(
            xorb.bytes.len() as u64,
            blake3::hash(&xorb.bytes).to_hex().to_string(),
            &xorb.placements,
        )
        .unwrap();
        catalog.insert_xorb(xorb.hash.hex(), entry).unwrap();
        catalog
            .insert_shard(
                "a".repeat(64),
                ShardCatalogEntry::new(1, vec![xorb.hash.hex()]),
            )
            .unwrap();
        catalog
            .insert_file(
                "b".repeat(64),
                FileCatalogEntry::new(bytes.len() as u64, "a".repeat(64)),
            )
            .unwrap();
        let (layout, base) = publish_catalog(catalog.encode().unwrap()).await;
        layout
            .store()
            .create_strict(&layout.xorb_path(&xorb.hash), xorb.bytes.clone())
            .await
            .unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let store = layout
            .store()
            .clone()
            .with_read_request_observer(Arc::new(move |_| {
                observed.fetch_add(1, Ordering::Relaxed);
            }));
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store,
            layout.repo_prefix().to_owned(),
            layout.global_prefix().to_owned(),
        );
        let root = tempfile::tempdir().unwrap();
        let staging = crab_staging::StagingArea::open(root.path().to_owned())
            .await
            .unwrap();
        let existing_lookup = position.map(|chunk_index| {
            Arc::new(Hint {
                hash: compute_data_hash(bytes),
                candidate: ExistingChunkCandidate {
                    xorb_ref: XorbRef {
                        xorb_hash: xorb.hash,
                        chunk_index,
                        uncompressed_size: bytes.len() as u32,
                    },
                    placement_id: [1; 32],
                    origin_proof_id: [2; 32],
                },
            }) as Arc<dyn ExistingChunkLookup>
        });
        let staged = stage_reader_streaming(
            &mut std::io::Cursor::new(bytes),
            Path::new("model.bin"),
            &staging,
            StreamStageProgress {
                existing_lookup,
                ..Default::default()
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        staging
            .delegate_publication(&[(&staged.batch_id, Path::new("model.bin"))])
            .unwrap();
        staging.close().await.unwrap();
        let staging = Arc::new(
            StagingAreaReadOnly::open(root.path().to_owned())
                .await
                .unwrap(),
        );
        let pointer = Pointer {
            file_hash: staged.file_hash,
            size: staged.size,
            shard_hint: None,
        };
        reads.store(0, Ordering::Relaxed);
        let (delta, stats) = prepare_delta(
            &layout,
            &base,
            std::slice::from_ref(&pointer),
            Some(&staging),
            None,
            None,
            1,
            false,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        observations.push(reads.load(Ordering::Relaxed));
        assert_eq!(stats.xorb_bytes_uploaded, 0);
        crab_read::verify_catalog_file_recipe(
            &layout,
            &pointer,
            &delta.files()[&MerkleHash::from(pointer.file_hash).hex()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    }
    eprintln!("catalog provider reads, local/valid/stale position: {observations:?}");
    assert!(
        observations[1] < observations[0],
        "valid staged placements should reduce provider reads; local/valid/stale: {observations:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_publication_requires_handoff_and_preserves_prepared_encoding() {
    use crab_staging::stream::{
        StreamStageProgress, StreamStageXorbBuilder, stage_reader_streaming,
    };
    for (delegated, wrong_size) in [(false, false), (true, true), (true, false)] {
        let root = tempfile::tempdir().unwrap();
        let staging = crab_staging::StagingArea::open(root.path().to_owned())
            .await
            .unwrap();
        let bytes = vec![0x71; 2 * 1024 * 1024];
        let staged = stage_reader_streaming(
            &mut std::io::Cursor::new(&bytes),
            Path::new("model.bin"),
            &staging,
            StreamStageProgress {
                xorb_builder: Some(StreamStageXorbBuilder::new(1, || {
                    let policy = Arc::new(FixedCompression::new(CompressionScheme::None))
                        as Arc<dyn CompressionPolicy>;
                    XorbBuilder::with_policy(policy)
                })),
                ..Default::default()
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        if delegated {
            staging
                .delegate_publication(&[(&staged.batch_id, Path::new("model.bin"))])
                .unwrap();
        }
        staging.close().await.unwrap();
        let staging = Arc::new(
            StagingAreaReadOnly::open(root.path().to_owned())
                .await
                .unwrap(),
        );
        let expected = staging
            .prepared_xorbs_for_recipes(&[MerkleHash::from(staged.recipe.hash())])
            .unwrap();
        let expected = &expected[&MerkleHash::from(staged.recipe.hash())];
        assert_eq!(expected.len(), 1);
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
        let base =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        let result = prepare_delta(
            &layout,
            &base,
            &[Pointer {
                file_hash: staged.file_hash,
                size: staged.size + u64::from(wrong_size),
                shard_hint: None,
            }],
            Some(&staging),
            None,
            None,
            1,
            false,
            None,
            &CancellationToken::new(),
        )
        .await;
        if !delegated || wrong_size {
            assert!(
                result.is_err(),
                "unaccepted or inconsistent recipe became publishable"
            );
            continue;
        }
        let (delta, stats) = result.unwrap();
        let actual = &delta.xorbs()[&expected[0].hash];
        assert_eq!(
            (
                stats.xorbs_uploaded,
                actual.body_digest(),
                actual.encoded_size()
            ),
            (1, expected[0].payload_hash.as_str(), expected[0].bytes),
        );
    }
}

#[path = "xet_publication_residual_tests.rs"]
mod residual_tests;

#[derive(Default)]
struct UploadObserver {
    active: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

impl crab_storage::StorageObserver for UploadObserver {
    fn started(&self, operation: crab_storage::StorageOperation) {
        use std::sync::atomic::Ordering::SeqCst;
        if operation == crab_storage::StorageOperation::Put {
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
        }
    }

    fn finished(&self, observation: crab_storage::StorageObservation) {
        if observation.operation == crab_storage::StorageOperation::Put {
            self.active
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_uploads_respect_requested_concurrency() {
    use crab_staging::stream::{StreamStageProgress, StreamStageXorbBuilder, stage_file_streaming};
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    use std::sync::atomic::Ordering::SeqCst;

    let root = tempfile::tempdir().unwrap();
    let staging_root = root.path().join("staging");
    let staging = crab_staging::StagingArea::open(staging_root.clone())
        .await
        .unwrap();
    let mut pointers = Vec::new();
    for index in 0..6 {
        let path = root.path().join(format!("file-{index}"));
        std::fs::write(&path, vec![index; 65536]).unwrap();
        let preparation = staging.create_add_preparation().unwrap();
        let builders =
            StreamStageXorbBuilder::new(1, XorbBuilder::new).bind_preparation(preparation.clone());
        let result = stage_file_streaming(
            &path,
            root.path(),
            &staging,
            StreamStageProgress {
                xorb_builder: Some(builders),
                ..Default::default()
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        staging.finalize_add_preparation(&preparation).unwrap();
        staging.mark_batch_published(&result.batch_id).unwrap();
        pointers.push(Pointer {
            file_hash: result.file_hash,
            size: 65536,
            shard_hint: None,
        });
    }
    staging.close().await.unwrap();
    let staging = Arc::new(StagingAreaReadOnly::open(staging_root).await.unwrap());
    for concurrency in [1, 4] {
        let observer = Arc::new(UploadObserver::default());
        let backend = ThrottledStore::new(
            object_store::memory::InMemory::new(),
            ThrottleConfig {
                wait_put_per_call: std::time::Duration::from_millis(100),
                ..Default::default()
            },
        );
        let store =
            crab_storage::Store::new(Arc::new(backend)).with_storage_observer(observer.clone());
        let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
        let base =
            crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
                .await
                .unwrap();
        observer.peak.store(0, SeqCst);
        let (_, stats) = prepare_delta(
            &layout,
            &base,
            &pointers,
            Some(&staging),
            None,
            None,
            concurrency,
            false,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            (stats.xorbs_uploaded, observer.peak.load(SeqCst)),
            (6, concurrency)
        );
    }
}

#[tokio::test]
async fn known_pointers_reject_declared_size_conflicts() {
    let (catalog, pointer) = pointer_catalog(1, 1);
    let (layout, base) = publish_catalog(catalog.encode().unwrap()).await;
    for (pointers, duplicate_conflict) in [
        (
            vec![Pointer {
                size: pointer.size + 1,
                ..pointer.clone()
            }],
            false,
        ),
        (
            vec![
                pointer.clone(),
                Pointer {
                    size: pointer.size + 1,
                    ..pointer.clone()
                },
            ],
            true,
        ),
    ] {
        let error = prepare_delta(
            &layout,
            &base,
            &pointers,
            None,
            None,
            None,
            4,
            true,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            (error, duplicate_conflict),
            (CrabError::StagingCorrupt(_), true) | (CrabError::CorruptObject { .. }, false)
        ));
    }
}

#[tokio::test]
async fn corrupted_catalog_pages_are_rejected_before_publication() {
    let (catalog, _) = pointer_catalog(1, 1);
    let encoded = catalog.encode().unwrap();
    for truncate in [false, true] {
        let mut bytes = encoded.to_vec();
        if truncate {
            bytes.pop();
        } else {
            bytes[22] ^= 1;
        }
        let (layout, base, transaction, capsule) = catalog_publication(Bytes::from(bytes)).await;
        let expected_root = base.record().digest().to_owned();
        let error = crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
            .await
            .unwrap_err();
        assert!(matches!(error, crab_write::WriteError::Metadata(
            crab_metadata::error::MetadataError::CorruptObject { path, .. })
            if path == "capsule-protocol pointer catalog"));
        // Reject before a ref becomes visible: root identity alone cannot
        // prove this because per-ref heads publish independently of the root.
        let root = crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap();
        let refs = crab_read::capsule_protocol::read_visible_refs(&layout)
            .await
            .unwrap();
        assert_eq!(
            (root.record().digest(), refs.is_empty()),
            (expected_root.as_str(), true)
        );
    }
}

#[tokio::test]
async fn unknown_pointers_still_require_staged_content() {
    let (catalog, pointer) = pointer_catalog(1, 1);
    let (layout, base) = publish_catalog(catalog.encode().unwrap()).await;
    let error = prepare_delta(
        &layout,
        &base,
        &[Pointer {
            file_hash: [9; 32],
            ..pointer
        }],
        None,
        None,
        None,
        4,
        true,
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        CrabError::PointerMissingStaging {
            total: 1,
            missing: 1,
            ..
        }
    ));
}

fn build_xorb(data: &[u8], scheme: CompressionScheme) -> XorbResult {
    let chunk = Chunk {
        hash: compute_data_hash(data),
        data: data.to_vec().into(),
    };
    let policy = Arc::new(FixedCompression::new(scheme)) as Arc<dyn CompressionPolicy>;
    let mut builder = XorbBuilder::with_policy(policy);
    builder.push(&chunk, RunId(0)).expect("push chunk");
    builder
        .finalize()
        .expect("finalize xorb")
        .pop()
        .expect("one xorb")
}

#[tokio::test]
async fn protected_xorb_is_verified_and_recorded_without_canonical_write() {
    let candidate = build_xorb(b"protected file contents", CompressionScheme::None);
    let bytes = candidate.bytes.clone();
    let canonical_store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(
        canonical_store
            .clone()
            .with_staging_writes("repo/staging/session".to_owned()),
        "repo".to_owned(),
    );
    let path = layout.xorb_path(&candidate.hash);
    let entry = catalog_xorb_entry(
        bytes.len() as u64,
        blake3::hash(&bytes).to_hex().to_string(),
        &candidate.placements,
    )
    .unwrap();
    publish_xorb_candidate(
        &layout,
        None,
        candidate.hash,
        candidate.bytes,
        entry,
        candidate.placements,
    )
    .await
    .unwrap();
    let writes = layout.store().flush_staged_writes(1).await.unwrap();
    let staged = object_store::path::Path::from(writes[0].staged_key.clone());
    let (stored, _) = canonical_store
        .get_with_etag_bounded(&staged, MAX_XORB_SIZE as u64)
        .await
        .unwrap();
    let absent = matches!(
        canonical_store
            .get_with_etag_bounded(&path, MAX_XORB_SIZE as u64)
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    );
    assert_eq!(
        (
            writes.len(),
            writes[0].canonical_key.as_str(),
            stored,
            absent
        ),
        (1, path.as_ref(), bytes, true)
    );
}

#[tokio::test]
async fn logical_xorb_conflict_adopts_fully_verified_existing_encoding() {
    let data = (0..128 * 1024)
        .map(|index| ((index * 31 + index / 7) % 251) as u8)
        .collect::<Vec<_>>();
    let existing = build_xorb(&data, CompressionScheme::None);
    let candidate = build_xorb(&data, CompressionScheme::LZ4);
    assert_eq!(existing.hash, candidate.hash);
    assert_ne!(existing.bytes, candidate.bytes);

    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
    layout
        .store()
        .put_if_absent_verified(&layout.xorb_path(&existing.hash), existing.bytes.clone())
        .await
        .expect("seed existing encoding");
    let candidate_entry = catalog_xorb_entry(
        candidate.bytes.len() as u64,
        blake3::hash(&candidate.bytes).to_hex().to_string(),
        &candidate.placements,
    )
    .expect("candidate entry");

    for staged in [false, true] {
        let store = if staged {
            layout
                .store()
                .clone()
                .with_staging_writes("repo/staging/session".to_owned())
        } else {
            layout.store().clone()
        };
        let layout = crab_storage::StoreLayout::new(store, "repo".to_owned());
        let (entry, placements, created, _origin) = publish_xorb_candidate(
            &layout,
            None,
            candidate.hash,
            candidate.bytes.clone(),
            candidate_entry.clone(),
            candidate.placements.clone(),
        )
        .await
        .expect("adopt logical xorb conflict");
        assert_eq!(
            (
                created,
                entry.encoded_size(),
                entry.body_digest(),
                placements.len(),
                layout.store().staged_writes().len()
            ),
            (
                false,
                existing.bytes.len() as u64,
                blake3::hash(&existing.bytes).to_hex().as_str(),
                existing.placements.len(),
                0
            ),
        );
    }
}
