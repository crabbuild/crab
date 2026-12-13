use super::*;
use crate::{RepositoryAccess, RepositoryConfig};

fn repository_config(prefix: &str) -> RepositoryConfig {
    RepositoryConfig {
        #[cfg(feature = "provider-cdn")]
        cdn: None,
        name: "repo".to_owned(),
        provider: crab_storage::StorageProviderKind::Local,
        bucket: "memory".to_owned(),
        prefix: prefix.to_owned(),
        default_branch: "main".to_owned(),
        members: vec![crate::RepositoryMember {
            principal: "user".to_owned(),
            access: RepositoryAccess::Read,
        }],
        protected_branches: Vec::new(),
        git_blob_max_bytes: 1024 * 1024,
        max_active_multipart_uploads: 16,
        multipart_staging_bytes_per_upload: 50_000_000_000_000,
        multipart_upload_ttl_seconds: 604_800,
    }
}

#[tokio::test]
async fn attribute_history_is_shared_across_paths_pages_and_full_reads() {
    use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Gets(AtomicUsize);
    impl StorageObserver for Gets {
        fn started(&self, _: StorageOperation) {}
        fn finished(&self, observation: StorageObservation) {
            if observation.operation == StorageOperation::Get {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let gets = Arc::new(Gets::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(gets.clone());
    let repository = Repository::new(repository_config("shared-attributes"), store).unwrap();
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let value =
        crate::attributes::ObjectAttributes::new(oid, "value".to_owned(), 0, 0, Default::default());
    for index in 1_u8..=64 {
        let changes = if index == 1 {
            BTreeMap::from([
                ("alpha".to_owned(), Some(value.clone())),
                ("beta".to_owned(), Some(value.clone())),
            ])
        } else {
            BTreeMap::from([(format!("path-{index}"), Some(value.clone()))])
        };
        crate::attributes::save_delta(
            &repository,
            gix_hash::ObjectId::from([index; 20]),
            (index > 1).then(|| gix_hash::ObjectId::from([index - 1; 20])),
            changes,
            false,
            None,
        )
        .await
        .unwrap();
    }
    let commit = gix_hash::ObjectId::from([64; 20]);
    repository
        .attributes
        .object(commit, "path-64", oid)
        .await
        .unwrap();
    let recent_reads = gets.0.load(Ordering::Relaxed);
    let alpha = repository
        .attributes
        .object(commit, "alpha", oid)
        .await
        .unwrap();
    gets.0.store(0, Ordering::Relaxed);
    let beta = repository
        .attributes
        .object(commit, "beta", oid)
        .await
        .unwrap();
    let page = repository
        .attributes
        .objects(
            commit,
            &[("alpha".to_owned(), oid), ("beta".to_owned(), oid)],
        )
        .await
        .unwrap();
    let manifest = repository.attributes.load(commit).await.unwrap();
    assert_eq!(
        (
            recent_reads,
            gets.0.load(Ordering::Relaxed),
            alpha.map(|v| v.etag),
            beta.map(|v| v.etag),
            page.len(),
            manifest.is_complete()
        ),
        (
            1,
            0,
            Some("value".to_owned()),
            Some("value".to_owned()),
            2,
            true
        )
    );
}

#[tokio::test]
async fn shared_attribute_progress_preserves_tombstones_oid_binding_and_history() {
    use std::collections::BTreeMap;
    let repository = Repository::new(
        repository_config("attribute-identity"),
        Store::new(Arc::new(object_store::memory::InMemory::new())),
    )
    .unwrap();
    let old = gix_hash::ObjectId::from([7; 20]);
    let new = gix_hash::ObjectId::from([8; 20]);
    let value = |oid, etag: &str| {
        crate::attributes::ObjectAttributes::new(oid, etag.to_owned(), 0, 0, Default::default())
    };
    let base = gix_hash::ObjectId::from([1; 20]);
    let tip = gix_hash::ObjectId::from([2; 20]);
    crate::attributes::save_delta(
        &repository,
        base,
        None,
        BTreeMap::from([
            ("deleted".to_owned(), Some(value(old, "old"))),
            ("changed".to_owned(), Some(value(old, "old"))),
            ("untouched".to_owned(), Some(value(old, "old"))),
        ]),
        false,
        None,
    )
    .await
    .unwrap();
    crate::attributes::save_delta(
        &repository,
        tip,
        Some(base),
        BTreeMap::from([
            ("deleted".to_owned(), None),
            ("changed".to_owned(), Some(value(new, "new"))),
        ]),
        false,
        None,
    )
    .await
    .unwrap();
    let deleted = repository
        .attributes
        .object(tip, "deleted", old)
        .await
        .unwrap();
    let stale = repository
        .attributes
        .object(tip, "changed", old)
        .await
        .unwrap();
    let untouched = repository
        .attributes
        .object(tip, "untouched", old)
        .await
        .unwrap();
    let changed = repository
        .attributes
        .object(tip, "changed", new)
        .await
        .unwrap();
    let historical = repository
        .attributes
        .object(base, "deleted", old)
        .await
        .unwrap();
    assert_eq!(
        (
            deleted.map(|v| v.etag),
            stale.map(|v| v.etag),
            untouched.map(|v| v.etag),
            changed.map(|v| v.etag),
            historical.map(|v| v.etag)
        ),
        (
            None,
            None,
            Some("old".to_owned()),
            Some("new".to_owned()),
            Some("old".to_owned())
        )
    );
}

#[test]
fn foreground_write_cancels_only_maintenance_that_has_not_started() {
    let parent = CancellationToken::new();
    let maintenance = WriteMaintenance::new();
    maintenance.begin();
    let (first_epoch, first) = maintenance
        .finish(&parent)
        .expect("idle repository schedules maintenance");

    maintenance.begin();
    assert!(first.is_cancelled());
    let (second_epoch, second) = maintenance
        .finish(&parent)
        .expect("new idle epoch schedules replacement maintenance");
    assert!(second_epoch > first_epoch && maintenance.start(second_epoch));

    maintenance.begin();
    assert!(!second.is_cancelled());
    let (third_epoch, third) = maintenance
        .finish(&parent)
        .expect("a write during maintenance schedules a follow-up pass");
    assert_eq!(maintenance.complete_pass(second_epoch), Some(third_epoch));
    assert!(third.is_cancelled());
    assert_eq!(maintenance.complete_pass(third_epoch), None);

    parent.cancel();
    assert!(second.is_cancelled());
}

#[test]
fn read_view_cells_evict_before_inserting_past_capacity() {
    let mut cache: HashMap<String, Arc<OnceCell<()>>> = HashMap::new();
    let first = bounded_cell(&mut cache, "first".to_owned(), 2);
    let _second = bounded_cell(&mut cache, "second".to_owned(), 2);
    assert_eq!(cache.len(), 2);

    let third = bounded_cell(&mut cache, "third".to_owned(), 2);
    assert_eq!(cache.len(), 1);
    assert!(!cache.contains_key("first"));
    assert!(Arc::ptr_eq(
        &third,
        cache.get("third").expect("third cell is cached")
    ));
    assert_eq!(Arc::strong_count(&first), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refreshes_share_one_generation_view() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "read-view-test".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let repository = Arc::new(Repository::new(repository_config("read-view-test"), store).unwrap());
    let runtime = Arc::new(RemoteGitRuntime::default());
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut reads = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let repository = Arc::clone(&repository);
        let runtime = Arc::clone(&runtime);
        let barrier = Arc::clone(&barrier);
        reads.spawn(async move {
            barrier.wait().await;
            repository
                .read_views
                .current(
                    &repository,
                    runtime,
                    RepositoryOptions::default(),
                    &CancellationToken::new(),
                )
                .await
                .unwrap()
        });
    }
    let first = reads.join_next().await.unwrap().unwrap();
    while let Some(result) = reads.join_next().await {
        assert!(Arc::ptr_eq(&first, &result.unwrap()));
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn capsule_repository_read_view_does_not_create_v1_metadata() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "capsule-read-view".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let repository =
        Repository::new(repository_config("capsule-read-view"), store.clone()).unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());

    repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            RepositoryOptions::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

    assert!(matches!(
        store.head(&layout.manifest_path()).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unchanged_capsule_views_reuse_payloads_and_observe_external_writes() {
    #[derive(Default)]
    struct RangeReads {
        count: AtomicUsize,
        pause: StdMutex<Option<Box<dyn FnOnce() + Send>>>,
    }
    impl crab_storage::StorageObserver for RangeReads {
        fn started(&self, operation: crab_storage::StorageOperation) {
            if operation == crab_storage::StorageOperation::Range {
                self.count.fetch_add(1, Ordering::Relaxed);
                let pause = self.pause.lock().unwrap().take();
                if let Some(pause) = pause {
                    pause();
                }
            }
        }
        fn finished(&self, _: crab_storage::StorageObservation) {}
    }
    let reads = Arc::new(RangeReads::default());
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let config = repository_config("capsule-view-reuse");
    let writer = Repository::new(config.clone(), store.clone()).unwrap();
    let reader = Repository::new(config, store).unwrap();
    crab_write::capsule_protocol::initialize(&writer.layout, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let options = RepositoryOptions::default();
    let coordinator = crate::mutation::Coordinator::new(
        Arc::clone(&runtime),
        options,
        cancel.clone(),
        crate::metrics::Metrics::new().unwrap(),
    );
    let path = crab_remote_git::GitPath::new(b"file".to_vec()).unwrap();
    let publish = |bytes| {
        coordinator.apply(
            &writer,
            "refs/heads/main",
            &path,
            crate::mutation::Change::Put {
                bytes: bytes::Bytes::from_static(bytes),
                track_lfs: false,
                attributes: Box::default(),
                condition: crate::mutation::PutCondition::None,
            },
            "user",
            &cancel,
        )
    };
    for bytes in [b"first".as_slice(), b"second".as_slice()] {
        publish(bytes).await.unwrap();
        let current = reader
            .read_views
            .current(&reader, Arc::clone(&runtime), options, &cancel)
            .await
            .unwrap();
        reads.count.store(0, Ordering::Relaxed);
        let repeated = reader
            .read_views
            .current(&reader, Arc::clone(&runtime), options, &cancel)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&current, &repeated));
        assert_eq!(
            reads.count.load(Ordering::Relaxed),
            0,
            "unchanged views reread immutable capsule payloads"
        );
        let operation = current
            .remote()
            .operation(crab_remote_git::OperationKind::Repository, &cancel)
            .await
            .unwrap();
        let snapshot = current.snapshot("main", &operation).await.unwrap();
        let actual = snapshot.read_blob(&path, &operation).await.unwrap();
        operation.finish(Ok(())).await.unwrap();
        assert_eq!(actual.bytes, bytes);
    }

    let reader = Arc::new(reader);
    reader.read_views.invalidate().await;
    let (paused, entered) = tokio::sync::oneshot::channel();
    let release = Arc::new(std::sync::Barrier::new(2));
    let resumed = Arc::clone(&release);
    *reads.pause.lock().unwrap() = Some(Box::new(move || {
        paused.send(()).unwrap();
        resumed.wait();
    }));
    let earlier = {
        let reader = Arc::clone(&reader);
        let runtime = Arc::clone(&runtime);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            reader
                .read_views
                .current(&reader, runtime, options, &cancel)
                .await
        })
    };
    entered.await.unwrap();
    publish(b"third").await.unwrap();
    let (queued, waiting) = tokio::sync::oneshot::channel();
    let later = {
        let reader = Arc::clone(&reader);
        let runtime = Arc::clone(&runtime);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let future = reader
                .read_views
                .current(&reader, runtime, options, &cancel);
            tokio::pin!(future);
            assert!(futures_util::poll!(future.as_mut()).is_pending());
            queued.send(()).unwrap();
            future.await
        })
    };
    waiting.await.unwrap();
    release.wait();
    earlier.await.unwrap().unwrap();
    let current = later.await.unwrap().unwrap();
    let operation = current
        .remote()
        .operation(crab_remote_git::OperationKind::Repository, &cancel)
        .await
        .unwrap();
    let snapshot = current.snapshot("main", &operation).await.unwrap();
    let actual = snapshot.read_blob(&path, &operation).await.unwrap();
    operation.finish(Ok(())).await.unwrap();
    assert_eq!(actual.bytes, b"third".as_slice());
    cancel.cancel();
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test]
async fn corrupt_capsule_root_never_falls_back_to_v1() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "dual-read-view".to_owned());
    // Keep valid v1 metadata present to prove Capsule authority is mandatory.
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .unwrap();
    let manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
    crab_metadata::manifest_store::create_manifest(&store, &layout, &manifest)
        .await
        .unwrap();
    store
        .put_overwrite(
            &layout.capsule_root_path(),
            bytes::Bytes::from_static(b"corrupt v2 authority"),
        )
        .await
        .unwrap();
    let repository = Repository::new(repository_config("dual-read-view"), store).unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());

    let result = repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            RepositoryOptions::default(),
            &CancellationToken::new(),
        )
        .await;
    let Err(error) = result else {
        panic!("corrupt capsule authority unexpectedly opened through v1");
    };

    assert!(matches!(error, crate::Error::Metadata(_)), "{error:?}");
    runtime.shutdown().await;
}

#[tokio::test]
async fn missing_capsule_root_rejects_legacy_read_and_write_authority() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store.clone(), "legacy-authority".to_owned());
    // Keep valid v1 metadata present to prove Capsule authority is mandatory.
    crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout)
        .await
        .unwrap();
    let manifest = crab_metadata::manifests::Manifest::default_for_repo("refs/heads/main");
    crab_metadata::manifest_store::create_manifest(&store, &layout, &manifest)
        .await
        .unwrap();
    let repository = Repository::new(repository_config("legacy-authority"), store.clone()).unwrap();
    let original = store.get_with_etag(&layout.manifest_path()).await.unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let read = repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            RepositoryOptions::default(),
            &cancel,
        )
        .await;
    let coordinator = crate::mutation::Coordinator::new(
        Arc::clone(&runtime),
        RepositoryOptions::default(),
        cancel.clone(),
        crate::metrics::Metrics::new().unwrap(),
    );
    let write = coordinator
        .apply(
            &repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(b"refused".to_vec()).unwrap(),
            crate::mutation::Change::Put {
                bytes: bytes::Bytes::from_static(b"must not publish"),
                track_lfs: false,
                attributes: Box::default(),
                condition: crate::mutation::PutCondition::None,
            },
            "user",
            &cancel,
        )
        .await;
    cancel.cancel();
    coordinator.shutdown().await;
    runtime.shutdown().await;
    assert!(matches!(
        read,
        Err(crate::Error::Metadata(
            crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::NotFound { .. },
            }
        ))
    ));
    assert!(
        matches!(
            write,
            Err(crate::mutation::Error::Batch(ref error))
                if matches!(error.as_ref(), crate::mutation::Error::Metadata(
                    crab_metadata::error::MetadataError::Storage {
                        source: crab_storage::StorageError::NotFound { .. },
                    }
                ))
        ),
        "{write:?}"
    );
    assert_eq!(
        store.get_with_etag(&layout.manifest_path()).await.unwrap(),
        original
    );
    assert!(matches!(
        store.head(&layout.capsule_root_path()).await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
}
