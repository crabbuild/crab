use super::*;

#[test]
fn cancelled_clone_stops_before_argument_or_repository_work() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        run_lfs_clone(LfsCloneOptions::default(), &cancel),
        Err(CrabError::Cancelled)
    ));
}

#[test]
fn clone_positionals_skip_known_git_clone_options() {
    let args = vec![
        "--branch".to_owned(),
        "main".to_owned(),
        "--depth=1".to_owned(),
        "-c".to_owned(),
        "protocol.file.allow=always".to_owned(),
        "https://example.com/repo.git".to_owned(),
        "dst".to_owned(),
    ];

    assert_eq!(
        clone_positionals(&args),
        vec!["https://example.com/repo.git", "dst"]
    );
}

#[test]
fn cloned_dir_uses_explicit_directory() {
    let args = vec![
        "https://example.com/repo.git".to_owned(),
        "custom".to_owned(),
    ];

    assert_eq!(
        cloned_dir_from_args(&args, Path::new("/tmp")).unwrap(),
        Path::new("/tmp/custom")
    );
}

#[test]
fn cloned_dir_derives_from_repository_url() {
    let args = vec!["git@example.com:org/repo.git".to_owned()];

    assert_eq!(
        cloned_dir_from_args(&args, Path::new("/tmp")).unwrap(),
        Path::new("/tmp/repo")
    );
}

#[test]
fn clone_fetch_only_detects_no_checkout_and_bare_modes() {
    assert!(clone_fetch_only(&["--no-checkout".to_owned()]));
    assert!(clone_fetch_only(&["-n".to_owned()]));
    assert!(clone_fetch_only(&["--bare".to_owned()]));
    assert!(clone_fetch_only(&["--mirror".to_owned()]));
    assert!(!clone_fetch_only(&[
        "https://example.com/repo.git".to_owned()
    ]));
}
