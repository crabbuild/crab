use super::*;

#[cfg(unix)]
#[test]
fn git_dir_override_preserves_non_utf8() {
    use std::os::unix::ffi::OsStringExt;
    use std::process::Command;

    const CHILD: &str = "CRAB_TEST_GIT_DIR_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let expected = PathBuf::from(std::env::var_os("GIT_DIR").expect("override"));
        assert_eq!(discover_git_dir_from(Path::new(".")), expected);
        return;
    }

    let fixture = tempfile::tempdir().expect("fixture");
    let git_dir = fixture
        .path()
        .join(std::ffi::OsString::from_vec(b"repo-\xff.git".to_vec()));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let init = Command::new("git")
            .args(["init", "--bare"])
            .arg(&git_dir)
            .env_remove("GIT_DIR")
            .output()
            .expect("git init");
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        let native = Command::new("git")
            .args(["rev-parse", "--git-dir"])
            .current_dir(fixture.path())
            .env("GIT_DIR", &git_dir)
            .output()
            .expect("native discovery");
        assert!(native.status.success());
        assert_eq!(
            native.stdout.strip_suffix(b"\n"),
            Some(git_dir.as_os_str().as_bytes())
        );
    }

    // Environment overrides stay in the child, avoiding process-global
    // environment mutation while other discovery tests run concurrently.
    let child = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "discover::tests::git_dir_override_preserves_non_utf8",
            "--nocapture",
        ])
        .current_dir(fixture.path())
        .env(CHILD, "1")
        .env("GIT_DIR", &git_dir)
        .output()
        .expect("discovery child");
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

#[test]
fn fallback_returns_dot_git_when_no_repo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let result = discover_git_dir_from(tmp.path());
    assert_eq!(result, PathBuf::from(".git"));
}

#[test]
fn discovers_standard_worktree_repo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).expect("objects");
    std::fs::create_dir_all(git_dir.join("refs").join("heads")).expect("refs");
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("head");
    std::fs::write(
        git_dir.join("refs").join("heads").join("main"),
        b"1111111111111111111111111111111111111111\n",
    )
    .expect("main");

    let discovered = discover_git_dir_from(tmp.path());
    assert!(
        discovered.ends_with(".git"),
        "expected path ending in .git, got {discovered:?}"
    );
}

#[test]
fn discovers_from_nested_subdirectory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).expect("objects");
    std::fs::create_dir_all(git_dir.join("refs").join("heads")).expect("refs");
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("head");
    std::fs::write(
        git_dir.join("refs").join("heads").join("main"),
        b"1111111111111111111111111111111111111111\n",
    )
    .expect("main");

    let nested = tmp.path().join("src").join("deep").join("module");
    std::fs::create_dir_all(&nested).expect("nested");

    let discovered = discover_git_dir_from(&nested);
    assert!(
        discovered.ends_with(".git"),
        "expected path ending in .git, got {discovered:?}"
    );
}

#[test]
fn common_dir_follows_linked_worktree_pointer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let common = tmp.path().join(".git");
    let linked = common.join("worktrees").join("feature");
    std::fs::create_dir_all(&common).expect("common");
    std::fs::create_dir_all(&linked).expect("linked");
    std::fs::write(linked.join("commondir"), b"../..\n").expect("commondir");

    assert_eq!(
        resolve_common_dir(&linked),
        common.canonicalize().expect("canonical")
    );
}

#[test]
fn main_worktree_root_from_follows_linked_worktree_common_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let main = tmp.path().join("main");
    let feature = tmp.path().join("feature");
    let common = main.join(".git");
    let linked = common.join("worktrees").join("feature");
    std::fs::create_dir_all(common.join("objects")).expect("objects");
    std::fs::create_dir_all(common.join("refs").join("heads")).expect("refs");
    std::fs::create_dir_all(&feature).expect("feature");
    std::fs::create_dir_all(&linked).expect("linked");
    std::fs::write(common.join("HEAD"), b"ref: refs/heads/main\n").expect("head");
    std::fs::write(
        common.join("refs").join("heads").join("main"),
        b"1111111111111111111111111111111111111111\n",
    )
    .expect("main");
    std::fs::write(
        feature.join(".git"),
        format!("gitdir: {}\n", linked.display()),
    )
    .expect("gitfile");
    std::fs::write(linked.join("commondir"), b"../..\n").expect("commondir");
    std::fs::write(
        linked.join("gitdir"),
        feature.join(".git").display().to_string(),
    )
    .expect("gitdir");
    std::fs::write(linked.join("HEAD"), b"ref: refs/heads/main\n").expect("linked head");

    assert_eq!(
        main_worktree_root_from(&feature).expect("root"),
        main.canonicalize().expect("canonical main")
    );
}
