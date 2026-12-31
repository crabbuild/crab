use super::*;
use crate::test::git_repo::GIT_DIR_MUTEX;

fn temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    dir
}

#[test]
fn dedup_without_local_objects_is_noop() {
    let _guard = GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = temp_git_repo();
    let cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let result = run_lfs_dedup(LfsDedupOptions {
        crab_cache: true,
        ..LfsDedupOptions::default()
    });
    std::env::set_current_dir(cwd).unwrap();

    assert!(result.is_ok());
}

#[test]
fn hash_lfs_object_reports_expected_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let data = b"dedup me";
    let sha: [u8; 32] = Sha256::digest(data).into();
    let oid = crab_git::lfs_pointer::hex_encode(&sha);
    let path = dir.path().join(&oid);
    std::fs::write(&path, data).unwrap();
    let digest = hash_lfs_object(&LocalLfsObject {
        oid_hex: oid.clone(),
        object_path: path,
        size: data.len() as u64,
    })
    .unwrap();
    assert_eq!(digest.sha256_hex, oid);
    assert_eq!(digest.blake3, *blake3::hash(data).as_bytes());
    assert_eq!(digest.size, data.len() as u64);
}

#[test]
fn verify_lfs_file_rejects_corrupt_cache_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let expected = b"expected bytes";
    let actual = b"corrupt bytes";
    let oid: [u8; 32] = Sha256::digest(expected).into();
    let path = dir.path().join("object");
    std::fs::write(&path, actual).unwrap();

    let error = verify_lfs_file(
        &path,
        &LfsPointer {
            oid,
            size: expected.len() as u64,
            extensions: Vec::new(),
        },
        "model.bin",
    )
    .unwrap_err();

    assert!(error.to_string().contains("indexed LFS SHA-256 and size"));
}

#[test]
fn batch_read_blobs_filters_large_git_objects() {
    let _guard = GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = temp_git_repo();
    let large = vec![b'x'; crab_git::lfs_pointer::MAX_LFS_POINTER_SIZE + 1];
    let mut child = Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child.stdin.as_mut().unwrap().write_all(&large).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let oid = String::from_utf8(output.stdout).unwrap().trim().to_owned();

    let blobs = batch_read_blobs(
        dir.path(),
        &[(oid, String::from("large-not-a-pointer.bin"))],
    )
    .unwrap();

    assert!(blobs.is_empty());
}

#[test]
fn worktree_dedup_replaces_from_verified_lfs_object() {
    let _guard = GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = temp_git_repo();
    for args in [
        ["config", "user.email", "test@example.com"],
        ["config", "user.name", "Test"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let content = b"verified LFS worktree content";
    let oid: [u8; 32] = Sha256::digest(content).into();
    let pointer = LfsPointer {
        oid,
        size: content.len() as u64,
        extensions: Vec::new(),
    };
    let worktree_path = dir.path().join("model.bin");
    std::fs::write(&worktree_path, pointer.serialize()).unwrap();
    assert!(
        Command::new("git")
            .args(["add", "model.bin"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "add LFS pointer"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let git_dir = dir.path().join(".git");
    let object_path = local_lfs_object_path(
        &git_dir.join("lfs"),
        &crab_git::lfs_pointer::hex_encode(&oid),
    );
    std::fs::create_dir_all(object_path.parent().unwrap()).unwrap();
    std::fs::write(&object_path, content).unwrap();
    std::fs::write(&worktree_path, content).unwrap();
    assert!(
        Command::new("git")
            .args(["update-index", "--assume-unchanged", "model.bin"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    if ensure_cow_clone_supported(&git_dir).is_err() {
        return;
    }

    let original_cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();
    let result = run_worktree_dedup(false, &CancellationToken::new());
    std::env::set_current_dir(original_cwd).unwrap();

    result.unwrap();
    assert_eq!(std::fs::read(worktree_path).unwrap(), content);
}

#[test]
fn collect_crab_pointers_includes_index() {
    let _guard = GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = temp_git_repo();
    let data = b"indexed crab pointer";
    let pointer = Pointer {
        file_hash: *blake3::hash(data).as_bytes(),
        size: data.len() as u64,
        shard_hint: None,
    };
    std::fs::write(dir.path().join("model.bin"), pointer.serialize()).unwrap();
    Command::new("git")
        .args(["add", "model.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let pointers = collect_crab_pointers(dir.path()).unwrap();
    assert_eq!(pointers.len(), 1);
    assert_eq!(pointers[0].path, "model.bin");
}

#[test]
fn head_blob_refs_parses_nul_separated_ls_tree_records() {
    let _guard = GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = temp_git_repo();
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    std::fs::write(dir.path().join("model.bin"), b"content").unwrap();
    Command::new("git")
        .args(["add", "model.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let refs = head_blob_refs(dir.path()).unwrap();

    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].1, "model.bin");
}

#[test]
fn backup_path_stays_next_to_target() {
    let backup = backup_path(Path::new("dir/model.bin"));
    assert_eq!(backup.parent(), Some(Path::new("dir")));
    assert!(
        backup
            .to_string_lossy()
            .contains(".model.bin.crab-lfs-dedup-backup.")
    );
}

#[test]
fn optimize_dedup_honors_cancellation_before_repository_discovery() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = run_lfs_dedup_with_cancel(LfsDedupOptions::default(), &cancel).unwrap_err();
    assert!(matches!(error, CrabError::Cancelled));
}
