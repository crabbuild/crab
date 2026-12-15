use super::*;
use crate::core::error::CrabError;
use tokio_util::sync::CancellationToken;

// --- Mock recovery store ---

struct MockRecoveryStore {
    markers: Vec<InflightMarker>,
    /// Push IDs whose uploads are already committed (HEAD returns true).
    committed: std::collections::HashSet<String>,
    cleaned: std::sync::Mutex<Vec<String>>,
    retried: std::sync::Mutex<Vec<String>>,
}

impl MockRecoveryStore {
    fn new(markers: Vec<InflightMarker>) -> Self {
        Self {
            markers,
            committed: std::collections::HashSet::new(),
            cleaned: std::sync::Mutex::new(Vec::new()),
            retried: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn with_committed(mut self, ids: &[&str]) -> Self {
        for id in ids {
            self.committed.insert(id.to_string());
        }
        self
    }
}

impl RecoveryStore for MockRecoveryStore {
    fn list_inflight_markers(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<InflightMarker>>> + Send + '_>>
    {
        let markers = self.markers.clone();
        Box::pin(async move { Ok(markers) })
    }

    fn clean_marker(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.cleaned.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }

    fn check_upload_exists(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let exists = self.committed.contains(push_id);
        Box::pin(async move { Ok(exists) })
    }

    fn retry_upload(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.retried.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }
}

// --- Mock post-ref cleaner ---

struct MockPostRefCleaner {
    staging_moved: std::sync::Mutex<Vec<String>>,
    shards_installed: std::sync::Mutex<Vec<String>>,
    db_rows_deleted: std::sync::Mutex<Vec<String>>,
    markers_cleared: std::sync::Mutex<Vec<String>>,
}

impl MockPostRefCleaner {
    fn new() -> Self {
        Self {
            staging_moved: std::sync::Mutex::new(Vec::new()),
            shards_installed: std::sync::Mutex::new(Vec::new()),
            db_rows_deleted: std::sync::Mutex::new(Vec::new()),
            markers_cleared: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl PostRefCleaner for MockPostRefCleaner {
    fn move_staging_to_cache(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.staging_moved.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }

    fn install_shard(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.shards_installed.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }

    fn delete_files_db_rows(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.db_rows_deleted.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }

    fn clear_marker(
        &self,
        push_id: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        if let Ok(mut v) = self.markers_cleared.lock() {
            v.push(push_id.to_string());
        }
        Box::pin(async { Ok(()) })
    }
}

// --- Recovery scan tests ---

#[tokio::test]
async fn recovery_scan_no_markers() {
    let store = MockRecoveryStore::new(vec![]);
    let cancel = CancellationToken::new();
    let retention = Duration::from_secs(3600);

    let outcome = run_recovery_scan(&store, retention, &cancel)
        .await
        .expect("should succeed");

    assert_eq!(outcome.stale_cleaned, 0);
    assert_eq!(outcome.live_retried, 0);
}

#[tokio::test]
async fn recovery_scan_cleans_stale_markers() {
    let now = SystemTime::now();
    let store = MockRecoveryStore::new(vec![
        InflightMarker {
            push_id: "stale-1".to_string(),
            created: now - Duration::from_secs(7200),
        },
        InflightMarker {
            push_id: "stale-2".to_string(),
            created: now - Duration::from_secs(14400),
        },
    ]);
    let cancel = CancellationToken::new();
    let retention = Duration::from_secs(3600);

    let outcome = run_recovery_scan(&store, retention, &cancel)
        .await
        .expect("should succeed");

    assert_eq!(outcome.stale_cleaned, 2);
    assert_eq!(outcome.live_retried, 0);
    let cleaned = store.cleaned.lock().expect("lock");
    assert_eq!(cleaned.len(), 2);
}

#[tokio::test]
async fn recovery_scan_retries_live_markers() {
    let now = SystemTime::now();
    let store = MockRecoveryStore::new(vec![InflightMarker {
        push_id: "live-1".to_string(),
        created: now - Duration::from_secs(600),
    }]);
    let cancel = CancellationToken::new();
    let retention = Duration::from_secs(3600);

    let outcome = run_recovery_scan(&store, retention, &cancel)
        .await
        .expect("should succeed");

    assert_eq!(outcome.stale_cleaned, 0);
    assert_eq!(outcome.live_retried, 1);
    let retried = store.retried.lock().expect("lock");
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0], "live-1");
}

#[tokio::test]
async fn recovery_scan_committed_upload_cleans_marker() {
    let now = SystemTime::now();
    let store = MockRecoveryStore::new(vec![InflightMarker {
        push_id: "committed-1".to_string(),
        created: now - Duration::from_secs(600),
    }])
    .with_committed(&["committed-1"]);
    let cancel = CancellationToken::new();
    let retention = Duration::from_secs(3600);

    let outcome = run_recovery_scan(&store, retention, &cancel)
        .await
        .expect("should succeed");

    assert_eq!(outcome.live_retried, 1);
    let cleaned = store.cleaned.lock().expect("lock");
    assert_eq!(cleaned.len(), 1);
    assert_eq!(cleaned[0], "committed-1");
    // Should NOT have retried since upload was already committed.
    let retried = store.retried.lock().expect("lock");
    assert!(retried.is_empty());
}

#[tokio::test]
async fn recovery_scan_mixed_stale_and_live() {
    let now = SystemTime::now();
    let store = MockRecoveryStore::new(vec![
        InflightMarker {
            push_id: "stale-1".to_string(),
            created: now - Duration::from_secs(7200),
        },
        InflightMarker {
            push_id: "live-1".to_string(),
            created: now - Duration::from_secs(300),
        },
    ]);
    let cancel = CancellationToken::new();
    let retention = Duration::from_secs(3600);

    let outcome = run_recovery_scan(&store, retention, &cancel)
        .await
        .expect("should succeed");

    assert_eq!(outcome.stale_cleaned, 1);
    assert_eq!(outcome.live_retried, 1);
}

#[tokio::test]
async fn recovery_scan_respects_cancellation() {
    let store = MockRecoveryStore::new(vec![]);
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = run_recovery_scan(&store, Duration::from_secs(3600), &cancel).await;
    assert!(matches!(result, Err(CrabError::Cancelled)));
}

// --- Post-ref-cleanup tests ---

#[tokio::test]
async fn post_ref_cleanup_runs_all_steps() {
    let cleaner = MockPostRefCleaner::new();
    let cancel = CancellationToken::new();

    let outcome = post_ref_cleanup("push-abc", &cleaner, &cancel)
        .await
        .expect("should succeed");

    assert!(outcome.staging_moved);
    assert!(outcome.shard_installed);
    assert!(outcome.db_rows_deleted);
    assert!(outcome.marker_cleared);

    let moved = cleaner.staging_moved.lock().expect("lock");
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0], "push-abc");

    let installed = cleaner.shards_installed.lock().expect("lock");
    assert_eq!(installed.len(), 1);

    let deleted = cleaner.db_rows_deleted.lock().expect("lock");
    assert_eq!(deleted.len(), 1);

    let cleared = cleaner.markers_cleared.lock().expect("lock");
    assert_eq!(cleared.len(), 1);
}

#[tokio::test]
async fn post_ref_cleanup_respects_cancellation() {
    let cleaner = MockPostRefCleaner::new();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = post_ref_cleanup("push-abc", &cleaner, &cancel).await;
    assert!(matches!(result, Err(CrabError::Cancelled)));
}
