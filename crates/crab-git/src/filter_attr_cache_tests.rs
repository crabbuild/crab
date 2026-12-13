use super::*;

fn cache_from_str(content: &str) -> FilterAttrCache {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitattributes"), content).unwrap();
    FilterAttrCache::from_repo_root(dir.path())
}

#[test]
fn resolve_single_lfs_pattern() {
    let cache = cache_from_str("*.bin filter=lfs diff=lfs merge=lfs -text\n");
    assert_eq!(cache.resolve_filter("model.bin"), Some(FilterKind::Lfs));
    assert_eq!(cache.resolve_filter("model.txt"), None);
}

#[test]
fn resolve_single_crab_pattern() {
    let cache = cache_from_str("*.safetensors filter=crab diff=crab merge=crab -text\n");
    assert_eq!(
        cache.resolve_filter("model.safetensors"),
        Some(FilterKind::Crab)
    );
    assert_eq!(cache.resolve_filter("model.bin"), None);
}

#[test]
fn last_match_wins_same_pattern() {
    let cache = cache_from_str(
        "*.bin filter=lfs diff=lfs merge=lfs -text\n\
             *.bin filter=crab diff=crab merge=crab -text\n",
    );
    // Second line wins.
    assert_eq!(cache.resolve_filter("model.bin"), Some(FilterKind::Crab));
}

#[test]
fn last_match_wins_reversed() {
    let cache = cache_from_str(
        "*.bin filter=crab diff=crab merge=crab -text\n\
             *.bin filter=lfs diff=lfs merge=lfs -text\n",
    );
    // Second line wins.
    assert_eq!(cache.resolve_filter("model.bin"), Some(FilterKind::Lfs));
}

#[test]
fn overlapping_patterns_last_wins() {
    let cache = cache_from_str(
        "*.bin filter=crab diff=crab merge=crab -text\n\
             models/*.bin filter=lfs diff=lfs merge=lfs -text\n",
    );
    // Both match models/data.bin, last match (line 2) wins.
    assert_eq!(
        cache.resolve_filter("models/data.bin"),
        Some(FilterKind::Lfs)
    );
    // Only line 1 matches other.bin.
    assert_eq!(cache.resolve_filter("other.bin"), Some(FilterKind::Crab));
}

#[test]
fn exact_file_path_matches() {
    let cache = cache_from_str("models/special.bin filter=lfs diff=lfs merge=lfs -text\n");
    assert_eq!(
        cache.resolve_filter("models/special.bin"),
        Some(FilterKind::Lfs)
    );
    assert_eq!(cache.resolve_filter("models/other.bin"), None);
    assert_eq!(cache.resolve_filter("special.bin"), None);
}

#[test]
fn quoted_literal_filename_matches_git_attribute_syntax() {
    let dir = temp_git_repo();
    let nested = dir.path().join("team");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(
        nested.join(".gitattributes"),
        r#""/large gateway \\[v1\\] #\\*\\?.bin" filter=lfs diff=lfs merge=lfs -text
"#,
    )
    .unwrap();
    let status = std::process::Command::new("git")
        .args(["add", "team/.gitattributes"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let cache = FilterAttrCache::from_repo_root(dir.path());

    assert_eq!(
        cache.resolve_filter("team/large gateway [v1] #*?.bin"),
        Some(FilterKind::Lfs)
    );
    assert_eq!(
        cache.resolve_filter("team/large gateway av1] #xx.bin"),
        None
    );
    assert_eq!(
        cache.resolve_filter("team/deeper/large gateway [v1] #*?.bin"),
        None
    );
}

#[test]
fn unset_filter_clears_an_earlier_match() {
    let cache = cache_from_str("*.bin filter=lfs\nspecial.bin -filter\n");

    assert_eq!(cache.resolve_filter("ordinary.bin"), Some(FilterKind::Lfs));
    assert_eq!(cache.resolve_filter("special.bin"), None);
}

#[test]
fn basename_pattern_matches_any_directory() {
    // Pattern without `/` should match basename in any directory.
    let cache = cache_from_str("model.bin filter=lfs diff=lfs merge=lfs -text\n");
    assert_eq!(cache.resolve_filter("model.bin"), Some(FilterKind::Lfs));
    assert_eq!(
        cache.resolve_filter("subdir/model.bin"),
        Some(FilterKind::Lfs)
    );
    assert_eq!(
        cache.resolve_filter("deep/nested/model.bin"),
        Some(FilterKind::Lfs)
    );
    assert_eq!(cache.resolve_filter("other.bin"), None);
}

#[test]
fn no_filter_match_returns_none() {
    let cache = cache_from_str("*.txt text\n# just a comment\n");
    assert_eq!(cache.resolve_filter("file.txt"), None);
    assert_eq!(cache.resolve_filter("file.bin"), None);
}

#[test]
fn empty_cache_returns_none() {
    let cache = cache_from_str("");
    assert_eq!(cache.resolve_filter("anything.bin"), None);
}

#[test]
fn cache_staleness_detected() {
    let dir = tempfile::tempdir().unwrap();
    let ga_path = dir.path().join(".gitattributes");
    std::fs::write(&ga_path, "*.bin filter=lfs\n").unwrap();

    let cache = FilterAttrCache::from_repo_root(dir.path());
    assert!(
        !cache.is_stale(dir.path()),
        "fresh cache should not be stale"
    );

    // Touch the file.
    std::fs::write(&ga_path, "*.bin filter=crab\n").unwrap();
    assert!(
        cache.is_stale(dir.path()),
        "cache should be stale after file change"
    );
}

/// Initialize a temp dir as a git repo so `git ls-files` works in
/// `collect_all_entries`. Mirrors the harness in init.rs tests.
fn temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git init failed");
    dir
}

/// `collect_all_entries` must find nested `.gitattributes` via the git
/// index and prefix their patterns with the subdirectory path, without
/// walking the working tree. This is the perf-critical path on large
/// repos — regression would reintroduce the recursive `read_dir` walk.
#[test]
fn collect_finds_nested_gitattributes_via_index() {
    let dir = temp_git_repo();
    let root = dir.path();

    // Root .gitattributes (working-tree read; needs no staging).
    std::fs::write(root.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();

    // Nested .gitattributes — must be staged for `git ls-files` to see it.
    let sub = root.join("models");
    std::fs::create_dir_all(&sub).unwrap();
    let nested_ga = sub.join(".gitattributes");
    std::fs::write(&nested_ga, "*.bin filter=crab\n").unwrap();
    let status = std::process::Command::new("git")
        .args(["add", "models/.gitattributes"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git add failed");

    let cache = FilterAttrCache::from_repo_root(root);

    // Root pattern wins for files outside models/.
    assert_eq!(
        cache.resolve_filter("data.bin"),
        Some(FilterKind::Lfs),
        "root .gitattributes should apply to top-level files"
    );
    // Nested pattern (last match wins) overrides for files in models/.
    assert_eq!(
        cache.resolve_filter("models/weights.bin"),
        Some(FilterKind::Crab),
        "nested models/.gitattributes should override root for models/ files"
    );
}

/// When the repo isn't a git repo (no index), `collect_all_entries`
/// must still read the root `.gitattributes` from the working tree and
/// silently skip nested discovery rather than failing.
#[test]
fn collect_falls_back_to_root_when_not_a_git_repo() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitattributes"), "*.bin filter=lfs\n").unwrap();

    let cache = FilterAttrCache::from_repo_root(dir.path());
    assert_eq!(cache.resolve_filter("model.bin"), Some(FilterKind::Lfs));
}
