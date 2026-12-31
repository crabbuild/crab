use super::*;
use std::io::Write;

#[test]
fn cancelled_prune_selection_stops_before_git_queries() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    for prune_recent in [false, true] {
        assert!(matches!(
            collect_protected_oids(prune_recent, &cancel),
            Err(CrabError::Cancelled)
        ));
    }
}

#[test]
fn format_size_display() {
    assert_eq!(format_size(0), "0 B");
    assert_eq!(format_size(500), "500 B");
    assert_eq!(format_size(1024), "1.0 KB");
    assert_eq!(format_size(1024 * 1024), "1.0 MB");
    assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
}

#[test]
fn collect_local_objects_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let objects = collect_local_objects(dir.path()).unwrap();
    assert!(objects.is_empty());
}

#[test]
fn collect_local_objects_with_fanout() {
    let dir = tempfile::tempdir().unwrap();
    let oid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    // Create fan-out structure: ab/cd/<oid>
    let obj_dir = dir.path().join("ab").join("cd");
    std::fs::create_dir_all(&obj_dir).unwrap();

    let obj_path = obj_dir.join(oid);
    let mut f = std::fs::File::create(&obj_path).unwrap();
    f.write_all(b"test content").unwrap();
    drop(f);

    let objects = collect_local_objects(dir.path()).unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].oid_hex, oid);
    assert_eq!(objects[0].size, 12); // "test content" is 12 bytes
}

#[test]
fn collect_local_objects_skips_non_hex_filenames() {
    let dir = tempfile::tempdir().unwrap();

    let obj_dir = dir.path().join("ab").join("cd");
    std::fs::create_dir_all(&obj_dir).unwrap();

    // Create a file with a non-hex name — should be skipped.
    let bad_path = obj_dir.join("not-a-valid-oid");
    std::fs::File::create(&bad_path).unwrap();

    let objects = collect_local_objects(dir.path()).unwrap();
    assert!(objects.is_empty());
}

#[test]
fn cleanup_empty_dirs_removes_empty() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("ab").join("cd");
    std::fs::create_dir_all(&nested).unwrap();

    cleanup_empty_dirs(dir.path());

    assert!(!nested.exists());
    assert!(!dir.path().join("ab").exists());
}

#[test]
fn cleanup_empty_dirs_preserves_non_empty() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("ab").join("cd");
    std::fs::create_dir_all(&nested).unwrap();

    // Put a file in the nested dir so it's not empty.
    std::fs::File::create(nested.join("keep")).unwrap();

    cleanup_empty_dirs(dir.path());

    assert!(nested.exists());
}

#[test]
fn parse_hex32_accepts_oid() {
    let hex = "ab".repeat(32);
    let parsed = parse_hex32(&hex).unwrap();
    assert_eq!(parsed, [0xab; 32]);
}

#[test]
fn parse_worktree_heads_extracts_each_checkout_head() {
    let output = "\
worktree /repo
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /repo-linked
HEAD 2222222222222222222222222222222222222222
detached
";

    let heads = parse_worktree_heads(output);

    assert_eq!(
        heads,
        vec![
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222"
        ]
    );
}

/// Build a fixture repo with two LFS pointer blobs: one
/// committed and therefore reachable from `refs/heads/main`,
/// another written to the ODB as a loose object but never
/// referenced. Verify `collect_referenced_oids` returns only
/// the reachable pointer's SHA-256 OID.
#[cfg(feature = "gix-revwalk")]
#[test]
fn lfs_prune_identifies_unreachable_pointers() {
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path();

    macro_rules! git {
        ($($arg:expr),+ $(,)?) => {
            Command::new("git")
                .args([$($arg),+])
                .current_dir(repo_dir)
        };
    }

    let Ok(init) = git!("init", "--initial-branch=main")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        eprintln!("skipping: git not available");
        return;
    };
    if !init.success() {
        eprintln!("skipping: git init failed");
        return;
    }

    let _ = git!("config", "user.email", "test@test.com").status();
    let _ = git!("config", "user.name", "Test").status();

    // Pointer A: referenced. Write as data.bin, commit it.
    let oid_a_hex = "aa".repeat(32);
    let pointer_a =
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid_a_hex}\nsize 100\n");
    std::fs::write(repo_dir.join("data.bin"), pointer_a.as_bytes()).unwrap();
    let _ = git!("add", "data.bin").status();
    let commit = git!("commit", "-m", "add pointer")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if !matches!(commit, Ok(s) if s.success()) {
        eprintln!("skipping: git commit failed");
        return;
    }

    // Pointer B: unreachable. Write as a loose blob in the ODB
    // via `git hash-object -w --stdin`, then don't reference it.
    let oid_b_hex = "bb".repeat(32);
    let pointer_b =
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid_b_hex}\nsize 200\n");
    let mut child = Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(repo_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(pointer_b.as_bytes())
        .unwrap();
    child.wait().unwrap();

    // Point GIT_DIR at the fixture repo so `discover_git_dir`
    // picks it up. Serialise against the process-wide mutex
    // shared with other tests that touch `GIT_DIR`. The mutex
    // is re-exported by `crate::test::git_repo::GIT_DIR_MUTEX`.
    let lock = crate::test::git_repo::GIT_DIR_MUTEX
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev = std::env::var("GIT_DIR").ok();
    // SAFETY: access is serialised via GIT_DIR_MUTEX held in
    // `lock` for the duration of the test body.
    unsafe { std::env::set_var("GIT_DIR", repo_dir.join(".git")) };

    let result = collect_referenced_oids();

    // Restore GIT_DIR before any assertion so a failure
    // doesn't leave the process env dirty for sibling tests.
    // SAFETY: GIT_DIR_MUTEX is still held via `lock`.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("GIT_DIR", v),
            None => std::env::remove_var("GIT_DIR"),
        }
    }
    drop(lock);

    let referenced = result.expect("walk");

    assert!(
        referenced.contains(&oid_a_hex),
        "referenced pointer's OID should be in the set: {referenced:?}"
    );
    assert!(
        !referenced.contains(&oid_b_hex),
        "unreferenced pointer's OID should NOT be in the set: {referenced:?}"
    );
}
