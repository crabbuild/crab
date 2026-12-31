use super::*;

fn options() -> LfsPruneOptions {
    LfsPruneOptions {
        verify_remote: false,
        no_verify_remote: false,
        verify_unreachable: false,
        no_verify_unreachable: false,
        when_unverified: None,
        recent: false,
        dry_run: false,
        force: false,
        verbose: false,
    }
}

#[test]
fn resolve_prune_options_maps_when_unverified() {
    let mut options = options();
    options.when_unverified = Some("halt".to_owned());

    let resolved = resolve_prune_options(options).unwrap();

    assert_eq!(
        resolved.when_unverified,
        crate::lfs::prune::WhenUnverified::Halt
    );
}

#[test]
fn resolve_prune_options_rejects_invalid_when_unverified() {
    let mut options = options();
    options.when_unverified = Some("stop".to_owned());

    let err = resolve_prune_options(options).unwrap_err();

    assert!(err.to_string().contains("--when-unverified"));
}

#[test]
fn resolve_prune_options_defaults_unverified_to_halt_when_verifying_remote() {
    let mut options = options();
    options.verify_remote = true;

    let resolved = resolve_prune_options(options).unwrap();

    assert!(resolved.verify_unreachable);
    assert_eq!(
        resolved.when_unverified,
        crate::lfs::prune::WhenUnverified::Halt
    );
}

#[test]
fn resolve_prune_options_rejects_unreachable_verification_bypass() {
    let mut options = options();
    options.verify_remote = true;
    options.no_verify_unreachable = true;

    let err = resolve_prune_options(options).unwrap_err();

    assert!(err.to_string().contains("--no-verify-unreachable"));
}

#[test]
fn resolve_prune_options_rejects_continue_with_remote_verification() {
    let mut options = options();
    options.verify_remote = true;
    options.when_unverified = Some("continue".to_owned());

    let err = resolve_prune_options(options).unwrap_err();

    assert!(err.to_string().contains("fail-closed"));
}

#[test]
fn resolve_prune_options_defaults_unverified_to_continue_without_remote_verification() {
    let resolved = resolve_prune_options(options()).unwrap();

    assert_eq!(
        resolved.when_unverified,
        crate::lfs::prune::WhenUnverified::Continue
    );
}

#[test]
fn resolve_prune_options_no_verify_remote_disables_verification() {
    let mut options = options();
    options.verify_remote = true;
    options.no_verify_remote = true;

    let resolved = resolve_prune_options(options).unwrap();

    assert!(!resolved.verify_remote);
}
