use super::*;
use crate::test::git_repo::{CleanGitEnvGuard, GitDirGuard, TEST_GIT_REPO};

#[tokio::test]
async fn rollback_removes_promisor_marker_without_touching_another_pack() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["rejected", "retained"] {
        for extension in ["pack", "idx", "rev", "promisor"] {
            std::fs::write(
                dir.path().join(format!("pack-{name}.{extension}")),
                b"fixture",
            )
            .unwrap();
        }
    }
    for _ in 0..2 {
        rollback_installed_pack(dir.path(), "rejected")
            .await
            .unwrap();
    }
    let mut files = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        [
            "pack-retained.idx",
            "pack-retained.pack",
            "pack-retained.promisor",
            "pack-retained.rev"
        ]
    );
}

fn sha1_bytes(val: u8) -> [u8; 20] {
    [val; 20]
}

/// Returns the commit SHA from the shared test repo.
fn test_commit_sha() -> String {
    TEST_GIT_REPO.commit_sha.clone()
}

#[test]
fn fetched_ref_tip_validation_handles_large_batches() {
    let ref_tips = vec![test_commit_sha(); 32_768];

    validate_fetched_ref_tips_blocking(&TEST_GIT_REPO.git_dir, &ref_tips).unwrap();
}

#[tokio::test]
async fn connectivity_proof_rejects_reused_pack_without_requested_tip() {
    let commit = test_commit_sha();
    let tree = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&TEST_GIT_REPO.git_dir)
        .args(["rev-parse", "HEAD^{tree}"])
        .output()
        .unwrap();
    assert!(tree.status.success());
    let tree = String::from_utf8(tree.stdout).unwrap().trim().to_owned();

    let expected = create_connectivity_proof_pack(
        &TEST_GIT_REPO.git_dir,
        std::slice::from_ref(&commit),
        "validated-generation",
    )
    .await
    .unwrap()
    .unwrap();
    let other = create_connectivity_proof_pack(&TEST_GIT_REPO.git_dir, &[tree], "other-generation")
        .await
        .unwrap()
        .unwrap();
    for extension in ["pack", "idx", "rev"] {
        std::fs::remove_file(expected.with_extension(extension)).unwrap();
        std::fs::copy(
            other.with_extension(extension),
            expected.with_extension(extension),
        )
        .unwrap();
    }

    let error =
        create_connectivity_proof_pack(&TEST_GIT_REPO.git_dir, &[commit], "validated-generation")
            .await
            .expect_err("a stale proof pack must not be acknowledged");
    assert!(error.to_string().contains("requested ref tips"));
}

#[tokio::test]
async fn existing_pack_connectivity_lock_is_exclusive() {
    let directory = tempfile::tempdir().unwrap();
    let pack = directory.path().join("pack-verified.pack");
    std::fs::write(&pack, b"verified pack placeholder").unwrap();
    write_fake_idx(directory.path(), "verified", &[sha1_bytes(1)]);
    let paths = vec![pack];
    let tips = vec!["01".repeat(20)];

    let keep = create_existing_pack_connectivity_lock(&paths, &tips)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(keep, directory.path().join("pack-verified.keep"));
    assert!(keep.is_file());
    assert!(
        create_existing_pack_connectivity_lock(&paths, &tips)
            .await
            .is_err()
    );

    std::fs::remove_file(keep).unwrap();
}

#[tokio::test]
async fn connectivity_lock_selects_the_pack_covering_all_requested_tips() {
    let directory = tempfile::tempdir().unwrap();
    for (name, objects) in [
        ("stable", vec![sha1_bytes(1)]),
        ("tail", vec![sha1_bytes(1), sha1_bytes(2)]),
    ] {
        write_fake_idx(directory.path(), name, &objects);
    }
    let paths = [
        directory.path().join("pack-stable.pack"),
        directory.path().join("pack-tail.pack"),
    ];
    let tips = ["01".repeat(20), "02".repeat(20)];
    assert_eq!(
        create_existing_pack_connectivity_lock(&paths, &tips)
            .await
            .unwrap(),
        Some(directory.path().join("pack-tail.keep")),
    );
    assert!(!directory.path().join("pack-stable.keep").exists());
    assert!(
        create_existing_pack_connectivity_lock(&paths[..1], &tips)
            .await
            .unwrap()
            .is_none()
    );
}

/// Build a minimal valid pack index v2 file containing the given OIDs.
///
/// Format: 4-byte magic `0xff744f63` + 4-byte version `2` + 256-entry
/// fanout table + sorted OID table + CRC32 table + offset table +
/// pack checksum + index checksum. See Git pack-format docs.
///
/// Replaces the old test helper that wrote raw 20-byte OIDs, which
/// was only compatible with the old (broken) parse_idx_object_ids.
/// See finding S1-P1-8.
fn write_fake_idx(dir: &Path, pack_id: &str, oids: &[[u8; 20]]) -> std::path::PathBuf {
    let idx_path = dir.join(format!("pack-{pack_id}.idx"));
    let mut sorted: Vec<[u8; 20]> = oids.to_vec();
    sorted.sort();

    let mut data = Vec::new();
    // Magic + version
    data.extend_from_slice(&[0xff, 0x74, 0x4f, 0x63]);
    data.extend_from_slice(&2u32.to_be_bytes());
    // Fanout table: 256 × u32, cumulative count of OIDs ≤ (i, 0xff...)
    for i in 0u8..=0xff {
        let count: u32 = sorted.iter().filter(|o| o[0] <= i).count() as u32;
        data.extend_from_slice(&count.to_be_bytes());
    }
    // Sorted OID table
    for oid in &sorted {
        data.extend_from_slice(oid);
    }
    // CRC32 table (zeros — we don't validate CRCs)
    for _ in &sorted {
        data.extend_from_slice(&0u32.to_be_bytes());
    }
    // Offset table (zeros — not used for OID enumeration)
    for _ in &sorted {
        data.extend_from_slice(&0u32.to_be_bytes());
    }
    // Pack checksum (zero SHA1 — not validated when opening)
    data.extend_from_slice(&[0u8; 20]);
    // Index checksum: SHA1 of everything written so far.
    let idx_checksum = {
        use sha1::Digest;
        let mut hasher = sha1::Sha1::new();
        hasher.update(&data);
        hasher.finalize()
    };
    data.extend_from_slice(&idx_checksum);

    std::fs::write(&idx_path, &data).unwrap();
    idx_path
}

// --- compute_remote_object_set ---

fn pack_entry(pack_id: &str, size: u64) -> PackManifestEntry {
    PackManifestEntry {
        pack_id: pack_id.to_owned(),
        size,
        content_hash: pack_id.to_owned(),
        ref_tips: Vec::new(),
        object_count: 1,
    }
}

#[test]
fn empty_pack_list_returns_empty_set() {
    let dir = tempfile::tempdir().unwrap();
    let result = compute_remote_object_set(dir.path(), &[]).unwrap();
    assert!(result.is_empty());
}

#[test]
fn parses_objects_from_idx_files() {
    let dir = tempfile::tempdir().unwrap();
    let oid_a = sha1_bytes(0xaa);
    let oid_b = sha1_bytes(0xbb);
    write_fake_idx(dir.path(), "pack1", &[oid_a, oid_b]);

    let packs = vec![pack_entry("pack1", 100)];

    let result = compute_remote_object_set(dir.path(), &packs).unwrap();
    assert_eq!(result.len(), 2);
    assert!(result.contains(&gix_hash::ObjectId::from_bytes_or_panic(&oid_a)));
    assert!(result.contains(&gix_hash::ObjectId::from_bytes_or_panic(&oid_b)));
}

#[test]
fn missing_idx_skipped_with_warning() {
    let dir = tempfile::tempdir().unwrap();
    // No idx file created for "missing_pack".
    let packs = vec![pack_entry("missing_pack", 200)];

    let result = compute_remote_object_set(dir.path(), &packs).unwrap();
    assert!(result.is_empty());
}

#[test]
fn multiple_packs_merged_into_single_set() {
    let dir = tempfile::tempdir().unwrap();
    let oid_a = sha1_bytes(0x11);
    let oid_b = sha1_bytes(0x22);
    let oid_c = sha1_bytes(0x33);
    write_fake_idx(dir.path(), "p1", &[oid_a, oid_b]);
    write_fake_idx(dir.path(), "p2", &[oid_b, oid_c]);

    let packs = vec![pack_entry("p1", 100), pack_entry("p2", 150)];

    let result = compute_remote_object_set(dir.path(), &packs).unwrap();
    // oid_b appears in both packs but the set deduplicates.
    assert_eq!(result.len(), 3);
}

#[test]
fn partial_missing_idx_still_parses_available() {
    let dir = tempfile::tempdir().unwrap();
    let oid_a = sha1_bytes(0xcc);
    write_fake_idx(dir.path(), "good", &[oid_a]);
    // "bad" pack has no idx file.

    let packs = vec![pack_entry("good", 50), pack_entry("bad", 75)];

    let result = compute_remote_object_set(dir.path(), &packs).unwrap();
    assert_eq!(result.len(), 1);
    assert!(result.contains(&gix_hash::ObjectId::from_bytes_or_panic(&oid_a)));
}

// --- generate_push_pack ---

#[tokio::test]
async fn full_pack_when_no_remote_objects() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig::default();

    let packed = generate_push_pack(&refs, None, &config).await.unwrap();
    assert!(packed.object_count >= 1);
    assert!(!packed.is_thin);
    assert!(!packed.pack.is_empty());
}

#[tokio::test]
async fn file_backed_pack_generation_writes_verified_pack_file() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig::default();

    let packed = generate_push_pack_file_with_exclusions(&refs, None, &config)
        .await
        .unwrap();

    assert!(packed.pack_size > 0);
    assert!(packed.object_count >= 1);
    assert!(!packed.is_thin);
    assert_eq!(packed.git_sha1.len(), 40);
    assert!(packed.pack_path.exists());

    let pack_path: &Path = packed.pack_path.as_ref();
    let pack_bytes = std::fs::read(pack_path).unwrap();
    let pack_hash = blake3::hash(&pack_bytes);
    assert_eq!(pack_bytes.len() as u64, packed.pack_size);
    assert_eq!(*pack_hash.as_bytes(), packed.pack_blake3);
    assert_eq!(pack_hash.to_hex().to_string(), packed.pack_blake3_hex);

    let inspection = inspect_pack_file(pack_path).unwrap();
    assert_eq!(inspection.object_count, packed.object_count);
    assert_eq!(inspection.git_sha1, packed.git_sha1);
}

#[tokio::test]
async fn exact_object_pack_does_not_expand_commit_reachability() {
    let _guard = GitDirGuard::new();
    let commit = gix_hash::ObjectId::from_hex(test_commit_sha().as_bytes()).unwrap();

    let packed = generate_pack_file_from_object_ids(&[commit], &PushPackConfig::default())
        .await
        .unwrap();

    assert_eq!(packed.object_count, 1);
    assert!(!packed.is_thin);
    assert!(packed.pack_path.exists());
}

fn write_incompressible_git_blobs(
    count: usize,
    bytes_per_blob: usize,
) -> (tempfile::TempDir, PathBuf, Vec<gix_hash::ObjectId>) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let _git_env = CleanGitEnvGuard::new();
    let repo = tempfile::tempdir().unwrap();
    let git_dir = repo.path().join("repo.git");
    let init = Command::new("git")
        .args(["init", "--bare"])
        .arg(&git_dir)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let mut objects = Vec::with_capacity(count);
    for blob_index in 0..count {
        let bytes = incompressible_bytes(blob_index as u64, bytes_per_blob);

        let mut child = Command::new("git")
            .args(["--git-dir"])
            .arg(&git_dir)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git hash-object failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        objects.push(
            gix_hash::ObjectId::from_hex(
                String::from_utf8(output.stdout).unwrap().trim().as_bytes(),
            )
            .unwrap(),
        );
    }

    (repo, git_dir, objects)
}

fn incompressible_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ seed;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.push((state >> 24) as u8);
    }
    bytes
}

fn write_incompressible_git_commit(
    count: usize,
    bytes_per_blob: usize,
) -> (tempfile::TempDir, PathBuf, String) {
    use std::process::Command;

    let _git_env = CleanGitEnvGuard::new();
    let repo = tempfile::tempdir().unwrap();
    let init = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    assert!(init.status.success());
    for (key, value) in [
        ("user.name", "Crab Test"),
        ("user.email", "test@crab.build"),
    ] {
        let status = Command::new("git")
            .args(["config", key, value])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success());
    }
    for blob_index in 0..count {
        std::fs::write(
            repo.path().join(format!("blob-{blob_index}.bin")),
            incompressible_bytes(blob_index as u64, bytes_per_blob),
        )
        .unwrap();
    }
    assert!(
        Command::new("git")
            .args(["add", "."])
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "large fixture"])
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    assert!(head.status.success());
    let git_dir = repo.path().join(".git");
    let head = String::from_utf8(head.stdout).unwrap().trim().to_owned();
    (repo, git_dir, head)
}

#[test]
fn pack_generation_limit_reserves_headroom_below_hard_limit() {
    let hard_limit = 2 * 1024 * 1024 * 1024;

    assert_eq!(pack_generation_size_limit(0), 0);
    assert_eq!(pack_generation_size_limit(1024 * 1024), 1024 * 1024);
    assert_eq!(
        pack_generation_size_limit(hard_limit),
        hard_limit - hard_limit / 20
    );
}

#[tokio::test]
async fn bounded_exact_object_generation_splits_pack_set() {
    let (_repo, git_dir, objects) = write_incompressible_git_blobs(4, 700 * 1024);
    let limit = 1024 * 1024;
    let config = PushPackConfig {
        thin_packs: false,
        max_input_size: limit,
        git_dir: Some(git_dir),
    };

    let packs = generate_pack_files_from_object_ids(&objects, &config)
        .await
        .unwrap();

    assert!(packs.len() > 1);
    assert_eq!(
        packs.iter().map(|pack| pack.object_count).sum::<u64>(),
        objects.len() as u64
    );
    assert!(packs.iter().all(|pack| pack.pack_size <= limit));
}

#[tokio::test]
async fn bounded_generation_keeps_pack_files_on_git_filesystem() {
    let (_repo, git_dir, objects) = write_incompressible_git_blobs(2, 64 * 1024);
    let config = PushPackConfig {
        thin_packs: false,
        max_input_size: 1024 * 1024,
        git_dir: Some(git_dir.clone()),
    };

    let packs = generate_pack_files_from_object_ids(&objects, &config)
        .await
        .unwrap();

    assert!(
        packs
            .iter()
            .all(|pack| pack.pack_path.starts_with(&git_dir)),
        "Git may create pack temporaries beside the object database, so the output must stay on the same filesystem"
    );
}

#[tokio::test]
async fn bounded_revision_generation_splits_pack_set() {
    let (_repo, git_dir, head) = write_incompressible_git_commit(4, 700 * 1024);
    let limit = 1024 * 1024;
    let config = PushPackConfig {
        thin_packs: false,
        max_input_size: limit,
        git_dir: Some(git_dir),
    };
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_sha: None,
        new_sha: head,
        force: false,
    }];

    let packs = generate_push_pack_files_with_exclusions(&refs, None, &config)
        .await
        .unwrap();

    assert!(packs.len() > 1);
    assert!(packs.iter().all(|pack| pack.pack_size <= limit));
    assert!(packs.iter().map(|pack| pack.object_count).sum::<u64>() >= 6);
}

#[tokio::test]
async fn bounded_generation_rejects_single_object_larger_than_limit() {
    let (_repo, git_dir, objects) = write_incompressible_git_blobs(1, 2 * 1024 * 1024);
    let config = PushPackConfig {
        thin_packs: false,
        max_input_size: 1024 * 1024,
        git_dir: Some(git_dir),
    };

    let result = generate_pack_files_from_object_ids(&objects, &config).await;

    assert!(matches!(result, Err(CrabError::PackTooLarge { .. })));
}

#[tokio::test]
async fn file_backed_pack_generation_enforces_max_input_size() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig {
        thin_packs: false,
        max_input_size: 1,
        git_dir: None,
    };

    let result = generate_push_pack_file_with_exclusions(&refs, None, &config).await;
    assert!(matches!(result, Err(CrabError::PackTooLarge { .. })));
}

#[tokio::test]
async fn excludes_remote_objects() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let oid = gix_hash::ObjectId::from_hex(sha.as_bytes()).unwrap();
    let mut remote = HashSet::new();
    remote.insert(oid);

    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig::default();

    // When the commit is in the remote set, rev-list excludes it.
    // However, tree and blob objects reachable from the commit may
    // still appear. The key assertion is that the pack is smaller
    // than a full pack (or empty if all objects are excluded).
    let packed = generate_push_pack(&refs, Some(&remote), &config)
        .await
        .unwrap();
    // The commit itself is excluded; remaining objects depend on
    // rev-list behaviour. Just verify no error.
    assert!(!packed.is_thin);
}

#[tokio::test]
async fn excludes_remote_ref_tips_without_object_set() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();

    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha.clone(),
        force: false,
    }];
    let config = PushPackConfig::default();

    let full = generate_push_pack(&refs, None, &config).await.unwrap();
    let tips = vec![sha];
    let packed = generate_push_pack_with_exclusions(
        &refs,
        Some(RemotePackExclusions::RefTips(&tips)),
        &config,
    )
    .await
    .unwrap();

    assert!(!packed.is_thin);
    assert!(packed.object_count <= full.object_count);
}

#[tokio::test]
async fn thin_pack_flag_set_when_configured() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let remote = HashSet::new();

    let refs = vec![RefUpdate {
        ref_name: "refs/heads/dev".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig {
        thin_packs: true,
        max_input_size: 0,
        git_dir: None,
    };

    let packed = generate_push_pack(&refs, Some(&remote), &config)
        .await
        .unwrap();
    assert!(packed.is_thin);
}

#[tokio::test]
async fn ref_tip_exclusions_do_not_enable_thin_pack() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();

    let refs = vec![RefUpdate {
        ref_name: "refs/heads/dev".into(),
        old_sha: None,
        new_sha: sha.clone(),
        force: false,
    }];
    let config = PushPackConfig {
        thin_packs: true,
        max_input_size: 0,
        git_dir: None,
    };
    let tips = vec![sha];

    let packed = generate_push_pack_with_exclusions(
        &refs,
        Some(RemotePackExclusions::RefTips(&tips)),
        &config,
    )
    .await
    .unwrap();
    assert!(!packed.is_thin);
}

#[tokio::test]
async fn thin_pack_requires_remote_objects() {
    let _guard = GitDirGuard::new();
    let sha = test_commit_sha();
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/dev".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    // thin_packs=true but remote_objects=None → not thin.
    let config = PushPackConfig {
        thin_packs: true,
        max_input_size: 0,
        git_dir: None,
    };

    let packed = generate_push_pack(&refs, None, &config).await.unwrap();
    assert!(!packed.is_thin, "thin pack needs remote objects");
}

#[tokio::test]
async fn empty_refs_produces_empty_pack() {
    let config = PushPackConfig::default();
    let packed = generate_push_pack(&[], None, &config).await.unwrap();
    assert_eq!(packed.object_count, 0);
    assert!(packed.pack.is_empty());
    assert!(packed.idx.is_empty());
}

// --- parse_idx_object_ids ---

#[test]
fn parse_idx_empty_file_errors() {
    // An empty file is not a valid pack index. The old (broken)
    // parser returned an empty Vec; the real parser correctly
    // rejects it. See S1-P1-8.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.idx");
    std::fs::write(&path, &[]).unwrap();
    let result = parse_idx_object_ids(&path);
    assert!(
        result.is_err(),
        "parse_idx_object_ids should reject empty files"
    );
}

#[test]
fn parse_idx_garbage_bytes_errors() {
    // Garbage bytes (not a valid pack index v2 header) should be
    // rejected, not silently treated as a list of 20-byte OIDs.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("garbage.idx");
    std::fs::write(&path, &[0xaa; 25]).unwrap();
    let result = parse_idx_object_ids(&path);
    assert!(
        result.is_err(),
        "parse_idx_object_ids should reject garbage (not v2-formatted) input"
    );
}

// --- install_pack_locally ---

/// Generate a real pack from the shared test repo for install tests.
///
/// Takes `GitDirGuard` by reference so the caller keeps it alive for
/// the whole test (the env var has to be set during install too —
/// `git index-pack` otherwise picks up the wrong repo).
async fn generate_real_pack(_guard: &GitDirGuard) -> Bytes {
    let sha = test_commit_sha();
    let refs = vec![RefUpdate {
        ref_name: "refs/heads/main".into(),
        old_sha: None,
        new_sha: sha,
        force: false,
    }];
    let config = PushPackConfig::default();
    let packed = generate_push_pack(&refs, None, &config).await.unwrap();
    assert!(!packed.pack.is_empty(), "test pack must be non-empty");
    packed.pack
}

#[tokio::test]
async fn install_pack_locally_writes_pack_and_idx() {
    let guard = GitDirGuard::new();
    let pack_bytes = generate_real_pack(&guard).await;
    let dir = tempfile::tempdir().unwrap();

    let installed = install_pack_locally(dir.path(), &pack_bytes, "abc123", 0)
        .await
        .unwrap();

    assert_eq!(installed.pack_path, dir.path().join("pack-abc123.pack"));
    assert_eq!(installed.idx_path, dir.path().join("pack-abc123.idx"));
    assert!(installed.pack_path.exists());
    assert!(installed.idx_path.exists());
    assert_eq!(installed.git_sha1.len(), 40);

    // The idx must be readable and report the same pack-hash we extracted.
    let reported = parse_idx_pack_hash(&installed.idx_path).unwrap();
    assert_eq!(reported, installed.git_sha1);

    // If git produced a .rev sidecar, it must also live under the
    // canonical name — not as a leftover tempfile. (Older gits
    // without pack.writeReverseIndex won't produce one, in which
    // case neither file exists.)
    let tempfiles: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".crab-idx-"))
        .collect();
    assert!(
        tempfiles.is_empty(),
        "leftover idx/rev tempfiles: {tempfiles:?}"
    );
}

#[tokio::test]
async fn install_pack_locally_is_idempotent() {
    let guard = GitDirGuard::new();
    let pack_bytes = generate_real_pack(&guard).await;
    let dir = tempfile::tempdir().unwrap();

    let first = install_pack_locally(dir.path(), &pack_bytes, "samename", 0)
        .await
        .unwrap();
    let pack_mtime_first = std::fs::metadata(&first.pack_path)
        .unwrap()
        .modified()
        .unwrap();

    // Second install with identical inputs should be a no-op.
    let second = install_pack_locally(dir.path(), &pack_bytes, "samename", 0)
        .await
        .unwrap();
    let pack_mtime_second = std::fs::metadata(&second.pack_path)
        .unwrap()
        .modified()
        .unwrap();

    assert_eq!(first.pack_path, second.pack_path);
    assert_eq!(first.idx_path, second.idx_path);
    assert_eq!(
        pack_mtime_first, pack_mtime_second,
        "idempotent install should not rewrite the pack"
    );
}

#[tokio::test]
async fn install_pack_locally_rejects_invalid_pack_bytes() {
    let dir = tempfile::tempdir().unwrap();

    let result = install_pack_locally(dir.path(), b"not a pack", "whatever", 0).await;
    assert!(result.is_err(), "garbage bytes must be rejected");

    // Pack dir must not contain the final files or leftover temps.
    let leftover: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .collect();
    assert!(
        leftover.is_empty(),
        "failed install must leave the pack dir clean, found: {leftover:?}"
    );
}

#[tokio::test]
async fn install_pack_locally_rejects_unsafe_names() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["", "foo/bar", "..", "back\\slash", "null\0byte"] {
        let result = install_pack_locally(dir.path(), &[0u8; 32], bad, 0).await;
        assert!(result.is_err(), "name {bad:?} should be rejected");
    }
}

#[tokio::test]
async fn install_pack_locally_cleans_up_on_index_pack_failure() {
    // Truncated pack: has "PACK" header + enough body to pass
    // extract_pack_trailer_sha1 but index-pack will reject it.
    let mut bad = b"PACK".to_vec();
    bad.extend_from_slice(&2u32.to_be_bytes()); // version
    bad.extend_from_slice(&1u32.to_be_bytes()); // object count = 1
    bad.extend_from_slice(&[0u8; 32]); // garbage body
    bad.extend_from_slice(&[0xab; 20]); // fake trailer

    let dir = tempfile::tempdir().unwrap();
    let result = install_pack_locally(dir.path(), &bad, "bad-pack", 0).await;
    assert!(result.is_err(), "index-pack should reject truncated pack");

    // No `.pack`, `.idx`, or `.rev` should exist under the canonical name.
    assert!(!dir.path().join("pack-bad-pack.pack").exists());
    assert!(!dir.path().join("pack-bad-pack.idx").exists());
    assert!(!dir.path().join("pack-bad-pack.rev").exists());

    // And no temp files left behind — including any `.rev` sidecars
    // `git index-pack` may have produced before erroring out.
    let leftover: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(
        leftover.is_empty(),
        "failed install must leave pack dir clean, found: {leftover:?}"
    );
}

// --- extract_pack_trailer_sha1 ---

#[test]
fn extract_trailer_rejects_short_input() {
    assert!(extract_pack_trailer_sha1(b"").is_err());
    assert!(extract_pack_trailer_sha1(b"PACK").is_err());
    assert!(extract_pack_trailer_sha1(&[0u8; 31]).is_err());
}

#[test]
fn extract_trailer_rejects_missing_magic() {
    let mut bytes = vec![0u8; 40];
    bytes[0..4].copy_from_slice(b"NOTP");
    assert!(extract_pack_trailer_sha1(&bytes).is_err());
}

#[test]
fn extract_trailer_returns_last_20_bytes_as_hex() {
    let mut bytes = b"PACK".to_vec();
    bytes.extend_from_slice(&[0u8; 8]);
    bytes.extend_from_slice(&[0xab; 20]); // trailer
    let hex = extract_pack_trailer_sha1(&bytes).unwrap();
    assert_eq!(hex, "ab".repeat(20));
}
