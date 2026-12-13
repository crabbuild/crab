use super::*;

#[test]
fn pid_file_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let crab_dir = dir.path().join(".crab");

    write_pid_file(&crab_dir).unwrap();

    let pid = read_pid_file(&crab_dir).unwrap();
    assert_eq!(pid, std::process::id());

    remove_pid_file(&crab_dir);
    assert!(read_pid_file(&crab_dir).is_none());
}

#[test]
fn pid_file_path_is_correct() {
    let p = pid_file_path(Path::new("/tmp/.crab"));
    assert_eq!(p, PathBuf::from("/tmp/.crab/mount.pid"));
}

#[test]
fn remove_pid_file_nonexistent_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    // Should not panic or error.
    remove_pid_file(dir.path());
}

#[test]
fn mount_options_set_access_mode() {
    assert!(mount_options(true).contains(&MountOption::RO));
    assert!(mount_options(false).contains(&MountOption::RW));
}

#[cfg(target_os = "macos")]
#[test]
fn mount_config_uses_owner_acl_on_macos() {
    assert_eq!(mount_config(true).acl, SessionACL::Owner);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn mount_config_allows_auto_unmount_off_macos() {
    assert_eq!(mount_config(true).acl, SessionACL::All);
}

#[cfg(target_os = "macos")]
#[test]
fn mount_options_skip_auto_unmount_on_macos() {
    assert!(!mount_options(true).contains(&MountOption::AutoUnmount));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn mount_options_use_auto_unmount_off_macos() {
    assert!(mount_options(true).contains(&MountOption::AutoUnmount));
}
