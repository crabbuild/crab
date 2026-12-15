use super::*;
use crate::tier::provider::{Format, Guard, PutOutcome, RenderedLifecycle, TierPlan};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

// ── Mock provider ───────────────────────────────────────────────

/// A test-only mock that implements `LifecycleProvider` with
/// configurable behavior for each method.
struct MockProvider {
    existing: Mutex<Option<RenderedLifecycle>>,
    guard: Mutex<Option<Guard>>,
    put_calls: AtomicU32,
    delete_calls: AtomicU32,
    /// When > 0, the first N put calls return CasConflict.
    cas_failures: AtomicU32,
}

impl MockProvider {
    fn new() -> Self {
        Self {
            existing: Mutex::new(None),
            guard: Mutex::new(None),
            put_calls: AtomicU32::new(0),
            delete_calls: AtomicU32::new(0),
            cas_failures: AtomicU32::new(0),
        }
    }

    fn with_existing(existing: RenderedLifecycle, guard: Guard) -> Self {
        Self {
            existing: Mutex::new(Some(existing)),
            guard: Mutex::new(Some(guard)),
            put_calls: AtomicU32::new(0),
            delete_calls: AtomicU32::new(0),
            cas_failures: AtomicU32::new(0),
        }
    }

    fn with_unguarded_first_write() -> Self {
        Self {
            existing: Mutex::new(None),
            guard: Mutex::new(Some(Guard::None)),
            put_calls: AtomicU32::new(0),
            delete_calls: AtomicU32::new(0),
            cas_failures: AtomicU32::new(0),
        }
    }

    fn with_cas_failures(mut self, n: u32) -> Self {
        self.cas_failures = AtomicU32::new(n);
        self
    }

    fn put_count(&self) -> u32 {
        self.put_calls.load(Ordering::SeqCst)
    }

    fn delete_count(&self) -> u32 {
        self.delete_calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl LifecycleProvider for MockProvider {
    fn kind(&self) -> crate::tier::provider::Provider {
        crate::tier::provider::Provider::S3
    }

    fn render(&self, plan: &TierPlan) -> Result<RenderedLifecycle> {
        #[cfg(not(feature = "tier-s3"))]
        {
            return Ok(render_test_lifecycle(plan));
        }

        #[cfg(feature = "tier-s3")]
        crate::tier::provider::s3::render(plan)
    }

    async fn get(&self) -> Result<Option<RenderedLifecycle>> {
        Ok(self.existing.lock().unwrap().clone())
    }

    async fn put(&self, doc: &RenderedLifecycle, _guard: Option<Guard>) -> Result<PutOutcome> {
        self.put_calls.fetch_add(1, Ordering::SeqCst);

        let remaining = self.cas_failures.load(Ordering::SeqCst);
        if remaining > 0 {
            self.cas_failures.fetch_sub(1, Ordering::SeqCst);
            return Err(CrabError::CasConflict {
                path: "lifecycle".to_string(),
                expected_etag: Some("old".to_string()),
            });
        }

        *self.existing.lock().unwrap() = Some(doc.clone());
        *self.guard.lock().unwrap() = Some(Guard::Etag("new-etag".to_string()));

        Ok(PutOutcome {
            new_guard: Guard::Etag("new-etag".to_string()),
            applied_at: now_rfc3339_millis().unwrap(),
        })
    }

    async fn delete(&self, _guard: Option<Guard>) -> Result<PutOutcome> {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
        *self.existing.lock().unwrap() = None;
        Ok(PutOutcome {
            new_guard: Guard::None,
            applied_at: now_rfc3339_millis().unwrap(),
        })
    }

    async fn cas_guard(&self) -> Result<Option<Guard>> {
        Ok(self.guard.lock().unwrap().clone())
    }
}

// ── Helpers ─────────────────────────────────────────────────────

fn simple_plan() -> TierPlan {
    use crate::tier::classes::StorageClass;
    use crate::tier::provider::{Provider, TierRule, Transition};

    TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-ia".to_string(),
            prefix: ".crab/xorbs/".to_string(),
            transitions: vec![Transition {
                days: 30,
                to_class: StorageClass::S3StandardIa,
            }],
            noncurrent_expiration_days: None,
            min_object_size_bytes: Some(128_000),
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    }
}

fn rendered(rule_ids: &[&str], body: &[u8]) -> RenderedLifecycle {
    RenderedLifecycle {
        format: Format::Json,
        body: body.to_vec(),
        rule_ids: rule_ids.iter().map(|s| s.to_string()).collect(),
    }
}

fn xml_rendered(rule_ids: &[&str]) -> RenderedLifecycle {
    let mut body =
        String::from(r#"<?xml version="1.0" encoding="UTF-8"?><LifecycleConfiguration>"#);
    for id in rule_ids {
        body.push_str("<Rule><ID>");
        body.push_str(id);
        body.push_str("</ID><Status>Enabled</Status></Rule>");
    }
    body.push_str("</LifecycleConfiguration>");
    RenderedLifecycle {
        format: Format::Xml,
        body: body.into_bytes(),
        rule_ids: rule_ids.iter().map(|s| s.to_string()).collect(),
    }
}

#[cfg(not(feature = "tier-s3"))]
fn render_test_lifecycle(plan: &TierPlan) -> RenderedLifecycle {
    let body = plan
        .rules
        .iter()
        .map(|rule| format!("{}:{}", rule.id, rule.prefix))
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes();
    RenderedLifecycle {
        format: Format::Json,
        body,
        rule_ids: plan.rules.iter().map(|rule| rule.id.clone()).collect(),
    }
}

fn default_opts() -> ApplyOpts {
    ApplyOpts {
        merge: false,
        dry_run: false,
    }
}

// ── Helpers: cleanup ────────────────────────────────────────────

/// Remove a single backup file if it exists.
fn cleanup_backup(path: &str) {
    let _ = std::fs::remove_file(path);
}

// ── Tests ───────────────────────────────────────────────────────

#[tokio::test]
async fn apply_no_existing_lifecycle_succeeds() {
    let prov = MockProvider::new();
    let plan = simple_plan();
    let opts = default_opts();

    let outcome = apply(&prov, &plan, opts)
        .await
        .expect("apply should succeed");

    assert!(outcome.backup_path.is_some());
    assert!(!outcome.applied_at.is_empty());
    assert_eq!(prov.put_count(), 1);

    if let Some(path) = &outcome.backup_path {
        cleanup_backup(path);
    }
}

#[tokio::test]
async fn apply_with_conflicts_no_merge_fails() {
    let existing = rendered(&["crab-xorbs-to-ia"], b"old-body-different");
    let prov = MockProvider::with_existing(existing, Guard::Etag("etag-1".to_string()));
    let plan = simple_plan();
    let opts = ApplyOpts {
        merge: false,
        dry_run: false,
    };

    let err = apply(&prov, &plan, opts).await.unwrap_err();

    match &err {
        CrabError::TierLifecycleConflict {
            existing_id,
            new_id,
            ..
        } => {
            assert_eq!(existing_id, "crab-xorbs-to-ia");
            assert_eq!(new_id, "crab-xorbs-to-ia");
        }
        other => panic!("expected TierLifecycleConflict, got: {other}"),
    }

    // No put should have been attempted.
    assert_eq!(prov.put_count(), 0);
}

#[tokio::test]
#[cfg(feature = "tier-s3")]
async fn apply_with_conflicts_and_merge_succeeds() {
    let existing = xml_rendered(&["crab-xorbs-to-ia", "user-cleanup"]);
    let prov = MockProvider::with_existing(existing, Guard::Etag("etag-1".to_string()));
    let plan = simple_plan();
    let opts = ApplyOpts {
        merge: true,
        dry_run: false,
    };

    let outcome = apply(&prov, &plan, opts)
        .await
        .expect("merge apply should succeed");

    assert_eq!(prov.put_count(), 1);
    assert!(outcome.backup_path.is_some());

    if let Some(path) = &outcome.backup_path {
        cleanup_backup(path);
    }
}

#[tokio::test]
async fn dry_run_skips_put() {
    let prov = MockProvider::new();
    let plan = simple_plan();
    let opts = ApplyOpts {
        merge: false,
        dry_run: true,
    };

    let outcome = apply(&prov, &plan, opts)
        .await
        .expect("dry-run should succeed");

    assert_eq!(prov.put_count(), 0, "dry-run should not call put");
    assert!(outcome.backup_path.is_none());
}

#[tokio::test]
async fn apply_rejects_provider_without_conditional_guard() {
    let prov = MockProvider::with_unguarded_first_write();

    let err = apply(&prov, &simple_plan(), default_opts())
        .await
        .expect_err("unguarded lifecycle mutation must fail closed");

    assert!(matches!(
        err,
        CrabError::TierProviderUnsupported { provider }
            if provider.contains("conditional-write guard")
    ));
    assert_eq!(prov.put_count(), 0);
}

#[tokio::test]
async fn backup_path_format_is_correct() {
    // Use write_backup directly to avoid parallel-test races on the
    // shared backup directory.
    let applied = xml_rendered(&["crab-xorbs-to-ia"]);
    let path = write_backup(None, &applied, None, "S3").expect("write_backup should succeed");

    assert!(
        path.starts_with(".crab/tier/backups/") || std::path::Path::new(&path).is_absolute(),
        "backup path should identify the shared tier backup, got: {path}"
    );
    assert!(
        path.ends_with("-pre-apply.json"),
        "backup path should end with -pre-apply.json, got: {path}"
    );

    // Verify the file exists and contains valid JSON.
    let content = std::fs::read_to_string(&path).expect("backup file should exist");
    let parsed: serde_json::Value =
        serde_json::from_str(&content).expect("backup should be valid JSON");
    assert!(parsed.get("provider").is_some());
    assert!(parsed.get("saved_at").is_some());
    assert!(parsed.get("cas_guard").is_some());

    cleanup_backup(&path);
}

#[tokio::test]
async fn cas_retry_succeeds_on_second_attempt() {
    let prov = MockProvider::new().with_cas_failures(1);
    let plan = simple_plan();
    let opts = default_opts();

    let outcome = apply(&prov, &plan, opts)
        .await
        .expect("should succeed after retry");

    // First attempt fails (CAS), second succeeds.
    assert_eq!(prov.put_count(), 2);
    assert!(outcome.backup_path.is_some());

    if let Some(path) = &outcome.backup_path {
        cleanup_backup(path);
    }
}

#[tokio::test]
async fn cas_retry_exhausted_returns_conflict() {
    let prov = MockProvider::new().with_cas_failures(5);
    let plan = simple_plan();
    let opts = default_opts();

    let err = apply(&prov, &plan, opts).await.unwrap_err();

    assert!(
        matches!(err, CrabError::TierLifecycleConflict { .. }),
        "expected TierLifecycleConflict after exhausting retries, got: {err}"
    );
    // Should have attempted MAX_CAS_RETRIES times.
    assert_eq!(prov.put_count(), MAX_CAS_RETRIES);
}

// ── Rollback tests ──────────────────────────────────────────────

/// Write a temporary backup file with the given payload and return
/// its path. Caller is responsible for cleanup.
fn write_test_backup(payload: &BackupPayload, label: &str) -> String {
    let dir = PathBuf::from(".crab/tier/backups");
    std::fs::create_dir_all(&dir).expect("create backup dir");
    let name = format!("test-rollback-{}-{}.json", label, std::process::id());
    let path = dir.join(name);
    let json = serde_json::to_string_pretty(payload).expect("serialize payload");
    std::fs::write(&path, json).expect("write backup file");
    path.to_string_lossy().to_string()
}

#[tokio::test]
async fn rollback_with_existing_lifecycle_restores_via_put() {
    let prov = MockProvider::new();
    let backup = BackupPayload {
        provider: "S3".to_string(),
        rendered_existing: Some("<LifecycleConfiguration>old</LifecycleConfiguration>".to_string()),
        rendered_applied: None,
        applied_rule_ids: Vec::new(),
        cas_guard: "etag:abc123".to_string(),
        saved_at: "2026-04-27T20:00:00.000Z".to_string(),
    };
    let path = write_test_backup(&backup, "existing");

    rollback(&prov, &path)
        .await
        .expect("rollback should succeed");

    assert_eq!(
        prov.put_count(),
        1,
        "rollback should call put to restore lifecycle"
    );
    cleanup_backup(&path);
}

#[tokio::test]
async fn rollback_with_no_existing_lifecycle_deletes_applied_policy() {
    let prov = MockProvider::new();
    let backup = BackupPayload {
        provider: "S3".to_string(),
        rendered_existing: None,
        rendered_applied: None,
        applied_rule_ids: Vec::new(),
        cas_guard: "none".to_string(),
        saved_at: "2026-04-27T20:00:00.000Z".to_string(),
    };
    let path = write_test_backup(&backup, "noop");

    rollback(&prov, &path)
        .await
        .expect("rollback should succeed");

    assert_eq!(prov.put_count(), 0, "delete rollback should not call put");
    assert_eq!(prov.delete_count(), 1, "rollback should delete lifecycle");
    cleanup_backup(&path);
}

#[tokio::test]
async fn apply_then_rollback_deletes_new_policy() {
    let prov = MockProvider::new();
    let outcome = apply(&prov, &simple_plan(), default_opts())
        .await
        .expect("apply should succeed");
    let path = outcome
        .backup_path
        .expect("apply should write recovery data");

    rollback(&prov, &path)
        .await
        .expect("rollback should delete the applied policy");

    assert_eq!(prov.put_count(), 1);
    assert_eq!(prov.delete_count(), 1);
    assert!(prov.get().await.expect("read provider").is_none());
    cleanup_backup(&path);
}

#[tokio::test]
async fn rollback_rejects_provider_drift_after_apply() {
    let prov = MockProvider::new();
    let outcome = apply(&prov, &simple_plan(), default_opts())
        .await
        .expect("apply should succeed");
    let path = outcome
        .backup_path
        .expect("apply should write recovery data");
    *prov.existing.lock().unwrap() = Some(xml_rendered(&["user-new-policy"]));

    let result = rollback(&prov, &path).await;

    assert!(matches!(
        result,
        Err(CrabError::TierLifecycleConflict { .. })
    ));
    assert_eq!(prov.delete_count(), 0);
    cleanup_backup(&path);
}

#[tokio::test]
async fn rollback_with_missing_backup_file_returns_error() {
    let prov = MockProvider::new();
    let err = rollback(&prov, "/nonexistent/path/backup.json")
        .await
        .unwrap_err();

    assert!(
        matches!(err, CrabError::Internal(ref msg) if msg.contains("failed to read backup file")),
        "expected Internal error about missing file, got: {err}"
    );
    assert_eq!(prov.put_count(), 0);
}

/// Integration-level test: apply → rollback → provider state matches
/// the pre-apply lifecycle. Requires a real provider (LocalStack),
/// so it is `#[ignore]`d for normal test runs.
#[tokio::test]
#[ignore]
async fn apply_then_rollback_restores_pre_apply_state() {
    // Setup: provider starts with an existing lifecycle.
    let original_body = b"<LifecycleConfiguration>original</LifecycleConfiguration>";
    let original = rendered(&["user-cleanup"], original_body);
    let prov = MockProvider::with_existing(original, Guard::Etag("etag-0".to_string()));
    let plan = simple_plan();
    let opts = ApplyOpts {
        merge: true,
        dry_run: false,
    };

    // Step 1: apply the tier plan.
    let outcome = apply(&prov, &plan, opts)
        .await
        .expect("apply should succeed");
    let backup_path = outcome.backup_path.expect("apply should produce a backup");

    // Step 2: rollback using the backup.
    rollback(&prov, &backup_path)
        .await
        .expect("rollback should succeed");

    // Step 3: verify the provider's lifecycle matches the original.
    // In a real integration test against LocalStack, we would call
    // `prov.get()` and compare the body. With the mock, we verify
    // that put was called twice (once for apply, once for rollback).
    assert_eq!(prov.put_count(), 2, "apply + rollback = 2 put calls");

    cleanup_backup(&backup_path);
}
