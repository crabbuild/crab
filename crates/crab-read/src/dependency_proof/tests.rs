use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use bytes::Bytes;
use crab_git::lfs_pointer::LfsPointer;
use crab_metadata::{
    capsule_protocol::{
        FileCatalogEntry, PointerCatalog, ShardCatalogEntry, XorbCatalogEntry, XorbChunkEntry,
    },
    manifest_store,
    manifests::{BulkData, Manifest, compact_shard_index},
};
use crab_types::pointer::Pointer;
use crab_xet::{
    shard::{
        FileDataSequenceEntry, FileDataSequenceHeader, MDBFileInfo, MDBXorbInfo, ShardWriter,
        XorbChunkSequenceEntry, XorbChunkSequenceHeader,
    },
    xorb::{
        builder::{RunId, XorbBuilder},
        format::Chunk,
    },
};
use futures_util::TryStreamExt;
use object_store::{
    ObjectStore,
    memory::InMemory,
    throttle::{ThrottleConfig, ThrottledStore},
};

use super::*;

const LFS_HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

fn lfs(size: u64) -> PointerDependency {
    let pointer = LfsPointer::parse(
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{LFS_HASH}\nsize {size}\n")
            .as_bytes(),
    )
    .unwrap();
    PointerDependency {
        git_size: 0,
        blob: ObjectId::from_bytes_or_panic(&[2; 20]),
        pointer: PointerKind::Lfs(pointer),
    }
}

fn limits() -> DependencyProofLimits {
    DependencyProofLimits {
        max_dependencies: 8,
        max_total_file_bytes: 1024,
        max_duration: Duration::from_secs(10),
        lookup: FileIndexLookupLimits {
            max_files: 8,
            max_shard_visits: 8,
            max_shard_bytes: 65536,
            max_recipe_entries: 16,
        },
        content: PointerProofLimits {
            max_file_bytes: 1024,
            max_shard_bytes: 65536,
            max_xorb_bytes: 65536,
            max_read_bytes: 65536,
            max_chunks: 16,
            max_duration: Duration::from_secs(10),
        },
    }
}

async fn fixture(store: Store) -> (StoreLayout<Store>, RepositorySnapshot, PointerDependency) {
    let layout = StoreLayout::new(store.clone(), "dependency-test".to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .unwrap();
    let file_hash = *blake3::hash(b"").as_bytes();
    let mut writer = ShardWriter::new();
    writer
        .add_file(MDBFileInfo {
            metadata: FileDataSequenceHeader::new(MerkleHash::from(file_hash), 0, false, false),
            segments: vec![],
            verification: vec![],
            metadata_ext: None,
        })
        .unwrap();
    let (body, shard) = writer.finalize().unwrap();
    store
        .put(&layout.shard_path(&shard), Bytes::from(body))
        .await
        .unwrap();
    let (index_hash, _, index) = compact_shard_index(1, &[shard.hex()]).unwrap();
    manifest_store::upload_segmented_bulk(
        &store,
        &layout,
        &BulkData {
            shard_index: index,
            pack_index: Default::default(),
        },
    )
    .await
    .unwrap();
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.shard_index_hash = index_hash;
    manifest.seal_git_validation();
    manifest_store::create_manifest(&store, &layout, &manifest)
        .await
        .unwrap();
    let snapshot = manifest_store::read_repository_snapshot(&store, &layout)
        .await
        .unwrap();
    let PointerKind::Lfs(pointer) = lfs(5).pointer else {
        panic!("LFS pointer")
    };
    let path = crab_lfs::LfsObjectStore::object_path_for_prefix(layout.repo_prefix(), &pointer.oid);
    store
        .put(&path, Bytes::from_static(b"hello"))
        .await
        .unwrap();
    (
        layout,
        snapshot,
        PointerDependency {
            git_size: 0,
            blob: ObjectId::from_bytes_or_panic(&[1; 20]),
            pointer: PointerKind::Crab(Pointer {
                file_hash,
                size: 0,
                shard_hint: None,
            }),
        },
    )
}

#[tokio::test]
async fn mixed_batch_verifies_once_without_storage_mutation() {
    let storage = Arc::new(InMemory::new());
    let (layout, snapshot, crab) = fixture(Store::new(storage.clone())).await;
    let before = storage
        .list(None)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect::<BTreeMap<_, _>>()
        .await
        .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store = layout
        .store()
        .clone()
        .with_read_request_observer(Arc::new(move |kind| {
            if matches!(kind, crab_storage::StorageReadKind::Stream) {
                observed.fetch_add(1, Ordering::Relaxed);
            }
        }));
    let layout = StoreLayout::new(store, layout.repo_prefix().to_owned());
    verify_dependencies(
        &layout,
        &snapshot,
        &[crab, lfs(5), lfs(5)],
        limits(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let after = storage
        .list(None)
        .map_ok(|meta| (meta.location, (meta.e_tag, meta.size)))
        .try_collect::<BTreeMap<_, _>>()
        .await
        .unwrap();
    assert_eq!((after, reads.load(Ordering::Relaxed)), (before, 1));
}

#[tokio::test]
async fn invalid_batches_reject_before_any_origin_read() {
    let (layout, snapshot, _) = fixture(Store::new(Arc::new(InMemory::new()))).await;
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store = layout
        .store()
        .clone()
        .with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));
    let layout = StoreLayout::new(store, layout.repo_prefix().to_owned());
    for (dependencies, budget) in [
        (vec![lfs(5), lfs(6)], limits()),
        (
            vec![lfs(5)],
            DependencyProofLimits {
                max_dependencies: 0,
                ..limits()
            },
        ),
        (
            vec![lfs(5)],
            DependencyProofLimits {
                max_total_file_bytes: 4,
                ..limits()
            },
        ),
        (vec![lfs(1025)], limits()),
        (
            vec![PointerDependency {
                git_size: 0,
                blob: ObjectId::null(gix_hash::Kind::Sha1),
                pointer: PointerKind::NotAPointer,
            }],
            limits(),
        ),
    ] {
        assert!(
            verify_dependencies(
                &layout,
                &snapshot,
                &dependencies,
                budget,
                &CancellationToken::new()
            )
            .await
            .is_err()
        );
    }
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn missing_crab_dependency_cannot_be_supplied_by_a_hint() {
    let (layout, snapshot, mut crab) = fixture(Store::new(Arc::new(InMemory::new()))).await;
    if let PointerKind::Crab(pointer) = &mut crab.pointer {
        pointer.file_hash = [9; 32];
        pointer.shard_hint = Some([8; 32]);
    }
    assert!(matches!(
        verify_dependencies(
            &layout,
            &snapshot,
            &[crab],
            limits(),
            &CancellationToken::new()
        )
        .await,
        Err(DependencyProofError::Invalid { .. })
    ));
}

#[tokio::test]
async fn lfs_corruption_and_missing_content_retain_blob_context() {
    let (layout, snapshot, _) = fixture(Store::new(Arc::new(InMemory::new()))).await;
    let PointerKind::Lfs(pointer) = lfs(5).pointer else {
        panic!("LFS")
    };
    let path = crab_lfs::LfsObjectStore::object_path_for_prefix(layout.repo_prefix(), &pointer.oid);
    layout.store().delete(&path).await.unwrap();
    layout
        .store()
        .put(&path, Bytes::from_static(b"wrong"))
        .await
        .unwrap();
    let corrupt = verify_dependencies(
        &layout,
        &snapshot,
        &[lfs(5)],
        limits(),
        &CancellationToken::new(),
    )
    .await;
    layout.store().delete(&path).await.unwrap();
    let missing = verify_dependencies(
        &layout,
        &snapshot,
        &[lfs(5)],
        limits(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        (corrupt, missing),
        (
            Err(DependencyProofError::Lfs {
                source: crab_lfs::LfsError::ObjectCorrupt { .. },
                ..
            }),
            Err(DependencyProofError::Lfs {
                source: crab_lfs::LfsError::ObjectMissing { .. },
                ..
            })
        )
    ));
}

#[tokio::test]
async fn batch_deadline_covers_pending_lfs_and_cancellation() {
    let throttled = Arc::new(ThrottledStore::new(
        InMemory::new(),
        ThrottleConfig::default(),
    ));
    let (layout, snapshot, _) = fixture(Store::new(throttled.clone())).await;
    throttled.config_mut(|config| config.wait_get_per_call = Duration::from_secs(5));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled = verify_dependencies(&layout, &snapshot, &[lfs(5)], limits(), &cancel).await;
    let deadline = verify_dependencies(
        &layout,
        &snapshot,
        &[lfs(5)],
        DependencyProofLimits {
            max_duration: Duration::from_millis(10),
            ..limits()
        },
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        (cancelled, deadline),
        (
            Err(DependencyProofError::Cancelled),
            Err(DependencyProofError::Deadline)
        )
    ));
}

#[tokio::test]
async fn capsule_catalog_selects_and_verifies_crab_content() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "capsule-dependency-test".to_owned(),
    );
    let chunk = Chunk::new(Bytes::from_static(b"capsule dependency"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(1)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let xorb_hash = xorb.hash.hex();
    let mut writer = ShardWriter::new();
    writer
        .add_xorb(Arc::new(MDBXorbInfo {
            metadata: XorbChunkSequenceHeader::new(xorb.hash, 1usize, chunk.data.len()),
            chunks: vec![XorbChunkSequenceEntry::new(
                chunk.hash,
                chunk.data.len(),
                0u32,
            )],
        }))
        .unwrap();
    let file_hash = *blake3::hash(&chunk.data).as_bytes();
    writer
        .add_file(MDBFileInfo {
            metadata: FileDataSequenceHeader::new(MerkleHash::from(file_hash), 1, false, false),
            segments: vec![FileDataSequenceEntry::new(
                xorb.hash,
                chunk.data.len() as u32,
                0u32,
                1u32,
            )],
            verification: vec![],
            metadata_ext: None,
        })
        .unwrap();
    let (shard_body, shard_hash) = writer.finalize().unwrap();
    layout
        .store()
        .put(&layout.xorb_path(&xorb.hash), xorb.bytes.clone())
        .await
        .unwrap();
    layout
        .store()
        .put(
            &layout.shard_path(&shard_hash),
            Bytes::from(shard_body.clone()),
        )
        .await
        .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            xorb_hash.clone(),
            XorbCatalogEntry::new(
                xorb.bytes.len() as u64,
                blake3::hash(&xorb.bytes).to_hex().to_string(),
                vec![XorbChunkEntry::new(
                    chunk.hash.hex(),
                    chunk.data.len() as u32,
                )],
            ),
        )
        .unwrap();
    catalog
        .insert_shard(
            shard_hash.hex(),
            ShardCatalogEntry::new(shard_body.len() as u64, vec![xorb_hash]),
        )
        .unwrap();
    catalog
        .insert_file(
            MerkleHash::from(file_hash).hex(),
            FileCatalogEntry::new(chunk.data.len() as u64, shard_hash.hex()),
        )
        .unwrap();
    catalog.encode().unwrap();
    let dependency = PointerDependency {
        git_size: 0,
        blob: ObjectId::from_bytes_or_panic(&[3; 20]),
        pointer: PointerKind::Crab(Pointer {
            file_hash,
            size: chunk.data.len() as u64,
            shard_hint: Some([9; 32]),
        }),
    };
    verify_capsule_dependencies_except_prepared(
        &layout,
        &catalog,
        &[dependency],
        &BTreeSet::new(),
        &BTreeSet::new(),
        limits(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn capsule_catalog_rejects_missing_content_before_origin_reads() {
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));
    let layout = StoreLayout::new(store, "capsule-missing-test".to_owned());
    let dependency = PointerDependency {
        git_size: 0,
        blob: ObjectId::from_bytes_or_panic(&[4; 20]),
        pointer: PointerKind::Crab(Pointer {
            file_hash: [7; 32],
            size: 10,
            shard_hint: Some([8; 32]),
        }),
    };
    let result = verify_capsule_dependencies_except_prepared(
        &layout,
        &PointerCatalog::new(),
        &[dependency],
        &BTreeSet::new(),
        &BTreeSet::new(),
        limits(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(result, Err(DependencyProofError::Invalid { .. })));
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn literal_evidence_requires_exact_blob_length_and_refuses_prepared_native_binding() {
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let store =
        Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::Relaxed);
        }));
    let layout = StoreLayout::new(store, "literal-proof".to_owned());
    let pointer = Pointer {
        file_hash: [7; 32],
        size: 100,
        shard_hint: None,
    };
    let bytes = pointer.serialize();
    let oid = crab_git::incoming_pack::GeneratedObject::new(gix_object::Kind::Blob, bytes.clone())
        .unwrap()
        .oid();
    for (length, prepared, accepted) in [
        (bytes.len() as u64, false, true),
        (bytes.len() as u64 + 1, false, false),
        (bytes.len() as u64, true, false),
    ] {
        let dependency = PointerDependency {
            blob: oid,
            git_size: bytes.len() as u64,
            pointer: PointerKind::Crab(pointer.clone()),
        };
        let mut catalog = PointerCatalog::new();
        catalog.insert_literal(oid.to_string(), length).unwrap();
        let excluded = if prepared {
            BTreeSet::from([oid])
        } else {
            BTreeSet::new()
        };
        let result = verify_capsule_dependencies_except_prepared(
            &layout,
            &catalog,
            &[dependency],
            &excluded,
            &BTreeSet::new(),
            limits(),
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "length={length} prepared={prepared}: {result:?}"
        );
    }
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn prepared_native_exclusion_is_exact_blob_identity_not_payload_hash() {
    let layout = StoreLayout::new(
        Store::new(Arc::new(InMemory::new())),
        "literal-and-native".into(),
    );
    let pointer = Pointer {
        file_hash: [7; 32],
        size: 100,
        shard_hint: None,
    };
    let managed = pointer.serialize();
    let literal = String::from_utf8(managed.clone())
        .unwrap()
        .replace("https://crab.build/", "https://crab.dev/")
        .into_bytes();
    let managed_oid = crab_git::pointer_intent::blob_id(&managed).unwrap();
    let literal_oid = crab_git::pointer_intent::blob_id(&literal).unwrap();
    let dependencies = [
        PointerDependency {
            blob: literal_oid,
            git_size: literal.len() as u64,
            pointer: PointerKind::Crab(pointer.clone()),
        },
        PointerDependency {
            blob: managed_oid,
            git_size: managed.len() as u64,
            pointer: PointerKind::Crab(pointer),
        },
    ];
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_literal(literal_oid.to_string(), literal.len() as u64)
        .unwrap();
    verify_capsule_dependencies_except_prepared(
        &layout,
        &catalog,
        &dependencies,
        &BTreeSet::from([managed_oid]),
        &BTreeSet::new(),
        limits(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
}
