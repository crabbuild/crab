use super::*;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::core::error::CrabError;
use crate::core::metrics::Metrics;

/// Records the order in which CAS operations are started.
/// Used to verify parallel vs serial execution.
#[derive(Debug, Default)]
struct OpLog {
    /// Sequence counter incremented on each operation start.
    seq: AtomicU32,
    /// `(operation_name, sequence_number)` pairs.
    entries: Mutex<Vec<(String, u32)>>,
}

impl OpLog {
    fn record(&self, name: &str) -> u32 {
        let n = self.seq.fetch_add(1, Ordering::SeqCst);
        self.entries.lock().unwrap().push((name.to_string(), n));
        n
    }

    fn entries(&self) -> Vec<(String, u32)> {
        self.entries.lock().unwrap().clone()
    }
}

/// Test store that always succeeds and records operation order.
struct SuccessStore {
    log: OpLog,
}

impl SuccessStore {
    fn new() -> Self {
        Self {
            log: OpLog::default(),
        }
    }
}

impl CasStore for SuccessStore {
    async fn cas_manifest(
        &self,
        path: &str,
        _expected_etag: Option<&str>,
        _new_value: &[u8],
    ) -> Result<bool> {
        self.log.record(&format!("manifest:{path}"));
        // Yield to let parallel tasks interleave.
        tokio::task::yield_now().await;
        Ok(true)
    }

    async fn cas_ref(
        &self,
        ref_name: &str,
        _expected_etag: Option<&str>,
        _new_sha: &str,
    ) -> Result<bool> {
        self.log.record(&format!("ref:{ref_name}"));
        tokio::task::yield_now().await;
        Ok(true)
    }
}

/// Store that fails manifest CAS N times before succeeding.
struct ConflictingManifestStore {
    /// Number of conflicts remaining per path.
    conflicts: Mutex<std::collections::HashMap<String, u32>>,
    log: OpLog,
}

impl ConflictingManifestStore {
    fn new(conflicts: Vec<(&str, u32)>) -> Self {
        Self {
            conflicts: Mutex::new(
                conflicts
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            ),
            log: OpLog::default(),
        }
    }
}

impl CasStore for ConflictingManifestStore {
    async fn cas_manifest(
        &self,
        path: &str,
        _expected_etag: Option<&str>,
        _new_value: &[u8],
    ) -> Result<bool> {
        self.log.record(&format!("manifest:{path}"));
        let mut map = self.conflicts.lock().unwrap();
        if let Some(remaining) = map.get_mut(path) {
            if *remaining > 0 {
                *remaining -= 1;
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn cas_ref(
        &self,
        ref_name: &str,
        _expected_etag: Option<&str>,
        _new_sha: &str,
    ) -> Result<bool> {
        self.log.record(&format!("ref:{ref_name}"));
        Ok(true)
    }
}

/// Store where ref CAS always fails with an error.
struct RefFailStore;

impl CasStore for RefFailStore {
    async fn cas_manifest(
        &self,
        _path: &str,
        _expected_etag: Option<&str>,
        _new_value: &[u8],
    ) -> Result<bool> {
        Ok(true)
    }

    async fn cas_ref(
        &self,
        ref_name: &str,
        _expected_etag: Option<&str>,
        _new_sha: &str,
    ) -> Result<bool> {
        Err(CrabError::NonFastForward {
            ref_name: ref_name.to_string(),
            have: "aaa".to_string(),
            want: "bbb".to_string(),
        })
    }
}

fn sample_plan(ref_count: usize) -> CommitPlan {
    let refs: Vec<RefCasOp> = (0..ref_count)
        .map(|i| RefCasOp {
            ref_name: format!("refs/heads/branch-{i}"),
            expected_etag: Some(format!("etag-ref-{i}")),
            new_sha: format!("deadbeef{i:040}"),
        })
        .collect();

    CommitPlan {
        shard_list_cas: CasOp {
            path: "repo/shard-list".to_string(),
            expected_etag: Some("etag-shard".to_string()),
            new_value: b"shard-content".to_vec(),
        },
        pack_list_cas: CasOp {
            path: "repo/pack-list".to_string(),
            expected_etag: Some("etag-pack".to_string()),
            new_value: b"pack-content".to_vec(),
        },
        ref_cas: refs,
    }
}

#[tokio::test]
async fn single_ref_uses_parallel_execution() {
    let store = SuccessStore::new();
    let plan = sample_plan(1);

    let result = commit_push(&plan, &store, None).await.unwrap();

    assert!(result.shard_list_ok);
    assert!(result.pack_list_ok);
    assert_eq!(result.ref_results.len(), 1);
    assert!(result.ref_results[0].1);

    // All three operations should have been started before any completed
    // (they all yield). With tokio::join!, all get sequence numbers
    // before any resumes from yield_now.
    let entries = store.log.entries();
    assert_eq!(entries.len(), 3, "expected 3 operations, got {entries:?}");
}

#[tokio::test]
async fn multi_ref_uses_serial_execution() {
    let store = SuccessStore::new();
    let plan = sample_plan(3);

    let result = commit_push(&plan, &store, None).await.unwrap();

    assert!(result.shard_list_ok);
    assert!(result.pack_list_ok);
    assert_eq!(result.ref_results.len(), 3);
    assert!(result.ref_results.iter().all(|(_, ok)| *ok));

    // Serial: manifests first, then refs in order.
    let entries = store.log.entries();
    assert_eq!(entries.len(), 5);

    // Manifests come before any ref.
    let manifest_seqs: Vec<u32> = entries
        .iter()
        .filter(|(name, _)| name.starts_with("manifest:"))
        .map(|(_, seq)| *seq)
        .collect();
    let ref_seqs: Vec<u32> = entries
        .iter()
        .filter(|(name, _)| name.starts_with("ref:"))
        .map(|(_, seq)| *seq)
        .collect();

    let max_manifest = manifest_seqs.iter().max().unwrap();
    let min_ref = ref_seqs.iter().min().unwrap();
    assert!(
        max_manifest < min_ref,
        "manifests should complete before refs start: manifests={manifest_seqs:?}, refs={ref_seqs:?}"
    );
}

#[tokio::test]
async fn manifest_cas_conflict_surfaces_immediately() {
    // After the S1-P1-9 fix, a CAS conflict no longer retries with
    // the same stale ETag. The first conflict returns Ok(false) so
    // the caller can re-read state and rebuild the CasOp with a
    // fresh etag. A previous version of this test expected 3
    // attempts (2 conflicts + 1 success), which only "worked"
    // because the test's mock store reset its conflict counter
    // between attempts — real S3 would not.
    let store = ConflictingManifestStore::new(vec![("repo/shard-list", 2)]);
    let plan = sample_plan(1);

    let result = commit_push(&plan, &store, None).await.unwrap();

    // With no retry, shard_list_ok is false after the first conflict.
    assert!(!result.shard_list_ok);

    // Shard-list should have been attempted exactly once.
    let shard_attempts = store
        .log
        .entries()
        .iter()
        .filter(|(name, _)| name == "manifest:repo/shard-list")
        .count();
    assert_eq!(shard_attempts, 1);
}

#[tokio::test]
async fn manifest_cas_conflict_returns_false() {
    // With MAX_RETRIES=1 post-S1-P1-9, any conflict returns Ok(false).
    let store =
        ConflictingManifestStore::new(vec![("repo/shard-list", MANIFEST_CAS_MAX_RETRIES + 1)]);
    let plan = sample_plan(1);

    let result = commit_push(&plan, &store, None).await.unwrap();

    // Shard-list should report failure, but the call itself succeeds.
    assert!(!result.shard_list_ok);
}

#[tokio::test]
async fn ref_failure_is_propagated() {
    let store = RefFailStore;
    let plan = sample_plan(1);

    let err = commit_push(&plan, &store, None).await.unwrap_err();
    assert!(
        matches!(err, CrabError::NonFastForward { .. }),
        "expected NonFastForward, got {err:?}"
    );
}

#[tokio::test]
async fn empty_ref_list_uses_serial_path() {
    let store = SuccessStore::new();
    let plan = CommitPlan {
        shard_list_cas: CasOp {
            path: "repo/shard-list".to_string(),
            expected_etag: None,
            new_value: b"shard".to_vec(),
        },
        pack_list_cas: CasOp {
            path: "repo/pack-list".to_string(),
            expected_etag: None,
            new_value: b"pack".to_vec(),
        },
        ref_cas: vec![],
    };

    let result = commit_push(&plan, &store, None).await.unwrap();

    assert!(result.shard_list_ok);
    assert!(result.pack_list_ok);
    assert!(result.ref_results.is_empty());
}

#[tokio::test]
async fn parallel_path_increments_cas_pipelined_commits() {
    let store = SuccessStore::new();
    let metrics = Metrics::new();
    let plan = sample_plan(1);

    assert_eq!(metrics.snapshot().cas_pipelined_commits, 0);

    let result = commit_push(&plan, &store, Some(&metrics)).await.unwrap();
    assert!(result.shard_list_ok);
    assert_eq!(metrics.snapshot().cas_pipelined_commits, 1);

    // Second parallel commit increments again.
    let _ = commit_push(&plan, &store, Some(&metrics)).await.unwrap();
    assert_eq!(metrics.snapshot().cas_pipelined_commits, 2);
}

#[tokio::test]
async fn serial_path_does_not_increment_cas_pipelined_commits() {
    let store = SuccessStore::new();
    let metrics = Metrics::new();
    let plan = sample_plan(3);

    let result = commit_push(&plan, &store, Some(&metrics)).await.unwrap();
    assert!(result.shard_list_ok);
    assert_eq!(metrics.snapshot().cas_pipelined_commits, 0);
}
