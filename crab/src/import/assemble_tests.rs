use super::*;

use std::sync::Arc;

use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::import::journal::{EntryState, ImportEntry};
use crab_types::pointer::Pointer;

/// Acquire the process-wide `GIT_DIR` mutex and clear any stray
/// `GIT_DIR` env var for the scope of the guard. Every test in
/// this module that runs real `git` commands must hold it — a
/// concurrent test elsewhere may have `GIT_DIR` pointed at a
/// different repo and we'd silently redirect our git calls there.
fn git_env_guard() -> GitEnvGuard {
    GitEnvGuard::new()
}

struct GitEnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<String>,
    prev_config_global: Option<std::ffi::OsString>,
    prev_config_nosystem: Option<std::ffi::OsString>,
    _global_config: tempfile::NamedTempFile,
}

impl GitEnvGuard {
    fn new() -> Self {
        let lock = crate::test::git_repo::GIT_DIR_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("GIT_DIR").ok();
        let prev_config_global = std::env::var_os("GIT_CONFIG_GLOBAL");
        let prev_config_nosystem = std::env::var_os("GIT_CONFIG_NOSYSTEM");
        let global_config = tempfile::NamedTempFile::new().unwrap();
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        unsafe { std::env::remove_var("GIT_DIR") };
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", global_config.path()) };
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        unsafe { std::env::set_var("GIT_CONFIG_NOSYSTEM", "1") };
        Self {
            _lock: lock,
            prev,
            prev_config_global,
            prev_config_nosystem,
            _global_config: global_config,
        }
    }
}

impl Drop for GitEnvGuard {
    fn drop(&mut self) {
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        match &self.prev {
            Some(v) => unsafe { std::env::set_var("GIT_DIR", v) },
            None => unsafe { std::env::remove_var("GIT_DIR") },
        }
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        match &self.prev_config_global {
            Some(v) => unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", v) },
            None => unsafe { std::env::remove_var("GIT_CONFIG_GLOBAL") },
        }
        // SAFETY: access is serialized by GIT_DIR_MUTEX.
        match &self.prev_config_nosystem {
            Some(v) => unsafe { std::env::set_var("GIT_CONFIG_NOSYSTEM", v) },
            None => unsafe { std::env::remove_var("GIT_CONFIG_NOSYSTEM") },
        }
    }
}

/// Progress sink that records every event for assertions.
#[derive(Default)]
struct RecordingSink {
    events: Vec<AssembleEvent>,
}

impl AssembleProgressSink for RecordingSink {
    fn assemble_event(&mut self, event: &AssembleEvent) {
        self.events.push(event.clone());
    }
}

fn sample_hash(seed: u8) -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = seed.wrapping_add(i as u8);
    }
    h
}

fn staged(path: &str, hash: [u8; 32], size: u64, last_modified: i64) -> ImportEntry {
    ImportEntry {
        relative_path: path.into(),
        version_id: String::new(),
        size,
        etag: None,
        last_modified,
        is_delete_marker: false,
        state: EntryState::Staged { file_hash: hash },
    }
}

fn delete_marker(path: &str, version_id: &str, last_modified: i64) -> ImportEntry {
    ImportEntry {
        relative_path: path.into(),
        version_id: version_id.into(),
        size: 0,
        etag: None,
        last_modified,
        is_delete_marker: true,
        state: EntryState::Staged {
            file_hash: DELETE_MARKER_FILE_HASH,
        },
    }
}

/// Configure git user.name / user.email on the given repo so
/// `git commit` succeeds without touching the host's global
/// identity. Used by every integration test that lands a real
/// commit.
fn configure_test_identity(into: &Path) {
    for (key, val) in [("user.name", "Crab Test"), ("user.email", "test@crab.dev")] {
        let status = Command::new("git")
            .args(["config", "--local", key, val])
            .current_dir(into)
            .status()
            .expect("git config --local must run");
        assert!(status.success(), "git config --local {key} failed");
    }
}

/// Running `git log --format=%H -- <path>` against the repo
/// and returning the commit OIDs that touched `path`, in
/// newest-first order.
fn git_log_oids_for_path(into: &Path, path: &str) -> Vec<String> {
    let output = Command::new("git")
        .args(["log", "--format=%H", "--", path])
        .current_dir(into)
        .output()
        .expect("git log must run");
    assert!(output.status.success(), "git log failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

// ── extension_of ─────────────────────────────────────────────

#[test]
fn import_timestamp_rejects_negative_and_unrepresentable_seconds() {
    for seconds in [-1, 253_402_300_800, i64::MAX] {
        assert!(epoch_to_rfc3339(seconds).is_err(), "{seconds}");
    }
}

#[test]
fn import_timestamp_preserves_last_supported_second() {
    assert_eq!(
        epoch_to_rfc3339(253_402_300_799).unwrap(),
        "9999-12-31T23:59:59Z"
    );
}

#[test]
fn extension_of_preserves_case_and_tolerates_missing() {
    assert_eq!(
        extension_of("models/a.SafeTensors").as_deref(),
        Some("SafeTensors")
    );
    assert_eq!(extension_of("no-extension").as_deref(), None);
    assert_eq!(extension_of("dot.").as_deref(), None);
    assert_eq!(extension_of("nested/dir/file.bin").as_deref(), Some("bin"));
}

// ── synthesize_gitattributes ─────────────────────────────────

#[test]
fn synthesize_gitattributes_emits_all_pointer_extensions() {
    let windows = vec![CommitWindow {
        window_start: 0,
        window_end: 0,
        entries: vec![
            staged("a.bin", sample_hash(1), 2 * 1024 * 1024, 0),
            staged("b.bin", sample_hash(2), 2 * 1024 * 1024, 0),
            staged("m.safetensors", sample_hash(3), 5 * 1024 * 1024, 0),
            staged("c.txt", sample_hash(4), 100, 0),
            staged("d.txt", sample_hash(5), 100, 0),
            staged("e.txt", sample_hash(6), 100, 0),
            staged("bin/crab", sample_hash(7), 100, 0),
            staged("data/literal.[bin]", sample_hash(8), 100, 0),
        ],
    }];
    let tmp = TempDir::new().unwrap();
    let body = synthesize_gitattributes(&windows, &[], tmp.path()).unwrap();
    assert!(
        body.contains("*.bin filter=crab"),
        "body should track *.bin, got:\n{body}"
    );
    assert!(
        body.contains("*.txt filter=crab"),
        "body should track *.txt because import committed txt pointers, got:\n{body}"
    );
    assert!(
        body.contains("*.safetensors filter=crab"),
        "body should track *.safetensors, got:\n{body}"
    );
    assert!(
        body.contains(r#""/bin/crab" filter=crab"#),
        "body should track an extensionless path literally, got:\n{body}"
    );
    assert!(
        body.contains(r#""/data/literal.\\[bin\\]" filter=crab"#),
        "body should escape pattern syntax in literal paths, got:\n{body}"
    );
}

#[test]
fn synthesize_gitattributes_appends_user_track_globs_verbatim() {
    let windows = vec![CommitWindow {
        window_start: 0,
        window_end: 0,
        entries: vec![],
    }];
    let tmp = TempDir::new().unwrap();
    let body = synthesize_gitattributes(
        &windows,
        &["models/*.ckpt filter=crab -text".to_owned()],
        tmp.path(),
    )
    .unwrap();
    assert!(body.contains("models/*.ckpt filter=crab -text"));
}

#[test]
fn synthesize_gitattributes_preserves_existing_lines() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let windows = vec![CommitWindow {
        window_start: 0,
        window_end: 0,
        entries: vec![
            staged("a.bin", sample_hash(1), 2 * 1024 * 1024, 0),
            staged("b.bin", sample_hash(2), 2 * 1024 * 1024, 0),
        ],
    }];
    let body = synthesize_gitattributes(&windows, &[], tmp.path()).unwrap();
    assert!(
        body.is_empty(),
        "existing line must suppress duplicate emission; got:\n{body}"
    );
}

#[test]
fn synthesized_literals_cover_extensionless_and_pattern_paths() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let windows = vec![CommitWindow {
        window_start: 0,
        window_end: 0,
        entries: vec![
            staged("bin/crab", sample_hash(1), 100, 0),
            staged("data/literal.[bin]", sample_hash(2), 100, 0),
        ],
    }];
    let body = synthesize_gitattributes(&windows, &[], tmp.path()).unwrap();
    std::fs::write(tmp.path().join(".gitattributes"), body).unwrap();

    let output = Command::new("git")
        .args([
            "check-attr",
            "filter",
            "--",
            "bin/crab",
            "data/literal.[bin]",
        ])
        .current_dir(tmp.path())
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("bin/crab: filter: crab"), "{stdout}");
    assert!(
        stdout.contains("data/literal.[bin]: filter: crab"),
        "{stdout}"
    );
}

// ── ensure_target_dir ────────────────────────────────────────

#[test]
fn ensure_target_dir_accepts_missing_dir() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("not-yet-there");
    ensure_target_dir(&path, false).unwrap();
}

#[test]
fn ensure_target_dir_accepts_empty_dir() {
    let tmp = TempDir::new().unwrap();
    ensure_target_dir(tmp.path(), false).unwrap();
}

#[test]
fn ensure_target_dir_rejects_non_empty_dir() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("hello.txt"), b"content").unwrap();
    let err = ensure_target_dir(tmp.path(), false).unwrap_err();
    assert!(matches!(err, CrabError::ImportTargetNotEmpty { .. }));
}

#[test]
fn ensure_target_dir_force_bypasses_rejection() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("hello.txt"), b"content").unwrap();
    ensure_target_dir(tmp.path(), true).unwrap();
}

#[test]
fn ensure_target_dir_accepts_empty_git_repo() {
    let tmp = TempDir::new().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    ensure_target_dir(tmp.path(), false).unwrap();
}

// ── ensure_git_identity ──────────────────────────────────────

#[test]
fn ensure_git_identity_errors_without_config() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());

    let err = ensure_git_identity(tmp.path()).unwrap_err();
    assert!(matches!(err, CrabError::ImportMissingGitIdentity));
}

// ── Task 12.8: flat single-commit integration test ───────────

#[tokio::test]
async fn flat_run_assemble_produces_one_commit_with_expected_pointers() {
    let _git_env = git_env_guard();
    // Seed a single-window journal plan with three entries.
    // After run_assemble:
    //   - exactly one commit lands on `main`,
    //   - each expected path exists as a valid pointer,
    //   - the commit date equals the window's end timestamp.
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    // 2024-06-15T12:00:00Z
    let ts: i64 = 1_718_452_800;
    let window = CommitWindow {
        window_start: ts,
        window_end: ts,
        entries: vec![
            staged("data/a.bin", sample_hash(1), 4096, ts),
            staged("models/m.safetensors", sample_hash(2), 8192, ts),
            staged("readme.txt", sample_hash(3), 64, ts),
        ],
    };

    // Pre-init so we can configure a local identity scoped to
    // the test (the module itself would git-init on demand,
    // but we need the identity before run_assemble's
    // identity check runs — configure_test_identity assumes
    // `.git/` exists).
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    let progress = Arc::new(Mutex::new(RecordingSink::default()));
    let cancel = CancellationToken::new();

    let inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: false,
        target_url: "s3://bucket/repo".into(),
        windows: vec![window.clone()],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::clone(&progress),
        metrics: None,
        cancel,
    };

    let stats = run_assemble(inputs).await.expect("assemble must succeed");

    assert_eq!(stats.commits_created, 1);
    assert_eq!(stats.versions_imported, 3);
    assert_eq!(stats.files_imported, 3);
    let head = stats.head_commit_oid.clone().expect("head OID present");
    assert_eq!(stats.first_commit_oid.as_ref(), Some(&head));

    // One event emitted.
    let sink = progress.lock().await;
    assert_eq!(sink.events.len(), 1);
    assert_eq!(sink.events[0].commit_oid, head);
    assert_eq!(sink.events[0].files_added, 3);
    assert_eq!(sink.events[0].files_modified, 0);
    assert_eq!(sink.events[0].files_deleted, 0);
    drop(sink);

    // Each pointer file exists and parses.
    for (rel, size, hash) in [
        ("data/a.bin", 4096u64, sample_hash(1)),
        ("models/m.safetensors", 8192, sample_hash(2)),
        ("readme.txt", 64, sample_hash(3)),
    ] {
        let bytes = std::fs::read(into.join(rel)).unwrap();
        let ptr = Pointer::parse(&bytes).expect("pointer must parse");
        assert_eq!(ptr.file_hash, hash, "hash mismatch for {rel}");
        assert_eq!(ptr.size, size, "size mismatch for {rel}");
        assert_eq!(ptr.shard_hint, None);
    }

    let attrs = std::fs::read_to_string(into.join(".gitattributes")).unwrap();
    assert!(attrs.contains("*.bin filter=crab"));
    assert!(attrs.contains("*.safetensors filter=crab"));
    assert!(attrs.contains("*.txt filter=crab"));

    // Commit author date == window end in RFC3339.
    let output = Command::new("git")
        .args(["log", "-1", "--format=%aI"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(output.status.success(), "git log failed");
    let author_date = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let expected = epoch_to_rfc3339(ts).unwrap();
    assert!(
        author_date.starts_with(&expected[..expected.len() - 1])
            || author_date == format!("{expected}"),
        "expected date starts with {expected}, got {author_date}"
    );

    // Exactly one commit on main.
    let rev_count = Command::new("git")
        .args(["rev-list", "--count", "main"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(rev_count.status.success());
    let count = String::from_utf8_lossy(&rev_count.stdout).trim().to_owned();
    assert_eq!(count, "1", "expected exactly 1 commit");

    // Origin registered.
    let url = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(url.status.success());
    assert_eq!(
        String::from_utf8_lossy(&url.stdout).trim(),
        "crab://bucket/repo"
    );
    let project = ProjectConfig::load(&into.join("crab.toml")).unwrap();
    assert_eq!(project.remote.url, "crab://bucket/repo");
    assert_eq!(
        project.auth.and_then(|auth| auth.storage_provider),
        Some(crate::core::config::StorageProvider::S3)
    );
    let committed = show_head_blob(&into, "crab.toml")
        .unwrap()
        .expect("commit must carry crab.toml");
    assert!(
        std::str::from_utf8(&committed)
            .unwrap()
            .contains("url = \"crab://bucket/repo\"")
    );
}

#[tokio::test]
async fn resume_assemble_accepts_existing_worktree_and_origin() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    let ts: i64 = 1_718_452_800;
    let window = CommitWindow {
        window_start: ts,
        window_end: ts,
        entries: vec![staged("large.bin", sample_hash(7), 20_000_000_000, ts)],
    };

    std::fs::write(into.join("large.bin"), b"left by interrupted assemble").unwrap();
    let remote = Command::new("git")
        .args(["remote", "add", "origin", "crab://bucket/repo"])
        .current_dir(&into)
        .status()
        .unwrap();
    assert!(remote.success());

    let resume_inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: true,
        target_url: "crab://bucket/repo".into(),
        windows: vec![window.clone()],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::new(Mutex::new(RecordingSink::default())),
        metrics: None,
        cancel: CancellationToken::new(),
    };
    let first_stats = run_assemble(resume_inputs)
        .await
        .expect("resume assemble must accept existing worktree");
    assert_eq!(first_stats.commits_created, 1);

    let url = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(url.status.success());
    assert_eq!(
        String::from_utf8_lossy(&url.stdout).trim(),
        "crab://bucket/repo"
    );

    let rev_count = Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(rev_count.status.success());
    assert_eq!(String::from_utf8_lossy(&rev_count.stdout).trim(), "1");

    let second_inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: true,
        target_url: "crab://bucket/repo".into(),
        windows: vec![window],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::new(Mutex::new(RecordingSink::default())),
        metrics: None,
        cancel: CancellationToken::new(),
    };
    let second_stats = run_assemble(second_inputs)
        .await
        .expect("resume assemble should reuse matching HEAD");
    assert_eq!(second_stats.commits_created, 0);

    let rev_count = Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(rev_count.status.success());
    assert_eq!(String::from_utf8_lossy(&rev_count.stdout).trim(), "1");
}

#[tokio::test]
async fn run_assemble_rejects_unsafe_import_path() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    let ts: i64 = 1_718_452_800;
    let window = CommitWindow {
        window_start: ts,
        window_end: ts,
        entries: vec![staged("data/../escape.bin", sample_hash(8), 4096, ts)],
    };

    let inputs = AssembleInputs {
        into,
        branch: "main".into(),
        force: false,
        resume: false,
        target_url: "crab://bucket/repo".into(),
        windows: vec![window],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::new(Mutex::new(RecordingSink::default())),
        metrics: None,
        cancel: CancellationToken::new(),
    };
    let err = run_assemble(inputs)
        .await
        .expect_err("unsafe import path must be rejected");
    assert!(matches!(err, CrabError::Internal(_)));
}

#[tokio::test]
async fn run_assemble_excludes_import_runtime_state_from_commit() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    std::fs::create_dir_all(into.join(".crab/staging")).unwrap();
    std::fs::write(into.join(".crab/import-journal.db"), b"journal").unwrap();
    std::fs::write(into.join(".crab/staging/index.db"), b"staging").unwrap();

    let ts = 1_718_452_800;
    let window = CommitWindow {
        window_start: ts,
        window_end: ts,
        entries: vec![staged("large.bin", sample_hash(1), 4096, ts)],
    };

    let inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: false,
        target_url: "crab://bucket/repo".into(),
        windows: vec![window],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::new(Mutex::new(RecordingSink::default())),
        metrics: None,
        cancel: CancellationToken::new(),
    };

    let stats = run_assemble(inputs).await.expect("assemble must succeed");
    assert_eq!(stats.files_imported, 1);

    let output = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", "HEAD"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(output.status.success());
    let paths = String::from_utf8_lossy(&output.stdout);
    assert!(paths.lines().any(|line| line == "large.bin"));
    assert!(
        !paths.lines().any(|line| line.starts_with(".crab/")),
        "import runtime state must not be committed, got:\n{paths}"
    );
}

#[tokio::test]
async fn run_assemble_commits_attributes_without_counting_them_as_imported_files() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    let ts = 1_718_452_800;
    let window = CommitWindow {
        window_start: ts,
        window_end: ts,
        entries: vec![staged("large.bin", sample_hash(1), 20 * 1024 * 1024, ts)],
    };

    let inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: false,
        target_url: "crab://bucket/repo".into(),
        windows: vec![window],
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::new(Mutex::new(RecordingSink::default())),
        metrics: None,
        cancel: CancellationToken::new(),
    };

    let stats = run_assemble(inputs).await.expect("assemble must succeed");
    assert_eq!(stats.files_imported, 1);

    let output = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", "HEAD"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(output.status.success());
    let paths = String::from_utf8_lossy(&output.stdout);
    assert!(paths.lines().any(|line| line == ".gitattributes"));
    assert!(paths.lines().any(|line| line == "large.bin"));
}

// ── Task 12.9: versioned multi-commit integration test ──────

#[tokio::test]
async fn versioned_run_assemble_reconstructs_per_window_state() {
    let _git_env = git_env_guard();
    // Three windows touching the same path:
    //   window 1 @ t=100 → add file_a
    //   window 2 @ t=200 → modify file_a
    //   window 3 @ t=300 → delete file_a
    // After the walk:
    //   * 3 commits on main,
    //   * each commit's tree reflects the expected state,
    //   * `git log -- file_a` shows 3 entries.
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();

    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    configure_test_identity(&into);

    let windows = vec![
        CommitWindow {
            window_start: 100,
            window_end: 100,
            entries: vec![staged("file_a", sample_hash(10), 1024, 100)],
        },
        CommitWindow {
            window_start: 200,
            window_end: 200,
            entries: vec![staged("file_a", sample_hash(20), 2048, 200)],
        },
        CommitWindow {
            window_start: 300,
            window_end: 300,
            entries: vec![delete_marker("file_a", "v3", 300)],
        },
    ];

    let progress = Arc::new(Mutex::new(RecordingSink::default()));
    let cancel = CancellationToken::new();

    let inputs = AssembleInputs {
        into: into.clone(),
        branch: "main".into(),
        force: false,
        resume: false,
        target_url: "crab://bucket/versioned".into(),
        windows,
        track: Vec::new(),
        message_template: None,
        author_template: None,
        progress: Arc::clone(&progress),
        metrics: None,
        cancel,
    };

    let stats = run_assemble(inputs).await.expect("assemble must succeed");

    assert_eq!(stats.commits_created, 3);
    assert_eq!(stats.versions_imported, 3);
    assert_eq!(stats.files_imported, 0, "file_a is deleted in HEAD");

    let events = progress.lock().await.events.clone();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].files_added, 1);
    assert_eq!(events[0].files_modified, 0);
    assert_eq!(events[0].files_deleted, 0);
    assert_eq!(events[1].files_added, 0);
    assert_eq!(events[1].files_modified, 1);
    assert_eq!(events[1].files_deleted, 0);
    assert_eq!(events[2].files_added, 0);
    assert_eq!(events[2].files_modified, 0);
    assert_eq!(events[2].files_deleted, 1);

    // `git log -- file_a` shows 3 entries.
    let oids = git_log_oids_for_path(&into, "file_a");
    assert_eq!(
        oids.len(),
        3,
        "git log -- file_a must show all three touches, got: {oids:?}"
    );

    // Per-commit tree inspection.
    //   Commit 1: file_a exists with sample_hash(10) / size 1024.
    //   Commit 2: file_a exists with sample_hash(20) / size 2048.
    //   Commit 3: file_a absent.
    let commits: Vec<String> = oids.iter().rev().cloned().collect();

    // Commit 1 pointer.
    let blob = Command::new("git")
        .args(["show"])
        .arg(format!("{}:file_a", commits[0]))
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(blob.status.success(), "git show commit1:file_a failed");
    let ptr1 = Pointer::parse(&blob.stdout).expect("pointer must parse");
    assert_eq!(ptr1.file_hash, sample_hash(10));
    assert_eq!(ptr1.size, 1024);

    // Commit 2 pointer (the modification).
    let blob = Command::new("git")
        .args(["show"])
        .arg(format!("{}:file_a", commits[1]))
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(blob.status.success(), "git show commit2:file_a failed");
    let ptr2 = Pointer::parse(&blob.stdout).expect("pointer must parse");
    assert_eq!(ptr2.file_hash, sample_hash(20));
    assert_eq!(ptr2.size, 2048);

    // Commit 3 tree must not contain file_a.
    let tree = Command::new("git")
        .args(["ls-tree", "-r", "--name-only"])
        .arg(&commits[2])
        .current_dir(&into)
        .output()
        .unwrap();
    assert!(tree.status.success());
    let paths = String::from_utf8_lossy(&tree.stdout);
    assert!(
        !paths.lines().any(|l| l == "file_a"),
        "commit 3 tree must not contain file_a, got:\n{paths}"
    );

    // Commit dates are deterministic (match window_end).
    for (commit, ts) in commits.iter().zip([100, 200, 300]) {
        let output = Command::new("git")
            .args(["log", "-1", "--format=%aI"])
            .arg(commit)
            .current_dir(&into)
            .output()
            .unwrap();
        assert!(output.status.success());
        let date = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let expected = epoch_to_rfc3339(ts).unwrap();
        // git's %aI omits the fractional second; allow either
        // the literal RFC3339 or a zero-offset equivalent.
        assert!(
            date.starts_with(&expected[..expected.len() - 1]),
            "expected commit date for ts={ts} to start with {expected}, got {date}"
        );
    }
}

// ── Remote existing-origin safety rail ───────────────────────

#[tokio::test]
async fn register_origin_errors_when_origin_exists_without_force() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());

    // Pre-configure origin.
    let status = Command::new("git")
        .args(["remote", "add", "origin", "https://old.example/repo"])
        .current_dir(&into)
        .status()
        .unwrap();
    assert!(status.success());

    let err = register_origin(&into, "crab://bucket/repo", false).unwrap_err();
    match err {
        CrabError::ImportRemoteExists {
            existing_url,
            new_url,
        } => {
            assert_eq!(existing_url, "https://old.example/repo");
            assert_eq!(new_url, "crab://bucket/repo");
        }
        other => panic!("expected ImportRemoteExists, got {other:?}"),
    }
}

#[tokio::test]
async fn register_origin_overwrites_with_force() {
    let _git_env = git_env_guard();
    let tmp = TempDir::new().unwrap();
    let into = tmp.path().join("repo");
    std::fs::create_dir_all(&into).unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let status = Command::new("git")
        .args(["remote", "add", "origin", "https://old.example/repo"])
        .current_dir(&into)
        .status()
        .unwrap();
    assert!(status.success());

    register_origin(&into, "crab://bucket/repo", true).unwrap();
    let url = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(&into)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&url.stdout).trim(),
        "crab://bucket/repo"
    );
}
