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

fn get_config(root: &Path, flag: &str, key: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["config", flag, key])
        .current_dir(root)
        .output()
        .unwrap();
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        None
    }
}

fn local_options(skip_smudge: bool) -> LfsInstallOptions {
    LfsInstallOptions {
        local: true,
        skip_smudge,
        ..LfsInstallOptions::default()
    }
}

#[test]
fn configured_filters_launch_the_exact_executable_through_git() {
    let dir = temp_git_repo();
    let executable = dir.path().join("filter with 'quotes'.sh");
    fs::write(&executable, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for (skip, expected) in [
        (false, "lfs\nfilter-process\n"),
        (true, "lfs\nfilter-process\n--skip\n"),
    ] {
        let values = lfs_filter_config(executable.to_str().unwrap(), skip);
        let (_, command) = values
            .iter()
            .find(|(key, _)| *key == "filter.lfs.process")
            .unwrap();
        // Git uses its POSIX shell for filter commands, including on Windows.
        // A shell alias exercises that same parser without faking argv splitting.
        let alias = format!("alias.crab-filter-proof=!{command}");
        let output = Command::new("git")
            .args(["-c", &alias, "crab-filter-proof"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            (output.status.success(), output.stdout),
            (true, expected.as_bytes().to_vec()),
            "{}",
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn install_sets_lfs_transfer_agent_config() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let agent = get_config(dir.path(), "--local", "lfs.standalonetransferagent");
    assert_eq!(agent.as_deref(), Some("crab"));

    let path = get_config(dir.path(), "--local", "lfs.customtransfer.crab.path");
    assert!(path.is_some(), "transfer agent path should be set");

    let args = get_config(dir.path(), "--local", "lfs.customtransfer.crab.args");
    assert_eq!(args.as_deref(), Some("lfs-transfer-agent"));

    let concurrent = get_config(dir.path(), "--local", "lfs.customtransfer.crab.concurrent");
    assert_eq!(concurrent.as_deref(), Some("true"));

    let direction = get_config(dir.path(), "--local", "lfs.customtransfer.crab.direction");
    assert_eq!(direction.as_deref(), Some("both"));
}

#[test]
fn install_sets_lfs_filter_config() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let clean = get_config(dir.path(), "--local", "filter.lfs.clean");
    assert!(
        clean
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs clean -- %f")),
        "clean filter should invoke crab lfs clean, got: {clean:?}"
    );

    let smudge = get_config(dir.path(), "--local", "filter.lfs.smudge");
    assert!(
        smudge
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs smudge -- %f")),
        "smudge filter should invoke crab lfs smudge, got: {smudge:?}"
    );

    let process = get_config(dir.path(), "--local", "filter.lfs.process");
    assert!(
        process
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs filter-process")),
        "process filter should invoke crab lfs filter-process, got: {process:?}"
    );

    let required = get_config(dir.path(), "--local", "filter.lfs.required");
    assert_eq!(required.as_deref(), Some("true"));
}

#[test]
fn install_creates_pre_push_hook() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    assert!(hook.exists(), "pre-push hook should be created");

    let content = fs::read_to_string(&hook).unwrap();
    assert!(content.contains("crab lfs pre-push"));
}

#[test]
fn install_uses_configured_hooks_path() {
    let dir = temp_git_repo();
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".custom-hooks"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    assert!(dir.path().join(".custom-hooks/pre-push").exists());
    assert!(!dir.path().join(".git/hooks/pre-push").exists());
}

#[test]
fn install_is_idempotent() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();
    // Second install should succeed without error.
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let agent = get_config(dir.path(), "--local", "lfs.standalonetransferagent");
    assert_eq!(agent.as_deref(), Some("crab"));
}

#[test]
fn install_skip_smudge_sets_filter() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(true)).unwrap();

    let smudge = get_config(dir.path(), "--local", "filter.lfs.smudge");
    assert!(smudge.is_some(), "smudge filter should be set");
    let val = smudge.unwrap();
    assert!(
        val.ends_with(" lfs smudge --skip -- %f"),
        "smudge should contain --skip, got: {val}"
    );

    let process = get_config(dir.path(), "--local", "filter.lfs.process");
    assert!(
        process
            .as_deref()
            .is_some_and(|v| v.ends_with(" lfs filter-process --skip")),
        "process should contain --skip, got: {process:?}"
    );
}

#[test]
fn uninstall_local_removes_local_config_and_crab_hook() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(true)).unwrap();
    run_lfs_uninstall_in(
        dir.path(),
        LfsUninstallOptions {
            local: true,
            ..LfsUninstallOptions::default()
        },
    )
    .unwrap();

    let agent = get_config(dir.path(), "--local", "lfs.standalonetransferagent");
    assert!(
        agent.is_none(),
        "transfer agent config should be removed after uninstall"
    );

    let path = get_config(dir.path(), "--local", "lfs.customtransfer.crab.path");
    assert!(
        path.is_none(),
        "transfer agent path should be removed after uninstall"
    );

    let args = get_config(dir.path(), "--local", "lfs.customtransfer.crab.args");
    assert!(
        args.is_none(),
        "transfer agent args should be removed after uninstall"
    );

    let smudge = get_config(dir.path(), "--local", "filter.lfs.smudge");
    assert!(
        smudge.is_none(),
        "smudge filter should be removed after uninstall"
    );

    let clean = get_config(dir.path(), "--local", "filter.lfs.clean");
    assert!(
        clean.is_none(),
        "clean filter should be removed after uninstall"
    );

    let process = get_config(dir.path(), "--local", "filter.lfs.process");
    assert!(
        process.is_none(),
        "process filter should be removed after uninstall"
    );

    let required = get_config(dir.path(), "--local", "filter.lfs.required");
    assert!(
        required.is_none(),
        "required filter flag should be removed after uninstall"
    );

    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    assert!(
        !hook.exists(),
        "crab-managed pre-push hook should be removed"
    );
}

#[test]
fn install_default_uses_local_config_scope() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), LfsInstallOptions::default()).unwrap();

    let agent = get_config(dir.path(), "--local", "lfs.standalonetransferagent");
    assert_eq!(agent.as_deref(), Some("crab"));
}

#[test]
fn uninstall_skip_repo_keeps_crab_hook() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    run_lfs_uninstall_in(
        dir.path(),
        LfsUninstallOptions {
            local: true,
            skip_repo: true,
            ..LfsUninstallOptions::default()
        },
    )
    .unwrap();

    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    assert!(
        hook.exists(),
        "skip-repo should leave pre-push hook in place"
    );
}

#[test]
fn uninstall_keeps_custom_pre_push_hook() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::write(&hook, "#!/bin/sh\necho custom\n").unwrap();

    run_lfs_uninstall_in(
        dir.path(),
        LfsUninstallOptions {
            local: true,
            ..LfsUninstallOptions::default()
        },
    )
    .unwrap();

    let content = fs::read_to_string(&hook).unwrap();
    assert_eq!(content, "#!/bin/sh\necho custom\n");
}

#[test]
fn pre_push_hook_is_executable() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let hook = dir.path().join(".git").join("hooks").join("pre-push");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::metadata(&hook).unwrap().permissions();
        assert!(
            perms.mode() & 0o111 != 0,
            "pre-push hook should be executable"
        );
    }
}

#[cfg(unix)]
#[test]
fn idempotent_install_repairs_pre_push_hook_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)).unwrap();

    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let perms = fs::metadata(&hook).unwrap().permissions();
    assert_ne!(perms.mode() & 0o111, 0);
}

#[test]
fn install_skip_repo_leaves_hook_absent() {
    let dir = temp_git_repo();
    run_lfs_install_in(
        dir.path(),
        LfsInstallOptions {
            skip_repo: true,
            ..local_options(false)
        },
    )
    .unwrap();

    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    assert!(!hook.exists(), "pre-push hook should not be created");
}

#[test]
fn install_force_overwrites_existing_hook() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::write(&hook, "#!/bin/sh\necho custom\n").unwrap();

    run_lfs_install_in(
        dir.path(),
        LfsInstallOptions {
            force: true,
            ..local_options(false)
        },
    )
    .unwrap();

    let content = fs::read_to_string(&hook).unwrap();
    assert!(content.contains("crab lfs pre-push"));
}

#[test]
fn install_upgrades_legacy_hook_to_fail_closed() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::write(&hook, LEGACY_PRE_PUSH_HOOK).unwrap();

    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let content = fs::read_to_string(&hook).unwrap();
    assert!(content.contains("exit 2"));
    assert!(content.contains("|| exit $?"));
}

#[test]
fn install_upgrades_legacy_hook_composed_with_mirror() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    let mirror_body = crate::cmd::install::MIRROR_PRE_PUSH_HOOK
        .strip_prefix("#!/bin/sh\n")
        .unwrap();
    let legacy_composed = format!("{LEGACY_PRE_PUSH_HOOK}\n{mirror_body}");
    fs::write(&hook, legacy_composed).unwrap();

    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let content = fs::read_to_string(&hook).unwrap();
    assert_eq!(content, crate::cmd::install::MIRROR_PRE_PUSH_HOOK);
}

#[test]
fn install_rejects_unmanaged_pre_push_hook() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    let custom = "#!/bin/sh\necho custom\n";
    fs::write(&hook, custom).unwrap();

    let result = run_lfs_install_in(dir.path(), local_options(false));

    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&hook).unwrap(), custom);
}

#[test]
fn install_preserves_mirror_publication_owner() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    let mirror = crate::cmd::install::MIRROR_PRE_PUSH_HOOK;
    fs::write(&hook, mirror).unwrap();

    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let content = fs::read_to_string(&hook).unwrap();
    assert_eq!(content, mirror);
}

#[test]
fn mirror_install_after_lfs_uses_the_same_batch_owner() {
    let dir = temp_git_repo();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();
    crate::cmd::install::install_mirror_hooks(dir.path()).unwrap();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();
    crate::cmd::install::install_mirror_hooks(dir.path()).unwrap();
    let content = fs::read_to_string(dir.path().join(".git/hooks/pre-push")).unwrap();
    assert_eq!(content, crate::cmd::install::MIRROR_PRE_PUSH_HOOK);
}

#[cfg(unix)]
#[test]
fn composed_hook_invokes_one_batch_owner_and_propagates_failure() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::write(&hook, crate::cmd::install::MIRROR_PRE_PUSH_HOOK).unwrap();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    let bin_dir = tempfile::tempdir().unwrap();
    let crab = bin_dir.path().join("crab");
    fs::write(
        &crab,
        "#!/bin/sh\n[ \"$#\" = 1 ] && [ \"$1\" = mirror-pre-push ] || exit 99\nexit 23\n",
    )
    .unwrap();

    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&crab, fs::Permissions::from_mode(0o755)).unwrap();
    let status = Command::new(&hook)
        .env("PATH", bin_dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(23));
}

#[test]
fn uninstall_preserves_composed_mirror_hook() {
    let dir = temp_git_repo();
    let hook = dir.path().join(".git").join("hooks").join("pre-push");
    fs::write(&hook, crate::cmd::install::MIRROR_PRE_PUSH_HOOK).unwrap();
    run_lfs_install_in(dir.path(), local_options(false)).unwrap();

    run_lfs_uninstall_in(
        dir.path(),
        LfsUninstallOptions {
            local: true,
            ..LfsUninstallOptions::default()
        },
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(&hook).unwrap(),
        crate::cmd::install::MIRROR_PRE_PUSH_HOOK,
    );
}
