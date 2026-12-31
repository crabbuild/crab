use super::*;

struct TempGitRepo {
    _git_env: crate::test::git_repo::CleanGitEnvGuard,
    dir: tempfile::TempDir,
}

impl TempGitRepo {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn temp_git_repo() -> TempGitRepo {
    let git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    TempGitRepo {
        _git_env: git_env,
        dir,
    }
}

#[test]
fn install_sets_filter_config() {
    let dir = temp_git_repo();
    let args = InstallArgs {
        scope: InstallScope::Local,
        force: true,
        skip_smudge: false,
        aliases: false,
        no_completions: true,
    };

    run_install_in(dir.path(), &args).unwrap();

    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.required"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(val, "true");

    let diff_command = git_config_value(dir.path(), "--local", "diff.crab.command")
        .unwrap()
        .expect("diff driver command");
    assert!(
        diff_command.contains("diff-driver"),
        "diff.crab.command should run diff-driver, got: {diff_command}",
    );
}

#[test]
fn uninstall_removes_filter_config() {
    let dir = temp_git_repo();
    let args = InstallArgs {
        scope: InstallScope::Local,
        force: true,
        skip_smudge: false,
        aliases: false,
        no_completions: true,
    };

    run_install_in(dir.path(), &args).unwrap();
    run_uninstall_in(dir.path(), InstallScope::Local).unwrap();

    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.process"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    // Should fail (key removed) or be empty.
    assert!(
        !output.status.success() || output.stdout.is_empty(),
        "filter config should be removed after uninstall",
    );

    let output = Command::new("git")
        .args(["config", "--local", "diff.crab.command"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        !output.status.success() || output.stdout.is_empty(),
        "diff config should be removed after uninstall",
    );
}

#[test]
fn install_repairs_missing_diff_driver_without_force() {
    let dir = temp_git_repo();
    Command::new("git")
        .args([
            "config",
            "--local",
            "filter.crab.process",
            "custom filter-process",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let args = InstallArgs {
        scope: InstallScope::Local,
        force: false,
        skip_smudge: false,
        aliases: false,
        no_completions: true,
    };

    run_install_in(dir.path(), &args).unwrap();

    let filter_process = git_config_value(dir.path(), "--local", "filter.crab.process")
        .unwrap()
        .expect("filter process");
    assert_eq!(filter_process, "custom filter-process");

    let diff_command = git_config_value(dir.path(), "--local", "diff.crab.command")
        .unwrap()
        .expect("diff driver command");
    assert!(
        diff_command.contains("diff-driver"),
        "diff.crab.command should be repaired, got: {diff_command}",
    );
}

#[test]
fn install_skip_smudge_sets_cat() {
    let dir = temp_git_repo();
    let args = InstallArgs {
        scope: InstallScope::Local,
        force: true,
        skip_smudge: true,
        aliases: false,
        no_completions: true,
    };

    run_install_in(dir.path(), &args).unwrap();

    let output = Command::new("git")
        .args(["config", "--local", "filter.crab.smudge"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let val = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(val, "cat");
}

#[test]
fn mirror_hook_install_preserves_custom_input_consumers_for_manual_merge() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git/hooks/pre-push");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho before\n{}crab storage status\necho after\n",
            OBSOLETE_MIRROR_PRE_PUSH_BODY
        ),
    )
    .unwrap();

    let before = std::fs::read_to_string(&hook).unwrap();
    assert!(install_mirror_hooks(dir.path()).is_err());
    assert_eq!(std::fs::read_to_string(hook).unwrap(), before);
}

#[test]
fn mirror_hook_install_upgrades_exact_released_block_idempotently() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git/hooks/pre-push");
    std::fs::write(&hook, format!("#!/bin/sh\n{OBSOLETE_MIRROR_PRE_PUSH_BODY}")).unwrap();
    install_mirror_hooks(dir.path()).unwrap();
    install_mirror_hooks(dir.path()).unwrap();
    assert_eq!(std::fs::read_to_string(hook).unwrap(), MIRROR_PRE_PUSH_HOOK);
}

#[test]
fn mirror_hook_install_rejects_edited_block_without_overwriting_it() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git/hooks/pre-push");
    let content = "#!/bin/sh\n# Crab mirror: customized\ncrab push special\n";
    std::fs::write(&hook, content).unwrap();
    assert!(install_mirror_hooks(dir.path()).is_err());
    assert_eq!(std::fs::read_to_string(hook).unwrap(), content);
}

#[cfg(unix)]
#[test]
fn mirror_hook_passes_destination_and_propagates_guard_failure() {
    let dir = temp_git_repo();
    install_mirror_hooks(dir.path()).unwrap();
    let bin = dir.path().join("test-bin");
    std::fs::create_dir(&bin).unwrap();
    let crab = bin.join("crab");
    std::fs::write(&crab, "#!/bin/sh\n[ \"$#\" = 3 ] && [ \"$1\" = mirror-pre-push ] && [ \"$2\" = origin ] || exit 99\nexit 23\n").unwrap();
    make_executable(&crab).unwrap();
    for (url, expected_exit) in [
        ("crab://bucket/repo", 23),
        ("https://example.com/repo.git", 23),
    ] {
        let result = Command::new("/bin/sh")
            .arg(dir.path().join(".git/hooks/pre-push"))
            .args(["origin", url])
            .env("PATH", &bin)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert_eq!(result.code(), Some(expected_exit));
    }
}
