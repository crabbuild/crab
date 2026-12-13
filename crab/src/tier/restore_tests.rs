use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;

// ── Mock RestoreBackend ─────────────────────────────────────────

/// A configurable mock backend that returns a sequence of states
/// for each `state()` call and tracks `restore()` invocations.
struct MockBackend {
    states: Mutex<Vec<RestoreState>>,
    restore_count: AtomicU32,
    supported_tiers_fn: Box<dyn Fn(&StorageClass) -> &'static [RestoreTier] + Send + Sync>,
}

struct BlockingAfterRestoreBackend {
    state_calls: AtomicU32,
    restore_count: AtomicU32,
    blocked_state_entered: tokio::sync::Notify,
}

impl MockBackend {
    fn new(states: Vec<RestoreState>) -> Self {
        Self {
            states: Mutex::new(states),
            restore_count: AtomicU32::new(0),
            supported_tiers_fn: Box::new(|_| &[RestoreTier::Standard, RestoreTier::Bulk]),
        }
    }

    fn with_supported_tiers(
        mut self,
        f: impl Fn(&StorageClass) -> &'static [RestoreTier] + Send + Sync + 'static,
    ) -> Self {
        self.supported_tiers_fn = Box::new(f);
        self
    }

    fn restore_count(&self) -> u32 {
        self.restore_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl RestoreBackend for MockBackend {
    async fn restore(
        &self,
        _path: &ObjectPath,
        _tier: RestoreTier,
        _duration: Duration,
    ) -> Result<RestoreHandle> {
        self.restore_count.fetch_add(1, Ordering::SeqCst);
        Ok(RestoreHandle {
            id: "mock-restore-id".into(),
        })
    }

    async fn state(&self, _path: &ObjectPath) -> Result<RestoreState> {
        let mut states = self.states.lock().unwrap();
        if states.is_empty() {
            Ok(RestoreState::Ready)
        } else {
            Ok(states.remove(0))
        }
    }

    fn supported_tiers(&self, class: &StorageClass) -> &'static [RestoreTier] {
        (self.supported_tiers_fn)(class)
    }
}

impl BlockingAfterRestoreBackend {
    fn new() -> Self {
        Self {
            state_calls: AtomicU32::new(0),
            restore_count: AtomicU32::new(0),
            blocked_state_entered: tokio::sync::Notify::new(),
        }
    }

    fn restore_count(&self) -> u32 {
        self.restore_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl RestoreBackend for BlockingAfterRestoreBackend {
    async fn restore(
        &self,
        _path: &ObjectPath,
        _tier: RestoreTier,
        _duration: Duration,
    ) -> Result<RestoreHandle> {
        self.restore_count.fetch_add(1, Ordering::SeqCst);
        Ok(RestoreHandle {
            id: "mock-restore-id".into(),
        })
    }

    async fn state(&self, _path: &ObjectPath) -> Result<RestoreState> {
        match self.state_calls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(RestoreState::NotRequested),
            1 => {
                self.blocked_state_entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!("blocked state call should be aborted")
            }
            2 => Ok(RestoreState::InProgress {
                started_at: "2026-01-01T00:00:00Z".into(),
                expected_ready_at: "2026-01-01T06:00:00Z".into(),
            }),
            _ => Ok(RestoreState::Ready),
        }
    }

    fn supported_tiers(&self, _class: &StorageClass) -> &'static [RestoreTier] {
        &[RestoreTier::Standard, RestoreTier::Bulk]
    }
}

fn make_orchestrator(
    backend: Arc<MockBackend>,
    max_concurrency: u32,
    timeout: Duration,
) -> RestoreOrchestrator {
    RestoreOrchestrator::new(backend as Arc<dyn RestoreBackend>, max_concurrency, timeout)
}

// ── State machine: Ready → returns immediately ──────────────────

#[tokio::test(start_paused = true)]
async fn ready_returns_immediately() {
    let backend = Arc::new(MockBackend::new(vec![RestoreState::Ready]));
    let orch = make_orchestrator(backend, 16, Duration::from_secs(3600));

    let result = orch.ensure_warm(&"obj/ready".into()).await.unwrap();
    assert_eq!(result, RestoreState::Ready);
}

// ── State machine: NotRequested → restore → poll → Ready ────────

#[tokio::test(start_paused = true)]
async fn not_requested_issues_restore_then_polls_to_ready() {
    let backend = Arc::new(MockBackend::new(vec![
        RestoreState::NotRequested,
        // After restore is issued, poll sees InProgress then Ready.
        RestoreState::InProgress {
            started_at: "2026-01-01T00:00:00Z".into(),
            expected_ready_at: "2026-01-01T06:00:00Z".into(),
        },
        RestoreState::Ready,
    ]));
    let backend_ref = Arc::clone(&backend);
    let orch = make_orchestrator(backend, 16, Duration::from_secs(3600));

    let result = orch.ensure_warm(&"obj/cold".into()).await.unwrap();
    assert_eq!(result, RestoreState::Ready);
    assert_eq!(backend_ref.restore_count(), 1);
    // After Ready, the active map entry is cleaned up.
    assert!(orch.active.is_empty());
}

// ── State machine: InProgress → poll → Ready ────────────────────

#[tokio::test(start_paused = true)]
async fn in_progress_polls_until_ready() {
    let backend = Arc::new(MockBackend::new(vec![
        RestoreState::InProgress {
            started_at: "2026-01-01T00:00:00Z".into(),
            expected_ready_at: "2026-01-01T06:00:00Z".into(),
        },
        // Two polls of InProgress, then Ready.
        RestoreState::InProgress {
            started_at: "2026-01-01T00:00:00Z".into(),
            expected_ready_at: "2026-01-01T06:00:00Z".into(),
        },
        RestoreState::Ready,
    ]));
    let backend_ref = Arc::clone(&backend);
    let orch = make_orchestrator(backend, 16, Duration::from_secs(3600));

    let result = orch.ensure_warm(&"obj/restoring".into()).await.unwrap();
    assert_eq!(result, RestoreState::Ready);
    // No restore calls — object was already in progress.
    assert_eq!(backend_ref.restore_count(), 0);
}

// ── State machine: Failed retryable → retry → Ready ─────────────

#[tokio::test(start_paused = true)]
async fn failed_retryable_retries_then_succeeds() {
    let backend = Arc::new(MockBackend::new(vec![
        RestoreState::Failed {
            retryable: true,
            reason: "transient provider error".into(),
        },
        // After retry restore is issued, poll returns Ready.
        RestoreState::Ready,
    ]));
    let backend_ref = Arc::clone(&backend);
    let orch = make_orchestrator(backend, 16, Duration::from_secs(3600));

    let result = orch.ensure_warm(&"obj/failed".into()).await.unwrap();
    assert_eq!(result, RestoreState::Ready);
    assert_eq!(backend_ref.restore_count(), 1);
}

// ── State machine: Failed non-retryable → propagates error ──────

#[tokio::test(start_paused = true)]
async fn failed_non_retryable_propagates_error() {
    let backend = Arc::new(MockBackend::new(vec![RestoreState::Failed {
        retryable: false,
        reason: "permanent failure".into(),
    }]));
    let orch = make_orchestrator(backend, 16, Duration::from_secs(3600));

    let result = orch.ensure_warm(&"obj/perm-fail".into()).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        CrabError::ArchiveRestoreRequired { .. }
    ));
}

// ── Drop-safety: dropping future mid-poll doesn't cancel restore ─

#[tokio::test(start_paused = true)]
async fn drop_safety_restore_persists_after_future_drop() {
    let backend = Arc::new(BlockingAfterRestoreBackend::new());
    let backend_ref = Arc::clone(&backend);

    let orch = Arc::new(RestoreOrchestrator::new(
        backend as Arc<dyn RestoreBackend>,
        16,
        Duration::from_secs(3600),
    ));

    let path: ObjectPath = "obj/drop-test".into();

    let orch_clone = Arc::clone(&orch);
    let path_clone = path.clone();
    let blocked_state = backend_ref.blocked_state_entered.notified();
    tokio::pin!(blocked_state);
    let task = tokio::spawn(async move { orch_clone.ensure_warm(&path_clone).await });

    while !orch.active.contains_key(&path) {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(BACKOFF_INITIAL).await;
    blocked_state.await;

    // The restore was issued.
    assert_eq!(backend_ref.restore_count(), 1);

    // The active map still has the entry — drop-safety.
    assert!(orch.active.contains_key(&path));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(orch.active.contains_key(&path));

    // A second call observes InProgress and polls to Ready.
    let result = orch.ensure_warm(&path).await.unwrap();
    assert_eq!(result, RestoreState::Ready);

    // No additional restore calls — the existing one was reused.
    assert_eq!(backend_ref.restore_count(), 1);
}

// ── Supported-tier matrix ───────────────────────────────────────

#[test]
fn expedited_on_deep_archive_returns_unsupported() {
    let backend = MockBackend::new(vec![]).with_supported_tiers(|class| match class {
        StorageClass::S3GlacierDeepArchive => &[RestoreTier::Standard, RestoreTier::Bulk],
        StorageClass::S3GlacierFlexibleRetrieval => &[
            RestoreTier::Expedited,
            RestoreTier::Standard,
            RestoreTier::Bulk,
        ],
        _ => &[],
    });

    let result = validate_restore_tier(
        &backend,
        &StorageClass::S3GlacierDeepArchive,
        RestoreTier::Expedited,
    );
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        CrabError::RestoreTierUnsupported { .. }
    ));
}

#[test]
fn bulk_on_azure_archive_returns_unsupported() {
    let backend = MockBackend::new(vec![]).with_supported_tiers(|class| match class {
        StorageClass::AzureArchive => &[RestoreTier::High, RestoreTier::Standard],
        _ => &[],
    });

    let result = validate_restore_tier(&backend, &StorageClass::AzureArchive, RestoreTier::Bulk);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        CrabError::RestoreTierUnsupported { .. }
    ));
}

#[test]
fn standard_on_deep_archive_is_valid() {
    let backend = MockBackend::new(vec![]).with_supported_tiers(|class| match class {
        StorageClass::S3GlacierDeepArchive => &[RestoreTier::Standard, RestoreTier::Bulk],
        _ => &[],
    });

    assert!(
        validate_restore_tier(
            &backend,
            &StorageClass::S3GlacierDeepArchive,
            RestoreTier::Standard,
        )
        .is_ok()
    );
}

#[test]
fn standard_on_azure_archive_is_valid() {
    let backend = MockBackend::new(vec![]).with_supported_tiers(|class| match class {
        StorageClass::AzureArchive => &[RestoreTier::High, RestoreTier::Standard],
        _ => &[],
    });

    assert!(
        validate_restore_tier(&backend, &StorageClass::AzureArchive, RestoreTier::Standard,)
            .is_ok()
    );
}

#[test]
fn expedited_on_glacier_flexible_is_valid() {
    let backend = MockBackend::new(vec![]).with_supported_tiers(|class| match class {
        StorageClass::S3GlacierFlexibleRetrieval => &[
            RestoreTier::Expedited,
            RestoreTier::Standard,
            RestoreTier::Bulk,
        ],
        _ => &[],
    });

    assert!(
        validate_restore_tier(
            &backend,
            &StorageClass::S3GlacierFlexibleRetrieval,
            RestoreTier::Expedited,
        )
        .is_ok()
    );
}

// ── Batch: multiple paths submitted under concurrency cap ────────

#[tokio::test(start_paused = true)]
async fn batch_processes_multiple_paths() {
    let backend = Arc::new(MockBackend::new(vec![
        RestoreState::Ready,
        RestoreState::Ready,
        RestoreState::Ready,
    ]));
    let orch = make_orchestrator(backend, 2, Duration::from_secs(3600));

    let paths: Vec<ObjectPath> = vec!["obj/a".into(), "obj/b".into(), "obj/c".into()];
    let results = orch.ensure_warm_batch(&paths).await.unwrap();

    assert_eq!(results.len(), 3);
    for r in &results {
        assert_eq!(*r, RestoreState::Ready);
    }
}

// ── Backoff helper tests ────────────────────────────────────────

#[test]
fn advance_backoff_applies_multiplier() {
    let next = advance_backoff(Duration::from_secs(30));
    assert_eq!(next, Duration::from_secs(45)); // 30 * 3/2 = 45
}

#[test]
fn advance_backoff_respects_cap() {
    let next = advance_backoff(Duration::from_secs(500));
    // 500 * 3/2 = 750, but cap is 600.
    assert_eq!(next, BACKOFF_CAP);
}

#[test]
fn full_jitter_within_bounds() {
    for _ in 0..100 {
        let d = full_jitter(Duration::from_secs(10));
        assert!(d <= Duration::from_secs(10));
    }
}

#[test]
fn full_jitter_zero_returns_zero() {
    assert_eq!(full_jitter(Duration::ZERO), Duration::ZERO);
}

// ── Timeout test ────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn timeout_returns_archive_restore_timeout() {
    let mut states = Vec::new();
    for _ in 0..1000 {
        states.push(RestoreState::InProgress {
            started_at: "2026-01-01T00:00:00Z".into(),
            expected_ready_at: "2026-01-01T06:00:00Z".into(),
        });
    }
    let backend = Arc::new(MockBackend::new(states));
    let orch = make_orchestrator(backend, 16, Duration::from_secs(60));

    let result = orch.ensure_warm(&"obj/stuck".into()).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        CrabError::ArchiveRestoreTimeout { .. }
    ));
}
