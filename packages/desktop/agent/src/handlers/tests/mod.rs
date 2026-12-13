use super::*;
use std::process::Stdio;
use tempfile::TempDir;

mod file_writes;

fn sh(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("git command spawn")
}

fn git_init_repo() -> (TempDir, PathBuf) {
    let td = tempfile::tempdir().expect("tempdir");
    let root = td.path().join("repo");
    std::fs::create_dir(&root).expect("repository directory");
    let out = sh(&root, &["init", "--initial-branch=main"]);
    assert!(out.status.success(), "git init: {:?}", out);
    let _ = sh(&root, &["config", "user.email", "test@example.com"]);
    let _ = sh(&root, &["config", "user.name", "Test User"]);
    (td, root)
}

#[cfg(unix)]
#[test]
fn repository_size_excludes_symlinks() {
    let root = TempDir::new().unwrap();
    let nested = root.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(root.path().join("first"), b"abc").unwrap();
    std::fs::write(nested.join("second"), b"de").unwrap();
    std::os::unix::fs::symlink(root.path(), nested.join("loop")).unwrap();
    std::os::unix::fs::symlink(root.path().join("missing"), nested.join("broken")).unwrap();

    assert_eq!(dir_size_bytes(root.path()), 5);
}

#[tokio::test]
async fn capabilities_describe_the_native_dispatcher_without_a_repository() {
    let state = State::new();
    let out = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let request = |method: &str| Request {
        jsonrpc: Some("2.0".into()),
        id: Some(json!(1)),
        method: method.into(),
        params: json!({}),
    };
    let result = handle(&state, request("capabilities"), out.clone())
        .await
        .unwrap();
    assert_eq!(result["protocol"], 1);
    assert_eq!(result["version"], env!("CARGO_PKG_VERSION"));
    let methods = result["methods"].as_array().unwrap();
    for method in [
        "capabilities",
        "ping",
        "open_local",
        "file_open",
        "file_chunks",
        "read_range",
        "file_materialize",
        "rpc/cancel",
        "close",
    ] {
        assert!(methods.contains(&json!(method)), "missing {method}");
    }
    assert_eq!(
        methods.len(),
        methods
            .iter()
            .map(Value::to_string)
            .collect::<std::collections::HashSet<_>>()
            .len()
    );
    for method in [
        "compress_file",
        "chunk_signatures",
        "watch_start",
        "unknown",
    ] {
        assert!(!methods.contains(&json!(method)));
        assert!(matches!(
            handle(&state, request(method), out.clone()).await,
            Err(AgentError::UnknownMethod(_))
        ));
    }
    assert_eq!(
        handle(&state, request("ping"), out).await.unwrap()["pong"],
        result["version"]
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_repository_open_does_not_replace_the_current_session() {
    let (_first_directory, first) = git_init_repo();
    let (_second_directory, second) = git_init_repo();
    let state = State::new();
    let repo = BrowseSession::open_local(&first, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state
        .insert("retained".into(), repo, Some(first.clone()))
        .await;
    drop(state.cancel_registry.register("opening".into()).await);
    state.cancel_registry.cancel("opening").await;
    let request = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": "open", "method": "open_local",
        "params": { "repo_id": "retained", "path": second, "op_id": "opening" }
    }))
    .unwrap();
    let result = handle(
        &state,
        request,
        Arc::new(tokio::sync::Mutex::new(tokio::io::stdout())),
    )
    .await;
    let retained = state.get_work_dir("retained").await.unwrap();
    state.shutdown().await.unwrap();
    assert!(matches!(result, Err(AgentError::OpCancelled { .. })) && retained == first);
}

#[tokio::test]
async fn complete_reads_enforce_limits_against_the_working_source() {
    let (_directory, root) = git_init_repo();
    std::fs::write(root.join("file.txt"), b"ok").unwrap();
    assert!(sh(&root, &["add", "file.txt"]).status.success());
    std::fs::write(root.join("file.txt"), vec![b'x'; 65536]).unwrap();
    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;
    for text in [true, false] {
        let params = serde_json::from_value(
            json!({ "repo_id": "test", "path": "file.txt", "max_bytes": 32 }),
        )
        .unwrap();
        let value = if text {
            read_text(&state, params).await
        } else {
            read_bytes(&state, params).await
        }
        .unwrap();
        let key = if text { "text" } else { "bytes_b64" };
        assert_eq!(
            (&value["truncated"], &value["size"], &value[key]),
            (&json!(true), &json!(65536), &Value::Null)
        );
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn retained_ranges_keep_the_capture_until_explicit_close() {
    let (_directory, root) = git_init_repo();
    std::fs::write(root.join("file.txt"), b"captured").unwrap();
    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root.clone())).await;
    let opened = file_open(
        &state,
        serde_json::from_value(json!({ "repo_id": "test", "path": "file.txt" })).unwrap(),
    )
    .await
    .unwrap();
    let file = || {
        serde_json::from_value(json!({ "repo_id": "test", "file_id": opened["file_id"] })).unwrap()
    };
    let (entered, started) = tokio::sync::oneshot::channel();
    let worker = state.clone();
    let id = file();
    let reading = tokio::spawn(async move {
        read_retained(&worker, id, Some("range".into()), |source| async move {
            entered.send(()).unwrap();
            while source.check_cancelled().is_ok() {
                tokio::task::yield_now().await;
            }
            source.read_range(0, 8).await?;
            Ok(Value::Null)
        })
        .await
    });
    started.await.unwrap();
    assert!(state.cancel_registry.cancel("range").await);
    assert!(reading.await.unwrap().unwrap_err().is_cancelled());
    std::fs::write(root.join("replacement"), b"replacement").unwrap();
    std::fs::rename(root.join("replacement"), root.join("file.txt")).unwrap();
    let range = || ReadRangeParams {
        file: file(),
        offset: 3,
        length: 8,
        op_id: None,
    };
    let bytes = read_range(&state, range()).await.unwrap();
    assert_eq!(
        bytes,
        json!({ "offset": 3, "length": 5, "bytes_b64": "dHVyZWQ=", "file_size": 8 })
    );
    file_close(&state, file()).await.unwrap();
    assert!(read_range(&state, range()).await.is_err());
    state.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn complete_reads_reject_untracked_symlinks_outside_the_repository() {
    let (directory, root) = git_init_repo();
    let outside = directory.path().join("outside.txt");
    std::fs::write(&outside, b"outside").unwrap();
    std::os::unix::fs::symlink(outside, root.join("link.txt")).unwrap();
    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;
    for text in [true, false] {
        let params =
            serde_json::from_value(json!({ "repo_id": "test", "path": "link.txt" })).unwrap();
        let error = if text {
            read_text(&state, params).await
        } else {
            read_bytes(&state, params).await
        }
        .unwrap_err();
        assert!(error.to_string().contains("outside the repository"));
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_read_cancellation_waits_for_work_and_closes_its_source() {
    let (_directory, root) = git_init_repo();
    std::fs::write(root.join("file.txt"), b"content").unwrap();
    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;
    for failure in [false, true] {
        let (entered, source) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let worker_state = state.clone();
        let operation = tokio::spawn(async move {
            read_source(
                &worker_state,
                PreviewParams {
                    repo_id: "test".into(),
                    path: "file.txt".into(),
                    rev: None,
                    op_id: Some("preview".into()),
                },
                |source| async move {
                    assert!(entered.send(source.clone()).is_ok());
                    released.await.unwrap();
                    if failure {
                        return Err(AgentError::Integrity {
                            algorithm: "BLAKE3",
                            expected: "expected".into(),
                            actual: "actual".into(),
                        });
                    }
                    let reader = preview::PreviewReader::new(source);
                    tokio::task::spawn_blocking(move || preview::numpy_npy(reader))
                        .await
                        .map_err(std::io::Error::other)?
                },
            )
            .await
        });
        let source = source.await.unwrap();
        assert!(state.cancel_registry.cancel("preview").await);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while source.check_cancelled().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(!operation.is_finished());
        release.send(()).unwrap();
        let result = operation.await.unwrap();
        if failure {
            assert!(matches!(result, Err(AgentError::Integrity { .. })));
        } else {
            assert!(matches!(result, Err(AgentError::OpCancelled { op_id }) if op_id == "preview"));
        }
        assert!(source.read_range(0, 1).await.is_err());
        assert!(!state.cancel_registry.cancel("preview").await);
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn git_config_get_returns_set_values() {
    let (_td, root) = git_init_repo();
    // Set a signing key in the repo config.
    let _ = sh(&root, &["config", "user.signingkey", "ABCDEF1234"]);
    let _ = sh(&root, &["config", "commit.gpgsign", "true"]);

    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;

    let params = GitConfigGetParams {
        repo_id: "test".into(),
        keys: vec![
            "user.signingkey".into(),
            "gpg.format".into(),
            "commit.gpgsign".into(),
        ],
    };

    let result = git_config_get(&state, params).await.unwrap();
    let values = result["values"].as_object().unwrap();

    assert_eq!(values["user.signingkey"].as_str(), Some("ABCDEF1234"));
    assert!(values["gpg.format"].is_null());
    assert_eq!(values["commit.gpgsign"].as_str(), Some("true"));
}

#[tokio::test]
async fn git_config_get_returns_null_for_unset_keys() {
    let (_td, root) = git_init_repo();

    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;

    let params = GitConfigGetParams {
        repo_id: "test".into(),
        keys: vec![
            "user.signingkey".into(),
            "gpg.format".into(),
            "nonexistent.key".into(),
        ],
    };

    let result = git_config_get(&state, params).await.unwrap();
    let values = result["values"].as_object().unwrap();

    // All should be null since we didn't set any of these.
    assert!(values["user.signingkey"].is_null());
    assert!(values["gpg.format"].is_null());
    assert!(values["nonexistent.key"].is_null());
}

#[tokio::test]
async fn git_config_get_ssh_format() {
    let (_td, root) = git_init_repo();
    // SSH signing: gpg.format=ssh without user.signingkey.
    let _ = sh(&root, &["config", "gpg.format", "ssh"]);

    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;

    let params = GitConfigGetParams {
        repo_id: "test".into(),
        keys: vec!["user.signingkey".into(), "gpg.format".into()],
    };

    let result = git_config_get(&state, params).await.unwrap();
    let values = result["values"].as_object().unwrap();

    // gpg.format is set, user.signingkey is not — signing should
    // still be considered available (SSH signing).
    assert!(values["user.signingkey"].is_null());
    assert_eq!(values["gpg.format"].as_str(), Some("ssh"));
}

#[tokio::test]
async fn list_refs_returns_branches_with_kind() {
    let (_td, root) = git_init_repo();
    // Create an initial commit so HEAD and main exist.
    std::fs::write(root.join("file.txt"), "hello").unwrap();
    let _ = sh(&root, &["add", "."]);
    let _ = sh(&root, &["commit", "-m", "init"]);
    // Create a second branch.
    let _ = sh(&root, &["branch", "feature"]);

    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;

    let result = list_refs(
        &state,
        ListRefsParams {
            repo_id: "test".into(),
            kinds: Vec::new(),
            max: None,
        },
    )
    .await
    .unwrap();
    let refs = result["refs"].as_array().unwrap();

    // Should have at least main and feature.
    let names: Vec<&str> = refs.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"main"), "expected 'main' in {names:?}");
    assert!(
        names.contains(&"feature"),
        "expected 'feature' in {names:?}"
    );

    // All should be kind "branch".
    for r in refs {
        assert_eq!(r["kind"].as_str(), Some("branch"));
    }

    // HEAD marker should be on main.
    let main_ref = refs
        .iter()
        .find(|r| r["name"].as_str() == Some("main"))
        .unwrap();
    assert_eq!(main_ref["is_head"].as_bool(), Some(true));
    let feature_ref = refs
        .iter()
        .find(|r| r["name"].as_str() == Some("feature"))
        .unwrap();
    assert_eq!(feature_ref["is_head"].as_bool(), Some(false));
}

#[tokio::test]
async fn list_refs_includes_ahead_behind_with_upstream() {
    let (_td, root) = git_init_repo();
    // Create an initial commit.
    std::fs::write(root.join("file.txt"), "hello").unwrap();
    let _ = sh(&root, &["add", "."]);
    let _ = sh(&root, &["commit", "-m", "init"]);

    // Set up a fake remote by cloning into a bare repo, then
    // adding it as a remote to the original.
    let bare_dir = root.join("bare.git");
    let _ = std::process::Command::new("git")
        .args([
            "clone",
            "--bare",
            root.to_str().unwrap(),
            bare_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let _ = sh(
        &root,
        &["remote", "add", "origin", bare_dir.to_str().unwrap()],
    );
    let _ = sh(&root, &["fetch", "origin"]);
    let _ = sh(&root, &["branch", "--set-upstream-to=origin/main", "main"]);

    // Make a local commit so we're ahead by 1.
    std::fs::write(root.join("file.txt"), "updated").unwrap();
    let _ = sh(&root, &["add", "."]);
    let _ = sh(&root, &["commit", "-m", "local change"]);

    let state = State::new();
    let repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state.insert("test".into(), repo, Some(root)).await;

    let result = list_refs(
        &state,
        ListRefsParams {
            repo_id: "test".into(),
            kinds: Vec::new(),
            max: None,
        },
    )
    .await
    .unwrap();
    let refs = result["refs"].as_array().unwrap();

    let main_ref = refs
        .iter()
        .find(|r| r["name"].as_str() == Some("main"))
        .unwrap();
    assert_eq!(main_ref["upstream"].as_str(), Some("origin/main"));
    assert_eq!(main_ref["ahead"].as_u64(), Some(1));
    // behind should be null (0 behind is reported as no "behind" segment).
    assert!(main_ref["behind"].is_null());
}

#[test]
fn parse_track_info_empty() {
    assert_eq!(parse_track_info(""), (None, None));
}

#[test]
fn parse_track_info_ahead_only() {
    assert_eq!(parse_track_info("ahead 3"), (Some(3), None));
}

#[test]
fn parse_track_info_behind_only() {
    assert_eq!(parse_track_info("behind 2"), (None, Some(2)));
}

#[test]
fn parse_track_info_both() {
    assert_eq!(parse_track_info("ahead 5, behind 2"), (Some(5), Some(2)));
}

#[tokio::test]
async fn open_local_initializes_private_state_at_git_root() {
    let (_td, root) = git_init_repo();
    let nested = root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let state = State::new();
    let opened = handle(
        &state,
        Request {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(1)),
            method: "open_local".into(),
            params: json!({ "repo_id": "local-root", "path": nested }),
        },
        Arc::new(tokio::sync::Mutex::new(tokio::io::stdout())),
    )
    .await;
    state.shutdown().await.unwrap();
    opened.unwrap();
    assert_eq!(
        (
            root.join(".crab/desktop/worktrees.json").is_file(),
            nested.join(".crab").exists()
        ),
        (true, false),
    );
}

#[tokio::test]
async fn desktop_layout_does_not_add_untracked_changes() {
    for linked in [false, true] {
        let (td, repo) = git_init_repo();
        std::fs::write(repo.join("file.txt"), "original\n").unwrap();
        assert!(sh(&repo, &["add", "file.txt"]).status.success());
        assert!(
            sh(
                &repo,
                &["-c", "commit.gpgsign=false", "commit", "-m", "seed"]
            )
            .status
            .success()
        );
        let root = if linked {
            let worktree = td.path().join("linked");
            assert!(
                sh(
                    &repo,
                    &[
                        "worktree",
                        "add",
                        "-b",
                        "linked",
                        worktree.to_str().unwrap()
                    ]
                )
                .status
                .success()
            );
            worktree
        } else {
            repo
        };
        std::fs::write(root.join("file.txt"), "modified\n").unwrap();
        ensure_desktop_layout(&root).await;
        let status = sh(&root, &["status", "--porcelain"]);
        assert_eq!(
            String::from_utf8(status.stdout).unwrap().trim_end(),
            " M file.txt",
            "linked={linked}"
        );
    }
}

#[tokio::test]
async fn desktop_layout_preserves_existing_ignore_rules() {
    let td = tempfile::tempdir().unwrap();
    let desktop = td.path().join(".crab/desktop");
    std::fs::create_dir_all(&desktop).unwrap();
    let ignore = desktop.join(".gitignore");
    std::fs::write(&ignore, "settings.json\n").unwrap();
    ensure_desktop_layout(td.path()).await;
    assert_eq!(std::fs::read_to_string(ignore).unwrap(), "settings.json\n");
}

#[tokio::test]
async fn ensure_desktop_layout_creates_worktrees_json() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().to_path_buf();

    // No .crab/desktop/ exists yet.
    let worktrees_path = root.join(".crab").join("desktop").join("worktrees.json");
    assert!(!worktrees_path.exists());

    ensure_desktop_layout(&root).await;

    // Directory and file should now exist.
    assert!(worktrees_path.exists());
    let content = std::fs::read_to_string(&worktrees_path).unwrap();
    assert_eq!(content, "[]");
}

#[tokio::test]
async fn ensure_desktop_layout_does_not_overwrite_existing_worktrees_json() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path().to_path_buf();

    // Pre-create the file with some content.
    let desktop_dir = root.join(".crab").join("desktop");
    std::fs::create_dir_all(&desktop_dir).unwrap();
    let worktrees_path = desktop_dir.join("worktrees.json");
    std::fs::write(&worktrees_path, r#"[{"path":"/tmp/wt"}]"#).unwrap();

    ensure_desktop_layout(&root).await;

    // Content should be unchanged.
    let content = std::fs::read_to_string(&worktrees_path).unwrap();
    assert_eq!(content, r#"[{"path":"/tmp/wt"}]"#);
}

/// Verifies that opening a worktree via `open_local` stores its
/// path as the active work_dir, and that subsequent RPCs using
/// that repo_id scope to the worktree's directory. Multiple
/// worktrees coexist with independent paths.
#[tokio::test]
async fn worktree_switch_scopes_rpcs_to_new_path() {
    let (_td, root) = git_init_repo();
    // Create an initial commit so worktree add works.
    std::fs::write(root.join("file.txt"), "hello").unwrap();
    let _ = sh(&root, &["add", "."]);
    let _ = sh(&root, &["commit", "-m", "init"]);

    // Create a worktree at a sibling directory.
    let wt_path = root.parent().unwrap().join("wt-feature");
    let out = sh(
        &root,
        &[
            "worktree",
            "add",
            wt_path.to_str().unwrap(),
            "-b",
            "feature",
        ],
    );
    assert!(out.status.success(), "git worktree add: {:?}", out);
    assert!(wt_path.exists(), "worktree directory should exist");

    let state = State::new();

    // Open the main repo.
    let main_repo = BrowseSession::open_local(&root, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state
        .insert("main".into(), main_repo, Some(root.clone()))
        .await;

    // Open the worktree as a separate repo context (simulates
    // the renderer calling rpc.openLocal(worktree_path)).
    let wt_repo = BrowseSession::open_local(&wt_path, &crate::repository::ReadScope::default())
        .await
        .unwrap();
    state
        .insert("wt-feature".into(), wt_repo, Some(wt_path.clone()))
        .await;

    // get_work_dir for each repo_id returns the correct path.
    let main_dir = state.get_work_dir("main").await.unwrap();
    let wt_dir = state.get_work_dir("wt-feature").await.unwrap();

    assert_eq!(main_dir, root);
    assert_eq!(wt_dir, wt_path);

    // The two paths are distinct — RPCs scoped to "wt-feature"
    // operate on the worktree, not the main checkout.
    assert_ne!(main_dir, wt_dir);

    // Querying a non-existent repo_id returns RepoNotOpen.
    let err = state.get_work_dir("nonexistent").await.unwrap_err();
    assert!(
        matches!(err, AgentError::RepoNotOpen(_)),
        "expected RepoNotOpen, got: {err:?}"
    );
}

#[tokio::test]
async fn task_apply_lands_inactive_base_branch_without_checkout() {
    let (_td, root) = git_init_repo();
    std::fs::write(root.join("file.txt"), "hello\n").unwrap();
    let _ = sh(&root, &["add", "."]);
    let _ = sh(&root, &["commit", "-m", "init"]);
    let base = String::from_utf8_lossy(&sh(&root, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();

    let _ = sh(&root, &["branch", "integration", &base]);
    let _ = sh(&root, &["checkout", "-b", "other", &base]);

    let wt_path = root.parent().unwrap().join("wt-apply");
    let out = sh(
        &root,
        &[
            "worktree",
            "add",
            wt_path.to_str().unwrap(),
            "-b",
            "agent/apply",
            "integration",
        ],
    );
    assert!(out.status.success(), "git worktree add: {:?}", out);
    std::fs::write(wt_path.join("new_file.txt"), "agent content\n").unwrap();
    let _ = sh(&wt_path, &["add", "."]);
    let _ = sh(&wt_path, &["commit", "-m", "agent change"]);

    let task_id = uuid::Uuid::new_v4().to_string();
    crate::task_workspace::TaskWorkspace::record(
        &root,
        &wt_path,
        uuid::Uuid::parse_str(&task_id).unwrap(),
        "agent/apply",
    )
    .await
    .unwrap();
    let result = task_apply(
        &root,
        TaskApplyParams {
            repo_id: "repo".to_owned(),
            task_id,
            branch: "agent/apply".to_owned(),
            base_branch: Some("integration".to_owned()),
            worktree_path: wt_path.to_string_lossy().into_owned(),
        },
    )
    .await
    .unwrap();

    assert_eq!(result["applied"], true);
    assert_eq!(result["target_branch"], "integration");
    assert!(result["merge_commit"].as_str().is_some());

    let current = String::from_utf8_lossy(&sh(&root, &["branch", "--show-current"]).stdout)
        .trim()
        .to_owned();
    assert_eq!(current, "other");

    let show = sh(&root, &["show", "integration:new_file.txt"]);
    assert!(show.status.success());
    assert!(
        !root.join("new_file.txt").exists(),
        "inactive target apply must not materialize files in the current checkout"
    );
    assert!(!wt_path.exists(), "task worktree should be removed");
    assert!(
        !sh(
            &root,
            &["show-ref", "--verify", "--quiet", "refs/heads/agent/apply"]
        )
        .status
        .success(),
        "task branch should be deleted"
    );
}

async fn apply_source_file(ignored: bool) {
    let (_td, root) = git_init_repo();
    std::fs::write(root.join("tracked.txt"), "before\n").unwrap();
    assert!(sh(&root, &["add", "."]).status.success());
    assert!(sh(&root, &["commit", "-m", "baseline"]).status.success());
    let worktree = root.parent().unwrap().join("source-files");
    assert!(
        sh(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "agent/source",
                worktree.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    let task_id = uuid::Uuid::new_v4();
    crate::task_workspace::TaskWorkspace::record(&root, &worktree, task_id, "agent/source")
        .await
        .unwrap();
    assert!(
        sh(&root, &["config", "status.showUntrackedFiles", "no"])
            .status
            .success()
    );
    if ignored {
        std::fs::create_dir_all(root.join(".git/info")).unwrap();
        std::fs::write(root.join(".git/info/exclude"), "source.txt\n").unwrap();
        std::fs::write(worktree.join("tracked.txt"), "after\n").unwrap();
    }
    std::fs::write(worktree.join("source.txt"), "task bytes\n").unwrap();
    assert!(sh(&root, &["checkout", "-b", "other"]).status.success());
    let result = task_apply(
        &root,
        TaskApplyParams {
            repo_id: "owned-repo".into(),
            task_id: task_id.to_string(),
            branch: "agent/source".into(),
            base_branch: Some("main".into()),
            worktree_path: worktree.to_string_lossy().into_owned(),
        },
    )
    .await
    .unwrap();
    let content = sh(&root, &["show", "main:source.txt"]);
    let applied = content
        .status
        .success()
        .then(|| String::from_utf8(content.stdout).unwrap());
    assert_eq!(
        json!({ "applied": result["applied"], "removed": result["worktree_removed"], "branch_deleted": result["branch_deleted"],
        "source": std::fs::read_to_string(worktree.join("source.txt")).ok(), "target": applied }),
        json!({ "applied": true, "removed": !ignored, "branch_deleted": !ignored,
            "source": ignored.then_some("task bytes\n"), "target": (!ignored).then_some("task bytes\n") })
    );
}

#[tokio::test]
async fn task_apply_captures_untracked_source_hidden_by_status_settings() {
    apply_source_file(false).await;
}

#[tokio::test]
async fn task_apply_retains_ignored_source_after_merging() {
    apply_source_file(true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn task_apply_preserves_workspace_when_commit_is_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let (_td, root) = git_init_repo();
    std::fs::write(root.join("tracked.txt"), "before\n").unwrap();
    assert!(sh(&root, &["add", "."]).status.success());
    assert!(sh(&root, &["commit", "-m", "baseline"]).status.success());
    let base = run_git_cmd(&root, &["rev-parse", "HEAD"])
        .await
        .unwrap()
        .trim()
        .to_owned();
    let branch = run_git_cmd(&root, &["branch", "--show-current"])
        .await
        .unwrap()
        .trim()
        .to_owned();
    let worktree = root.parent().unwrap().join("rejected-apply");
    assert!(
        sh(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "agent/rejected",
                worktree.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    let task_id = uuid::Uuid::new_v4();
    crate::task_workspace::TaskWorkspace::record(&root, &worktree, task_id, "agent/rejected")
        .await
        .unwrap();
    std::fs::write(worktree.join("new.txt"), "retained task bytes\n").unwrap();
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\nprintf 'fixture commit rejected\\n' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = task_apply(
        &root,
        TaskApplyParams {
            repo_id: "owned-repo".into(),
            task_id: task_id.to_string(),
            branch: "agent/rejected".into(),
            base_branch: Some(branch),
            worktree_path: worktree.to_string_lossy().into_owned(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        (
            error.to_string().contains("fixture commit rejected"),
            run_git_cmd(&root, &["rev-parse", "HEAD"])
                .await
                .unwrap()
                .trim()
                .to_owned(),
            std::fs::read_to_string(worktree.join("new.txt")).unwrap(),
            root.join("new.txt").exists()
        ),
        (true, base, "retained task bytes\n".into(), false)
    );
}

// ── rewrite_url_with_token tests ────────────────────────────────

#[test]
fn rewrite_no_token_returns_original() {
    let url = "git@github.com:owner/repo.git";
    assert_eq!(rewrite_url_with_token(url, None, None), url);
}

#[test]
fn rewrite_empty_token_returns_original() {
    let url = "https://github.com/owner/repo.git";
    assert_eq!(rewrite_url_with_token(url, Some(""), Some("github")), url);
}

#[test]
fn rewrite_ssh_github_to_https() {
    assert_eq!(
        rewrite_url_with_token(
            "git@github.com:owner/repo.git",
            Some("ghp_abc123"),
            Some("github"),
        ),
        "https://x-access-token:ghp_abc123@github.com/owner/repo.git"
    );
}

#[test]
fn rewrite_ssh_gitlab_to_https() {
    assert_eq!(
        rewrite_url_with_token(
            "git@gitlab.com:group/project.git",
            Some("glpat-xyz"),
            Some("gitlab"),
        ),
        "https://oauth2:glpat-xyz@gitlab.com/group/project.git"
    );
}

#[test]
fn rewrite_ssh_bitbucket_to_https() {
    assert_eq!(
        rewrite_url_with_token(
            "git@bitbucket.org:team/repo.git",
            Some("app_pw_123"),
            Some("bitbucket"),
        ),
        "https://x-token-auth:app_pw_123@bitbucket.org/team/repo.git"
    );
}

#[test]
fn rewrite_https_github_injects_token() {
    assert_eq!(
        rewrite_url_with_token(
            "https://github.com/owner/repo.git",
            Some("ghp_abc123"),
            Some("github"),
        ),
        "https://x-access-token:ghp_abc123@github.com/owner/repo.git"
    );
}

#[test]
fn rewrite_https_gitlab_injects_token() {
    assert_eq!(
        rewrite_url_with_token(
            "https://gitlab.com/group/project.git",
            Some("glpat-xyz"),
            Some("gitlab"),
        ),
        "https://oauth2:glpat-xyz@gitlab.com/group/project.git"
    );
}

#[test]
fn rewrite_https_bitbucket_injects_token() {
    assert_eq!(
        rewrite_url_with_token(
            "https://bitbucket.org/team/repo.git",
            Some("app_pw_123"),
            Some("bitbucket"),
        ),
        "https://x-token-auth:app_pw_123@bitbucket.org/team/repo.git"
    );
}

#[test]
fn rewrite_https_with_existing_credentials_unchanged() {
    let url = "https://user:existing_token@github.com/owner/repo.git";
    assert_eq!(
        rewrite_url_with_token(url, Some("new_token"), Some("github")),
        url
    );
}

#[test]
fn rewrite_ssh_protocol_url() {
    assert_eq!(
        rewrite_url_with_token(
            "ssh://git@github.com/owner/repo.git",
            Some("ghp_abc"),
            Some("github"),
        ),
        "https://x-access-token:ghp_abc@github.com/owner/repo.git"
    );
}

#[test]
fn rewrite_crab_url_passthrough() {
    let url = "crab://my-bucket/my-repo";
    assert_eq!(
        rewrite_url_with_token(url, Some("some_token"), Some("github")),
        url
    );
}

#[test]
fn rewrite_unknown_provider_uses_default_username() {
    assert_eq!(
        rewrite_url_with_token(
            "https://custom-git.example.com/owner/repo.git",
            Some("tok_123"),
            None,
        ),
        "https://x-access-token:tok_123@custom-git.example.com/owner/repo.git"
    );
}
