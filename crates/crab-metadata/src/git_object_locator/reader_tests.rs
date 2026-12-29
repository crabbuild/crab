use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

use super::*;
use crate::git_object_locator::{
    GitObjectKind, GitObjectLocatorEntry, GitObjectLocatorWriter, GitObjectMetadata,
    GitPackLocatorRecord,
};
use crab_xet::hash::MerkleHash;

struct Fixture {
    oid: [u8; 20],
    pack: GitPackLocatorRecord,
    inventory: GitPackInventoryEntry,
}

#[derive(Debug)]
struct ReadCountingStore {
    inner: Arc<InMemory>,
    reads: AtomicUsize,
}

impl std::fmt::Display for ReadCountingStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("read-counting-store")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ReadCountingStore {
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
        self.reads.fetch_add(1, Ordering::Relaxed);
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

fn hash(seed: u64) -> MerkleHash {
    MerkleHash::from([seed, seed + 1, seed + 2, seed + 3])
}

fn pack(seed: u64) -> GitPackLocatorRecord {
    GitPackLocatorRecord {
        pack_id: hash(seed),
        committed_generation: seed,
        pack_index_hash: hash(seed + 10),
        object_count: 1,
        pack_size: 128,
    }
}

fn oid(seed: u32) -> [u8; 20] {
    let mut oid = [0_u8; 20];
    oid[16..].copy_from_slice(&seed.to_be_bytes());
    oid
}

#[test]
fn locator_reader_skips_wal_replay() {
    assert!(locator_reader_options().skip_wal_replay);
}

#[test]
fn dense_lookup_requires_a_full_exact_wave_and_bounded_scan_amplification() {
    assert_eq!(
        lookup_strategy(
            MIN_SCAN_LOOKUP_OBJECTS,
            MIN_SCAN_LOOKUP_OBJECTS as u64,
            1,
            OidKeySpan::Narrow,
        ),
        LookupStrategy::Scan {
            row_limit: MIN_SCAN_LOOKUP_OBJECTS * 2,
        }
    );
    assert_eq!(
        lookup_strategy(
            MIN_SCAN_LOOKUP_OBJECTS - 1,
            (MIN_SCAN_LOOKUP_OBJECTS - 1) as u64,
            1,
            OidKeySpan::Narrow,
        ),
        LookupStrategy::Exact
    );
    assert_eq!(
        lookup_strategy(
            MIN_SCAN_LOOKUP_OBJECTS,
            (MIN_SCAN_LOOKUP_OBJECTS * 2 + 1) as u64,
            1,
            OidKeySpan::Narrow,
        ),
        LookupStrategy::Exact
    );
    assert_eq!(
        lookup_strategy(
            FULL_SCAN_MIN_LOOKUP_OBJECTS,
            (FULL_SCAN_MIN_LOOKUP_OBJECTS as u64) * FULL_SCAN_REQUEST_RATIO,
            1,
            OidKeySpan::Narrow,
        ),
        LookupStrategy::FullScan {
            row_limit: FULL_SCAN_MIN_LOOKUP_OBJECTS * FULL_SCAN_REQUEST_RATIO as usize,
        }
    );
    assert_eq!(
        lookup_strategy(
            FULL_SCAN_MIN_LOOKUP_OBJECTS,
            (FULL_SCAN_MIN_LOOKUP_OBJECTS as u64) * FULL_SCAN_REQUEST_RATIO,
            1,
            OidKeySpan::Broad,
        ),
        LookupStrategy::Exact
    );
    assert_eq!(
        lookup_strategy(
            FULL_SCAN_MIN_LOOKUP_OBJECTS,
            (FULL_SCAN_MIN_LOOKUP_OBJECTS as u64) * 4,
            1,
            OidKeySpan::Broad,
        ),
        LookupStrategy::FullScan {
            row_limit: FULL_SCAN_MIN_LOOKUP_OBJECTS * 4,
        }
    );
}

#[test]
fn compacted_small_catalogs_use_a_bounded_full_scan_for_broad_requests() {
    assert_eq!(
        lookup_strategy(256, 1_024, MIN_AMPLIFIED_SCAN_SSTS, OidKeySpan::Broad),
        LookupStrategy::FullScan { row_limit: 1_024 }
    );
    assert_eq!(
        lookup_strategy(12, 52, MIN_AMPLIFIED_SCAN_SSTS, OidKeySpan::Broad),
        LookupStrategy::Exact
    );
    assert_eq!(
        lookup_strategy(12, 52, 14, OidKeySpan::Broad),
        LookupStrategy::FullScan { row_limit: 52 }
    );
}

#[test]
fn compacted_large_catalogs_scan_broad_multiwave_requests() {
    assert_eq!(
        lookup_strategy(30_031, 1_643_226, 6, OidKeySpan::Broad),
        LookupStrategy::FullScan {
            row_limit: 1_643_226,
        }
    );
    assert_eq!(
        lookup_strategy(6_900, 1_643_226, 6, OidKeySpan::Broad),
        LookupStrategy::FullScan {
            row_limit: 1_643_226,
        }
    );
    assert_eq!(
        lookup_strategy(4_279, 1_643_226, 6, OidKeySpan::Broad),
        LookupStrategy::Exact
    );
    assert_eq!(
        lookup_strategy(28_929, 1_611_847, 3, OidKeySpan::Broad),
        LookupStrategy::FullScan {
            row_limit: 1_611_847,
        }
    );
    assert_eq!(
        lookup_strategy(28_929, 1_611_847, 2, OidKeySpan::Broad),
        LookupStrategy::Exact
    );
}

#[test]
fn layered_catalog_scans_large_sparse_ordinal_batches() {
    assert_eq!(
        ordinal_lookup_strategy(191_620, 1_604_000, 6, 1_603_990),
        LookupStrategy::FullScan {
            row_limit: 1_604_000,
        }
    );
    assert_eq!(
        ordinal_lookup_strategy(77_572, 1_604_000, 2, 1_603_990),
        LookupStrategy::FullScan {
            row_limit: 1_604_000,
        }
    );
}

#[test]
fn broad_sha1_ranges_use_exact_lookup_for_sparse_batches() {
    assert_eq!(oid_key_span(&[[0; 20], [0xff; 20]]), OidKeySpan::Broad);
    assert_eq!(oid_key_span(&[oid(1), oid(2)]), OidKeySpan::Narrow);
}

async fn publish(
    store: Arc<dyn ObjectStore>,
    pack: GitPackLocatorRecord,
    oid: [u8; 20],
    coverage: Option<GitLocatorCoverage>,
) -> Fixture {
    let mut writer = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
    writer
        .write_locations(
            binding,
            &[GitObjectLocatorEntry {
                oid,
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 96,
                    crc32: 7,
                },
                metadata: Default::default(),
            }],
        )
        .await
        .expect("write object");
    writer.flush_objects().await.expect("flush object");
    if let Some(coverage) = coverage {
        writer
            .set_coverage(coverage)
            .await
            .expect("publish coverage");
    }
    writer.close().await.expect("close writer");
    Fixture {
        oid,
        pack,
        inventory: GitPackInventoryEntry {
            pack_id: pack.pack_id,
            object_count: pack.object_count,
            pack_size: pack.pack_size,
        },
    }
}

async fn publish_many(
    store: Arc<dyn ObjectStore>,
    object_count: usize,
) -> (Vec<[u8; 20]>, SharedMap<MerkleHash, GitPackInventoryEntry>) {
    let mut pack = pack(1);
    pack.object_count = object_count as u64;
    let object_ids = (0..object_count)
        .map(|seed| oid(seed as u32))
        .collect::<Vec<_>>();
    let entries = object_ids
        .iter()
        .copied()
        .map(|oid| GitObjectLocatorEntry {
            oid,
            location: GitObjectLocation {
                pack_offset: 12,
                entry_len: 96,
                crc32: 7,
            },
            metadata: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut writer = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &entries)
        .await
        .expect("write objects");
    writer.flush_objects().await.expect("flush objects");
    writer.close().await.expect("close writer");
    let inventory = GitPackInventoryEntry {
        pack_id: pack.pack_id,
        object_count: pack.object_count,
        pack_size: pack.pack_size,
    };
    (
        object_ids,
        SharedMap::from_iter([(pack.pack_id, inventory)]),
    )
}

#[tokio::test]
async fn latest_published_identity_comes_from_checkpoint_marker() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let pack = pack(1);
    let coverage = GitLocatorCoverage {
        generation: 7,
        pack_index_hash: pack.pack_index_hash,
    };
    publish(Arc::clone(&store), pack, [3; 20], Some(coverage)).await;

    let identity = GitObjectLocatorSession::latest_published_identity(store, "org/repo")
        .await
        .expect("discover identity")
        .expect("published identity");

    assert_eq!(
        (
            identity.generation,
            identity.pack_index_hash,
            identity.object_count
        ),
        (7, coverage.pack_index_hash, 1)
    );
}

#[tokio::test]
async fn latest_published_identity_rejects_malformed_marker() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let pack = pack(1);
    publish(
        Arc::clone(&store),
        pack,
        [3; 20],
        Some(GitLocatorCoverage {
            generation: 7,
            pack_index_hash: pack.pack_index_hash,
        }),
    )
    .await;
    let identity =
        GitObjectLocatorSession::latest_published_identity(Arc::clone(&store), "org/repo")
            .await
            .expect("discover identity")
            .expect("published identity");
    let marker = ObjectPath::from(super::super::catalog_checkpoint_marker_path(
        "org/repo",
        identity.catalog_digest,
    ));
    store
        .put(&marker, bytes::Bytes::from_static(b"{").into())
        .await
        .expect("corrupt marker");

    assert!(matches!(
        GitObjectLocatorSession::latest_published_identity(store, "org/repo").await,
        Err(MetadataError::CorruptObject { .. })
    ));
}

#[tokio::test]
async fn exact_get_joins_pack_slot_and_requires_pinned_inventory() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let fixture = publish(Arc::clone(&store), pack(1), [3; 20], None).await;
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");
    let hit_inventory = SharedMap::from_iter([(fixture.pack.pack_id, fixture.inventory)]);
    assert!(matches!(
        session
            .lookup_batch(&[fixture.oid], &hit_inventory)
            .await
            .expect("hit")
            .as_slice(),
        [GitObjectLookup::Hit(_)]
    ));
    assert_eq!(
        session
            .lookup_batch(&[fixture.oid], &SharedMap::default())
            .await
            .expect("miss"),
        vec![GitObjectLookup::Miss]
    );
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn object_kind_metadata_round_trips_through_the_catalog() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let fixture = publish(Arc::clone(&store), pack(1), [33; 20], None).await;
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[fixture.pack]).await.expect("bind pack")[0];
    writer
        .write_locations(
            binding,
            &[GitObjectLocatorEntry {
                oid: fixture.oid,
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 96,
                    crc32: 7,
                },
                metadata: GitObjectMetadata {
                    kind: Some(GitObjectKind::Blob),
                    ..Default::default()
                },
            }],
        )
        .await
        .expect("write kind metadata");
    writer.flush_objects().await.expect("flush kind metadata");
    writer.close().await.expect("close writer");

    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");
    let lookup = session
        .lookup_batch(
            &[fixture.oid],
            &SharedMap::from_iter([(fixture.pack.pack_id, fixture.inventory)]),
        )
        .await
        .expect("lookup object kind");
    assert!(matches!(
        lookup.as_slice(),
        [GitObjectLookup::Hit(locator)]
            if locator.metadata.kind == Some(GitObjectKind::Blob)
    ));
    assert_eq!(
        session
            .metadata_by_ordinal(&[0])
            .await
            .expect("lookup ordinal metadata")
            .expect("metadata sidecar"),
        vec![GitObjectMetadata {
            kind: Some(GitObjectKind::Blob),
            ..Default::default()
        }]
    );
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn operation_reader_does_not_write_a_checkpoint() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    publish(Arc::clone(&store), pack(1), [31; 20], None).await;
    let prefix = ObjectPath::from("org/repo/git_object_catalog_db");
    let before = store
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .expect("list before reader");

    let session = GitObjectLocatorSession::open_for_operation(
        Arc::clone(&store),
        "org/repo",
        Duration::from_secs(1),
    )
    .await
    .expect("open operation reader");
    session.close().await.expect("close operation reader");

    let after = store
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .expect("list after reader");
    assert_eq!(before, after);
}

#[tokio::test]
async fn published_locator_open_is_storage_read_only() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    publish(Arc::clone(&store), pack(1), [32; 20], None).await;
    let prefix = ObjectPath::from("org/repo/git_object_catalog_db");
    let before = store
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .expect("list before reader");

    let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open reader");
    session.close().await.expect("close reader");

    let after = store
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .expect("list after reader");
    assert_eq!(before, after);
}

#[tokio::test]
async fn newer_current_row_is_a_miss_for_an_old_snapshot() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let old = publish(Arc::clone(&store), pack(1), [4; 20], None).await;
    publish(Arc::clone(&store), pack(2), old.oid, None).await;

    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");
    let old_inventory = SharedMap::from_iter([(old.pack.pack_id, old.inventory)]);
    assert_eq!(
        session
            .lookup_batch(&[old.oid], &old_inventory)
            .await
            .expect("old snapshot lookup"),
        vec![GitObjectLookup::Miss]
    );
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn batch_lookup_preserves_request_order_and_reports_missing_ids() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let fixture = publish(Arc::clone(&store), pack(1), [5; 20], None).await;
    let inventory = SharedMap::from_iter([(fixture.pack.pack_id, fixture.inventory)]);
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");

    let lookups = session
        .lookup_batch(&[[9; 20], fixture.oid, [8; 20]], &inventory)
        .await
        .expect("batch lookup");
    assert!(matches!(
        lookups.as_slice(),
        [
            GitObjectLookup::Miss,
            GitObjectLookup::Hit(_),
            GitObjectLookup::Miss
        ]
    ));
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn exact_batch_reuses_one_lookup_for_repeated_oids() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let fixture = publish(Arc::clone(&store), pack(1), [6; 20], None).await;
    let inventory = SharedMap::from_iter([(fixture.pack.pack_id, fixture.inventory)]);
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");

    let lookups = session
        .lookup_batch(
            &[fixture.oid, fixture.oid, [7; 20], fixture.oid],
            &inventory,
        )
        .await
        .expect("duplicate batch lookup");
    assert_eq!(lookups.len(), 4);
    assert!(matches!(lookups[0], GitObjectLookup::Hit(_)));
    assert_eq!(lookups[0], lookups[1]);
    assert_eq!(lookups[0], lookups[3]);
    assert_eq!(lookups[2], GitObjectLookup::Miss);
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn exact_batch_coalesces_shared_sst_reads() {
    let inner = Arc::new(InMemory::new());
    let writer_store: Arc<dyn ObjectStore> = inner.clone();
    let (object_ids, inventory) = publish_many(writer_store, 64).await;
    let store = Arc::new(ReadCountingStore {
        inner,
        reads: AtomicUsize::new(0),
    });
    let reader_store: Arc<dyn ObjectStore> = store.clone();
    let session = GitObjectLocatorSession::open(reader_store, "org/repo")
        .await
        .expect("open reader");
    store.reads.store(0, Ordering::Relaxed);

    let lookups = session
        .lookup_batch(&object_ids, &inventory)
        .await
        .expect("exact batch");
    let first_batch_reads = store.reads.load(Ordering::Relaxed);
    assert!(
        first_batch_reads < object_ids.len(),
        "shared SST reads were not coalesced: {first_batch_reads} reads"
    );
    assert!(
        lookups
            .iter()
            .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
    );

    session
        .lookup_batch(&object_ids, &inventory)
        .await
        .expect("cached exact batch");
    assert_eq!(store.reads.load(Ordering::Relaxed), first_batch_reads);
    session.close().await.expect("close reader");
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_batches_share_cold_sst_reads() {
    use object_store::throttle::{ThrottleConfig, ThrottledStore};

    let inner = Arc::new(InMemory::new());
    let (object_ids, inventory) = publish_many(inner.clone(), 4_096).await;
    let requested = [*object_ids.last().expect("last object")];
    let counted = Arc::new(ReadCountingStore {
        inner,
        reads: AtomicUsize::new(0),
    });
    let store: Arc<dyn ObjectStore> = Arc::new(ThrottledStore::new(
        counted.clone(),
        ThrottleConfig {
            wait_get_per_call: Duration::from_millis(5),
            ..Default::default()
        },
    ));
    let mut reads = Vec::new();
    for clients in [1, 32] {
        let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
            .await
            .expect("open cold reader");
        counted.reads.store(0, Ordering::Relaxed);
        let lookups =
            stream::iter((0..clients).map(|_| session.lookup_batch(&requested, &inventory)))
                .buffer_unordered(clients)
                .try_collect::<Vec<_>>()
                .await
                .expect("concurrent exact batches");
        reads.push(counted.reads.load(Ordering::Relaxed));
        session.close().await.expect("close reader");
        assert!(
            lookups
                .iter()
                .all(|batch| matches!(batch.as_slice(), [GitObjectLookup::Hit(_)]))
        );
    }
    assert!(reads[0] > 0, "fixture must miss the cold block cache");
    assert_eq!(
        reads[1], reads[0],
        "concurrent batches duplicated cold reads"
    );
}

#[tokio::test]
async fn dense_scan_preserves_request_order_and_reports_missing_ids() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let (mut object_ids, inventory) =
        publish_many(Arc::clone(&store), FULL_SCAN_MIN_LOOKUP_OBJECTS).await;
    object_ids.reverse();
    let missing_index = MIN_SCAN_LOOKUP_OBJECTS / 2;
    object_ids[missing_index] = [0xff; 20];
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");

    let lookups = session
        .lookup_batch(&object_ids, &inventory)
        .await
        .expect("dense lookup");
    assert_eq!(lookups.len(), object_ids.len());
    assert_eq!(lookups[missing_index], GitObjectLookup::Miss);
    assert!(lookups.iter().enumerate().all(|(index, lookup)| {
        index == missing_index || matches!(lookup, GitObjectLookup::Hit(_))
    }));
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn dense_ordinal_scan_preserves_request_order() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let (object_ids, _inventory) = publish_many(Arc::clone(&store), MIN_SCAN_LOOKUP_OBJECTS).await;
    let ordinals = (0..object_ids.len() as u32)
        .rev()
        .collect::<Vec<GitObjectOrdinal>>();
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");

    let resolved = session
        .object_ids_by_ordinal(&ordinals)
        .await
        .expect("dense ordinal lookup");
    let expected = ordinals
        .iter()
        .map(|ordinal| Some(object_ids[*ordinal as usize]))
        .collect::<Vec<_>>();
    assert_eq!(resolved, expected);
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn dense_ordinal_metadata_scan_preserves_request_order() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let (object_ids, _inventory) = publish_many(Arc::clone(&store), MIN_SCAN_LOOKUP_OBJECTS).await;
    let ordinals = (0..object_ids.len() as u32)
        .rev()
        .collect::<Vec<GitObjectOrdinal>>();
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");

    let metadata = session
        .metadata_by_ordinal(&ordinals)
        .await
        .expect("dense ordinal metadata lookup")
        .expect("metadata sidecar");
    assert_eq!(metadata, vec![GitObjectMetadata::default(); ordinals.len()]);
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn dense_scan_abandons_work_beyond_its_row_limit() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let (object_ids, inventory) = publish_many(Arc::clone(&store), 3).await;
    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");
    let reader = session.reader.as_ref().expect("reader exists");

    assert_eq!(
        session
            .lookup_batch_by_scan(
                reader,
                &[object_ids[0], object_ids[2]],
                &inventory,
                1,
                SCAN_READ_AHEAD_BYTES,
                SCAN_FETCH_TASKS,
                "scan",
            )
            .await
            .expect("bounded scan"),
        None
    );
    session.close().await.expect("close reader");
}

#[tokio::test]
async fn missing_new_database_ignores_any_old_prefix_and_closes() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    store
        .put(
            &ObjectPath::from("org/repo/git_locator_db/legacy"),
            bytes::Bytes::from_static(b"legacy").into(),
        )
        .await
        .expect("write old prefix");

    let session = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open missing compact reader");
    assert!(!session.is_available());
    assert_eq!(
        session
            .lookup_batch(&[[1; 20]], &SharedMap::default())
            .await
            .expect("lookup unavailable"),
        vec![GitObjectLookup::Miss]
    );
    session.close().await.expect("close unavailable reader");
}

#[tokio::test]
async fn refreshing_reader_can_mix_open_state_with_concurrent_publication() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let old_pack = pack(1);
    let old = publish(
        Arc::clone(&store),
        old_pack,
        [6; 20],
        Some(GitLocatorCoverage {
            generation: old_pack.committed_generation,
            pack_index_hash: old_pack.pack_index_hash,
        }),
    )
    .await;
    let options = DbReaderOptions {
        manifest_poll_interval: Duration::from_millis(10),
        checkpoint_lifetime: Duration::from_secs(1),
        ..locator_reader_options()
    };
    let session =
        GitObjectLocatorSession::open_with_options(Arc::clone(&store), "org/repo", options)
            .await
            .expect("open old reader");
    let reader = Arc::clone(session.reader.as_ref().expect("reader exists"));
    assert_eq!(
        session.coverage(),
        Some(GitLocatorCoverage {
            generation: old.pack.committed_generation,
            pack_index_hash: old.pack.pack_index_hash,
        })
    );

    let new_pack = pack(2);
    let new = publish(
        Arc::clone(&store),
        new_pack,
        [7; 20],
        Some(GitLocatorCoverage {
            generation: new_pack.committed_generation,
            pack_index_hash: new_pack.pack_index_hash,
        }),
    )
    .await;
    let inventory = SharedMap::from_iter([
        (old.pack.pack_id, old.inventory),
        (new.pack.pack_id, new.inventory),
    ]);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let lookup = session
                .lookup_batch(&[new.oid], &inventory)
                .await
                .expect("poll refreshed reader");
            if lookup == [GitObjectLookup::Corrupt] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("reader refreshes");

    assert_eq!(
        session.coverage(),
        Some(GitLocatorCoverage {
            generation: old.pack.committed_generation,
            pack_index_hash: old.pack.pack_index_hash,
        })
    );
    session.close().await.expect("close old reader");
    let error = reader
        .get(object_key(&old.oid))
        .await
        .expect_err("closed reader rejects reads");
    assert_eq!(
        error.kind(),
        slatedb::ErrorKind::Closed(slatedb::CloseReason::Clean)
    );

    let refreshed = GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open refreshed reader");
    assert_eq!(
        refreshed.coverage(),
        Some(GitLocatorCoverage {
            generation: new.pack.committed_generation,
            pack_index_hash: new.pack.pack_index_hash,
        })
    );
    assert!(matches!(
        refreshed
            .lookup_batch(&[new.oid], &inventory)
            .await
            .expect("lookup new object")
            .as_slice(),
        [GitObjectLookup::Hit(_)]
    ));
    refreshed.close().await.expect("close refreshed reader");
}

#[tokio::test]
async fn operation_reader_does_not_refresh_before_its_bound() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let old_pack = pack(1);
    let old = publish(
        Arc::clone(&store),
        old_pack,
        [8; 20],
        Some(GitLocatorCoverage {
            generation: old_pack.committed_generation,
            pack_index_hash: old_pack.pack_index_hash,
        }),
    )
    .await;
    let session = GitObjectLocatorSession::open_for_operation(
        Arc::clone(&store),
        "org/repo",
        Duration::from_secs(1),
    )
    .await
    .expect("open operation reader");

    let new_pack = pack(2);
    let new = publish(
        Arc::clone(&store),
        new_pack,
        [9; 20],
        Some(GitLocatorCoverage {
            generation: new_pack.committed_generation,
            pack_index_hash: new_pack.pack_index_hash,
        }),
    )
    .await;
    let inventory = SharedMap::from_iter([
        (old.pack.pack_id, old.inventory),
        (new.pack.pack_id, new.inventory),
    ]);
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(matches!(
        session
            .lookup_batch(&[old.oid], &inventory)
            .await
            .expect("lookup pinned object")
            .as_slice(),
        [GitObjectLookup::Hit(_)]
    ));
    assert_eq!(
        session
            .lookup_batch(&[new.oid], &inventory)
            .await
            .expect("lookup post-open object"),
        [GitObjectLookup::Miss]
    );
    assert_eq!(
        session.coverage(),
        Some(GitLocatorCoverage {
            generation: old.pack.committed_generation,
            pack_index_hash: old.pack.pack_index_hash,
        })
    );
    session.close().await.expect("close operation reader");
}
