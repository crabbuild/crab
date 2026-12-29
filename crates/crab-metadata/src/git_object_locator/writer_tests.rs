use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

use super::*;
use crate::git_object_locator::{
    GitObjectKind, GitObjectLocation, GitObjectLookup, GitObjectMetadata, GitPackInventoryEntry,
};
use crate::shared_collections::SharedMap;
use crab_xet::hash::MerkleHash;

#[derive(Debug)]
struct FailFirstPutStore {
    inner: Arc<InMemory>,
    fail_path: Mutex<Option<String>>,
    fail_next_put: AtomicBool,
}

impl FailFirstPutStore {
    fn new() -> Self {
        Self {
            inner: Arc::new(InMemory::new()),
            fail_path: Mutex::new(None),
            fail_next_put: AtomicBool::new(false),
        }
    }

    fn fail_next_put_at(&self, path: &ObjectPath) {
        *self.fail_path.lock().expect("test lock") = Some(path.to_string());
        self.fail_next_put.store(true, Ordering::Release);
    }
}

impl std::fmt::Display for FailFirstPutStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FailFirstPutStore")
    }
}

#[async_trait]
impl ObjectStore for FailFirstPutStore {
    async fn put_opts(
        &self,
        location: &ObjectPath,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        let should_fail = self.fail_path.lock().expect("test lock").as_deref()
            == Some(location.as_ref())
            && self.fail_next_put.swap(false, Ordering::AcqRel);
        if should_fail {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "service unavailable: slow down".into(),
            });
        }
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
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: futures_util::stream::BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<ObjectPath>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<ObjectMeta>> {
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

fn entry(seed: u8) -> GitObjectLocatorEntry {
    GitObjectLocatorEntry {
        oid: [seed; 20],
        location: GitObjectLocation {
            pack_offset: 12,
            entry_len: 96,
            crc32: u32::from(seed),
        },
        metadata: Default::default(),
    }
}

fn generation_entry(generation: u64) -> GitObjectLocatorEntry {
    let mut oid = [0_u8; 20];
    oid[..8].copy_from_slice(&generation.to_be_bytes());
    GitObjectLocatorEntry {
        oid,
        location: GitObjectLocation {
            pack_offset: 12,
            entry_len: 96,
            crc32: generation as u32,
        },
        metadata: Default::default(),
    }
}

#[test]
fn locator_settings_bound_writer_memory() {
    let settings = locator_settings(true);
    assert_eq!(settings.l0_sst_size_bytes, 64 * 1024 * 1024);
    assert_eq!(settings.max_unflushed_bytes, 96 * 1024 * 1024);
    assert_eq!(settings.l0_max_ssts, LOCATOR_L0_MAX_SSTS);
    assert_eq!(settings.l0_max_ssts_per_key, LOCATOR_L0_MAX_SSTS);
    assert_eq!(settings.l0_flush_parallelism, 1);
    assert!(settings.garbage_collector_options.is_none());
    let compactor = settings
        .compactor_options
        .expect("locator compactor enabled");
    assert_eq!(
        compactor.poll_interval,
        std::time::Duration::from_millis(500)
    );
    assert_eq!(
        compactor.commit_compacted_interval,
        std::time::Duration::from_millis(500)
    );
    assert_eq!(
        compactor
            .worker
            .expect("locator compaction worker")
            .compactions_poll_interval,
        std::time::Duration::from_millis(500)
    );
}

#[test]
fn locator_publication_starts_compaction_before_bounded_l0_headroom_is_consumed() {
    assert!(!should_start_compactor(0, 0));
    assert!(!should_start_compactor(
        LOCATOR_COMPACTION_TRIGGER_SSTS - FIXED_PUBLICATION_SSTS - 1,
        0,
    ));
    assert!(should_start_compactor(
        LOCATOR_COMPACTION_TRIGGER_SSTS - FIXED_PUBLICATION_SSTS,
        0,
    ));
    assert!(should_start_compactor(0, u64::MAX));
    assert!(locator_settings(false).compactor_options.is_none());
}

#[test]
fn locator_compaction_uses_one_full_frontier_worker() {
    let options = locator_settings(true)
        .compactor_options
        .expect("compaction settings");
    assert_eq!(
        options.max_concurrent_compactions,
        LOCATOR_COMPACTION_MAX_CONCURRENT
    );
    assert_eq!(
        options.scheduler_options.get("max_compaction_sources"),
        Some(&LOCATOR_L0_MAX_SSTS.to_string())
    );
    let worker = options.worker.expect("embedded locator compaction worker");
    assert_eq!(
        worker.max_concurrent_compactions,
        LOCATOR_COMPACTION_MAX_CONCURRENT
    );
    assert_eq!(
        worker.max_subcompactions,
        LOCATOR_COMPACTION_MAX_SUBCOMPACTIONS
    );
    assert_eq!(worker.max_fetch_tasks, LOCATOR_COMPACTION_MAX_FETCH_TASKS);
}

#[test]
fn locator_gc_is_due_only_when_exact_coverage_crosses_a_generation_band() {
    let coverage = |generation| {
        Some(GitLocatorCoverage {
            generation,
            pack_index_hash: hash(generation),
        })
    };

    assert!(!locator_gc_due(None, None));
    assert!(!locator_gc_due(None, coverage(1)));
    assert!(!locator_gc_due(coverage(1), coverage(31)));
    assert!(locator_gc_due(coverage(31), coverage(32)));
    assert!(!locator_gc_due(coverage(32), coverage(63)));
    assert!(locator_gc_due(coverage(32), coverage(64)));
    assert!(!locator_gc_due(coverage(64), coverage(64)));
}

#[test]
fn locator_gc_collects_only_superseded_publication_state() {
    let options = locator_gc_options();

    assert!(options.manifest_options.is_some());
    assert!(options.compacted_options.is_some());
    assert!(options.compactions_options.is_some());
    assert!(options.wal_options.is_none());
    assert!(options.wal_fence_options.is_none());
    assert!(options.detach_options.is_none());
}

#[test]
fn ordinal_lookup_scans_only_large_dense_catalogs() {
    assert!(!should_load_existing_ordinals(204, 32));
    assert!(!should_load_existing_ordinals(
        BULK_ORDINAL_LOOKUP_MIN_CATALOG_OBJECTS,
        63,
    ));
    assert!(should_load_existing_ordinals(1_000_000, 20_000));
    assert!(!should_load_existing_ordinals(1_000_000, 10_000));
}

#[test]
fn existing_ordinal_index_updates_sorted_rows_without_duplicate_storage() {
    let first = [1; 20];
    let second = [2; 20];
    let new = [3; 20];
    let mut index = ExistingOrdinalIndex::from_sorted_entries(vec![
        (
            first,
            ExistingObject {
                ordinal: GitObjectOrdinal::try_from(1).expect("ordinal"),
                pack_slot: 10,
                metadata: GitObjectMetadata::default(),
            },
        ),
        (
            second,
            ExistingObject {
                ordinal: GitObjectOrdinal::try_from(2).expect("ordinal"),
                pack_slot: 10,
                metadata: GitObjectMetadata::default(),
            },
        ),
    ]);

    index.insert(
        first,
        ExistingObject {
            ordinal: GitObjectOrdinal::try_from(1).expect("ordinal"),
            pack_slot: 20,
            metadata: GitObjectMetadata::default(),
        },
    );
    index.insert(
        new,
        ExistingObject {
            ordinal: GitObjectOrdinal::try_from(3).expect("ordinal"),
            pack_slot: 20,
            metadata: GitObjectMetadata::default(),
        },
    );

    assert_eq!(index.get(&first).map(|object| object.pack_slot), Some(20));
    assert_eq!(index.get(&second).map(|object| object.pack_slot), Some(10));
    assert_eq!(index.get(&new).map(|object| object.pack_slot), Some(20));
    assert_eq!(index.updates.len(), 1);
    assert_eq!(index.len(), 3);

    index.remove(&second);
    index.remove(&new);
    assert!(index.get(&second).is_none());
    assert!(index.get(&new).is_none());
    assert_eq!(index.len(), 1);
}

#[tokio::test]
async fn publication_hint_primes_existing_ordinals_before_first_rebind() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut initial = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open initial writer");
    let original = GitPackLocatorRecord {
        pack_id: hash(1),
        committed_generation: 1,
        pack_index_hash: hash(11),
        object_count: 4_096,
        pack_size: 128,
    };
    let binding = initial
        .bind_packs(&[original])
        .await
        .expect("bind original")[0];
    let entries = (1..=4_096).map(generation_entry).collect::<Vec<_>>();
    initial
        .write_locations(binding, &entries)
        .await
        .expect("write original catalog");
    initial
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: original.pack_index_hash,
        })
        .await
        .expect("cover original catalog");
    initial.close().await.expect("close initial writer");

    let mut writer =
        GitObjectLocatorWriter::open_for_publication(Arc::clone(&store), "org/repo", 64)
            .await
            .expect("open planned publication writer");
    let replacement = GitPackLocatorRecord {
        pack_id: hash(2),
        committed_generation: 2,
        pack_index_hash: hash(12),
        object_count: 64,
        pack_size: 128,
    };
    let binding = writer
        .bind_packs(&[replacement])
        .await
        .expect("bind replacement")[0];
    writer
        .write_locations(binding, &[generation_entry(5_000)])
        .await
        .expect("write first replacement object");

    assert!(writer.existing_ordinals.is_some());
    writer.close().await.expect("close planned writer");
}

#[tokio::test]
async fn checkpoint_marker_put_retries_throttling() {
    let store = Arc::new(FailFirstPutStore::new());
    let store_handle: Arc<dyn ObjectStore> = store.clone();
    let mut writer = GitObjectLocatorWriter::open(store_handle, "org/repo")
        .await
        .expect("open writer");
    let pack = pack(1);
    let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write object");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: pack.pack_index_hash,
        })
        .await
        .expect("set coverage");
    let identity = writer.catalog_identity().expect("catalog identity");
    let marker_path = ObjectPath::from(super::super::catalog_checkpoint_marker_path(
        "org/repo",
        identity.catalog_digest,
    ));
    store.fail_next_put_at(&marker_path);

    writer.close().await.expect("close writer after retry");
    assert!(!store.fail_next_put.load(Ordering::Acquire));
    assert!(store.inner.head(&marker_path).await.is_ok());
}

#[test]
fn existing_object_lookup_scans_when_sst_amplification_dominates() {
    assert!(should_scan_existing_objects(12, 52, 14));
    assert!(should_scan_existing_objects(4, 52, 12));
    assert!(!should_scan_existing_objects(4, 52, 4));
    assert!(should_scan_existing_objects(
        1_024,
        EXISTING_LOOKUP_SCAN_SMALL_CATALOG_MAX_OBJECTS,
        EXISTING_LOOKUP_SCAN_MIN_SSTS,
    ));
    assert!(!should_scan_existing_objects(12, 52, 3));
    assert!(!should_scan_existing_objects(64, 100_000, 22));
}

#[tokio::test]
async fn spawned_point_lookup_preserves_request_order_and_missing_rows() {
    let ordinals = tokio::spawn(async {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let mut writer =
            GitObjectLocatorWriter::open_for_incremental_publication(store, "org/repo")
                .await
                .expect("open writer");
        let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
        writer
            .write_locations(binding, &[entry(1), entry(2)])
            .await
            .expect("write objects");
        let existing = writer
            .lookup_existing_objects(&[entry(2), entry(3), entry(1)])
            .await;
        writer.close().await.expect("close writer");
        existing
            .expect("point lookup")
            .into_iter()
            .map(|row| row.map(|object| object.ordinal))
            .collect::<Vec<_>>()
    })
    .await
    .expect("spawned writer completes");
    assert_eq!(ordinals, vec![Some(1), None, Some(0)]);
}

#[tokio::test]
async fn existing_object_scan_preserves_request_order_and_missing_rows() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer =
        GitObjectLocatorWriter::open_for_incremental_publication(Arc::clone(&store), "org/repo")
            .await
            .expect("open writer");

    for seed in 1..=4 {
        let binding = writer.bind_packs(&[pack(seed)]).await.expect("bind pack")[0];
        writer
            .write_locations(binding, &[entry(seed as u8)])
            .await
            .expect("write object");
    }
    // Flush the fourth object into the fourth immutable SST without
    // adding another catalog row. This forces the adaptive scan branch.
    writer
        .bind_packs(&[pack(5)])
        .await
        .expect("flush locator rows");

    let existing = writer
        .lookup_existing_objects(&[entry(4), entry(2), entry(5)])
        .await
        .expect("scan existing objects");
    assert_eq!(existing[0].map(|object| object.ordinal), Some(3));
    assert_eq!(existing[1].map(|object| object.ordinal), Some(1));
    assert!(existing[2].is_none());
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn pack_slot_is_durable_before_any_object_row_can_reference_it() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let bindings = writer.bind_packs(&[pack(1)]).await.expect("bind pack");
    assert_eq!(bindings[0].pack_slot, 1);
    writer.close().await.expect("close writer");

    let mut reopened = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("reopen writer");
    let bindings = reopened.bind_packs(&[pack(2)]).await.expect("bind second");
    assert_eq!(bindings[0].pack_slot, 2);
    reopened.close().await.expect("close reopened writer");
}

#[tokio::test]
async fn duplicate_oid_in_one_pack_batch_is_rejected_before_publication() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];

    let error = writer
        .write_locations(binding, &[entry(1), entry(1)])
        .await
        .expect_err("reject duplicate OID");

    assert!(error.to_string().contains("duplicate OID"));
    writer.close().await.expect("close writer");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "large-repository qualification stress"]
async fn thousand_incremental_publications_keep_layers_bounded_and_catalog_exact() {
    const PUBLICATIONS: u64 = 1_000;

    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let mut first_identity = None;
    for generation in 1..=PUBLICATIONS {
        let record = GitPackLocatorRecord {
            pack_id: hash(generation),
            committed_generation: generation,
            pack_index_hash: hash(10_000 + generation),
            object_count: 1,
            pack_size: 128,
        };
        let binding = writer.bind_packs(&[record]).await.expect("bind pack")[0];
        let rows_before = writer.stats.object_rows_written;
        writer
            .write_locations(binding, &[generation_entry(generation)])
            .await
            .expect("append one catalog object");
        writer
            .set_coverage(GitLocatorCoverage {
                generation,
                pack_index_hash: record.pack_index_hash,
            })
            .await
            .expect("advance catalog coverage");
        writer
            .publish_checkpoint()
            .await
            .expect("publish catalog checkpoint");
        assert_eq!(writer.stats.object_rows_written - rows_before, 1);
        first_identity.get_or_insert_with(|| writer.catalog_identity().expect("identity"));
    }

    let latest_identity = writer.catalog_identity().expect("latest identity");
    let stats = writer.catalog_stats().await.expect("catalog stats");
    let logarithmic_layer_bound = 4 * u64::from(u64::BITS - PUBLICATIONS.leading_zeros());
    assert_eq!(stats.object_count, PUBLICATIONS);
    assert!(
        stats.active_layers <= logarithmic_layer_bound,
        "{} active layers exceed logarithmic bound {logarithmic_layer_bound}",
        stats.active_layers
    );
    writer.close().await.expect("close writer");

    let first = crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        Arc::clone(&store),
        "org/repo",
        first_identity.expect("first identity"),
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open first checkpoint");
    assert_eq!(
        first.all_object_ids_and_close().await.expect("first IDs"),
        vec![generation_entry(1).oid]
    );

    let latest = crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        store,
        "org/repo",
        latest_identity,
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open latest checkpoint");
    let expected = (1..=PUBLICATIONS)
        .map(|generation| generation_entry(generation).oid)
        .collect::<Vec<_>>();
    assert_eq!(
        latest.all_object_ids_and_close().await.expect("latest IDs"),
        expected
    );
}

#[tokio::test]
async fn retained_pack_reuses_slot_without_rebinding_commit_evidence() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let original = pack(1);
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let original_binding = writer.bind_packs(&[original]).await.expect("bind pack")[0];
    writer.close().await.expect("close writer");

    let retained = GitPackLocatorRecord {
        committed_generation: 9,
        pack_index_hash: hash(99),
        ..original
    };
    let mut reopened = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("reopen writer");
    let retained_binding = reopened
        .bind_packs(&[retained])
        .await
        .expect("reuse retained pack")[0];

    assert_eq!(retained_binding, original_binding);
    reopened.close().await.expect("close reopened writer");
}

#[tokio::test]
async fn published_coverage_distinguishes_retained_rows_from_interrupted_bindings() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut initial = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open initial writer");
    let covered = initial.bind_packs(&[pack(1)]).await.expect("bind covered")[0];
    initial
        .write_locations(covered, &[entry(1)])
        .await
        .expect("write covered location");
    initial
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: hash(100),
        })
        .await
        .expect("set initial coverage");
    let published_identity = initial.catalog_identity().expect("published identity");
    assert!(initial.binding_has_covered_objects(covered));
    initial.close().await.expect("close initial writer");

    let mut interrupted = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open interrupted writer");
    let retained = interrupted
        .bind_packs(&[pack(1)])
        .await
        .expect("bind retained")[0];
    let uncovered = interrupted
        .bind_packs(&[pack(2)])
        .await
        .expect("bind uncovered")[0];
    interrupted
        .write_locations(uncovered, &[entry(2)])
        .await
        .expect("write interrupted object");
    assert!(interrupted.binding_has_covered_objects(retained));
    assert!(!interrupted.binding_has_covered_objects(uncovered));
    interrupted.close().await.expect("close interrupted writer");

    let reopened = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("reopen writer");
    assert!(reopened.binding_has_covered_objects(retained));
    assert!(!reopened.binding_has_covered_objects(uncovered));
    reopened.close().await.expect("close reopened writer");

    let published = crate::git_object_locator::GitObjectLocatorSession::open_for_catalog(
        store,
        "org/repo",
        published_identity,
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open published checkpoint");
    assert_eq!(
        published
            .all_object_ids_and_close()
            .await
            .expect("published IDs"),
        vec![entry(1).oid]
    );
}

#[tokio::test]
async fn sweep_preserves_locator_coverage_for_retained_pack() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let retained = writer.bind_packs(&[pack(1)]).await.expect("bind retained")[0];
    writer
        .write_locations(retained, &[entry(1)])
        .await
        .expect("write retained location");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: hash(100),
        })
        .await
        .expect("cover retained pack");

    let interrupted = writer
        .bind_packs(&[pack(2)])
        .await
        .expect("bind interrupted")[0];
    writer
        .write_locations(interrupted, &[entry(2)])
        .await
        .expect("write interrupted location");
    let sweep = writer
        .sweep_unreferenced(&HashSet::from([retained.pack_slot]))
        .await
        .expect("sweep interrupted pack");

    assert_eq!(sweep.pack_rows_deleted, 1);
    assert!(writer.binding_has_covered_objects(retained));
    assert!(!writer.binding_has_covered_objects(interrupted));
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn sweep_after_rewriting_all_objects_preserves_dense_catalog() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let original = writer.bind_packs(&[pack(1)]).await.expect("bind original")[0];
    writer
        .write_locations(original, &[entry(1)])
        .await
        .expect("write original location");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: hash(100),
        })
        .await
        .expect("cover original pack");
    writer
        .load_existing_ordinals()
        .await
        .expect("load existing ordinals before repack");

    let repacked = writer.bind_packs(&[pack(2)]).await.expect("bind repacked")[0];
    let mut moved = entry(1);
    moved.location.pack_offset = 24;
    moved.location.entry_len = 80;
    writer
        .write_locations(repacked, &[moved])
        .await
        .expect("write repacked location");
    let sweep = writer
        .sweep_unreferenced(&HashSet::from([repacked.pack_slot]))
        .await
        .expect("sweep original pack");

    assert_eq!(sweep.object_rows_deleted, 0);
    assert_eq!(sweep.object_rows_scanned, 0);
    assert_eq!(sweep.pack_rows_deleted, 1);
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: hash(101),
        })
        .await
        .expect("cover repacked pack");
    assert_eq!(
        writer
            .catalog_identity()
            .expect("catalog identity")
            .object_count,
        1
    );
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn retained_pack_location_wins_over_a_duplicate_oid() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let original = writer.bind_packs(&[pack(1)]).await.expect("bind original")[0];
    let duplicate = writer.bind_packs(&[pack(2)]).await.expect("bind duplicate")[0];
    let object = entry(1);
    writer
        .write_locations(original, &[object])
        .await
        .expect("write original location");
    let mut moved = object;
    moved.location.pack_offset = 24;
    moved.location.entry_len = 80;
    let retained = HashSet::from([original.pack_slot, duplicate.pack_slot]);
    writer
        .write_locations_preserving_retained(duplicate, &[moved], &retained)
        .await
        .expect("preserve original location");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: hash(101),
        })
        .await
        .expect("cover both packs");
    writer
        .publish_checkpoint()
        .await
        .expect("publish checkpoint");
    let identity = writer.catalog_identity().expect("catalog identity");
    writer.close().await.expect("close writer");

    let reader = super::super::GitObjectLocatorSession::open_for_catalog(
        store,
        "org/repo",
        identity,
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open catalog");
    let inventory = [original, duplicate]
        .into_iter()
        .map(|binding| {
            (
                binding.record.pack_id,
                GitPackInventoryEntry {
                    pack_id: binding.record.pack_id,
                    object_count: binding.record.object_count,
                    pack_size: binding.record.pack_size,
                },
            )
        })
        .collect();
    let lookups = reader
        .lookup_batch(&[object.oid], &inventory)
        .await
        .expect("lookup retained object");
    match lookups.as_slice() {
        [GitObjectLookup::Hit(locator)] => assert_eq!(
            (locator.pack_id, locator.location),
            (original.record.pack_id, object.location)
        ),
        other => panic!("expected one retained locator hit, got {other:?}"),
    }
    reader.close().await.expect("close reader");
}

#[tokio::test]
async fn interrupted_catalog_rebuild_replays_before_membership_ready() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut initial = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open initial writer");
    let original = initial.bind_packs(&[pack(1)]).await.expect("bind original")[0];
    initial
        .write_locations(original, &[entry(1)])
        .await
        .expect("write original location");
    initial
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: hash(100),
        })
        .await
        .expect("cover original pack");
    initial.close().await.expect("close initial writer");

    let mut interrupted = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open interrupted writer");
    let replacement = interrupted
        .bind_packs(&[pack(2)])
        .await
        .expect("bind replacement")[0];
    interrupted
        .write_locations(replacement, &[entry(2)])
        .await
        .expect("write replacement location");
    let sweep = interrupted
        .sweep_unreferenced(&HashSet::from([replacement.pack_slot]))
        .await
        .expect("sweep original pack");
    assert_eq!(sweep.object_rows_deleted, 1);
    interrupted
        .replace_object_catalog(&HashSet::from([replacement.pack_slot]))
        .await
        .expect("start catalog rebuild");
    assert!(!interrupted.pack_membership_index_ready);
    let error = interrupted
        .complete_object_catalog_rebuild()
        .await
        .expect_err("incomplete catalog rebuild must not become ready");
    assert!(error.to_string().contains("missing 1 objects"));
    interrupted
        .close()
        .await
        .expect("close interrupted rebuild");

    let mut resumed = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("reopen interrupted rebuild");
    assert!(!resumed.pack_membership_index_ready);
    resumed
        .write_locations(replacement, &[entry(2)])
        .await
        .expect("replay replacement location");
    let error = resumed
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: hash(101),
        })
        .await
        .expect_err("coverage must wait for membership completion");
    assert!(error.to_string().contains("rebuild completion"));
    let recovery = resumed
        .sweep_unreferenced(&HashSet::from([replacement.pack_slot]))
        .await
        .expect("recover rebuilding membership index");
    assert_eq!(recovery.object_rows_scanned, 1);
    resumed
        .complete_object_catalog_rebuild()
        .await
        .expect("complete catalog rebuild");
    resumed
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: hash(101),
        })
        .await
        .expect("cover replayed pack");
    let identity = resumed.catalog_identity().expect("replayed identity");
    resumed.close().await.expect("close resumed writer");

    let reader = super::super::GitObjectLocatorSession::open_for_catalog(
        store,
        "org/repo",
        identity,
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open replayed catalog");
    assert_eq!(
        reader.all_object_ids().await.expect("replayed object IDs"),
        vec![entry(2).oid]
    );
    reader.close().await.expect("close replayed reader");
}

#[tokio::test]
async fn rebound_pack_preserves_proven_object_metadata() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let original = writer.bind_packs(&[pack(1)]).await.expect("bind original")[0];
    let mut known = entry(1);
    known.metadata = GitObjectMetadata {
        kind: Some(GitObjectKind::Commit),
        logical_size: Some(128),
        delta_base_oid: Some([2; 20]),
    };
    writer
        .write_locations(original, &[known])
        .await
        .expect("write original location");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash: hash(100),
        })
        .await
        .expect("cover original pack");
    writer
        .publish_checkpoint()
        .await
        .expect("publish original checkpoint");

    let repacked = writer.bind_packs(&[pack(2)]).await.expect("bind repacked")[0];
    let mut moved = entry(1);
    moved.location.pack_offset = 24;
    moved.location.entry_len = 80;
    writer
        .write_locations(repacked, &[moved])
        .await
        .expect("write rebound location");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 2,
            pack_index_hash: hash(101),
        })
        .await
        .expect("cover rebound pack");
    writer
        .publish_checkpoint()
        .await
        .expect("publish rebound checkpoint");
    let identity = writer.catalog_identity().expect("rebound identity");
    writer.close().await.expect("close writer");

    let reader = super::super::GitObjectLocatorSession::open_for_catalog(
        store,
        "org/repo",
        identity,
        std::time::Duration::from_secs(60),
    )
    .await
    .expect("open rebound catalog");
    let inventory = SharedMap::from_iter([(
        repacked.record.pack_id,
        GitPackInventoryEntry {
            pack_id: repacked.record.pack_id,
            object_count: repacked.record.object_count,
            pack_size: repacked.record.pack_size,
        },
    )]);
    let lookups = reader
        .lookup_batch(&[known.oid], &inventory)
        .await
        .expect("lookup rebound object");
    match lookups.as_slice() {
        [GitObjectLookup::Hit(locator)] => assert_eq!(locator.metadata, known.metadata),
        other => panic!("expected one rebound locator hit, got {other:?}"),
    }
    reader.close().await.expect("close rebound reader");
}

#[tokio::test]
async fn checkpoints_publish_multiple_generations_without_closing_writer() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let first = writer.bind_packs(&[pack(1)]).await.expect("bind first")[0];
    writer
        .write_locations(first, &[entry(1)])
        .await
        .expect("write first");
    let first_coverage = GitLocatorCoverage {
        generation: 1,
        pack_index_hash: hash(100),
    };
    writer
        .set_coverage(first_coverage)
        .await
        .expect("cover first generation");
    writer
        .publish_checkpoint()
        .await
        .expect("publish first checkpoint");
    let first_identity = writer.catalog_identity().expect("first catalog identity");

    let first_reader = super::super::GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open first reader");
    assert_eq!(first_reader.coverage(), Some(first_coverage));
    first_reader.close().await.expect("close first reader");

    let second = writer.bind_packs(&[pack(2)]).await.expect("bind second")[0];
    writer
        .write_locations(second, &[entry(2)])
        .await
        .expect("write second");
    let second_coverage = GitLocatorCoverage {
        generation: 2,
        pack_index_hash: hash(200),
    };
    writer
        .set_coverage(second_coverage)
        .await
        .expect("cover second generation");
    writer
        .publish_checkpoint()
        .await
        .expect("publish second checkpoint");
    let second_identity = writer.catalog_identity().expect("second catalog identity");
    let stats = writer.catalog_stats().await.expect("catalog stats");
    assert_ne!(
        first_identity.catalog_digest,
        second_identity.catalog_digest
    );
    assert_eq!(stats.object_count, 2);
    assert_eq!(stats.checkpoints, 2);
    assert!(stats.active_layers > 0);
    assert!(stats.active_ssts >= stats.active_layers);
    assert!(stats.active_bytes > 0);
    assert!(writer.binding_has_covered_objects(first));
    assert!(writer.binding_has_covered_objects(second));
    let checkpoints = slatedb::admin::AdminBuilder::new(
        ObjectPath::from(git_object_locator_path("org/repo")),
        Arc::clone(&store),
    )
    .build()
    .list_checkpoints(None)
    .await
    .expect("list catalog checkpoints");
    let first_name = super::super::catalog_checkpoint_name(first_identity.catalog_digest);
    let second_name = super::super::catalog_checkpoint_name(second_identity.catalog_digest);
    assert!(checkpoints.iter().any(|checkpoint| {
        checkpoint.name.as_deref() == Some(first_name.as_str()) && checkpoint.expire_time.is_some()
    }));
    assert!(checkpoints.iter().any(|checkpoint| {
        checkpoint.name.as_deref() == Some(second_name.as_str()) && checkpoint.expire_time.is_none()
    }));
    let first_marker = ObjectPath::from(super::super::catalog_checkpoint_marker_path(
        "org/repo",
        first_identity.catalog_digest,
    ));
    let second_marker = ObjectPath::from(super::super::catalog_checkpoint_marker_path(
        "org/repo",
        second_identity.catalog_digest,
    ));
    assert!(matches!(
        store.head(&first_marker).await,
        Err(object_store::Error::NotFound { .. })
    ));
    assert!(store.head(&second_marker).await.is_ok());

    let second_reader = super::super::GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open second reader");
    assert_eq!(second_reader.coverage(), Some(second_coverage));
    assert_eq!(
        second_reader
            .all_object_ids()
            .await
            .expect("second objects"),
        vec![[1; 20], [2; 20]]
    );
    second_reader.close().await.expect("close second reader");

    let first_reader = super::super::GitObjectLocatorSession::open_for_catalog(
        Arc::clone(&store),
        "org/repo",
        first_identity,
        std::time::Duration::from_secs(1),
    )
    .await
    .expect("open exact first catalog");
    assert_eq!(
        first_reader.all_object_ids().await.expect("first objects"),
        vec![[1; 20]]
    );
    first_reader
        .close()
        .await
        .expect("close exact first reader");
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn locator_store_writes_only_zero_byte_fence_wal() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write location");
    writer.flush_objects().await.expect("flush objects");
    writer.close().await.expect("close writer");

    let prefix = ObjectPath::from("org/repo/git_object_catalog_db");
    let objects = store
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .expect("list locator objects");
    let wal_objects: Vec<_> = objects
        .iter()
        .filter(|meta| meta.location.as_ref().contains("/wal/"))
        .collect();
    assert_eq!(wal_objects.len(), 1, "locator objects: {objects:#?}");
    assert_eq!(wal_objects[0].size, 0);
}

#[tokio::test]
async fn interrupted_rows_do_not_advance_coverage_and_sweep_removes_stale_slot() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let bindings = writer
        .bind_packs(&[pack(1), pack(2)])
        .await
        .expect("bind packs");
    writer
        .write_locations(bindings[0], &[entry(1)])
        .await
        .expect("write first");
    writer
        .write_locations(bindings[1], &[entry(2)])
        .await
        .expect("write second");
    assert_eq!(writer.coverage(), None);

    let stats = writer
        .sweep_unreferenced(&HashSet::from([bindings[1].pack_slot]))
        .await
        .expect("sweep stale slot");
    assert_eq!(stats.object_rows_deleted, 1);
    assert_eq!(stats.pack_rows_deleted, 1);
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn sweep_skips_object_scan_when_every_binding_is_retained() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let bindings = writer
        .bind_packs(&[pack(1), pack(2)])
        .await
        .expect("bind packs");
    writer
        .write_locations(bindings[0], &[entry(1)])
        .await
        .expect("write first");
    writer
        .write_locations(bindings[1], &[entry(2)])
        .await
        .expect("write second");

    let stats = writer
        .sweep_unreferenced(&HashSet::from([
            bindings[0].pack_slot,
            bindings[1].pack_slot,
        ]))
        .await
        .expect("skip retained sweep");

    assert_eq!(stats, LocatorSweepStats::default());
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn stale_pack_sweep_uses_pack_membership_rows() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let bindings = writer
        .bind_packs(&[pack(1), pack(2)])
        .await
        .expect("bind packs");
    writer
        .write_locations(bindings[0], &[entry(1)])
        .await
        .expect("write retained location");
    writer
        .write_locations(bindings[1], &[entry(2)])
        .await
        .expect("write stale location");
    let stats = writer
        .sweep_unreferenced(&HashSet::from([bindings[0].pack_slot]))
        .await
        .expect("sweep stale pack");
    assert_eq!(stats.object_rows_scanned, 1);
    assert_eq!(stats.object_rows_deleted, 1);

    let stats = writer
        .sweep_unreferenced(&HashSet::from([bindings[0].pack_slot]))
        .await
        .expect("repeat stale sweep");
    assert_eq!(stats, LocatorSweepStats::default());
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn missing_pack_membership_marker_rebuilds_once() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
    writer.pack_membership_index_ready = false;
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write location");
    let mut marker_delete = slatedb::WriteBatch::new();
    marker_delete.delete(PACK_OBJECT_INDEX_MARKER_KEY);
    write_batch(&writer.db, marker_delete, "remove legacy membership marker")
        .await
        .expect("remove legacy membership marker");
    writer.writes_durable = false;
    writer
        .flush_objects()
        .await
        .expect("flush legacy marker removal");
    writer.close().await.expect("close legacy writer");

    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("reopen legacy writer");
    assert!(!writer.pack_membership_index_ready);

    let stats = writer
        .sweep_unreferenced(&HashSet::from([binding.pack_slot]))
        .await
        .expect("rebuild pack membership index");
    assert_eq!(stats.object_rows_scanned, 1);
    assert_eq!(stats.object_rows_deleted, 0);
    assert!(writer.pack_membership_index_ready);
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn coverage_is_flushed_after_objects_and_survives_reopen() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let coverage = GitLocatorCoverage {
        generation: 3,
        pack_index_hash: hash(9),
    };
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write location");
    writer.set_coverage(coverage).await.expect("set coverage");
    writer.close().await.expect("close writer");

    let reopened = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("reopen writer");
    assert_eq!(reopened.coverage(), Some(coverage));
    reopened.close().await.expect("close reopened writer");
}

#[tokio::test]
async fn coverage_batches_pending_object_rows_into_one_durability_flush() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let coverage = GitLocatorCoverage {
        generation: 3,
        pack_index_hash: hash(9),
    };
    let mut writer = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write location");
    let before_coverage = writer.stats.flushes;

    writer.set_coverage(coverage).await.expect("set coverage");

    assert_eq!(writer.stats.flushes, before_coverage + 1);
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn checkpoint_publishes_dirty_object_rows() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let pack = pack(1);
    let object = entry(1);
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[object])
        .await
        .expect("write location");
    writer
        .publish_checkpoint()
        .await
        .expect("publish checkpoint");

    let reader = super::super::GitObjectLocatorSession::open(store, "org/repo")
        .await
        .expect("open reader");
    let inventory = SharedMap::from_iter([(
        pack.pack_id,
        GitPackInventoryEntry {
            pack_id: pack.pack_id,
            object_count: pack.object_count,
            pack_size: pack.pack_size,
        },
    )]);
    assert!(matches!(
        reader.lookup_batch(&[object.oid], &inventory).await,
        Ok(lookups) if matches!(lookups.as_slice(), [GitObjectLookup::Hit(locator)] if locator.location == object.location)
    ));
    reader.close().await.expect("close reader");
    writer.close().await.expect("close writer");
}

#[tokio::test]
async fn clean_object_flush_is_not_repeated_before_coverage() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let mut writer = GitObjectLocatorWriter::open(store, "org/repo")
        .await
        .expect("open writer");
    let binding = writer.bind_packs(&[pack(1)]).await.expect("bind pack")[0];
    writer
        .write_locations(binding, &[entry(1)])
        .await
        .expect("write location");
    writer.flush_objects().await.expect("flush objects");
    let durable_flushes = writer.stats.flushes;

    writer.flush_objects().await.expect("repeat clean flush");
    assert_eq!(writer.stats.flushes, durable_flushes);
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 3,
            pack_index_hash: hash(9),
        })
        .await
        .expect("publish coverage");
    assert_eq!(writer.stats.flushes, durable_flushes + 1);
    writer.close().await.expect("close writer");
}
