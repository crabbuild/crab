use super::*;

fn git_in(repo: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git command should spawn");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn managed_shorthand_expands_through_the_exact_active_profile() {
    let directory = tempfile::tempdir().unwrap();
    let profiles = crab_auth::ServiceProfileStore::new(directory.path().to_path_buf());
    let profile =
        crab_auth::ServiceProfile::new("code.corp.example", crab_auth::ServiceTrust::default())
            .unwrap();
    profiles.store(&profile).unwrap();
    profiles.set_active("code.corp.example").unwrap();

    let expanded = expand_managed_shorthand("acme/models", "acme", "models", &profiles).unwrap();

    assert_eq!(expanded, "crab://code.corp.example/acme/models");
}

#[test]
fn managed_shorthand_requires_an_active_profile_and_exact_slug_pair() {
    let directory = tempfile::tempdir().unwrap();
    let profiles = crab_auth::ServiceProfileStore::new(directory.path().to_path_buf());

    assert_eq!(
        expand_managed_shorthand("acme/models", "acme", "models", &profiles).unwrap(),
        "acme/models"
    );
    assert!(managed_shorthand_parts("acme/models").is_some());
    for direct_or_invalid in [
        "./acme/models",
        "../acme/models",
        "/acme/models",
        "acme/models/extra",
        "Acme/models",
        "https://example.com/acme/models",
    ] {
        assert!(managed_shorthand_parts(direct_or_invalid).is_none());
    }
}

#[test]
fn repo_name_simple_url() {
    let name = repo_name_from_url("crab://bucket/my-repo").unwrap();
    assert_eq!(name, "my-repo");
}

#[test]
fn repo_name_nested_path() {
    let name = repo_name_from_url("crab://bucket/org/project/repo").unwrap();
    assert_eq!(name, "repo");
}

#[test]
fn repo_name_strips_trailing_slash() {
    let name = repo_name_from_url("crab://bucket/repo/").unwrap();
    // CrabUrl::parse strips trailing slashes, so this should work.
    assert_eq!(name, "repo");
}

#[test]
fn repo_name_https_git_url() {
    let name = repo_name_from_url("https://github.com/openclaw/openclaw.git").unwrap();
    assert_eq!(name, "openclaw");
}

#[test]
fn repo_name_scp_like_git_url() {
    let name = repo_name_from_url("git@github.com:openclaw/openclaw.git").unwrap();
    assert_eq!(name, "openclaw");
}

#[test]
fn repo_name_local_git_dir_path() {
    let name = repo_name_from_url("/tmp/openclaw/.git").unwrap();
    assert_eq!(name, "openclaw");
}

#[test]
fn repo_name_rejects_empty() {
    let err = repo_name_from_url("crab://bucket/");
    assert!(err.is_err());
}

#[test]
fn checkout_failure_is_not_a_successful_clone() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);
    git_in(root, &["config", "user.email", "test@example.invalid"]);
    git_in(root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("asset.bin"), "committed content\n").unwrap();
    git_in(root, &["add", "asset.bin"]);
    git_in(root, &["commit", "-m", "checkout fixture"]);
    git_in(root, &["clone", "--no-checkout", ".", "checkout"]);
    let clone = root.join("checkout");
    std::fs::write(
        clone.join(".git/info/attributes"),
        "asset.bin filter=refuse\n",
    )
    .unwrap();
    git_in(&clone, &["config", "filter.refuse.smudge", "false"]);
    git_in(&clone, &["config", "filter.refuse.required", "true"]);

    let result = checkout_head(&clone, "crab://bucket/repo", OutputMode::Json);

    assert!(matches!(result, Err(CrabError::Protocol(_))));
}

#[test]
fn clone_configures_crab_lfs_filter_before_checkout() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    for (skip_smudge, expected_suffix) in [
        (false, "lfs filter-process"),
        (true, "lfs filter-process --skip"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_in(root, &["init"]);
        git_in(root, &["config", "user.email", "test@example.com"]);
        git_in(root, &["config", "user.name", "Test User"]);
        std::fs::write(
            root.join("model.dat"),
            b"version https://git-lfs.github.com/spec/v1\n\
                  oid sha256:0000000000000000000000000000000000000000000000000000000000000000\n\
                  size 1\n",
        )
        .unwrap();
        git_in(root, &["add", "model.dat"]);
        git_in(root, &["commit", "-m", "add lfs pointer"]);

        assert!(configure_lfs_for_checkout(root, skip_smudge).unwrap());

        let process = std::process::Command::new("git")
            .args(["config", "--local", "--get", "filter.lfs.process"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(process.status.success());
        assert!(
            String::from_utf8_lossy(&process.stdout)
                .trim()
                .ends_with(expected_suffix)
        );
        let transfer = std::process::Command::new("git")
            .args(["config", "--local", "--get", "lfs.standalonetransferagent"])
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&transfer.stdout).trim(), "crab");
    }
}

#[test]
fn clone_leaves_lfs_config_untouched_without_lfs_pointers() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);
    git_in(root, &["config", "user.email", "test@example.com"]);
    git_in(root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("README.md"), b"ordinary Git content\n").unwrap();
    git_in(root, &["add", "README.md"]);
    git_in(root, &["commit", "-m", "add ordinary file"]);

    assert!(!configure_lfs_for_checkout(root, false).unwrap());

    let process = std::process::Command::new("git")
        .args(["config", "--local", "--get", "filter.lfs.process"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!process.status.success());
}

#[test]
fn checkout_propagates_required_filter_failure() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let source = tempfile::tempdir().unwrap();
    git_in(source.path(), &["init"]);
    git_in(source.path(), &["config", "user.email", "test@example.com"]);
    git_in(source.path(), &["config", "user.name", "Test User"]);
    std::fs::write(source.path().join(".gitattributes"), "*.bin filter=crab\n").unwrap();
    std::fs::write(source.path().join("data.bin"), b"data").unwrap();
    git_in(source.path(), &["add", "."]);
    git_in(source.path(), &["commit", "-m", "fixture"]);
    let target = tempfile::tempdir().unwrap();
    git_in(
        target.path(),
        &[
            "clone",
            "--no-checkout",
            source.path().to_str().unwrap(),
            ".",
        ],
    );
    git_in(target.path(), &["config", "filter.crab.process", "false"]);
    git_in(target.path(), &["config", "filter.crab.required", "true"]);

    assert!(matches!(
        checkout_head(target.path(), "crab://bucket/repo", OutputMode::Text),
        Err(CrabError::Protocol(_))
    ));
}

#[test]
fn checkout_accepts_unborn_repository() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let target = tempfile::tempdir().unwrap();
    git_in(target.path(), &["init"]);
    checkout_head(target.path(), "crab://bucket/repo", OutputMode::Text).unwrap();
}

#[test]
fn clone_leaves_lfs_config_untouched_for_empty_repository() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);

    assert!(!configure_lfs_for_checkout(root, false).unwrap());

    let process = std::process::Command::new("git")
        .args(["config", "--local", "--get", "filter.lfs.process"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!process.status.success());
}

#[tokio::test]
async fn clone_plain_git_repo_does_not_write_crab_config() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let source_dir = tempfile::tempdir().unwrap();
    let source = source_dir.path();
    git_in(source, &["init"]);
    std::fs::write(source.join("README.md"), b"# plain git\n").unwrap();
    git_in(source, &["add", "README.md"]);
    git_in(
        source,
        &[
            "-c",
            "user.name=Crab Test",
            "-c",
            "user.email=crab@example.test",
            "commit",
            "-m",
            "initial",
        ],
    );

    let parent_dir = tempfile::tempdir().unwrap();
    let target_name = "plain-clone";
    let args = CloneArgs {
        url: source.display().to_string(),
        directory: Some(PathBuf::from(target_name)),
        branch: None,
        depth: None,
        lazy: None,
        include: vec![],
        exclude: vec![],
        sync_chunk_index: false,
        mode: OutputMode::Json,
    };

    let summary = run_clone_in(parent_dir.path(), &args, &CancellationToken::new())
        .await
        .unwrap();
    let target = parent_dir.path().join(target_name);

    assert_eq!(summary.lazy, false);
    assert!(target.join("README.md").exists());
    assert!(!target.join(".crab").exists());

    let filter_config = std::process::Command::new("git")
        .args(["config", "--local", "--get", "filter.crab.process"])
        .current_dir(&target)
        .output()
        .unwrap();
    assert!(!filter_config.status.success());
}

#[tokio::test]
async fn clone_setup_excludes_local_crab_dir_from_add_all() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);

    setup_crab_config(root).await.unwrap();

    let ignored = std::process::Command::new("git")
        .args(["check-ignore", "-v", ".crab/local.toml"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        ignored.status.success(),
        ".crab/local.toml should be ignored by local git exclude: {}",
        String::from_utf8_lossy(&ignored.stderr)
    );

    git_in(root, &["add", "."]);
    let output = std::process::Command::new("git")
        .args(["ls-files"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git ls-files failed");
    let tracked = String::from_utf8_lossy(&output.stdout);
    assert!(
        !tracked.lines().any(|path| path.starts_with(".crab/")),
        "local .crab state must not be tracked after git add ., got: {tracked}",
    );
}

#[tokio::test]
async fn clone_setup_preserves_local_checkout_settings() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);
    let crab_dir = root.join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();
    std::fs::write(crab_dir.join("local.toml"), "[checkout]\nlazy = true\n").unwrap();

    setup_crab_config(root).await.unwrap();

    let config = std::fs::read_to_string(crab_dir.join("local.toml")).unwrap();
    assert!(config.contains("[checkout]"));
    assert!(config.contains("lazy = true"));
    assert!(!crab_dir.join("remote").exists());
    assert!(!config.contains("[remote]"));
    assert!(!config.contains("gateway"));
    assert!(!config.contains("credential"));
}

#[test]
fn clone_project_remote_is_persisted_without_staging() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);
    std::fs::write(root.join("README.md"), "original\n").unwrap();
    git_in(root, &["add", "README.md"]);
    let before = std::fs::read(root.join(".git/index")).unwrap();

    ensure_project_remote(root, "crab://bucket/history").unwrap();

    let config = crate::core::config::Config::resolve_for_repo(root).unwrap();
    assert_eq!(config.remote_url.as_deref(), Some("crab://bucket/history"));
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), before);
    assert!(!root.join(".crab/local.toml").exists());
}

#[test]
fn clone_project_remote_preserves_existing_policy_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = "# Team policy\nversion = 1\n[remote]\nurl = \"crab://primary/team\"\n[hydrate]\ndefault = \"eager\"\n";
    let path = root.join("crab.toml");
    std::fs::write(&path, original).unwrap();

    ensure_project_remote(root, "crab://clone-location/other").unwrap();

    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[test]
fn clone_project_remote_rejects_invalid_files_without_replacing_them() {
    for content in [
        "[",
        "version = 99\n[remote]\nurl = \"crab://bucket/repo\"\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crab.toml");
        std::fs::write(&path, content).unwrap();

        assert!(ensure_project_remote(dir.path(), "crab://bucket/history").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
    }
}

#[test]
fn clone_project_remote_does_not_inherit_an_enclosing_repository() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "[remote]\nurl = \"crab://parent/unrelated\"\n",
    )
    .unwrap();
    let target = dir.path().join("clone");
    std::fs::create_dir(&target).unwrap();

    ensure_project_remote(&target, "crab://bucket/history").unwrap();

    let config =
        crate::core::project_config::ProjectConfig::load(&target.join("crab.toml")).unwrap();
    assert_eq!(config.remote.url, "crab://bucket/history");
}

#[test]
fn clone_project_remote_ignores_parent_policy_before_checkout() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("crab.toml"),
        "[remote]\nurl = \"crab://parent/unrelated\"\n[hydrate]\ndefault = \"eager\"\n",
    )
    .unwrap();
    let target = dir.path().join("clone");
    std::fs::create_dir(&target).unwrap();
    git_in(&target, &["init"]);

    assert!(project_config_for_checkout(&target).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn clone_project_remote_rejects_a_dangling_symlink_without_following_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    let absent = dir.path().join("absent.toml");
    std::os::unix::fs::symlink(&absent, &path).unwrap();

    assert!(ensure_project_remote(dir.path(), "crab://bucket/history").is_err());
    assert_eq!(std::fs::read_link(path).unwrap(), absent);
    assert!(!absent.exists());
}

#[tokio::test]
async fn clone_shard_sync_uses_selected_replica_store() {
    let cache_tmp = tempfile::tempdir().unwrap();
    let cache_root = cache_tmp.path().join("cache");
    let _cache_guard = crate::test::git_repo::CacheDirGuard::new(&cache_root);
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".crab")).unwrap();

    let prefix = "org/repo";
    let primary = crate::storage::store::Store::new(std::sync::Arc::new(
        object_store::memory::InMemory::new(),
    ));
    let primary_router = crate::storage::StoreLayout::new(primary.clone(), prefix.to_owned());
    let primary_hash =
        write_sync_capsule_with_shard(&primary, &primary_router, b"primary shard").await;

    let replica = crate::storage::store::Store::new(std::sync::Arc::new(
        object_store::memory::InMemory::new(),
    ));
    let replica_router = crate::storage::StoreLayout::new(replica.clone(), prefix.to_owned());
    let replica_hash =
        write_sync_capsule_with_shard(&replica, &replica_router, b"replica shard").await;

    let root_layout =
        crab_storage::StoreLayout::new(replica.as_storage().clone(), prefix.to_owned());
    let capsule_root = crab_metadata::capsule_protocol::load_root(&root_layout)
        .await
        .unwrap();

    run_post_clone_shard_sync_with_selector(
        repo.path(),
        "crab://primary/org/repo",
        OutputMode::Json,
        &CancellationToken::new(),
        move |_, _, _| {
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
        },
    )
    .await
    .unwrap();

    assert!(
        shard_cache_path(&cache_root, &replica_hash).exists(),
        "clone shard sync must cache the shard from the selected replica"
    );
    assert!(
        !shard_cache_path(&cache_root, &primary_hash).exists(),
        "clone shard sync must not silently read the primary when a replica is selected"
    );
    assert!(crab_cache::private_cache_directory_is_safe(&cache_root));
}

#[cfg(unix)]
#[tokio::test]
async fn clone_shard_sync_leaves_unsafe_cache_roots_unchanged() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let store = crate::storage::store::Store::new(std::sync::Arc::new(
        object_store::memory::InMemory::new(),
    ));
    let router = crate::storage::StoreLayout::new(store.clone(), "repo".to_owned());
    write_sync_capsule_with_shard(&store, &router, b"shard").await;

    for symlinked in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let mode = if symlinked { 0o700 } else { 0o755 };
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
        let sentinel = target.join("sentinel");
        std::fs::write(&sentinel, b"retain").unwrap();
        let root = if symlinked {
            let link = temp.path().join("cache");
            symlink(&target, &link).unwrap();
            link
        } else {
            target.clone()
        };

        crate::metadata::shard_sync::run_post_fetch_shard_sync(
            router.clone(),
            "repo",
            &root,
            None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"retain");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            mode
        );
        assert_eq!(
            std::fs::symlink_metadata(&root)
                .unwrap()
                .file_type()
                .is_symlink(),
            symlinked
        );
    }
}

async fn write_sync_capsule_with_shard(
    store: &crate::storage::store::Store,
    router: &crate::storage::StoreLayout,
    shard_bytes: &'static [u8],
) -> String {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind, CapsuleTransaction,
        PointerCatalog, ShardCatalogEntry,
    };
    let shard_hash = crab_xet::hash::compute_data_hash(shard_bytes);
    store
        .put(
            &router.shard_path(&shard_hash),
            bytes::Bytes::from_static(shard_bytes),
        )
        .await
        .unwrap();
    let layout = crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    );
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_shard(
            shard_hash.hex(),
            ShardCatalogEntry::new(shard_bytes.len() as u64, Vec::new()),
        )
        .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::CatalogDelta,
            catalog.encode_delta().unwrap(),
        )],
    )
    .unwrap();
    crab_write::capsule_protocol::publish(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    shard_hash.hex()
}

fn shard_cache_path(cache_root: &Path, hash: &str) -> PathBuf {
    cache_root.join("shards").join(&hash[..2]).join(hash)
}

#[test]
fn scrub_git_pack_appledouble_files_removes_only_pack_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pack_dir = root.join(".git/objects/pack");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("._pack-a.idx"), b"appledouble").unwrap();
    std::fs::write(pack_dir.join("._pack-a.pack"), b"appledouble").unwrap();
    std::fs::write(pack_dir.join("pack-a.idx"), b"real idx").unwrap();
    std::fs::write(pack_dir.join("pack-a.pack"), b"real pack").unwrap();

    let removed = scrub_git_pack_appledouble_files(root).unwrap();

    assert_eq!(removed, 2);
    assert!(!pack_dir.join("._pack-a.idx").exists());
    assert!(!pack_dir.join("._pack-a.pack").exists());
    assert!(pack_dir.join("pack-a.idx").exists());
    assert!(pack_dir.join("pack-a.pack").exists());
}

/// Helper: write a sample pointer blob at `path`.
fn write_pointer(path: &Path) {
    let p = crab_types::pointer::Pointer {
        file_hash: [1u8; 32],
        size: 123,
        shard_hint: None,
    };
    std::fs::write(path, p.serialize()).unwrap();
}

#[test]
fn clone_summary_counts_crab_and_lfs_pointers() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_in(root, &["init"]);
    write_pointer(&root.join("native.bin"));
    std::fs::write(
        root.join("model.dat"),
        b"version https://git-lfs.github.com/spec/v1\n\
              oid sha256:0000000000000000000000000000000000000000000000000000000000000000\n\
              size 1\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), b"ordinary Git content\n").unwrap();
    git_in(root, &["add", "native.bin", "model.dat", "README.md"]);

    let counts = count_clone_files(root);

    assert_eq!(counts.total, 3);
    assert_eq!(counts.pointers, Some(2));
}

#[test]
fn eager_lfs_pull_preserves_clone_path_filters() {
    assert!(post_checkout_lfs_pull_options(false, &[], &[]).is_none());

    let include = vec!["models/**".to_owned(), "data/*.bin".to_owned()];
    let exclude = vec!["models/private/**".to_owned()];
    let options = post_checkout_lfs_pull_options(true, &include, &exclude).unwrap();

    assert!(options.remote.is_none());
    assert_eq!(options.include.as_deref(), Some("models/**,data/*.bin"));
    assert_eq!(options.exclude.as_deref(), Some("models/private/**"));
}

#[test]
fn project_config_from_head_reads_before_checkout() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let src = tempfile::tempdir().unwrap();
    let src_root = src.path();
    git_in(src_root, &["init"]);
    git_in(src_root, &["config", "user.email", "test@example.com"]);
    git_in(src_root, &["config", "user.name", "Test User"]);
    std::fs::write(
        src_root.join("crab.toml"),
        "[remote]\nurl = \"crab://bucket/repo\"\n\n[hydrate]\ndefault = \"eager\"\n",
    )
    .unwrap();
    git_in(src_root, &["add", "crab.toml"]);
    git_in(src_root, &["commit", "-m", "add crab config"]);

    let dst = tempfile::tempdir().unwrap();
    let target = dst.path().join("repo");
    let status = std::process::Command::new("git")
        .args([
            "clone",
            "--no-checkout",
            src_root.to_str().unwrap(),
            target.to_str().unwrap(),
        ])
        .status()
        .expect("git clone should spawn");
    assert!(status.success(), "git clone --no-checkout failed");
    assert!(
        !target.join("crab.toml").exists(),
        "worktree should still be empty before checkout"
    );

    let config = project_config_for_checkout(&target)
        .expect("config should parse")
        .expect("config should load from HEAD");
    assert!(matches!(
        config.hydrate.as_ref().unwrap().default,
        crate::core::project_config::HydrateMode::Eager
    ));
}

#[test]
fn shared_clone_hydration_resolver_preserves_cli_precedence() {
    let config = crate::core::project_config::ProjectConfig::parse(
        "[remote]\nurl = \"crab://bucket/repo\"\n\n[hydrate]\ndefault = \"eager\"\nauto_patterns = [\"models/**\"]\n",
        "fixture",
    )
    .unwrap();

    let repository = resolve_hydration_from_config(None, &[], Some(&config));
    assert!(repository.lazy());
    assert_eq!(repository.patterns(), ["models/**"]);

    let explicit = resolve_hydration_from_config(Some(true), &[], Some(&config));
    assert!(explicit.lazy());
    assert!(explicit.patterns().is_empty());
}

// --- auto_hydrate_always_profile tests ---

#[tokio::test]
async fn auto_hydrate_skips_when_no_prefetch_toml() {
    // When crab.toml doesn't exist, auto-hydrate should
    // complete silently without error.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".crab")).unwrap();

    let cancel = CancellationToken::new();
    // Should not panic or error — just silently skip.
    auto_hydrate_always_profile(root, OutputMode::Text, &cancel).await;
}

#[tokio::test]
async fn auto_hydrate_skips_when_no_always_profile() {
    // When crab.toml has no `always` profile,
    // auto-hydrate should skip silently.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("crab.toml"),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.ci]\npaths = [\"tests/**\"]\n",
    )
    .unwrap();

    let cancel = CancellationToken::new();
    auto_hydrate_always_profile(root, OutputMode::Text, &cancel).await;
}

#[tokio::test]
async fn auto_hydrate_skips_when_always_profile_empty() {
    // When the `always` profile exists but has no patterns,
    // auto-hydrate should skip.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("crab.toml"),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = []\n",
    )
    .unwrap();

    let cancel = CancellationToken::new();
    auto_hydrate_always_profile(root, OutputMode::Text, &cancel).await;
}
