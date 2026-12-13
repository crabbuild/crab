use super::*;

#[test]
fn compute_source_hash_deterministic() {
    let h1 = compute_source_hash("crab://bucket/repo");
    let h2 = compute_source_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 12);
    assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn compute_source_hash_normalizes_scheme_case() {
    let h1 = compute_source_hash("CRAB://bucket/repo");
    let h2 = compute_source_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn compute_source_hash_trims_trailing_slashes() {
    let h1 = compute_source_hash("crab://bucket/repo///");
    let h2 = compute_source_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn compute_source_hash_different_urls_differ() {
    let h1 = compute_source_hash("crab://bucket/repo-a");
    let h2 = compute_source_hash("crab://bucket/repo-b");
    assert_ne!(h1, h2);
}

#[test]
fn list_repo_dirs_empty_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let nonexistent = tmp.path().join("nonexistent");
    let dirs = list_repo_dirs(&nonexistent);
    assert!(dirs.is_empty());
}

#[test]
fn list_repo_dirs_finds_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let repos_dir = tmp.path().join("repos");
    std::fs::create_dir_all(repos_dir.join("abc123def456")).unwrap();
    std::fs::create_dir_all(repos_dir.join("fedcba987654")).unwrap();
    // Create a file (should be ignored).
    std::fs::write(repos_dir.join("not-a-dir.txt"), "hello").unwrap();

    let dirs = list_repo_dirs(&repos_dir);
    assert_eq!(dirs.len(), 2);
}

#[test]
fn dir_size_bytes_empty_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let size = dir_size_bytes(tmp.path());
    assert_eq!(size, 0);
}

#[test]
fn dir_size_bytes_with_files() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "hello").unwrap(); // 5 bytes
    std::fs::write(tmp.path().join("b.txt"), "world!").unwrap(); // 6 bytes
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub/c.txt"), "nested").unwrap(); // 6 bytes

    let size = dir_size_bytes(tmp.path());
    assert_eq!(size, 17);
}

#[test]
fn clean_identifies_inactive_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let mounts_base = tmp.path().join(".crab").join("mounts");
    let repos_dir = mounts_base.join("repos");
    let registry_path = mounts_base.join("mounts.json");

    // Create two cache directories.
    let active_hash = compute_source_hash("crab://bucket/active-repo");
    let inactive_hash = "deadbeef1234"; // Not matching any active source.
    std::fs::create_dir_all(repos_dir.join(&active_hash)).unwrap();
    std::fs::create_dir_all(repos_dir.join(inactive_hash)).unwrap();
    std::fs::write(repos_dir.join(inactive_hash).join("data.bin"), "some data").unwrap();

    // Register one active mount.
    std::fs::create_dir_all(&mounts_base).unwrap();
    let entry = crate::vfs::mounts_registry::MountEntry {
        mountpoint: "/mnt/active".to_owned(),
        source: "crab://bucket/active-repo".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid: std::process::id(),
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "active-repo".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    };
    crate::vfs::mounts_registry::add_entry(&registry_path, entry).unwrap();

    // List repo dirs.
    let repo_dirs = list_repo_dirs(&repos_dir);
    assert_eq!(repo_dirs.len(), 2);

    // Read active mounts.
    let entries = crate::vfs::mounts_registry::read_entries(&registry_path).unwrap();
    let active_hashes: std::collections::HashSet<String> = entries
        .iter()
        .map(|e| compute_source_hash(&e.source))
        .collect();

    // Identify inactive.
    let inactive_dirs: Vec<PathBuf> = repo_dirs
        .into_iter()
        .filter(|dir| {
            let dir_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            !active_hashes.contains(&dir_name)
        })
        .collect();

    assert_eq!(inactive_dirs.len(), 1);
    assert!(inactive_dirs[0].ends_with(inactive_hash));
}

#[test]
fn clean_all_refuses_with_active_mounts() {
    let tmp = tempfile::tempdir().unwrap();
    let mounts_base = tmp.path().join(".crab").join("mounts");
    let registry_path = mounts_base.join("mounts.json");

    std::fs::create_dir_all(&mounts_base).unwrap();

    // Register an active mount (using current PID so it appears alive).
    let entry = crate::vfs::mounts_registry::MountEntry {
        mountpoint: "/mnt/active".to_owned(),
        source: "crab://bucket/repo".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid: std::process::id(),
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "repo".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    };
    crate::vfs::mounts_registry::add_entry(&registry_path, entry).unwrap();

    // clean --all should refuse.
    let result = run_mount_clean_all(&mounts_base, &registry_path);
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(err_msg.contains("cannot clean all"));
}

#[test]
fn clean_all_succeeds_with_no_active_mounts() {
    let tmp = tempfile::tempdir().unwrap();
    let mounts_base = tmp.path().join(".crab").join("mounts");
    let registry_path = mounts_base.join("mounts.json");

    // Create some data.
    std::fs::create_dir_all(mounts_base.join("repos").join("abc123")).unwrap();
    std::fs::write(mounts_base.join("repos").join("abc123").join("data"), "x").unwrap();
    std::fs::create_dir_all(mounts_base.join("cache")).unwrap();
    std::fs::write(mounts_base.join("cache").join("chunk"), "y").unwrap();

    // Register a stale mount (dead PID).
    std::fs::create_dir_all(&mounts_base).unwrap();
    let entry = crate::vfs::mounts_registry::MountEntry {
        mountpoint: "/mnt/stale".to_owned(),
        source: "crab://bucket/repo".to_owned(),
        git_ref: "refs/heads/main".to_owned(),
        pid: 4_000_000_000, // Very high PID, almost certainly dead.
        start_time: "2024-01-15T10:30:00Z".to_owned(),
        read_only: false,
        name: "repo".to_owned(),
        backend: None,
        log_path: None,
        control_endpoint: None,
    };
    crate::vfs::mounts_registry::add_entry(&registry_path, entry).unwrap();

    // clean --all should succeed (stale mount is not "active").
    let result = run_mount_clean_all(&mounts_base, &registry_path);
    assert!(result.is_ok());

    // Everything under mounts_base should be gone.
    assert!(!mounts_base.join("repos").exists());
    assert!(!mounts_base.join("cache").exists());
    assert!(!registry_path.exists());
}
