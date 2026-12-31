use super::*;
use std::fs;

fn temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    dir
}

fn get_config(root: &Path, key: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["config", key])
        .current_dir(root)
        .output()
        .unwrap();
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        None
    }
}

#[test]
fn update_sets_config_entries() {
    let dir = temp_git_repo();
    run_lfs_update_in(dir.path(), false, false).unwrap();

    let agent = get_config(dir.path(), "lfs.standalonetransferagent");
    assert_eq!(agent.as_deref(), Some("crab"));

    let args = get_config(dir.path(), "lfs.customtransfer.crab.args");
    assert_eq!(args.as_deref(), Some("lfs-transfer-agent"));

    let concurrent = get_config(dir.path(), "lfs.customtransfer.crab.concurrent");
    assert_eq!(concurrent.as_deref(), Some("true"));

    let direction = get_config(dir.path(), "lfs.customtransfer.crab.direction");
    assert_eq!(direction.as_deref(), Some("both"));

    let clean = get_config(dir.path(), "filter.lfs.clean");
    assert!(
        clean
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs clean -- %f")),
        "clean filter should invoke crab lfs clean, got: {clean:?}"
    );

    let smudge = get_config(dir.path(), "filter.lfs.smudge");
    assert!(
        smudge
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs smudge -- %f")),
        "smudge filter should invoke crab lfs smudge, got: {smudge:?}"
    );

    let process = get_config(dir.path(), "filter.lfs.process");
    assert!(
        process
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs filter-process")),
        "process filter should invoke crab lfs filter-process, got: {process:?}"
    );

    let required = get_config(dir.path(), "filter.lfs.required");
    assert_eq!(required.as_deref(), Some("true"));
}

#[test]
fn update_creates_hook_when_missing() {
    let dir = temp_git_repo();
    run_lfs_update_in(dir.path(), false, false).unwrap();

    let hook = dir.path().join(".git/hooks/pre-push");
    assert!(hook.exists());
    let content = fs::read_to_string(&hook).unwrap();
    assert!(content.contains("crab lfs pre-push"));
}

#[test]
fn update_force_overwrites_modified_hook() {
    let dir = temp_git_repo();

    // Create a custom hook.
    let hooks_dir = dir.path().join(".git/hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    fs::write(hooks_dir.join("pre-push"), "#!/bin/sh\necho custom\n").unwrap();

    // Without force, update fails closed and preserves the custom hook.
    assert!(run_lfs_update_in(dir.path(), false, false).is_err());
    let content = fs::read_to_string(hooks_dir.join("pre-push")).unwrap();
    assert!(content.contains("custom"));

    // With force, the hook is overwritten.
    run_lfs_update_in(dir.path(), true, false).unwrap();
    let content = fs::read_to_string(hooks_dir.join("pre-push")).unwrap();
    assert!(content.contains("crab lfs pre-push"));
}
