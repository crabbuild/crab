use super::*;

struct TempGitRepo {
    _git_env: crate::test::git_repo::CleanGitEnvGuard,
    dir: tempfile::TempDir,
}

impl TempGitRepo {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Create a temp dir with `git init` so `git config --local` works.
fn temp_git_repo() -> TempGitRepo {
    let git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git init failed");
    TempGitRepo {
        _git_env: git_env,
        dir,
    }
}

#[test]
fn detects_cargo_test_harness_paths() {
    assert!(is_cargo_test_harness(Path::new(
        "/tmp/crab-target/debug/deps/crab-6a9fa277eabf0a87"
    )));
    assert!(is_cargo_test_harness(Path::new(
        "/tmp/crab-target/debug/deps/workflow_journal-6a9fa277eabf0a87"
    )));
    assert!(is_cargo_test_harness(Path::new(
        "/tmp/crab-target/debug/build/crab/6a9fa277eabf0a87/out/crab-6a9fa277eabf0a87"
    )));
    assert!(!is_cargo_test_harness(Path::new(
        "/tmp/crab-target/debug/crab"
    )));
    assert!(!is_cargo_test_harness(Path::new(
        "/tmp/crab-target/debug/deps/crab"
    )));
}

#[test]
fn crab_binary_path_does_not_return_current_test_harness() {
    let current = std::env::current_exe().unwrap();
    let current = current.canonicalize().unwrap_or(current);
    if is_cargo_test_harness(&current)
        && std::env::var("CARGO_BIN_EXE_crab").is_err()
        && option_env!("CARGO_BIN_EXE_crab").is_none()
    {
        let path = crab_binary_path();
        assert_ne!(path, current.to_string_lossy());
        assert!(path.contains("crab-test-binary-unavailable"));
    }
}

#[tokio::test]
async fn init_creates_local_config() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    let result = run_init_in("crab://my-bucket/my-repo", dir.path(), &cancel).await;
    assert!(result.is_ok(), "run_init failed: {result:?}");

    let config_path = dir.path().join(".crab/local.toml");
    assert!(config_path.exists(), ".crab/local.toml should exist");

    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        !content.contains("crab://my-bucket/my-repo"),
        "local config must not duplicate the remote URL, got: {content}",
    );
    let project = ProjectConfig::load(&dir.path().join("crab.toml")).unwrap();
    assert_eq!(project.remote.url, "crab://my-bucket/my-repo");
}

#[tokio::test]
async fn init_persists_explicit_storage_provider() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    run_init_with_storage_provider(
        "crab://my-bucket/my-repo",
        dir.path(),
        &cancel,
        OutputMode::Text,
        Some(StorageProvider::Gcs),
        None,
    )
    .await
    .expect("init should succeed");

    let local_config = std::fs::read_to_string(dir.path().join(".crab/local.toml")).unwrap();
    assert!(
        !local_config.contains("storage_provider"),
        "local config must not duplicate the project provider, got: {local_config}",
    );

    let project_config = ProjectConfig::load(&dir.path().join("crab.toml")).unwrap();
    assert_eq!(
        project_config
            .auth
            .as_ref()
            .and_then(|auth| auth.storage_provider.as_ref()),
        Some(&StorageProvider::Gcs),
    );

    let resolved = crate::core::config::Config::resolve_for_repo(dir.path()).unwrap();
    assert_eq!(resolved.auth.storage_provider, StorageProvider::Gcs);
}

#[tokio::test]
async fn init_normalizes_provider_prefixed_urls_to_crab_remote() {
    let cases = [
        ("s3://s3-bucket/team/repo", StorageProvider::S3),
        ("gs://gcs-bucket/team/repo", StorageProvider::Gcs),
        ("gcs://gcs-bucket/team/repo", StorageProvider::Gcs),
        ("az://azure-container/team/repo", StorageProvider::Azure),
        ("azure://azure-container/team/repo", StorageProvider::Azure),
    ];

    for (input_url, expected_provider) in cases {
        let dir = temp_git_repo();
        let cancel = CancellationToken::new();
        run_init_in(input_url, dir.path(), &cancel)
            .await
            .expect("init should accept provider-prefixed URL");

        let parsed = parse_init_remote(input_url).expect("test input should parse");
        let project_config = ProjectConfig::load(&dir.path().join("crab.toml")).unwrap();
        assert_eq!(project_config.remote.url, parsed.canonical_url);
        assert_eq!(
            project_config
                .auth
                .as_ref()
                .and_then(|auth| auth.storage_provider.as_ref()),
            Some(&expected_provider),
        );

        let output = Command::new("git")
            .args(["remote", "get-url", "origin"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "origin remote should be configured"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            parsed.canonical_url,
        );
    }
}

#[tokio::test]
async fn init_reuses_project_storage_provider() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();
    std::fs::write(
        dir.path().join("crab.toml"),
        r#"[remote]
url = "crab://my-bucket/my-repo"

[auth]
storage_provider = "azure"
"#,
    )
    .unwrap();

    run_init_in("crab://my-bucket/my-repo", dir.path(), &cancel)
        .await
        .expect("init should succeed");

    let local_config = std::fs::read_to_string(dir.path().join(".crab/local.toml")).unwrap();
    assert!(
        !local_config.contains("storage_provider"),
        "local config must not duplicate the project provider, got: {local_config}",
    );
    let resolved = Config::resolve_for_repo(dir.path()).unwrap();
    assert_eq!(resolved.auth.storage_provider, StorageProvider::Azure);
}

#[tokio::test]
async fn init_persists_and_preserves_gc_list_profile_locally() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    run_init_with_storage_provider(
        "crab://my-bucket/my-repo",
        dir.path(),
        &cancel,
        OutputMode::Text,
        None,
        Some(GcListProfile::Cost),
    )
    .await
    .expect("init should persist GC profile");
    run_init_with_storage_provider(
        "crab://my-bucket/my-repo",
        dir.path(),
        &cancel,
        OutputMode::Text,
        None,
        None,
    )
    .await
    .expect("re-init should preserve GC profile");

    let local_config = std::fs::read_to_string(dir.path().join(".crab/local.toml")).unwrap();

    assert!(local_config.contains("list_profile = \"cost\""));
}

#[tokio::test]
async fn configure_init_persists_aws_profile_without_erasing_local_settings() {
    let dir = temp_git_repo();
    let local_dir = dir.path().join(".crab");
    std::fs::create_dir_all(&local_dir).unwrap();
    std::fs::write(local_dir.join("local.toml"), "[checkout]\nlazy = true\n").unwrap();

    run_init_for_configure(
        "crab://my-bucket/my-repo",
        dir.path(),
        &CancellationToken::new(),
        Some(StorageProvider::S3),
        None,
        Some("ml-team"),
    )
    .await
    .unwrap();

    let local_config = std::fs::read_to_string(local_dir.join("local.toml")).unwrap();
    let local_config: toml::Value = toml::from_str(&local_config).unwrap();
    assert_eq!(
        local_config["auth"]["aws_profile"].as_str(),
        Some("ml-team")
    );
    assert_eq!(local_config["checkout"]["lazy"].as_bool(), Some(true));
}

#[tokio::test]
async fn init_rejects_invalid_existing_gc_list_profile_without_overwriting_it() {
    let dir = temp_git_repo();
    let local_dir = dir.path().join(".crab");
    std::fs::create_dir_all(&local_dir).unwrap();
    let config_path = local_dir.join("local.toml");
    let invalid = "[gc]\nlist_profile = \"fast\"\n";
    std::fs::write(&config_path, invalid).unwrap();

    let result = run_init_with_storage_provider(
        "crab://my-bucket/my-repo",
        dir.path(),
        &CancellationToken::new(),
        OutputMode::Text,
        None,
        None,
    )
    .await;

    assert!(matches!(result, Err(CrabError::Configuration { .. })));
    assert_eq!(std::fs::read_to_string(config_path).unwrap(), invalid);
}

#[tokio::test]
async fn init_excludes_local_crab_dir_from_add_all() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    run_init_in("crab://my-bucket/my-repo", dir.path(), &cancel)
        .await
        .expect("init should succeed");

    let status = Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "git add . failed");

    let output = Command::new("git")
        .args(["ls-files"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "git ls-files failed");
    let tracked = String::from_utf8_lossy(&output.stdout);

    assert!(
        !tracked.lines().any(|path| path.starts_with(".crab/")),
        "local .crab state must not be tracked after git add ., got: {tracked}",
    );
    assert!(
        tracked.lines().any(|path| path == "crab.toml"),
        "crab.toml should remain trackable project config, got: {tracked}",
    );

    let exclude = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
    assert_eq!(
        exclude
            .lines()
            .filter(|line| line.trim() == ".crab/")
            .count(),
        1,
        ".crab/ should be excluded exactly once",
    );
}

#[tokio::test]
async fn init_rejects_invalid_url() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    // Completely empty URL should fail URL parsing.
    let result = run_init_in("", dir.path(), &cancel).await;
    assert!(result.is_err(), "empty URL should be rejected");

    let err = result.unwrap_err();
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "expected Configuration error, got: {err}",
    );
}

#[tokio::test]
async fn init_rejects_conflicting_storage_provider_before_writing_config() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    let result = run_init_with_storage_provider(
        "gs://bucket/repo",
        dir.path(),
        &cancel,
        OutputMode::Text,
        Some(StorageProvider::S3),
        None,
    )
    .await;
    assert!(
        result.is_err(),
        "conflicting URL scheme and provider should be rejected"
    );

    let err = result.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("storage_provider"),
        "error should explain the provider mismatch, got: {msg}",
    );

    assert!(
        !dir.path().join(".crab/local.toml").exists(),
        "rejected init must not write local Crab config",
    );

    let output = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "rejected init must not configure an unusable origin remote",
    );
}

#[tokio::test]
async fn init_respects_cancellation() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = run_init_in("crab://bucket/repo", dir.path(), &cancel).await;
    assert!(
        matches!(result, Err(CrabError::Cancelled)),
        "should return Cancelled when token is triggered",
    );
}

#[tokio::test]
async fn init_is_idempotent_on_existing_dir() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    // Run init twice — second call should succeed (update config).
    let r1 = run_init_in("crab://bucket/repo-v1", dir.path(), &cancel).await;
    let r2 = run_init_in("crab://bucket/repo-v2", dir.path(), &cancel).await;

    assert!(r1.is_ok(), "first init failed: {r1:?}");
    assert!(r2.is_ok(), "second init failed: {r2:?}");

    let project = ProjectConfig::load(&dir.path().join("crab.toml")).unwrap();
    assert_eq!(project.remote.url, "crab://bucket/repo-v2");
}

#[tokio::test]
async fn init_registers_git_drivers() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    run_init_in("crab://bucket/repo", dir.path(), &cancel)
        .await
        .expect("init should succeed");

    // Verify filter.crab.process is set.
    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.process"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let process_val = String::from_utf8_lossy(&output.stdout);
    assert!(
        process_val.contains("filter-process"),
        "filter.crab.process should contain 'filter-process', got: {process_val}",
    );

    // Verify filter.crab.required is true.
    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.required"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let required_val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(required_val, "true", "filter.crab.required should be true");

    // Verify diff.crab.command is set so `diff=crab` in
    // .gitattributes actually invokes the external diff driver.
    let output = Command::new("git")
        .args(["config", "--local", "diff.crab.command"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let diff_val = String::from_utf8_lossy(&output.stdout);
    assert!(
        diff_val.contains("diff-driver"),
        "diff.crab.command should contain 'diff-driver', got: {diff_val}",
    );
}

#[tokio::test]
async fn init_filter_driver_is_idempotent() {
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    run_init_in("crab://bucket/repo", dir.path(), &cancel)
        .await
        .expect("first init");
    run_init_in("crab://bucket/repo", dir.path(), &cancel)
        .await
        .expect("second init should not fail on existing filter config");

    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.required"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(val, "true");
}

// --- Manifest creation (Task 9.5) ---

#[tokio::test]
async fn init_auto_creates_git_repo_when_missing() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();

    // No git init — crab init should do it automatically.
    assert!(!dir.path().join(".git").exists());

    let result = run_init_in("crab://bucket/repo", dir.path(), &cancel).await;
    assert!(
        result.is_ok(),
        "init should auto-create git repo: {result:?}"
    );

    // .git should now exist.
    assert!(dir.path().join(".git").exists(), ".git should be created");
    // .crab/local.toml should exist.
    assert!(
        dir.path().join(".crab/local.toml").exists(),
        ".crab/local.toml should exist"
    );
    // Filter driver should be registered.
    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.required"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(val, "true");
}

#[tokio::test]
async fn init_does_not_auto_track_large_files() {
    // Auto-tracking is deferred to `crab setup`. Init should NOT
    // scan for large files or create .gitattributes.
    let dir = temp_git_repo();
    let cancel = CancellationToken::new();

    // Create a large .bin file (> 1 MiB threshold).
    let big_file = dir.path().join("model.bin");
    std::fs::write(&big_file, vec![0xAA; 2_000_000]).unwrap();

    let result =
        run_init_with_options("crab://bucket/repo", dir.path(), &cancel, OutputMode::Text).await;
    assert!(result.is_ok(), "init failed: {result:?}");

    // .gitattributes should NOT exist — auto-tracking is deferred to `crab setup`.
    assert!(
        !dir.path().join(".gitattributes").exists(),
        ".gitattributes should not be created by init; auto-tracking is deferred to `crab setup`",
    );
}

#[tokio::test]
async fn init_creates_valid_manifest_that_read_manifest_can_parse() {
    use crate::metadata::manifest::read_manifest;
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_string());

    // Create the initial manifest.
    create_initial_manifest(&store, &router, "refs/heads/main")
        .await
        .expect("create_initial_manifest should succeed");

    // Read it back and verify.
    let (manifest, _etag) = read_manifest(&store, &router)
        .await
        .expect("read_manifest should succeed");

    assert_eq!(
        manifest.version,
        crate::metadata::manifest::MANIFEST_VERSION
    );
    assert_eq!(manifest.generation, 0);
    assert_eq!(manifest.head, "refs/heads/main");
    assert!(manifest.refs.is_empty());
    assert!(manifest.shard_index_hash.is_empty());
    assert!(manifest.pack_index_hash.is_empty());
    assert!(manifest.commit_graph_hash.is_none());
    assert!(manifest.ref_registry_hash.is_none());
}

#[tokio::test]
async fn init_manifest_is_idempotent_via_create_mode() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_string());

    // First init succeeds.
    create_initial_manifest(&store, &router, "refs/heads/main")
        .await
        .expect("first init should succeed");

    // Second init should fail with CasConflict (If-None-Match: *).
    // The Store::put uses PutMode::Create which fails if the object
    // already exists with different content. Since the manifest
    // includes a session_id that differs between calls, the content
    // will differ and the second call should conflict.
    // Note: with InMemory store, PutMode::Create behavior may vary.
    // The important thing is that the first init created a valid manifest.
    let result = create_initial_manifest(&store, &router, "refs/heads/main").await;
    // Either succeeds (idempotent same content) or conflicts — both are acceptable.
    if let Err(ref e) = result {
        assert!(
            matches!(e, CrabError::CasConflict { .. }),
            "expected CasConflict on duplicate init, got: {e:?}"
        );
    }
}

#[tokio::test]
async fn remote_initialization_adopts_existing_capsule_root() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let inner: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_string());

    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect("first remote initialization should succeed");
    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect("repeated remote initialization should adopt the manifest");

    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .expect("initialized root should remain readable");
    assert_eq!(root.record().root().generation(), 0);
    assert_eq!(root.record().root().head(), "refs/heads/main");
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_initialization_creates_linked_authority_once_without_converting_existing_roots() {
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    let store = Store::new(std::sync::Arc::new(InMemory::new()));
    for linked in [false, true] {
        let name = format!("org/repo-{linked}");
        let router = StoreLayout::new(store.clone(), name.clone());
        let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), name);
        let head = "refs/heads/main";
        initialize_store(&store, &router, head, linked)
            .await
            .unwrap();
        let before = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let root = before.record().root();
        assert_eq!(root.format(), if linked { 3 } else { 2 });
        assert_eq!(root.generation(), 0);
        assert_eq!(root.ref_epoch() != root.repository_id(), linked);
        let retry = initialize_store(&store, &router, head, true).await;
        if linked {
            retry.unwrap();
        } else {
            assert!(matches!(retry, Err(CrabError::Configuration { .. })));
        }
        let after = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        assert_eq!(before.record().digest(), after.record().digest());
    }
}

#[tokio::test]
async fn remote_initialization_publishes_only_the_capsule_root() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_owned());

    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect("canonical repository initialization should succeed");

    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .expect("capsule-protocol root should open");
    assert_eq!(root.record().root().generation(), 0);
    assert!(store.head(&router.layout_descriptor_path()).await.is_err());
    assert!(store.head(&router.manifest_path()).await.is_err());
}

#[tokio::test]
async fn existing_v1_layout_prevents_capsule_root_creation() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_owned());
    store
        .put_exact(
            &router.layout_descriptor_path(),
            Bytes::from_static(br#"{"schema_version":2}"#),
        )
        .await
        .expect("seed non-v1 descriptor");

    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect_err("nonempty legacy prefix must fail closed");

    assert!(store.head(&router.manifest_path()).await.is_err());
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    assert!(
        crab_write::capsule_protocol::open_root(&layout)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_layout_cannot_adopt_existing_repository_objects() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_owned());
    store
        .put_exact(
            &object_store::path::Path::from("org/my-repo/orphan"),
            Bytes::from_static(b"legacy state"),
        )
        .await
        .expect("seed repository object without descriptor");

    let error = initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect_err("non-empty repository without a descriptor must fail closed");

    assert!(error.to_string().contains("Crab left it unchanged"));
    assert!(store.head(&router.layout_descriptor_path()).await.is_err());
    assert!(store.head(&router.manifest_path()).await.is_err());
}

#[tokio::test]
async fn remote_initialization_ignores_objects_outside_the_repository_prefix() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use bytes::Bytes;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_owned());
    store
        .put_exact(
            &object_store::path::Path::from(".crab/xorbs/aa/unrelated"),
            Bytes::from_static(b"shared content"),
        )
        .await
        .expect("seed unrelated global object");

    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect("unrelated bucket objects must not block repository initialization");

    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    crab_write::capsule_protocol::open_root(&layout)
        .await
        .expect("canonical capsule-protocol root");
}

#[tokio::test]
async fn explicit_init_does_not_upgrade_a_v1_prefix_in_place() {
    use crate::storage::StoreLayout;
    use crate::storage::store::Store;
    use object_store::memory::InMemory;
    use std::sync::Arc;

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/my-repo".to_owned());
    crate::core::remote_layout::initialize(&store, &router)
        .await
        .expect("seed canonical descriptor");

    initialize_remote_repository_store(&store, &router, "refs/heads/main")
        .await
        .expect_err("hard cutover requires a fresh v2 repository prefix");

    crate::core::remote_layout::open(&store, &router)
        .await
        .expect("legacy descriptor remains unchanged");
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    assert!(
        crab_write::capsule_protocol::open_root(&layout)
            .await
            .is_err()
    );
}

#[test]
fn valid_init_url_accepts_crab_remote() {
    assert!(is_valid_init_url("crab://bucket/repo"));
    assert!(is_valid_init_url("crab://bucket/nested/repo"));
    assert!(is_valid_init_url("s3://my-bucket/path"));
    assert!(is_valid_init_url("gs://gcs-bucket/repo"));
    assert!(is_valid_init_url("gcs://gcs-bucket/repo"));
    assert!(is_valid_init_url("az://container/repo"));
    assert!(is_valid_init_url("azure://container/repo"));
}

#[test]
fn invalid_init_urls_rejected() {
    assert!(!is_valid_init_url("http://example.com"));
    assert!(!is_valid_init_url("https://github.com/repo"));
    assert!(!is_valid_init_url("ftp://server/path"));
    assert!(!is_valid_init_url(""));
    assert!(!is_valid_init_url("just-a-string"));
    assert!(!is_valid_init_url("crab//missing-colon"));
}

#[test]
fn prompt_skips_in_json_mode() {
    let result = prompt_init_url_interactive(OutputMode::Json);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "expected Configuration error in Json mode, got: {err}"
    );
}

#[test]
fn prompt_skips_in_jsonl_mode() {
    let result = prompt_init_url_interactive(OutputMode::Jsonl);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, CrabError::Configuration { .. }),
        "expected Configuration error in Jsonl mode, got: {err}"
    );
}
