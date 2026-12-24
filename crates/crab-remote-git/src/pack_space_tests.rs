use super::*;

/// Disk space that counts what responses hold.
pub(crate) struct Disk {
    directory: TempDir,
    capacity: u64,
    used: AtomicU64,
}

impl Disk {
    pub(crate) fn new(capacity: u64) -> Arc<Self> {
        Arc::new(Self {
            directory: tempfile::tempdir().unwrap(),
            capacity,
            used: AtomicU64::new(0),
        })
    }

    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    fn response(self: &Arc<Self>) -> ResponseSpace {
        ResponseSpace::new(Some(Arc::clone(self) as Arc<dyn PackSpace>))
    }
}

impl PackSpace for Disk {
    fn directory(&self) -> &Path {
        self.directory.path()
    }

    fn capacity(&self) -> u64 {
        self.capacity
    }

    fn try_acquire(&self, bytes: u64) -> bool {
        let fits = |used: u64| Some(used + bytes).filter(|used| *used <= self.capacity);
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, fits)
            .is_ok()
    }

    fn release(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::AcqRel);
    }
}

#[tokio::test(start_paused = true)]
async fn a_response_waits_until_another_returns_its_space() {
    let disk = Disk::new(100);
    let cancel = CancellationToken::new();
    let first = disk.response();
    first.grow_to(80, &cancel).await.unwrap();
    let second = disk.response();
    let mut waiting = Box::pin(second.grow_to(50, &cancel));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    // The finished pack is smaller than what its sources and itself needed.
    first.shrink_to(50);
    waiting.await.unwrap();
    assert_eq!(disk.used(), 100);
    drop(first);
    drop(second);
    assert_eq!(disk.used(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_response_gives_up_when_nothing_becomes_free() {
    let disk = Disk::new(100);
    let cancel = CancellationToken::new();
    let first = disk.response();
    first.grow_to(80, &cancel).await.unwrap();
    let second = disk.response();
    second.grow_to(20, &cancel).await.unwrap();
    let started = Instant::now();
    let error = second.grow_to(21, &cancel).await.unwrap_err();
    assert!(matches!(error, Error::ResponseSpaceBusy), "{error}");
    assert!(started.elapsed() >= LONGEST_WAIT);
    assert_eq!(disk.used(), 100);
}

#[tokio::test(start_paused = true)]
async fn a_response_larger_than_the_disk_fails_at_once() {
    let disk = Disk::new(100);
    let response = disk.response();
    let cancel = CancellationToken::new();
    response.grow_to(60, &cancel).await.unwrap();
    let started = Instant::now();
    let error = response.grow_to(101, &cancel).await.unwrap_err();
    assert!(matches!(error, Error::LimitExceeded { .. }), "{error}");
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_response_stops_waiting() {
    let disk = Disk::new(100);
    let cancel = CancellationToken::new();
    let first = disk.response();
    first.grow_to(100, &cancel).await.unwrap();
    let second = disk.response();
    let waiting = second.grow_to(1, &cancel);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    cancel.cancel();
    assert!(matches!(waiting.await, Err(Error::Cancelled)));
    assert_eq!(disk.used(), 100);
}

#[tokio::test]
async fn space_is_free_only_after_the_last_clone_dropped() {
    let disk = Disk::new(100);
    let response = disk.response();
    response
        .grow_to(10, &CancellationToken::new())
        .await
        .unwrap();
    let worker = response.clone();
    drop(response);
    assert_eq!(disk.used(), 10);
    drop(worker);
    assert_eq!(disk.used(), 0);
}
