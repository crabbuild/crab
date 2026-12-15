use super::*;

/// Verify that `read_remote_url_from_crab_dir` reads from crab.toml.
#[test]
fn read_remote_url_from_config_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let config_content = "[remote]\nurl = \"crab://my-bucket/org/models\"\n";
    std::fs::write(tmp.path().join("crab.toml"), config_content).unwrap();

    let url = read_remote_url_from_crab_dir(&crab_dir).unwrap();
    assert_eq!(url, "crab://my-bucket/org/models");
}

#[test]
fn read_remote_url_ignores_retired_remote_file() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    std::fs::write(crab_dir.join("remote"), "crab://bucket/repo\n").unwrap();

    assert!(read_remote_url_from_crab_dir(&crab_dir).is_err());
}

/// Verify that `read_remote_url_from_crab_dir` returns an error when
/// no remote is configured.
#[test]
fn read_remote_url_no_config_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let result = read_remote_url_from_crab_dir(&crab_dir);
    assert!(result.is_err());
}

#[cfg(feature = "fuse")]
#[test]
fn daemon_add_repo_only_updates_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon_root = tmp.path().join("daemon");
    let mount_root = tmp.path().join("mounts");
    let mount_root_str = mount_root.to_string_lossy().to_string();

    run_daemon_add_repo(
        &daemon_root,
        "repo-a",
        "file:///does/not/exist",
        "main",
        &mount_root_str,
        crate::vfs::daemon::DaemonMountBackend::Fuse,
    )
    .unwrap();

    let registry =
        crate::vfs::daemon::Registry::open(&daemon_root.join("config/repos.sqlite")).unwrap();
    let config = registry.get_repo("repo-a").unwrap().unwrap();
    assert_eq!(config.mount_root, mount_root_str);
    assert!(!daemon_root.join("repos/repo-a").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn mount_read_layout_uses_selected_replica_store() {
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let prefix = "org/repo";
    let marker = "packs/mount-marker";
    let primary = crate::storage::store::Store::new(Arc::new(InMemory::new()));
    let primary_layout = crate::storage::StoreLayout::new(primary.clone(), prefix.to_owned());
    primary
        .put(
            &primary_layout.repo_path(marker),
            Bytes::from_static(b"primary"),
        )
        .await
        .unwrap();

    let replica = crate::storage::store::Store::new(Arc::new(InMemory::new()));
    let replica_layout = crate::storage::StoreLayout::new(replica.clone(), prefix.to_owned());
    crate::cmd::init::initialize_remote_repository_store(
        &replica,
        &replica_layout,
        "refs/heads/main",
    )
    .await
    .unwrap();
    replica
        .put(
            &replica_layout.repo_path(marker),
            Bytes::from_static(b"replica"),
        )
        .await
        .unwrap();

    let root_layout =
        crab_storage::StoreLayout::new(replica.as_storage().clone(), prefix.to_owned());
    let capsule_root = crab_metadata::capsule_protocol::load_root(&root_layout)
        .await
        .unwrap();

    let config = crate::core::config::Config::default();
    let parsed = crate::git::url::CrabUrl::parse("crab://primary/org/repo").unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (selected_layout, _) =
        select_mount_read_layout_with_selector(&config, &parsed, &cancel, move |_, _, _| {
            let replica = replica.clone();
            async move {
                Ok(crate::replication::ReadStoreSelection {
                    view_retention: None,
                    capsule_root,
                    store: replica.clone(),
                    router: crate::storage::StoreLayout::new(replica, prefix.to_owned()),
                    source: crate::replication::ReadSource::Replica {
                        name: "west".to_owned(),
                    },
                })
            }
        })
        .await
        .unwrap();

    let (body, _) = selected_layout
        .store()
        .get_with_etag(&selected_layout.repo_path(marker))
        .await
        .unwrap();
    assert_eq!(body, Bytes::from_static(b"replica"));

    let (primary_body, _) = primary
        .get_with_etag(&primary_layout.repo_path(marker))
        .await
        .unwrap();
    assert_eq!(primary_body, Bytes::from_static(b"primary"));
}

#[tokio::test]
async fn local_mount_distinguishes_absent_config_from_invalid_config() {
    let repo = tempfile::tempdir().unwrap();
    let crab_dir = repo.path().join(".crab");
    assert!(
        resolve_mount_read_context_from_local_repo(&crab_dir)
            .await
            .unwrap()
            .is_none()
    );
    std::fs::write(repo.path().join("crab.toml"), "[invalid").unwrap();
    assert!(matches!(
        resolve_mount_read_context_from_local_repo(&crab_dir).await,
        Err(CrabError::Configuration { .. })
    ));
}

#[tokio::test]
async fn mount_read_selection_preserves_provider_failure() {
    let config = crate::core::config::Config::default();
    let parsed = crate::git::url::CrabUrl::parse("crab://primary/org/repo").unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let result =
        select_mount_read_layout_with_selector(&config, &parsed, &cancel, |_, _, _| async {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into())
        })
        .await;
    assert!(matches!(result, Err(CrabError::Io(error))
        if error.kind() == std::io::ErrorKind::PermissionDenied));
}

/// Verify that `build_mount_components` executes the pipeline
/// successfully for a local git repo with a `.crab` directory.
///
/// This test creates a minimal git repo, sets up `crab.toml`,
/// and verifies the pipeline produces a resolver and engine.
#[tokio::test(flavor = "multi_thread")]
async fn build_mount_components_local_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().to_path_buf();

    // Initialize a git repo with a commit.
    let output = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git init failed");

    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&repo_root)
        .output()
        .unwrap();

    // Create a file and commit it.
    std::fs::write(repo_root.join("hello.txt"), "hello world\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "hello.txt"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "initial commit"])
        .current_dir(&repo_root)
        .output()
        .unwrap();

    // Create .crab directory (no remote config — local mount).
    let crab_dir = repo_root.join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let result = build_mount_components(&crab_dir, None).await;

    assert!(
        result.is_ok(),
        "build_mount_components failed: {:?}",
        result.err()
    );

    let (_, output) = result.unwrap();
    output.engine.shutdown_background().await;
}

/// Verify that `build_mount_components` respects the `git_ref` parameter.
#[tokio::test(flavor = "multi_thread")]
async fn build_mount_components_with_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().to_path_buf();

    // Initialize a git repo with a commit on main.
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&repo_root)
        .output()
        .unwrap();

    std::fs::write(repo_root.join("file.txt"), "content\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&repo_root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(&repo_root)
        .output()
        .unwrap();

    let crab_dir = repo_root.join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let result = build_mount_components(&crab_dir, Some("main")).await;

    assert!(
        result.is_ok(),
        "build_mount_components with ref failed: {:?}",
        result.err()
    );
    let (_, output) = result.unwrap();
    output.engine.shutdown_background().await;
}

/// Verify that `build_mount_components` fails gracefully when .git
/// is missing.
#[tokio::test(flavor = "multi_thread")]
async fn build_mount_components_no_git_dir_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let result = build_mount_components(&crab_dir, None).await;

    assert!(result.is_err());
    let err_msg = result.err().unwrap().to_string();
    assert!(
        err_msg.contains(".git directory not found"),
        "expected .git not found error, got: {err_msg}"
    );
}

#[test]
fn remote_mount_without_read_context_fails_closed() {
    let result = require_remote_mount_read_context("crab://bucket/repo", None);
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("remote mounts must not start with stub readers"),
    };
    assert!(matches!(
        error,
        CrabError::Configuration { ref key, ref origin }
            if key == "object-store read layout unavailable for remote mount"
                && origin == "crab mount"
    ));
}

#[test]
fn local_mount_without_read_context_keeps_local_fallback() {
    assert!(
        require_remote_mount_read_context("/tmp/local-repo", None)
            .expect("local mounts may use the Git object database")
            .is_none()
    );
}

// --- build_local_pipeline_config tests ---

/// Verify that `build_local_pipeline_config` validates the local repo
/// and computes the correct cache directory.
#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_valid_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let repo_path = tmp.path();
    std::fs::create_dir(repo_path.join(".git")).unwrap();

    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();

    let cancel = tokio_util::sync::CancellationToken::new();
    let (config, _layout, _cache_lock) = build_local_pipeline_config(
        repo_path,
        &mountpoint,
        Some("refs/heads/main".to_owned()),
        false,
        cancel,
    )
    .await
    .unwrap();

    // git_dir should point to .git
    assert_eq!(config.git_dir, repo_path.join(".git"));
    // ref_name should be preserved
    assert_eq!(config.ref_name, Some("refs/heads/main".to_owned()));
    // read_only should be false
    assert!(!config.read_only);
    // cache_dir should be under ~/.crab/mounts/repos/<hash>
    let cache_str = config.cache_dir.to_string_lossy();
    assert!(
        cache_str.contains(".crab/mounts/repos/"),
        "expected cache dir under .crab/mounts/repos/, got: {cache_str}"
    );
    // The hash should be 12 hex chars
    let hash = config.cache_dir.file_name().unwrap().to_string_lossy();
    assert_eq!(hash.len(), 12);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
}

/// Verify that `build_local_pipeline_config` fails when .git is missing.
#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_no_git_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = tmp.path();
    // No .git directory

    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();

    let cancel = tokio_util::sync::CancellationToken::new();
    let result = build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel).await;

    assert!(result.is_err());
    let err_msg = result.err().unwrap().to_string();
    assert!(
        err_msg.contains("not a git repository"),
        "expected 'not a git repository' error, got: {err_msg}"
    );
}

/// Verify that `build_local_pipeline_config` returns None for store_layout
/// when no crab.toml exists (no crab remote configured).
#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_no_crab_remote_returns_none_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let repo_path = tmp.path();
    std::fs::create_dir(repo_path.join(".git")).unwrap();

    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();

    let cancel = tokio_util::sync::CancellationToken::new();
    let (_config, layout, _cache_lock) =
        build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel)
            .await
            .unwrap();

    // No crab remote configured → layout should be None.
    assert!(
        layout.is_none(),
        "expected None store_layout when no crab remote configured"
    );
}

/// Verify that the same local repo path always produces the same cache hash.
#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_deterministic_cache_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let repo_path = tmp.path();
    std::fs::create_dir(repo_path.join(".git")).unwrap();

    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();

    let cancel1 = tokio_util::sync::CancellationToken::new();
    let (config1, _, lock1) =
        build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel1)
            .await
            .unwrap();
    drop(lock1);

    let cancel2 = tokio_util::sync::CancellationToken::new();
    let (config2, _, _lock2) =
        build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel2)
            .await
            .unwrap();

    assert_eq!(config1.cache_dir, config2.cache_dir);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn local_pipeline_config_rejects_active_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = set_test_home(tmp.path());
    let repo_path = tmp.path();
    std::fs::create_dir(repo_path.join(".git")).unwrap();

    let mountpoint = tmp.path().join("mnt");
    std::fs::create_dir_all(&mountpoint).unwrap();

    let cancel1 = tokio_util::sync::CancellationToken::new();
    let (_config, _layout, lock1) =
        build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel1)
            .await
            .unwrap();

    let cancel2 = tokio_util::sync::CancellationToken::new();
    let conflict =
        match build_local_pipeline_config(repo_path, &mountpoint, None, false, cancel2).await {
            Ok(_) => panic!("second active cache should be rejected"),
            Err(error) => error,
        };
    assert!(
        conflict
            .to_string()
            .contains("mount cache is already in use"),
        "got: {conflict}"
    );

    drop(lock1);
}
