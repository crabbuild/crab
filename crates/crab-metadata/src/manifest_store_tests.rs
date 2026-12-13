use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

use crate::manifests::{compact_pack_index, compact_shard_index};
use crate::ref_journal::{
    RefJournalEdit, RefJournalTransaction, commit_ref_transaction, read_ref_head,
};
use crate::test_stores::DelayedGetStore;

fn memory_store() -> Store {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    Store::new(inner)
}

#[tokio::test]
async fn snapshot_digest_binds_non_git_metadata_and_journal_identity() {
    let store = memory_store();
    let router = StoreLayout::new(store.clone(), "digest/repo".to_owned());
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    let manifest = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &manifest).await.unwrap();
    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();
    let original = snapshot.digest().unwrap();
    let changes: [fn(&mut RepositorySnapshot); 6] = [
        |value| value.manifest_etag.push_str("-replacement"),
        |value| value.manifest.shard_index_hash = "a".repeat(64),
        |value| value.journal.shards.push("a".repeat(64)),
        |value| value.journal.transactions.push("a".repeat(64)),
        |value| {
            value
                .journal
                .visible_heads
                .insert("refs/heads/main".to_owned(), "a".repeat(64));
        },
        |value| {
            value
                .journal
                .refs
                .insert("refs/heads/main".to_owned(), "a".repeat(40));
        },
    ];
    let mut identities = BTreeSet::from([original]);
    for change in changes {
        let mut modified = snapshot.clone();
        change(&mut modified);
        assert_eq!(
            modified.manifest.git_validation_digest,
            snapshot.manifest.git_validation_digest
        );
        identities.insert(modified.digest().unwrap());
    }
    assert_eq!(identities.len(), changes.len() + 1);
}

#[tokio::test]
async fn snapshot_digest_is_stable_for_the_same_captured_state() {
    let store = memory_store();
    let router = StoreLayout::new(store.clone(), "digest/repo".to_owned());
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    create_manifest(
        &store,
        &router,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .unwrap();
    let first = read_repository_snapshot(&store, &router).await.unwrap();
    let second = read_repository_snapshot(&store, &router).await.unwrap();
    assert_eq!(first.digest().unwrap(), second.digest().unwrap());
}

#[tokio::test]
async fn snapshot_requires_layout_but_ignores_equivalent_json_formatting() {
    let store = memory_store();
    let router = StoreLayout::new(store.clone(), "layout/repo".to_owned());
    let manifest = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &manifest).await.unwrap();
    let missing = read_repository_snapshot(&store, &router).await.unwrap_err();
    assert!(matches!(
        missing,
        MetadataError::Storage {
            source: crab_storage::StorageError::NotFound { ref path }
        } if path == router.layout_descriptor_path().as_ref()
    ));
    assert!(store.head(&router.layout_descriptor_path()).await.is_err());

    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    let first = read_repository_snapshot(&store, &router).await.unwrap();
    let path = router.layout_descriptor_path();
    let (body, etag) = store.get_with_etag(&path).await.unwrap();
    let formatted = serde_json::to_vec_pretty(&first.layout).unwrap();
    assert_ne!(body.as_ref(), formatted.as_slice());
    store
        .update(&path, Bytes::from(formatted), etag)
        .await
        .unwrap();
    let second = read_repository_snapshot(&store, &router).await.unwrap();
    assert_eq!(first.digest().unwrap(), second.digest().unwrap());

    let mut changed = first.clone();
    changed.layout.recipe_page_entries += 1;
    assert_ne!(first.digest().unwrap(), changed.digest().unwrap());
}

#[tokio::test]
async fn snapshot_rejects_malformed_unsupported_and_oversized_layouts() {
    let store = memory_store();
    let router = StoreLayout::new(store.clone(), "layout/repo".to_owned());
    let manifest = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &manifest).await.unwrap();
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    let canonical = LayoutDescriptor::canonical();
    let mut version = canonical.clone();
    version.schema_version += 1;
    let mut parameters = canonical.clone();
    parameters.chunk_partition_bits += 1;
    let mut corrupt = canonical;
    corrupt.digest = "0".repeat(64);
    for body in [
        b"not-json".to_vec(),
        serde_json::to_vec(&version).unwrap(),
        serde_json::to_vec(&parameters).unwrap(),
        serde_json::to_vec(&corrupt).unwrap(),
        vec![b' '; crate::layout_descriptor::MAX_LAYOUT_DESCRIPTOR_BYTES as usize + 1],
    ] {
        let path = router.layout_descriptor_path();
        let (_, etag) = store.get_with_etag(&path).await.unwrap();
        store.update(&path, Bytes::from(body), etag).await.unwrap();
        assert!(read_repository_snapshot(&store, &router).await.is_err());
        assert_eq!(read_manifest(&store, &router).await.unwrap().0, manifest);
    }
}

struct ManifestTransitionStore {
    inner: Arc<InMemory>,
    manifest_path: object_store::path::Path,
    active_marker_path: object_store::path::Path,
    replacement_manifest: Bytes,
    transitioned: AtomicBool,
}

impl ManifestTransitionStore {
    fn new(
        inner: Arc<InMemory>,
        manifest_path: object_store::path::Path,
        active_marker_path: object_store::path::Path,
        replacement_manifest: Bytes,
    ) -> Self {
        Self {
            inner,
            manifest_path,
            active_marker_path,
            replacement_manifest,
            transitioned: AtomicBool::new(false),
        }
    }

    fn transitioned(&self) -> bool {
        self.transitioned.load(Ordering::Acquire)
    }
}

impl fmt::Debug for ManifestTransitionStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ManifestTransitionStore")
    }
}

impl fmt::Display for ManifestTransitionStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ManifestTransitionStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ManifestTransitionStore {
    async fn put_opts(
        &self,
        location: &object_store::path::Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &object_store::path::Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &object_store::path::Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if location == &self.manifest_path && !self.transitioned.swap(true, Ordering::AcqRel) {
            self.inner
                .put(
                    &self.manifest_path,
                    self.replacement_manifest.clone().into(),
                )
                .await?;
            self.inner.delete(&self.active_marker_path).await?;
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<object_store::path::Path>>,
    ) -> BoxStream<'static, object_store::Result<object_store::path::Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test]
async fn snapshot_retries_when_compaction_crosses_capture_boundary() {
    let inner = Arc::new(InMemory::new());
    let setup_store = Store::new(inner.clone());
    let setup_router = test_layout(setup_store.clone());
    crate::layout_descriptor::ensure_canonical_layout(&setup_store, &setup_router)
        .await
        .unwrap();
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    base.seal_git_validation();
    create_manifest(&setup_store, &setup_router, &base)
        .await
        .unwrap();
    let head = read_ref_head(&setup_store, &setup_router, "refs/heads/main")
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([("refs/heads/main".to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("a".repeat(40)),
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let committed =
        commit_ref_transaction(&setup_store, &setup_router, &transaction, &[head], || false)
            .await
            .unwrap();

    let mut compacted = next_manifest(&base);
    compacted
        .refs
        .insert("refs/heads/main".to_owned(), "b".repeat(40));
    compacted.seal_git_validation();
    let transition = Arc::new(ManifestTransitionStore::new(
        inner,
        setup_router.manifest_path(),
        setup_router.ref_journal_active_path(&committed.transaction_id),
        Bytes::from(serialize_manifest(&compacted).unwrap()),
    ));
    let store = Store::new(transition.clone());
    let router = test_layout(store.clone());

    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();

    assert!(transition.transitioned());
    assert_eq!(snapshot.manifest, compacted);
    assert_eq!(snapshot.journal.refs["refs/heads/main"], "b".repeat(40));
    assert!(snapshot.journal.transactions.is_empty());
}

struct DelayedPublicationStore {
    inner: Arc<InMemory>,
    active_writes: AtomicUsize,
    max_active_writes: AtomicUsize,
    lose_update_reply: bool,
    require_version: bool,
}

impl DelayedPublicationStore {
    fn new(inner: Arc<InMemory>) -> Self {
        Self {
            inner,
            active_writes: AtomicUsize::new(0),
            max_active_writes: AtomicUsize::new(0),
            lose_update_reply: false,
            require_version: false,
        }
    }

    fn max_active_writes(&self) -> usize {
        self.max_active_writes.load(Ordering::Acquire)
    }

    fn tracks(location: &object_store::path::Path) -> bool {
        let path = location.as_ref();
        path.contains("refs/journal/frontiers/")
            || path.contains("metadata/git-visibility/v1/digest/")
    }
}

impl fmt::Debug for DelayedPublicationStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DelayedPublicationStore")
    }
}

impl fmt::Display for DelayedPublicationStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DelayedPublicationStore")
    }
}

#[async_trait::async_trait]
impl ObjectStore for DelayedPublicationStore {
    async fn put_opts(
        &self,
        location: &object_store::path::Path,
        payload: PutPayload,
        mut options: PutOptions,
    ) -> object_store::Result<PutResult> {
        if self.require_version
            && let object_store::PutMode::Update(version) = &mut options.mode
        {
            let expected = format!(
                "backend-version:{}",
                version.e_tag.as_deref().unwrap_or_default()
            );
            if version.version.as_deref() != Some(expected.as_str()) {
                return Err(object_store::Error::Generic {
                    store: "versioned-manifest-test",
                    source: "conditional update requires the read's version token".into(),
                });
            }
            version.version = None;
        }
        let lose_reply =
            self.lose_update_reply && matches!(options.mode, object_store::PutMode::Update(_));
        let tracked = Self::tracks(location);
        if tracked {
            let active = self.active_writes.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_active_writes.fetch_max(active, Ordering::AcqRel);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let result = self.inner.put_opts(location, payload, options).await;
        if tracked {
            self.active_writes.fetch_sub(1, Ordering::AcqRel);
        }
        if lose_reply && result.is_ok() {
            return Err(object_store::Error::Generic {
                store: "manifest-cas-test",
                source: Box::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "lost update response",
                )),
            });
        }
        result
    }

    async fn put_multipart_opts(
        &self,
        location: &object_store::path::Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &object_store::path::Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        let mut result = self.inner.get_opts(location, options).await?;
        if self.require_version {
            result.meta.version = Some(format!(
                "backend-version:{}",
                result.meta.e_tag.as_deref().unwrap_or_default()
            ));
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<object_store::path::Path>>,
    ) -> BoxStream<'static, object_store::Result<object_store::path::Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

fn test_layout(store: Store) -> StoreLayout<Store> {
    StoreLayout::new(store, "org/models".to_string())
}

fn next_manifest(current: &Manifest) -> Manifest {
    let mut next = current.clone();
    next.generation += 1;
    next.session_id = format!("session-{}", next.generation);
    next.seal_git_validation();
    next
}

#[tokio::test]
async fn write_then_read_manifest_round_trip() {
    let store = memory_store();
    let router = test_layout(store.clone());

    let shard_hashes: Vec<String> = (0..10).map(|i| format!("{i:064x}")).collect();
    let pack_id = "e".repeat(64);
    let packs = vec![PackManifestEntry {
        pack_id: pack_id.clone(),
        size: 1024,
        content_hash: pack_id,
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }];
    let (shard_hash, _shard_index, shard_write) =
        compact_shard_index(1, &shard_hashes).expect("shard index");
    let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).expect("pack index");
    let bulk = BulkData {
        shard_index: shard_write,
        pack_index: pack_write,
    };

    let mut refs = BTreeMap::new();
    refs.insert("refs/heads/main".to_owned(), "aaaa".repeat(10));
    let mut manifest = Manifest {
        version: crate::manifests::MANIFEST_VERSION,
        generation: 1,
        created_at: "2025-07-01T00:00:00Z".to_owned(),
        pusher: Some("test".to_owned()),
        session_id: "session-1".to_owned(),
        refs,
        peeled_refs: BTreeMap::new(),
        head: "refs/heads/main".to_owned(),
        shard_index_hash: shard_hash.clone(),
        pack_index_hash: pack_hash.clone(),
        git_validation_digest: String::new(),
        commit_graph_hash: None,
        path_state_hash: None,
        ref_registry_hash: None,
    };
    manifest.seal_git_validation();

    upload_segmented_bulk(&store, &router, &bulk).await.unwrap();
    create_manifest(&store, &router, &manifest).await.unwrap();

    let (stored, _etag) = read_manifest(&store, &router).await.unwrap();
    assert_eq!(stored, manifest);
    assert_eq!(
        read_bulk_shard_list(&store, &router, &shard_hash)
            .await
            .unwrap(),
        shard_hashes
    );
    assert_eq!(
        read_bulk_pack_list(&store, &router, &pack_hash)
            .await
            .unwrap(),
        packs
    );
}

#[tokio::test]
async fn create_and_cas_reject_stale_git_validation_digest() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let base = Manifest::default_for_repo("refs/heads/main");

    let mut invalid_create = base.clone();
    invalid_create.generation = 1;
    assert!(
        create_manifest(&store, &router, &invalid_create)
            .await
            .is_err()
    );
    assert!(store.head(&router.manifest_path()).await.is_err());

    create_manifest(&store, &router, &base).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let mut invalid_cas = base;
    invalid_cas.generation = 1;
    assert!(
        write_manifest_cas(&store, &router, &invalid_cas, &etag)
            .await
            .is_err()
    );
    assert_eq!(
        read_manifest(&store, &router).await.unwrap().0.generation,
        0
    );
}

#[tokio::test]
async fn read_bulk_pack_list_rejects_malformed_pack_entries() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let packs = vec![PackManifestEntry {
        pack_id: "bad-pack-id".to_owned(),
        size: 1024,
        content_hash: "e".repeat(64),
        ref_tips: vec!["a".repeat(40)],
        object_count: 1,
    }];
    let (pack_hash, _pack_index, pack_write) = compact_pack_index(1, &packs).expect("pack index");
    let bulk = BulkData {
        shard_index: segmented::SegmentWrite::default(),
        pack_index: pack_write,
    };
    upload_segmented_bulk(&store, &router, &bulk).await.unwrap();

    assert!(
        read_bulk_pack_list(&store, &router, &pack_hash)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn manifest_cas_preserves_backend_version_token() {
    let mut backend = DelayedPublicationStore::new(Arc::new(InMemory::new()));
    backend.require_version = true;
    let store = Store::new(Arc::new(backend));
    let router = test_layout(store.clone());
    let original = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &original).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let candidate = next_manifest(&original);
    write_manifest_cas(&store, &router, &candidate, &etag)
        .await
        .unwrap();
    let (observed, _) = read_manifest(&store, &router).await.unwrap();
    assert_eq!(observed, candidate);
}

#[tokio::test]
async fn lost_manifest_update_response_preserves_commit_uncertainty() {
    let backend = Arc::new(InMemory::new());
    let mut faulty = DelayedPublicationStore::new(backend.clone());
    faulty.lose_update_reply = true;
    let store = Store::new(Arc::new(faulty));
    let router = test_layout(store.clone());
    let original = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &original).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let candidate = next_manifest(&original);
    let error = write_manifest_cas(&store, &router, &candidate, &etag)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetadataError::ManifestCommitUncertain { candidate_digest, .. }
        if candidate_digest == blake3::hash(&serialize_manifest(&candidate).unwrap()).to_hex().to_string())
    );
    let origin = Store::new(backend);
    let (observed, _) = read_manifest(&origin, &router).await.unwrap();
    assert_eq!(observed, candidate);
}

#[tokio::test]
async fn stale_manifest_cas_returns_storage_conflict() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let manifest_v1 = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &manifest_v1)
        .await
        .unwrap();
    let (_m, etag_v1) = read_manifest(&store, &router).await.unwrap();

    let mut manifest_v2 = manifest_v1.clone();
    manifest_v2.generation = 1;
    manifest_v2.seal_git_validation();
    write_manifest_cas(&store, &router, &manifest_v2, &etag_v1)
        .await
        .unwrap();

    let mut manifest_v3 = manifest_v2;
    manifest_v3.generation = 2;
    manifest_v3.seal_git_validation();
    let err = write_manifest_cas(&store, &router, &manifest_v3, &etag_v1)
        .await
        .expect_err("stale etag must conflict");
    assert!(matches!(
        err,
        MetadataError::Storage {
            source: StorageError::StateConflict { .. }
        } | MetadataError::ManifestCasConflict { .. }
    ));
}

#[tokio::test]
async fn manifest_cas_archives_displaced_committed_manifest() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let current = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &current).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();

    write_manifest_cas(&store, &router, &next_manifest(&current), &etag)
        .await
        .unwrap();

    let history = list_manifest_history(&store, &router).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].manifest, current);
}

#[tokio::test]
async fn stale_manifest_cas_does_not_archive_proposed_manifest() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let first = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &first).await.unwrap();
    let (_, stale_etag) = read_manifest(&store, &router).await.unwrap();
    let second = next_manifest(&first);
    write_manifest_cas(&store, &router, &second, &stale_etag)
        .await
        .unwrap();

    let proposed = next_manifest(&second);
    assert!(
        write_manifest_cas(&store, &router, &proposed, &stale_etag)
            .await
            .is_err()
    );

    let history = list_manifest_history(&store, &router).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].manifest, first);
}

#[tokio::test]
async fn manifest_archival_is_idempotent() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let manifest = Manifest::default_for_repo("refs/heads/main");

    let first = archive_manifest(&store, &router, &manifest).await.unwrap();
    let second = archive_manifest(&store, &router, &manifest).await.unwrap();

    assert_eq!(first, second);
    assert_eq!(
        list_manifest_history(&store, &router).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn manifest_history_validates_entries_concurrently_and_sorts_results() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone() as Arc<dyn ObjectStore>);
    let seed_router = test_layout(seed_store.clone());
    for generation in (0..64).rev() {
        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest.generation = generation;
        manifest.session_id = format!("session-{generation}");
        manifest.seal_git_validation();
        archive_manifest(&seed_store, &seed_router, &manifest)
            .await
            .unwrap();
    }

    let delayed = Arc::new(DelayedGetStore::new(inner));
    let store = Store::new(delayed.clone() as Arc<dyn ObjectStore>);
    let router = test_layout(store.clone());
    let entries = list_manifest_history_with_concurrency(&store, &router, 4)
        .await
        .unwrap();

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.generation)
            .collect::<Vec<_>>(),
        (0..64).collect::<Vec<_>>()
    );
    assert!(delayed.max_active_gets() > 1);
    assert!(delayed.max_active_gets() <= 4);
}

#[tokio::test]
async fn manifest_history_generation_listing_excludes_other_generations() {
    let store = memory_store();
    let router = test_layout(store.clone());
    for generation in [3, 4, 5] {
        let mut manifest = Manifest::default_for_repo("refs/heads/main");
        manifest.generation = generation;
        manifest.session_id = format!("session-{generation}");
        manifest.seal_git_validation();
        archive_manifest(&store, &router, &manifest).await.unwrap();
    }

    let entries = list_manifest_history_for_generation(&store, &router, 4)
        .await
        .unwrap();

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].generation, 4);
    assert_eq!(entries[0].manifest.session_id, "session-4");
}

#[tokio::test]
async fn manifest_history_rejects_path_body_digest_mismatch() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let manifest = Manifest::default_for_repo("refs/heads/main");
    let body = serialize_manifest(&manifest).unwrap();
    let path = router.manifest_history_path(manifest.generation, &"0".repeat(64));
    store.put(&path, Bytes::from(body)).await.unwrap();

    assert!(list_manifest_history(&store, &router).await.is_err());
}

#[tokio::test]
async fn manifest_cas_fails_closed_when_history_key_is_poisoned() {
    let store = memory_store();
    let router = test_layout(store.clone());
    let current = Manifest::default_for_repo("refs/heads/main");
    create_manifest(&store, &router, &current).await.unwrap();
    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let body = serialize_manifest(&current).unwrap();
    let digest = manifest_digest(&body);
    let history_path = router.manifest_history_path(current.generation, &digest);
    store
        .put(&history_path, Bytes::from_static(b"poisoned"))
        .await
        .unwrap();

    assert!(
        write_manifest_cas(&store, &router, &next_manifest(&current), &etag)
            .await
            .is_err()
    );
    let (still_current, _) = read_manifest(&store, &router).await.unwrap();
    assert_eq!(still_current, current);
}

#[tokio::test]
async fn journal_compaction_publishes_bounded_repository_snapshot() {
    let store = memory_store();
    let router = test_layout(store.clone());
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    base.seal_git_validation();
    create_manifest(&store, &router, &base).await.unwrap();
    let head = read_ref_head(&store, &router, "refs/heads/main")
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([("refs/heads/main".to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("a".repeat(40)),
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let committed = commit_ref_transaction(&store, &router, &transaction, &[head], || false)
        .await
        .unwrap();
    assert!(
        crate::ref_journal::transaction_is_active(&store, &router, &committed.transaction_id,)
            .await
            .unwrap()
    );

    let compacted = compact_ref_journal(
        &store,
        &router,
        "2026-08-20T00:00:00Z".to_owned(),
        Some("test".to_owned()),
        "compact-1".to_owned(),
    )
    .await
    .unwrap()
    .expect("one journal transaction should compact");
    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();

    assert!(!compacted.git_visibility_published);
    assert_eq!(compacted.manifest.refs["refs/heads/main"], "b".repeat(40));
    assert_eq!(compacted.edited_refs, ["refs/heads/main"]);
    assert!(snapshot.journal.transactions.is_empty());
    assert_eq!(snapshot.journal.refs["refs/heads/main"], "b".repeat(40));
    assert!(
        !crate::ref_journal::transaction_is_active(&store, &router, &committed.transaction_id,)
            .await
            .unwrap()
    );
    assert!(
        crate::ref_journal::list_active_transactions(&store, &router)
            .await
            .unwrap()
            .is_empty()
    );

    let (_, etag) = read_manifest(&store, &router).await.unwrap();
    let rewritten = next_manifest(&compacted.manifest);
    write_manifest_cas(&store, &router, &rewritten, &etag)
        .await
        .unwrap();
    let head = read_ref_head(&store, &router, "refs/heads/main")
        .await
        .unwrap();
    let second = RefJournalTransaction::new(
        BTreeMap::from([(
            "refs/heads/main".to_owned(),
            head.visible_transaction.clone(),
        )]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some("b".repeat(40)),
            new_oid: Some("c".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_transaction(&store, &router, &second, &[head], || false)
        .await
        .unwrap();

    let after_rewrite = read_repository_snapshot(&store, &router).await.unwrap();

    assert_eq!(
        after_rewrite.journal.refs["refs/heads/main"],
        "c".repeat(40)
    );
    assert_eq!(
        after_rewrite.journal.transactions,
        vec![second.id().unwrap()]
    );
}

#[tokio::test]
async fn journal_compaction_reports_published_git_visibility() {
    let inner = Arc::new(InMemory::new());
    let delayed = Arc::new(DelayedPublicationStore::new(inner));
    let store = Store::new(delayed.clone() as Arc<dyn ObjectStore>);
    let router = test_layout(store.clone());
    let base = Manifest::default_for_repo("refs/heads/main");
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    create_manifest(&store, &router, &base).await.unwrap();
    let head = read_ref_head(&store, &router, "refs/heads/main")
        .await
        .unwrap();
    let tip = "b".repeat(40);
    let evidence = crate::git_visibility::GitVisibilityEdit::replacement(
        None,
        tip.clone(),
        &BTreeSet::from([tip.clone()]),
    );
    let evidence_hash = crate::git_visibility::upload_edit(&store, &router, &evidence)
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([("refs/heads/main".to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: None,
            new_oid: Some(tip.clone()),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: Some(evidence_hash),
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_transaction(&store, &router, &transaction, &[head], || false)
        .await
        .unwrap();

    let compacted = compact_ref_journal(
        &store,
        &router,
        "2026-08-20T00:00:00Z".to_owned(),
        Some("test".to_owned()),
        "compact-visibility".to_owned(),
    )
    .await
    .unwrap()
    .expect("journal transaction should compact");
    let proof = crate::git_visibility::read(
        &store,
        &router,
        compacted.manifest.generation,
        &compacted.manifest.pack_index_hash,
        &compacted.manifest.git_validation_digest,
    )
    .await
    .unwrap();

    assert!(compacted.git_visibility_published);
    assert!(delayed.max_active_writes() >= 2);
    assert!(proof.contains_hex_in_ref("refs/heads/main", &tip));
}

#[tokio::test]
async fn materialized_manifest_reseals_journal_projected_refs() {
    let store = memory_store();
    let router = test_layout(store.clone());
    crate::layout_descriptor::ensure_canonical_layout(&store, &router)
        .await
        .unwrap();
    let mut base = Manifest::default_for_repo("refs/heads/main");
    base.refs
        .insert("refs/heads/main".to_owned(), "a".repeat(40));
    base.seal_git_validation();
    create_manifest(&store, &router, &base).await.unwrap();
    let head = read_ref_head(&store, &router, "refs/heads/feature")
        .await
        .unwrap();
    let transaction = RefJournalTransaction::new(
        BTreeMap::from([("refs/heads/feature".to_owned(), None)]),
        vec![RefJournalEdit {
            ref_name: "refs/heads/feature".to_owned(),
            old_oid: None,
            new_oid: Some("b".repeat(40)),
            peeled_oid: None,
            lock_holder: None,
            visibility_evidence_hash: None,
        }],
        None,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    commit_ref_transaction(&store, &router, &transaction, &[head], || false)
        .await
        .unwrap();

    let snapshot = read_repository_snapshot(&store, &router).await.unwrap();
    let materialized = snapshot.materialized_manifest();

    assert_eq!(materialized.refs["refs/heads/feature"], "b".repeat(40));
    validate_manifest_payload(&materialized).unwrap();
}
