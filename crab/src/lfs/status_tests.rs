use super::*;

/// Build a status entry with explicit fields. Keeps tests readable
/// without exposing internal defaults.
fn entry(path: &str, old: Option<&str>, new: Option<&str>, staged: bool) -> LfsFileStatus {
    LfsFileStatus {
        path: path.to_owned(),
        old_oid: old.map(str::to_owned),
        new_oid: new.map(str::to_owned),
        staged,
        renamed_from: None,
    }
}

/// Shared fixture OIDs — meaningful hex shapes so failures print
/// paths that are easy to read.
const OID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OID_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn pair_renames_promotes_del_add_pair_sharing_oid() {
    let mut v = vec![
        entry("old.bin", Some(OID_A), None, true),
        entry("new.bin", None, Some(OID_A), true),
    ];
    pair_renames(&mut v);
    assert_eq!(v.len(), 1, "del+add with same oid collapse into rename");
    assert_eq!(v[0].path, "new.bin");
    assert_eq!(v[0].renamed_from.as_deref(), Some("old.bin"));
    assert_eq!(v[0].old_oid.as_deref(), Some(OID_A));
    assert_eq!(v[0].new_oid.as_deref(), Some(OID_A));
}

#[test]
fn pair_renames_leaves_unrelated_entries_alone() {
    let mut v = vec![
        entry("old.bin", Some(OID_A), None, true), // deletion
        entry("new.bin", None, Some(OID_B), true), // addition, different oid
        entry("mod.bin", Some(OID_A), Some(OID_B), true), // modification
    ];
    let before = v.clone();
    pair_renames(&mut v);
    assert_eq!(
        v.len(),
        before.len(),
        "no pair shares an oid; nothing collapses"
    );
    for (got, want) in v.iter().zip(before.iter()) {
        assert_eq!(got.path, want.path);
        assert_eq!(got.renamed_from, want.renamed_from);
    }
}

#[test]
fn pair_renames_pairs_multiple_deletions_with_multiple_additions() {
    // Two LFS-tracked files with identical content both get renamed.
    // Deterministic pairing: first deletion at OID_A pairs with the
    // first addition at OID_A.
    let mut v = vec![
        entry("old1.bin", Some(OID_A), None, true),
        entry("old2.bin", Some(OID_A), None, true),
        entry("new1.bin", None, Some(OID_A), true),
        entry("new2.bin", None, Some(OID_A), true),
    ];
    pair_renames(&mut v);
    assert_eq!(v.len(), 2, "both pairs collapse to renames");
    let paths: Vec<&str> = v.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"new1.bin"));
    assert!(paths.contains(&"new2.bin"));
    let renamed_froms: Vec<&str> = v.iter().filter_map(|e| e.renamed_from.as_deref()).collect();
    assert!(renamed_froms.contains(&"old1.bin"));
    assert!(renamed_froms.contains(&"old2.bin"));
}

#[test]
fn pair_renames_empty_input_is_noop() {
    let mut v: Vec<LfsFileStatus> = Vec::new();
    pair_renames(&mut v);
    assert!(v.is_empty());
}

/// Named regression guard requested by Task 7.7.
///
/// When an LFS-tracked pointer file is renamed (same content, new
/// path), `lfs_status` must surface a single `Rename` entry rather
/// than the delete + add pair that a raw `diff-index` without `-M`
/// produces. This matches `git lfs status`'s `R old -> new`
/// behavior and keeps the LFS status summary counts honest.
#[test]
fn lfs_status_handles_rename_from_pointer_to_pointer() {
    let mut v = vec![
        // Delete the pointer at the old path.
        entry("models/weights.bin", Some(OID_A), None, true),
        // Add the same pointer at the new path. Identical OID
        // means the content is provably unchanged — this is a rename.
        entry("models/v2/weights.bin", None, Some(OID_A), true),
    ];
    pair_renames(&mut v);

    assert_eq!(
        v.len(),
        1,
        "pointer-to-pointer rename collapses to one entry"
    );
    let r = &v[0];
    assert_eq!(r.path, "models/v2/weights.bin");
    assert_eq!(r.renamed_from.as_deref(), Some("models/weights.bin"));
    assert_eq!(r.old_oid.as_deref(), Some(OID_A));
    assert_eq!(r.new_oid.as_deref(), Some(OID_A));
    assert!(r.staged, "staged flag preserved through pairing");
}

/// Conservative-semantics guard for the exact-OID matching engine.
///
/// If a pointer is renamed *and* its content changes (e.g. the
/// underlying model was replaced with a new version at a new path),
/// the two index entries have different OIDs. `git diff-index -M`
/// with its default 50% similarity would still call this a rename
/// if the pointer text happens to be 50% line-identical (both are
/// short pointer blobs — easy to hit that bar), producing a noisy
/// false-positive rename. Exact-OID matching refuses to collapse
/// them, and the caller sees a cleaner delete + add pair.
///
/// This test codifies that "correctness" definition for LFS
/// specifically — exact-OID matching is deliberately stricter than
/// git's default, because LFS pointers are content-identity.
#[test]
fn rename_with_content_change_stays_as_delete_add_pair() {
    let mut v = vec![
        // Delete a pointer at the old path (OID_A).
        entry("models/weights.bin", Some(OID_A), None, true),
        // Add a *different* pointer at a new path (OID_B).
        // Even though the paths look like a rename, the content
        // differs — this is two independent changes, not a rename.
        entry("models/v2/weights.bin", None, Some(OID_B), true),
    ];
    pair_renames(&mut v);

    assert_eq!(
        v.len(),
        2,
        "rename-with-content-change stays separate (different OIDs)",
    );
    for e in &v {
        assert!(
            e.renamed_from.is_none(),
            "no pairing when OIDs differ: {e:?}",
        );
    }
}

/// Symmetry: deletion and addition can appear in either order in
/// the raw diff output. Exact-OID pairing must be order-independent.
#[test]
fn pair_renames_is_independent_of_del_add_order() {
    let mut add_first = vec![
        entry("new.bin", None, Some(OID_A), false),
        entry("old.bin", Some(OID_A), None, false),
    ];
    let mut del_first = vec![
        entry("old.bin", Some(OID_A), None, false),
        entry("new.bin", None, Some(OID_A), false),
    ];
    pair_renames(&mut add_first);
    pair_renames(&mut del_first);

    assert_eq!(add_first.len(), 1);
    assert_eq!(del_first.len(), 1);
    assert_eq!(add_first[0].path, "new.bin");
    assert_eq!(del_first[0].path, "new.bin");
    assert_eq!(add_first[0].renamed_from.as_deref(), Some("old.bin"));
    assert_eq!(del_first[0].renamed_from.as_deref(), Some("old.bin"));
}

#[test]
fn rename_serialization_omits_field_when_absent() {
    // Regression guard for JSON consumers: entries that are NOT
    // renames must serialize without a `renamed_from` field at all
    // (skip_serializing_if = Option::is_none), keeping the schema
    // backwards-compatible with pre-rename-detection clients.
    let e = entry("unchanged.bin", Some(OID_A), Some(OID_B), true);
    let v = serde_json::to_value(&e).unwrap();
    assert!(
        !v.as_object().unwrap().contains_key("renamed_from"),
        "renamed_from should be absent on non-rename entries, got {v}"
    );
}

#[test]
fn rename_serialization_includes_field_when_present() {
    let mut e = entry("new.bin", Some(OID_A), Some(OID_A), true);
    e.renamed_from = Some("old.bin".to_owned());
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["renamed_from"], "old.bin");
}

#[test]
fn non_zero_hash_drops_all_zeroes() {
    assert_eq!(non_zero_hash("0".repeat(40)), None);
    assert_eq!(non_zero_hash(OID_A.to_owned()), Some(OID_A.to_owned()),);
}

#[test]
fn lfs_status_uses_linked_worktree_index_and_worktree() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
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
        "*.dat filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(root.join("tracked.dat"), b"committed linked bytes").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", ".gitattributes", "tracked.dat"])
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

    std::fs::write(root.join("main-only.dat"), b"main staged bytes").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "main-only.dat"])
        .current_dir(&root)
        .status();
    std::fs::write(linked.join("tracked.dat"), b"linked edited bytes").unwrap();

    let entries = lfs_status(&linked).unwrap();

    assert_eq!(entries.len(), 1, "linked status entries: {entries:?}");
    let entry = &entries[0];
    assert_eq!(entry.path, "tracked.dat");
    assert!(!entry.staged);
    assert_ne!(entry.old_oid, entry.new_oid);
    assert!(
        entries.iter().all(|entry| entry.path != "main-only.dat"),
        "main worktree index state leaked into linked status: {entries:?}"
    );
}
