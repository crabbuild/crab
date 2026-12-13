use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use crab_metadata::git_object_locator::{GitObjectLocatorWriter, GitPackLocatorRecord};
use crab_metadata::manifest_store::{create_manifest, upload_segmented_bulk, write_manifest_cas};
use crab_metadata::manifests::{
    BulkData, Manifest, PackManifestEntry, compact_pack_index, compact_shard_index,
};
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use proptest::prelude::*;

use super::*;
use crab_metadata::git_object_locator::GitLocatorCoverage;
use crab_metadata::manifest_store::read_bulk_pack_list;

fn admission_rejected(error: &Error) -> bool {
    // Transparent error wrappers skip their contained error in source(). Inspect
    // those variants directly or optional indexes can hide an exhausted budget.
    match error {
        Error::Storage(source)
        | Error::Metadata(crab_metadata::error::MetadataError::Storage { source }) => {
            crab_storage::read_rejection(source).is_some()
        }
        _ => crab_storage::read_rejection(error).is_some(),
    }
}

#[derive(Debug)]
struct OpenTestStore {
    inner: Arc<dyn ObjectStore>,
    block_fragment: std::sync::Mutex<Option<String>>,
    reject_fragment: std::sync::Mutex<Option<String>>,
    reject_graph_layer_bodies: AtomicBool,
    request_started: Arc<tokio::sync::Notify>,
    request_release: tokio::sync::Notify,
}

impl OpenTestStore {
    fn new() -> Self {
        Self {
            inner: Arc::new(InMemory::new()),
            block_fragment: std::sync::Mutex::new(None),
            reject_fragment: std::sync::Mutex::new(None),
            reject_graph_layer_bodies: AtomicBool::new(false),
            request_started: Arc::new(tokio::sync::Notify::new()),
            request_release: tokio::sync::Notify::new(),
        }
    }

    fn block_path_containing(&self, fragment: &str) {
        *self.block_fragment.lock().expect("block-fragment lock") = Some(fragment.to_owned());
    }
}

impl fmt::Display for OpenTestStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("remote-git-open-test-store")
    }
}

#[async_trait]
impl ObjectStore for OpenTestStore {
    async fn put_opts(
        &self,
        location: &ObjectPath,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &ObjectPath,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &ObjectPath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if self.reject_graph_layer_bodies.load(Ordering::SeqCst)
            && location.as_ref().contains("metadata/commit-graph/layers/")
            && !options.head
            && options.range.is_none()
        {
            return Err(object_store::Error::Generic {
                store: "test admission",
                source: Box::new(crab_storage::StorageError::ReadRejected {
                    source: Box::new(Error::LimitExceeded {
                        limit: "whole graph layer reads",
                        actual: 1,
                        maximum: 0,
                    }),
                }),
            });
        }
        if self
            .reject_fragment
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|fragment| location.as_ref().contains(fragment))
        {
            return Err(object_store::Error::Generic {
                store: "test admission",
                source: Box::new(crab_storage::StorageError::ReadRejected {
                    source: Box::new(Error::LimitExceeded {
                        limit: "storage requests",
                        actual: 2,
                        maximum: 1,
                    }),
                }),
            });
        }
        let should_block = self
            .block_fragment
            .lock()
            .expect("block-fragment lock")
            .as_ref()
            .is_some_and(|fragment| location.as_ref().contains(fragment));
        if should_block {
            self.request_started.notify_one();
            self.request_release.notified().await;
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        let blocked = self
            .block_fragment
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|fragment| {
                prefix.is_some_and(|prefix| prefix.as_ref().contains(fragment))
            });
        if blocked {
            let started = self.request_started.clone();
            return Box::pin(futures_util::stream::once(async move {
                started.notify_one();
                std::future::pending().await
            }));
        }
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &ObjectPath,
        to: &ObjectPath,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

struct OpenFixture {
    backend: Arc<OpenTestStore>,
    store: Store,
    layout: StoreLayout<Store>,
    manifest: Manifest,
    pack_id: MerkleHash,
}

async fn open_fixture(manifest_generation: u64, locator_generation: Option<u64>) -> OpenFixture {
    let backend = Arc::new(OpenTestStore::new());
    let object_store: Arc<dyn ObjectStore> = backend.clone();
    let store = Store::new(Arc::clone(&object_store));
    let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .expect("fixture captured layout");
    let pack_id = crab_xet::hash::compute_data_hash(b"repository-open-pack");
    let pack = PackManifestEntry {
        pack_id: pack_id.to_string(),
        size: 128,
        content_hash: pack_id.to_string(),
        ref_tips: vec!["1111111111111111111111111111111111111111".to_owned()],
        object_count: 1,
    };
    let (pack_index_hash, _, pack_index) = compact_pack_index(1, &[pack]).expect("pack index");
    let (shard_index_hash, _, shard_index) = compact_shard_index(1, &[]).expect("shard index");
    upload_segmented_bulk(
        &store,
        &layout,
        &BulkData {
            shard_index,
            pack_index,
        },
    )
    .await
    .expect("upload metadata");

    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = manifest_generation;
    manifest.refs.insert(
        "refs/heads/main".to_owned(),
        "1111111111111111111111111111111111111111".to_owned(),
    );
    manifest.pack_index_hash = pack_index_hash;
    manifest.shard_index_hash = shard_index_hash;
    manifest.seal_git_validation();
    create_manifest(&store, &layout, &manifest)
        .await
        .expect("create manifest");

    if let Some(locator_generation) = locator_generation {
        let hash = MerkleHash::from_hex(&manifest.pack_index_hash).expect("inventory hash");
        let mut writer = GitObjectLocatorWriter::open(object_store, "org/repo")
            .await
            .expect("open locator");
        writer
            .bind_packs(&[GitPackLocatorRecord {
                pack_id,
                committed_generation: 1,
                pack_index_hash: hash,
                object_count: 1,
                pack_size: 128,
            }])
            .await
            .expect("bind pack");
        writer
            .set_coverage(GitLocatorCoverage {
                generation: locator_generation,
                pack_index_hash: hash,
            })
            .await
            .expect("set coverage");
        writer.close().await.expect("close locator");
    }
    OpenFixture {
        backend,
        store,
        layout,
        manifest,
        pack_id,
    }
}

async fn open(fixture: &OpenFixture) -> Result<RemoteGitRepository> {
    let snapshot =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await?;
    RemoteGitRepository::from_snapshot(
        fixture.layout.clone(),
        &snapshot,
        RepositoryIdentity::new("memory", fixture.layout.repo_prefix(), 1)?,
        Arc::new(RemoteGitRuntime::default()),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
}

#[path = "repository_snapshot_indexes_tests.rs"]
mod snapshot_indexes;

#[test]
fn identity_is_exact_for_equality_but_redacted_for_debug() {
    let first = RepositoryIdentity::new("provider-a", "repository-a", 1).expect("identity");
    let different = RepositoryIdentity::new("provider-a", "repository-a", 2).expect("identity");
    assert_ne!(first, different);
    let debug = format!("{first:?}");
    assert!(!debug.contains("provider-a"));
    assert!(!debug.contains("repository-a"));
}

#[test]
fn repository_options_reject_each_zero_bound() {
    let object = ObjectLimits {
        max_object_bytes: 0,
        ..ObjectLimits::default()
    };
    assert!(matches!(
        RepositoryOptions::new(object, OperationLimits::default()),
        Err(Error::InvalidLimit {
            name: "max_object_bytes"
        })
    ));

    let operation = OperationLimits {
        max_storage_requests: 0,
        ..OperationLimits::default()
    };
    assert!(matches!(
        RepositoryOptions::new(ObjectLimits::default(), operation),
        Err(Error::InvalidLimit {
            name: "max_storage_requests"
        })
    ));

    let operation = OperationLimits {
        max_duration: Duration::ZERO,
        ..OperationLimits::default()
    };
    assert!(matches!(
        RepositoryOptions::new(ObjectLimits::default(), operation),
        Err(Error::InvalidLimit {
            name: "operation duration"
        })
    ));
}

#[tokio::test]
async fn empty_manifest_opens_without_inventing_refs_or_locator_state() {
    let backend = Arc::new(OpenTestStore::new());
    let object_store: Arc<dyn ObjectStore> = backend;
    let store = Store::new(object_store);
    let layout = StoreLayout::new(store.clone(), "org/empty".to_owned());
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .expect("create layout");
    create_manifest(
        &store,
        &layout,
        &Manifest::default_for_repo("refs/heads/main"),
    )
    .await
    .expect("create empty manifest");
    let snapshot = crab_metadata::manifest_store::read_repository_snapshot(&store, &layout)
        .await
        .expect("capture empty snapshot");
    let repository = RemoteGitRepository::from_snapshot(
        layout.clone(),
        &snapshot,
        RepositoryIdentity::new("memory", "org/empty", 1).expect("identity"),
        Arc::new(RemoteGitRuntime::default()),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("open empty repository");
    assert!(repository.refs().is_empty());
    assert_eq!(repository.pack_count(), 0);
    assert!(
        repository
            .catalog_visibility_available(&CancellationToken::new())
            .await
            .expect("empty repository visibility proof")
    );
    let mut snapshot = crab_metadata::manifest_store::read_repository_snapshot(&store, &layout)
        .await
        .expect("snapshot");
    assert!(repository.matches_snapshot(&snapshot));
    snapshot.manifest_etag.push_str("-different");
    assert!(!repository.matches_snapshot(&snapshot));
    assert!(repository.matches_store_layout(&layout));
    for other in [
        StoreLayout::new(store.clone(), "org/other".to_owned()),
        StoreLayout::with_global_prefix(store, "org/empty".to_owned(), "other-global".to_owned()),
        StoreLayout::new(
            Store::new(Arc::new(object_store::memory::InMemory::new())),
            "org/empty".to_owned(),
        ),
    ] {
        assert!(!repository.matches_store_layout(&other));
    }
}

#[tokio::test]
async fn snapshot_overlay_accepts_older_catalog_with_complete_pack_subset() {
    let fixture = open_fixture(2, Some(1)).await;
    crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
        .await
        .expect("layout");
    let snapshot =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await
            .expect("snapshot");
    let runtime = Arc::new(RemoteGitRuntime::default());

    let repository = RemoteGitRepository::from_snapshot_with_catalog_tail(
        fixture.layout.clone(),
        &snapshot,
        RepositoryIdentity::new("memory", fixture.layout.repo_prefix(), 1).expect("identity"),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("catalog-tail snapshot");

    assert_eq!(
        repository
            .state
            .lookup_catalog_identity
            .map(|identity| identity.generation),
        Some(1)
    );
    assert!(repository.state.catalog_identity.is_none());
    runtime.shutdown().await;
}

#[tokio::test]
async fn snapshot_overlay_rejects_catalog_whose_pack_inventory_is_not_a_subset() {
    let fixture = open_fixture(1, Some(1)).await;
    crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
        .await
        .expect("layout");
    let mut snapshot =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await
            .expect("snapshot");
    snapshot.journal.packs[0].pack_id = "44".repeat(32);
    snapshot.journal.packs[0].content_hash = "44".repeat(32);
    let runtime = Arc::new(RemoteGitRuntime::default());

    let repository = RemoteGitRepository::from_snapshot_with_catalog_tail(
        fixture.layout.clone(),
        &snapshot,
        RepositoryIdentity::new("memory", fixture.layout.repo_prefix(), 1).expect("identity"),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("canonical snapshot fallback");

    assert!(repository.state.lookup_catalog_identity.is_none());
    runtime.shutdown().await;
}

#[tokio::test]
async fn snapshot_overlay_falls_back_when_catalog_inventory_is_unavailable() {
    let fixture = open_fixture(1, Some(1)).await;
    crab_metadata::layout_descriptor::ensure_canonical_layout(&fixture.store, &fixture.layout)
        .await
        .expect("layout");
    let snapshot =
        crab_metadata::manifest_store::read_repository_snapshot(&fixture.store, &fixture.layout)
            .await
            .expect("snapshot");
    let catalog_inventory = fixture.layout.repo_path(&format!(
        "metadata/pack/indexes/{}.json",
        fixture.manifest.pack_index_hash
    ));
    fixture
        .backend
        .delete(&catalog_inventory)
        .await
        .expect("remove catalog inventory");
    let runtime = Arc::new(RemoteGitRuntime::default());

    let repository = RemoteGitRepository::from_snapshot_with_catalog_tail(
        fixture.layout.clone(),
        &snapshot,
        RepositoryIdentity::new("memory", fixture.layout.repo_prefix(), 1).expect("identity"),
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .expect("canonical snapshot fallback");

    assert!(repository.state.lookup_catalog_identity.is_none());
    runtime.shutdown().await;
}

#[tokio::test]
async fn repository_handle_never_mutates_to_a_concurrently_published_generation() {
    let fixture = open_fixture(1, Some(1)).await;
    let repository = open(&fixture).await.expect("open generation one");
    let mut next = fixture.manifest.clone();
    next.generation = 2;
    next.refs.insert(
        "refs/heads/main".to_owned(),
        "2222222222222222222222222222222222222222".to_owned(),
    );
    next.seal_git_validation();
    let (_, etag) = crab_metadata::manifest_store::read_manifest(&fixture.store, &fixture.layout)
        .await
        .expect("read manifest");
    write_manifest_cas(&fixture.store, &fixture.layout, &next, &etag)
        .await
        .expect("publish manifest");
    let object_store: Arc<dyn ObjectStore> = fixture.backend.clone();
    let mut writer = GitObjectLocatorWriter::open(object_store, "org/repo")
        .await
        .expect("open locator");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: MerkleHash::from_hex(&next.pack_index_hash).expect("inventory hash"),
        })
        .await
        .expect("publish coverage");
    writer.close().await.expect("close locator");

    assert_eq!(repository.generation(), 1);
    assert_eq!(
        repository.refs().head.as_ref().map(|head| head.target),
        Some(parse_oid("1111111111111111111111111111111111111111").expect("OID"))
    );
    // A new operation on an old handle must retain its immutable catalog,
    // rather than follow the checkpoint published with the new refs.
    let operation = repository
        .operation(OperationKind::Repository, &CancellationToken::new())
        .await
        .expect("open pinned catalog after publication");
    operation
        .finish(Ok(()))
        .await
        .expect("close pinned catalog");

    let current = open(&fixture).await.expect("open generation two");
    assert_eq!(current.generation(), 2);
    assert_eq!(
        current.refs().head.as_ref().map(|head| head.target),
        Some(parse_oid("2222222222222222222222222222222222222222").expect("OID"))
    );
    assert_eq!(current.pack_count(), 1);
    assert_eq!(fixture.pack_id.to_string().len(), 64);
}

#[test]
fn manifest_refs_reject_invalid_names_and_orphan_peeled_targets() {
    let mut invalid = Manifest::default_for_repo("refs/heads/main");
    invalid.refs.insert(
        "refs/heads/bad..name".to_owned(),
        "1111111111111111111111111111111111111111".to_owned(),
    );
    assert!(matches!(
        RepositoryRefs::try_from(&invalid),
        Err(Error::RepositoryState {
            reason: RepositoryStateError::InvalidReference
        })
    ));

    let mut orphan = Manifest::default_for_repo("refs/heads/main");
    orphan.peeled_refs.insert(
        "refs/tags/missing".to_owned(),
        "1111111111111111111111111111111111111111".to_owned(),
    );
    assert!(matches!(
        RepositoryRefs::try_from(&orphan),
        Err(Error::RepositoryState {
            reason: RepositoryStateError::OrphanPeeledReference
        })
    ));
}

#[tokio::test]
async fn pinned_inventory_comparison_rejects_changed_or_duplicate_packs() {
    let fixture = open_fixture(1, Some(1)).await;
    let repository = open(&fixture).await.unwrap();
    let packs = read_bulk_pack_list(
        &fixture.store,
        &fixture.layout,
        &fixture.manifest.pack_index_hash,
    )
    .await
    .unwrap();
    assert!(repository.matches_pack_inventory(&packs).unwrap());
    let mut changed = packs.clone();
    changed[0].size += 1;
    assert!(!repository.matches_pack_inventory(&changed).unwrap());
    changed = packs.clone();
    changed[0].object_count += 1;
    assert!(!repository.matches_pack_inventory(&changed).unwrap());
    changed = packs.clone();
    changed[0].pack_id = "f".repeat(64);
    assert!(!repository.matches_pack_inventory(&changed).unwrap());
    assert!(!repository.matches_pack_inventory(&[]).unwrap());
    let duplicated = [packs[0].clone(), packs[0].clone()];
    assert!(matches!(
        repository.matches_pack_inventory(&duplicated),
        Err(Error::RepositoryState {
            reason: RepositoryStateError::DuplicatePack
        })
    ));
}

#[test]
fn short_ref_resolution_rejects_ambiguity_and_abbreviated_oid_fallback() {
    let oid = parse_oid("1111111111111111111111111111111111111111").expect("OID");
    let refs = RepositoryRefs {
        head: None,
        unborn_head: None,
        entries: vec![
            RepositoryRef {
                name: "refs/heads/release".to_owned(),
                target: oid,
                peeled: None,
            },
            RepositoryRef {
                name: "refs/tags/release".to_owned(),
                target: oid,
                peeled: None,
            },
        ],
    };
    assert!(matches!(
        select_reference(&refs, "release"),
        Err(Error::Revision {
            reason: RevisionError::AmbiguousReference
        })
    ));
    assert!(matches!(
        select_reference(&RepositoryRefs::default(), "deadbeef"),
        Err(Error::Revision {
            reason: RevisionError::AbbreviatedObjectId
        })
    ));
}

fn tag(oid: ObjectId, target: ObjectId) -> crate::AnnotatedTag {
    crate::AnnotatedTag {
        oid,
        target,
        target_kind: gix_object::Kind::Tag,
        name: Bytes::from_static(b"tag"),
        tagger: None,
        message: Bytes::new(),
        signature: None,
    }
}

proptest! {
    #[test]
    fn tag_depth_limit_is_exact(maximum in 0usize..32) {
        let mut state = TagPeelState::new(maximum);
        for index in 0..maximum {
            let oid = ObjectId::from([index as u8 + 1; 20]);
            let target = ObjectId::from([index as u8 + 2; 20]);
            state.visit(oid).expect("unique tag");
            state.push(tag(oid, target)).expect("within depth");
        }
        let oid = ObjectId::from([200; 20]);
        let rejected = matches!(
            state.push(tag(oid, ObjectId::from([201; 20]))),
            Err(Error::Revision { reason: RevisionError::TagDepth })
        );
        prop_assert!(rejected);
    }

    #[test]
    fn repeated_tag_oid_is_always_a_cycle(bytes in proptest::array::uniform20(any::<u8>())) {
        let oid = ObjectId::from(bytes);
        let mut state = TagPeelState::new(8);
        state.visit(oid).expect("first visit");
        let rejected = matches!(
            state.visit(oid),
            Err(Error::Revision { reason: RevisionError::TagCycle })
        );
        prop_assert!(rejected);
    }
}
