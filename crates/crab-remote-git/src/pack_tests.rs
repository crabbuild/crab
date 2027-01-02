use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::PackInventory;
use crate::pack_space::{PackSpace, tests::Disk};
use crate::sideband::{SIDEBAND_BATCH, tests::packets};
use bytes::Bytes;
use crab_xet::hash::MerkleHash;
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use proptest::strategy::Strategy as _;

#[tokio::test]
async fn generated_pack_lease_drains_work_on_cancellation_and_lease_loss() {
    struct Lease {
        finished: Arc<AtomicUsize>,
        released_after_finish: Arc<AtomicUsize>,
        fail_renewal: bool,
    }
    impl GeneratedPackLease for Lease {
        fn renew(
            &mut self,
        ) -> futures_util::future::BoxFuture<'_, std::result::Result<(), GeneratedPackLeaseError>>
        {
            Box::pin(async {
                if self.fail_renewal {
                    Err(GeneratedPackLeaseError::new(io::Error::other(
                        "test lease lost",
                    )))
                } else {
                    Ok(())
                }
            })
        }

        fn release(
            self: Box<Self>,
        ) -> futures_util::future::BoxFuture<
            'static,
            std::result::Result<(), GeneratedPackLeaseError>,
        > {
            Box::pin(async move {
                self.released_after_finish
                    .store(self.finished.load(Ordering::SeqCst), Ordering::SeqCst);
                Ok(())
            })
        }
    }
    for (source_failure, fail_renewal) in [(false, false), (true, false), (false, true)] {
        let finished = Arc::new(AtomicUsize::new(0));
        let released_after_finish = Arc::new(AtomicUsize::new(0));
        let lease = Box::new(Lease {
            finished: Arc::clone(&finished),
            released_after_finish: Arc::clone(&released_after_finish),
            fail_renewal,
        });
        let cancellation = CancellationToken::new();
        let work = |cancellation: CancellationToken| async move {
            if fail_renewal {
                cancellation.cancelled().await;
            } else {
                cancellation.cancel();
            }
            tokio::task::yield_now().await;
            finished.store(1, Ordering::SeqCst);
            Err::<(), _>(if source_failure {
                Error::Corrupt {
                    stage: crate::CorruptionStage::PackEntry,
                }
            } else {
                Error::Cancelled
            })
        };
        let result = tokio::time::timeout(
            GENERATED_PACK_LEASE_RENEWAL + Duration::from_secs(5),
            run_with_generated_pack_lease(lease, &cancellation, work, std::convert::identity),
        )
        .await
        .expect("lease cancellation drains its work");
        assert!(!cancellation.is_cancelled());
        assert_eq!(released_after_finish.load(Ordering::SeqCst), 1);
        assert!(matches!(
            (source_failure, fail_renewal, result),
            (true, false, Err(Error::Corrupt { .. }))
                | (false, false, Err(Error::Cancelled))
                | (false, true, Err(Error::GeneratedPackLease { .. }))
        ));
    }
}

/// Local disk space for a writer that nothing else competes with.
fn unlimited() -> ResponseSpace {
    ResponseSpace::new(None)
}

fn captured_identity(placement: u64, state: &str) -> crate::RepositoryIdentity {
    crate::RepositoryIdentity::new("memory", "org/repo", placement)
        .expect("repository identity")
        .captured(state)
}

#[test]
fn generated_pack_key_binds_repository_placement_and_captured_state() {
    let objects = [ObjectId::from([1; 20])];
    let key = |placement, state| {
        let identity = captured_identity(placement, state);
        generated_pack_cache_key(&identity, [2; 32], &objects, false)
    };

    let base = key(1, "state-a");
    assert_ne!(base, key(2, "state-a"));
    assert_ne!(base, key(1, "state-b"));
}

#[test]
fn preplanned_pack_key_binds_request_authorization_and_captured_state() {
    let key = |placement, state, authorization, request| {
        let identity = captured_identity(placement, state);
        generated_pack_request_cache_key(&identity, authorization, request)
    };

    let base = key(1, "state-a", [2; 32], [3; 32]);
    assert_ne!(base, key(2, "state-a", [2; 32], [3; 32]));
    assert_ne!(base, key(1, "state-b", [2; 32], [3; 32]));
    assert_ne!(base, key(1, "state-a", [4; 32], [3; 32]));
    assert_ne!(base, key(1, "state-a", [2; 32], [5; 32]));
}

#[test]
fn generated_pack_cache_key_separates_descriptor_versions() {
    let identity =
        crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
    let objects = [ObjectId::from([1; 20])];
    let current = generated_pack_cache_key(&identity, [2; 32], &objects, false);

    let selection_digest = selected_object_digest(&objects);
    let mut previous_hash = blake3::Hasher::new();
    previous_hash.update(b"crab.generated-pack.request\0");
    previous_hash.update(&GENERATED_PACK_CACHE_VERSION.to_be_bytes());
    identity.hash_cache_identity(&mut previous_hash);
    previous_hash.update(&[2; 32]);
    previous_hash.update(&[3; 32]);
    previous_hash.update(&[0]);
    previous_hash.update(&selection_digest);
    let previous = GeneratedPackCacheKey {
        digest: *previous_hash.finalize().as_bytes(),
        selection_digest,
    };

    assert_ne!(current, previous);
}

#[test]
fn generated_pack_wait_delays_are_jittered_and_bounded() {
    for (attempt, ceiling) in [
        100_u64, 200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000, 30_000,
    ]
    .into_iter()
    .enumerate()
    {
        let ceiling = Duration::from_millis(ceiling);
        for seed in [0, 1, 0xfeed_beef] {
            let delay = generated_pack_cache_poll(attempt, seed);
            assert!(delay >= ceiling / 2);
            assert!(delay <= ceiling);
        }
    }

    for seed in [0, 1, 0xfeed_beef] {
        let retry_after = Duration::from_secs(5 * 60);
        let takeover = generated_pack_takeover_delay(retry_after, seed);
        assert!(takeover >= GENERATED_PACK_LEASE_PROBE_MAX);
        assert!(takeover <= GENERATED_PACK_LEASE_PROBE_MAX * 5 / 4);

        let retry = generated_pack_retry_delay(seed, 7);
        assert!(retry >= GENERATED_PACK_CACHE_POLL_MAX);
        assert!(retry <= GENERATED_PACK_CACHE_POLL_MAX * 2);
    }
}

#[test]
fn generated_pack_selection_digest_is_order_independent() {
    let identity =
        crate::RepositoryIdentity::new("memory", "org/repo", 1).expect("repository identity");
    let first = ObjectId::from([1; 20]);
    let second = ObjectId::from([2; 20]);
    let key = |objects: &[ObjectId]| generated_pack_cache_key(&identity, [2; 32], objects, false);

    assert_eq!(key(&[first, second]), key(&[second, first]));
}

#[test]
fn complete_inventory_requires_matching_fully_visible_catalog() {
    let catalog = crab_metadata::git_object_locator::GitObjectCatalogIdentity {
        generation: 7,
        pack_index_hash: MerkleHash::from([1; 32]),
        object_count: 100_000,
        catalog_digest: MerkleHash::from([2; 32]),
    };
    assert!(
        RemoteGitRepository::complete_catalog_is_visible(
            Some(catalog),
            "validation",
            catalog,
            "validation",
            catalog.object_count,
            catalog.object_count,
        )
        .expect("matching complete catalog")
    );
    assert!(
        !RemoteGitRepository::complete_catalog_is_visible(
            Some(catalog),
            "validation",
            catalog,
            "validation",
            catalog.object_count - 1,
            catalog.object_count,
        )
        .expect("partial visibility")
    );

    let mismatched = crab_metadata::git_object_locator::GitObjectCatalogIdentity {
        generation: catalog.generation + 1,
        ..catalog
    };
    assert!(matches!(
        RemoteGitRepository::complete_catalog_is_visible(
            Some(catalog),
            "validation",
            mismatched,
            "validation",
            mismatched.object_count,
            mismatched.object_count,
        ),
        Err(Error::RepositoryState {
            reason: crate::RepositoryStateError::VisibilityProofMismatch,
        })
    ));
    assert!(matches!(
        RemoteGitRepository::complete_catalog_is_visible(
            Some(catalog),
            "validation",
            catalog,
            "other-validation",
            catalog.object_count,
            catalog.object_count,
        ),
        Err(Error::RepositoryState {
            reason: crate::RepositoryStateError::VisibilityProofMismatch,
        })
    ));
    assert!(matches!(
        RemoteGitRepository::complete_catalog_is_visible(
            Some(catalog),
            "validation",
            catalog,
            "validation",
            catalog.object_count,
            catalog.object_count - 1,
        ),
        Err(Error::LimitExceeded {
            limit: "upload-pack planned objects",
            actual,
            maximum,
        }) if actual == catalog.object_count && maximum == catalog.object_count - 1
    ));
}

#[test]
fn concurrent_inventory_errors_retain_the_failure_that_cancelled_its_sibling() {
    let pack_error = Error::InternalInvariant {
        invariant: "pack failure",
    };
    let catalog_error = Error::InternalInvariant {
        invariant: "catalog failure",
    };

    assert!(matches!(
        merge_inventory_parts::<(), ()>(Err(Error::Cancelled), Err(catalog_error)),
        Err(Error::InternalInvariant {
            invariant: "catalog failure",
        })
    ));
    assert!(matches!(
        merge_inventory_parts::<(), ()>(Err(pack_error), Err(Error::Cancelled)),
        Err(Error::InternalInvariant {
            invariant: "pack failure",
        })
    ));
    for wrapped in [
        Error::Storage(crab_storage::StorageError::Cancelled),
        Error::Metadata(crab_metadata::error::MetadataError::Storage {
            source: crab_storage::StorageError::Cancelled,
        }),
    ] {
        assert!(matches!(
            merge_inventory_parts::<(), ()>(
                Err(wrapped),
                Err(Error::Corrupt {
                    stage: crate::CorruptionStage::PackIndex
                }),
            ),
            Err(Error::Corrupt {
                stage: crate::CorruptionStage::PackIndex
            })
        ));
    }
}

fn index_pack(pack_path: &Path, index_path: &Path) {
    let output = std::process::Command::new("git")
        .args(["index-pack", "--strict", "-o"])
        .arg(index_path)
        .arg(pack_path)
        .current_dir(index_path.parent().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One pack, and where its entries are.
pub(crate) struct SourcePack {
    pub(crate) bytes: Vec<u8>,
    pub(crate) inventory: GitPackInventoryEntry,
    locators: HashMap<[u8; 20], GitObjectLocator>,
}

impl SourcePack {
    pub(crate) fn new(entries: Vec<crate::reader::RemoteGitPackedEntry>) -> Self {
        let mut bytes = b"PACK\0\0\0\x02".to_vec();
        bytes.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        let mut locations = Vec::new();
        for entry in entries {
            locations.push((
                entry.oid,
                crab_metadata::git_object_locator::GitObjectLocation {
                    pack_offset: bytes.len() as u64,
                    entry_len: entry.bytes.len() as u64,
                    crc32: gix_features::hash::crc32(&entry.bytes),
                },
            ));
            bytes.extend_from_slice(&entry.bytes);
        }
        bytes.extend_from_slice(&Sha1::digest(&bytes));
        let pack_id = MerkleHash::from_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap();
        let inventory = GitPackInventoryEntry {
            pack_id,
            pack_size: bytes.len() as u64,
            object_count: locations.len() as u64,
        };
        let locators = locations.into_iter().zip(0..);
        let locators = locators.map(|((oid, location), ordinal)| {
            let locator = GitObjectLocator {
                ordinal,
                pack_id,
                location,
                metadata: Default::default(),
            };
            (oid.as_bytes().try_into().unwrap(), locator)
        });
        Self {
            bytes,
            inventory,
            locators: locators.collect(),
        }
    }

    /// The index that Git makes for this pack, and its reverse index.
    fn indexes(&self) -> [Bytes; 2] {
        let workspace = tempfile::tempdir().unwrap();
        let [pack, index, reverse] =
            ["pack", "idx", "rev"].map(|kind| workspace.path().join("source").with_extension(kind));
        std::fs::write(&pack, &self.bytes).unwrap();
        index_pack(&pack, &index);
        crab_git::pack_locator::write_pack_reverse_index(&index, &reverse).unwrap();
        [index, reverse].map(|path| std::fs::read(path).unwrap().into())
    }

    /// A repository that has only this pack.
    pub(crate) fn repository(
        &self,
        store: crab_storage::Store,
        sources: HashMap<MerkleHash, crate::reader::RemoteGitPackSource>,
        runtime: Arc<crate::RemoteGitRuntime>,
        limits: crate::OperationLimits,
    ) -> RemoteGitRepository {
        let identity = crate::RepositoryIdentity::new("memory", "repository", 1).unwrap();
        let lookup = crate::reader::SnapshotLookupSources::default()
            .with_inline_locators(self.locators.clone());
        let reader = crate::reader::RemoteGitReader::new(
            store.clone(),
            "repository",
            PackInventory::of([self.inventory], sources),
            lookup,
            crate::reader::ReaderLimits::default(),
            runtime.clone(),
            identity.clone(),
            1,
        )
        .unwrap();
        RemoteGitRepository {
            generated_pack_lease_provider: None,
            state: Arc::new(crate::state::RepositoryState {
                pointer_catalog: None,
                pointer_intent_unavailable: false,
                layout: crab_storage::StoreLayout::new(store.clone(), "repository".to_owned()),
                store,
                runtime,
                pack_space: None,
                identity,
                options: crate::RepositoryOptions::new(crate::ObjectLimits::default(), limits)
                    .unwrap(),
                generation: 1,
                manifest: Default::default(),
                manifest_etag: "etag".to_owned(),
                catalog_identity: None,
                lookup_catalog_identity: None,
                inventory: PackInventory::of([self.inventory], HashMap::new()),
                refs: crate::RepositoryRefs::default(),
                reader: Some(Arc::new(reader)),
                commit_graph: None,
                path_state_hash: None,
                path_state: tokio::sync::OnceCell::new(),
                shallow_closure: None,
            }),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_response_holds_the_disk_space_that_git_fills() {
    const BLOCK: usize = 64 * 1024;
    const COPIES: usize = 64;
    // The wanted blob repeats its base, which the response has to do without.
    let mut base = vec![0; BLOCK];
    blake3::Hasher::new().finalize_xof().fill(&mut base);
    let wanted = base.repeat(COPIES);
    let (base_id, wanted_id) = (blob_oid(&base), blob_oid(&wanted));
    // Both sizes, then copies of 64 KiB from the start of the base.
    let mut delta = vec![0x80, 0x80, 0x04, 0x80, 0x80, 0x80, 0x02];
    delta.extend([0x80; COPIES]);
    let pack = SourcePack::new(vec![
        valid_packed_entry(base_id, Header::Blob, &base, None),
        valid_packed_entry(
            wanted_id,
            Header::RefDelta { base_id },
            &delta,
            Some(base_id),
        ),
    ]);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let id = pack.inventory.pack_id;
    let [index, reverse] = pack.indexes();
    for (path, bytes) in [
        (layout.pack_path(&id), pack.bytes.clone().into()),
        (layout.pack_index_path(&id), index),
        (layout.pack_reverse_index_path(&id), reverse),
    ] {
        store.put(&path, bytes).await.unwrap();
    }
    let fetch = crab_git::repack::NativeFetch {
        wants: vec![wanted_id],
        ..Default::default()
    };
    let generate = async |disk: &Arc<Disk>| {
        let runtime = Arc::new(crate::RemoteGitRuntime::default());
        let limits = crate::OperationLimits::default();
        let repository = pack
            .repository(store.clone(), HashMap::new(), runtime.clone(), limits)
            .with_pack_space(Arc::clone(disk) as Arc<dyn PackSpace>);
        let cancel = CancellationToken::new();
        let generated = repository.generate_native_fetch_pack(&fetch, &cancel).await;
        runtime.shutdown().await;
        generated
    };

    let size = wanted.len() as u64;
    let disk = Disk::new(2 * size);
    let generated = generate(&disk).await.unwrap();
    assert!(generated.size() > size);
    assert_eq!(disk.used(), generated.size());
    // The first response leaves room for the sources of another, but not for all of it.
    let busy = generate(&disk).await;
    assert!(matches!(busy, Err(Error::ResponseSpaceBusy)));
    assert_eq!(disk.used(), generated.size());
    drop(generated);

    let small = Disk::new(size / 2);
    let refused = generate(&small).await;
    assert!(matches!(refused, Err(Error::LimitExceeded { .. })));
    for disk in [disk, small] {
        assert_eq!(disk.used(), 0);
        assert_eq!(std::fs::read_dir(disk.directory()).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn a_native_build_ends_with_its_caller() {
    let sources = Arc::new(SourcePacks {
        packs: Vec::new(),
        directory: tempfile::tempdir().unwrap(),
        download_ms: 0,
        bytes: 0,
        cancellation: CancellationToken::new(),
        space: unlimited(),
    });
    let (ended, end) = tokio::sync::oneshot::channel();
    let mut building = Box::pin(sources.build(move |_, workplace| {
        while (workplace.admit)(0) {
            std::thread::sleep(Duration::from_millis(1));
        }
        ended.send(()).unwrap();
        Ok(())
    }));
    assert!(futures_util::poll!(&mut building).is_pending());
    drop(building);
    end.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn packs_that_are_generated_together_wait_for_their_share_of_memory() {
    const BLOB: u16 = 48 * 1024;
    let mut random = blake3::Hasher::new().finalize_xof();
    let mut blob = || {
        let mut data = vec![0; usize::from(BLOB)];
        random.fill(&mut data);
        (blob_oid(&data), data)
    };
    // Each selection fills one part, and has a delta whose base stays outside of it.
    let mut entries = Vec::new();
    let mut selections = Vec::new();
    for _ in 0..16 {
        let (base, mut data) = blob();
        entries.push(valid_packed_entry(base, Header::Blob, &data, None));
        data[0] ^= 1;
        let target = blob_oid(&data);
        let delta = crate::reader::deep_delta_tests::first_byte_delta(BLOB, data[0]);
        let header = Header::RefDelta { base_id: base };
        entries.push(valid_packed_entry(target, header, &delta, Some(base)));
        let mut selection = vec![target];
        for _ in 0..10 {
            let (oid, data) = blob();
            entries.push(valid_packed_entry(oid, Header::Blob, &data, None));
            selection.push(oid);
        }
        selections.push(selection);
    }
    let pack = SourcePack::new(entries);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let path = layout.pack_path(&pack.inventory.pack_id);
    store.put(&path, pack.bytes.clone().into()).await.unwrap();
    // The selections are twice as large as the memory.
    let runtime = Arc::new(crate::RemoteGitRuntime::with_memory(4 << 20));
    let limits = crate::OperationLimits::default();
    let repository = pack.repository(store, HashMap::new(), runtime.clone(), limits);

    let generate = async |selection: Vec<ObjectId>| {
        let cancellation = CancellationToken::new();
        let operation = repository.operation(OperationKind::UploadPack, &cancellation);
        let operation = operation.await.unwrap();
        let selected = selection.iter().copied().collect::<HashSet<_>>();
        let bases = ThinBases::default();
        let cancel = &cancellation;
        let pack = copy_packed_entries(&operation, &selection, &selected, bases, &[], None, cancel);
        let pack = pack.await;
        operation.finish(pack).await
    };
    let packs = futures_util::future::join_all(selections.into_iter().map(generate)).await;
    runtime.shutdown().await;
    for pack in packs {
        assert_strict_pack(&pack.unwrap());
    }
}

/// The smallest number of versions of a blob that a response relates, with the newest one
/// first. One is stored as a delta of another object, which the pack holds too.
fn related_versions() -> (SourcePack, Vec<ObjectId>, Vec<VersionPair>, ObjectId) {
    const VERSIONS: usize = 100;
    let mut content = vec![0; 4096];
    blake3::Hasher::new().finalize_xof().fill(&mut content);
    let versions = (0..=VERSIONS).map(|version| {
        content[32 * version] ^= 1;
        content.clone()
    });
    let versions = versions.collect::<Vec<_>>();
    let oids = versions.iter().map(|data| blob_oid(data));
    let mut oids = oids.collect::<Vec<_>>();
    let entries = oids.iter().zip(&versions);
    let entries = entries.map(|(oid, data)| valid_packed_entry(*oid, Header::Blob, data, None));
    let mut entries = entries.collect::<Vec<_>>();
    let base_id = oids.pop().unwrap();
    let (at, base) = (VERSIONS / 2, &versions[VERSIONS]);
    let delta = crab_git::delta::encode(base, &versions[at]).unwrap();
    let header = Header::RefDelta { base_id };
    entries[at] = valid_packed_entry(oids[at], header, &delta, Some(base_id));
    let pairs = oids.windows(2).map(|pair| VersionPair {
        newer: pair[0],
        older: pair[1],
    });
    let pairs = pairs.collect();
    (SourcePack::new(entries), oids, pairs, base_id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_response_sends_versions_as_deltas_of_newer_ones() {
    let (pack, oids, pairs, _) = related_versions();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let path = layout.pack_path(&pack.inventory.pack_id);
    store.put(&path, pack.bytes.clone().into()).await.unwrap();
    let runtime = Arc::new(crate::RemoteGitRuntime::default());
    let limits = crate::OperationLimits::default();
    let repository = pack.repository(store, HashMap::new(), runtime.clone(), limits);
    let generate = async |oids: &[ObjectId], versions: &[VersionPair]| {
        let cancellation = CancellationToken::new();
        let operation = repository.operation(OperationKind::UploadPack, &cancellation);
        let operation = operation.await.unwrap();
        let selected = oids.iter().copied().collect::<HashSet<_>>();
        let bases = ThinBases::default();
        let cancel = &cancellation;
        let pack = copy_packed_entries(&operation, oids, &selected, bases, versions, None, cancel);
        let pack = pack.await;
        let usage = operation.budget_usage().await;
        let pack = operation.finish(pack).await.unwrap();
        (pack, usage.amount(BudgetDimension::InflatedBytes))
    };

    let (stored, _) = generate(&oids, &[]).await;
    let (related, expanded) = generate(&oids, &pairs).await;
    assert_strict_pack(&related);
    assert!(10 * related.size() < stored.size());
    assert!(expanded > 0);
    // The next client finds the deltas done.
    let (again, expanded) = generate(&oids, &pairs).await;
    assert_eq!((again.checksum(), expanded), (related.checksum(), 0));
    // Git unpacks fewer objects without an index, so they go out as they are stored.
    let fewer = &oids[1..];
    let (stored, _) = generate(fewer, &[]).await;
    let (unrelated, _) = generate(fewer, &pairs).await;
    assert_eq!(unrelated.checksum(), stored.checksum());
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_goes_out_as_it_is_stored_if_its_versions_are_unreadable() {
    let (pack, oids, pairs, base) = related_versions();
    // Only the client can still read what one of the versions builds on.
    let mut stored = pack.bytes.clone();
    stored[pack.locators[base.as_bytes()].location.pack_offset as usize + 100] ^= 1;
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let path = layout.pack_path(&pack.inventory.pack_id);
    store.put(&path, stored.into()).await.unwrap();
    let runtime = Arc::new(crate::RemoteGitRuntime::default());
    let limits = crate::OperationLimits::default();
    let repository = pack.repository(store, HashMap::new(), runtime.clone(), limits);
    let selected = oids.iter().copied().collect::<HashSet<_>>();
    let generate = async |versions: &[VersionPair]| {
        let cancel = CancellationToken::new();
        let operation = repository.operation(OperationKind::UploadPack, &cancel);
        let operation = operation.await.unwrap();
        let bases = ThinBases {
            held: HashSet::from([base]),
            completed: None,
        };
        let pack =
            copy_packed_entries(&operation, &oids, &selected, bases, versions, None, &cancel);
        let pack = pack.await;
        operation.finish(pack).await.unwrap().checksum()
    };
    assert_eq!(generate(&pairs).await, generate(&[]).await);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_selection_copies_its_entries_and_reads_each_of_them_once() {
    use crate::reader::RemoteGitPackSource;

    let base_oid = blob_oid(b"hello world");
    let target_oid = blob_oid(b"hello world!");
    let mut entries = vec![valid_packed_entry(
        target_oid,
        Header::RefDelta { base_id: base_oid },
        &[0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'],
        Some(base_oid),
    )];
    // The caller's order scatters each part across the pack. The delta comes
    // first in the pack, and its base only in the last part.
    for number in 0..2 * GENERATION_PART_OBJECTS + 1 {
        let data = format!("selected blob {number}");
        entries.push(valid_packed_entry(
            blob_oid(data.as_bytes()),
            Header::Blob,
            data.as_bytes(),
            None,
        ));
    }
    let excluded = entries.last().unwrap().oid;
    entries.push(valid_packed_entry(
        base_oid,
        Header::Blob,
        b"hello world",
        None,
    ));
    let pack = SourcePack::new(entries);
    let SourcePack {
        bytes: source,
        inventory,
        locators,
    } = &pack;
    let GitPackInventoryEntry {
        pack_id, pack_size, ..
    } = *inventory;
    let mut selected = locators
        .keys()
        .copied()
        .map(ObjectId::from)
        .filter(|oid| *oid != excluded)
        .collect::<Vec<_>>();
    selected.sort_unstable();
    let selection = selected.iter().copied().collect::<HashSet<_>>();
    let excluded = locators[excluded.as_bytes()].location.entry_len;
    let workspace = tempfile::tempdir().unwrap();
    let [index, reverse] = pack.indexes();

    for embedded in [false, true] {
        let runtime = Arc::new(crate::RemoteGitRuntime::default());
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
        let mut sources = HashMap::new();
        if embedded {
            let path = object_store::path::Path::from("repository/embedded");
            let mut bytes = vec![0; 17];
            bytes.extend_from_slice(source);
            store.put(&path, Bytes::from(bytes)).await.unwrap();
            sources = HashMap::from([(
                pack_id,
                RemoteGitPackSource::embedded(
                    path,
                    17,
                    pack_size,
                    index.clone(),
                    reverse.clone(),
                    None,
                )
                .unwrap(),
            )]);
        } else {
            store
                .put(&layout.pack_path(&pack_id), Bytes::copy_from_slice(source))
                .await
                .unwrap();
        }
        let limits = crate::OperationLimits {
            max_logical_objects: selected.len() as u64,
            max_fetched_bytes: pack_size,
            ..crate::OperationLimits::default()
        };
        let repository = pack.repository(store, sources, runtime.clone(), limits);
        let cancellation = CancellationToken::new();
        let operation = repository
            .operation(OperationKind::UploadPack, &cancellation)
            .await
            .unwrap();
        let bases = ThinBases::default();
        let follow: PackFollower<'_> = Box::new(|_| panic!("a small pack goes out complete"));
        let result = copy_packed_entries(
            &operation,
            &selected,
            &selection,
            bases,
            &[],
            Some(follow),
            &cancellation,
        );
        let result = result.await;
        let usage = operation.budget_usage().await;
        let result = operation.finish(result).await;
        runtime.shutdown().await;
        let generated = result.unwrap();
        assert_eq!(usage.amount(BudgetDimension::FetchedBytes), pack_size - 32);
        assert_eq!(generated.size(), pack_size - excluded);
        let output_path = workspace.path().join("selected.pack");
        let output_index = workspace.path().join("selected.idx");
        std::fs::copy(generated.path(), &output_path).unwrap();
        index_pack(&output_path, &output_index);
        let index = gix_pack::index::File::at(&output_index, gix_hash::Kind::Sha1).unwrap();
        assert_eq!(
            index.iter().map(|entry| entry.oid).collect::<Vec<_>>(),
            selected
        );
    }
}

/// Write all objects of a stored pack but its last one, which the client has.
async fn thin_response(entries: Vec<crate::reader::RemoteGitPackedEntry>) -> GeneratedPack {
    let mut oids = entries.iter().map(|entry| entry.oid).collect::<Vec<_>>();
    let held = HashSet::from([oids.pop().unwrap()]);
    let source = SourcePack::new(entries);
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let path = layout.pack_path(&source.inventory.pack_id);
    store.put(&path, source.bytes.clone().into()).await.unwrap();
    let runtime = Arc::new(crate::RemoteGitRuntime::default());
    let limits = crate::OperationLimits::default();
    let repository = source.repository(store, HashMap::new(), runtime.clone(), limits);

    let cancel = CancellationToken::new();
    let operation = repository.operation(OperationKind::UploadPack, &cancel);
    let operation = operation.await.unwrap();
    let selected = oids.iter().copied().collect::<HashSet<_>>();
    let bases = ThinBases {
        held,
        completed: None,
    };
    let pack = copy_packed_entries(&operation, &oids, &selected, bases, &[], None, &cancel);
    let pack = pack.await;
    let pack = operation.finish(pack).await.unwrap();
    runtime.shutdown().await;
    pack
}

/// What the entries of a response are, in their order.
fn headers(pack: &GeneratedPack) -> Vec<Header> {
    let bytes = std::fs::read(pack.path()).unwrap();
    let mut rest = &bytes[12..bytes.len() - 20];
    let mut headers = Vec::new();
    while !rest.is_empty() {
        let entry = gix_pack::data::Entry::from_bytes(rest, 0, 20).unwrap();
        let mut data = flate2::bufread::ZlibDecoder::new(&rest[entry.header_size()..]);
        io::copy(&mut data, &mut io::sink()).unwrap();
        rest = data.into_inner();
        headers.push(entry.header);
    }
    headers
}

/// Three versions of a blob. Each one before the last is stored as a delta of the next.
fn stored_versions() -> [crate::reader::RemoteGitPackedEntry; 3] {
    let version = |number: usize| {
        let mut data = vec![b'.'; 4096];
        data[100 * number] = b'!';
        data
    };
    [0, 1, 2].map(|number| {
        let (data, base) = (version(number), version(number + 1));
        if number == 2 {
            return valid_packed_entry(blob_oid(&data), Header::Blob, &data, None);
        }
        let base_id = blob_oid(&base);
        let delta = crab_git::delta::encode(&base, &data).unwrap();
        let header = Header::RefDelta { base_id };
        valid_packed_entry(blob_oid(&data), header, &delta, Some(base_id))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delta_follows_a_base_that_builds_on_an_object_of_the_client() {
    let stored = stored_versions();
    let expected = [stored[1].header, stored[0].header];
    let pack = thin_response(stored.into()).await;
    // Git before 2.50 refuses the stored order if the client has the second version too.
    assert_eq!(headers(&pack), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_base_goes_out_whole_if_a_part_with_a_delta_of_it_is_written() {
    let [newest, middle, oldest] = stored_versions();
    let mut random = blake3::Hasher::new().finalize_xof();
    let [one, other] = [(); 2].map(|()| {
        let mut data = vec![0; STREAMED_PART_BYTES as usize / 2 + 1];
        random.fill(&mut data);
        let level = Compression::none();
        packed_entry_of(blob_oid(&data), Header::Blob, &data, None, level)
    });
    let expected = [newest.header, Header::Blob, Header::Blob, Header::Blob];
    // Only one of the large blobs fits in a part.
    let pack = thin_response(vec![newest, one, other, middle, oldest]).await;
    assert_eq!(headers(&pack), expected);
    // The client needs nothing of its own for this response.
    assert_strict_pack(&pack);
}

/// Two blobs that are too large for one part, and a small one.
fn large_pack() -> (SourcePack, [ObjectId; 3]) {
    let mut random = blake3::Hasher::new().finalize_xof();
    let half = STREAMED_PART_BYTES as usize / 2;
    let blobs = [half + 1, half + 1, 1].map(|size| {
        let mut data = vec![0; size];
        random.fill(&mut data);
        data
    });
    let oids = blobs.each_ref().map(|data| blob_oid(data));
    // Random data stays as large as it is, so do not try to compress it.
    let entries = oids.iter().zip(&blobs).map(|(oid, data)| {
        let level = Compression::none();
        packed_entry_of(*oid, Header::Blob, data, None, level)
    });
    (SourcePack::new(entries.collect()), oids)
}

/// A response whose client read along.
struct Streamed {
    result: Result<GeneratedPack>,
    wire: Vec<u8>,
    /// Disk space that the response held when the client got its first bytes.
    space: u64,
}

/// Send `oids` while their pack is generated from `stored` bytes of `source`.
///
/// The origin answers one request after the other, and each one after 12 seconds.
async fn stream_pack(source: &SourcePack, stored: Vec<u8>, oids: &[ObjectId]) -> Streamed {
    let config = ThrottleConfig {
        wait_get_per_call: Duration::from_secs(12),
        ..ThrottleConfig::default()
    };
    let origin = ThrottledStore::new(object_store::memory::InMemory::new(), config);
    let store = crab_storage::Store::new(Arc::new(origin));
    let layout = crab_storage::StoreLayout::new(store.clone(), "repository".to_owned());
    let id = source.inventory.pack_id;
    let [index, reverse] = source.indexes();
    for (path, bytes) in [
        (layout.pack_path(&id), stored.into()),
        (layout.pack_index_path(&id), index),
        (layout.pack_reverse_index_path(&id), reverse),
    ] {
        store.put(&path, bytes).await.unwrap();
    }
    let options = crate::RuntimeOptions {
        max_origin_concurrency: 1,
        ..crate::RuntimeOptions::default()
    };
    let runtime = crate::RemoteGitRuntime::new(options, Arc::new(crate::NoopMetrics));
    let runtime = Arc::new(runtime.unwrap());
    let disk = Disk::new(u64::MAX);
    let repository = source
        .repository(store, HashMap::new(), runtime.clone(), Default::default())
        .with_pack_space(Arc::clone(&disk) as Arc<dyn PackSpace>);

    let cancel = CancellationToken::new();
    let (started, growing) = tokio::sync::oneshot::channel();
    let follow: PackFollower<'_> = Box::new(|pack| {
        assert!(started.send((pack, disk.used())).is_ok());
    });
    let generate = repository.generate_pack_with_bases(oids, &[], None, &[], Some(follow), &cancel);
    let send = async {
        let (pack, space) = growing.await.unwrap();
        let mut wire = Vec::new();
        let sent = pack.write_sideband(&mut wire, Duration::from_secs(5), &cancel);
        sent.await.unwrap();
        (wire, space)
    };
    let (result, (wire, space)) = tokio::join!(generate, send);
    runtime.shutdown().await;
    Streamed {
        result,
        wire,
        space,
    }
}

#[tokio::test(start_paused = true)]
async fn a_large_pack_goes_out_while_its_rest_is_read() {
    let (source, oids) = large_pack();
    let streamed = stream_pack(&source, source.bytes.clone(), &oids[..2]).await;
    let pack = streamed.result.unwrap();
    let packets = packets(&streamed.wire);
    let before = packets.iter().take_while(|packet| !packet.is_empty());
    let before = before.map(|packet| packet.len() as u64).sum::<u64>();
    let second = source.locators[oids[1].as_bytes()].location.pack_offset;
    let empty = packets.iter().filter(|packet| packet.is_empty()).count();
    assert_eq!((before, empty), (second, 2));
    assert!(packets.concat() == std::fs::read(pack.path()).unwrap());
    assert_strict_pack(&pack);
    // Two responses that each wait for the space of their rest would never end.
    assert!(streamed.space >= pack.size());
}

#[tokio::test(start_paused = true)]
async fn a_large_pack_that_fails_ends_with_what_was_right() {
    let (source, oids) = large_pack();
    let second = source.locators[oids[1].as_bytes()].location.pack_offset as usize;
    let mut stored = source.bytes.clone();
    stored[second + 100] ^= 1;
    let streamed = stream_pack(&source, stored, &oids[..2]).await;
    let error = streamed.result.map(|_| ()).unwrap_err();
    assert!(matches!(error, Error::PackedEntryCrcMismatch { .. }));
    // Both packs begin with the same entry, but have a different number of objects.
    let sent = packets(&streamed.wire).concat();
    assert!(sent[12..] == source.bytes[12..second]);
}

#[tokio::test(start_paused = true)]
async fn a_large_stored_pack_goes_out_while_it_is_downloaded() {
    let (source, oids) = large_pack();
    let streamed = stream_pack(&source, source.bytes.clone(), &oids).await;
    streamed.result.unwrap();
    let packets = packets(&streamed.wire);
    // The client reads along from the start of the download.
    let empty = packets
        .iter()
        .take_while(|packet| packet.is_empty())
        .count();
    assert_eq!(empty, 2);
    assert!(packets.concat() == source.bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_download_failure_finishes_a_native_fetch_with_its_error() {
    #[derive(Default)]
    struct Metrics {
        errors: AtomicUsize,
        cancelled: AtomicUsize,
    }
    impl crate::RemoteGitMetrics for Metrics {
        fn record(&self, observation: crate::MetricObservation) {
            if observation.kind != crate::MetricKind::Operation {
                return;
            }
            match observation.outcome {
                Some(crate::MetricOutcome::Error) => {
                    self.errors.fetch_add(1, Ordering::SeqCst);
                }
                Some(crate::MetricOutcome::Cancelled) => {
                    self.cancelled.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    }
    let metrics = Arc::new(Metrics::default());
    let runtime = Arc::new(
        crate::RemoteGitRuntime::new(crate::RuntimeOptions::default(), metrics.clone()).unwrap(),
    );
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let identity = crate::RepositoryIdentity::new("memory", "repository", 1).unwrap();
    let inventory = (1..=2)
        .map(|index| {
            let pack_id = MerkleHash::from_hex(&format!("{index:064x}")).unwrap();
            (
                pack_id,
                GitPackInventoryEntry {
                    pack_id,
                    object_count: 1,
                    pack_size: 100,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let reader = crate::reader::RemoteGitReader::from_pinned(
        store.clone(),
        "repository",
        inventory.values().copied(),
        crate::reader::ReaderLimits::default(),
        runtime.clone(),
        identity.clone(),
        1,
    )
    .unwrap();
    let repository = RemoteGitRepository {
        generated_pack_lease_provider: None,
        state: Arc::new(crate::state::RepositoryState {
            pointer_catalog: None,
            pointer_intent_unavailable: false,
            layout: crab_storage::StoreLayout::new(store.clone(), "repository".to_owned()),
            store,
            runtime: runtime.clone(),
            pack_space: None,
            identity,
            options: crate::RepositoryOptions::new(
                crate::ObjectLimits::default(),
                crate::OperationLimits::default(),
            )
            .unwrap(),
            generation: 1,
            manifest: Default::default(),
            manifest_etag: "etag".to_owned(),
            catalog_identity: None,
            lookup_catalog_identity: None,
            inventory: Arc::new(PackInventory::from_entries(inventory)),
            refs: crate::RepositoryRefs::default(),
            reader: Some(Arc::new(reader)),
            commit_graph: None,
            path_state_hash: None,
            path_state: tokio::sync::OnceCell::new(),
            shallow_closure: None,
        }),
    };
    let fetch = crab_git::repack::NativeFetch {
        wants: vec![ObjectId::from([1; 20])],
        ..Default::default()
    };
    let cancellation = CancellationToken::new();
    let result = repository
        .generate_native_fetch_pack(&fetch, &cancellation)
        .await;
    runtime.shutdown().await;
    assert!(
        matches!(
            result,
            Err(Error::Storage(crab_storage::StorageError::NotFound { .. }))
        ),
        "{result:?}"
    );
    assert_eq!(metrics.errors.load(Ordering::SeqCst), 1);
    assert_eq!(metrics.cancelled.load(Ordering::SeqCst), 0);
    assert!(!cancellation.is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_source_downloads_drain_started_writers_before_returning() {
    for cancel_caller in [false, true] {
        let workspace = tempfile::tempdir().unwrap();
        let inventory = (1..=8)
            .map(|index| GitPackInventoryEntry {
                pack_id: MerkleHash::from_hex(&format!("{index:064x}")).unwrap(),
                object_count: index,
                pack_size: 1,
            })
            .collect();
        let parent = CancellationToken::new();
        let cancellation = parent.child_token();
        let started = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        let barrier = tokio::sync::Barrier::new(3);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            download_repack_sources_with(
                inventory,
                workspace.path().to_owned(),
                &cancellation,
                3,
                |pack, path| {
                    let cancellation = &cancellation;
                    let started = &started;
                    let completed = &completed;
                    let barrier = &barrier;
                    async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        barrier.wait().await;
                        if pack.object_count == 1 {
                            if cancel_caller {
                                cancellation.cancel();
                                return Err(Error::Cancelled);
                            }
                            return Err(Error::Corrupt {
                                stage: crate::CorruptionStage::PackIndex,
                            });
                        }
                        cancellation.cancelled().await;
                        // Completion includes pending destination work, not just
                        // cancellation acknowledgement or dropping the future.
                        tokio::fs::write(path, b"drained").await.map_err(io_error)?;
                        completed.fetch_add(1, Ordering::SeqCst);
                        Err(Error::Cancelled)
                    }
                },
            ),
        )
        .await
        .expect("source failure must cancel and drain siblings");
        assert_eq!(started.load(Ordering::SeqCst), 3);
        assert_eq!(completed.load(Ordering::SeqCst), 2);
        assert!(!parent.is_cancelled());
        if cancel_caller {
            assert!(matches!(result, Err(Error::Cancelled)));
        } else {
            assert!(matches!(
                result,
                Err(Error::Corrupt {
                    stage: crate::CorruptionStage::PackIndex
                })
            ));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_pack_downloads_are_bounded_and_restore_inventory_order() {
    let workspace = tempfile::tempdir().expect("source download workspace");
    let inventory = (0..8)
        .map(|index| GitPackInventoryEntry {
            pack_id: MerkleHash::from_hex(&format!("{:064x}", index + 1)).expect("pack identity"),
            object_count: index + 1,
            pack_size: 1,
        })
        .collect::<Vec<_>>();
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let cancellation = CancellationToken::new();
    let sources =
        download_repack_sources_with(inventory, workspace.path().to_owned(), &cancellation, 3, {
            let active = Arc::clone(&active);
            let maximum = Arc::clone(&maximum);
            move |pack, path| {
                let active = Arc::clone(&active);
                let maximum = Arc::clone(&maximum);
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    tokio::fs::write(&path, pack.pack_id.as_bytes())
                        .await
                        .map_err(io_error)?;
                    tokio::fs::write(path.with_extension("idx"), b"index")
                        .await
                        .map_err(io_error)?;
                    tokio::fs::write(path.with_extension("rev"), b"reverse")
                        .await
                        .map_err(io_error)?;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(None)
                }
            }
        })
        .await
        .expect("bounded source downloads");

    assert_eq!(maximum.load(Ordering::SeqCst), 3);
    assert_eq!(
        sources
            .iter()
            .map(|source| source.object_count)
            .collect::<Vec<_>>(),
        (1..=8).collect::<Vec<_>>()
    );
    assert!(sources.iter().all(|source| source.path.is_file()));
    assert!(sources.iter().all(|source| source.index_path.is_file()));
    assert!(
        sources
            .iter()
            .all(|source| source.reverse_index_path.is_file())
    );
}

fn packed_entry(oid: u8, base_oid: Option<u8>) -> crate::reader::RemoteGitPackedEntry {
    let oid = ObjectId::from([oid; 20]);
    let base_oid = base_oid.map(|base| ObjectId::from([base; 20]));
    crate::reader::RemoteGitPackedEntry {
        pack_id: MerkleHash::default(),
        base_locator: None,
        oid,
        pack_offset: 0,
        header: base_oid.map_or(Header::Blob, |base_id| Header::RefDelta { base_id }),
        decompressed_size: 1,
        header_size: 1,
        base_oid,
        bytes: Bytes::from_static(&[0, 0]),
        has_outside_base: false,
    }
}

proptest::proptest! {
    #[test]
    fn a_link_is_refused_only_if_it_closes_a_circle(
        links in proptest::collection::btree_map(0..12_u8, 0..12_u8, 0..12),
        order in proptest::strategy::Just((0..12_u8).collect::<Vec<_>>()).prop_shuffle(),
    ) {
        let mut chains = DeltaChains::default();
        let mut linked = HashMap::<u8, u8>::new();
        for oid in order {
            let Some(base) = links.get(&oid).copied() else {
                continue;
            };
            let chain = std::iter::successors(Some(base), |oid| linked.get(oid).copied());
            let closes_circle = { chain }.any(|below| below == oid);
            let is_linked = chains.link(ObjectId::from([oid; 20]), ObjectId::from([base; 20]));
            proptest::prop_assert_eq!(is_linked, !closes_circle);
            if is_linked {
                linked.insert(oid, base);
            }
        }
    }
}

#[test]
fn a_delta_stays_only_if_the_client_gets_or_has_its_base() {
    let entry = packed_entry(2, Some(1));
    let (none, base) = (HashSet::new(), HashSet::from([ObjectId::from([1; 20])]));
    let is_delta = |selected, thin_bases| {
        kept_base(&entry, selected, thin_bases, &mut DeltaChains::default()).is_some()
    };

    assert!(is_delta(&base, &none));
    assert!(is_delta(&none, &base));
    assert!(!is_delta(&none, &none));
}

#[test]
fn buffered_pack_slices_share_one_response_limit() {
    let entry = |data: &[u8]| valid_packed_entry(blob_oid(data), Header::Blob, data, None);
    let first = entry(b"first");
    let second = entry(b"second");
    let maximum = 12 + first.bytes.len() as u64 + second.bytes.len() as u64 + 20 - 1;
    let cancel = CancellationToken::new();
    let (writer, _) = PackWriter::new(2, maximum, unlimited())
        .unwrap()
        .write_entries(&[first], HashMap::new(), &cancel)
        .unwrap();
    assert!(matches!(
        writer.write_entries(&[second], HashMap::new(), &cancel),
        Err(Error::LimitExceeded { .. })
    ));
}

// Build even invalid responses independently of the production writer.
fn response_fixture(entries: &[(u8, &[u8])]) -> Vec<u8> {
    let mut bytes = b"PACK".to_vec();
    bytes.extend(2u32.to_be_bytes());
    bytes.extend((entries.len() as u32).to_be_bytes());
    for &(kind, data) in entries {
        assert!(data.len() < 16);
        bytes.push(kind << 4 | data.len() as u8);
        if kind == 7 {
            bytes.extend(blob_oid(b"hello").as_bytes());
        }
        let mut stream = ZlibEncoder::new(&mut bytes, Compression::fast());
        stream.write_all(data).unwrap();
        stream.finish().unwrap();
    }
    bytes.extend(Sha1::digest(&bytes));
    bytes
}

#[test]
fn verified_response_keeps_the_original_delta_pack_charged_until_last_drop() {
    let delta = [5, 6, 0x90, 5, 1, b'!'];
    let bytes = response_fixture(&[(7, &delta), (3, b"hello")]);
    let ids = [blob_oid(b"hello"), blob_oid(b"hello!")];
    let size = bytes.len() as u64;
    let disk = Disk::new(size);
    let scratch = crab_git::incoming_pack::ScratchSpace::new(disk.directory(), 1 << 20);
    let pack = GeneratedPack::verify_response(
        bytes.as_slice(),
        size,
        *blake3::hash(&bytes).as_bytes(),
        &ids,
        disk.clone(),
        &scratch,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_strict_pack(&pack);
    let waiting = pack.clone();
    drop(pack);
    assert_eq!(disk.used(), size);
    assert_eq!(std::fs::read(waiting.path()).unwrap(), bytes);
    assert_eq!(waiting.checksum().as_slice(), &bytes[bytes.len() - 20..]);
    drop(waiting);
    assert_eq!(disk.used(), 0);
    assert_eq!(std::fs::read_dir(disk.directory()).unwrap().count(), 0);
}

#[test]
fn a_matching_peer_digest_cannot_authorize_other_objects_or_invalid_packs() {
    let delta = [5, 6, 0x90, 5, 1, b'!'];
    let ids = [blob_oid(b"hello"), blob_oid(b"hello!")];
    let good = response_fixture(&[(3, b"hello"), (3, b"hello!")]);
    let mut corrupt = good.clone();
    corrupt[12] ^= 1;
    let mut trailing = good[..good.len() - 20].to_vec();
    trailing.push(0);
    trailing.extend(Sha1::digest(&trailing));
    let disk = Disk::new(4096);
    let scratch = crab_git::incoming_pack::ScratchSpace::new(disk.directory(), 1 << 20);
    for (name, bytes, expected) in [
        (
            "substitution",
            response_fixture(&[(3, b"hello"), (3, b"hidden")]),
            &ids[..],
        ),
        (
            "extra",
            response_fixture(&[(3, b"hello"), (3, b"hello!"), (3, b"hidden")]),
            &ids,
        ),
        ("missing", response_fixture(&[(3, b"hello")]), &ids),
        (
            "duplicate",
            response_fixture(&[(3, b"hello"), (3, b"hello")]),
            &ids,
        ),
        ("thin", response_fixture(&[(7, &delta)]), &ids[1..]),
        ("truncated", good[..good.len() - 1].to_vec(), &ids),
        ("checksum", corrupt, &ids),
        ("trailing", trailing, &ids),
    ] {
        let result = GeneratedPack::verify_response(
            bytes.as_slice(),
            bytes.len() as u64,
            *blake3::hash(&bytes).as_bytes(),
            expected,
            disk.clone(),
            &scratch,
            &CancellationToken::new(),
        );
        assert!(result.is_err(), "{name}");
        assert_eq!(disk.used(), 0, "{name}");
        assert_eq!(
            std::fs::read_dir(disk.directory()).unwrap().count(),
            0,
            "{name}"
        );
    }
}

#[test]
fn response_staging_batches_fragmented_reads_and_rejects_a_valid_prefix() {
    struct Fragments<'a>(&'a [u8]);
    impl Read for Fragments<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(4093);
            self.0.read(&mut buf[..len])
        }
    }
    let mut data = vec![0; 512 * 1024];
    blake3::Hasher::new().finalize_xof().fill(&mut data);
    let oid = blob_oid(&data);
    let entry = valid_packed_entry(oid, Header::Blob, &data, None);
    let mut bytes = b"PACK\0\0\0\x02\0\0\0\x01".to_vec();
    bytes.extend_from_slice(&entry.bytes);
    bytes.extend(Sha1::digest(&bytes));
    let size = bytes.len() as u64;
    let hash = *blake3::hash(&bytes).as_bytes();
    let disk = Disk::new(size);
    let scratch = crab_git::incoming_pack::ScratchSpace::new(disk.directory(), data.len() as u64);
    let verify = |body: &[u8]| {
        GeneratedPack::verify_response(
            Fragments(body),
            size,
            hash,
            &[oid],
            disk.clone(),
            &scratch,
            &CancellationToken::new(),
        )
    };
    let pack = verify(&bytes).unwrap();
    assert_strict_pack(&pack);
    drop(pack);
    bytes.push(0);
    assert!(verify(&bytes).is_err());
    assert_eq!(disk.used(), 0);
}

#[test]
fn response_staging_rejects_length_digest_budget_and_cancellation_failures() {
    let bytes = response_fixture(&[(3, b"hello")]);
    let size = bytes.len() as u64;
    let hash = *blake3::hash(&bytes).as_bytes();
    let cancel = CancellationToken::new();
    let verify = |capacity, declared, digest| {
        let disk = Disk::new(capacity);
        let scratch = crab_git::incoming_pack::ScratchSpace::new(disk.directory(), 1 << 20);
        let result = GeneratedPack::verify_response(
            bytes.as_slice(),
            declared,
            digest,
            &[blob_oid(b"hello")],
            disk.clone(),
            &scratch,
            &cancel,
        );
        assert!(result.is_err());
        assert_eq!(disk.used(), 0);
    };
    verify(size - 1, size, hash);
    verify(size, size - 1, hash);
    verify(size + 1, size + 1, hash);
    verify(size, size, [0; 32]);
    cancel.cancel();
    verify(size, size, hash);
}

#[test]
fn pack_writer_accepts_a_ref_delta_before_its_base() {
    let base_data = b"hello world";
    let target_data = b"hello world!";
    let base_oid = blob_oid(base_data);
    let target_oid = blob_oid(target_data);
    let delta = [0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'];
    let target = valid_packed_entry(
        target_oid,
        Header::RefDelta { base_id: base_oid },
        &delta,
        Some(base_oid),
    );
    let base = valid_packed_entry(base_oid, Header::Blob, base_data, None);
    let cancellation = CancellationToken::new();
    let writer = PackWriter::new(2, 1024, unlimited()).expect("pack header fits response bound");
    let (writer, stats) = writer
        .write_entries(&[target, base], HashMap::new(), &cancellation)
        .expect("forward REF delta is writable");
    let generated = writer.finish(&cancellation).expect("finish generated pack");

    assert_strict_pack(&generated);
    assert_eq!(stats.copied_entries, 2);
    assert_eq!(stats.materialized_entries, 0);
}

#[test]
fn pack_writer_rewrites_an_ofs_delta_before_its_base() {
    let base_data = b"hello world";
    let target_data = b"hello world!";
    let base_oid = blob_oid(base_data);
    let target_oid = blob_oid(target_data);
    let delta = [0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'];
    let target = valid_packed_entry(
        target_oid,
        Header::OfsDelta { base_distance: 1 },
        &delta,
        Some(base_oid),
    );
    let base = valid_packed_entry(base_oid, Header::Blob, base_data, None);
    let cancellation = CancellationToken::new();
    let writer = PackWriter::new(2, 1024, unlimited()).expect("pack header fits response bound");
    let (writer, stats) = writer
        .write_entries(&[target, base], HashMap::new(), &cancellation)
        .expect("forward OFS delta is writable");
    let generated = writer.finish(&cancellation).expect("finish generated pack");

    assert_strict_pack(&generated);
    assert_eq!(stats.converted_deltas, 1);
    assert_eq!(stats.materialized_entries, 0);
}

#[test]
fn pack_writer_finish_returns_the_checksums_streamed_during_writes() {
    let data = b"streamed checksum proof";
    let oid = blob_oid(data);
    let entry = valid_packed_entry(oid, Header::Blob, data, None);
    let cancellation = CancellationToken::new();
    let writer = PackWriter::new(1, 1024, unlimited()).expect("pack header fits response bound");
    let (writer, _) = writer
        .write_entries(&[entry], HashMap::new(), &cancellation)
        .expect("write pack entry");
    let generated = writer.finish(&cancellation).expect("finish generated pack");
    let bytes = std::fs::read(generated.path()).expect("read generated pack");

    let checksum: [u8; 20] = Sha1::digest(&bytes[..bytes.len() - 20]).into();
    assert_eq!(generated.checksum, checksum);
    assert_eq!(generated.content_hash, *blake3::hash(&bytes).as_bytes());
}

#[tokio::test]
async fn generated_pack_sideband_preserves_framing_with_short_writes() {
    let pack = sideband_test_pack();
    let bytes = std::fs::read(pack.path()).expect("read generated pack");
    for maximum_write in [usize::MAX, 2_047] {
        let mut output = SidebandTestWriter::new(maximum_write);
        pack.write_sideband(&mut output, &CancellationToken::new())
            .await
            .expect("stream sideband pack");
        let packets = packets(&output.bytes);
        let mut sizes = packets.iter().map(|packet| packet.len());
        assert!(sizes.all(|size| (1..=SIDEBAND_PAYLOAD).contains(&size)));
        assert_eq!(packets.concat(), bytes, "maximum write {maximum_write}");
    }
}

#[tokio::test]
async fn a_pack_read_at_once_has_the_packets_of_its_stream() {
    let pack = sideband_test_pack();
    let mut streamed = b"head".to_vec();
    pack.write_sideband(&mut streamed, &CancellationToken::new())
        .await
        .expect("stream sideband pack");
    let read = pack.read_sideband(b"head".to_vec()).await;
    assert_eq!(read.expect("read sideband pack"), streamed);
}

#[tokio::test]
async fn generated_pack_sideband_batches_small_wire_writes() {
    let pack = sideband_test_pack();
    let mut output = SidebandTestWriter::new(usize::MAX);
    pack.write_sideband(&mut output, &CancellationToken::new())
        .await
        .expect("stream sideband pack");

    let (last, full) = output.writes.split_last().expect("the pack was written");
    assert!(
        full.iter().all(|size| *size == SIDEBAND_BATCH) && *last <= SIDEBAND_BATCH,
        "full transfer batches expected, got {:?}",
        output.writes
    );
}

#[tokio::test]
async fn generated_pack_sideband_propagates_write_and_flush_errors() {
    let pack = sideband_test_pack();
    for fault in [SidebandFault::WriteError, SidebandFault::FlushError] {
        let mut output = SidebandTestWriter::new(usize::MAX);
        output.fault = fault;
        let result = pack
            .write_sideband(&mut output, &CancellationToken::new())
            .await;

        assert!(matches!(
            result,
            Err(Error::Metadata(crab_metadata::error::MetadataError::Io { source }))
                if source.kind() == io::ErrorKind::BrokenPipe
        ));
    }
}

#[tokio::test]
async fn generated_pack_sideband_cancels_pending_write_and_flush() {
    let pack = sideband_test_pack();
    for fault in [SidebandFault::CancelWrite, SidebandFault::CancelFlush] {
        let cancellation = CancellationToken::new();
        let mut output = SidebandTestWriter::new(usize::MAX);
        output.fault = fault;
        output.cancellation = cancellation.clone();
        let result = pack.write_sideband(&mut output, &cancellation).await;

        assert!(matches!(result, Err(Error::Cancelled)));
    }
}

fn sideband_test_pack() -> GeneratedPack {
    let mut state = 0x9e37_79b9_u32;
    let data: Vec<u8> = (0..1024 * 1024 + SIDEBAND_PAYLOAD + 1)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let entry = valid_packed_entry(blob_oid(&data), Header::Blob, &data, None);
    let cancellation = CancellationToken::new();
    let (writer, _) = PackWriter::new(1, data.len() as u64 + 1024, unlimited())
        .expect("pack fits response bound")
        .write_entries(&[entry], HashMap::new(), &cancellation)
        .expect("write generated pack");
    writer.finish(&cancellation).expect("finish generated pack")
}

#[derive(Clone, Copy)]
enum SidebandFault {
    None,
    WriteError,
    FlushError,
    CancelWrite,
    CancelFlush,
}

struct SidebandTestWriter {
    bytes: Vec<u8>,
    writes: Vec<usize>,
    maximum_write: usize,
    fault: SidebandFault,
    cancellation: CancellationToken,
}

impl SidebandTestWriter {
    fn new(maximum_write: usize) -> Self {
        Self {
            bytes: Vec::new(),
            writes: Vec::new(),
            maximum_write,
            fault: SidebandFault::None,
            cancellation: CancellationToken::new(),
        }
    }
}

impl AsyncWrite for SidebandTestWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        match self.fault {
            SidebandFault::WriteError => {
                return std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            SidebandFault::CancelWrite => {
                self.cancellation.cancel();
                return std::task::Poll::Pending;
            }
            _ => {}
        }
        let size = bytes.len().min(self.maximum_write);
        self.bytes.extend_from_slice(&bytes[..size]);
        self.writes.push(size);
        std::task::Poll::Ready(Ok(size))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.fault {
            SidebandFault::FlushError => {
                std::task::Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
            }
            SidebandFault::CancelFlush => {
                self.cancellation.cancel();
                std::task::Poll::Pending
            }
            _ => std::task::Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

fn assert_strict_pack(pack: &GeneratedPack) {
    let workspace = tempfile::tempdir().unwrap();
    index_pack(pack.path(), &workspace.path().join("response.idx"));
}

#[test]
fn limits_for_a_size_admit_an_object_that_zlib_makes_longer() {
    const SIZE: u64 = 1 << 20;
    let mut data = vec![0; SIZE as usize];
    blake3::Hasher::new().finalize_xof().fill(&mut data);
    let entry = valid_packed_entry(blob_oid(&data), Header::Blob, &data, None);
    let packed = entry.bytes.len() as u64;
    assert!(packed > SIZE);
    assert!(packed <= crate::ObjectLimits::for_objects_of(SIZE).max_packed_entry_bytes);
}

fn blob_oid(data: &[u8]) -> ObjectId {
    let mut object = format!("blob {}\0", data.len()).into_bytes();
    object.extend_from_slice(data);
    ObjectId::from(<[u8; 20]>::from(Sha1::digest(object)))
}

pub(crate) fn valid_packed_entry(
    oid: ObjectId,
    header: Header,
    data: &[u8],
    base_oid: Option<ObjectId>,
) -> crate::reader::RemoteGitPackedEntry {
    packed_entry_of(oid, header, data, base_oid, Compression::default())
}

fn packed_entry_of(
    oid: ObjectId,
    header: Header,
    data: &[u8],
    base_oid: Option<ObjectId>,
    level: Compression,
) -> crate::reader::RemoteGitPackedEntry {
    let mut bytes = Vec::new();
    let header_size = header
        .write_to(data.len() as u64, &mut bytes)
        .expect("write pack entry header");
    let mut encoder = ZlibEncoder::new(Vec::new(), level);
    encoder.write_all(data).expect("compress pack entry");
    bytes.extend(encoder.finish().expect("finish pack entry compression"));
    crate::reader::RemoteGitPackedEntry {
        pack_id: MerkleHash::default(),
        base_locator: None,
        oid,
        pack_offset: 12,
        header,
        decompressed_size: data.len() as u64,
        header_size,
        base_oid,
        bytes: Bytes::from(bytes),
        has_outside_base: false,
    }
}

#[tokio::test]
async fn copies_that_build_on_each_other_keep_all_deltas_but_one() {
    for representation in crate::reader::duplicate_representation_tests::Representation::ALL {
        let (repository, session, oids) =
            crate::reader::duplicate_representation_tests::fixture(representation, true).await;
        session.close().await.unwrap();
        let cancellation = CancellationToken::new();
        let operation = repository
            .operation(OperationKind::UploadPack, &cancellation)
            .await
            .unwrap();
        let selected = oids.into_iter().collect::<HashSet<_>>();
        let bases = ThinBases::default();
        let cancel = &cancellation;
        let result =
            copy_packed_entries(&operation, &oids, &selected, bases, &[], None, cancel).await;
        let result = operation.finish(result).await;
        repository.state.runtime.shutdown().await;
        let pack = result.unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("response.pack");
        let index_path = workspace.path().join("response.idx");
        std::fs::copy(pack.path(), &path).unwrap();
        index_pack(&path, &index_path);
        let index = gix_pack::index::File::at(&index_path, gix_hash::Kind::Sha1).unwrap();
        let actual = index.iter().map(|entry| entry.oid).collect::<HashSet<_>>();
        assert_eq!(actual, selected);
        let entries = gix_pack::data::File::at(&path, gix_hash::Kind::Sha1).unwrap();
        let deltas = index.iter().filter(|entry| {
            let entry = entries.entry(entry.pack_offset).unwrap();
            entry.header.is_delta()
        });
        assert_eq!(deltas.count(), 1, "{representation:?}");
    }
}

#[test]
fn pack_object_contains_raw_git_payload_without_loose_header() {
    let mut file = NamedTempFile::new().expect("temporary pack object");
    let mut hash = Sha1::new();
    let mut content_hash = blake3::Hasher::new();
    {
        let mut sink = HashingWriter {
            file: file.as_file_mut(),
            hash: &mut hash,
            content_hash: &mut content_hash,
            written: 0,
            max_bytes: None,
        };
        let object = RemoteGitObject {
            oid: ObjectId::from_hex(b"0000000000000000000000000000000000000000")
                .expect("object ID"),
            kind: gix_object::Kind::Blob,
            data: Bytes::from_static(b"hello"),
            chain: None,
        };
        write_object(&mut sink, &object).expect("write pack object");
    }
    file.as_file_mut().flush().expect("flush pack object");

    let bytes = std::fs::read(file.path()).expect("read pack object");
    assert_eq!(
        bytes[0], 0x35,
        "blob header must encode a five-byte payload"
    );
    let mut decoder = flate2::read::ZlibDecoder::new(&bytes[1..]);
    let mut payload = Vec::new();
    decoder
        .read_to_end(&mut payload)
        .expect("decode pack object");
    assert_eq!(payload, b"hello");
}

#[test]
fn pack_writer_rejects_response_limit_before_writing_an_unbounded_temp_pack() {
    let mut writer =
        PackWriter::new(1, 32, unlimited()).expect("pack header fits the response bound");
    let object = RemoteGitObject {
        oid: ObjectId::from_hex(b"0000000000000000000000000000000000000000").expect("object ID"),
        kind: gix_object::Kind::Blob,
        data: Bytes::from(vec![b'x'; 128]),
        chain: None,
    };
    let written = writer.file.stream_position().expect("pack position");
    let maximum = writer.max_bytes;
    let mut sink = HashingWriter {
        file: writer.file.as_file_mut(),
        hash: &mut writer.hash,
        content_hash: &mut writer.content_hash,
        written,
        max_bytes: Some(maximum - 20),
    };
    let result =
        write_object(&mut sink, &object).map_err(|error| map_pack_write_error(error, maximum));
    assert!(matches!(result, Err(Error::LimitExceeded { .. })));
}

#[test]
fn generation_parts_bound_bytes_and_entries_and_admit_one_oversized_entry() {
    let locator = |entry_len| GitObjectLocator {
        ordinal: 0,
        pack_id: MerkleHash::default(),
        location: crab_metadata::git_object_locator::GitObjectLocation {
            pack_offset: 0,
            entry_len,
            crc32: 0,
        },
        metadata: Default::default(),
    };
    let most = GENERATION_PART_OBJECTS;
    for (lengths, expected) in [
        (vec![], vec![]),
        (vec![0; most + 1], vec![vec![0; most], vec![0]]),
        (vec![10, 10, 10], vec![vec![10, 10], vec![10]]),
        (vec![30, 5, 15], vec![vec![30], vec![5, 15]]),
        (vec![5, 30], vec![vec![5], vec![30]]),
    ] {
        let entries = lengths
            .iter()
            .map(|length| (ObjectId::null(gix_hash::Kind::Sha1), locator(*length)))
            .collect::<Vec<_>>();
        let parts = generation_parts(&entries, 20)
            .map(|part| {
                part.iter()
                    .map(|(_, locator)| locator.location.entry_len)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(parts, expected, "entry lengths {lengths:?}");
    }
}

#[test]
fn materialization_slices_bound_expanded_bytes_and_admit_one_oversized_object() {
    let base = ObjectId::from([9; 20]);
    // Delta programs declaring (base size, result size); slices charge both.
    let entries = [None, Some((10, 10)), Some((5, 15)), None, Some((10, 20))]
        .into_iter()
        .enumerate()
        .map(|(index, sizes)| {
            let oid = ObjectId::from([index as u8; 20]);
            match sizes {
                None => valid_packed_entry(oid, Header::Blob, b"blob", None),
                Some((base_size, result_size)) => valid_packed_entry(
                    oid,
                    Header::RefDelta { base_id: base },
                    &[base_size, result_size],
                    Some(base),
                ),
            }
        })
        .collect::<Vec<_>>();
    let materialize = entries
        .iter()
        .map(|entry| entry.base_oid.is_some())
        .collect::<Vec<_>>();
    let oid = |index: u8| ObjectId::from([index; 20]);
    let slice = |end, objects: &[u8], bytes| Slice {
        end,
        oids: objects.iter().copied().map(oid).collect(),
        bytes,
    };
    for (slice_bytes, expected) in [
        (100, vec![slice(5, &[1, 2, 4], 70)]),
        (40, vec![slice(4, &[1, 2], 40), slice(5, &[4], 30)]),
        (
            25,
            vec![slice(2, &[1], 20), slice(4, &[2], 20), slice(5, &[4], 30)],
        ),
    ] {
        let slices = materialization_slices(&entries, &materialize, slice_bytes)
            .expect("delta size headers parse");
        assert_eq!(slices, expected, "slice bytes {slice_bytes}");
    }
    assert_eq!(
        materialization_slices(&entries, &[false; 5], 1).expect("nothing to size"),
        vec![slice(5, &[], 0)]
    );
}

#[test]
fn generated_pack_cache_allows_delta_bases_beyond_the_selected_objects() {
    let descriptor = GeneratedPackDescriptor {
        version: GENERATED_PACK_CACHE_VERSION,
        request_hash: "request".to_owned(),
        content_hash: "a".repeat(64),
        checksum: "b".repeat(40),
        size: 64,
        object_count: 5,
        selection_object_count: 3,
        shallow: Vec::new(),
    };

    assert!(generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        Some(3),
        10,
    ));
    assert!(!generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        Some(5),
        10,
    ));
    assert!(generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        None,
        10,
    ));
}

#[test]
fn generated_pack_cache_rejects_an_artifact_smaller_than_the_selection() {
    let descriptor = GeneratedPackDescriptor {
        version: GENERATED_PACK_CACHE_VERSION,
        request_hash: "request".to_owned(),
        content_hash: "a".repeat(64),
        checksum: "b".repeat(40),
        size: 64,
        object_count: 2,
        selection_object_count: 3,
        shallow: Vec::new(),
    };

    assert!(!generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        Some(3),
        10,
    ));
}

#[test]
fn only_request_cache_descriptors_carry_a_shallow_boundary() {
    let oid = "1".repeat(40);
    let mut fields = serde_json::json!({
        "version": GENERATED_PACK_CACHE_VERSION,
        "request_hash": "request",
        "content_hash": "a".repeat(64),
        "checksum": "b".repeat(40),
        "size": 64,
        "object_count": 3,
        "selection_object_count": 3,
        "shallow": [oid],
    });
    let descriptor = decode_generated_pack_descriptor(&serde_json::to_vec(&fields).unwrap())
        .expect("a request descriptor carries its boundary");

    assert_eq!(
        descriptor.shallow,
        [ObjectId::from_hex(oid.as_bytes()).unwrap()]
    );
    assert!(generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        None,
        10,
    ));
    assert!(!generated_pack_descriptor_matches_request(
        &descriptor,
        "request",
        Some(3),
        10,
    ));
    fields["shallow"] = serde_json::json!([]);
    assert!(decode_generated_pack_descriptor(&serde_json::to_vec(&fields).unwrap()).is_err());
}

#[test]
fn generated_pack_cache_rejects_retired_descriptor_shape() {
    let bytes = serde_json::json!({
        "version": 1,
        "request_hash": "request",
        "content_hash": "a".repeat(64),
        "checksum": "b".repeat(40),
        "size": 64,
        "object_count": 3,
    });

    assert!(decode_generated_pack_descriptor(&serde_json::to_vec(&bytes).unwrap()).is_err());
}
