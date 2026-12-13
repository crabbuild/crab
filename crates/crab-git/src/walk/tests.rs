use super::*;

#[test]
fn reachable_set_starts_empty() {
    let set = ReachableSet::new();
    assert!(set.commits.is_empty());
    assert!(set.trees.is_empty());
    assert!(set.blobs.is_empty());
    assert!(set.tags.is_empty());
    assert!(set.pointers.is_empty());
}

#[test]
fn oid_to_bytes_round_trips() {
    let hex = b"aabbccddee00112233445566778899aabbccddee";
    let oid = ObjectId::from_hex(hex).unwrap();
    let bytes = oid_to_bytes(&oid);
    assert_eq!(bytes.len(), 20);
    // Convert back and compare.
    let oid2 = ObjectId::from_bytes_or_panic(&bytes);
    assert_eq!(oid, oid2);
}

#[test]
fn walk_reachable_errors_on_missing_objects_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    // No objects/ subdirectory.

    let refs = vec![("refs/heads/main".into(), "a".repeat(40))];
    let err = walk_reachable(&git_dir, &refs).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not found"),
        "expected 'not found' in error, got: {msg}"
    );
}

#[test]
fn walk_reachable_returns_empty_for_no_refs() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    let objects_dir = git_dir.join("objects");
    std::fs::create_dir_all(&objects_dir).unwrap();

    let result = walk_reachable(&git_dir, &[]).unwrap();
    assert!(result.commits.is_empty());
    assert!(result.trees.is_empty());
    assert!(result.blobs.is_empty());
    assert!(result.pointers.is_empty());
}

#[test]
fn walk_reachable_skips_invalid_sha_refs() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    let objects_dir = git_dir.join("objects");
    std::fs::create_dir_all(&objects_dir).unwrap();

    let refs = vec![
        ("refs/heads/bad".into(), "not-a-valid-hex".into()),
        ("refs/heads/short".into(), "aabb".into()),
    ];
    // All refs are invalid, so we get an empty set (no error).
    let result = walk_reachable(&git_dir, &refs).unwrap();
    assert!(result.commits.is_empty());
}

#[test]
fn walk_reachable_on_real_git_repo() {
    // Create a minimal git repo with `git init` + a commit.
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();
    let git_dir_path = repo_dir.join(".git");

    // Helper: run git in the temp repo, ignoring any inherited GIT_DIR.
    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            std::process::Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
                .env("GIT_DIR", &git_dir_path)
        };
    }

    // git init
    let status = git!("init", "--initial-branch=main")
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

    let _ = git!("config", "user.email", "test@test.com").status();
    let _ = git!("config", "user.name", "Test").status();

    std::fs::write(repo_dir.join("hello.txt"), b"hello world\n").unwrap();
    let _ = git!("add", "hello.txt").status();
    let _ = git!("commit", "-m", "initial")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let output = git!("rev-parse", "HEAD").output().unwrap();
    let head_sha = String::from_utf8(output.stdout).unwrap().trim().to_string();

    if head_sha.len() != 40 {
        eprintln!("skipping test: could not get HEAD sha");
        return;
    }

    let refs = vec![("refs/heads/main".into(), head_sha.clone())];
    let result = walk_reachable(&git_dir_path, &refs).unwrap();

    assert_eq!(result.commits.len(), 1, "expected 1 commit");
    assert!(!result.trees.is_empty(), "expected at least 1 tree");
    assert!(!result.blobs.is_empty(), "expected at least 1 blob");
    assert!(result.pointers.is_empty(), "expected no pointers");

    let bounded = walk_reachable_bounded(
        &git_dir_path,
        &[("refs/heads/main".to_owned(), head_sha.clone())],
        1,
    )
    .unwrap_err();
    assert!(matches!(
        bounded,
        WalkError::LimitExceeded {
            actual: 2,
            maximum: 1
        }
    ));

    let tree_bounded = walk_reachable_bounded(
        &git_dir_path,
        &[("refs/heads/main".to_owned(), head_sha.clone())],
        2,
    )
    .unwrap_err();
    assert!(matches!(
        tree_bounded,
        WalkError::LimitExceeded {
            actual: 3,
            maximum: 2
        }
    ));

    let shared = walk_reachable_by_ref_bounded(
        &git_dir_path,
        &[
            ("refs/heads/main".to_owned(), head_sha.clone()),
            ("refs/heads/alias".to_owned(), head_sha.clone()),
        ],
        &BTreeMap::new(),
        result.object_count(),
    )
    .expect("shared ref history should use one distinct-object budget");
    assert_eq!(
        shared["refs/heads/main"].object_count(),
        shared["refs/heads/alias"].object_count()
    );

    let missing_tip = "f".repeat(40);
    let per_ref = walk_reachable_by_ref_bounded(
        &git_dir_path,
        &[
            ("refs/heads/main".to_owned(), head_sha),
            ("refs/heads/concurrent".to_owned(), missing_tip.clone()),
        ],
        &BTreeMap::new(),
        1,
    )
    .unwrap_err();
    assert!(matches!(
        per_ref,
        WalkError::BeyondShallowBoundary { oid } if oid == missing_tip
    ));
}

#[cfg(unix)]
#[test]
fn walk_reachable_includes_symlink_target_blob() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();
    let git_dir_path = repo_dir.join(".git");

    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            std::process::Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
                .env("GIT_DIR", &git_dir_path)
        };
    }
    let status = git!("init", "--initial-branch=main")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git init failed");
    git!("config", "user.email", "test@test.com")
        .status()
        .unwrap();
    git!("config", "user.name", "Test").status().unwrap();
    std::fs::write(repo_dir.join("target.txt"), b"target\n").unwrap();
    symlink("target.txt", repo_dir.join("link.txt")).unwrap();
    git!("add", ".").status().unwrap();
    assert!(git!("commit", "-m", "symlink").status().unwrap().success());

    let head = String::from_utf8(git!("rev-parse", "HEAD").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned();
    let symlink_oid =
        String::from_utf8(git!("rev-parse", "HEAD:link.txt").output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_owned();
    let result = walk_reachable(&git_dir_path, &[("refs/heads/main".to_owned(), head)]).unwrap();
    let symlink_oid = ObjectId::from_hex(symlink_oid.as_bytes()).unwrap();
    assert!(result.blobs.contains(&oid_to_bytes(&symlink_oid)));
}

#[test]
fn walk_reachable_detects_pointer_blob() {
    // Create a git repo with a blob that is a valid crab pointer.
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();
    let git_dir_path = repo_dir.join(".git");

    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            std::process::Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
                .env("GIT_DIR", &git_dir_path)
        };
    }

    let status = git!("init", "--initial-branch=main")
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

    let _ = git!("config", "user.email", "test@test.com").status();
    let _ = git!("config", "user.name", "Test").status();

    // Write a valid crab pointer as a file.
    let pointer_content = format!(
        "version https://crab.dev/spec/v1\nfile-hash {}\nsize 42\n",
        "ab".repeat(32)
    );
    std::fs::write(repo_dir.join("data.bin"), pointer_content.as_bytes()).unwrap();

    let _ = git!("add", "data.bin").status();
    let _ = git!("commit", "-m", "add pointer")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let output = git!("rev-parse", "HEAD").output().unwrap();
    let head_sha = String::from_utf8(output.stdout).unwrap().trim().to_string();

    if head_sha.len() != 40 {
        eprintln!("skipping test: could not get HEAD sha");
        return;
    }

    let refs = vec![("refs/heads/main".into(), head_sha)];
    let result = walk_reachable(&git_dir_path, &refs).unwrap();

    assert_eq!(result.pointers.len(), 1, "expected 1 pointer blob");
    assert_eq!(result.pointers[0].size, 42);
}

#[test]
fn walk_reachable_skips_submodule_gitlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();
    let git_dir_path = repo_dir.join(".git");
    let gitlink_oid = "52b7efa603f1b809167b528b8bbaa467e36fdc02";

    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            std::process::Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
                .env("GIT_DIR", &git_dir_path)
        };
    }

    let Ok(s) = git!("init", "--initial-branch=main")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        eprintln!("skipping test: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping test: git init failed");
        return;
    }

    let _ = git!("config", "user.email", "test@test.com").status();
    let _ = git!("config", "user.name", "Test").status();
    let _ = git!(
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        gitlink_oid,
        "vendor/lib"
    )
    .status();
    let _ = git!("commit", "-m", "add submodule")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let output = git!("rev-parse", "HEAD").output().unwrap();
    let head_sha = String::from_utf8(output.stdout).unwrap().trim().to_string();
    if head_sha.len() != 40 {
        eprintln!("skipping test: could not get HEAD sha");
        return;
    }

    let refs = vec![("refs/heads/main".into(), head_sha)];
    let result = walk_reachable(&git_dir_path, &refs).unwrap();
    let gitlink_bytes = oid_to_bytes(&ObjectId::from_hex(gitlink_oid.as_bytes()).unwrap());

    assert!(
        !result.blobs.contains(&gitlink_bytes),
        "submodule gitlinks are not superproject blobs"
    );
    assert!(
        !result.commits.contains(&gitlink_bytes),
        "submodule gitlinks are not superproject commits"
    );
    assert!(result.pointers.is_empty());
}

/// GC needs to walk the reachable set without crossing into
/// orphaned commits. Build a fixture with two commits — one
/// reachable from `refs/heads/main`, one orphaned (created via
/// `git commit-tree` and never referenced). The walk from
/// `refs/heads/main` should include the reachable commit's
/// OID and *not* the orphan.
#[test]
fn gc_walks_reachable_set_correctly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();
    let git_dir_path = repo_dir.join(".git");

    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            std::process::Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
                .env("GIT_DIR", &git_dir_path)
        };
    }

    let Ok(s) = git!("init", "--initial-branch=main")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        eprintln!("skipping: git not available");
        return;
    };
    if !s.success() {
        eprintln!("skipping: git init failed");
        return;
    }

    let _ = git!("config", "user.email", "test@test.com").status();
    let _ = git!("config", "user.name", "Test").status();

    // Reachable commit: commit on main.
    std::fs::write(repo_dir.join("reachable.txt"), b"reach\n").unwrap();
    let _ = git!("add", "reachable.txt").status();
    let _ = git!("commit", "-m", "reachable")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let out = git!("rev-parse", "HEAD").output().unwrap();
    let reachable_sha = String::from_utf8(out.stdout).unwrap().trim().to_string();
    if reachable_sha.len() != 40 {
        eprintln!("skipping: could not read HEAD sha");
        return;
    }

    // Orphan: a dangling commit with no ref pointing at it. Build
    // it via `hash-object` + `mktree` + `commit-tree`. Safer than
    // messing with `update-ref` because we don't want a ref
    // accidentally created.
    let mut hash_child = std::process::Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(repo_dir)
        .env("GIT_DIR", &git_dir_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    hash_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"orphan\n")
        .unwrap();
    let hash_out = hash_child.wait_with_output().unwrap();
    let blob_sha = String::from_utf8(hash_out.stdout)
        .unwrap()
        .trim()
        .to_string();
    if blob_sha.len() != 40 {
        eprintln!("skipping: could not hash orphan blob");
        return;
    }

    let mut mktree = std::process::Command::new("git")
        .args(["mktree"])
        .current_dir(repo_dir)
        .env("GIT_DIR", &git_dir_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    mktree
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("100644 blob {blob_sha}\torphan.txt\n").as_bytes())
        .unwrap();
    let tree_out = mktree.wait_with_output().unwrap();
    let orphan_tree_sha = String::from_utf8(tree_out.stdout)
        .unwrap()
        .trim()
        .to_string();
    if orphan_tree_sha.len() != 40 {
        eprintln!("skipping: could not mktree orphan");
        return;
    }

    let commit_out = git!("commit-tree", &orphan_tree_sha, "-m", "orphan commit")
        .output()
        .unwrap();
    let orphan_commit_sha = String::from_utf8(commit_out.stdout)
        .unwrap()
        .trim()
        .to_string();
    if orphan_commit_sha.len() != 40 {
        eprintln!("skipping: could not create orphan commit");
        return;
    }

    // Walk from main only. The reachable commit must be present;
    // the orphan commit must be absent.
    let refs = vec![("refs/heads/main".into(), reachable_sha.clone())];
    let result = walk_reachable(&git_dir_path, &refs).unwrap();

    let reachable_bytes = {
        let oid = ObjectId::from_hex(reachable_sha.as_bytes()).unwrap();
        oid_to_bytes(&oid)
    };
    let orphan_bytes = {
        let oid = ObjectId::from_hex(orphan_commit_sha.as_bytes()).unwrap();
        oid_to_bytes(&oid)
    };

    assert!(
        result.commits.contains(&reachable_bytes),
        "reachable commit should be in the walk's commit set"
    );
    assert!(
        !result.commits.contains(&orphan_bytes),
        "orphan commit must NOT be in the walk's commit set"
    );
}
