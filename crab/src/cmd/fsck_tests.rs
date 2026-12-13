use super::*;
use tokio_util::sync::CancellationToken;

// --- Mock checker that returns configurable issues ---

#[derive(Default)]
struct MockChecker {
    git_failure: bool,
    git_issues: Vec<FsckIssue>,
    data_chain_issues: Vec<FsckIssue>,
    pack_list_issues: Vec<FsckIssue>,
    push_locks: Vec<PushLockMeta>,
    multipart_uploads: Vec<MultipartMeta>,
    shard_divergence_issues: Vec<FsckIssue>,
    orphan_file_index_issues: Vec<FsckIssue>,
}

impl FsckChecker for MockChecker {
    fn check_git_objects(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + '_>> {
        if self.git_failure {
            return Box::pin(async { Err(CrabError::Internal("git checker failed".into())) });
        }
        let issues = self.git_issues.clone();
        Box::pin(async move { Ok(issues) })
    }

    fn check_data_chain(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        let issues = self.data_chain_issues.clone();
        Box::pin(async move { Ok(issues) })
    }

    fn check_pack_list(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        let issues = self.pack_list_issues.clone();
        Box::pin(async move { Ok(issues) })
    }

    fn check_push_locks(
        &self,
        _now: SystemTime,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<PushLockMeta>>> + Send + '_>>
    {
        let locks = self.push_locks.clone();
        Box::pin(async move { Ok(locks) })
    }

    fn check_multipart_uploads(
        &self,
        _now: SystemTime,
        _grace: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<MultipartMeta>>> + Send + '_>>
    {
        let uploads = self.multipart_uploads.clone();
        Box::pin(async move { Ok(uploads) })
    }

    fn check_shard_list_divergence(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        let issues = self.shard_divergence_issues.clone();
        Box::pin(async move { Ok(issues) })
    }

    fn check_orphan_file_index(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FsckIssue>>> + Send + '_>>
    {
        let issues = self.orphan_file_index_issues.clone();
        Box::pin(async move { Ok(issues) })
    }
}

// --- Mock repairer that tracks calls ---

struct MockRepairer {
    repaired_file_indexes: std::sync::Mutex<Vec<String>>,
    repaired_locks: std::sync::Mutex<Vec<String>>,
    aborted_multiparts: std::sync::Mutex<Vec<(Option<String>, String)>>,
}

impl MockRepairer {
    fn new() -> Self {
        Self {
            repaired_file_indexes: std::sync::Mutex::new(Vec::new()),
            repaired_locks: std::sync::Mutex::new(Vec::new()),
            aborted_multiparts: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl FsckRepairer for MockRepairer {
    fn repair_file_index_entry(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        if let Ok(mut v) = self.repaired_file_indexes.lock() {
            v.push(key.to_string());
        }
        Box::pin(async { Ok(true) })
    }

    fn repair_git_visibility_history(
        &self,
        _generation: u64,
        _digest: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        Box::pin(async { Ok(true) })
    }

    fn repair_push_lock(
        &self,
        key: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        if let Ok(mut v) = self.repaired_locks.lock() {
            v.push(key.to_string());
        }
        Box::pin(async { Ok(true) })
    }

    fn abort_multipart(
        &self,
        upload: MultipartMeta,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        if let Ok(mut v) = self.aborted_multiparts.lock() {
            v.push((upload.upload_id, upload.key));
        }
        Box::pin(async { Ok(true) })
    }
}

fn multipart_meta(upload_id: &str, key: &str, last_updated: SystemTime) -> MultipartMeta {
    MultipartMeta {
        entry_id: format!("entry-{upload_id}"),
        revision: 0,
        upload_id: Some(upload_id.to_owned()),
        provider: "s3".to_owned(),
        host: "s3.example.test".to_owned(),
        container: "bucket".to_owned(),
        key: key.to_owned(),
        last_updated,
    }
}

// --- Tests ---

#[tokio::test]
async fn fsck_clean_repo_reports_no_issues() {
    let checker = MockChecker::default();
    let repairer = NullRepairer;
    let cancel = CancellationToken::new();
    let args = FsckArgs::default();

    let (issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert!(issues.is_empty());
    assert_eq!(outcome.errors, 0);
    assert_eq!(outcome.info_count, 0);
}

#[tokio::test]
async fn fsck_detects_all_issue_categories() {
    let now = SystemTime::now();
    let checker = MockChecker {
        git_failure: false,
        git_issues: vec![
            FsckIssue::dangling_ref("refs/heads/main", "deadbeef"),
            FsckIssue::missing_tree("aaa111", "bbb222"),
            FsckIssue::missing_blob("ccc333"),
        ],
        data_chain_issues: vec![
            FsckIssue::missing_file_index("fff444"),
            FsckIssue::missing_xorb("xxx555"),
            FsckIssue::orphan_shard("shards/ab/orphan1"),
        ],
        pack_list_issues: vec![FsckIssue::pack_list_divergence("packs/cd/pack1")],
        push_locks: vec![PushLockMeta {
            key: "locks/push-abc".to_string(),
            created: now - Duration::from_secs(7200),
            ttl: Duration::from_secs(3600),
        }],
        multipart_uploads: vec![multipart_meta(
            "mp-123",
            "xorbs/ab/partial",
            now - Duration::from_secs(86400),
        )],
        shard_divergence_issues: vec![FsckIssue::shard_list_divergence("shards/ef/divergent")],
        orphan_file_index_issues: vec![FsckIssue::orphan_file_index("file-index/gh/orphan1")],
    };
    let repairer = NullRepairer;
    let cancel = CancellationToken::new();
    let args = FsckArgs::default();

    let (issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    // 3 git + 3 data chain + 1 pack-list + 1 push lock + 1 multipart
    // + 1 shard divergence = 10 errors, 1 orphan file-index = 1 info
    assert_eq!(issues.len(), 11);
    assert_eq!(outcome.errors, 10);
    assert_eq!(outcome.info_count, 1);
}

#[tokio::test]
async fn fsck_orphan_file_index_is_informational() {
    let checker = MockChecker {
        orphan_file_index_issues: vec![FsckIssue::orphan_file_index("file-index/ab/orphan")],
        ..MockChecker::default()
    };
    let repairer = NullRepairer;
    let cancel = CancellationToken::new();
    let args = FsckArgs::default();

    let (issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].severity, IssueSeverity::Info);
    assert_eq!(outcome.errors, 0);
    assert_eq!(outcome.info_count, 1);
}

#[tokio::test]
async fn fsck_checker_failure_is_a_hard_error() {
    let checker = MockChecker {
        git_failure: true,
        ..MockChecker::default()
    };
    let (issues, outcome) = run_fsck(
        &FsckArgs::default(),
        &checker,
        &NullRepairer,
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("checker failure should produce an fsck outcome");

    assert!(matches!(issues[0].kind, IssueKind::CheckFailure { .. }));
    assert_eq!(outcome.errors, 1);
    assert!(!outcome.to_summary().passed);
}

#[tokio::test]
async fn fsck_repair_marks_expired_locks_released() {
    let now = SystemTime::now();
    let checker = MockChecker {
        push_locks: vec![PushLockMeta {
            key: "locks/push-expired".to_string(),
            created: now - Duration::from_secs(7200),
            ttl: Duration::from_secs(3600),
        }],
        ..MockChecker::default()
    };
    let repairer = MockRepairer::new();
    let cancel = CancellationToken::new();
    let args = FsckArgs {
        repair: true,
        ..FsckArgs::default()
    };

    let (_issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert_eq!(outcome.repaired, 1);
    let repaired = repairer.repaired_locks.lock().expect("lock");
    assert_eq!(repaired.len(), 1);
    assert_eq!(repaired[0], "locks/push-expired");
}

#[tokio::test]
async fn fsck_repair_aborts_abandoned_multiparts() {
    let now = SystemTime::now();
    let checker = MockChecker {
        multipart_uploads: vec![multipart_meta(
            "mp-old",
            "xorbs/ab/stale",
            now - Duration::from_secs(172800),
        )],
        ..MockChecker::default()
    };
    let repairer = MockRepairer::new();
    let cancel = CancellationToken::new();
    let args = FsckArgs {
        repair: true,
        ..FsckArgs::default()
    };

    let (_issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert_eq!(outcome.repaired, 1);
    let aborted = repairer.aborted_multiparts.lock().expect("lock");
    assert_eq!(aborted.len(), 1);
    assert_eq!(
        aborted[0],
        (Some("mp-old".to_string()), "xorbs/ab/stale".to_string())
    );
}

#[tokio::test]
async fn fsck_repair_checks_file_index_entry() {
    let checker = MockChecker {
        data_chain_issues: vec![FsckIssue::missing_file_index("file-hash")],
        ..MockChecker::default()
    };
    let repairer = MockRepairer::new();
    let cancel = CancellationToken::new();
    let args = FsckArgs {
        repair: true,
        ..FsckArgs::default()
    };

    let (_issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert_eq!(outcome.repaired, 1);
    let entries = repairer.repaired_file_indexes.lock().expect("lock");
    assert_eq!(entries.as_slice(), ["file-hash"]);
}

#[tokio::test]
async fn fsck_no_repair_without_flag() {
    let now = SystemTime::now();
    let checker = MockChecker {
        push_locks: vec![PushLockMeta {
            key: "locks/push-expired".to_string(),
            created: now - Duration::from_secs(7200),
            ttl: Duration::from_secs(3600),
        }],
        ..MockChecker::default()
    };
    let repairer = MockRepairer::new();
    let cancel = CancellationToken::new();
    let args = FsckArgs {
        repair: false,
        ..FsckArgs::default()
    };

    let (_issues, outcome) = run_fsck(
        &args,
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await
    .expect("should succeed");

    assert_eq!(outcome.repaired, 0);
    let repaired = repairer.repaired_locks.lock().expect("lock");
    assert!(repaired.is_empty());
}

#[tokio::test]
async fn fsck_respects_cancellation() {
    let checker = MockChecker::default();
    let repairer = NullRepairer;
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = run_fsck(
        &FsckArgs::default(),
        &checker,
        &repairer,
        &cancel,
        Duration::from_secs(3600),
        None,
    )
    .await;

    assert!(matches!(result, Err(CrabError::Cancelled)));
}

// --- Display ---

#[test]
fn issue_display_formats_correctly() {
    let issue = FsckIssue::dangling_ref("refs/heads/main", "deadbeef");
    let s = issue.to_string();
    assert!(s.contains("ERROR"));
    assert!(s.contains("dangling ref"));
    assert!(s.contains("refs/heads/main"));

    let info = FsckIssue::orphan_file_index("file-index/ab/orphan");
    let s = info.to_string();
    assert!(s.contains("INFO"));
    assert!(s.contains("orphan file-index"));
}

#[test]
fn issue_constructors_set_correct_severity() {
    assert_eq!(
        FsckIssue::dangling_ref("r", "t").severity,
        IssueSeverity::Error
    );
    assert_eq!(
        FsckIssue::missing_tree("o", "p").severity,
        IssueSeverity::Error
    );
    assert_eq!(FsckIssue::missing_blob("o").severity, IssueSeverity::Error);
    assert_eq!(
        FsckIssue::missing_file_index("h").severity,
        IssueSeverity::Error
    );
    assert_eq!(FsckIssue::missing_xorb("h").severity, IssueSeverity::Error);
    assert_eq!(FsckIssue::orphan_shard("k").severity, IssueSeverity::Error);
    assert_eq!(
        FsckIssue::pack_list_divergence("k").severity,
        IssueSeverity::Error
    );
    assert_eq!(
        FsckIssue::expired_push_lock("k", Duration::from_secs(1)).severity,
        IssueSeverity::Error
    );
    let multipart = multipart_meta("u", "k", SystemTime::UNIX_EPOCH);
    assert_eq!(
        FsckIssue::abandoned_multipart(&multipart, Duration::from_secs(1)).severity,
        IssueSeverity::Error
    );
    assert_eq!(
        FsckIssue::shard_list_divergence("k").severity,
        IssueSeverity::Error
    );
    assert_eq!(
        FsckIssue::orphan_file_index("k").severity,
        IssueSeverity::Info
    );
}

#[test]
fn issue_constructors_set_correct_repairability() {
    assert!(!FsckIssue::dangling_ref("r", "t").repairable);
    assert!(!FsckIssue::missing_tree("o", "p").repairable);
    assert!(!FsckIssue::missing_blob("o").repairable);
    assert!(FsckIssue::missing_file_index("h").repairable);
    assert!(!FsckIssue::missing_xorb("h").repairable);
    assert!(!FsckIssue::orphan_shard("k").repairable);
    assert!(!FsckIssue::pack_list_divergence("k").repairable);
    assert!(FsckIssue::expired_push_lock("k", Duration::from_secs(1)).repairable);
    let multipart = multipart_meta("u", "k", SystemTime::UNIX_EPOCH);
    assert!(FsckIssue::abandoned_multipart(&multipart, Duration::from_secs(1)).repairable);
    assert!(!FsckIssue::shard_list_divergence("k").repairable);
    assert!(!FsckIssue::orphan_file_index("k").repairable);
}
