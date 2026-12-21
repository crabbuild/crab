use super::*;

#[test]
fn parse_git_paths_handles_nul_delimited_names() {
    let paths = git::parse_paths(b"normal.txt\0dir/with space.bin\0").unwrap();
    assert_eq!(paths, vec!["normal.txt", "dir/with space.bin"]);
}

#[test]
fn candidate_selection_uses_its_explicit_root() {
    let root = tempfile::tempdir().unwrap();
    let pointer = crab_types::pointer::Pointer {
        file_hash: [1; 32],
        size: 100,
        shard_hint: None,
    };
    std::fs::write(root.path().join("model.bin"), pointer.serialize()).unwrap();
    let mut oversized = pointer.serialize();
    oversized.resize(crab_types::pointer::MAX_POINTER_SIZE + 1, b' ');
    std::fs::write(root.path().join("source.txt"), oversized).unwrap();
    let paths = find_hydration_candidates(
        root.path(),
        &[
            "model.bin".to_owned(),
            "deleted.bin".to_owned(),
            "source.txt".to_owned(),
        ],
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        paths,
        [
            PointerCandidate::from_bytes(root.path().join("model.bin"), &pointer.serialize())
                .unwrap()
                .unwrap()
        ]
    );
}

#[cfg(unix)]
#[test]
fn candidate_selection_does_not_follow_a_symlink() {
    let root = tempfile::tempdir().unwrap();
    let pointer = crab_types::pointer::Pointer {
        file_hash: [1; 32],
        size: 100,
        shard_hint: None,
    };
    std::fs::write(root.path().join("model.bin"), pointer.serialize()).unwrap();
    std::os::unix::fs::symlink("model.bin", root.path().join("link.bin")).unwrap();
    let paths = find_hydration_candidates(
        root.path(),
        &["link.bin".to_owned()],
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(paths.is_empty());
}

#[test]
fn lazy_pull_without_auto_hydrate_skips() {
    let mut config = Config::default();
    config.checkout.lazy = true;

    assert!(matches!(
        pull_hydration_plan(&config).unwrap(),
        PullHydrationPlan::Skip("lazy checkout")
    ));
}

#[test]
fn eager_pull_keeps_fallback_hydration() {
    let config = Config::default();

    assert!(matches!(
        pull_hydration_plan(&config).unwrap(),
        PullHydrationPlan::All
    ));
}

#[test]
fn lazy_pull_with_auto_patterns_filters() {
    let mut config = Config::default();
    config.checkout.lazy = true;
    config.hydrate.auto = true;
    config.hydrate.include = vec!["models/**".to_owned()];

    assert!(matches!(
        pull_hydration_plan(&config).unwrap(),
        PullHydrationPlan::Filtered(_)
    ));
}
