use super::*;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::MutexGuard;

#[tokio::test]
async fn speculative_warm_verifies_bytes_without_materializing_worktree() {
    for corrupt_origin in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (hydrator, pointer, counted) = crate::read::test_support::stored_file(
            &root.path().join("cache"),
            Bytes::from(vec![42; 4 * 1024 * 1024]),
            corrupt_origin,
        )
        .await
        .unwrap();
        let path = root.path().join("model.bin");
        let pointer_bytes = pointer.serialize();
        std::fs::write(&path, &pointer_bytes).unwrap();
        let result = warm_pointer_cache(&path, &hydrator).await;
        if corrupt_origin {
            assert_eq!(result.unwrap_err().code(), "CRAB-E0020");
        } else {
            result.unwrap();
            let reads = counted.counts().body_requests();
            counted.set_body_reads_enabled(false);
            warm_pointer_cache(&path, &hydrator).await.unwrap();
            assert_eq!(counted.counts().body_requests(), reads);
        }
        assert_eq!(std::fs::read(&path).unwrap(), pointer_bytes);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn literal_smudge_returns_before_speculative_or_delayed_native_work() {
    use crate::cmd::hydrate::Hydrator;
    let root = tempfile::tempdir().unwrap();
    let (runtime, pointer, counted, mut catalog) = crate::read::test_support::stored_file_catalog(
        &root.path().join("cache"),
        Bytes::from_static(b"native bytes"),
        false,
    )
    .await
    .unwrap();
    let bytes = pointer.serialize();
    catalog
        .insert_literal(
            crab_git::pointer_intent::blob_id(&bytes)
                .unwrap()
                .to_string(),
            bytes.len() as u64,
        )
        .unwrap();
    let runtime = Arc::new(runtime.with_test_catalog(catalog).await.unwrap());
    assert!(runtime.is_literal_pointer(&bytes).await.unwrap());
    let counts = counted.counts();
    counted.set_body_reads_enabled(false);
    let cancel = tokio_util::sync::CancellationToken::new();
    let handle = tokio::runtime::Handle::current();
    let prefetch = Arc::new(runtime.prefetch_queue(cancel.clone(), handle.clone()));
    let mut config = crate::core::config::Config::default();
    config.checkout.lazy = false;
    config.hydrate.speculative = true;
    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=report.bin"));
    input.extend(pkt_text("can-delay=1"));
    input.extend(pkt_flush());
    input.extend(pkt_data(&bytes));
    input.extend(pkt_flush());
    let worker_runtime = runtime.clone();
    let worker_prefetch = prefetch.clone();
    let output = tokio::task::spawn_blocking(move || {
        let mut output = Vec::new();
        run_filter_loop(
            std::io::Cursor::new(input),
            &mut output,
            AppContext::new(config, cancel),
            Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
            None,
            Some(worker_prefetch),
            Some(worker_runtime),
            Some(handle),
            Arc::new(std::sync::Mutex::new(None)),
        )
        .unwrap();
        output
    })
    .await
    .unwrap();
    prefetch.drain_for_shutdown().await;
    assert!(!String::from_utf8_lossy(&output).contains("status=delayed"));
    assert!(output.windows(bytes.len()).any(|part| part == bytes));
    assert_eq!(counted.counts(), counts);
    runtime.shutdown().await.unwrap();
}

#[test]
fn speculative_pointer_probe_preserves_pointer_size_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    assert!(!path_is_hydrated(&path));
    let crab = Pointer {
        file_hash: [1; 32],
        size: 8 * 1024 * 1024,
        shard_hint: None,
    };
    let lfs = crab_git::lfs_pointer::LfsPointer {
        oid: [2; 32],
        size: 8 * 1024 * 1024,
        extensions: Vec::new(),
    };
    for (pointer, limit) in [
        (crab.serialize(), MAX_POINTER_SIZE + 1),
        (lfs.serialize(), crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE),
    ] {
        std::fs::write(&path, &pointer).unwrap();
        assert!(!path_is_hydrated(&path));
        let mut full_content = pointer;
        full_content.resize(limit, b'\n');
        std::fs::write(&path, &full_content).unwrap();
        assert!(path_is_hydrated(&path));
    }
}

fn output_bytes(output: &SmudgeOutput) -> Vec<u8> {
    match output {
        SmudgeOutput::Bytes(bytes) => bytes.to_vec(),
        SmudgeOutput::LfsFile { path, .. } => std::fs::read(path).unwrap(),
        SmudgeOutput::TemporaryFile(path) => std::fs::read(path).unwrap(),
    }
}

#[test]
fn lfs_store_source_caches_unavailable_remote() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let loader_calls = Arc::clone(&calls);
    let source = LfsStoreSource::new(
        None,
        Some(Arc::new(move || {
            loader_calls.fetch_add(1, Ordering::SeqCst);
            None
        })),
    );

    assert!(source.resolve().is_none());
    assert!(source.resolve().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct GitEnvGuard {
    _lock: MutexGuard<'static, ()>,
    prev_git_dir: Option<std::ffi::OsString>,
    prev_git_work_tree: Option<std::ffi::OsString>,
    prev_git_common_dir: Option<std::ffi::OsString>,
}

impl GitEnvGuard {
    fn set(git_dir: &Path, work_tree: &Path, common_dir: &Path) -> Self {
        let lock = crate::test::git_repo::GIT_DIR_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_git_dir = std::env::var_os("GIT_DIR");
        let prev_git_work_tree = std::env::var_os("GIT_WORK_TREE");
        let prev_git_common_dir = std::env::var_os("GIT_COMMON_DIR");
        // SAFETY: test environment mutation is serialized by GIT_DIR_MUTEX.
        unsafe {
            std::env::set_var("GIT_DIR", git_dir);
            std::env::set_var("GIT_WORK_TREE", work_tree);
            std::env::set_var("GIT_COMMON_DIR", common_dir);
        }
        Self {
            _lock: lock,
            prev_git_dir,
            prev_git_work_tree,
            prev_git_common_dir,
        }
    }
}

impl Drop for GitEnvGuard {
    fn drop(&mut self) {
        // SAFETY: test environment mutation is serialized by GIT_DIR_MUTEX.
        unsafe {
            match &self.prev_git_dir {
                Some(value) => std::env::set_var("GIT_DIR", value),
                None => std::env::remove_var("GIT_DIR"),
            }
            match &self.prev_git_work_tree {
                Some(value) => std::env::set_var("GIT_WORK_TREE", value),
                None => std::env::remove_var("GIT_WORK_TREE"),
            }
            match &self.prev_git_common_dir {
                Some(value) => std::env::set_var("GIT_COMMON_DIR", value),
                None => std::env::remove_var("GIT_COMMON_DIR"),
            }
        }
    }
}

fn run_git<I, S>(cwd: &Path, args: I) -> Option<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
}

#[test]
fn filter_paths_use_current_worktree_for_files_and_shared_staging_for_chunks() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    let common_git_dir = main.join(".git");
    let ctx = WorktreeContext {
        current_worktree_root: linked.clone(),
        main_worktree_root: main.clone(),
        common_git_dir: common_git_dir.clone(),
        per_worktree_git_dir: common_git_dir.join("worktrees").join("linked"),
        shared_crab_dir: main.join(".crab"),
        per_worktree_crab_dir: main.join(".crab").join("worktrees").join("linked"),
        identity: "linked".to_owned(),
    };

    let paths = filter_paths_from_context(&ctx);

    assert_eq!(paths.current_worktree_root, linked);
    assert_eq!(
        paths.shared_staging_root,
        main.join(".crab").join("staging")
    );
}

#[test]
fn available_blobs_response_lists_paths_before_success_status() {
    let mut output = Vec::new();

    write_available_blobs_response(&mut output, &["data/main.bin".to_owned()]).unwrap();

    let output = String::from_utf8_lossy(&output);
    let pathname = output.find("pathname=data/main.bin").unwrap();
    let status = output.find("status=success").unwrap();
    assert!(pathname < status);
}

#[test]
fn delayed_response_has_no_extra_flush_packet() {
    let mut output = Vec::new();

    write_delayed_response(&mut output).unwrap();

    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("status=delayed"));
    assert_eq!(output.matches("0000").count(), 1);
}

#[test]
fn filter_loop_honors_linked_worktree_git_environment_for_attributes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    if !Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("SKIP: git unavailable or fixture setup failed");
        return;
    }
    let _ = run_git(&repo, ["config", "user.email", "test@example.com"]);
    let _ = run_git(&repo, ["config", "user.name", "test"]);
    std::fs::write(repo.join("README.md"), "initial\n").unwrap();
    let _ = run_git(&repo, ["add", "README.md"]);
    let Some(commit) = run_git(&repo, ["commit", "-q", "-m", "initial"]) else {
        eprintln!("SKIP: git commit unavailable");
        return;
    };
    if !commit.status.success() {
        eprintln!("SKIP: git commit fixture setup failed");
        return;
    }
    let Some(add) = run_git(
        &repo,
        [
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    ) else {
        eprintln!("SKIP: git worktree unavailable");
        return;
    };
    if !add.status.success() {
        eprintln!("SKIP: git worktree fixture setup failed");
        return;
    }

    std::fs::write(
        repo.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    std::fs::write(
        linked.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();

    let repo = repo.canonicalize().unwrap();
    let linked = linked.canonicalize().unwrap();
    let admin_dir = repo
        .join(".git")
        .join("worktrees")
        .join("linked")
        .canonicalize()
        .unwrap();
    let _env = GitEnvGuard::set(&admin_dir, &linked, &repo.join(".git"));

    let paths = resolve_filter_worktree_paths().expect("filter worktree paths");
    assert_eq!(paths.current_worktree_root, linked);
    assert_eq!(
        paths.shared_staging_root,
        repo.join(".crab").join("staging")
    );

    let mut input = build_handshake_input();
    input.extend(pkt_text("command=clean"));
    input.extend(pkt_text("pathname=model.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(b"linked worktree lfs payload"));
    input.extend(pkt_flush());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut output = Vec::new();
    let staging = Arc::new(std::sync::Mutex::new(LazyStaging::Locked {
        holder_pid: Some(4242),
    }));
    run_filter_loop(
        &mut &input[..],
        &mut output,
        AppContext::default(),
        Arc::clone(&staging),
        None,
        None,
        None,
        Some(rt.handle().clone()),
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));
    assert!(output_str.contains("version https://git-lfs.github.com/spec/v1"));
    assert!(!output_str.contains("version https://crab.build/spec/v1"));
    assert!(matches!(
        &*staging
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        LazyStaging::Locked {
            holder_pid: Some(4242)
        }
    ));
}

#[test]
fn lfs_smudge_leaves_empty_tracked_file_empty() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());

    let output = smudge_content(
        b"",
        "empty.bin",
        false,
        &LfsStoreSource::eager(None),
        &session,
        None,
        None,
    )
    .unwrap();

    assert!(output_bytes(&output).is_empty());
}

#[test]
fn lfs_smudge_streams_from_configured_cache_path() {
    use crab_git::lfs_pointer::LfsPointer;
    use sha2::{Digest, Sha256};

    let repo = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "lfs.storage", "custom-lfs-cache"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );

    let content = b"local LFS cache content";
    let oid: [u8; 32] = Sha256::digest(content).into();
    let pointer = LfsPointer {
        oid,
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    let lfs_dir = repo.path().join(".git/custom-lfs-cache");
    crate::lfs::cache::install_bytes(&lfs_dir, &oid, pointer.size, content).unwrap();
    let lfs_dir = lfs_dir.canonicalize().unwrap();

    let _env = GitEnvGuard::set(
        &repo.path().join(".git"),
        repo.path(),
        &repo.path().join(".git"),
    );
    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());
    let result = try_stream_lfs_smudge(
        &pointer.serialize(),
        "model.bin",
        &LfsStoreSource::eager(None),
        &session,
        false,
        None,
    )
    .unwrap()
    .expect("valid local LFS object should use the file-backed path");

    let path = match &result {
        SmudgeOutput::LfsFile { path, .. } => path,
        SmudgeOutput::Bytes(_) => {
            panic!("local LFS object should not be materialized in memory")
        }
        SmudgeOutput::TemporaryFile(_) => {
            panic!("local LFS object should use its persistent cache path")
        }
    };
    assert_eq!(path, &crate::lfs::cache::object_path(&lfs_dir, &oid));

    let mut output = Vec::new();
    write_smudge_output(&mut output, &result).unwrap();
    assert!(
        output
            .windows(content.len())
            .any(|window| window == content),
        "file-backed smudge output should contain the cached content"
    );
}

/// Build a packet-line text frame: 4-hex-length + data + \n.
fn pkt_text(s: &str) -> Vec<u8> {
    let data = format!("{s}\n");
    let len = data.len() + 4;
    format!("{len:04x}{data}").into_bytes()
}

fn pkt_flush() -> Vec<u8> {
    b"0000".to_vec()
}

fn pkt_data(data: &[u8]) -> Vec<u8> {
    let len = data.len() + 4;
    let mut buf = format!("{len:04x}").into_bytes();
    buf.extend_from_slice(data);
    buf
}

/// Build a complete handshake input from git's side.
fn build_handshake_input() -> Vec<u8> {
    let mut input = Vec::new();
    input.extend(pkt_text("git-filter-client"));
    input.extend(pkt_text("version=2"));
    input.extend(pkt_flush());
    input.extend(pkt_text("capability=clean"));
    input.extend(pkt_text("capability=smudge"));
    input.extend(pkt_text("capability=delay"));
    input.extend(pkt_flush());
    input
}

#[test]
fn handshake_produces_correct_bytes() {
    let input = build_handshake_input();
    let mut output = Vec::new();

    handshake(&mut &input[..], &mut output).unwrap();

    let output_str = String::from_utf8(output).unwrap();

    // Server should respond with git-filter-server, version=2, flush,
    // then capabilities, flush.
    assert!(output_str.contains("git-filter-server"));
    assert!(output_str.contains("version=2"));
    assert!(output_str.contains("capability=clean"));
    assert!(output_str.contains("capability=smudge"));
    assert!(output_str.contains("capability=delay"));

    // Snapshot the exact bytes for regression.
    insta::assert_snapshot!("handshake_response", output_str);
}

#[test]
fn handshake_rejects_wrong_client() {
    let mut input = Vec::new();
    input.extend(pkt_text("git-filter-wrong"));
    input.extend(pkt_text("version=2"));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    let err = handshake(&mut &input[..], &mut output).unwrap_err();
    assert!(err.to_string().contains("git-filter-client"));
}

#[test]
fn handshake_rejects_wrong_version() {
    let mut input = Vec::new();
    input.extend(pkt_text("git-filter-client"));
    input.extend(pkt_text("version=3"));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    let err = handshake(&mut &input[..], &mut output).unwrap_err();
    assert!(err.to_string().contains("version=2"));
}

#[test]
fn read_command_parses_clean() {
    let mut input = Vec::new();
    input.extend(pkt_text("command=clean"));
    input.extend(pkt_text("pathname=large.bin"));
    input.extend(pkt_flush());

    let cmd = read_command(&mut &input[..]).unwrap().unwrap();
    assert_eq!(cmd.command, FilterOperation::Clean);
    assert_eq!(cmd.pathname, "large.bin");
}

#[test]
fn read_command_returns_none_on_eof() {
    let input: &[u8] = &[];
    let cmd = read_command(&mut &*input).unwrap();
    assert!(cmd.is_none());
}

#[test]
fn invalid_filter_requests_are_terminal_without_acknowledgment() {
    let repo = tempfile::tempdir().unwrap();
    let git_dir = repo.path().join(".git");
    let _env = GitEnvGuard::set(&git_dir, repo.path(), &git_dir);
    let mut expected = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
    let smudge = [pkt_text("command=smudge"), pkt_text("pathname=plain.txt")].concat();
    let requests = [
        (
            "unknown command",
            [pkt_text("command=unsupported"), pkt_flush()].concat(),
        ),
        ("wrong command key", pkt_text("operation=smudge")),
        ("partial length", b"001".to_vec()),
        ("partial text", b"0010command=".to_vec()),
        ("unexpected flush", pkt_flush()),
        (
            "missing list flush",
            pkt_text("command=list_available_blobs"),
        ),
        (
            "missing pathname",
            [pkt_text("command=smudge"), pkt_flush(), pkt_flush()].concat(),
        ),
        (
            "header delimiter",
            [smudge.clone(), b"0001".to_vec(), pkt_flush()].concat(),
        ),
        (
            "header response end",
            [smudge.clone(), b"0002".to_vec(), pkt_flush()].concat(),
        ),
        (
            "content delimiter",
            [smudge.clone(), pkt_flush(), b"0001".to_vec()].concat(),
        ),
        (
            "content response end",
            [smudge, pkt_flush(), b"0002".to_vec()].concat(),
        ),
    ];
    for (name, request) in requests {
        let mut input = build_handshake_input();
        input.extend(request);
        let mut output = Vec::new();
        let result = run_filter_loop(
            &mut &input[..],
            &mut output,
            AppContext::default(),
            Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
            None,
            None,
            None,
            None,
            Arc::new(std::sync::Mutex::new(None)),
        );
        assert!(result.is_err() && output == expected, "{name}: {result:?}");
    }
}

#[test]
fn handshake_requires_the_final_capability_flush() {
    let mut input = build_handshake_input();
    input.truncate(input.len() - 4);
    assert!(handshake(&mut &input[..], &mut Vec::new()).is_err());
}

#[test]
fn read_smudge_input_collects_pointer_candidate_across_packets() {
    let mut input = Vec::new();
    input.extend(pkt_data(b"hello "));
    input.extend(pkt_data(b"world"));
    input.extend(pkt_flush());

    let content = read_smudge_input_until_flush(&mut PktLineReader::from_slice(&input)).unwrap();
    assert!(matches!(
        content,
        SmudgeInput::PointerCandidate(bytes) if bytes == b"hello world"
    ));
}

#[test]
fn read_smudge_input_supports_pointer_split_at_every_byte() {
    let pointer = crab_types::pointer::Pointer {
        file_hash: [7; 32],
        size: 42,
        shard_hint: Some([8; 32]),
    }
    .serialize();
    let mut input = Vec::new();
    for byte in &pointer {
        input.extend(pkt_data(std::slice::from_ref(byte)));
    }
    input.extend(pkt_flush());

    let content = read_smudge_input_until_flush(&mut PktLineReader::from_slice(&input)).unwrap();
    assert!(matches!(
        content,
        SmudgeInput::PointerCandidate(bytes) if bytes == pointer
    ));
}

#[test]
fn read_smudge_input_spools_large_passthrough_across_many_packets() {
    let body = (0..(MAX_LFS_POINTER_SIZE * 3 + 17))
        .map(|idx| (idx % 251) as u8)
        .collect::<Vec<_>>();
    let mut input = Vec::new();
    for chunk in body.chunks(7) {
        input.extend(pkt_data(chunk));
    }
    input.extend(pkt_flush());

    let content = read_smudge_input_until_flush(&mut PktLineReader::from_slice(&input)).unwrap();
    let SmudgeInput::PassthroughFile(path) = content else {
        panic!("large non-pointer input must be spooled");
    };
    assert_eq!(std::fs::read(path).unwrap(), body);
}

#[test]
fn read_smudge_input_retains_direct_lfs_parse_size_boundary() {
    let mut body = b"version https://git-lfs.github.com/spec/v1\noid sha256:0000000000000000000000000000000000000000000000000000000000000000\nsize 1\n".to_vec();
    body.resize(MAX_LFS_POINTER_SIZE, b'\n');
    let mut input = Vec::new();
    for chunk in body.chunks(11) {
        input.extend(pkt_data(chunk));
    }
    input.extend(pkt_flush());

    let content = read_smudge_input_until_flush(&mut PktLineReader::from_slice(&input)).unwrap();

    assert!(matches!(
        content,
        SmudgeInput::PointerCandidate(bytes) if bytes == body
    ));
}

#[test]
fn full_clean_session() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let mut input = build_handshake_input();

    // Send a clean command.
    input.extend(pkt_text("command=clean"));
    input.extend(pkt_text("pathname=test.bin"));
    input.extend(pkt_flush());
    // Content.
    input.extend(pkt_data(b"file content here"));
    input.extend(pkt_flush());

    // EOF after one command.
    let mut output = Vec::new();
    let ctx = AppContext::default();
    let staging_root = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();

    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unopened {
            staging_root: staging_root.path().to_path_buf(),
        })),
        None,
        None,
        None,
        Some(rt.handle().clone()),
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    // Should contain handshake + status=success.
    assert!(output_str.contains("git-filter-server"));
    assert!(output_str.contains("status=success"));
}

#[test]
fn clean_creates_missing_fresh_staging_root() {
    let mut input = build_handshake_input();
    input.extend(pkt_text("command=clean"));
    input.extend(pkt_text("pathname=payload.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(b"fresh repo content"));
    input.extend(pkt_flush());

    let repo = tempfile::tempdir().unwrap();
    let staging_root = repo.path().join(".crab").join("staging");
    assert!(
        !staging_root.exists(),
        "regression setup must start before staging exists"
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        AppContext::default(),
        Arc::new(std::sync::Mutex::new(LazyStaging::from_root(Some(
            staging_root.clone(),
        )))),
        None,
        None,
        None,
        Some(rt.handle().clone()),
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));
    assert!(
        staging_root.join("index.db").exists(),
        "first clean should create the staging database"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_clean_waits_past_retired_short_flock_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let first = StagingArea::open(root.clone())
        .await
        .expect("first writer open");
    let cell = Arc::new(std::sync::Mutex::new(LazyStaging::Unopened {
        staging_root: root,
    }));

    let acquiring_cell = Arc::clone(&cell);
    let acquire_task = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let result = acquire_writer(acquiring_cell.as_ref()).await;
        (result, started.elapsed())
    });

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !acquire_task.is_finished(),
        "second writer should wait while the first writer holds staging"
    );

    tokio::time::sleep(std::time::Duration::from_millis(3_200)).await;
    assert!(
        !acquire_task.is_finished(),
        "filter clean should stay queued beyond the retired 3s filter-only lock budget"
    );

    first.close().await.expect("close first writer");

    let (result, waited) = acquire_task.await.expect("acquire task");
    let writer = match result {
        StagingAcquire::Writer(sa) => sa,
        StagingAcquire::Locked { holder_pid } => {
            panic!("filter clean timed out instead of queueing; holder_pid={holder_pid:?}")
        }
        StagingAcquire::Unavailable => panic!("filter clean failed to open staging"),
    };
    assert!(
        waited >= std::time::Duration::from_secs(3),
        "filter clean acquired staging before proving the retired short budget was gone"
    );
    drop(writer);

    let final_staging = {
        let mut guard = cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::replace(&mut *guard, LazyStaging::Unavailable)
    };
    match final_staging {
        LazyStaging::Writer(sa) => {
            let staging = Arc::try_unwrap(sa).ok().expect("only cell holds writer");
            staging.close().await.expect("close filter writer");
        }
        _ => panic!("acquired writer should be cached in the lazy staging cell"),
    }
}

#[test]
fn lazy_smudge_passes_pointer_through_unchanged() {
    use crate::core::config::{CheckoutConfig, Config};
    use tokio_util::sync::CancellationToken;

    let config = Config {
        checkout: CheckoutConfig { lazy: true },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());

    let mut input = build_handshake_input();

    // Build a valid pointer to use as smudge input.
    let pointer_bytes = b"version https://crab.dev/spec/v1\n\
file-hash 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n\
size 1048576\n";

    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=model.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(pointer_bytes));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));

    // Verify the pointer bytes appear in the output unchanged.
    // The output contains packet-line framing, so check the raw bytes
    // are embedded within.
    assert!(
        output
            .windows(pointer_bytes.len())
            .any(|w| w == pointer_bytes),
        "pointer bytes should pass through unchanged in lazy mode"
    );
}

#[test]
fn lazy_false_does_not_short_circuit_smudge() {
    // With lazy=false (default), smudge should go through the normal path.
    let ctx = AppContext::default();
    assert!(!ctx.config().checkout.lazy);

    let mut input = build_handshake_input();

    let content = b"some file content";
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=file.txt"));
    input.extend(pkt_flush());
    input.extend(pkt_data(content));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));
}

#[test]
fn lazy_smudge_does_not_affect_clean_path() {
    use crate::core::config::{CheckoutConfig, Config};
    use tokio_util::sync::CancellationToken;

    let filter_worktree = tempfile::tempdir().unwrap();
    let git_dir = filter_worktree.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    let _git_env = GitEnvGuard::set(&git_dir, filter_worktree.path(), &git_dir);

    let config = Config {
        checkout: CheckoutConfig { lazy: true },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());

    let mut input = build_handshake_input();

    // Clean command should still produce a pointer regardless of lazy mode.
    input.extend(pkt_text("command=clean"));
    input.extend(pkt_text("pathname=test.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(b"file content here"));
    input.extend(pkt_flush());

    let staging_root = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unopened {
            staging_root: staging_root.path().to_path_buf(),
        })),
        None,
        None,
        None,
        Some(rt.handle().clone()),
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));
    // The clean path should produce a pointer (contains version line).
    assert!(
        output
            .windows(b"version https://crab.build/spec/v1".len())
            .any(|w| w == b"version https://crab.build/spec/v1"),
        "clean path should produce a pointer even with lazy=true"
    );
}

#[test]
fn lfs_pointer_lazy_smudge_passes_through() {
    use crate::core::config::{CheckoutConfig, Config};
    use crab_git::lfs_pointer::LfsPointer;
    use tokio_util::sync::CancellationToken;

    let config = Config {
        checkout: CheckoutConfig { lazy: true },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());

    // Build a valid LFS pointer.
    let oid = [0xABu8; 32];
    let lfs_pointer = LfsPointer {
        oid,
        size: 1024,
        extensions: Vec::new(),
    };
    let pointer_bytes = lfs_pointer.serialize();

    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=model.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(&pointer_bytes));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));

    // LFS pointer should pass through unchanged in lazy mode.
    assert!(
        output
            .windows(pointer_bytes.len())
            .any(|w| w == pointer_bytes.as_slice()),
        "LFS pointer bytes should pass through unchanged in lazy mode"
    );
}

#[test]
fn partial_response_write_failure_does_not_start_another_response() {
    #[derive(Clone, Copy, Debug)]
    enum Fault {
        Error,
        Zero,
        Panic,
        Flush,
    }
    struct FailOnceWriter {
        bytes: Vec<u8>,
        fail_at: usize,
        failed: bool,
        writes_after_failure: usize,
        fault: Fault,
    }
    impl Write for FailOnceWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.failed {
                self.writes_after_failure += 1;
            } else if self.bytes.len() == self.fail_at && !matches!(self.fault, Fault::Flush) {
                self.failed = true;
                return match self.fault {
                    Fault::Zero => Ok(0),
                    Fault::Panic => panic!("injected response write panic"),
                    _ => Err(io::Error::other("injected response write failure")),
                };
            }
            let count = if self.failed || matches!(self.fault, Fault::Flush) {
                bytes.len()
            } else {
                bytes.len().min(self.fail_at - self.bytes.len())
            };
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.failed {
                self.writes_after_failure += 1;
            } else if matches!(self.fault, Fault::Flush) && self.bytes.len() >= self.fail_at {
                self.failed = true;
                return Err(io::Error::other("injected response flush failure"));
            }
            Ok(())
        }
    }
    let mut handshake_output = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut handshake_output).unwrap();
    let mut input = build_handshake_input();
    for pathname in ["first.txt", "next.txt"] {
        input.extend(pkt_text("command=smudge"));
        input.extend(pkt_text(&format!("pathname={pathname}")));
        input.extend(pkt_flush());
        input.extend(pkt_data(b"ordinary content"));
        input.extend(pkt_flush());
    }
    for fault in [Fault::Error, Fault::Zero, Fault::Panic, Fault::Flush] {
        for offset in [1, 2, 27, 45] {
            let mut output = FailOnceWriter {
                bytes: Vec::new(),
                fail_at: handshake_output.len() + offset,
                failed: false,
                writes_after_failure: 0,
                fault,
            };
            let result = run_filter_loop(
                &mut &input[..],
                &mut output,
                AppContext::default(),
                Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
                None,
                None,
                None,
                None,
                Arc::new(std::sync::Mutex::new(None)),
            );
            assert!(
                result.is_err() && output.failed && output.writes_after_failure == 0,
                "fault {fault:?} at response byte {offset}"
            );
        }
    }
}

#[test]
fn content_read_failure_ends_with_error_status_at_a_packet_boundary() {
    let mut bytes = Vec::new();
    let mut response = FilterResponse::new(&mut bytes);
    response
        .content_response(|output| {
            write_content(output, b"partial content")?;
            Err(CrabError::Io(io::Error::other(
                "injected content read failure",
            )))
        })
        .unwrap_err();
    let mut expected = pkt_text("status=success");
    expected.extend(pkt_flush());
    expected.extend(pkt_data(b"partial content"));
    expected.extend(pkt_flush());
    expected.extend(pkt_text("status=error"));
    expected.extend(pkt_flush());
    assert_eq!(bytes, expected);
}

#[tokio::test]
async fn filter_process_discards_buffered_output_after_transport_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OutputProbe {
        written: usize,
        fail_at: usize,
        attempts: Arc<AtomicUsize>,
        panic_on_failure: bool,
    }
    impl Write for OutputProbe {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.written == self.fail_at {
                self.attempts.fetch_add(1, Ordering::SeqCst);
                assert!(!self.panic_on_failure, "injected buffered transport panic");
                return Err(io::Error::other("injected buffered transport failure"));
            }
            let count = bytes.len().min(self.fail_at - self.written);
            self.written += count;
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut handshake_output = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut handshake_output).unwrap();
    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=plain.txt"));
    input.extend(pkt_flush());
    input.extend(pkt_data(b"ordinary content"));
    input.extend(pkt_flush());
    for fail_at in [2, handshake_output.len() + 2] {
        for panic_on_failure in [false, true] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let output = OutputProbe {
                written: 0,
                fail_at,
                attempts: Arc::clone(&attempts),
                panic_on_failure,
            };
            let result = run_filter_process(
                io::Cursor::new(input.clone()),
                output,
                AppContext::default(),
                None,
                None,
                None,
                #[cfg(unix)]
                None,
            )
            .await;
            assert!(result.is_err() && attempts.load(Ordering::SeqCst) == 1);
        }
    }
}

#[test]
fn lfs_stream_rejects_cache_changes_after_validation() {
    use sha2::{Digest, Sha256};

    let repo = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    let git_dir = repo.path().join(".git");
    let _env = GitEnvGuard::set(&git_dir, repo.path(), &git_dir);
    let body = b"verified LFS content";
    let pointer = crab_git::lfs_pointer::LfsPointer {
        oid: Sha256::digest(body).into(),
        size: body.len() as u64,
        extensions: Vec::new(),
    };
    let lfs_dir = git_dir.join("lfs");
    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());
    for changed in [Vec::new(), vec![0; body.len()], vec![0; body.len() + 1]] {
        let path =
            crate::lfs::cache::install_bytes(&lfs_dir, &pointer.oid, pointer.size, body).unwrap();
        let source = try_stream_lfs_smudge(
            &pointer.serialize(),
            "model.bin",
            &LfsStoreSource::eager(None),
            &session,
            false,
            None,
        )
        .unwrap()
        .unwrap();
        std::fs::write(path, &changed).unwrap();
        let mut bytes = Vec::new();
        let result = FilterResponse::new(&mut bytes)
            .content_response(|output| write_smudge_output(output, &source));
        assert!(
            matches!(result, Err(CrabError::LfsObjectCorrupt { .. })),
            "changed {}-byte cache must not complete successfully",
            changed.len()
        );
    }
}

#[test]
fn disappearing_lfs_cache_reports_a_final_error_and_preserves_the_next_request() {
    use sha2::{Digest, Sha256};

    struct RemovingWriter {
        bytes: Vec<u8>,
        cache_path: PathBuf,
        remove_at: usize,
        removed: bool,
    }
    impl Write for RemovingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            if !self.removed && self.bytes.len() >= self.remove_at {
                std::fs::remove_file(&self.cache_path)?;
                self.removed = true;
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let repo = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    let git_dir = repo.path().join(".git");
    let _env = GitEnvGuard::set(&git_dir, repo.path(), &git_dir);
    let body = b"verified LFS content";
    let pointer = crab_git::lfs_pointer::LfsPointer {
        oid: Sha256::digest(body).into(),
        size: body.len() as u64,
        extensions: Vec::new(),
    };
    let lfs_dir = git_dir.join("lfs");
    crate::lfs::cache::install_bytes(&lfs_dir, &pointer.oid, pointer.size, body).unwrap();
    let mut expected = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
    expected.extend(pkt_text("status=success"));
    expected.extend(pkt_flush());
    let mut output = RemovingWriter {
        bytes: Vec::new(),
        cache_path: crate::lfs::cache::object_path(&lfs_dir, &pointer.oid),
        remove_at: expected.len(),
        removed: false,
    };
    expected.extend(pkt_flush());
    expected.extend(pkt_text("status=error"));
    expected.extend(pkt_flush());
    expected.extend(pkt_text("status=success"));
    expected.extend(pkt_flush());
    expected.extend(pkt_data(b"next file"));
    expected.extend(pkt_flush());
    expected.extend(pkt_flush());
    let mut input = build_handshake_input();
    for (path, content) in [
        ("cached.bin", pointer.serialize()),
        ("readme.txt", b"next file".to_vec()),
    ] {
        input.extend(pkt_text("command=smudge"));
        input.extend(pkt_text(&format!("pathname={path}")));
        input.extend(pkt_flush());
        input.extend(pkt_data(&content));
        input.extend(pkt_flush());
    }
    run_filter_loop(
        &mut &input[..],
        &mut output,
        AppContext::default(),
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();
    assert!(output.removed && output.bytes == expected);
}

#[test]
fn failed_smudge_preserves_the_next_request() {
    assert_failed_smudge_preserves_the_next_request(LfsStoreSource::eager(None));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_delayed_smudge_reports_error_and_preserves_the_next_request() {
    let (_directory, queue) = crate::git::prefetch::queue();
    let queue = Arc::new(queue);
    queue
        .submit(
            "missing.bin".into(),
            crab_types::pointer::Pointer {
                file_hash: *blake3::hash(b"missing").as_bytes(),
                size: 7,
                shard_hint: None,
            },
        )
        .await;
    let mut input = build_handshake_input();
    input.extend(pkt_text("command=list_available_blobs"));
    input.extend(pkt_flush());
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=missing.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_flush());
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=readme.txt"));
    input.extend(pkt_flush());
    input.extend(pkt_data(b"next file"));
    input.extend(pkt_flush());
    let handle = tokio::runtime::Handle::current();
    let worker_queue = Arc::clone(&queue);
    let result = tokio::task::spawn_blocking(move || {
        let mut output = Vec::new();
        run_filter_loop(
            &mut &input[..],
            &mut output,
            AppContext::default(),
            Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
            None,
            Some(worker_queue),
            None,
            Some(handle),
            Arc::new(std::sync::Mutex::new(None)),
        )
        .map(|()| output)
    })
    .await;
    queue.drain_for_shutdown().await;
    let output = result.unwrap().unwrap();
    let mut expected = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
    write_available_blobs_response(&mut expected, &["missing.bin".into()]).unwrap();
    expected.extend(pkt_text("status=error"));
    expected.extend(pkt_flush());
    expected.extend(pkt_text("status=success"));
    expected.extend(pkt_flush());
    expected.extend(pkt_data(b"next file"));
    expected.extend(pkt_flush());
    expected.extend(pkt_flush());
    assert_eq!(output, expected);
}

#[test]
fn panicking_smudge_preserves_the_next_request() {
    assert_failed_smudge_preserves_the_next_request(LfsStoreSource::new(
        None,
        Some(Arc::new(|| panic!("injected remote resolution panic"))),
    ));
}

fn assert_failed_smudge_preserves_the_next_request(source: LfsStoreSource) {
    let repo = tempfile::tempdir().unwrap();
    let git_dir = repo.path().join(".git");
    std::fs::create_dir(&git_dir).unwrap();
    let _env = GitEnvGuard::set(&git_dir, repo.path(), &git_dir);
    let pointer = crab_git::lfs_pointer::LfsPointer {
        oid: [0xab; 32],
        size: 1024,
        extensions: Vec::new(),
    };
    let content = b"ordinary content after a failed request";
    let mut input = build_handshake_input();
    for (path, body) in [
        ("missing.bin", pointer.serialize()),
        ("readme.txt", content.to_vec()),
    ] {
        input.extend(pkt_text("command=smudge"));
        input.extend(pkt_text(&format!("pathname={path}")));
        input.extend(pkt_flush());
        input.extend(pkt_data(&body));
        input.extend(pkt_flush());
    }
    let mut output = Vec::new();
    run_filter_loop_with_lfs_source(
        &mut &input[..],
        &mut output,
        AppContext::default(),
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        source,
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
        #[cfg(unix)]
        None,
    )
    .unwrap();
    let mut expected = Vec::new();
    handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
    expected.extend(pkt_text("status=error"));
    expected.extend(pkt_flush());
    expected.extend(pkt_text("status=success"));
    expected.extend(pkt_flush());
    expected.extend(pkt_data(content));
    expected.extend(pkt_flush());
    expected.extend(pkt_flush());
    assert_eq!(output, expected);
}

#[test]
fn non_lazy_lfs_smudge_fails_without_remote_store() {
    use crab_git::lfs_pointer::LfsPointer;

    let repo = tempfile::tempdir().unwrap();
    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());
    let pointer = LfsPointer {
        oid: [0xabu8; 32],
        size: 1024,
        extensions: Vec::new(),
    };

    let error = smudge_content(
        &pointer.serialize(),
        "model.bin",
        false,
        &LfsStoreSource::eager(None),
        &session,
        None,
        None,
    )
    .unwrap_err();

    assert!(matches!(error, CrabError::Configuration { .. }));
}

#[cfg(unix)]
#[test]
fn filter_errors_reply_after_flush_without_waiting_for_the_next_request() {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let repo = tempfile::tempdir().unwrap();
    let git_dir = repo.path().join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir(git_dir.join("refs")).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(repo.path().join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
    // A non-directory cache root fails clean before its remaining packets.
    std::fs::write(git_dir.join("lfs"), "not a directory").unwrap();
    let _env = GitEnvGuard::set(&git_dir, repo.path(), &git_dir);
    let pointer = crab_git::lfs_pointer::LfsPointer {
        oid: [0xab; 32],
        size: 1024,
        extensions: Vec::new(),
    };

    for command in ["clean", "smudge"] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let read_end = server.try_clone().unwrap();
        let worker = std::thread::spawn(move || {
            run_filter_loop(
                BufReader::new(read_end),
                BufWriter::new(server),
                AppContext::default(),
                Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
                None,
                None,
                None,
                None,
                Arc::new(std::sync::Mutex::new(None)),
            )
        });
        // Always close the peer and join, including timeout/assertion failure.
        let exchange = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.write_all(&build_handshake_input()).unwrap();
            let mut expected = Vec::new();
            handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
            let mut received = vec![0; expected.len()];
            client.read_exact(&mut received).unwrap();
            assert_eq!(received, expected);

            client
                .write_all(&pkt_text(&format!("command={command}")))
                .unwrap();
            client.write_all(&pkt_text("pathname=missing.bin")).unwrap();
            client.write_all(&pkt_flush()).unwrap();
            let body = if command == "clean" {
                vec![0x5a; MAX_LFS_POINTER_SIZE * 2]
            } else {
                pointer.serialize()
            };
            client.write_all(&pkt_data(&body)).unwrap();
            client
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            let pending = client.read(&mut [0]);
            assert!(
                matches!(pending, Err(ref e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
            );
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            if command == "clean" {
                client.write_all(&pkt_data(b"unread clean tail")).unwrap();
            }
            client.write_all(&pkt_flush()).unwrap();
            let mut expected = pkt_text("status=error");
            expected.extend(pkt_flush());
            let mut received = vec![0; expected.len()];
            client.read_exact(&mut received).unwrap();
            assert_eq!(received, expected);

            // A bodyless delay query must not borrow the following smudge.
            client
                .write_all(&pkt_text("command=list_available_blobs"))
                .unwrap();
            client.write_all(&pkt_flush()).unwrap();
            let mut expected = pkt_flush();
            expected.extend(pkt_text("status=success"));
            expected.extend(pkt_flush());
            let mut received = vec![0; expected.len()];
            client.read_exact(&mut received).unwrap();
            assert_eq!(received, expected);
            client.write_all(&pkt_text("command=smudge")).unwrap();
            client.write_all(&pkt_text("pathname=readme.txt")).unwrap();
            client.write_all(&pkt_flush()).unwrap();
            client.write_all(&pkt_data(b"next file")).unwrap();
            client.write_all(&pkt_flush()).unwrap();
            let mut expected = pkt_text("status=success");
            expected.extend(pkt_flush());
            expected.extend(pkt_data(b"next file"));
            expected.extend(pkt_flush());
            expected.extend(pkt_flush());
            let mut received = vec![0; expected.len()];
            client.read_exact(&mut received).unwrap();
            assert_eq!(received, expected);
        }));
        let _ = client.shutdown(Shutdown::Both);
        worker.join().unwrap().unwrap();
        exchange.unwrap();
    }
}

#[test]
fn skip_download_errors_preserves_pointer_without_remote_store() {
    use crab_git::lfs_pointer::LfsPointer;

    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join(".lfsconfig"),
        "[lfs]\n    skipdownloaderrors = true\n",
    )
    .unwrap();
    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());
    let pointer = LfsPointer {
        oid: [0xabu8; 32],
        size: 1024,
        extensions: Vec::new(),
    };
    let pointer_bytes = pointer.serialize();

    let result = smudge_content(
        &pointer_bytes,
        "model.bin",
        false,
        &LfsStoreSource::eager(None),
        &session,
        None,
        None,
    )
    .unwrap();

    assert_eq!(output_bytes(&result), pointer_bytes);
}

#[tokio::test]
async fn lfs_pointer_non_lazy_smudge_downloads_content() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    use crate::core::config::{CheckoutConfig, Config};
    use crab_git::lfs_pointer::LfsPointer;
    use crab_storage::{RetryPolicy, Store};
    use object_store::memory::InMemory;
    use sha2::{Digest, Sha256};
    use tokio_util::sync::CancellationToken;

    let config = Config {
        checkout: CheckoutConfig { lazy: false },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());

    // Set up an in-memory LFS object store with content.
    let original_content = b"hello LFS smudge world";
    let sha256_hash = Sha256::digest(original_content);
    let mut oid = [0u8; 32];
    oid.copy_from_slice(&sha256_hash);

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    let store = Store::with_retry(inner, policy);
    let lfs_store = Arc::new(LfsObjectStore::new(store, "repo"));

    // Stage the content.
    lfs_store
        .put(&oid, bytes::Bytes::from(original_content.to_vec()))
        .await
        .unwrap();

    // Build a valid LFS pointer for this content.
    let lfs_pointer = LfsPointer {
        oid,
        size: original_content.len() as u64,
        extensions: Vec::new(),
    };
    let pointer_bytes = lfs_pointer.serialize();

    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=model.bin"));
    input.extend(pkt_flush());
    input.extend(pkt_data(&pointer_bytes));
    input.extend(pkt_flush());

    let lfs_store_clone = Some(Arc::clone(&lfs_store));
    let mut output = Vec::new();

    // Run inside spawn_blocking since smudge_content uses block_on.
    tokio::task::spawn_blocking(move || {
        run_filter_loop(
            &mut &input[..],
            &mut output,
            ctx,
            Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
            lfs_store_clone,
            None,
            None,
            None,
            Arc::new(std::sync::Mutex::new(None)),
        )
        .unwrap();

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains("status=success"));

        // The output should contain the original content, not the pointer.
        assert!(
            output
                .windows(original_content.len())
                .any(|w| w == original_content),
            "non-lazy LFS smudge should return the original file content"
        );

        // The output should NOT contain the LFS pointer version line.
        assert!(
            !output
                .windows(b"version https://git-lfs.github.com/spec/v1".len())
                .any(|w| w == b"version https://git-lfs.github.com/spec/v1"),
            "non-lazy LFS smudge should not return the pointer"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn lfs_process_smudge_honors_fetch_filters() {
    use crab_git::lfs_pointer::LfsPointer;
    use crab_storage::{RetryPolicy, Store};
    use object_store::memory::InMemory;
    use sha2::{Digest, Sha256};

    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join(".lfsconfig"),
        "[lfs]\n    fetchinclude = allowed\n",
    )
    .unwrap();

    let mut session = super::super::clean::CleanSession::new(AppContext::default());
    session.set_repo_root(repo.path().to_path_buf());

    let original_content = b"filtered LFS object content";
    let sha256_hash = Sha256::digest(original_content);
    let mut oid = [0u8; 32];
    oid.copy_from_slice(&sha256_hash);

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    let store = Store::with_retry(inner, policy);
    let lfs_store = Arc::new(LfsObjectStore::new(store, "repo"));
    lfs_store
        .put(&oid, bytes::Bytes::from_static(original_content))
        .await
        .unwrap();

    let pointer_bytes = LfsPointer {
        oid,
        size: original_content.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();

    tokio::task::spawn_blocking(move || {
        let excluded = smudge_content(
            &pointer_bytes,
            "blocked/model.bin",
            false,
            &LfsStoreSource::eager(Some(Arc::clone(&lfs_store))),
            &session,
            None,
            None,
        )
        .unwrap();
        assert_eq!(output_bytes(&excluded), pointer_bytes);

        let included = smudge_content(
            &pointer_bytes,
            "allowed/model.bin",
            false,
            &LfsStoreSource::eager(Some(Arc::clone(&lfs_store))),
            &session,
            None,
            None,
        )
        .unwrap();
        assert_eq!(output_bytes(&included), original_content);
    })
    .await
    .unwrap();
}

#[test]
fn non_pointer_content_passes_through_unchanged() {
    let ctx = AppContext::default();

    let content = b"this is just regular file content, not a pointer";

    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=readme.txt"));
    input.extend(pkt_flush());
    input.extend(pkt_data(content));
    input.extend(pkt_flush());

    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        ctx,
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let output_str = String::from_utf8_lossy(&output);
    assert!(output_str.contains("status=success"));

    // Non-pointer content should pass through unchanged.
    assert!(
        output.windows(content.len()).any(|w| w == content),
        "non-pointer content should pass through unchanged"
    );
}

#[test]
fn large_non_pointer_smudge_roundtrips_after_request_flush() {
    let body = (0..(MAX_LFS_POINTER_SIZE * 3 + 17))
        .map(|idx| (idx % 251) as u8)
        .collect::<Vec<_>>();
    let mut input = build_handshake_input();
    input.extend(pkt_text("command=smudge"));
    input.extend(pkt_text("pathname=large.bin"));
    input.extend(pkt_flush());
    for chunk in body.chunks(7) {
        input.extend(pkt_data(chunk));
    }
    input.extend(pkt_flush());

    let mut output = Vec::new();
    run_filter_loop(
        &mut &input[..],
        &mut output,
        AppContext::default(),
        Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
        None,
        None,
        None,
        None,
        Arc::new(std::sync::Mutex::new(None)),
    )
    .unwrap();

    let status = output
        .windows(b"status=success".len())
        .position(|window| window == b"status=success")
        .unwrap();
    let content = output
        .windows(body.len())
        .position(|window| window == body)
        .unwrap();
    assert!(status < content);
}

#[test]
fn file_index_checker_router_preserves_storage_scope() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(object_store::memory::InMemory::new());
    let scope = crate::auth::StorageScope {
        repo_prefix: "scoped/repo".to_owned(),
        global_prefix: "scoped/global".to_owned(),
        source_repo: "org/repo".to_owned(),
        scope_hash: "scope-hash".to_owned(),
    };
    let store = crate::storage::store::Store::new(inner).with_storage_scope(scope);

    let router = file_index_checker_router(
        store,
        "org/repo".to_owned(),
        &AppContext::default(),
        rt.handle(),
    );

    assert_eq!(router.repo_prefix(), "scoped/repo");
    assert_eq!(router.global_prefix(), "scoped/global");
}

// --- PktLineReader tests ---

#[test]
fn malformed_content_ends_session_without_a_response() {
    for malformed in [b"zzzz".as_slice(), b"0008ab", b"000"] {
        let mut input = build_handshake_input();
        input.extend(pkt_text("command=smudge"));
        input.extend(pkt_text("pathname=broken.txt"));
        input.extend(pkt_flush());
        input.extend(malformed);
        let mut output = Vec::new();
        let result = run_filter_loop(
            &mut &input[..],
            &mut output,
            AppContext::default(),
            Arc::new(std::sync::Mutex::new(LazyStaging::Unavailable)),
            None,
            None,
            None,
            None,
            Arc::new(std::sync::Mutex::new(None)),
        );
        let mut expected = Vec::new();
        handshake(&mut &build_handshake_input()[..], &mut expected).unwrap();
        assert!(result.is_err() && output == expected);
    }
}

#[tokio::test]
async fn packet_byte_stream_preserves_bytes_and_next_command_boundary() {
    use tokio::io::AsyncReadExt;

    let payload = (0..2 * 1024 * 1024 + 17)
        .map(|index| ((index * 41) ^ (index >> 8)) as u8)
        .collect::<Vec<_>>();
    for output_size in [1, PKT_LINE_MAX_BODY, crab_staging::stream::READ_BUF_SIZE] {
        let prefix_len = 137;
        let mut framed = Vec::new();
        for packet in payload[prefix_len..].chunks(4093) {
            framed.extend(pkt_data(packet));
        }
        framed.extend(pkt_flush());
        let boundary = framed.len() as u64;
        framed.extend(pkt_text("command=clean"));
        let mut cursor = std::io::Cursor::new(framed);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut actual = Vec::new();
        {
            let mut reader = PktLineReader::from_read(&mut cursor);
            let mut stream = reader.byte_stream(payload[..prefix_len].to_vec(), false, &cancel);
            let mut buffer = vec![0; output_size];
            loop {
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                actual.extend_from_slice(&buffer[..count]);
            }
            assert!(stream.take_error().is_none());
        }
        assert!(actual == payload && cursor.position() == boundary);
    }
}

#[tokio::test]
async fn packet_byte_stream_rejects_framing_failure_after_valid_prefix() {
    use tokio::io::AsyncReadExt;

    for suffix in [b"zzzz".as_slice(), b"0008abc", b"0001"] {
        let mut input = pkt_data(b"valid prefix");
        input.extend_from_slice(suffix);
        let mut reader = PktLineReader::from_slice(&input);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut stream = reader.byte_stream(Vec::new(), false, &cancel);
        let mut actual = Vec::new();
        let result = stream.read_to_end(&mut actual).await;
        let original = stream.take_error();
        assert!(
            result.is_err()
                && actual == b"valid prefix"
                && matches!(original, Some(CrabError::Io(_)))
        );
    }
}

#[test]
fn pkt_line_reader_terminal_states_do_not_consume_another_packet() {
    for terminal in [b"0000", b"zzzz"] {
        let mut input = terminal.to_vec();
        input.extend(pkt_data(b"next request"));
        let mut cursor = io::Cursor::new(input);
        {
            let mut reader = PktLineReader::from_read(&mut cursor);
            for _ in 0..2 {
                match reader.read_packet() {
                    Ok(None) if terminal == b"0000" => {}
                    Err(_) if terminal == b"zzzz" => {}
                    other => panic!("unexpected terminal result: {other:?}"),
                }
            }
        }
        assert_eq!(cursor.position(), 4);
    }
}

#[test]
fn pkt_line_reader_does_not_resume_after_a_partial_read_panic() {
    struct PanickingRead<'a>(&'a mut io::Cursor<Vec<u8>>);
    impl Read for PanickingRead<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = buf.len().min(2);
            self.0.read_exact(&mut buf[..count])?;
            panic!("injected partial packet read panic");
        }
    }
    let mut cursor = io::Cursor::new(pkt_data(b"payload"));
    {
        let mut reader = PktLineReader::from_read(PanickingRead(&mut cursor));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = reader.read_packet();
        }));
        assert!(result.is_err());
        assert!(reader.read_packet().is_err());
    }
    assert_eq!(cursor.position(), 2);
}

#[test]
fn pkt_line_reader_reads_single_data_packet() {
    let mut input = Vec::new();
    input.extend(pkt_data(b"hello"));
    input.extend(pkt_flush());

    let mut reader = PktLineReader::from_slice(&input);
    let body = reader.read_packet().unwrap().unwrap().to_vec();
    assert_eq!(body, b"hello");
    assert!(reader.read_packet().unwrap().is_none());
}

#[test]
fn pkt_line_reader_reads_multiple_packets_then_flush() {
    let mut input = Vec::new();
    input.extend(pkt_data(b"one"));
    input.extend(pkt_data(b"two"));
    input.extend(pkt_data(b"three"));
    input.extend(pkt_flush());

    let mut reader = PktLineReader::from_slice(&input);
    let first = reader.read_packet().unwrap().unwrap().to_vec();
    let second = reader.read_packet().unwrap().unwrap().to_vec();
    let third = reader.read_packet().unwrap().unwrap().to_vec();
    assert_eq!(first, b"one");
    assert_eq!(second, b"two");
    assert_eq!(third, b"three");
    assert!(reader.read_packet().unwrap().is_none());
}

#[test]
fn pkt_line_reader_flush_only_stream() {
    let input = pkt_flush();
    let mut reader = PktLineReader::from_slice(&input);
    assert!(reader.read_packet().unwrap().is_none());
}

#[test]
fn pkt_line_reader_rejects_non_hex_header() {
    // Length header contains bytes outside ASCII hex ('z' is 0x7A).
    let input = b"zzzzbody";
    let mut reader = PktLineReader::from_slice(&input[..]);
    let err = reader.read_packet().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("pkt-line length header") || msg.contains("hex"),
        "expected framing error, got: {msg}"
    );
}

#[test]
fn pkt_line_reader_rejects_truncated_body() {
    // Header says 100 bytes total (96 body), but only 10 are present.
    let mut input = Vec::new();
    input.extend_from_slice(b"0064"); // 0x64 = 100
    input.extend_from_slice(&[0u8; 10]);

    let mut reader = PktLineReader::from_slice(&input);
    let err = reader.read_packet().unwrap_err();
    assert!(
        matches!(err, CrabError::Io(_)),
        "expected I/O error on short read, got: {err}"
    );
}

#[test]
fn pkt_line_reader_rejects_header_shorter_than_four() {
    // Length header `0003` < 4 is structurally impossible (header
    // itself is 4 bytes). Malformed framing.
    let input = b"0003";
    let mut reader = PktLineReader::from_slice(&input[..]);
    let err = reader.read_packet().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("shorter than header") || msg.contains("length"),
        "expected length-too-small error, got: {msg}"
    );
}

#[test]
fn pkt_line_reader_handles_max_size_packet() {
    // Maximum allowed body is 65_516 bytes (fff0 total - 4 header).
    let body = vec![0xABu8; PKT_LINE_MAX_BODY];
    let mut input = Vec::new();
    input.extend_from_slice(b"fff0");
    input.extend_from_slice(&body);
    input.extend(pkt_flush());

    let mut reader = PktLineReader::from_slice(&input);
    let got = reader.read_packet().unwrap().unwrap().to_vec();
    assert_eq!(got.len(), PKT_LINE_MAX_BODY);
    assert_eq!(got, body);
    assert!(reader.read_packet().unwrap().is_none());
}

#[test]
fn pkt_line_reader_from_read_matches_from_slice() {
    use std::io::Cursor;

    let mut input = Vec::new();
    input.extend(pkt_data(b"alpha"));
    input.extend(pkt_data(b"beta"));
    input.extend(pkt_flush());

    let mut via_slice = PktLineReader::from_slice(&input);
    let mut via_read = PktLineReader::from_read(Cursor::new(input.clone()));

    loop {
        let a = via_slice.read_packet().unwrap().map(<[u8]>::to_vec);
        let b = via_read.read_packet().unwrap().map(<[u8]>::to_vec);
        assert_eq!(a, b);
        if a.is_none() {
            break;
        }
    }
}

#[cfg(unix)]
#[test]
fn live_parent_survives_silence_until_input_or_eof() {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let (read_end, mut write_end) = UnixStream::pair().unwrap();
    let mut reader = ParentRead::new(
        read_end.try_clone().unwrap(),
        read_end.as_raw_fd(),
        Duration::from_millis(10),
    );
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        write_end.write_all(b"next command").unwrap();
    });
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    writer.join().unwrap();
    assert_eq!(bytes, b"next command");
}

#[cfg(unix)]
#[test]
fn changed_parent_ends_silent_session_with_open_pipe() {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let (read_end, _write_end) = UnixStream::pair().unwrap();
    let mut reader = ParentRead::new(
        read_end.try_clone().unwrap(),
        read_end.as_raw_fd(),
        Duration::from_millis(10),
    );
    // Model the saved identity of a parent that has since exited.
    reader.parent = 0;
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
}
