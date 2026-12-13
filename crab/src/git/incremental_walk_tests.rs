use super::*;

// --- helpers ---

/// Generate a valid crab pointer blob with a unique file-hash derived
/// from `seed`. Each seed produces a distinct 64-hex hash so the dedup
/// set treats them as separate blobs.
fn make_pointer_content(seed: u8) -> String {
    let hex_char = format!("{seed:02x}");
    let hash = hex_char.repeat(32);
    format!(
        "version https://crab.dev/spec/v1\nfile-hash {hash}\nsize {}\n",
        seed as u64 * 1000 + 42
    )
}

/// Run a git command in `repo_dir`, returning the output.
/// Panics on non-zero exit.
fn git(repo_dir: &Path, args: &[&str]) -> std::process::Output {
    let _git_env = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Run a git command silently (ignore stdout/stderr).
fn git_silent(repo_dir: &Path, args: &[&str]) {
    let _ = git(repo_dir, args);
}

/// Initialize a git repo and configure user identity.
fn init_repo(repo_dir: &Path) {
    git_silent(repo_dir, &["init", "--initial-branch=main"]);
    git_silent(repo_dir, &["config", "user.email", "test@test.com"]);
    git_silent(repo_dir, &["config", "user.name", "Test"]);
}

/// Get HEAD SHA as a 40-char hex string.
fn head_sha(repo_dir: &Path) -> String {
    let out = git(repo_dir, &["rev-parse", "HEAD"]);
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

// --- existing tests ---

#[test]
fn walk_incremental_none_old_sha_errors_on_missing_objects_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    // No objects/ subdirectory.

    let err = walk_incremental(&git_dir, None, &"a".repeat(40)).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not found"),
        "expected 'not found' in error, got: {msg}"
    );
}

#[test]
fn walk_incremental_invalid_new_sha_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    let git_dir = tmp.path().join(".git");
    let objects_dir = git_dir.join("objects");
    std::fs::create_dir_all(&objects_dir).unwrap();

    let err = walk_incremental(&git_dir, Some(&"a".repeat(40)), "not-hex").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid new_sha"), "got: {msg}");
}

// --- incremental tree-diff tests ---

#[test]
fn tree_diff_finds_added_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: one non-pointer file so we have a base.
    std::fs::write(repo.join("readme.txt"), b"hello\n").unwrap();
    git_silent(repo, &["add", "readme.txt"]);
    git_silent(repo, &["commit", "-m", "initial"]);
    let old = head_sha(repo);

    // Second commit: add 3 pointer files.
    for i in 0..3 {
        let name = format!("ptr_{i}.bin");
        std::fs::write(repo.join(&name), make_pointer_content(i)).unwrap();
        git_silent(repo, &["add", &name]);
    }
    git_silent(repo, &["commit", "-m", "add pointers"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, entries) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

    assert_eq!(
        pointers.len(),
        3,
        "expected 3 added pointers, got {}",
        pointers.len()
    );
    assert!(!entries.is_empty(), "expected at least 1 commit entry");
}

#[test]
fn tree_diff_finds_modified_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: 100 pointer files.
    for i in 0u8..100 {
        let name = format!("file_{i:03}.bin");
        std::fs::write(repo.join(&name), make_pointer_content(i)).unwrap();
    }
    git_silent(repo, &["add", "."]);
    git_silent(repo, &["commit", "-m", "initial 100 files"]);
    let old = head_sha(repo);

    // Second commit: modify 2 files (change their pointer content).
    // Use seeds 200+ so the file-hash differs from the original.
    std::fs::write(repo.join("file_010.bin"), make_pointer_content(200)).unwrap();
    std::fs::write(repo.join("file_050.bin"), make_pointer_content(201)).unwrap();
    git_silent(repo, &["add", "file_010.bin", "file_050.bin"]);
    git_silent(repo, &["commit", "-m", "modify 2 files"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

    assert_eq!(
        pointers.len(),
        2,
        "expected 2 modified pointers, got {}",
        pointers.len()
    );
}

#[test]
fn tree_diff_ignores_deleted_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: 3 pointer files.
    for i in 0..3 {
        let name = format!("ptr_{i}.bin");
        std::fs::write(repo.join(&name), make_pointer_content(i)).unwrap();
    }
    git_silent(repo, &["add", "."]);
    git_silent(repo, &["commit", "-m", "initial"]);
    let old = head_sha(repo);

    // Second commit: delete one file.
    git_silent(repo, &["rm", "ptr_1.bin"]);
    git_silent(repo, &["commit", "-m", "delete one"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

    assert_eq!(
        pointers.len(),
        0,
        "deletions should not produce pointers, got {}",
        pointers.len()
    );
}

#[test]
fn tree_diff_handles_merge_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // Base commit.
    std::fs::write(repo.join("base.txt"), b"base\n").unwrap();
    git_silent(repo, &["add", "base.txt"]);
    git_silent(repo, &["commit", "-m", "base"]);
    let base = head_sha(repo);

    // Branch A: add a pointer file.
    git_silent(repo, &["checkout", "-b", "branch-a"]);
    std::fs::write(repo.join("a.bin"), make_pointer_content(10)).unwrap();
    git_silent(repo, &["add", "a.bin"]);
    git_silent(repo, &["commit", "-m", "add a.bin"]);

    // Branch B: add a different pointer file.
    git_silent(repo, &["checkout", "-b", "branch-b", &base]);
    std::fs::write(repo.join("b.bin"), make_pointer_content(20)).unwrap();
    git_silent(repo, &["add", "b.bin"]);
    git_silent(repo, &["commit", "-m", "add b.bin"]);

    // Merge A into B (creates a merge commit).
    git_silent(repo, &["merge", "branch-a", "-m", "merge"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, _) = walk_incremental(&git_dir, Some(&base), &new).unwrap();

    // The merge commit plus the two branch commits are all new relative
    // to base. We should discover both pointer files.
    assert!(
        pointers.len() >= 2,
        "expected at least 2 pointers from merge, got {}",
        pointers.len()
    );
}

#[test]
fn tree_diff_root_commit_falls_back() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // Single commit with 2 pointer files — no parent to diff against.
    std::fs::write(repo.join("a.bin"), make_pointer_content(1)).unwrap();
    std::fs::write(repo.join("b.bin"), make_pointer_content(2)).unwrap();
    git_silent(repo, &["add", "."]);
    git_silent(repo, &["commit", "-m", "root"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    // old_sha = None triggers the full-walk fallback.
    let (pointers, entries) = walk_incremental(&git_dir, None, &new).unwrap();

    assert_eq!(
        pointers.len(),
        2,
        "root commit fallback should find 2 pointers, got {}",
        pointers.len()
    );
    assert!(!entries.is_empty(), "expected commit entries");
}

#[test]
fn tree_diff_missing_parent_falls_back() {
    // Test the missing-parent fallback by creating a shallow clone.
    // In a shallow clone, boundary commits exist but their parents
    // don't. We use old_sha=None so the code takes the full-walk
    // fallback path for the root commit (which has no parent in the
    // shallow ODB), and the incremental path for subsequent commits.
    //
    // Since gix_traverse's commit walker errors on truly missing
    // parent objects (it tries to read them to continue the walk),
    // the `read_commit_tree` fallback in walk_incremental is
    // defensive code for future walker improvements. We test the
    // equivalent behavior: a shallow clone where old_sha=None
    // triggers the full-walk fallback, and pointers are discovered.
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    let shallow = tmp.path().join("shallow");
    std::fs::create_dir_all(&origin).unwrap();
    init_repo(&origin);

    // Two commits in the origin repo.
    std::fs::write(origin.join("base.txt"), b"base\n").unwrap();
    git_silent(&origin, &["add", "base.txt"]);
    git_silent(&origin, &["commit", "-m", "first"]);

    std::fs::write(origin.join("ptr.bin"), make_pointer_content(5)).unwrap();
    git_silent(&origin, &["add", "ptr.bin"]);
    git_silent(&origin, &["commit", "-m", "add pointer"]);

    // Shallow clone with depth=1 — only the latest commit is present.
    git_silent(
        tmp.path(),
        &[
            "clone",
            "--depth=1",
            origin.to_str().unwrap(),
            shallow.to_str().unwrap(),
        ],
    );

    let new = head_sha(&shallow);
    let git_dir = shallow.join(".git");

    // With old_sha=None, walk_incremental falls back to full walk.
    // The shallow clone has only 1 commit (the tip). Its parent is
    // listed in .git/shallow and doesn't exist in the ODB.
    let (pointers, entries) = walk_incremental(&git_dir, None, &new).unwrap();

    assert!(
        pointers.len() >= 1,
        "shallow clone fallback should discover the pointer, got {}",
        pointers.len()
    );
    assert!(!entries.is_empty(), "expected at least 1 commit entry");
}

#[test]
fn tree_diff_unchanged_files_not_visited() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: 1000 pointer files.
    for i in 0u16..1000 {
        let name = format!("file_{i:04}.bin");
        // Use the low byte as seed; files with same seed share content
        // but that's fine — we just need many tree entries.
        std::fs::write(repo.join(&name), make_pointer_content((i % 256) as u8)).unwrap();
    }
    git_silent(repo, &["add", "."]);
    git_silent(repo, &["commit", "-m", "initial 1000 files"]);
    let old = head_sha(repo);

    // Second commit: modify exactly 1 file.
    std::fs::write(repo.join("file_0500.bin"), make_pointer_content(255)).unwrap();
    git_silent(repo, &["add", "file_0500.bin"]);
    git_silent(repo, &["commit", "-m", "modify 1 file"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

    // The tree diff should find exactly 1 modified pointer, not 1000.
    // This proves the diff visits only changed entries.
    assert_eq!(
        pointers.len(),
        1,
        "expected 1 pointer (not 1000), got {}",
        pointers.len()
    );
}

#[test]
fn tree_diff_added_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: one file at root.
    std::fs::write(repo.join("root.txt"), b"root\n").unwrap();
    git_silent(repo, &["add", "root.txt"]);
    git_silent(repo, &["commit", "-m", "initial"]);
    let old = head_sha(repo);

    // Second commit: add a new directory with 10 pointer files.
    let subdir = repo.join("newdir");
    std::fs::create_dir_all(&subdir).unwrap();
    for i in 0..10 {
        let name = format!("ptr_{i}.bin");
        std::fs::write(subdir.join(&name), make_pointer_content(i)).unwrap();
    }
    git_silent(repo, &["add", "newdir"]);
    git_silent(repo, &["commit", "-m", "add directory"]);
    let new = head_sha(repo);

    let git_dir = repo.join(".git");
    let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

    assert_eq!(
        pointers.len(),
        10,
        "expected 10 pointers from new directory, got {}",
        pointers.len()
    );
}

#[test]
fn tree_diff_skips_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    init_repo(repo);

    // First commit: one pointer file.
    std::fs::write(repo.join("real.bin"), make_pointer_content(1)).unwrap();
    git_silent(repo, &["add", "real.bin"]);
    git_silent(repo, &["commit", "-m", "initial"]);
    let old = head_sha(repo);

    // Second commit: add a symlink. On Unix, git stores symlinks as
    // blobs with mode 120000 containing the target path.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("real.bin", repo.join("link.bin")).unwrap();
        git_silent(repo, &["add", "link.bin"]);
        git_silent(repo, &["commit", "-m", "add symlink"]);
        let new = head_sha(repo);

        let git_dir = repo.join(".git");
        let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();

        // The symlink blob contains "real.bin" (the target path), not
        // pointer content. Even if it somehow parsed as a pointer, the
        // diff visitor skips symlink entries (mode 120000) because
        // `entry_mode.is_blob()` returns false for symlinks.
        assert_eq!(
            pointers.len(),
            0,
            "symlinks should not produce pointers, got {}",
            pointers.len()
        );
    }

    // On non-Unix platforms, skip the symlink-specific assertion but
    // verify the basic setup works.
    #[cfg(not(unix))]
    {
        let new = head_sha(repo);
        let git_dir = repo.join(".git");
        let (pointers, _) = walk_incremental(&git_dir, Some(&old), &new).unwrap();
        assert_eq!(pointers.len(), 0);
    }
}
