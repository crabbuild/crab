use super::*;

#[test]
fn filter_exact_match() {
    assert!(matches_path_filter("model.bin", &["model.bin".to_owned()]));
}

#[test]
fn filter_prefix_match() {
    assert!(matches_path_filter(
        "models/v1/weights.bin",
        &["models/".to_owned()]
    ));
}

#[test]
fn filter_directory_prefix_without_trailing_slash() {
    assert!(matches_path_filter(
        "models/v1/weights.bin",
        &["models".to_owned()]
    ));
}

#[test]
fn filter_no_match() {
    assert!(!matches_path_filter(
        "data/file.bin",
        &["models/".to_owned()]
    ));
}

#[test]
fn filter_empty_allows_all() {
    assert!(matches_path_filter("anything.bin", &[]));
}

#[test]
fn filter_multiple_patterns() {
    let filters = vec!["models/".to_owned(), "data/".to_owned()];
    assert!(matches_path_filter("models/v1/w.bin", &filters));
    assert!(matches_path_filter("data/train.csv", &filters));
    assert!(!matches_path_filter("src/main.rs", &filters));
}

// --- resolve_ref integration test (requires git) ---

#[test]
fn resolve_ref_on_real_repo_with_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();

    let status = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let Ok(s) = status else {
        eprintln!("skipping test: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping test: git init failed");
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(repo_dir)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(repo_dir)
        .status();

    // Write a valid crab pointer.
    let ptr = Pointer {
        file_hash: [0xab; 32],
        size: 42,
        shard_hint: None,
    };
    std::fs::write(repo_dir.join("data.bin"), ptr.serialize()).unwrap();

    // Write a non-pointer file.
    std::fs::write(repo_dir.join("readme.txt"), b"hello world\n").unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(repo_dir)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let git_dir = repo_dir.join(".git");

    let result = resolve_pointer_ref(&git_dir, "HEAD", None).unwrap();

    // Only the pointer file should be in the map.
    assert_eq!(result.len(), 1);
    assert!(result.contains_key("data.bin"));
    assert_eq!(result["data.bin"].size, 42);
}

#[test]
fn resolve_ref_with_path_filter() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();

    let status = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let Ok(s) = status else {
        eprintln!("skipping test: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping test: git init failed");
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(repo_dir)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(repo_dir)
        .status();

    // Create directory structure with pointers.
    std::fs::create_dir_all(repo_dir.join("models")).unwrap();
    std::fs::create_dir_all(repo_dir.join("data")).unwrap();

    let ptr1 = Pointer {
        file_hash: [0x01; 32],
        size: 100,
        shard_hint: None,
    };
    let ptr2 = Pointer {
        file_hash: [0x02; 32],
        size: 200,
        shard_hint: None,
    };

    std::fs::write(repo_dir.join("models/weights.bin"), ptr1.serialize()).unwrap();
    std::fs::write(repo_dir.join("data/train.bin"), ptr2.serialize()).unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(repo_dir)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let git_dir = repo_dir.join(".git");
    let filters = vec!["models".to_owned()];

    let result = resolve_pointer_ref(&git_dir, "HEAD", Some(&filters)).unwrap();

    assert_eq!(result.len(), 1);
    assert!(result.contains_key("models/weights.bin"));
}

#[test]
fn resolve_ref_invalid_ref_returns_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();

    let status = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(repo_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let Ok(s) = status else {
        eprintln!("skipping test: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping test: git init failed");
        return;
    }

    let git_dir = repo_dir.join(".git");

    let err = resolve_pointer_ref(&git_dir, "nonexistent-ref", None).unwrap_err();

    match err {
        PointerRefError::NotFound { refspec } => {
            assert_eq!(refspec, "nonexistent-ref");
        }
        other => panic!("expected NotFound, got: {other}"),
    }
}
