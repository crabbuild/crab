use std::{
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};

use futures_util::future::join_all;
use object_store::{
    ObjectStoreExt as _,
    memory::InMemory,
    throttle::{ThrottleConfig, ThrottledStore},
};
use rand::{Rng as _, RngCore as _, SeedableRng as _, rngs::StdRng};
use tokio::time::Instant;

use super::*;
use crate::{PendingObjects, signed_read_tests::SigningProbe};

/// Five blocks and a short one.
const LENGTH: usize = 5 * BLOCK_BYTES as usize + 10_000;

struct Fixture {
    origin: Arc<InMemory>,
    slow: Arc<ThrottledStore<Arc<InMemory>>>,
    file: File,
    blocks: LocalBlocks,
    store: Store,
    path: Path,
    body: Bytes,
    reads: Arc<AtomicUsize>,
}

impl Fixture {
    async fn new(blocks: u64) -> Self {
        Self::with_delay(blocks, Duration::ZERO).await
    }

    /// Room for some blocks, and an origin that takes a while to answer.
    async fn with_delay(blocks: u64, delay: Duration) -> Self {
        let origin = Arc::new(InMemory::new());
        let slow = ThrottleConfig {
            wait_get_per_call: delay,
            ..Default::default()
        };
        let mut body = vec![0; LENGTH];
        StdRng::seed_from_u64(7).fill_bytes(&mut body);
        let body = Bytes::from(body);
        let path = Path::from("repo/v2/pack-layers/aa/object");
        origin.put(&path, body.clone().into()).await.unwrap();
        let file = tempfile::tempfile().unwrap();
        let blocks = LocalBlocks::new(file.try_clone().unwrap(), blocks * BLOCK_BYTES);
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reads);
        let slow = Arc::new(ThrottledStore::new(Arc::clone(&origin), slow));
        let store = Store::new(slow.clone())
            .with_target_identity([3; 32])
            .with_local_blocks(blocks.clone())
            .with_read_request_observer(Arc::new(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
            }));
        Self {
            origin,
            slow,
            file,
            blocks,
            store,
            path,
            body,
            reads,
        }
    }

    async fn read(&self, range: Range<u64>) -> Bytes {
        let read = self.store.range_get_immutable(&self.path, range);
        read.await.unwrap()
    }

    async fn read_block(&self, number: u64) {
        let start = number * BLOCK_BYTES;
        self.read(start..start + 1).await;
    }

    fn part(&self, range: Range<u64>) -> Bytes {
        self.body.slice(range.start as usize..range.end as usize)
    }

    async fn load_ahead(&self, range: Range<u64>) {
        let ranges = [(self.path.clone(), range)];
        self.store.load_local_blocks(&ranges).await;
    }

    /// Wait until the file has what was loaded, and tell how often the origin was read.
    async fn settled(&self) -> usize {
        let Blocks {
            loading,
            loading_ahead,
            ..
        } = self.blocks.0.as_ref();
        for loading in [loading, loading_ahead] {
            drop(loading.acquire_many(LOADING_BLOCKS as u32).await.unwrap());
        }
        self.reads.load(Ordering::Relaxed)
    }
}

#[tokio::test]
async fn a_small_read_brings_its_neighbours_along() {
    let fixture = Fixture::new(8).await;
    fixture.read(5_000..5_010).await;
    fixture.settled().await;
    let last = BLOCK_BYTES - 10..BLOCK_BYTES;
    assert_eq!(
        (fixture.read(last.clone()).await, fixture.settled().await),
        (fixture.part(last), 1)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_equal_the_origin_while_they_replace_each_others_blocks() {
    let fixture = Arc::new(Fixture::new(2).await);
    let readers = (0..8).map(|seed| {
        let fixture = Arc::clone(&fixture);
        tokio::spawn(async move {
            let mut random = StdRng::seed_from_u64(seed);
            for _ in 0..200 {
                let longest = [16, 9_000, 600_000][random.random_range(0..3)];
                let start = random.random_range(0..LENGTH as u64);
                let end = start + random.random_range(1..=longest);
                let range = start..end.min(LENGTH as u64);
                let expected = fixture.part(range.clone());
                assert!(fixture.read(range.clone()).await == expected, "{range:?}");
            }
        })
    });
    for reader in join_all(readers).await {
        reader.unwrap();
    }
}

#[tokio::test]
async fn a_damaged_copy_is_replaced_from_the_origin() {
    let fixture = Fixture::new(8).await;
    let range = 0..10_000;
    fixture.read(range.clone()).await;
    fixture.settled().await;
    write_all_at(&fixture.file, &[!fixture.body[9_000]], 9_000).unwrap();
    let mut reads = Vec::new();
    for _ in 0..2 {
        let is_right = fixture.read(range.clone()).await == fixture.part(range.clone());
        reads.push((is_right, fixture.settled().await));
    }
    assert_eq!(reads, [(true, 2), (true, 2)]);
}

/// A provider or a proxy can answer once with bytes that are not the object's.
#[tokio::test]
async fn bytes_that_fail_their_check_are_not_kept() {
    let fixture = Fixture::new(8).await;
    let wrong = Bytes::from(vec![0; LENGTH]);
    let origin = &fixture.origin;
    origin.put(&fixture.path, wrong.into()).await.unwrap();
    let expected = fixture.part(0..10);
    let check = |bytes: Bytes| {
        let is_right = bytes == expected;
        async move {
            let wrong = || StorageError::Internal("wrong bytes".into());
            is_right.then_some(()).ok_or_else(wrong)
        }
    };
    let read = || fixture.store.read_retained(&fixture.path, 0..10, check);
    let first = read().await;
    let body = fixture.body.clone();
    origin.put(&fixture.path, body.into()).await.unwrap();
    assert_eq!((first.is_err(), read().await.is_ok()), (true, true));
}

#[tokio::test]
async fn a_load_that_ran_during_a_failed_check_is_not_kept() {
    let fixture = Fixture::with_delay(8, Duration::from_millis(20)).await;
    let drop_copy = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        fixture.store.drop_local_blocks(&fixture.path, &(0..1));
    };
    tokio::join!(fixture.read(0..10), drop_copy);
    fixture.settled().await;
    fixture.read(0..10).await;
    assert_eq!(fixture.settled().await, 2);
}

#[tokio::test]
async fn a_block_that_is_read_again_outlives_a_scan() {
    let fixture = Fixture::new(3).await;
    for number in [0, 0, 1, 2, 3, 4, 0] {
        let start = number * BLOCK_BYTES;
        fixture.read(start..start + 10).await;
        fixture.settled().await;
    }
    assert_eq!(fixture.settled().await, 5);
}

#[tokio::test]
async fn a_long_read_loads_no_blocks() {
    let fixture = Fixture::new(8).await;
    fixture.read(0..LOADED_BYTES + 1).await;
    fixture.read(0..10).await;
    assert_eq!(fixture.settled().await, 2);
}

#[tokio::test]
async fn a_long_read_is_kept_for_a_caller_that_comes_back() {
    let fixture = Fixture::new(8).await;
    let usage = Arc::new(Usage {
        wants_copies: true,
        ..Default::default()
    });
    let store = fixture.store.clone().with_read_admission(usage);
    let long = 0..LOADED_BYTES + 1;
    let read = store.range_get_immutable(&fixture.path, long.clone());
    assert_eq!(read.await.unwrap(), fixture.part(long.clone()));
    fixture.settled().await;
    assert_eq!(
        (fixture.read(long.clone()).await, fixture.settled().await),
        (fixture.part(long), 1)
    );
}

#[tokio::test]
async fn a_load_ahead_leaves_nothing_to_its_readers() {
    let fixture = Fixture::new(24).await;
    // Whoever comes first gets blocks of its own, and the load brings the others.
    for number in 0..4 {
        fixture.read_block(number).await;
    }
    for _ in 0..2 {
        fixture.settled().await;
        fixture.load_ahead(0..LENGTH as u64).await;
    }
    let mut bytes = Vec::new();
    for start in (0..LENGTH as u64).step_by(100_000) {
        let end = (start + 100_000).min(LENGTH as u64);
        bytes.extend_from_slice(&fixture.read(start..end).await);
    }
    assert!(bytes == fixture.body);
    assert_eq!(fixture.settled().await, 5);
}

#[tokio::test]
async fn a_load_ahead_of_a_long_object_takes_several_requests() {
    let fixture = Fixture::new(4 * 70).await;
    let body = Bytes::from(vec![7; 70 * BLOCK_BYTES as usize]);
    let origin = &fixture.origin;
    origin.put(&fixture.path, body.into()).await.unwrap();
    fixture.load_ahead(0..70 * BLOCK_BYTES).await;
    let reads = fixture.settled().await;
    let last = 70 * BLOCK_BYTES - 5..70 * BLOCK_BYTES;
    assert_eq!(
        (reads, fixture.read(last).await, fixture.settled().await),
        (3, Bytes::from(vec![7; 5]), 3)
    );
}

/// A signed request would refuse blocks that the end of the object cuts short.
#[tokio::test]
async fn a_load_ahead_of_the_last_blocks_is_not_signed() {
    let fixture = Fixture::new(4 * LONGEST_LOAD).await;
    let end = LONGEST_LOAD * BLOCK_BYTES - 5;
    let body = Bytes::from(vec![7; end as usize]);
    let origin = &fixture.origin;
    origin.put(&fixture.path, body.into()).await.unwrap();
    let signer = Arc::new(SigningProbe::default());
    let store = fixture.store.clone().with_signer(signer);
    let ranges = [(fixture.path.clone(), 0..end)];
    store.load_local_blocks(&ranges).await;
    let reads = fixture.settled().await;
    let last = fixture.read(end - 5..end).await;
    assert_eq!(
        (reads, last, fixture.settled().await),
        (1, Bytes::from(vec![7; 5]), 1)
    );
}

#[tokio::test]
async fn a_load_ahead_leaves_out_what_would_replace_most_blocks() {
    let fixture = Fixture::new(23).await;
    let last = 4 * BLOCK_BYTES..5 * BLOCK_BYTES;
    let ranges = [0..1, 0..LENGTH as u64, last].map(|range| (fixture.path.clone(), range));
    fixture.store.load_local_blocks(&ranges).await;
    assert_eq!(
        (fixture.settled().await, fixture.blocks.room()),
        (2, 21 * BLOCK_BYTES)
    );
}

#[tokio::test(start_paused = true)]
async fn a_small_read_joins_a_load_ahead() {
    let fixture = Fixture::with_delay(24, Duration::from_millis(20)).await;
    let wanted = BLOCK_BYTES + 5..BLOCK_BYTES + 10;
    let read = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        fixture.read(wanted.clone()).await
    };
    let ((), bytes) = tokio::join!(fixture.load_ahead(0..LENGTH as u64), read);
    assert_eq!(
        (bytes, fixture.settled().await),
        (fixture.part(wanted.clone()), 1)
    );
}

#[tokio::test(start_paused = true)]
async fn a_small_read_leaves_a_load_ahead_that_stalls() {
    let fixture = Fixture::with_delay(24, Duration::MAX).await;
    let read = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let slow = &fixture.slow;
        slow.config_mut(|config| config.wait_get_per_call = Duration::ZERO);
        fixture.read(0..10).await
    };
    let started = Instant::now();
    let ((), bytes) = tokio::join!(fixture.load_ahead(0..LENGTH as u64), read);
    assert_eq!(
        (bytes, started.elapsed()),
        (fixture.part(0..10), LOAD_AHEAD_TIMEOUT)
    );
}

#[tokio::test]
async fn a_load_ahead_that_fails_ends_the_others() {
    let fixture = Fixture::new(4 * 70).await;
    fixture.origin.delete(&fixture.path).await.unwrap();
    fixture.load_ahead(0..70 * BLOCK_BYTES).await;
    assert_eq!(fixture.settled().await, 1);
}

#[tokio::test(start_paused = true)]
async fn a_reader_takes_over_only_its_range_of_a_cancelled_load() {
    let fixture = Fixture::with_delay(24, Duration::from_millis(50)).await;
    let load = fixture.load_ahead(0..LENGTH as u64);
    let load = tokio::time::timeout(Duration::from_millis(10), load);
    let wanted = BLOCK_BYTES + 5..BLOCK_BYTES + 10;
    let read = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        fixture.read(wanted.clone()).await
    };
    let (load, bytes) = tokio::join!(load, read);
    assert_eq!(
        (load.is_err(), bytes, fixture.settled().await),
        (true, fixture.part(wanted.clone()), 2)
    );
    assert_eq!(fixture.blocks.room(), 24 * BLOCK_BYTES);
}

#[tokio::test]
async fn a_load_ahead_leaves_a_few_missing_blocks_to_readers() {
    let fixture = Fixture::new(24).await;
    for number in 1..5 {
        fixture.read_block(number).await;
    }
    let reads = fixture.settled().await;
    fixture.load_ahead(0..LENGTH as u64).await;
    assert_eq!(fixture.settled().await, reads);
}

#[tokio::test(start_paused = true)]
async fn loads_ahead_take_no_room_from_readers() {
    let fixture = Fixture::new(24).await;
    let others = &fixture.blocks.0.loading_ahead;
    let others = others.acquire_many(LOADING_BLOCKS as u32).await.unwrap();
    let load = tokio::time::timeout(
        Duration::from_millis(20),
        fixture.load_ahead(0..LENGTH as u64),
    );
    let (load, bytes) = tokio::join!(load, fixture.read(0..10));
    drop(others);
    assert_eq!(
        (load.is_err(), bytes, fixture.settled().await),
        (true, fixture.part(0..10), 1)
    );
    // The reader had room for a whole block, so it kept one.
    assert_eq!(fixture.blocks.room(), 23 * BLOCK_BYTES);
}

#[tokio::test]
async fn an_uploaded_body_needs_no_read() {
    let fixture = Fixture::new(24).await;
    let Fixture {
        store, path, body, ..
    } = &fixture;
    store.retain_local_blocks(path, body).await;
    let whole = 0..LENGTH as u64;
    assert_eq!(
        (fixture.read(whole).await, fixture.settled().await),
        (body.clone(), 0)
    );
}

#[test]
fn a_verified_capsule_can_publish_while_the_disk_worker_is_busy() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let fixture = Fixture::new(8).await;
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || wait.blocking_recv());
        let path = Path::from("repo/v2/capsules/first");
        let bytes = Bytes::from_static(b"one");
        let put = fixture.store.put_direct_capsule(&path, bytes.clone());
        let result = tokio::time::timeout(Duration::from_secs(2), put).await;
        drop(release);
        let _ = busy.await.unwrap();
        assert!(result.unwrap().unwrap());
        assert_eq!(
            fixture
                .origin
                .get(&path)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap(),
            bytes
        );
        fixture.settled().await;
        assert_eq!(fixture.blocks.room(), 7 * BLOCK_BYTES);
    });
}

#[tokio::test(start_paused = true)]
async fn a_capsule_skips_the_disk_copy_when_read_ahead_is_full() {
    let fixture = Fixture::new(8).await;
    let ahead = &fixture.blocks.0.loading_ahead;
    let full = ahead.acquire_many(LOADING_BLOCKS as u32).await.unwrap();
    let path = Path::from("repo/v2/capsules/second");
    let bytes = Bytes::from_static(b"two");
    let put = fixture.store.put_direct_capsule(&path, bytes);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), put)
            .await
            .unwrap()
            .unwrap()
    );
    drop(full);
    fixture.settled().await;
    assert_eq!(fixture.blocks.room(), 8 * BLOCK_BYTES);
}

#[tokio::test]
async fn an_uploaded_body_never_replaces_most_blocks() {
    let fixture = Fixture::new(16).await;
    let Fixture {
        store, path, body, ..
    } = &fixture;
    store.retain_local_blocks(path, body).await;
    assert_eq!(fixture.blocks.room(), 16 * BLOCK_BYTES);
}

#[tokio::test]
async fn readers_of_one_block_share_its_load() {
    let fixture = Fixture::with_delay(8, Duration::from_millis(20)).await;
    let starts = (0..100).map(|number| number * 100);
    join_all(starts.map(|start| fixture.read(start..start + 10))).await;
    assert_eq!(fixture.settled().await, 1);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_reader_takes_over_a_cancelled_load() {
    let fixture = Fixture::with_delay(8, Duration::from_millis(50)).await;
    let cancelled = tokio::time::timeout(Duration::from_millis(5), fixture.read(0..10));
    let (cancelled, bytes) = tokio::join!(cancelled, fixture.read(10..20));
    assert_eq!(
        (cancelled.is_err(), bytes, fixture.settled().await),
        (true, fixture.part(10..20), 2)
    );
}

#[tokio::test]
async fn more_loads_than_memory_allows_read_their_own_ranges() {
    let fixture = Fixture::new(8).await;
    let loading = &fixture.blocks.0.loading;
    let others = loading.acquire_many(LOADING_BLOCKS as u32).await.unwrap();
    let bytes = fixture.read(0..10).await;
    drop(others);
    assert_eq!(
        (bytes, fixture.blocks.room()),
        (fixture.part(0..10), 8 * BLOCK_BYTES)
    );
}

#[tokio::test]
async fn stores_without_a_proven_origin_bypass_the_copies() {
    let fixture = Fixture::new(8).await;
    let Fixture { store, path, .. } = &fixture;
    fixture.read(0..10).await;
    let copied = fixture.settled().await;
    let routed = store.clone().with_staging_writes("repo/v2".into());
    let strict = store.clone().without_cdn_route();
    for store in [routed, strict] {
        store.range_get_immutable(path, 0..10).await.unwrap();
    }
    assert_eq!(fixture.settled().await, copied + 2);
}

#[tokio::test]
async fn a_pending_object_comes_before_its_copy() {
    let fixture = Fixture::new(8).await;
    fixture.read(0..4).await;
    fixture.settled().await;
    let pending = PendingObjects::default();
    let accepted = Bytes::from_static(b"accepted");
    pending.insert(&fixture.path, accepted).await.unwrap();
    let store = fixture.store.clone().with_pending_objects(pending);
    let bytes = store.range_get_immutable(&fixture.path, 0..4).await;
    assert_eq!(bytes.unwrap(), "acce");
}

#[tokio::test]
async fn a_range_past_the_end_reads_like_one_of_the_origin() {
    let fixture = Fixture::new(8).await;
    let (store, path) = (&fixture.store, &fixture.path);
    let past = LENGTH as u64 - 5..LENGTH as u64 + 5;
    let mut answers = Vec::new();
    for _ in 0..2 {
        answers.push(store.range_get_immutable(path, past.clone()).await.ok());
        fixture.settled().await;
    }
    let expected = store.range_get(path, past).await.ok();
    assert_eq!(answers, [expected.clone(), expected]);
}

#[derive(Default)]
struct Usage {
    cancellation: CancellationToken,
    requests: AtomicU64,
    bytes: AtomicU64,
    wants_copies: bool,
}

#[async_trait::async_trait]
impl ReadAdmission for Usage {
    fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    async fn request(&self) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn bytes(
        &self,
        bytes: u64,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }

    fn wants_copies(&self) -> bool {
        self.wants_copies
    }
}

#[tokio::test]
async fn readers_pay_for_requests_and_for_their_own_bytes() {
    let fixture = Fixture::new(8).await;
    let usage = Arc::new(Usage::default());
    let store = fixture.store.clone().with_read_admission(usage.clone());
    for range in [0..10, 20..25] {
        let read = store.range_get_immutable(&fixture.path, range);
        read.await.unwrap();
        fixture.settled().await;
    }
    let used = [&usage.requests, &usage.bytes].map(|used| used.load(Ordering::Relaxed));
    assert_eq!(used, [1, 15]);
}

#[tokio::test]
async fn a_cancelled_operation_gets_no_copy() {
    let fixture = Fixture::new(8).await;
    fixture.read(0..10).await;
    fixture.settled().await;
    let usage = Arc::new(Usage::default());
    usage.cancellation.cancel();
    let store = fixture.store.clone().with_read_admission(usage);
    let read = store.range_get_immutable(&fixture.path, 0..10).await;
    assert!(matches!(read, Err(StorageError::Cancelled)));
}

#[tokio::test]
async fn an_observer_sees_the_requests_of_loads() {
    #[derive(Default)]
    struct Ranges(AtomicUsize);
    impl crate::StorageObserver for Ranges {
        fn started(&self, operation: crate::StorageOperation) {
            let is_range = operation == crate::StorageOperation::Range;
            self.0.fetch_add(is_range.into(), Ordering::Relaxed);
        }

        fn finished(&self, _: crate::StorageObservation) {}
    }
    let fixture = Fixture::new(8).await;
    let ranges = Arc::new(Ranges::default());
    let store = fixture.store.clone().with_storage_observer(ranges.clone());
    store
        .range_get_immutable(&fixture.path, 0..10)
        .await
        .unwrap();
    assert_eq!(ranges.0.load(Ordering::Relaxed), 1);
}
