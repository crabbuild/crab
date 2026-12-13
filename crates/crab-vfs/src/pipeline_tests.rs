use super::*;

#[tokio::test]
async fn cancelled_preparation_does_not_start_a_clone() {
    let root = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let git_dir = root.path().join("git");
    let result = MountPipelineBuilder::new(PipelineConfig {
        source: root.path().join("missing-source").display().to_string(),
        git_dir: git_dir.clone(),
        git_metadata: GitMetadataOwnership::Mount,
        ref_name: None,
        read_only: true,
        cache_dir: root.path().join("state"),
        cancel_token: cancel,
    })
    .execute();
    assert!(matches!(result, Err(CrabError::Cancelled)));
    assert!(!git_dir.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn disposable_blob_cache_path_does_not_block_preparation() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&state).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=VFS test",
            "-c",
            "user.email=vfs@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "empty fixture",
        ],
    ] {
        let _git_env = crate::test_support::GIT_DIR_MUTEX
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let output = std::process::Command::new("git")
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::write(state.join("blob_cache"), b"not a directory").unwrap();
    let cache = Arc::new(ChunkCache::open(tmp.path().join("chunks"), None).unwrap());
    let config = PipelineConfig {
        source: repo.to_string_lossy().into_owned(),
        git_dir: repo.join(".git"),
        git_metadata: crate::pipeline::GitMetadataOwnership::Borrowed,
        ref_name: None,
        read_only: true,
        cache_dir: state.clone(),
        cancel_token: CancellationToken::new(),
    };
    let builder = MountPipelineBuilder::new(config.clone()).with_chunk_cache(Arc::clone(&cache));

    let output = builder.execute().unwrap();
    assert_eq!(
        std::fs::read(state.join("blob_cache")).unwrap(),
        b"not a directory"
    );
    config.cancel_token.cancel();
    tokio::time::timeout(Duration::from_secs(5), output.engine.shutdown_background())
        .await
        .unwrap();
    drop(output);
    assert_eq!(Arc::strong_count(&cache), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn hydration_startup_bypasses_chunk_storage_without_touching_live_state() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("mount");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("chunks"), b"unavailable cache").unwrap();
    std::fs::write(state.join("overlay-sentinel"), b"live state").unwrap();
    let content = bytes::Bytes::from_static(b"actual remotely reconstructed bytes");
    let stored =
        crate::test_support::StoredPointer::new(&tmp.path().join("shared-cache"), content.clone())
            .await;
    let cancel = CancellationToken::new();
    let builder = MountPipelineBuilder::new(PipelineConfig {
        source: "crab://bucket/vfs-read-test".into(),
        git_dir: tmp.path().join("git"),
        git_metadata: crate::pipeline::GitMetadataOwnership::Mount,
        ref_name: None,
        read_only: false,
        cache_dir: state.clone(),
        cancel_token: cancel.clone(),
    })
    .with_read_context(stored.context.clone());
    let service = builder.step_create_hydration().unwrap();
    service.spawn_workers();
    // Shutdown is a detach request; a busy native mount still needs cold bytes.
    cancel.cancel();
    assert_eq!(
        service
            .read_range(
                &crate::blob::FilePointer::Crab(stored.pointer.clone()),
                0,
                1024
            )
            .await
            .unwrap(),
        content
    );
    assert_eq!(stored.xorb_body_requests(), 1);
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), service.shutdown())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(state.join("chunks")).unwrap(),
        b"unavailable cache"
    );
    assert_eq!(
        std::fs::read(state.join("overlay-sentinel")).unwrap(),
        b"live state"
    );
}

#[test]
fn pipeline_config_builder_defaults() {
    let config = PipelineConfig {
        source: "crab://bucket/repo".into(),
        git_dir: PathBuf::from("/tmp/test/.git"),
        git_metadata: crate::pipeline::GitMetadataOwnership::Mount,
        ref_name: Some("refs/heads/main".into()),
        read_only: false,
        cache_dir: PathBuf::from("/tmp/test/cache"),
        cancel_token: CancellationToken::new(),
    };

    let builder = MountPipelineBuilder::new(config);
    assert!(builder.chunk_cache.is_none());
    assert!(builder.store_layout.is_none());
    assert_eq!(builder.refresh_interval, Duration::from_secs(30));
    assert!(!builder.no_refresh);
}

#[test]
fn pipeline_builder_with_options() {
    let config = PipelineConfig {
        source: "/local/repo".into(),
        git_dir: PathBuf::from("/local/repo/.git"),
        git_metadata: crate::pipeline::GitMetadataOwnership::Borrowed,
        ref_name: None,
        read_only: true,
        cache_dir: PathBuf::from("/tmp/cache"),
        cancel_token: CancellationToken::new(),
    };

    let builder = MountPipelineBuilder::new(config)
        .with_refresh_interval(Duration::from_mins(1))
        .with_no_refresh(true);

    assert_eq!(builder.refresh_interval, Duration::from_mins(1));
    assert!(builder.no_refresh);
}

#[test]
fn missing_borrowed_git_metadata_is_never_cloned() {
    let root = tempfile::tempdir().unwrap();
    let git_dir = root.path().join("missing.git");
    let config = PipelineConfig {
        source: "crab://bucket/read-origin".into(),
        git_dir: git_dir.clone(),
        git_metadata: GitMetadataOwnership::Borrowed,
        ref_name: None,
        read_only: true,
        cache_dir: root.path().join("cache"),
        cancel_token: CancellationToken::new(),
    };
    let result = MountPipelineBuilder::new(config).execute();
    assert!(matches!(result, Err(CrabError::NotFound { .. })) && !git_dir.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn object_store_hydration_requires_v2_read_context() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let layout = StoreLayout::new(store, "repo".to_owned());
    let error = create_hydration(
        Arc::new(ChunkCache::open(tmp.path().join("chunks"), Some(1024)).unwrap()),
        Arc::new(VerifiedSet::default()),
        CancellationToken::new(),
        Some(layout),
        None,
        None,
        None,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        CrabError::Configuration { key, .. } if key == "read_hydrator"
    ));
}
