use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use tokio_util::sync::CancellationToken;

use super::{GcArgs, run_repo_remote_gc, sweep_capsule_objects};
use crate::core::error::CrabError;
use crate::storage::StoreLayout;
use crate::storage::store::Store;

#[tokio::test]
async fn captured_catalog_pages_survive_checkpoint_replacement_and_gc() {
    use crab_metadata::capsule_protocol::{
        CapsuleGitPack, FileCatalogEntry, LayeredCheckpoint, PackLayer, PointerCatalog,
        ShardCatalogEntry, XorbCatalogEntry, XorbChunkEntry,
    };
    use crab_metadata::file_index_lookup::FileIndexLookupSession;
    use crab_xet::hash::MerkleHash;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/catalog-gc".to_owned());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let mut catalog = PointerCatalog::new();
    let shard = "a".repeat(64);
    let xorb = "b".repeat(64);
    catalog
        .insert_xorb(
            xorb.clone(),
            XorbCatalogEntry::new(
                80,
                "c".repeat(64),
                vec![XorbChunkEntry::new("d".repeat(64), 16)],
            ),
        )
        .unwrap();
    catalog
        .insert_shard(shard.clone(), ShardCatalogEntry::new(80, vec![xorb]))
        .unwrap();
    for index in 0..20_000 {
        catalog
            .insert_file(
                format!("{index:064x}"),
                FileCatalogEntry::new(16, shard.clone()),
            )
            .unwrap();
    }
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
    store
        .put(
            &layout.capsule_pack_layer_path(layer.hash()),
            layer.bytes().clone(),
        )
        .await
        .unwrap();
    let checkpoint = LayeredCheckpoint::build(
        view.root().root().generation(),
        view.root().digest(),
        vec![source.clone()],
        catalog,
        None,
    )
    .unwrap();
    let first = crab_write::capsule_protocol::publish_ref_layered_checkpoint(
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
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed_reads = reads.clone();
    let observed = layout
        .store()
        .clone()
        .with_read_request_observer(Arc::new(move |_| {
            observed_reads.fetch_add(1, Ordering::SeqCst);
        }));
    let captured = FileIndexLookupSession::open_for_storage(&observed, layout.repo_prefix())
        .await
        .unwrap();
    // No file query has run: the old reader must fetch its catalog leaf after
    // compaction and a real sweep, rather than succeed from a warmed page cache.
    let next = LayeredCheckpoint::build(
        first.record().root().generation(),
        first.record().digest(),
        vec![source],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let root = crab_write::capsule_protocol::publish_ref_layered_checkpoint(
        &layout,
        first.clone(),
        &next,
        first.record().root().refs().clone(),
        first.record().root().peeled_refs().clone(),
        first.record().root().compacted_ref_transactions().clone(),
        Vec::new(),
    )
    .await
    .unwrap();
    let file = MerkleHash::from_hex(&format!("{:064x}", 19_999)).unwrap();
    let latest = FileIndexLookupSession::open_for_storage(layout.store(), layout.repo_prefix())
        .await
        .unwrap();
    let latest_result = latest.lookup(&file).await;
    latest.close().await.unwrap();
    assert_eq!(latest_result.unwrap(), None);

    let orphan = layout.capsule_checkpoint_path(&"e".repeat(64));
    store
        .put(&orphan, Bytes::from_static(b"orphan"))
        .await
        .unwrap();
    let current = crab_read::capsule_protocol::open_view_from_root_with_control(
        &layout,
        root.clone(),
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 8 * 1024 * 1024,
            max_frontier_bytes: 8 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    let snapshot = current.git_snapshot().unwrap();
    let outcome = sweep_capsule_objects(
        &GcArgs::default(),
        &store,
        &layout,
        root.record().root(),
        current.capsule_run_pointers(),
        &snapshot.manifest,
        &HashSet::new(),
        &CancellationToken::new(),
        SystemTime::now() + Duration::from_secs(2 * 3600),
        Duration::from_secs(3600),
        Instant::now(),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    assert_eq!(outcome.packs_deleted, 1);
    assert!(matches!(
        store.head(&orphan).await,
        Err(CrabError::NotFound { .. })
    ));
    reads.store(0, Ordering::SeqCst);
    let selected = captured.lookup_batch(&[file, file]).await;
    captured.close().await.unwrap();
    assert!(
        reads.load(Ordering::SeqCst) > 0,
        "captured lookup must fetch cold pages after GC"
    );
    let expected = MerkleHash::from_hex(&shard).unwrap();
    assert_eq!(selected.unwrap(), vec![Some(expected), Some(expected)]);
}

#[tokio::test]
async fn failed_capsule_view_releases_root_and_sweep_fences() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/gc-cleanup".to_owned());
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
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 1024 * 1024,
        max_frontier_bytes: 8 * 1024 * 1024,
    };
    let view = crab_read::capsule_protocol::open_view(&layout, limits)
        .await
        .unwrap();
    let path = layout.capsule_path(view.capsule_run_pointers()[0].hash());
    let (body, _) = store.get_with_etag(&path).await.unwrap();
    store.delete(&path).await.unwrap();
    let result = run_repo_remote_gc(
        &GcArgs::default(),
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
    )
    .await;
    assert!(
        matches!(result, Err(CrabError::NotFound { path: missing }) if missing == path.as_ref())
    );
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    assert!(root.record().root().gc_fence().is_none());

    store.put(&path, body).await.unwrap();
    // Retrying without waiting for expiry proves the independent sweep lease
    // was released too; repairing only the root would leave GC unavailable.
    run_repo_remote_gc(
        &GcArgs::default(),
        &store,
        &router,
        &HashSet::new(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
    )
    .await
    .unwrap();
    let recovered = crab_read::capsule_protocol::open_view(&layout, limits)
        .await
        .unwrap();
    assert_eq!(recovered.refs(), view.refs());
    assert_eq!(
        recovered.capsule_run_pointers(),
        view.capsule_run_pointers()
    );
    assert!(recovered.root().root().gc_fence().is_none());
}

#[derive(Debug)]
struct ChangeBeforeHead {
    inner: InMemory,
    replacement_path: Path,
    replaced: AtomicBool,
    change: HeadChange,
}

#[derive(Debug, Clone, Copy)]
enum HeadChange {
    Content,
    Freshness(SystemTime),
}

impl std::fmt::Display for ChangeBeforeHead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ChangeBeforeHead")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ChangeBeforeHead {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if options.head
            && location == &self.replacement_path
            && !self.replaced.swap(true, Ordering::SeqCst)
        {
            match self.change {
                HeadChange::Content => {
                    self.inner
                        .put_opts(
                            location,
                            Bytes::from_static(b"newone").into(),
                            PutOptions::default(),
                        )
                        .await?;
                }
                HeadChange::Freshness(last_modified) => {
                    // S3 can retain the ETag on a same-content rewrite while
                    // Last-Modified advances, so identity alone is insufficient.
                    let mut response = self.inner.get_opts(location, options).await?;
                    response.meta.last_modified = last_modified.into();
                    return Ok(response);
                }
            }
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test]
async fn capsule_gc_does_not_report_revalidated_retained_objects_as_deleted() {
    for (force, refresh) in [(false, false), (true, false), (false, true), (true, true)] {
        let snapshot_at = SystemTime::now() + Duration::from_secs(2 * 3600);
        let replacement_path = Path::from(format!("org/gc-race/v2/capsules/aa/{}", "a".repeat(64)));
        let inner = Arc::new(ChangeBeforeHead {
            inner: InMemory::new(),
            replacement_path: replacement_path.clone(),
            replaced: AtomicBool::new(false),
            change: if refresh {
                HeadChange::Freshness(snapshot_at)
            } else {
                HeadChange::Content
            },
        });
        let store = Store::new(inner.clone());
        let layout =
            crab_storage::StoreLayout::new(store.as_storage().clone(), "org/gc-race".to_owned());
        let collectible_path = layout.capsule_path(&"b".repeat(64));
        for path in [&replacement_path, &collectible_path] {
            store
                .put(path, Bytes::from_static(b"orphan"))
                .await
                .unwrap();
        }
        let root = crab_metadata::capsule_protocol::RepositoryRoot::initial(
            &"1".repeat(64),
            "refs/heads/main",
        )
        .unwrap();
        let mut manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
        manifest.seal_git_validation();
        let outcome = sweep_capsule_objects(
            &GcArgs {
                force,
                ..GcArgs::default()
            },
            &store,
            &layout,
            &root,
            &[],
            &manifest,
            &HashSet::new(),
            &CancellationToken::new(),
            snapshot_at,
            Duration::from_secs(3600),
            Instant::now(),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        assert!(inner.replaced.load(Ordering::SeqCst));
        let retained = store.get_with_etag(&replacement_path).await;
        assert!(
            retained.is_ok(),
            "force={force}, refresh={refresh}: {retained:?}"
        );
        assert_eq!(
            retained.unwrap().0,
            if refresh {
                &b"orphan"[..]
            } else {
                &b"newone"[..]
            }
        );
        assert!(matches!(
            store.head(&collectible_path).await,
            Err(CrabError::NotFound { .. })
        ));
        assert_eq!(
            (outcome.packs_deleted, outcome.bytes_reclaimed),
            (1, 6),
            "force={force}, refresh={refresh}"
        );
    }
}

#[tokio::test]
async fn planned_receipt_survives_checkpoint_and_aged_gc_after_ref_advances() {
    use crab_metadata::capsule_protocol::{
        CapsuleGitPack, CapsuleSection, CapsuleSectionKind, CapsuleVisibilityDelta,
        resolve_capsule_plan_receipt,
    };
    use crab_metadata::git_visibility::GitVisibilityEdit;
    use gix_object::Kind;
    use std::collections::BTreeMap;

    const LIMIT: u64 = 8 * 1024 * 1024;
    let tree = crab_remote::objects::object_id(Kind::Tree, b"")
        .unwrap()
        .to_string();
    let first = format!(
        "tree {tree}\nauthor Fixture <fixture@example.test> 1 +0000\ncommitter Fixture <fixture@example.test> 1 +0000\n\nOriginal command\n"
    );
    let original = crab_remote::objects::object_id(Kind::Commit, first.as_bytes())
        .unwrap()
        .to_string();
    let second = format!(
        "tree {tree}\nparent {original}\nauthor Fixture <fixture@example.test> 2 +0000\ncommitter Fixture <fixture@example.test> 2 +0000\n\nLater command\n"
    );
    let later = crab_remote::objects::object_id(Kind::Commit, second.as_bytes())
        .unwrap()
        .to_string();
    let objects = [
        (Kind::Tree, &b""[..]),
        (Kind::Commit, first.as_bytes()),
        (Kind::Commit, second.as_bytes()),
    ];
    let mut bytes = Vec::new();
    crab_git::pack_writer::write_pack(
        &mut bytes,
        objects
            .iter()
            .map(|(kind, body)| Ok((*kind, body.len() as u64, *body))),
        LIMIT,
        || false,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let pack_path = directory.path().join("source.pack");
    std::fs::write(&pack_path, &bytes).unwrap();
    let installed = crab_git::pack::install_pack_file_from_path(
        &directory.path().join("indexed"),
        &pack_path,
        blake3::hash(&bytes).to_hex().as_ref(),
        LIMIT,
    )
    .unwrap();
    let checksum = gix_hash::ObjectId::from_hex(installed.git_sha1.as_bytes()).unwrap();
    let locator =
        crab_git::pack_locator::encode_pack_kind_metadata(checksum, &objects.map(|(kind, _)| kind))
            .unwrap();
    let pack = CapsuleGitPack::new(
        bytes.into(),
        std::fs::read(installed.idx_path).unwrap().into(),
        std::fs::read(installed.rev_path).unwrap().into(),
        locator.into(),
        installed.git_sha1,
        3,
    )
    .unwrap();

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/planned-gc".into());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().into(),
        router.global_prefix().into(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let plan = "9".repeat(64);
    let transaction = CapsuleTransaction::for_plan(
        base.record().digest(),
        &plan,
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(original.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".into(),
        GitVisibilityEdit::from_replacement_objects(
            None,
            original.clone(),
            vec![tree.clone(), original.clone()],
        ),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![pack],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    assert!(
        crab_remote::checkpoint::publish_capsule_checkpoint(
            &layout,
            1,
            LIMIT,
            &CancellationToken::new()
        )
        .await
        .unwrap()
        .published
    );
    let base = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    assert!(base.record().root().checkpoint().is_some());
    let next = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(original.clone()),
            Some(later.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".into(),
        GitVisibilityEdit::from_replacement_objects(
            Some(original.clone()),
            later.clone(),
            vec![tree, original.clone(), later.clone()],
        ),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &next,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let root = crab_write::capsule_protocol::publish(&layout, base, &next, capsule)
        .await
        .unwrap();
    let receipt = resolve_capsule_plan_receipt(layout.store(), &layout, &plan)
        .await
        .unwrap()
        .unwrap();
    let controls = [
        layout.capsule_plan_intent_path(&plan),
        layout.capsule_plan_receipt_path(&plan),
        layout.capsule_committed_transaction_path(receipt.committed_activation_id()),
    ];
    let mut saved = Vec::new();
    for path in &controls {
        saved.push(store.get_with_etag(path).await.unwrap().0);
    }

    // A valid unpublished run is actual garbage. Advancing only the sweep's
    // test snapshot makes it eligible without bypassing the v2 reader grace.
    let unused = CapsuleTransaction::new(
        root.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/tags/unpublished",
            None,
            Some(original.clone()),
            None,
        )],
    )
    .unwrap();
    let orphan = crab_write::capsule_protocol::capsule_leaf_run(
        Capsule::build(&unused, Vec::new(), Vec::new()).unwrap(),
    )
    .unwrap();
    let orphan_path = layout.capsule_path(orphan.hash());
    store
        .put_exact(&orphan_path, orphan.bytes().clone())
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_view_from_root_with_control(
        &layout,
        root.clone(),
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: LIMIT,
            max_frontier_bytes: LIMIT,
        },
    )
    .await
    .unwrap();
    assert_eq!(view.refs().get("refs/heads/main"), Some(&later));
    let snapshot = view.git_snapshot().unwrap();
    let outcome = sweep_capsule_objects(
        &GcArgs::default(),
        &store,
        &layout,
        root.record().root(),
        view.capsule_run_pointers(),
        &snapshot.manifest,
        &HashSet::new(),
        &CancellationToken::new(),
        SystemTime::now() + Duration::from_secs(2 * 3600),
        Duration::from_secs(3600),
        Instant::now(),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    assert!(outcome.packs_deleted > 0);
    assert!(matches!(
        store.head(&orphan_path).await,
        Err(CrabError::NotFound { .. })
    ));
    for (path, body) in controls.iter().zip(&saved) {
        assert_eq!(&store.get_with_etag(path).await.unwrap().0, body);
    }

    // Repair must use historical activation evidence, not today's different tip.
    store.delete(&controls[1]).await.unwrap();
    let recovered = resolve_capsule_plan_receipt(layout.store(), &layout, &plan)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered, receipt);
    assert_eq!(recovered.transaction(), &transaction);
    assert_eq!(store.get_with_etag(&controls[1]).await.unwrap().0, saved[1]);
    let current = crab_read::capsule_protocol::open_view(
        &layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: LIMIT,
            max_frontier_bytes: LIMIT,
        },
    )
    .await
    .unwrap();
    assert_eq!(current.refs().get("refs/heads/main"), Some(&later));
}
