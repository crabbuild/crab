use super::*;

#[test]
fn parses_git_version_with_platform_suffix() {
    let parsed = GitVersion::parse("git version 2.39.3 (Apple Git-146)").expect("parse");
    assert_eq!(parsed.major, 2);
    assert_eq!(parsed.minor, 39);
    assert_eq!(parsed.patch, Some(3));
    assert!(parsed.is_at_least(2, 39));
}

#[test]
fn compatibility_matrix_tracks_newer_manual_options() {
    let options: Vec<&str> = LATEST_TRACKED_VERSION_GATED_OPTIONS
        .iter()
        .map(|option| option.option)
        .collect();
    assert!(options.contains(&"--orphan"));
    assert!(options.contains(&"--relative-paths"));
    assert!(options.contains(&"--no-relative-paths"));
}

#[test]
fn parses_porcelain_records() {
    let input = b"worktree /repo\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\nworktree /linked\nHEAD 2222222222222222222222222222222222222222\ndetached\nlocked testing\n\n";
    let records = parse_worktree_list_porcelain(input, false).expect("parse porcelain");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].path, "/repo");
    assert_eq!(records[0].branch.as_deref(), Some("refs/heads/main"));
    assert!(records[1].detached);
    assert!(records[1].locked);
    assert_eq!(records[1].lock_reason.as_deref(), Some("testing"));
}

#[test]
fn parses_nul_porcelain_records() {
    let input = b"worktree /repo\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0worktree /linked\0HEAD 2222222222222222222222222222222222222222\0detached\0\0";
    let records = parse_worktree_list_porcelain(input, true).expect("parse porcelain");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].path, "/repo");
    assert_eq!(records[1].path, "/linked");
    assert!(records[1].detached);
}

#[test]
fn nul_porcelain_preserves_field_whitespace() {
    let input = b"worktree /repo\r\0locked reason\r\0future value\r\0\0";
    let records = parse_worktree_list_porcelain(input, true).unwrap();
    assert_eq!(records[0].path, "/repo\r");
    assert_eq!(records[0].lock_reason.as_deref(), Some("reason\r"));
    assert_eq!(records[0].extra[0].value.as_deref(), Some("value\r"));
}

#[test]
fn line_porcelain_accepts_crlf_record_boundaries() {
    let records = parse_worktree_list_porcelain(
        b"worktree /repo\r\nbare\r\n\r\nworktree /linked\r\ndetached\r\n\r\n",
        false,
    )
    .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].path, "/repo");
    assert!(records[0].bare);
    assert!(records[1].detached);
}

#[cfg(unix)]
#[test]
fn native_git_nul_porcelain_preserves_carriage_return_in_path() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo\r");
    let git = || {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
    };
    let init = git()
        .args(["init", "--bare", "--quiet"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let output = git()
        .current_dir(&repo)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = parse_worktree_list_porcelain(&output.stdout, true).unwrap();
    assert_eq!(Path::new(&records[0].path), repo.canonicalize().unwrap());
}

#[test]
fn linked_identity_map_resolves_relative_gitdir_files_from_admin_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let common_dir = tmp.path().join("repo").join(".git");
    let admin_dir = common_dir.join("worktrees").join("linked");
    let linked = tmp.path().join("linked");

    std::fs::create_dir_all(&admin_dir).unwrap();
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(
        linked.join(".git"),
        "gitdir: ../repo/.git/worktrees/linked\n",
    )
    .unwrap();
    std::fs::write(admin_dir.join("gitdir"), "../../../../linked/.git\n").unwrap();

    let identities = linked_identity_map(&common_dir).expect("identity map");
    let linked_key = normalize_identity_path(&linked);

    assert_eq!(
        identities.get(&linked_key).map(String::as_str),
        Some("linked")
    );
}
