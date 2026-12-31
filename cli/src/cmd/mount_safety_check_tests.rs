use super::*;

#[cfg(target_os = "macos")]
#[test]
fn macos_prereq_message_includes_loader_failure_detail() {
    let error = CrabError::Configuration {
        key: "macFUSE loader failed: exit status 1; approve macFUSE in System Settings".into(),
        origin: "FUSE prerequisite check".into(),
    };

    let message = macos_macfuse_unavailable_message(&error);

    assert!(message.contains("macFUSE is not ready"));
    assert!(message.contains("Details: configuration error"));
    assert!(message.contains("macFUSE loader failed"));
    assert!(message.contains("System Settings"));
    assert!(message.contains("brew install --cask macfuse"));
}

/// A path inside a directory containing `.git/` is detected as inside a repo.
#[test]
fn detects_git_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();

    let nested = tmp.path().join("subdir/deep");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(is_inside_git_repo(&nested));
    assert!(is_inside_git_repo(tmp.path()));
}

/// A path inside a directory containing `.crab/` is detected as inside a repo.
#[test]
fn detects_crab_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");
    std::fs::create_dir_all(&crab_dir).unwrap();

    let nested = tmp.path().join("some/nested/path");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(is_inside_git_repo(&nested));
}

/// A path with no `.git/` or `.crab/` in any ancestor is not inside a repo.
#[test]
fn returns_false_for_plain_dir() {
    let tmp = tempdir_outside_repo_ancestors();
    let nested = tmp.path().join("a/b/c");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(!is_inside_git_repo(&nested));
}

/// The root of a repo (where `.git/` lives) is itself considered inside.
#[test]
fn root_is_inside() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();

    assert!(is_inside_git_repo(tmp.path()));
}

#[cfg(unix)]
#[test]
fn global_profile_protects_its_own_subtree_only() {
    let tmp = tempdir_outside_repo_ancestors();
    let home = tmp.path().canonicalize().unwrap();
    let _guard = set_test_home(&home);
    let profile = home.join(".crab/desktop");
    std::fs::create_dir_all(&profile).unwrap();
    assert!(is_inside_git_repo(&profile));
    assert!(!is_inside_git_repo(&home.join("Documents/view")));
    std::fs::create_dir(home.join(".git")).unwrap();
    assert!(is_inside_git_repo(&home.join("Documents/view")));
}
