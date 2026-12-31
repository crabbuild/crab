use std::collections::BTreeMap;

use super::*;
use crate::metadata::manifest::{
    RefJournalEdit, RefJournalTransaction, commit_ref_journal_transaction, read_ref_journal_head,
};
use bytes::Bytes;
use crab_xet::shard::{
    FileDataSequenceEntry, FileDataSequenceHeader, MDBFileInfo, MDBXorbInfo,
    XorbChunkSequenceEntry, XorbChunkSequenceHeader,
};
use object_store::ObjectStoreExt as _;
use object_store::memory::InMemory;
use object_store::multipart::MultipartStore as _;
use std::sync::Arc;

pub(super) fn test_store() -> (Store, String) {
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    (store, "test-repo".to_string())
}

fn hash_from_seed(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed, seed, seed])
}

pub(super) fn shard_with_file(
    file_hash: MerkleHash,
    xorb_hash: MerkleHash,
) -> (Vec<u8>, MerkleHash) {
    let mut shard = crab_xet::shard::ShardWriter::new();
    shard
        .add_xorb(Arc::new(MDBXorbInfo {
            metadata: XorbChunkSequenceHeader::new(xorb_hash, 1usize, 1024usize),
            chunks: vec![XorbChunkSequenceEntry::new(file_hash, 1024u32, 0u32)],
        }))
        .expect("add xorb");
    shard
        .add_file(MDBFileInfo {
            metadata: FileDataSequenceHeader::new(file_hash, 1u32, false, false),
            segments: vec![FileDataSequenceEntry::new(xorb_hash, 1024u32, 0u32, 1u32)],
            verification: vec![],
            metadata_ext: None,
        })
        .expect("add file");
    shard.finalize().expect("finalize shard")
}

pub(super) fn test_xorb(data: &[u8]) -> (MerkleHash, Bytes) {
    use crab_xet::xorb::builder::{RunId, XorbBuilder};
    use crab_xet::xorb::format::Chunk;

    let chunk = Chunk::new(Bytes::copy_from_slice(data));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).expect("push xorb chunk");
    let xorb = builder
        .finalize()
        .expect("finalize xorb")
        .pop()
        .expect("one xorb");
    (xorb.hash, xorb.bytes)
}

pub(super) async fn upload_shard(
    store: &Store,
    router: &StoreLayout,
    shard_hash: &MerkleHash,
    bytes: Vec<u8>,
) {
    store
        .put(
            &router.global_path("shards", &shard_hash.hex()),
            Bytes::from(bytes),
        )
        .await
        .expect("upload shard");
}

async fn seed_file_index(store: &Store, prefix: &str, entries: &[(MerkleHash, MerkleHash)]) {
    let router = StoreLayout::new(store.clone(), prefix.to_owned());
    let (manifest, _) = crate::metadata::manifest::read_manifest(store, &router)
        .await
        .expect("read committed manifest");
    let shard_index_hash =
        MerkleHash::from_hex(&manifest.shard_index_hash).expect("valid committed shard-index hash");
    let metadb = crate::metadata::MetaDb::new(
        Arc::clone(store.inner()),
        prefix.to_owned(),
        crate::metadata::MetaDbConfig::for_repo(prefix),
    );
    let guard = crate::metadata::MetaDbGuard::new(metadb);
    let file_store = guard.file_index().await.expect("file_index");
    let mut txn = guard.new_transaction().expect("transaction");
    let committed = entries
        .iter()
        .map(|(file_hash, shard_hash)| {
            (
                *file_hash,
                crab_metadata::value_codec::CommittedFileRecord {
                    recipe_hash: [0xC9; 32],
                    shard_hash: *shard_hash,
                    committed_generation: manifest.generation,
                    shard_index_hash,
                },
            )
        })
        .collect::<Vec<_>>();
    file_store.save_committed_batch(&mut txn, &committed);
    guard.commit(txn).await.expect("commit file_index");
    guard.close().await.expect("close file_index seed");
}

fn pack_entry(pack_id: &str, size: u64) -> PackManifestEntry {
    PackManifestEntry {
        pack_id: pack_id.to_owned(),
        size,
        content_hash: pack_id.to_owned(),
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }
}

pub(super) async fn write_manifest(
    store: &Store,
    prefix: &str,
    shard_hashes: &[&str],
    packs: &[PackManifestEntry],
) {
    use crate::metadata::manifest::{
        BulkData, Manifest, compact_pack_index, compact_shard_index, create_manifest,
        upload_segmented_bulk,
    };

    let router = StoreLayout::new(store.clone(), prefix.to_owned());
    crate::core::remote_layout::initialize(store, &router)
        .await
        .unwrap();
    let shards = shard_hashes
        .iter()
        .map(|hash| (*hash).to_owned())
        .collect::<Vec<_>>();
    let (shard_index_hash, _shard_index, shard_write) = compact_shard_index(1, &shards).unwrap();
    let (pack_index_hash, _pack_index, pack_write) = compact_pack_index(1, packs).unwrap();
    let bulk = BulkData {
        shard_index: shard_write,
        pack_index: pack_write,
    };
    upload_segmented_bulk(store, &router, &bulk).await.unwrap();

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.shard_index_hash = shard_index_hash;
    manifest.pack_index_hash = pack_index_hash;
    manifest.seal_git_validation();
    create_manifest(store, &router, &manifest).await.unwrap();
}

pub(super) async fn capsule_checker_fixture() -> (
    Store,
    String,
    crab_metadata::capsule_protocol::RootSnapshot,
    MerkleHash,
    MerkleHash,
) {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        FileCatalogEntry, PointerCatalog, ShardCatalogEntry, XorbCatalogEntry, XorbChunkEntry,
    };

    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let content = [0x61; 1024];
    let (xorb_hash, xorb_bytes) = test_xorb(&content);
    let parser = XorbParser::parse(xorb_bytes.clone()).unwrap();
    assert_eq!(parser.num_chunks(), 1);
    let chunk = parser.chunk_meta(0).unwrap();
    // File identity uses ordinary Blake3; Xet's chunk hash is keyed.
    let file_hash = MerkleHash::from(*blake3::hash(&content).as_bytes());
    let placement = crab_xet::xorb::format::ChunkPlacement {
        chunk_hash: chunk.hash,
        xorb_hash,
        chunk_index: 0,
        uncompressed_size: chunk.uncompressed_len,
    };
    let placements = HashMap::from([(chunk.hash, placement.clone())]);
    let mut shard = crab_xet::shard::ShardWriter::new();
    shard
        .add_xorb(Arc::new(
            crab_xet::shard::xorb_info_from_placements(xorb_hash, &[placement]).unwrap(),
        ))
        .unwrap();
    shard
        .add_file(
            crab_xet::shard::file_info_from_placements(file_hash, &[chunk.hash], &placements)
                .unwrap(),
        )
        .unwrap();
    let (shard_bytes, shard_hash) = shard.finalize().unwrap();
    store
        .put(&router.xorb_path(&xorb_hash), xorb_bytes.clone())
        .await
        .unwrap();
    upload_shard(&store, &router, &shard_hash, shard_bytes.clone()).await;

    let chunks = (0..parser.num_chunks())
        .map(|index| {
            let chunk = parser.chunk_meta(index).unwrap();
            XorbChunkEntry::new(chunk.hash.hex(), chunk.uncompressed_len)
        })
        .collect();
    let mut delta = PointerCatalog::new();
    delta
        .insert_xorb(
            xorb_hash.hex(),
            XorbCatalogEntry::new(
                xorb_bytes.len() as u64,
                blake3::hash(&xorb_bytes).to_hex().to_string(),
                chunks,
            ),
        )
        .unwrap();
    delta
        .insert_shard(
            shard_hash.hex(),
            ShardCatalogEntry::new(shard_bytes.len() as u64, vec![xorb_hash.hex()]),
        )
        .unwrap();
    delta
        .insert_file(
            file_hash.hex(),
            FileCatalogEntry::new(content.len() as u64, shard_hash.hex()),
        )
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
        vec![CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            delta.encode_delta().unwrap(),
        )],
    )
    .unwrap();
    let root = crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    let cleanup_transaction = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some("2".repeat(40)),
            None,
            None,
        )],
    )
    .unwrap();
    let cleanup_capsule = Capsule::build(&cleanup_transaction, Vec::new(), Vec::new()).unwrap();
    let root =
        crab_write::capsule_protocol::publish(&layout, root, &cleanup_transaction, cleanup_capsule)
            .await
            .unwrap();
    (store, prefix, root, xorb_hash, shard_hash)
}

async fn seed_git_locator(
    store: &Store,
    prefix: &str,
    pack: &PackManifestEntry,
    coverage_generation: u64,
    coverage_pack_index_hash: MerkleHash,
    recorded_object_count: u64,
    recorded_pack_size: u64,
) {
    let (manifest, _) = read_manifest(store, &StoreLayout::new(store.clone(), prefix.to_owned()))
        .await
        .expect("read manifest");
    let pack_index_hash =
        MerkleHash::from_hex(&manifest.pack_index_hash).expect("manifest pack-index hash");
    let pack_id = MerkleHash::from_hex(&pack.pack_id).expect("manifest pack id");
    let mut writer = crab_metadata::git_object_locator::GitObjectLocatorWriter::open(
        Arc::clone(store.inner()),
        prefix,
    )
    .await
    .expect("open Git locator writer");
    writer
        .bind_packs(&[crab_metadata::git_object_locator::GitPackLocatorRecord {
            pack_id,
            committed_generation: manifest.generation,
            pack_index_hash,
            object_count: recorded_object_count,
            pack_size: recorded_pack_size,
        }])
        .await
        .expect("bind Git locator pack");
    writer
        .set_coverage(crab_metadata::git_object_locator::GitLocatorCoverage {
            generation: coverage_generation,
            pack_index_hash: coverage_pack_index_hash,
        })
        .await
        .expect("set Git locator coverage");
    writer.close().await.expect("close Git locator writer");
}

#[tokio::test]
async fn checker_empty_repo_reports_no_issues() {
    let (store, prefix) = test_store();
    let checker = StoreChecker::new(store, prefix);

    let git_issues = checker.check_git_objects().await.unwrap();
    assert!(git_issues.is_empty());

    let data_issues = checker.check_data_chain().await.unwrap();
    assert!(data_issues.is_empty());

    let pack_issues = checker.check_pack_list().await.unwrap();
    assert!(pack_issues.is_empty());

    let lock_issues = checker.check_push_locks(SystemTime::now()).await.unwrap();
    assert!(lock_issues.is_empty());

    let shard_issues = checker.check_shard_list_divergence().await.unwrap();
    assert!(shard_issues.is_empty());
}

#[tokio::test]
async fn capsule_data_check_rejects_corrupt_browse_lifetime() {
    let (store, prefix, root, _, _) = capsule_checker_fixture().await;
    let checker = StoreChecker::for_capsule_repository(store.clone(), prefix, root)
        .await
        .unwrap();
    assert!(checker.check_data_chain().await.unwrap().is_empty());
    store
        .put(
            &checker.router.repo_path("v2/browse-retention"),
            bytes::Bytes::from_static(b"corrupt"),
        )
        .await
        .unwrap();
    assert!(checker.check_data_chain().await.is_err());
}

#[tokio::test]
async fn capsule_checker_validates_repository_without_legacy_layout() {
    let (store, prefix, root, _, _) = capsule_checker_fixture().await;
    let legacy_layout = StoreLayout::new(store.clone(), prefix.clone()).layout_descriptor_path();
    assert!(matches!(
        store.head(&legacy_layout).await,
        Err(CrabError::NotFound { .. })
    ));

    let checker = StoreChecker::for_capsule_repository(store, prefix, root)
        .await
        .unwrap();
    assert!(checker.check_git_objects().await.unwrap().is_empty());
    let data_issues = checker.check_data_chain().await.unwrap();
    assert!(data_issues.is_empty(), "{data_issues:?}");
    assert!(checker.check_pack_list().await.unwrap().is_empty());
    assert!(
        checker
            .check_shard_list_divergence()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(checker.check_orphan_file_index().await.unwrap().is_empty());
}

#[tokio::test]
async fn capsule_checker_rejects_ref_to_missing_git_object() {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleGitPack, CapsuleRefEdit, CapsuleTransaction,
    };

    let (store, prefix, base, _, _) = capsule_checker_fixture().await;
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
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
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"not-a-git-pack"),
        Bytes::from_static(b"not-an-index"),
        Bytes::from_static(b"not-a-reverse-index"),
        Bytes::from_static(b"not-a-locator"),
        "4".repeat(40),
        1,
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, vec![pack], Vec::new()).unwrap();
    let root = crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    let checker = StoreChecker::for_capsule_repository(store, prefix, root)
        .await
        .unwrap();

    let error = checker
        .check_git_objects()
        .await
        .expect_err("missing reachable Git object must fail fsck");
    assert!(error.to_string().contains("Git"));
}

#[tokio::test]
async fn capsule_checker_reports_missing_catalogued_xorb() {
    let (store, prefix, root, xorb_hash, _) = capsule_checker_fixture().await;
    let router = StoreLayout::new(store.clone(), prefix.clone());
    store.delete(&router.xorb_path(&xorb_hash)).await.unwrap();
    let checker = StoreChecker::for_capsule_repository(store, prefix, root)
        .await
        .unwrap();

    let issues = checker.check_data_chain().await.unwrap();

    assert!(issues.iter().any(|issue| matches!(
        &issue.kind,
        crate::cmd::fsck::IssueKind::MissingXorb { xorb_hash: found }
            if found == &xorb_hash.hex()
    )));
}

#[tokio::test]
async fn capsule_checker_reports_corrupt_catalogued_shard() {
    let (store, prefix, root, _, shard_hash) = capsule_checker_fixture().await;
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let path = router.shard_path(&shard_hash);
    let (body, _) = store.get_with_etag(&path).await.unwrap();
    let mut corrupt = body.to_vec();
    corrupt[0] ^= 1;
    store
        .inner()
        .put(
            &path,
            object_store::PutPayload::from_bytes(bytes::Bytes::from(corrupt)),
        )
        .await
        .unwrap();
    let checker = StoreChecker::for_capsule_repository(store, prefix, root)
        .await
        .unwrap();

    let issues = checker.check_data_chain().await.unwrap();

    assert!(issues.iter().any(|issue| matches!(
        &issue.kind,
        crate::cmd::fsck::IssueKind::CorruptShard { shard_hash: found, .. }
            if found == &shard_hash.hex()
    )));
}

#[tokio::test]
async fn capsule_checker_rejects_missing_retained_history_dependency() {
    let (store, prefix, root, _, _) = capsule_checker_fixture().await;
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let view = crab_read::capsule_protocol::open_view_from_root(
        &layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_FSCK_CAPSULE_BYTES,
            max_frontier_bytes: MAX_FSCK_FRONTIER_BYTES,
        },
    )
    .await
    .unwrap();
    let historical_run = view.capsule_run_pointers()[0].clone();
    let layer = crab_metadata::capsule_protocol::PackLayer::build(
        &crab_metadata::capsule_protocol::CapsuleGitPack::new(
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
    layout
        .store()
        .put(
            &layout.capsule_pack_layer_path(layer.hash()),
            layer.bytes().clone(),
        )
        .await
        .unwrap();
    let checkpoint = crab_metadata::capsule_protocol::LayeredCheckpoint::build(
        view.root().root().generation(),
        view.root().digest(),
        vec![layer.source_descriptor().unwrap()],
        view.pointer_catalog().await.unwrap(),
        None,
    )
    .unwrap();
    let root = crab_write::capsule_protocol::publish_ref_layered_checkpoint(
        &layout,
        view.root_snapshot().clone(),
        &checkpoint,
        view.refs().clone(),
        view.peeled_refs().clone(),
        view.visible_ref_transactions().clone(),
        view.capsule_run_pointers().to_vec(),
    )
    .await
    .unwrap();
    store
        .delete(&router.capsule_path(historical_run.hash()))
        .await
        .unwrap();

    let error = match StoreChecker::for_capsule_repository(store, prefix, root).await {
        Ok(_) => panic!("fsck must load every authenticated history dependency"),
        Err(error) => error,
    };

    assert!(matches!(error, CrabError::NotFound { .. }));
}

#[tokio::test]
async fn checker_reads_unified_manifest_lists() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let pack_id = hash_from_seed(1).hex();
    write_manifest(&store, &prefix, &["shard-a"], &[pack_entry(&pack_id, 4)]).await;

    store
        .put(&router.pack_path(&pack_id), Bytes::from_static(b"pack"))
        .await
        .unwrap();
    store
        .put(
            &router.pack_index_path(&pack_id),
            Bytes::from_static(b"index"),
        )
        .await
        .unwrap();
    store
        .put(
            &router.global_path("shards", "shard-a"),
            Bytes::from_static(b"shard"),
        )
        .await
        .unwrap();
    store
        .put(
            &router.global_path("shards", "unrelated-other-repo-shard"),
            Bytes::from_static(b"other"),
        )
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    assert!(checker.check_pack_list().await.unwrap().is_empty());
    assert!(
        checker
            .check_shard_list_divergence()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn checker_reads_uncompacted_journal_lists() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    write_manifest(&store, &prefix, &[], &[]).await;
    let pack_id = hash_from_seed(30).hex();
    let shard_hash = hash_from_seed(31).hex();
    let ref_name = "refs/heads/main";
    let head = read_ref_journal_head(&store, &router, ref_name)
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([(ref_name.to_owned(), head.visible_transaction.clone())]),
        vec![RefJournalEdit {
            ref_name: ref_name.to_owned(),
            old_oid: None,
            new_oid: Some("a".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        vec![pack_entry(&pack_id, 4)],
        vec![shard_hash.clone()],
    )
    .unwrap();
    commit_ref_journal_transaction(&store, &router, &transaction, &[head])
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    let packs = checker.load_pack_list().await.unwrap();
    let shards = checker.load_shard_list().await.unwrap();

    assert_eq!(packs.entries[0].pack_id, pack_id);
    assert_eq!(shards.entries, vec![shard_hash]);
}

#[tokio::test]
async fn checker_detects_manifest_file_missing_from_file_index_db() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_hash = hash_from_seed(10);
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, hash_from_seed(20));
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_data_chain().await.unwrap();
    assert!(
        issues
            .iter()
            .any(|issue| matches!(&issue.kind, crate::cmd::fsck::IssueKind::MissingFileIndex { file_hash: found } if found == &file_hash.hex()))
    );
}

#[tokio::test]
async fn checker_accepts_manifest_file_present_in_file_index_db() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_hash = hash_from_seed(11);
    let (xorb_hash, xorb_bytes) = test_xorb(b"fsck xorb body");
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, xorb_hash);
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    store
        .put(&router.xorb_path(&xorb_hash), xorb_bytes)
        .await
        .unwrap();
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;
    seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_data_chain().await.unwrap();
    assert!(!issues.iter().any(|issue| matches!(
        issue.kind,
        crate::cmd::fsck::IssueKind::MissingFileIndex { .. }
    )));
    assert!(
        !issues
            .iter()
            .any(|issue| matches!(issue.kind, crate::cmd::fsck::IssueKind::MissingXorb { .. }))
    );
}

#[tokio::test]
async fn pointer_data_verification_accepts_complete_recipe() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let content = [0x11; 1024];
    let file_bytes = blake3::hash(&content).into();
    let file_hash = MerkleHash::from(file_bytes);
    let (xorb_hash, xorb_bytes) = test_xorb(&content);
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, xorb_hash);
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    store
        .put(&router.xorb_path(&xorb_hash), xorb_bytes)
        .await
        .unwrap();
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;
    seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;

    let result = StoreChecker::new(store, prefix)
        .verify_pointer_data(
            &read_repository_snapshot(router.store(), &router)
                .await
                .unwrap(),
            &[Pointer {
                file_hash: file_bytes,
                size: 1024,
                shard_hint: None,
            }],
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.verified, 1);
    assert!(result.issues.is_empty());
}

#[tokio::test]
async fn pointer_verification_preserves_scope_without_acceleration() {
    use futures_util::TryStreamExt;

    for scoped in [false, true] {
        let (mut store, prefix) = test_store();
        if scoped {
            store = store.with_storage_scope(crab_types::storage::StorageScope {
                repo_prefix: "physical/repo".to_owned(),
                global_prefix: "physical/data".to_owned(),
                source_repo: prefix.clone(),
                scope_hash: "test-scope".to_owned(),
            });
        }
        let router = StoreLayout::new(store.clone(), prefix.clone());
        let content = [0x24; 1024];
        let file_bytes = blake3::hash(&content).into();
        let file_hash = MerkleHash::from(file_bytes);
        let (xorb_hash, xorb_bytes) = test_xorb(&content);
        let (shard_bytes, shard_hash) = shard_with_file(file_hash, xorb_hash);
        upload_shard(&store, &router, &shard_hash, shard_bytes).await;
        store
            .put(&router.xorb_path(&xorb_hash), xorb_bytes)
            .await
            .unwrap();
        write_manifest(&store, &prefix, &[shard_hash.hex().as_str()], &[]).await;
        let before = store
            .inner()
            .list(None)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let result = StoreChecker::new(store.clone(), prefix)
            .verify_pointer_data(
                &read_repository_snapshot(&store, &router).await.unwrap(),
                &[Pointer {
                    file_hash: file_bytes,
                    size: 1024,
                    shard_hint: None,
                }],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let after = store
            .inner()
            .list(None)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            (result.verified, result.issues, after),
            (1, Vec::new(), before),
            "scoped={scoped}"
        );
    }
}

#[tokio::test]
async fn recipe_digest_is_independent_of_pointer_order_and_duplicates() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let mut pointers = Vec::new();
    let mut shards = Vec::new();
    for seed in [0x31, 0x32] {
        let content = [seed; 1024];
        let file_bytes = blake3::hash(&content).into();
        let (xorb_hash, xorb_bytes) = test_xorb(&content);
        let (body, shard_hash) = shard_with_file(MerkleHash::from(file_bytes), xorb_hash);
        upload_shard(&store, &router, &shard_hash, body).await;
        store
            .put(&router.xorb_path(&xorb_hash), xorb_bytes)
            .await
            .unwrap();
        shards.push(shard_hash.hex());
        pointers.push(Pointer {
            file_hash: file_bytes,
            size: 1024,
            shard_hint: None,
        });
    }
    write_manifest(
        &store,
        &prefix,
        &shards.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
    )
    .await;
    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();
    let checker = StoreChecker::new(store, prefix);
    let mut results = Vec::new();
    for input in [
        pointers.clone(),
        vec![pointers[1].clone(), pointers[0].clone()],
        vec![
            pointers[0].clone(),
            pointers[1].clone(),
            pointers[0].clone(),
        ],
    ] {
        let result = checker
            .verify_pointer_data(&snapshot, &input, &CancellationToken::new())
            .await
            .unwrap();
        results.push((result.verified, result.recipe_digest.unwrap()));
    }
    assert_eq!(results, vec![results[0].clone(); 3]);
}

#[tokio::test]
async fn recipe_digest_changes_when_equivalent_bytes_use_a_different_shard() {
    let content = [0x33; 1024];
    let file_bytes = blake3::hash(&content).into();
    let file_hash = MerkleHash::from(file_bytes);
    let mut proofs = Vec::new();
    for add_metadata in [false, true] {
        let (store, prefix) = test_store();
        let router = StoreLayout::new(store.clone(), prefix.clone());
        let (xorb_hash, xorb_bytes) = test_xorb(&content);
        let (mut body, mut shard_hash) = shard_with_file(file_hash, xorb_hash);
        if add_metadata {
            let reader = ShardReader::from_bytes(Bytes::from(body), shard_hash);
            let mut file = reader.get_file_info(&file_hash).unwrap().unwrap();
            // Optional file metadata changes the immutable recipe
            // without changing its file bytes or reconstruction terms.
            use sha2::Digest as _;
            let sha256: [u8; 32] = sha2::Sha256::digest(content).into();
            file.metadata_ext
                .get_or_insert_with(Default::default)
                .sha256 = MerkleHash::from(sha256);
            file.metadata = crab_xet::shard::FileDataSequenceHeader::new(file_hash, 1, false, true);
            let mut writer = crab_xet::shard::ShardWriter::new();
            writer
                .add_xorb(Arc::new(reader.get_xorb_info(&xorb_hash).unwrap().unwrap()))
                .unwrap();
            writer.add_file(file).unwrap();
            (body, shard_hash) = writer.finalize().unwrap();
        }
        upload_shard(&store, &router, &shard_hash, body).await;
        store
            .put(&router.xorb_path(&xorb_hash), xorb_bytes)
            .await
            .unwrap();
        write_manifest(&store, &prefix, &[shard_hash.hex().as_str()], &[]).await;
        let snapshot = read_repository_snapshot(&store, &router).await.unwrap();
        let result = StoreChecker::new(store, prefix)
            .verify_pointer_data(
                &snapshot,
                &[Pointer {
                    file_hash: file_bytes,
                    size: 1024,
                    shard_hint: None,
                }],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.verified, 1);
        proofs.push(result.recipe_digest.unwrap());
    }
    assert_ne!(proofs[0], proofs[1]);
}

#[tokio::test]
async fn pointer_data_verification_reports_missing_xorb() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_bytes = [0x12; 32];
    let file_hash = MerkleHash::from(file_bytes);
    let missing_xorb = hash_from_seed(81);
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, missing_xorb);
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;
    seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;

    let result = StoreChecker::new(store, prefix)
        .verify_pointer_data(
            &read_repository_snapshot(router.store(), &router)
                .await
                .unwrap(),
            &[Pointer {
                file_hash: file_bytes,
                size: 1024,
                shard_hint: None,
            }],
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.verified, 0);
    assert_eq!(result.issues[0].kind, PointerDataIssueKind::Missing);
    assert!(result.issues[0].detail.contains("xorb"));
}

#[tokio::test]
async fn pointer_data_verification_reports_size_mismatch() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_bytes = [0x13; 32];
    let file_hash = MerkleHash::from(file_bytes);
    let (xorb_hash, xorb_bytes) = test_xorb(b"mirror pointer size");
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, xorb_hash);
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    store
        .put(&router.xorb_path(&xorb_hash), xorb_bytes)
        .await
        .unwrap();
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;
    seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;

    let result = StoreChecker::new(store, prefix)
        .verify_pointer_data(
            &read_repository_snapshot(router.store(), &router)
                .await
                .unwrap(),
            &[Pointer {
                file_hash: file_bytes,
                size: 7,
                shard_hint: None,
            }],
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.verified, 0);
    assert_eq!(result.issues[0].kind, PointerDataIssueKind::Corrupt);
    assert!(result.issues[0].detail.contains("declares 7 bytes"));
}

#[tokio::test]
async fn pointer_data_verification_rejects_present_but_invalid_bytes() {
    for corrupt_xorb in [false, true] {
        let (store, prefix) = test_store();
        let router = StoreLayout::new(store.clone(), prefix.clone());
        let content = [0x14; 1024];
        let file_bytes = if corrupt_xorb {
            blake3::hash(&content).into()
        } else {
            [0x14; 32]
        };
        let file_hash = MerkleHash::from(file_bytes);
        let (xorb_hash, mut body) = test_xorb(&content);
        if corrupt_xorb {
            let mut bytes = body.to_vec();
            bytes[0] ^= 1;
            body = Bytes::from(bytes);
        }
        let (shard_body, shard_hash) = shard_with_file(file_hash, xorb_hash);
        upload_shard(&store, &router, &shard_hash, shard_body).await;
        store
            .put(&router.xorb_path(&xorb_hash), body)
            .await
            .unwrap();
        write_manifest(&store, &prefix, &[shard_hash.hex().as_str()], &[]).await;
        seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;
        let result = StoreChecker::new(store, prefix)
            .verify_pointer_data(
                &read_repository_snapshot(router.store(), &router)
                    .await
                    .unwrap(),
                &[Pointer {
                    file_hash: file_bytes,
                    size: 1024,
                    shard_hint: None,
                }],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            result
                .issues
                .iter()
                .map(|issue| issue.kind)
                .collect::<Vec<_>>(),
            vec![PointerDataIssueKind::Corrupt],
            "corrupt_xorb={corrupt_xorb}"
        );
    }
}

#[test]
fn pointer_data_verification_distinguishes_unavailable_from_missing() {
    for error in [
        CrabError::Forbidden {
            path: "xorb".to_owned(),
        },
        CrabError::AuthExpired {
            path: "xorb".to_owned(),
        },
        CrabError::Throttled {
            retry_after: None,
            source: None,
        },
        CrabError::Io(std::io::Error::from(std::io::ErrorKind::TimedOut)),
        CrabError::Cancelled,
    ] {
        assert_eq!(
            PointerDataIssueKind::from_error(&error),
            PointerDataIssueKind::Unverifiable
        );
    }
}

#[tokio::test]
async fn pointer_data_verification_rejects_conflicting_pointer_sizes() {
    let (store, prefix) = test_store();
    write_manifest(&store, &prefix, &[], &[]).await;
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();
    let pointers = [1, 2].map(|size| Pointer {
        file_hash: [42; 32],
        size,
        shard_hint: None,
    });
    assert!(matches!(
        StoreChecker::new(store, prefix)
            .verify_pointer_data(&snapshot, &pointers, &CancellationToken::new())
            .await,
        Err(CrabError::CorruptObject { .. })
    ));
}

#[tokio::test]
async fn checker_detects_shard_referenced_missing_xorb() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_hash = hash_from_seed(14);
    let xorb_hash = hash_from_seed(24);
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, xorb_hash);
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    let shard_hex = shard_hash.hex();
    write_manifest(&store, &prefix, &[shard_hex.as_str()], &[]).await;
    seed_file_index(&store, &prefix, &[(file_hash, shard_hash)]).await;

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_data_chain().await.unwrap();

    assert!(
        issues
            .iter()
            .any(|issue| matches!(&issue.kind, crate::cmd::fsck::IssueKind::MissingXorb { xorb_hash: found } if found == &xorb_hash.hex()))
    );
}

#[tokio::test]
async fn checker_detects_file_index_db_entry_pointing_at_wrong_shard() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let file_hash = hash_from_seed(12);
    let other_file_hash = hash_from_seed(13);
    let (shard_bytes, shard_hash) = shard_with_file(file_hash, hash_from_seed(22));
    let (other_shard_bytes, other_shard_hash) =
        shard_with_file(other_file_hash, hash_from_seed(23));
    upload_shard(&store, &router, &shard_hash, shard_bytes).await;
    upload_shard(&store, &router, &other_shard_hash, other_shard_bytes).await;
    let shard_hex = shard_hash.hex();
    let other_shard_hex = other_shard_hash.hex();
    write_manifest(
        &store,
        &prefix,
        &[shard_hex.as_str(), other_shard_hex.as_str()],
        &[],
    )
    .await;
    seed_file_index(&store, &prefix, &[(file_hash, other_shard_hash)]).await;

    let checker = StoreChecker::new(store.clone(), prefix.clone());
    let issues = checker.check_data_chain().await.unwrap();
    assert!(
        issues
            .iter()
            .any(|issue| matches!(&issue.kind, crate::cmd::fsck::IssueKind::MissingFileIndex { file_hash: found } if found == &file_hash.hex()))
    );

    let repairer = StoreRepairer::new(store, prefix);
    assert!(
        !repairer
            .repair_file_index_entry(&file_hash.hex())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn checker_detects_manifest_pack_missing_in_storage() {
    let (store, prefix) = test_store();
    let pack_id = hash_from_seed(2).hex();
    write_manifest(&store, &prefix, &[], &[pack_entry(&pack_id, 1024)]).await;

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_pack_list().await.unwrap();
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().all(|issue| matches!(
        &issue.kind,
        crate::cmd::fsck::IssueKind::PackListDivergence { .. }
    )));
}

#[tokio::test]
async fn checker_ignores_unreferenced_pack_owned_by_gc() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    let pack_id = hash_from_seed(3).hex();
    write_manifest(&store, &prefix, &[], &[pack_entry(&pack_id, 4)]).await;

    store
        .put(&router.pack_path(&pack_id), Bytes::from_static(b"pack"))
        .await
        .unwrap();
    store
        .put(
            &router.pack_index_path(&pack_id),
            Bytes::from_static(b"index"),
        )
        .await
        .unwrap();
    store
        .put(&router.pack_path("orphan"), Bytes::from_static(b"orphan"))
        .await
        .unwrap();
    store
        .put(
            &router.pack_metadata_path("orphan"),
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_pack_list().await.unwrap();
    assert!(issues.is_empty());
}

#[tokio::test]
async fn checker_reports_missing_git_locator_as_acceleration_damage() {
    let (store, prefix) = test_store();
    let pack_id = hash_from_seed(4).hex();
    write_manifest(&store, &prefix, &[], &[pack_entry(&pack_id, 4)]).await;

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_data_chain().await.unwrap();

    assert!(issues.iter().any(|issue| {
        issue.severity == crate::cmd::fsck::IssueSeverity::Info
            && matches!(
                &issue.kind,
                crate::cmd::fsck::IssueKind::GitLocatorDamage { .. }
            )
    }));
}

#[tokio::test]
async fn checker_accepts_exact_git_locator_coverage_and_pack_binding() {
    let (store, prefix) = test_store();
    let pack = pack_entry(&hash_from_seed(40).hex(), 128);
    write_manifest(&store, &prefix, &[], std::slice::from_ref(&pack)).await;
    let (manifest, _) = read_manifest(&store, &StoreLayout::new(store.clone(), prefix.clone()))
        .await
        .expect("read manifest");
    let pack_index_hash =
        MerkleHash::from_hex(&manifest.pack_index_hash).expect("manifest pack-index hash");
    seed_git_locator(&store, &prefix, &pack, 1, pack_index_hash, 1, 128).await;

    let issues = StoreChecker::new(store, prefix)
        .check_git_locator_entries()
        .await
        .expect("check locator");

    assert!(issues.is_empty());
}

#[tokio::test]
async fn checker_reports_future_git_locator_coverage() {
    let (store, prefix) = test_store();
    let pack = pack_entry(&hash_from_seed(41).hex(), 128);
    write_manifest(&store, &prefix, &[], std::slice::from_ref(&pack)).await;
    let (manifest, _) = read_manifest(&store, &StoreLayout::new(store.clone(), prefix.clone()))
        .await
        .expect("read manifest");
    let pack_index_hash =
        MerkleHash::from_hex(&manifest.pack_index_hash).expect("manifest pack-index hash");
    seed_git_locator(&store, &prefix, &pack, 2, pack_index_hash, 1, 128).await;

    let issues = StoreChecker::new(store, prefix)
        .check_git_locator_entries()
        .await
        .expect("check locator");

    assert!(issues.iter().any(|issue| matches!(
        &issue.kind,
        crate::cmd::fsck::IssueKind::GitLocatorDamage { detail }
            if detail.contains("coverage does not exactly match")
    )));
}

#[tokio::test]
async fn checker_reports_git_locator_pack_size_mismatch() {
    let (store, prefix) = test_store();
    let pack = pack_entry(&hash_from_seed(42).hex(), 128);
    write_manifest(&store, &prefix, &[], std::slice::from_ref(&pack)).await;
    let (manifest, _) = read_manifest(&store, &StoreLayout::new(store.clone(), prefix.clone()))
        .await
        .expect("read manifest");
    let pack_index_hash =
        MerkleHash::from_hex(&manifest.pack_index_hash).expect("manifest pack-index hash");
    seed_git_locator(&store, &prefix, &pack, 1, pack_index_hash, 1, 256).await;

    let issues = StoreChecker::new(store, prefix)
        .check_git_locator_entries()
        .await
        .expect("check locator");

    assert!(issues.iter().any(|issue| matches!(
        &issue.kind,
        crate::cmd::fsck::IssueKind::GitLocatorDamage { detail }
            if detail.contains("no matching current locator record")
    )));
}

#[tokio::test]
async fn checker_detects_manifest_shard_missing_in_global_storage() {
    let (store, prefix) = test_store();
    let router = StoreLayout::new(store.clone(), prefix.clone());
    write_manifest(&store, &prefix, &["missing-shard"], &[]).await;
    store
        .put(
            &router.global_path("shards", "unrelated-other-repo-shard"),
            Bytes::from_static(b"other"),
        )
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    let issues = checker.check_shard_list_divergence().await.unwrap();
    assert_eq!(issues.len(), 1);
    assert!(
        matches!(&issues[0].kind, crate::cmd::fsck::IssueKind::ShardListDivergence { key } if key == "missing-shard")
    );
}

#[tokio::test]
async fn checker_detects_expired_push_lock() {
    let (store, prefix) = test_store();

    let payload = PushLockPayload::new("test-holder", 1000, 300);
    let lock_path = Path::from(push_lock_path(&prefix, "refs/heads/main").unwrap());
    store
        .put(
            &lock_path,
            Bytes::from(serde_json::to_vec(&payload).unwrap()),
        )
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    let now = UNIX_EPOCH + Duration::from_secs(2000);
    let locks = checker.check_push_locks(now).await.unwrap();
    assert_eq!(locks.len(), 1);
    assert!(locks[0].key.contains("heads/main"));
}

#[tokio::test]
async fn checker_ignores_released_push_lock_tombstone() {
    let (store, prefix) = test_store();

    let payload = PushLockPayload::released("test-holder");
    let lock_path = Path::from(push_lock_path(&prefix, "refs/heads/main").unwrap());
    store
        .put(
            &lock_path,
            Bytes::from(serde_json::to_vec(&payload).unwrap()),
        )
        .await
        .unwrap();

    let checker = StoreChecker::new(store, prefix);
    let now = UNIX_EPOCH + Duration::from_secs(2000);
    let locks = checker.check_push_locks(now).await.unwrap();
    assert!(locks.is_empty());
}

#[tokio::test]
async fn repairer_marks_expired_lock_released() {
    let (store, prefix) = test_store();

    let lock_path = push_lock_path(&prefix, "refs/heads/main").unwrap();
    let obj_path = Path::from(lock_path.as_str());
    let payload = PushLockPayload::new("test-holder", 1, 1);
    store
        .put(
            &obj_path,
            Bytes::from(serde_json::to_vec(&payload).unwrap()),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let repairer = StoreRepairer::new(store.clone(), prefix);
    let result = repairer.repair_push_lock(&lock_path).await.unwrap();
    assert!(result);

    let (body, _) = store.get_with_etag(&obj_path).await.unwrap();
    let repaired: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(repaired["holder"], "test-holder");
    assert_eq!(repaired["expires_at"], 0);
}

#[tokio::test]
async fn repairer_missing_lock_succeeds() {
    let (store, prefix) = test_store();
    let repairer = StoreRepairer::new(store, prefix);
    let result = repairer.repair_push_lock("nonexistent/lock").await.unwrap();
    assert!(result);
}

#[tokio::test]
async fn multipart_checker_preserves_invalid_clock_error() {
    let dir = tempfile::tempdir().unwrap();
    let registry =
        crab_staging::MultipartRegistry::open(&dir.path().join("multipart-uploads.sqlite3"))
            .unwrap();
    let (store, prefix) = test_store();
    let checker = StoreChecker::new(store, prefix)
        .with_multipart_journal(Some(Arc::new(MultipartJournal::new(registry))));
    let error = checker
        .check_multipart_uploads(UNIX_EPOCH - Duration::from_secs(1), Duration::ZERO)
        .await
        .expect_err("invalid time must survive the blocking journal adapter");
    let CrabError::Io(source) = error else {
        panic!("unexpected error: {error}")
    };
    assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
    assert!(source.get_ref().unwrap().is::<std::time::SystemTimeError>());
}

#[tokio::test]
async fn checker_and_repairer_abort_exact_journal_destination() {
    let inner = Arc::new(InMemory::new());
    let object_store: Arc<dyn object_store::ObjectStore> = inner.clone();
    let multipart: Arc<dyn object_store::multipart::MultipartStore> = inner.clone();
    let identity = crab_storage::BucketIdentity::new(
        crab_storage::StorageProviderKind::S3,
        "s3.example.test",
        "bucket-a",
    );
    let store = Store::new(object_store)
        .with_bucket_identity(identity.clone())
        .with_multipart(multipart, identity);
    let key = "repo/xorbs/ab/payload";
    let path = Path::from(key);
    let target = store.multipart_target(&path).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut registry =
        crab_staging::MultipartRegistry::open(&dir.path().join("multipart-uploads.sqlite3"))
            .unwrap();
    let claim = match registry
        .claim(
            &crab_staging::MultipartTarget {
                provider: target.provider,
                host: target.host,
                container: target.container,
                key: target.key,
            },
            &[1; 32],
            &[1; 32],
            8,
            8,
            "push-owner",
            100,
            Duration::from_secs(60),
        )
        .unwrap()
    {
        crab_staging::ClaimOutcome::Acquired(claim) => claim,
        crab_staging::ClaimOutcome::Busy => panic!("new upload must be claimable"),
    };
    let upload_id = inner.create_multipart(&path).await.unwrap();
    assert!(
        registry
            .bind_upload(
                &claim.lease,
                upload_id.as_ref(),
                100,
                Duration::from_secs(60)
            )
            .unwrap()
    );
    assert!(registry.release_owned(&claim.lease, 100).unwrap());
    let journal = Arc::new(MultipartJournal::new(registry));
    let checker = StoreChecker::new(store.clone(), "repo".to_owned())
        .with_multipart_journal(Some(Arc::clone(&journal)));
    let uploads = checker
        .check_multipart_uploads(SystemTime::now(), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(uploads.len(), 1);

    let repairer = StoreRepairer::new(store, "repo".to_owned())
        .with_multipart_journal(Some(Arc::clone(&journal)));
    assert!(repairer.abort_multipart(uploads[0].clone()).await.unwrap());
    assert!(
        checker
            .check_multipart_uploads(SystemTime::now(), Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn multipart_repair_preserves_row_when_configured_endpoint_changed() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry =
        crab_staging::MultipartRegistry::open(&dir.path().join("multipart-uploads.sqlite3"))
            .unwrap();
    let claim = match registry
        .claim(
            &crab_staging::MultipartTarget {
                provider: "s3".to_owned(),
                host: "old-s3.example.test".to_owned(),
                container: "shared-bucket".to_owned(),
                key: "repo/xorbs/old".to_owned(),
            },
            &[2; 32],
            &[2; 32],
            8,
            8,
            "push-owner",
            100,
            Duration::from_secs(60),
        )
        .unwrap()
    {
        crab_staging::ClaimOutcome::Acquired(claim) => claim,
        crab_staging::ClaimOutcome::Busy => panic!("new upload must be claimable"),
    };
    assert!(registry.release_owned(&claim.lease, 100).unwrap());
    let journal = Arc::new(MultipartJournal::new(registry));
    let inner = Arc::new(InMemory::new());
    let object_store: Arc<dyn object_store::ObjectStore> = inner.clone();
    let multipart: Arc<dyn object_store::multipart::MultipartStore> = inner;
    let identity = crab_storage::BucketIdentity::new(
        crab_storage::StorageProviderKind::S3,
        "new-s3.example.test",
        "shared-bucket",
    );
    let store = Store::new(object_store)
        .with_bucket_identity(identity.clone())
        .with_multipart(multipart, identity);
    let checker = StoreChecker::new(store.clone(), "repo".to_owned())
        .with_multipart_journal(Some(Arc::clone(&journal)));
    let upload = checker
        .check_multipart_uploads(SystemTime::now(), Duration::ZERO)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let repairer = StoreRepairer::new(store, "repo".to_owned())
        .with_multipart_journal(Some(Arc::clone(&journal)));

    assert!(!repairer.abort_multipart(upload).await.unwrap());
    assert_eq!(
        checker
            .check_multipart_uploads(SystemTime::now() + Duration::from_secs(1), Duration::ZERO,)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn multipart_repair_refuses_row_replaced_after_check() {
    let inner = Arc::new(InMemory::new());
    let object_store: Arc<dyn object_store::ObjectStore> = inner.clone();
    let multipart: Arc<dyn object_store::multipart::MultipartStore> = inner.clone();
    let identity = crab_storage::BucketIdentity::new(
        crab_storage::StorageProviderKind::S3,
        "s3.example.test",
        "bucket-a",
    );
    let store = Store::new(object_store)
        .with_bucket_identity(identity.clone())
        .with_multipart(multipart, identity);
    let key = "repo/xorbs/ab/payload";
    let path = Path::from(key);
    let target = store.multipart_target(&path).unwrap();
    let staging_target = crab_staging::MultipartTarget {
        provider: target.provider.clone(),
        host: target.host.clone(),
        container: target.container.clone(),
        key: target.key.clone(),
    };
    let dir = tempfile::tempdir().unwrap();
    let mut registry =
        crab_staging::MultipartRegistry::open(&dir.path().join("multipart-uploads.sqlite3"))
            .unwrap();
    let first = match registry
        .claim(
            &staging_target,
            &[1; 32],
            &[1; 32],
            8,
            8,
            "push-1",
            100,
            Duration::from_secs(60),
        )
        .unwrap()
    {
        crab_staging::ClaimOutcome::Acquired(claim) => claim,
        crab_staging::ClaimOutcome::Busy => panic!("new upload must be claimable"),
    };
    let old_upload_id = inner.create_multipart(&path).await.unwrap();
    assert!(
        registry
            .bind_upload(
                &first.lease,
                old_upload_id.as_ref(),
                100,
                Duration::from_secs(60),
            )
            .unwrap()
    );
    assert!(registry.release_owned(&first.lease, 100).unwrap());
    let observed = registry
        .find_abandoned(UNIX_EPOCH + Duration::from_secs(101), Duration::ZERO)
        .unwrap()
        .pop()
        .unwrap();

    let resumed = match registry
        .claim(
            &staging_target,
            &[2; 32],
            &[2; 32],
            8,
            8,
            "push-2",
            101,
            Duration::from_secs(60),
        )
        .unwrap()
    {
        crab_staging::ClaimOutcome::Acquired(claim) => claim,
        crab_staging::ClaimOutcome::Busy => panic!("expired upload must be claimable"),
    };
    inner.abort_multipart(&path, &old_upload_id).await.unwrap();
    assert!(
        registry
            .reset_owned(
                &resumed.lease,
                &[2; 32],
                &[2; 32],
                8,
                8,
                101,
                Duration::from_secs(60),
            )
            .unwrap()
    );
    let replacement_id = inner.create_multipart(&path).await.unwrap();
    assert!(
        registry
            .bind_upload(
                &resumed.lease,
                replacement_id.as_ref(),
                101,
                Duration::from_secs(60),
            )
            .unwrap()
    );
    assert!(registry.release_owned(&resumed.lease, 101).unwrap());
    let journal = Arc::new(MultipartJournal::new(registry));
    let repairer =
        StoreRepairer::new(store, "repo".to_owned()).with_multipart_journal(Some(journal));
    let repaired = repairer
        .abort_multipart(MultipartMeta {
            entry_id: observed.entry_id,
            revision: observed.revision,
            upload_id: observed.upload_id,
            provider: observed.target.provider,
            host: observed.target.host,
            container: observed.target.container,
            key: observed.target.key,
            last_updated: UNIX_EPOCH + Duration::from_secs(100),
        })
        .await
        .unwrap();

    assert!(!repaired);
    inner
        .put_part(
            &path,
            &replacement_id,
            0,
            Bytes::from_static(b"survives").into(),
        )
        .await
        .expect("replacement provider session must remain active");
}
