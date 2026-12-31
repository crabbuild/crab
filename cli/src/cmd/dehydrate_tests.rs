use super::*;

#[tokio::test]
async fn literal_catalog_refuses_dehydrate_before_worktree_index_or_staging_changes() {
    let dir = setup_tracked_dir();
    let root = dir.path();
    let content = bytes::Bytes::from_static(b"payload matching an ordinary report's declared hash");
    let (runtime, pointer, _, mut catalog) =
        crate::read::test_support::stored_file_catalog(root, content.clone(), false)
            .await
            .unwrap();
    let literal = Pointer {
        shard_hint: None,
        ..pointer
    }
    .serialize();
    catalog
        .insert_literal(
            crab_git::pointer_intent::blob_id(&literal)
                .unwrap()
                .to_string(),
            literal.len() as u64,
        )
        .unwrap();
    let runtime = runtime.with_test_catalog(catalog).await.unwrap();
    let closed = runtime.shared_file_index_lookup();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join(".crab/staging")).unwrap();
    std::fs::write(root.join(".git/index"), b"existing index bytes").unwrap();
    std::fs::write(
        root.join(".crab/staging/retained"),
        b"retained staging bytes",
    )
    .unwrap();
    std::fs::write(root.join("report.bin"), &content).unwrap();
    let mut args = default_args();
    args.all = true;
    let error = dehydrate_captured(root, &args, &CancellationToken::new(), Some(runtime))
        .await
        .unwrap_err();
    assert!(matches!(error, error::CrabError::Configuration { key, .. } if key == "dehydrate"));
    assert_eq!(std::fs::read(root.join("report.bin")).unwrap(), content);
    assert_eq!(
        std::fs::read(root.join(".git/index")).unwrap(),
        b"existing index bytes"
    );
    assert_eq!(
        std::fs::read(root.join(".crab/staging/retained")).unwrap(),
        b"retained staging bytes"
    );
    assert!(
        closed.has_literal_blobs().is_err(),
        "failure drains the same captured lookup"
    );
}

fn sample_hash() -> [u8; 32] {
    let mut h = [0u8; 32];
    for (i, byte) in h.iter_mut().enumerate() {
        *byte = i as u8;
    }
    h
}

fn sample_pointer(size: u64) -> Pointer {
    Pointer {
        file_hash: sample_hash(),
        size,
        shard_hint: None,
    }
}

fn setup_tracked_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    dir
}

fn default_args() -> DehydrateArgs {
    DehydrateArgs {
        patterns: Vec::new(),
        all: false,
        ignore_profiles: false,
        mode: OutputMode::Text,
    }
}

// --- resolve_patterns tests ---

#[test]
fn resolve_all_matches_everything() {
    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let filter = resolve_patterns(&args).unwrap().unwrap();
    assert!(filter.matches("any/path/file.bin"));
}

#[test]
fn resolve_positional_globs() {
    let args = DehydrateArgs {
        patterns: vec!["*.bin".to_owned()],
        ..default_args()
    };
    let filter = resolve_patterns(&args).unwrap().unwrap();
    assert!(filter.matches("model.bin"));
    assert!(!filter.matches("model.txt"));
}

#[test]
fn resolve_returns_none_when_nothing_specified() {
    let args = default_args();
    assert!(resolve_patterns(&args).unwrap().is_none());
}

// --- dehydrate_one tests ---

#[test]
fn dehydrate_one_creates_valid_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    // Use content larger than a pointer (~120 bytes) so bytes_freed > 0.
    let content = vec![0xCD; 4096];
    std::fs::write(&path, &content).unwrap();

    let (original_size, pointer_size) = dehydrate_one(&path, None).unwrap();
    assert_eq!(original_size, 4096);
    assert!(pointer_size < original_size);

    // Verify the written file is a valid pointer.
    let written = std::fs::read(&path).unwrap();
    let ptr = Pointer::parse(&written).unwrap();
    assert_eq!(ptr.size, 4096);

    // Verify the hash matches blake3 of original content.
    let expected_hash = blake3::hash(&content);
    assert_eq!(ptr.file_hash, *expected_hash.as_bytes());
}

#[test]
fn dehydrate_one_pointer_round_trips_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.bin");
    let content = vec![0xAB; 4096];
    std::fs::write(&path, &content).unwrap();

    dehydrate_one(&path, None).unwrap();

    let written = std::fs::read(&path).unwrap();
    let ptr = Pointer::parse(&written).unwrap();
    assert_eq!(ptr.size, 4096);

    let expected_hash = blake3::hash(&content);
    assert_eq!(ptr.file_hash, *expected_hash.as_bytes());
}

// --- dehydrate_batch tests ---

#[test]
fn dehydrate_batch_processes_all_files() {
    let dir = tempfile::tempdir().unwrap();
    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_a, vec![0xAA; 1024]).unwrap();
    std::fs::write(&path_b, vec![0xBB; 2048]).unwrap();

    let files = vec![path_a.clone(), path_b.clone()];
    let cancel = CancellationToken::new();
    let dirty = HashSet::new();
    let summary = dehydrate_batch(dir.path(), &files, &dirty, &cancel).unwrap();

    assert_eq!(summary.dehydrated, 2);
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.dirty_skipped, 0);
    assert!(summary.bytes_freed > 0);

    // Both files should now be valid pointers.
    assert!(is_working_tree_pointer(&path_a).unwrap());
    assert!(is_working_tree_pointer(&path_b).unwrap());
}

#[test]
fn dehydrate_batch_respects_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    std::fs::write(&path, vec![0xAA; 1024]).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();

    let files = vec![path];
    let dirty = HashSet::new();
    let result = dehydrate_batch(dir.path(), &files, &dirty, &cancel);
    assert!(result.is_err());
}

#[test]
fn dehydrate_batch_skips_dirty_files() {
    let dir = tempfile::tempdir().unwrap();
    let path_clean = dir.path().join("clean.bin");
    let path_dirty = dir.path().join("dirty.bin");
    std::fs::write(&path_clean, vec![0xAA; 1024]).unwrap();
    std::fs::write(&path_dirty, vec![0xBB; 2048]).unwrap();

    let files = vec![path_clean.clone(), path_dirty.clone()];
    let cancel = CancellationToken::new();
    let dirty: HashSet<String> = ["dirty.bin".to_owned()].into_iter().collect();
    let summary = dehydrate_batch(dir.path(), &files, &dirty, &cancel).unwrap();

    assert_eq!(summary.dehydrated, 1);
    assert_eq!(summary.dirty_skipped, 1);

    // Clean file should be a pointer now.
    assert!(is_working_tree_pointer(&path_clean).unwrap());
    // Dirty file should remain hydrated.
    assert!(!is_working_tree_pointer(&path_dirty).unwrap());
}

#[test]
fn dehydrate_batch_all_dirty_dehydrates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0xAA; 1024]).unwrap();

    let files = vec![path.clone()];
    let cancel = CancellationToken::new();
    let dirty: HashSet<String> = ["data.bin".to_owned()].into_iter().collect();
    let summary = dehydrate_batch(dir.path(), &files, &dirty, &cancel).unwrap();

    assert_eq!(summary.dehydrated, 0);
    assert_eq!(summary.dirty_skipped, 1);
    assert!(!is_working_tree_pointer(&path).unwrap());
}

// --- query_dirty_files tests ---

#[test]
fn query_dirty_files_returns_empty_without_git() {
    let dir = tempfile::tempdir().unwrap();
    let dirty = query_dirty_files(dir.path());
    assert!(dirty.is_empty());
}

#[test]
fn query_dirty_files_detects_modified_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Initialize a git repo.
    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status();

    // Commit a file, then modify it.
    std::fs::write(root.join("data.bin"), b"original").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "data.bin"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    std::fs::write(root.join("data.bin"), b"modified").unwrap();

    let dirty = query_dirty_files(root);
    assert!(dirty.contains("data.bin"));
}

#[test]
fn query_dirty_files_detects_untracked_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }

    std::fs::write(root.join("new.bin"), b"untracked").unwrap();

    let dirty = query_dirty_files(root);
    assert!(dirty.contains("new.bin"));
}

#[test]
fn query_dirty_files_excludes_hydrated_pointer_files() {
    // Simulate the hydrate cycle: commit a pointer blob, then
    // replace the worktree file with full content. The dirty check
    // must NOT report this as dirty — it's a hydrated file.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status();

    // Write a valid crab pointer and commit it.
    let content = vec![0xAB; 4096];
    let hash = blake3::hash(&content);
    let pointer = crab_types::pointer::Pointer {
        file_hash: *hash.as_bytes(),
        size: 4096,
        shard_hint: None,
    };
    std::fs::write(root.join("data.bin"), pointer.serialize()).unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "data.bin"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "add pointer"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    // "Hydrate" the file — replace pointer with full content.
    std::fs::write(root.join("data.bin"), &content).unwrap();

    // The file is modified from git's perspective, but the index
    // blob is a pointer — so it should NOT be in the dirty set.
    let dirty = query_dirty_files(root);
    assert!(
        !dirty.contains("data.bin"),
        "hydrated file should not be reported as dirty, got: {dirty:?}"
    );
}

#[test]
fn query_dirty_files_still_detects_truly_modified_files() {
    // A file whose index blob is NOT a pointer should still be dirty.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status();

    // Commit a regular (non-pointer) file.
    std::fs::write(root.join("readme.txt"), b"original content").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "readme.txt"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    // Modify the file.
    std::fs::write(root.join("readme.txt"), b"modified content").unwrap();

    let dirty = query_dirty_files(root);
    assert!(
        dirty.contains("readme.txt"),
        "truly modified file should be dirty, got: {dirty:?}"
    );
}

#[cfg(feature = "gix-worktree")]
#[test]
fn query_dirty_files_detects_modified_files_in_linked_worktree() {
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

    std::fs::write(root.join("data.bin"), b"original").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "data.bin"])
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

    assert!(linked.join(".git").is_file());
    std::fs::write(linked.join("data.bin"), b"modified").unwrap();

    let dirty = query_dirty_files_via_gix(&linked).unwrap();
    assert!(
        dirty.contains("data.bin"),
        "linked worktree modified file should be dirty, got: {dirty:?}"
    );
}

#[test]
fn dehydrate_refuses_hydrated_content_that_does_not_match_committed_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let ok = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if ok.is_err() || !ok.unwrap().success() {
        return;
    }

    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status();

    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let original = vec![0xAB; 4096];
    let pointer = crab_types::pointer::Pointer {
        file_hash: *blake3::hash(&original).as_bytes(),
        size: original.len() as u64,
        shard_hint: None,
    };
    std::fs::write(root.join("data.bin"), pointer.serialize()).unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", ".gitattributes", "data.bin"])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "add pointer"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let modified = vec![0xCD; 4096];
    std::fs::write(root.join("data.bin"), &modified).unwrap();

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    let error = run_dehydrate_in(root, &args, &cancel).unwrap_err();

    assert_eq!(std::fs::read(root.join("data.bin")).unwrap(), modified);
    assert!(error.to_string().contains("committed pointer references"));
}

#[test]
fn dehydrate_refuses_tracked_content_without_committed_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let initialized = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if initialized.is_err() || !initialized.unwrap().success() {
        return;
    }

    for args in [
        ["config", "user.email", "test@test.com"],
        ["config", "user.name", "Test"],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success());
    }

    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();
    let content = vec![0xAB; 4096];
    std::fs::write(root.join("data.bin"), &content).unwrap();

    let attributes_added = std::process::Command::new("git")
        .args(["add", ".gitattributes"])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(attributes_added.success());
    let raw_oid = std::process::Command::new("git")
        .args(["hash-object", "-w", "--no-filters", "data.bin"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(raw_oid.status.success());
    let raw_oid = String::from_utf8(raw_oid.stdout).unwrap();
    let cache_info = format!("100644,{},data.bin", raw_oid.trim());
    let index_updated = std::process::Command::new("git")
        .args(["update-index", "--add", "--cacheinfo", &cache_info])
        .current_dir(root)
        .status()
        .unwrap();
    assert!(index_updated.success());
    let committed = std::process::Command::new("git")
        .args(["commit", "-m", "raw tracked file"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(committed.success());

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let error = run_dehydrate_in(root, &args, &CancellationToken::new()).unwrap_err();

    assert_eq!(std::fs::read(root.join("data.bin")).unwrap(), content);
    assert!(error.to_string().contains("committed Git blob"));
}

#[test]
fn dehydrate_linked_worktree_skips_dirty_and_invalidates_own_cache() {
    use crate::cache::{HydratedPointerCache, hydrated_pointer};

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

    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let clean_content = vec![0xAB; 4096];
    let clean_pointer = Pointer {
        file_hash: *blake3::hash(&clean_content).as_bytes(),
        size: clean_content.len() as u64,
        shard_hint: None,
    }
    .serialize();
    std::fs::write(root.join("clean.bin"), &clean_pointer).unwrap();
    std::fs::write(root.join("dirty.bin"), b"committed bytes").unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", ".gitattributes", "clean.bin", "dirty.bin"])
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
    assert!(linked.join(".git").is_file());

    std::fs::write(linked.join("clean.bin"), &clean_content).unwrap();
    std::fs::write(linked.join("dirty.bin"), b"local edits").unwrap();

    let main_cache_path =
        hydrated_pointer::cache_path_for_worktree_root(&root).expect("main cache");
    let linked_cache_path =
        hydrated_pointer::cache_path_for_worktree_root(&linked).expect("linked cache");
    assert_ne!(main_cache_path, linked_cache_path);

    std::fs::write(root.join("clean.bin"), &clean_content).unwrap();
    let main_entry = hydrated_pointer::entry_for_path(&root.join("clean.bin"), &clean_pointer)
        .expect("main cache entry");
    HydratedPointerCache::update_on_disk(&main_cache_path, [("clean.bin".to_owned(), main_entry)])
        .expect("seed main cache");
    let linked_entry = hydrated_pointer::entry_for_path(&linked.join("clean.bin"), &clean_pointer)
        .expect("linked cache entry");
    HydratedPointerCache::update_on_disk(
        &linked_cache_path,
        [("clean.bin".to_owned(), linked_entry)],
    )
    .expect("seed linked cache");

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(&linked, &args, &cancel).unwrap();

    assert_eq!(
        std::fs::read(linked.join("clean.bin")).unwrap(),
        clean_pointer
    );
    assert_eq!(
        std::fs::read(linked.join("dirty.bin")).unwrap(),
        b"local edits"
    );
    assert!(
        HydratedPointerCache::load_sync(&linked_cache_path)
            .get("clean.bin")
            .is_none()
    );
    assert!(
        HydratedPointerCache::load_sync(&main_cache_path)
            .get("clean.bin")
            .is_some()
    );
}

// --- walk_hydrated_files tests ---

#[test]
fn resolve_all_matches_root_and_nested_files() {
    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let filter = resolve_patterns(&args).unwrap().unwrap();
    assert!(filter.matches("root.bin"));
    assert!(filter.matches("nested/model.bin"));
}

#[test]
fn walk_collects_hydrated_files_only() {
    let dir = setup_tracked_dir();

    // Hydrated file (non-pointer content).
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    // Pointer file (should be skipped).
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("ptr.bin"), ptr.serialize()).unwrap();

    let filter = resolve_patterns(&DehydrateArgs {
        all: true,
        ..default_args()
    })
    .unwrap()
    .unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let cancel = CancellationToken::new();
    let mut out = Vec::new();
    walk_hydrated_files(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();

    assert_eq!(out.len(), 1);
    assert!(out[0].to_string_lossy().contains("data.bin"));
}

#[test]
fn walk_skips_hidden_directories() {
    let dir = setup_tracked_dir();
    let hidden = dir.path().join(".hidden");
    std::fs::create_dir(&hidden).unwrap();
    std::fs::write(hidden.join("secret.bin"), vec![0xAB; 8192]).unwrap();

    let filter = build_filter(&["**/*".to_owned()], &[]).unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let cancel = CancellationToken::new();
    let mut out = Vec::new();
    walk_hydrated_files(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();

    assert!(out.is_empty(), "hidden dir files should be skipped");
}

#[test]
fn walk_recurses_into_subdirectories() {
    let dir = setup_tracked_dir();
    let sub = dir.path().join("models");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("weights.bin"), vec![0xAB; 8192]).unwrap();

    let filter = build_filter(&["**/*".to_owned()], &[]).unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let cancel = CancellationToken::new();
    let mut out = Vec::new();
    walk_hydrated_files(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out).unwrap();

    assert_eq!(out.len(), 1);
    assert!(out[0].to_string_lossy().contains("weights.bin"));
}

#[test]
fn walk_respects_cancellation() {
    let dir = setup_tracked_dir();
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();

    let filter = build_filter(&["**/*".to_owned()], &[]).unwrap();
    let tracked = TrackedClassifier::open(dir.path()).unwrap();
    let mut out = Vec::new();
    let result = walk_hydrated_files(dir.path(), dir.path(), &tracked, &filter, &cancel, &mut out);
    assert!(result.is_err());
}

// --- run_dehydrate_in integration tests ---

#[test]
fn dehydrate_replaces_hydrated_files_with_pointers() {
    let dir = setup_tracked_dir();
    let content = vec![0xAB; 4096];
    std::fs::write(dir.path().join("model.bin"), &content).unwrap();

    let args = DehydrateArgs {
        patterns: vec!["*.bin".to_owned()],
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();

    // File should now be a pointer.
    let path = dir.path().join("model.bin");
    assert!(is_working_tree_pointer(&path).unwrap());

    let written = std::fs::read(&path).unwrap();
    let ptr = Pointer::parse(&written).unwrap();
    assert_eq!(ptr.size, 4096);
}

#[test]
fn dehydrate_skips_pointer_files() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    let pointer_bytes = ptr.serialize();
    std::fs::write(dir.path().join("already.bin"), &pointer_bytes).unwrap();

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();

    // File should still be the same pointer.
    let written = std::fs::read(dir.path().join("already.bin")).unwrap();
    assert_eq!(written, pointer_bytes);
}

#[test]
fn dehydrate_all_processes_all_hydrated_files() {
    let dir = setup_tracked_dir();
    std::fs::write(dir.path().join("a.bin"), vec![0xAA; 1024]).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![0xBB; 2048]).unwrap();

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();

    assert!(is_working_tree_pointer(&dir.path().join("a.bin")).unwrap());
    assert!(is_working_tree_pointer(&dir.path().join("b.bin")).unwrap());
}

#[test]
fn dehydrate_no_args_prints_help() {
    let dir = setup_tracked_dir();
    let args = default_args();
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();
}

#[test]
fn dehydrate_no_gitattributes_reports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();
}

#[test]
fn dehydrate_non_matching_pattern_reports_nothing() {
    let dir = setup_tracked_dir();
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let args = DehydrateArgs {
        patterns: vec!["*.txt".to_owned()],
        ..default_args()
    };
    let cancel = CancellationToken::new();
    run_dehydrate_in(dir.path(), &args, &cancel).unwrap();

    // File should still be hydrated (not a pointer).
    assert!(!is_working_tree_pointer(&dir.path().join("data.bin")).unwrap());
}

#[test]
fn atomic_write_creates_file() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("output.bin");
    let content = b"hello world";
    atomic_write(&dest, content).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), content);
}

#[test]
fn atomic_write_overwrites_existing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("output.bin");
    std::fs::write(&dest, b"old content").unwrap();
    let content = b"new content";
    atomic_write(&dest, content).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), content);
}

#[test]
fn atomic_write_avoids_git_racy_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("output.bin");
    let before = std::time::SystemTime::now();

    atomic_write(&dest, b"pointer").unwrap();

    assert!(std::fs::metadata(dest).unwrap().modified().unwrap() < before);
}

#[cfg(unix)]
#[test]
fn atomic_write_preserves_executable_mode() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("executable.bin");
    std::fs::write(&dest, b"old content").unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();

    atomic_write(&dest, b"new content").unwrap();

    assert_eq!(std::fs::metadata(&dest).unwrap().mode() & 0o777, 0o755);
}

// --- build_profile_protection tests ---

fn setup_prefetch_dir(root: &Path, toml_content: &str) {
    std::fs::write(root.join("crab.toml"), toml_content).unwrap();
}

#[test]
fn profile_protection_returns_none_when_ignore_profiles() {
    let dir = tempfile::tempdir().unwrap();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.md\"]\n",
    );
    let result = build_profile_protection(dir.path(), true);
    assert!(result.is_none());
}

#[test]
fn profile_protection_returns_none_when_no_prefetch_file() {
    let dir = tempfile::tempdir().unwrap();
    let result = build_profile_protection(dir.path(), false);
    assert!(result.is_none());
}

#[test]
fn profile_protection_returns_none_when_no_always_profile() {
    let dir = tempfile::tempdir().unwrap();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.ci]\npaths = [\"tests/**\"]\n",
    );
    let result = build_profile_protection(dir.path(), false);
    assert!(result.is_none());
}

#[test]
fn profile_protection_builds_glob_set_for_always_profile() {
    let dir = tempfile::tempdir().unwrap();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.md\", \"src/**/*.rs\"]\n",
    );
    let glob_set = build_profile_protection(dir.path(), false).unwrap();
    assert!(glob_set.is_match("README.md"));
    assert!(glob_set.is_match("src/main.rs"));
    assert!(glob_set.is_match("src/cmd/dehydrate.rs"));
    assert!(!glob_set.is_match("data.bin"));
}

#[test]
fn profile_protection_warns_on_invalid_toml() {
    let dir = tempfile::tempdir().unwrap();
    setup_prefetch_dir(dir.path(), "this is not valid toml {{{}}}");
    let result = build_profile_protection(dir.path(), false);
    assert!(result.is_none());
}

#[test]
fn profile_protection_returns_none_for_empty_always_paths() {
    let dir = tempfile::tempdir().unwrap();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = []\n",
    );
    let result = build_profile_protection(dir.path(), false);
    assert!(result.is_none());
}

// --- dehydrate with profile protection integration tests ---

#[test]
fn dehydrate_all_respects_always_profile() {
    let dir = setup_tracked_dir();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.bin\"]\n",
    );
    std::fs::write(dir.path().join("model.bin"), vec![0xAB; 4096]).unwrap();

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    dehydrate_native_view(dir.path(), &args, &cancel).unwrap();

    // File should remain hydrated because it matches the always profile.
    assert!(!is_working_tree_pointer(&dir.path().join("model.bin")).unwrap());
}

#[test]
fn dehydrate_all_with_ignore_profiles_overrides_protection() {
    let dir = setup_tracked_dir();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.bin\"]\n",
    );
    std::fs::write(dir.path().join("model.bin"), vec![0xAB; 4096]).unwrap();

    let args = DehydrateArgs {
        all: true,
        ignore_profiles: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    dehydrate_native_view(dir.path(), &args, &cancel).unwrap();

    // File should be dehydrated because --ignore-profiles was set.
    assert!(is_working_tree_pointer(&dir.path().join("model.bin")).unwrap());
}

#[test]
fn dehydrate_protects_only_matching_files() {
    let dir = setup_tracked_dir();
    // Protect only *.md files, not *.bin.
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.md\"]\n",
    );
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 4096]).unwrap();

    let args = DehydrateArgs {
        all: true,
        ..default_args()
    };
    let cancel = CancellationToken::new();
    dehydrate_native_view(dir.path(), &args, &cancel).unwrap();

    // *.bin is not protected, so it should be dehydrated.
    assert!(is_working_tree_pointer(&dir.path().join("data.bin")).unwrap());
}

#[test]
fn dehydrate_pattern_mode_respects_always_profile() {
    let dir = setup_tracked_dir();
    setup_prefetch_dir(
        dir.path(),
        "version = 1\n\n[remote]\nurl = \"crab://bucket/repo\"\n\n[prefetch.profiles.always]\npaths = [\"*.bin\"]\n",
    );
    std::fs::write(dir.path().join("model.bin"), vec![0xAB; 4096]).unwrap();

    let args = DehydrateArgs {
        patterns: vec!["*.bin".to_owned()],
        ..default_args()
    };
    let cancel = CancellationToken::new();
    dehydrate_native_view(dir.path(), &args, &cancel).unwrap();

    // Protected even in pattern mode.
    assert!(!is_working_tree_pointer(&dir.path().join("model.bin")).unwrap());
}
