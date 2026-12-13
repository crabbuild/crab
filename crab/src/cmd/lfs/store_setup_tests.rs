use super::*;

#[tokio::test]
async fn cancelled_setup_stops_before_repository_or_remote_access() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("not-a-repository");
    let cancel = CancellationToken::new();
    cancel.cancel();
    for remote in [None, Some("origin"), Some("crab://bucket/repository")] {
        assert!(matches!(
            resolve_lfs_remote_context("push", remote, &missing, &cancel).await,
            Err(CrabError::Cancelled)
        ));
    }
}

#[test]
fn cancelled_lookup_is_not_a_missing_remote_or_changed_push_url() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    for push in [false, true] {
        assert!(matches!(
            git_remote_url_output(dir.path(), "origin", push, &cancel),
            Err(CrabError::Cancelled)
        ));
    }
    assert!(matches!(
        validate_git_push_url("origin", "crab://bucket/repository", &cancel),
        Err(CrabError::Cancelled)
    ));
}

#[test]
fn read_git_remote_url_from_reads_named_remote() {
    let dir = tempfile::tempdir().unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    std::process::Command::new("git")
        .args(["remote", "add", "archive", "crab://bucket/repo"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let url = read_git_remote_url_from("archive", dir.path(), &CancellationToken::new()).unwrap();

    assert_eq!(url, "crab://bucket/repo");
}

#[test]
fn standalone_remote_url_is_used_without_git_remote_lookup() {
    let dir = tempfile::tempdir().unwrap();

    let url = resolve_lfs_remote_url(
        Some("crab://bucket/repo"),
        dir.path(),
        &CancellationToken::new(),
    )
    .unwrap();

    assert_eq!(url, "crab://bucket/repo");
}

#[test]
fn read_git_remote_url_from_rejects_missing_remote() {
    let dir = tempfile::tempdir().unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    let result = read_git_remote_url_from("missing", dir.path(), &CancellationToken::new());

    assert!(result.is_err());
}

#[test]
fn lfs_pull_operations_are_replica_read_eligible() {
    for operation in [
        "pull",
        "fetch",
        "smudge",
        "download",
        "checkout",
        "prune",
        "migrate-export",
    ] {
        assert!(
            is_lfs_read_operation(operation),
            "{operation} should use replica-aware LFS reads"
        );
    }
}

#[test]
fn lfs_write_and_lock_operations_stay_primary() {
    for operation in [
        "lfs", "clean", "push", "pre-push", "lock", "unlock", "locks",
    ] {
        assert!(
            !is_lfs_read_operation(operation),
            "{operation} must use the primary LFS write path"
        );
    }
}
