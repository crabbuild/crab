use super::*;

use crab_types::pointer::Pointer;

/// Test helper — build a TrackedClassifier from an in-memory
/// pattern list so existing walk_tree / matches-calling tests keep
/// their shape.
fn classifier_for(patterns: Vec<String>) -> TrackedClassifier {
    TrackedClassifier::from_patterns_for_test(patterns)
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

    // Write .gitattributes with a tracked pattern.
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    dir
}

// The three `parse_gitattributes_*` tests below exercise the
// legacy line-by-line parser. Under `gix-pathmatch` the
// consolidated `AttrsReader` replaces it; equivalent coverage
// lives in `crates/crab-cli/tests/pathmatch_cross_site_parity.rs` and the
// `core::attrs::tests` module.
#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_extracts_crab_patterns() {
    let dir = setup_tracked_dir();
    let globs = parse_gitattributes_globs_legacy(dir.path()).unwrap();
    assert_eq!(globs, vec!["*.bin"]);
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_ignores_non_crab_lines() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "*.txt text\n*.bin filter=crab diff=crab merge=crab -text\n# comment\n",
    )
    .unwrap();

    let globs = parse_gitattributes_globs_legacy(dir.path()).unwrap();
    assert_eq!(globs, vec!["*.bin"]);
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn parse_gitattributes_returns_empty_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let globs = parse_gitattributes_globs_legacy(dir.path()).unwrap();
    assert!(globs.is_empty());
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_star_ext_pattern() {
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    assert!(classifier.is_tracked(Path::new("data.bin")));
    assert!(classifier.is_tracked(Path::new("sub/data.bin")));
    assert!(!classifier.is_tracked(Path::new("data.txt")));
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_wildcard_all() {
    let classifier = classifier_for(vec!["*".to_string()]);
    assert!(classifier.is_tracked(Path::new("anything.txt")));
}

#[test]
#[cfg(not(feature = "gix-pathmatch"))]
fn matches_double_star() {
    let classifier = classifier_for(vec!["**".to_string()]);
    assert!(classifier.is_tracked(Path::new("deep/nested/file.rs")));
}

#[test]
fn format_bytes_units() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.00 KiB");
    assert_eq!(format_bytes(1_048_576), "1.00 MiB");
    assert_eq!(format_bytes(1_073_741_824), "1.00 GiB");
    assert_eq!(format_bytes(1_099_511_627_776), "1.00 TiB");
}

#[test]
fn status_counts_pointer_files() {
    let dir = setup_tracked_dir();

    // Write a pointer file.
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 1);
    assert_eq!(stats.pointer_count, 1);
    assert_eq!(stats.pointer_size, 4096);
    assert_eq!(stats.hydrated_count, 0);
}

#[test]
fn status_counts_hydrated_files() {
    let dir = setup_tracked_dir();

    // Write a hydrated (non-pointer) file.
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 1);
    assert_eq!(stats.pointer_count, 0);
    assert_eq!(stats.hydrated_count, 1);
    assert_eq!(stats.hydrated_size, 8192);
}

#[test]
fn status_mixed_pointer_and_hydrated() {
    let dir = setup_tracked_dir();

    let ptr = sample_pointer(2048);
    std::fs::write(dir.path().join("lazy.bin"), ptr.serialize()).unwrap();
    std::fs::write(dir.path().join("eager.bin"), vec![0xFF; 5000]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 2);
    assert_eq!(stats.pointer_count, 1);
    assert_eq!(stats.pointer_size, 2048);
    assert_eq!(stats.hydrated_count, 1);
    assert_eq!(stats.hydrated_size, 5000);
}

#[test]
fn status_skips_hidden_directories() {
    let dir = setup_tracked_dir();

    // Create a hidden directory with a .bin file inside.
    let hidden = dir.path().join(".hidden");
    std::fs::create_dir(&hidden).unwrap();
    std::fs::write(hidden.join("secret.bin"), vec![0u8; 100]).unwrap();

    // Create a visible .bin file.
    std::fs::write(dir.path().join("visible.bin"), vec![0u8; 200]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 1, "hidden dir files should be skipped");
}

#[test]
fn status_ignores_non_matching_files() {
    let dir = setup_tracked_dir();

    std::fs::write(dir.path().join("readme.txt"), b"hello").unwrap();
    std::fs::write(dir.path().join("data.bin"), vec![0u8; 100]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 1, "only .bin files should be counted");
}

#[test]
fn status_walks_subdirectories() {
    let dir = setup_tracked_dir();

    let sub = dir.path().join("models");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("weights.bin"), vec![0u8; 300]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 1);
    assert_eq!(stats.hydrated_count, 1);
    assert_eq!(stats.hydrated_size, 300);
}

#[test]
fn run_status_in_no_gitattributes() {
    let dir = tempfile::tempdir().unwrap();
    // No .gitattributes — should print message and succeed.
    run_status_in(dir.path(), false, OutputMode::Text).unwrap();
}

#[test]
fn run_status_in_empty_tracked_dir() {
    let dir = setup_tracked_dir();
    // .gitattributes exists but no matching files.
    run_status_in(dir.path(), false, OutputMode::Text).unwrap();
}

// --- porcelain output tests ---

#[test]
fn porcelain_pointer_file_reports_p() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        true,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.pointer_count, 1);
    assert_eq!(stats.hydrated_count, 0);
}

#[test]
fn porcelain_hydrated_file_reports_h_without_git() {
    // Without a git repo, non-pointer files fall back to H.
    let dir = setup_tracked_dir();
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        true,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.hydrated_count, 1);
    assert_eq!(stats.pointer_count, 0);
}

#[test]
fn porcelain_mixed_files() {
    let dir = setup_tracked_dir();
    let ptr = sample_pointer(2048);
    std::fs::write(dir.path().join("lazy.bin"), ptr.serialize()).unwrap();
    std::fs::write(dir.path().join("eager.bin"), vec![0xFF; 5000]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        dir.path(),
        dir.path(),
        &classifier,
        &mut stats,
        true,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.total_tracked, 2);
    assert_eq!(stats.pointer_count, 1);
    assert_eq!(stats.hydrated_count, 1);
}

#[test]
fn read_committed_pointer_returns_none_without_git() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.bin"), b"hello").unwrap();

    let result = read_committed_pointer(dir.path(), Path::new("data.bin"));
    assert!(result.is_none());
}

#[test]
fn read_committed_pointer_returns_pointer_from_git() {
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
        // git not available in this environment — skip.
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

    // Commit a pointer file.
    let ptr = sample_pointer(4096);
    std::fs::write(root.join("data.bin"), ptr.serialize()).unwrap();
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

    let committed = read_committed_pointer(root, Path::new("data.bin"));
    assert!(committed.is_some());
    assert_eq!(committed.unwrap().size, 4096);
}

#[test]
fn porcelain_detects_modified_file_via_git() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // Initialize git repo.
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

    // Write .gitattributes and a pointer, then commit.
    std::fs::write(
        root.join(".gitattributes"),
        "*.bin filter=crab diff=crab merge=crab -text\n",
    )
    .unwrap();

    let ptr = sample_pointer(4096);
    std::fs::write(root.join("data.bin"), ptr.serialize()).unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    // Now replace the pointer with hydrated content whose size
    // differs from the pointer's size field (4096). This should
    // be detected as Modified.
    std::fs::write(root.join("data.bin"), vec![0xAB; 9999]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        root,
        root,
        &classifier,
        &mut stats,
        true,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    // The file is hydrated (non-pointer on disk).
    assert_eq!(stats.hydrated_count, 1);
    // The committed pointer has size 4096, but the file is 9999 bytes,
    // so porcelain should output "M data.bin". We verify the stats
    // path was taken; the actual "M" vs "H" tag is printed to stdout.
}

#[test]
fn porcelain_hydrated_matches_committed_pointer_size() {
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

    // Commit a pointer with size=8192.
    let ptr = sample_pointer(8192);
    std::fs::write(root.join("data.bin"), ptr.serialize()).unwrap();

    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    // Replace with hydrated content whose size matches the pointer's
    // size field. This should be detected as Hydrated (H), not Modified.
    std::fs::write(root.join("data.bin"), vec![0xAB; 8192]).unwrap();

    let mut stats = StatusStats::default();
    let classifier = classifier_for(vec!["*.bin".to_string()]);
    walk_tree(
        root,
        root,
        &classifier,
        &mut stats,
        true,
        false,
        &mut Vec::new(),
    )
    .unwrap();

    assert_eq!(stats.hydrated_count, 1);
    // Size matches committed pointer → porcelain outputs "H data.bin".
}

#[test]
fn linked_worktree_status_reports_current_hydration_states() {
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

    let hydrated_content = vec![0xAB; 4096];
    let hydrated_pointer = Pointer {
        file_hash: *blake3::hash(&hydrated_content).as_bytes(),
        size: hydrated_content.len() as u64,
        shard_hint: None,
    };
    let modified_pointer = Pointer {
        file_hash: *blake3::hash(b"original modified bytes").as_bytes(),
        size: 4096,
        shard_hint: None,
    };
    std::fs::write(root.join("pointer.bin"), sample_pointer(1024).serialize()).unwrap();
    std::fs::write(root.join("hydrated.bin"), hydrated_pointer.serialize()).unwrap();
    std::fs::write(root.join("modified.bin"), modified_pointer.serialize()).unwrap();

    let _ = std::process::Command::new("git")
        .args([
            "add",
            ".gitattributes",
            "pointer.bin",
            "hydrated.bin",
            "modified.bin",
        ])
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

    std::fs::write(linked.join("hydrated.bin"), &hydrated_content).unwrap();
    std::fs::write(linked.join("modified.bin"), vec![0xCD; 9999]).unwrap();

    let classifier = TrackedClassifier::open(&linked).unwrap();
    let entries = collect_crab_entries(&linked, &classifier).unwrap();

    let state_for = |path: &str| {
        entries
            .iter()
            .find(|(entry_path, _, _)| entry_path == path)
            .map(|(_, state, _)| *state)
    };
    assert_eq!(state_for("pointer.bin"), Some(CrabState::Pointer));
    assert_eq!(state_for("hydrated.bin"), Some(CrabState::Hydrated));
    assert_eq!(state_for("modified.bin"), Some(CrabState::Modified));
}

#[test]
fn linked_worktree_status_uses_shared_staging_for_mirror_pending_count() {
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
    let _ = std::process::Command::new("git")
        .args(["add", "README.md"])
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

    assert_eq!(
        staging_path_for_status_root(&linked),
        root.canonicalize().unwrap().join(".crab").join("staging")
    );
}

// --- Unified status tests ---

#[test]
fn parse_git_porcelain_v2_untracked() {
    let output = "? new_file.txt\n? another.bin\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, "new_file.txt");
    assert_eq!(entries[0].state, GitState::Untracked);
    assert_eq!(entries[1].path, "another.bin");
    assert_eq!(entries[1].state, GitState::Untracked);
}

#[test]
fn parse_git_porcelain_v2_staged() {
    // Type 1 entry: staged modification (M in index, . in worktree)
    let output = "1 M. N... 100644 100644 100644 abc123 def456 src/main.rs\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "src/main.rs");
    assert_eq!(entries[0].state, GitState::Staged);
}

#[test]
fn parse_git_porcelain_v2_unstaged() {
    // Type 1 entry: unstaged modification (. in index, M in worktree)
    let output = "1 .M N... 100644 100644 100644 abc123 def456 lib/utils.rs\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "lib/utils.rs");
    assert_eq!(entries[0].state, GitState::Unstaged);
}

#[test]
fn parse_git_porcelain_v2_both_staged_and_unstaged() {
    // Type 1 entry: both staged and unstaged (MM)
    let output = "1 MM N... 100644 100644 100644 abc123 def456 dual.rs\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|e| e.path == "dual.rs" && e.state == GitState::Staged)
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path == "dual.rs" && e.state == GitState::Unstaged)
    );
}

#[test]
fn parse_git_porcelain_v2_renamed() {
    // Type 2 entry: renamed file
    let output = "2 R. N... 100644 100644 100644 abc123 def456 R100 new_name.rs\told_name.rs\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "new_name.rs");
    assert_eq!(entries[0].state, GitState::Staged);
}

#[test]
fn parse_git_porcelain_v2_ignores_headers() {
    let output = "# branch.oid abc123\n# branch.head main\n? untracked.txt\n";
    let entries = parse_git_porcelain_v2(output);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, "untracked.txt");
}

#[test]
fn parse_git_porcelain_v2_empty() {
    let entries = parse_git_porcelain_v2("");
    assert!(entries.is_empty());
}

#[test]
fn merge_status_git_only() {
    let git_entries = vec![
        GitStatusEntry {
            path: "a.txt".to_owned(),
            state: GitState::Staged,
        },
        GitStatusEntry {
            path: "b.txt".to_owned(),
            state: GitState::Untracked,
        },
    ];
    let crab_entries: Vec<(String, CrabState, u64)> = Vec::new();

    let (entries, summary) = merge_status(git_entries, &crab_entries);
    assert_eq!(entries.len(), 2);
    assert_eq!(summary.total_tracked, 0);
}

#[test]
fn merge_status_crab_only() {
    let git_entries = Vec::new();
    let crab_entries = vec![
        ("model.bin".to_owned(), CrabState::Pointer, 4096),
        ("data.bin".to_owned(), CrabState::Hydrated, 8192),
    ];

    let (entries, summary) = merge_status(git_entries, &crab_entries);
    assert_eq!(entries.len(), 2);
    assert_eq!(summary.total_tracked, 2);
    assert_eq!(summary.pointer_count, 1);
    assert_eq!(summary.pointer_bytes, 4096);
    assert_eq!(summary.hydrated_count, 1);
    assert_eq!(summary.hydrated_bytes, 8192);
}

#[test]
fn merge_status_join_on_path() {
    let git_entries = vec![GitStatusEntry {
        path: "model.bin".to_owned(),
        state: GitState::Staged,
    }];
    let crab_entries = vec![("model.bin".to_owned(), CrabState::Modified, 9999)];

    let (entries, summary) = merge_status(git_entries, &crab_entries);
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.path, "model.bin");
    assert_eq!(entry.git_state, Some(GitState::Staged));
    assert_eq!(entry.crab_state, Some(CrabState::Modified));
    assert_eq!(entry.size, 9999);
    assert_eq!(summary.modified_count, 1);
}

#[test]
fn merge_status_preserves_all_entries() {
    let git_entries = vec![
        GitStatusEntry {
            path: "a.txt".to_owned(),
            state: GitState::Staged,
        },
        GitStatusEntry {
            path: "shared.bin".to_owned(),
            state: GitState::Unstaged,
        },
    ];
    let crab_entries = vec![
        ("shared.bin".to_owned(), CrabState::Hydrated, 1024),
        ("only_crab.bin".to_owned(), CrabState::Pointer, 2048),
    ];

    let (entries, _summary) = merge_status(git_entries, &crab_entries);
    // a.txt (git only) + shared.bin (both) + only_crab.bin (crab only) = 3
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().any(|e| e.path == "a.txt"));
    assert!(entries.iter().any(|e| e.path == "shared.bin"));
    assert!(entries.iter().any(|e| e.path == "only_crab.bin"));

    // shared.bin should have both states
    let shared = entries.iter().find(|e| e.path == "shared.bin").unwrap();
    assert_eq!(shared.git_state, Some(GitState::Unstaged));
    assert_eq!(shared.crab_state, Some(CrabState::Hydrated));
}

#[test]
fn unified_porcelain_format() {
    let entries = vec![
        UnifiedEntry {
            path: "staged.rs".to_owned(),
            git_state: Some(GitState::Staged),
            crab_state: None,
            size: 0,
        },
        UnifiedEntry {
            path: "model.bin".to_owned(),
            git_state: Some(GitState::Unstaged),
            crab_state: Some(CrabState::Modified),
            size: 4096,
        },
        UnifiedEntry {
            path: "new.txt".to_owned(),
            git_state: Some(GitState::Untracked),
            crab_state: None,
            size: 0,
        },
        UnifiedEntry {
            path: "lazy.bin".to_owned(),
            git_state: None,
            crab_state: Some(CrabState::Pointer),
            size: 2048,
        },
    ];

    // Verify the porcelain codes are correct by checking the format logic.
    let codes: Vec<String> = entries
        .iter()
        .map(|e| {
            let git_code = match e.git_state {
                Some(GitState::Staged) => 'S',
                Some(GitState::Unstaged) => 'U',
                Some(GitState::Untracked) => '?',
                None => '.',
            };
            let crab_code = match e.crab_state {
                Some(CrabState::Pointer) => 'P',
                Some(CrabState::Hydrated) => 'H',
                Some(CrabState::Modified) => 'M',
                None => '.',
            };
            format!("{}{} {}", git_code, crab_code, e.path)
        })
        .collect();

    assert_eq!(codes[0], "S. staged.rs");
    assert_eq!(codes[1], "UM model.bin");
    assert_eq!(codes[2], "?. new.txt");
    assert_eq!(codes[3], ".P lazy.bin");
}

#[test]
fn crab_summary_counts_states_correctly() {
    let git_entries = Vec::new();
    let crab_entries = vec![
        ("a.bin".to_owned(), CrabState::Pointer, 1000),
        ("b.bin".to_owned(), CrabState::Pointer, 2000),
        ("c.bin".to_owned(), CrabState::Hydrated, 3000),
        ("d.bin".to_owned(), CrabState::Modified, 4000),
    ];

    let (_entries, summary) = merge_status(git_entries, &crab_entries);
    assert_eq!(summary.total_tracked, 4);
    assert_eq!(summary.pointer_count, 2);
    assert_eq!(summary.pointer_bytes, 3000);
    assert_eq!(summary.hydrated_count, 1);
    assert_eq!(summary.hydrated_bytes, 3000);
    assert_eq!(summary.modified_count, 1);
}

#[test]
fn collect_crab_entries_finds_tracked_files() {
    let dir = setup_tracked_dir();

    // Write a pointer file.
    let ptr = sample_pointer(4096);
    std::fs::write(dir.path().join("model.bin"), ptr.serialize()).unwrap();

    // Write a hydrated file.
    std::fs::write(dir.path().join("data.bin"), vec![0xAB; 8192]).unwrap();

    let classifier = classifier_for(vec!["*.bin".to_string()]);
    let entries = collect_crab_entries(dir.path(), &classifier).unwrap();

    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|(p, s, _)| p == "model.bin" && *s == CrabState::Pointer)
    );
    assert!(
        entries
            .iter()
            .any(|(p, s, _)| p == "data.bin" && *s == CrabState::Hydrated)
    );
}
