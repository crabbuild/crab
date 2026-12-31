use super::*;

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(500), "500 B");
    assert_eq!(format_bytes(1536), "1.5 KB");
    assert_eq!(format_bytes(1_048_576), "1.0 MB");
    assert_eq!(format_bytes(2_684_354_560), "2.5 GB");
    assert_eq!(format_bytes(1_099_511_627_776), "1.0 TB");
}

#[test]
fn parse_crab_patterns_extracts_filter_lines() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n\
             *.txt text\n\
             *.safetensors filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let patterns = parse_crab_patterns(dir.path()).unwrap();
    assert_eq!(patterns, vec!["*.bin", "*.safetensors"]);
}

#[test]
fn parse_crab_patterns_empty_when_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = parse_crab_patterns(dir.path()).unwrap();
    assert!(patterns.is_empty());
}

#[test]
fn matches_pattern_star_ext() {
    assert!(matches_pattern(Path::new("model.bin"), &["*.bin".into()]));
    assert!(!matches_pattern(Path::new("model.txt"), &["*.bin".into()]));
}

#[test]
fn matches_pattern_wildcard_all() {
    assert!(matches_pattern(Path::new("anything"), &["*".into()]));
    assert!(matches_pattern(Path::new("sub/dir/file"), &["**".into()]));
}

#[test]
fn dir_size_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(dir_size(dir.path()), Some(0));
}

#[test]
fn dir_size_with_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
    std::fs::write(dir.path().join("b.txt"), "world!").unwrap();
    assert_eq!(dir_size(dir.path()), Some(11));
}

#[test]
fn dir_size_nested() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/file"), "abc").unwrap();
    assert_eq!(dir_size(dir.path()), Some(3));
}

#[test]
fn dir_size_nonexistent() {
    assert_eq!(dir_size(Path::new("/nonexistent/path")), None);
}

#[test]
fn linked_worktree_du_uses_shared_staging_and_common_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let linked = dir.path().join("linked");

    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main", root.to_str().unwrap()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&root)
        .status();

    std::fs::write(root.join("README.md"), b"initial").unwrap();
    std::fs::write(
        root.join("crab.toml"),
        b"[remote]\nurl = \"crab://bucket/worktree-du\"\n",
    )
    .unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "README.md", "crab.toml"])
        .current_dir(&root)
        .status();
    let committed = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(&root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if committed.is_err() || !committed.unwrap().success() {
        return;
    }
    let added = std::process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&root)
        .status();
    if added.is_err() || !added.unwrap().success() {
        return;
    }
    let (staging_path, git_dir_path) = resolve_repository_usage_paths(&linked);
    let root = root.canonicalize().unwrap();

    assert_eq!(staging_path, root.join(".crab").join("staging"));
    assert_eq!(git_dir_path, root.join(".git"));
    assert_eq!(
        read_remote_url(&linked).as_deref(),
        Some("crab://bucket/worktree-du")
    );
    assert!(linked.join(".git").is_file());
}

#[test]
fn scan_working_tree_no_gitattributes() {
    let dir = tempfile::tempdir().unwrap();
    let (h, hc, p, pc) = scan_working_tree(dir.path()).unwrap();
    assert_eq!((h, hc, p, pc), (0, 0, 0, 0));
}

#[test]
fn scan_working_tree_hydrated_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    // A large file (not a pointer).
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 4096]).unwrap();

    let (h_bytes, h_count, p_bytes, p_count) = scan_working_tree(dir.path()).unwrap();
    assert_eq!(h_bytes, 4096);
    assert_eq!(h_count, 1);
    assert_eq!(p_bytes, 0);
    assert_eq!(p_count, 0);
}

#[test]
fn scan_working_tree_pointer_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    // Write a valid crab pointer.
    let pointer_content = format!(
        "version https://crab.dev/spec/v1\n\
             file-hash {}\n\
             size 1048576\n",
        "a".repeat(64),
    );
    std::fs::write(dir.path().join("model.bin"), &pointer_content).unwrap();

    let (h_bytes, h_count, p_bytes, p_count) = scan_working_tree(dir.path()).unwrap();
    assert_eq!(h_bytes, 0);
    assert_eq!(h_count, 0);
    assert!(p_bytes > 0);
    assert_eq!(p_count, 1);
}
