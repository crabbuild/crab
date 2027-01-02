#![expect(clippy::unwrap_used, reason = "test assertions")]

use super::*;
use bytes::Bytes;

#[path = "store_ref_capture_checkpoint_cache_tests.rs"]
mod checkpoint_cache;
use futures_util::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectStore, ObjectStoreExt,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug)]
enum Identity {
    ETag,
    WeakETag,
    FixedETag,
    Version,
    NullVersion,
    EmptyVersion,
    Absent,
}

#[derive(Debug)]
struct WriteBurst {
    path: object_store::path::Path,
    until: tokio::time::Instant,
    bodies: [Bytes; 2],
    next: usize,
}

#[derive(Debug)]
struct ChangingHeads {
    inner: object_store::memory::InMemory,
    identity: Identity,
    replacements: Mutex<BTreeMap<object_store::path::Path, Option<Bytes>>>,
    reads: Mutex<BTreeMap<String, usize>>,
    lists: AtomicUsize,
    always_changing: bool,
    dishonest_get: AtomicUsize,
    burst: Mutex<Option<WriteBurst>>,
}

impl std::fmt::Display for ChangingHeads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("changing ref heads")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ChangingHeads {
    async fn put_opts(
        &self,
        path: &object_store::path::Path,
        body: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(path, body, options).await
    }

    async fn put_multipart_opts(
        &self,
        path: &object_store::path::Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &object_store::path::Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        *self
            .reads
            .lock()
            .unwrap()
            .entry(path.to_string())
            .or_default() += 1;
        // Let simultaneous cache misses overlap even on an in-memory store.
        tokio::task::yield_now().await;
        let mut result = self.inner.get_opts(path, options).await?;
        match self.dishonest_get.load(Ordering::SeqCst) {
            1 => result.meta.size += 1,
            2 => result.meta.size = result.meta.size.saturating_sub(1),
            _ => {}
        }
        if matches!(self.identity, Identity::WeakETag) {
            result.meta.e_tag = result.meta.e_tag.map(|tag| format!("W/{tag}"));
        }
        if matches!(self.identity, Identity::FixedETag) {
            result.meta.e_tag = Some("opaque".to_owned());
        }
        if matches!(self.identity, Identity::Version) {
            result.meta.version = result.meta.e_tag.take();
        }
        if matches!(
            self.identity,
            Identity::NullVersion | Identity::EmptyVersion
        ) {
            result.meta.version = Some(
                if matches!(self.identity, Identity::NullVersion) {
                    "null"
                } else {
                    ""
                }
                .to_owned(),
            );
            result.meta.e_tag = None;
        }
        let replacement = self.replacements.lock().unwrap().remove(path);
        let burst = {
            let mut burst = self.burst.lock().unwrap();
            burst
                .as_mut()
                .filter(|burst| burst.path == *path && tokio::time::Instant::now() < burst.until)
                .map(|burst| {
                    let body = burst.bodies[burst.next % 2].clone();
                    burst.next += 1;
                    Some(body)
                })
        };
        let replacement = burst.or(replacement);
        if let Some(body) = replacement {
            // Publish between the first listing/body read and the second listing.
            match body {
                Some(body) => {
                    self.inner.put(path, body.into()).await?;
                }
                None => {
                    self.inner.delete(path).await?;
                }
            }
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        paths: BoxStream<'static, object_store::Result<object_store::path::Path>>,
    ) -> BoxStream<'static, object_store::Result<object_store::path::Path>> {
        self.inner.delete_stream(paths)
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        let identity = self.identity;
        let sequence = self.lists.fetch_add(1, Ordering::SeqCst);
        let changing = self.always_changing;
        self.inner
            .list(prefix)
            .map(move |item| {
                item.map(|mut meta| {
                    match identity {
                        Identity::ETag => {}
                        Identity::WeakETag => {
                            meta.e_tag = meta.e_tag.map(|tag| format!("W/{tag}"));
                        }
                        Identity::FixedETag => {
                            meta.e_tag = Some("opaque".to_owned());
                        }
                        Identity::Version => {
                            meta.version = meta.e_tag.take();
                        }
                        Identity::NullVersion | Identity::EmptyVersion => {
                            meta.version = Some(
                                if matches!(identity, Identity::NullVersion) {
                                    "null"
                                } else {
                                    ""
                                }
                                .to_owned(),
                            );
                            meta.e_tag = None;
                        }
                        Identity::Absent => {
                            meta.e_tag = None;
                            meta.version = None;
                        }
                    }
                    if changing {
                        meta.size += sequence as u64;
                    }
                    meta
                })
            })
            .boxed()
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

async fn fixture(
    identity: Identity,
    deleted: bool,
    always_changing: bool,
) -> (
    StoreLayout<Store>,
    super::super::RepositoryRoot,
    Arc<ChangingHeads>,
) {
    let store = Arc::new(ChangingHeads {
        inner: object_store::memory::InMemory::new(),
        identity,
        replacements: Mutex::new(BTreeMap::new()),
        reads: Mutex::new(BTreeMap::new()),
        lists: AtomicUsize::new(0),
        always_changing,
        dishonest_get: AtomicUsize::new(0),
        burst: Mutex::new(None),
    });
    let layout = StoreLayout::new(
        Store::new(store.clone()),
        "repositories/capture-retries".to_owned(),
    );
    let root = super::super::RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap();
    for name in ["refs/heads/changed", "refs/heads/unchanged"] {
        let head =
            CapsuleRefHead::from_root(name, root.ref_epoch().to_owned(), None, None).unwrap();
        layout
            .store()
            .create_strict(
                &layout.capsule_ref_head_path(&capsule_ref_name_key(name)),
                head.encode().unwrap(),
            )
            .await
            .unwrap();
    }
    let retired = CapsuleRefHead::from_root(
        "refs/heads/changed",
        "2".repeat(64),
        Some("3".repeat(40)),
        None,
    )
    .unwrap();
    store.replacements.lock().unwrap().insert(
        layout.capsule_ref_head_path(&capsule_ref_name_key("refs/heads/changed")),
        (!deleted).then(|| retired.encode().unwrap()),
    );
    (layout, root, store)
}

#[tokio::test]
async fn ref_capture_reuses_only_unchanged_provider_versions_during_retry() {
    for identity in [
        Identity::ETag,
        Identity::WeakETag,
        Identity::Version,
        Identity::NullVersion,
        Identity::EmptyVersion,
        Identity::Absent,
    ] {
        for deleted in [false, true] {
            let (layout, root, store) = fixture(identity, deleted, false).await;
            let (heads, active) = capture_ref_heads(&layout, &root).await.unwrap();
            assert!(active.is_empty());
            assert_eq!(heads.len(), 1);
            assert_eq!(heads[0].ref_name(), "refs/heads/unchanged");
            assert_eq!(store.lists.load(Ordering::SeqCst), 3);
            let reads = store.reads.lock().unwrap();
            let unchanged =
                layout.capsule_ref_head_path(&capsule_ref_name_key("refs/heads/unchanged"));
            assert_eq!(
                reads[&unchanged.to_string()],
                if matches!(
                    identity,
                    Identity::Absent
                        | Identity::NullVersion
                        | Identity::EmptyVersion
                        | Identity::WeakETag
                ) {
                    2
                } else {
                    1
                },
                "{identity:?}, deleted={deleted}"
            );
            let changed = layout.capsule_ref_head_path(&capsule_ref_name_key("refs/heads/changed"));
            assert_eq!(reads[&changed.to_string()], if deleted { 1 } else { 2 });
        }
    }
}

#[tokio::test(start_paused = true)]
async fn ref_capture_reuse_preserves_the_bounded_stability_check() {
    let (layout, root, store) = fixture(Identity::ETag, false, true).await;
    assert!(capture_ref_heads(&layout, &root).await.is_err());
    assert_eq!(store.lists.load(Ordering::SeqCst), 33);
}

#[tokio::test(start_paused = true)]
async fn ref_capture_waits_for_a_finite_write_burst() {
    for burst_ms in [40, 900] {
        let (layout, root, store) = fixture(Identity::ETag, false, false).await;
        store.replacements.lock().unwrap().clear();
        let name = "refs/heads/changed";
        let path = layout.capsule_ref_head_path(&capsule_ref_name_key(name));
        let current = CapsuleRefHead::from_root(name, root.ref_epoch().to_owned(), None, None)
            .unwrap()
            .encode()
            .unwrap();
        let retired = CapsuleRefHead::from_root(name, "2".repeat(64), None, None)
            .unwrap()
            .encode()
            .unwrap();
        *store.burst.lock().unwrap() = Some(WriteBurst {
            path: path.clone(),
            until: tokio::time::Instant::now() + std::time::Duration::from_millis(burst_ms),
            bodies: [retired, current],
            next: 0,
        });

        let captured = capture_ref_heads(&layout, &root).await.unwrap();
        let mut expected = Vec::new();
        for name in ["refs/heads/changed", "refs/heads/unchanged"] {
            let path = layout.capsule_ref_head_path(&capsule_ref_name_key(name));
            let body = store.inner.get(&path).await.unwrap().bytes().await.unwrap();
            let head = CapsuleRefHead::decode(&body).unwrap();
            if head.ref_epoch() == root.ref_epoch() {
                expected.push(head);
            }
        }
        assert_eq!(captured, (expected, BTreeSet::new()));
    }
}

async fn prepared_head_fixture() -> (
    StoreLayout<Store>,
    super::super::RepositoryRoot,
    Arc<ChangingHeads>,
    super::super::CapsuleTransactionRecord,
    String,
) {
    use super::super::{
        Capsule, CapsulePointer, CapsuleRefEdit, CapsuleTransaction, CapsuleTransactionRecord,
    };
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    let base = RootRecord::encode(root.clone()).unwrap();
    let name = "refs/heads/unchanged";
    let oid = "4".repeat(40);
    let transaction = CapsuleTransaction::new(
        base.digest(),
        vec![CapsuleRefEdit::new(name, None, Some(oid.clone()), None)],
    )
    .unwrap();
    let run = CapsuleRun::leaf(Capsule::build(&transaction, vec![], vec![]).unwrap()).unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let transaction_id = transaction.id().unwrap();
    let activation = "5".repeat(64);
    let head = CapsuleRefHead::from_root(name, root.ref_epoch().to_owned(), None, None).unwrap();
    let visible = head.visible(&BTreeSet::new()).clone();
    let next = head
        .successor_state(
            &BTreeSet::new(),
            Some(oid.clone()),
            None,
            transaction_id.clone(),
            vec![pointer],
        )
        .unwrap();
    let prepared = head.prepare(visible, activation.clone(), next).unwrap();
    let head_path = layout.capsule_ref_head_path(&capsule_ref_name_key(name));
    layout
        .store()
        .put_overwrite(&head_path, prepared.encode().unwrap())
        .await
        .unwrap();
    let preparing =
        CapsuleTransactionRecord::preparing(activation.clone(), transaction_id).unwrap();
    let record_path = layout.capsule_transaction_path(&activation);
    layout
        .store()
        .create_strict(&record_path, preparing.encode().unwrap())
        .await
        .unwrap();
    (layout, root, store, preparing, oid)
}

#[tokio::test]
async fn ref_capture_rechecks_activation_when_a_prepared_head_is_reused() {
    let (layout, root, store, preparing, oid) = prepared_head_fixture().await;
    let activation = preparing.activation_id().to_owned();
    let record_path = layout.capsule_transaction_path(&activation);
    let head_path = layout.capsule_ref_head_path(&capsule_ref_name_key("refs/heads/unchanged"));
    store.replacements.lock().unwrap().insert(
        record_path.clone(),
        Some(preparing.commit().unwrap().encode().unwrap()),
    );

    let (heads, active) = capture_ref_heads(&layout, &root).await.unwrap();
    assert_eq!(active, BTreeSet::from([activation]));
    assert_eq!(heads.len(), 1);
    assert_eq!(heads[0].visible(&active).oid(), Some(oid.as_str()));
    let reads = store.reads.lock().unwrap();
    assert_eq!(reads[&head_path.to_string()], 1);
    assert_eq!(reads[&record_path.to_string()], 2);
}

#[tokio::test]
async fn bounded_ref_capture_rejects_count_bytes_and_dishonest_get_before_trusting_a_view() {
    for mode in 0..4 {
        let (layout, root, store) = fixture(Identity::ETag, false, false).await;
        store.replacements.lock().unwrap().clear();
        let (heads, bytes) = match mode {
            0 => (1, 16 * 1024),
            1 => (10, 1),
            2 => {
                store.dishonest_get.store(1, Ordering::SeqCst);
                (10, 16 * 1024)
            }
            _ => {
                store.dishonest_get.store(2, Ordering::SeqCst);
                (10, 16 * 1024)
            }
        };
        assert!(
            capture_ref_heads_bounded(&layout, &root, heads, bytes)
                .await
                .is_err(),
            "mode {mode}"
        );
        if mode == 0 {
            assert!(store.reads.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn bounded_ref_capture_accounts_for_activation_bodies_in_the_same_budget() {
    let (layout, root, store, _, _) = prepared_head_fixture().await;
    store.replacements.lock().unwrap().clear();
    let heads = store
        .inner
        .list(Some(&layout.capsule_ref_heads_prefix()))
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let budget = heads.iter().map(|meta| meta.size).sum::<u64>();
    assert!(
        capture_ref_heads_bounded(&layout, &root, 10, budget)
            .await
            .is_err()
    );
    assert!(
        capture_ref_heads_bounded(&layout, &root, 10, budget + 16 * 1024)
            .await
            .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn bounded_ref_capture_keeps_stability_validation_and_list_optional_tokens() {
    let (layout, root, store) = fixture(Identity::Absent, false, false).await;
    store.replacements.lock().unwrap().clear();
    assert_eq!(
        capture_ref_heads_bounded(&layout, &root, 10, 16 * 1024)
            .await
            .unwrap()
            .0
            .len(),
        2
    );
    let (layout, root, _) = fixture(Identity::ETag, false, true).await;
    assert!(
        capture_ref_heads_bounded(&layout, &root, 10, 1024 * 1024)
            .await
            .is_err()
    );
}

fn service_layout(layout: &StoreLayout<Store>) -> StoreLayout<Store> {
    StoreLayout::new(
        layout
            .store()
            .clone()
            .with_target_identity([1; 32])
            .with_verified_read_cache(crab_storage::VerifiedReadCache::new(1 << 20)),
        layout.repo_prefix().to_owned(),
    )
}

#[tokio::test]
async fn repeated_captures_and_push_discovery_require_fresh_strong_identities() {
    for identity in [
        Identity::ETag,
        Identity::Version,
        Identity::WeakETag,
        Identity::NullVersion,
        Identity::EmptyVersion,
        Identity::Absent,
    ] {
        let (layout, root, store) = fixture(identity, false, false).await;
        store.replacements.lock().unwrap().clear();
        let layout = service_layout(&layout);
        let cold = capture_ref_head_snapshot(&layout, &root).await.unwrap();
        store.reads.lock().unwrap().clear();
        store.lists.store(0, Ordering::SeqCst);
        let warm = capture_ref_head_snapshot(&layout, &root).await.unwrap();
        assert_eq!(warm.heads(), cold.heads());
        assert_eq!(warm.identities, cold.identities);
        assert_eq!(
            load_ref_heads_for_push(&layout, &root).await.unwrap().len(),
            2
        );
        let reads = store.reads.lock().unwrap().values().sum::<usize>();
        let expected = if matches!(identity, Identity::ETag | Identity::Version) {
            0
        } else {
            4
        };
        assert_eq!(
            (reads, store.lists.load(Ordering::SeqCst)),
            (expected, 3),
            "{identity:?}"
        );
    }
}

#[tokio::test]
async fn warm_capture_observes_replacement_creation_and_deletion() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    let layout = service_layout(&layout);
    let name = "refs/heads/changed";
    let path = layout.capsule_ref_head_path(&capsule_ref_name_key(name));
    store.replacements.lock().unwrap().clear();
    // Same encoded length, different provider identity and authority epoch.
    let retired = CapsuleRefHead::from_root(name, "2".repeat(64), None, None)
        .unwrap()
        .encode()
        .unwrap();
    capture_ref_heads(&layout, &root).await.unwrap();
    store.reads.lock().unwrap().clear();
    layout.store().put_overwrite(&path, retired).await.unwrap();
    let new = "refs/heads/new";
    let new_path = layout.capsule_ref_head_path(&capsule_ref_name_key(new));
    let head = CapsuleRefHead::from_root(new, root.ref_epoch().to_owned(), None, None).unwrap();
    layout
        .store()
        .create_strict(&new_path, head.encode().unwrap())
        .await
        .unwrap();
    let (heads, _) = capture_ref_heads(&layout, &root).await.unwrap();
    assert_eq!(
        heads
            .iter()
            .map(CapsuleRefHead::ref_name)
            .collect::<Vec<_>>(),
        [new, "refs/heads/unchanged"]
    );
    store.inner.delete(&new_path).await.unwrap();
    let (heads, _) = capture_ref_heads(&layout, &root).await.unwrap();
    assert_eq!(
        heads
            .iter()
            .map(CapsuleRefHead::ref_name)
            .collect::<Vec<_>>(),
        ["refs/heads/unchanged"]
    );
    assert_eq!(
        *store.reads.lock().unwrap(),
        BTreeMap::from([(path.to_string(), 1), (new_path.to_string(), 1)])
    );
}

#[tokio::test]
async fn retained_prepared_heads_require_current_activation() {
    let (layout, root, store, preparing, oid) = prepared_head_fixture().await;
    store.replacements.lock().unwrap().clear();
    let layout = service_layout(&layout);
    let path = layout.capsule_transaction_path(preparing.activation_id());
    let (_, active) = capture_ref_heads(&layout, &root).await.unwrap();
    assert!(active.is_empty());
    store.reads.lock().unwrap().clear();
    layout
        .store()
        .put_overwrite(&path, preparing.commit().unwrap().encode().unwrap())
        .await
        .unwrap();
    let (heads, active) = capture_ref_heads(&layout, &root).await.unwrap();
    assert!(
        heads
            .iter()
            .any(|head| head.visible(&active).oid() == Some(oid.as_str()))
    );
    assert_eq!(
        *store.reads.lock().unwrap(),
        BTreeMap::from([(path.to_string(), 1)])
    );
    store.inner.delete(&path).await.unwrap();
    assert!(capture_ref_heads(&layout, &root).await.is_err());
}

async fn put_empty_head(
    layout: &StoreLayout<Store>,
    root: &super::super::RepositoryRoot,
    name: &str,
) {
    let head = CapsuleRefHead::from_root(name, root.ref_epoch().to_owned(), None, None).unwrap();
    let path = layout.capsule_ref_head_path(&capsule_ref_name_key(name));
    let body = head.encode().unwrap();
    layout.store().put_overwrite(&path, body).await.unwrap();
}

#[tokio::test]
async fn bounded_listings_never_confirm_partial_ref_sets() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    store.replacements.lock().unwrap().clear();
    let capture = capture_ref_head_snapshot(&layout, &root).await.unwrap();
    assert!(
        RefHeadListing::read_bounded(&layout, 1)
            .await
            .unwrap()
            .is_none()
    );
    let complete = RefHeadListing::read_bounded(&layout, 2)
        .await
        .unwrap()
        .unwrap();
    assert!(capture.is_current(&complete));
    put_empty_head(&layout, &root, "refs/heads/third").await;
    assert!(
        RefHeadListing::read_bounded(&layout, 2)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_capture_is_current_until_a_head_changes() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    store.replacements.lock().unwrap().clear();
    for change in ["none", "write", "create", "delete"] {
        let capture = capture_ref_head_snapshot(&layout, &root).await.unwrap();
        match change {
            "write" => put_empty_head(&layout, &root, "refs/heads/unchanged").await,
            "create" => put_empty_head(&layout, &root, "refs/heads/new").await,
            "delete" => {
                let name = capsule_ref_name_key("refs/heads/changed");
                let path = layout.capsule_ref_head_path(&name);
                store.inner.delete(&path).await.unwrap();
            }
            _ => {}
        }
        let listing = RefHeadListing::read(&layout).await.unwrap();
        assert_eq!(capture.is_current(&listing), change == "none", "{change}");
        let current = capture_ref_head_snapshot(&layout, &root).await.unwrap();
        let before = capture.settled_listing_digest().unwrap();
        let after = current.settled_listing_digest().unwrap();
        assert_eq!(before == after, change == "none", "{change}");
    }
}

#[tokio::test]
async fn only_strong_identities_prove_a_capture_current() {
    for identity in [
        Identity::ETag,
        Identity::Version,
        Identity::WeakETag,
        Identity::NullVersion,
        Identity::EmptyVersion,
        Identity::Absent,
    ] {
        let (layout, root, store) = fixture(identity, false, false).await;
        store.replacements.lock().unwrap().clear();
        let capture = capture_ref_head_snapshot(&layout, &root).await.unwrap();
        let listing = RefHeadListing::read(&layout).await.unwrap();
        let is_strong = matches!(identity, Identity::ETag | Identity::Version);
        assert_eq!(capture.is_current(&listing), is_strong, "{identity:?}");
        assert_eq!(capture.settled_listing_digest().is_some(), is_strong);
    }
}

#[tokio::test]
async fn a_capture_with_an_open_decision_is_never_current() {
    let (layout, root, store, preparing, _) = prepared_head_fixture().await;
    store.replacements.lock().unwrap().clear();
    let open = capture_ref_head_snapshot(&layout, &root).await.unwrap();
    // This moves the ref without a write to its head.
    let path = layout.capsule_transaction_path(preparing.activation_id());
    let committed = preparing.commit().unwrap().encode().unwrap();
    layout
        .store()
        .put_overwrite(&path, committed)
        .await
        .unwrap();
    let listing = RefHeadListing::read(&layout).await.unwrap();
    assert!(!open.is_current(&listing));
    assert!(open.settled_listing_digest().is_none());
    let decided = capture_ref_head_snapshot(&layout, &root).await.unwrap();
    assert!(decided.is_current(&listing));
    assert!(decided.settled_listing_digest().is_some());
}

#[tokio::test]
async fn no_listing_proves_a_capture_with_accepted_pushes_current() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    store.replacements.lock().unwrap().clear();
    let capture = capture_ref_head_snapshot(&layout, &root).await.unwrap();
    let shown = capture.with_accepted(&root, std::iter::empty()).unwrap();
    let listing = RefHeadListing::read(&layout).await.unwrap();
    assert!(!shown.is_current(&listing));
    assert!(shown.settled_listing_digest().is_none());
}

#[tokio::test]
async fn a_capture_from_a_listing_ends_with_another_one() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    store.replacements.lock().unwrap().clear();
    let listing = RefHeadListing::read(&layout).await.unwrap();
    // The first listing overlaps the read of the root, so a push can fall between them.
    put_empty_head(&layout, &root, "refs/heads/new").await;
    let capture = RefHeadSnapshot::capture_listed(&layout, &root, listing, None);
    let capture = capture.await.unwrap();
    let names = capture.heads().iter().map(|head| head.ref_name());
    let expected = [
        "refs/heads/changed",
        "refs/heads/new",
        "refs/heads/unchanged",
    ];
    assert!(names.eq(expected));
    store.lists.store(0, Ordering::SeqCst);
    let listing = RefHeadListing::read(&layout).await.unwrap();
    let capture = RefHeadSnapshot::capture_listed(&layout, &root, listing, None);
    capture.await.unwrap();
    assert_eq!(store.lists.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn bounded_diagnostics_bypass_retained_ref_heads() {
    let (layout, root, store) = fixture(Identity::ETag, false, false).await;
    store.replacements.lock().unwrap().clear();
    let layout = service_layout(&layout);
    capture_ref_heads(&layout, &root).await.unwrap();
    store.reads.lock().unwrap().clear();
    capture_ref_heads_bounded(&layout, &root, 2, 16 * 1024)
        .await
        .unwrap();
    assert_eq!(store.reads.lock().unwrap().values().sum::<usize>(), 2);
}

#[tokio::test]
async fn owner_hints_reuse_only_origin_verified_terminal_records() {
    let (layout, root, store, preparing, _) = prepared_head_fixture().await;
    store.replacements.lock().unwrap().clear();
    let id = preparing.activation_id().to_owned();
    let path = layout.capsule_transaction_path(&id);
    let recent = CommittedActivations::default();
    recent.select(&layout, vec![id.clone()]);
    assert!(
        recent
            .capture(&layout, &root)
            .await
            .unwrap()
            .active()
            .is_empty()
    );
    layout
        .store()
        .put_overwrite(&path, preparing.commit().unwrap().encode().unwrap())
        .await
        .unwrap();
    for _ in 0..2 {
        recent.select(&layout, vec![id.clone()]);
        assert!(
            recent
                .capture(&layout, &root)
                .await
                .unwrap()
                .active()
                .contains(&id)
        );
    }
    assert_eq!(store.reads.lock().unwrap()[&path.to_string()], 2);
    let (other, other_root, other_store, _, _) = prepared_head_fixture().await;
    other_store.replacements.lock().unwrap().clear();
    assert!(
        recent
            .capture(&other, &other_root)
            .await
            .unwrap()
            .active()
            .is_empty()
    );
    recent.select(&layout, vec![]);
    layout.store().delete(&path).await.unwrap();
    assert!(recent.capture(&layout, &root).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_owner_reads_share_one_verified_activation() {
    let (layout, root, store, preparing, _) = prepared_head_fixture().await;
    store.replacements.lock().unwrap().clear();
    let id = preparing.activation_id().to_owned();
    let path = layout.capsule_transaction_path(&id);
    let recent = CommittedActivations::default();
    recent.select(&layout, vec![id.clone()]);
    layout
        .store()
        .put_overwrite(&path, preparing.commit().unwrap().encode().unwrap())
        .await
        .unwrap();
    let captures =
        futures_util::future::join_all((0..8).map(|_| recent.capture(&layout, &root))).await;
    for capture in captures {
        assert!(capture.unwrap().active().contains(&id));
    }
    assert_eq!(store.reads.lock().unwrap()[&path.to_string()], 1);
}
