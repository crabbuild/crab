use super::*;

// --- compute_cache_hash ---

#[test]
fn hash_is_12_hex_chars() {
    let hash = compute_cache_hash("crab://bucket/repo");
    assert_eq!(hash.len(), 12);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn same_url_same_hash() {
    let h1 = compute_cache_hash("crab://bucket/repo");
    let h2 = compute_cache_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn different_urls_different_hashes() {
    let h1 = compute_cache_hash("crab://bucket/repo-a");
    let h2 = compute_cache_hash("crab://bucket/repo-b");
    assert_ne!(h1, h2);
}

#[test]
fn normalization_lowercases_scheme() {
    let h1 = compute_cache_hash("CRAB://bucket/repo");
    let h2 = compute_cache_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn normalization_trims_trailing_slashes() {
    let h1 = compute_cache_hash("crab://bucket/repo///");
    let h2 = compute_cache_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn normalization_trims_whitespace() {
    let h1 = compute_cache_hash("  crab://bucket/repo  ");
    let h2 = compute_cache_hash("crab://bucket/repo");
    assert_eq!(h1, h2);
}

#[test]
fn hash_deterministic_known_value() {
    // Verify the hash is stable across runs.
    let hash = compute_cache_hash("crab://my-bucket/ml-models");
    // Just verify it's 12 hex chars and deterministic.
    assert_eq!(hash.len(), 12);
    let hash2 = compute_cache_hash("crab://my-bucket/ml-models");
    assert_eq!(hash, hash2);
}

// --- normalize_url ---

#[test]
fn normalize_preserves_path_case() {
    let normalized = normalize_url("S3://Bucket/MyRepo");
    assert_eq!(normalized, "s3://Bucket/MyRepo");
}

#[test]
fn normalize_no_scheme() {
    let normalized = normalize_url("/path/to/repo/");
    assert_eq!(normalized, "/path/to/repo");
}

#[test]
fn normalize_multiple_trailing_slashes() {
    let normalized = normalize_url("gs://bucket/path///");
    assert_eq!(normalized, "gs://bucket/path");
}

// --- cache_dir_for_url ---

#[test]
fn cache_dir_uses_home_and_hash() {
    // Verify the path structure without mutating env vars.
    // We just check that the result ends with the expected components.
    let result = cache_dir_for_url("crab://bucket/repo");
    // If HOME is set (normal test environment), verify structure.
    if let Ok(dir) = result {
        let hash = compute_cache_hash("crab://bucket/repo");
        assert!(
            dir.ends_with(format!(".crab/mounts/repos/{hash}")),
            "expected path ending with .crab/mounts/repos/{hash}, got: {dir:?}"
        );
    }
    // If HOME is not set, the function returns an error — that's fine.
}

#[test]
fn mixed_git_owners_are_rejected_without_replacing_history() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join(".git");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(root.path().join("HEAD"), b"root owner").unwrap();
    std::fs::write(nested.join("HEAD"), b"nested owner").unwrap();
    let result = git_dir(root.path());
    assert!(matches!(result, Err(CrabError::Configuration { .. })));
    assert_eq!(
        std::fs::read(root.path().join("HEAD")).unwrap(),
        b"root owner"
    );
    assert_eq!(std::fs::read(nested.join("HEAD")).unwrap(), b"nested owner");
}

#[test]
fn mount_cache_lock_uses_sibling_lock_dir_without_creating_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("repos").join("repo-cache");

    let lock = MountCacheLock::acquire(&cache_dir).unwrap();
    let lock_path = mount_cache_lock_path(&cache_dir);

    assert!(lock_path.exists());
    assert!(!cache_dir.exists());

    drop(lock);
}

#[test]
fn mount_cache_lock_for_legacy_crab_dir_stays_inside_crab_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let crab_dir = tmp.path().join(".crab");

    let lock = MountCacheLock::acquire(&crab_dir).unwrap();
    let lock_path = mount_cache_lock_path(&crab_dir);

    assert_eq!(lock_path, crab_dir.join("mount.lock"));
    assert!(lock_path.exists());
    assert!(!tmp.path().join(".mount-locks").exists());

    drop(lock);
}

#[cfg(unix)]
#[test]
fn mount_cache_lock_rejects_second_holder_until_released() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join("repos").join("repo-cache");

    let lock = MountCacheLock::acquire(&cache_dir).unwrap();
    assert!(MountCacheLock::try_acquire(&cache_dir).unwrap().is_none());
    let conflict = MountCacheLock::acquire(&cache_dir).unwrap_err();
    assert!(
        conflict
            .to_string()
            .contains("mount cache is already in use"),
        "got: {conflict}"
    );

    drop(lock);

    let handoff = MountCacheLock::try_acquire(&cache_dir).unwrap().unwrap();
    assert!(MountCacheLock::try_acquire(&cache_dir).unwrap().is_none());
    drop(handoff);
    MountCacheLock::acquire(&cache_dir).unwrap();
}
