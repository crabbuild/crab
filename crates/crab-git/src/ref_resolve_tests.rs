use super::*;

#[test]
fn passthrough_hex_sha() {
    let sha = "a".repeat(40);
    let opened = open_ref_store(&std::env::temp_dir());
    let out = resolve_one(&opened, &sha).expect("passthrough");
    assert_eq!(out, sha);
}

#[test]
fn mixed_case_hex_is_normalized() {
    let sha = "AbCdEf".repeat(6) + "abcd";
    let opened = open_ref_store(&std::env::temp_dir());
    let out = resolve_one(&opened, &sha).expect("passthrough");
    assert_eq!(out, sha.to_ascii_lowercase());
}

#[test]
fn resolve_ref_at_follows_head_symbolic_ref() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    let refs_dir = git_dir.join("refs").join("heads");
    std::fs::create_dir_all(&refs_dir).expect("refs");
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("head");
    std::fs::write(
        refs_dir.join("main"),
        b"1111111111111111111111111111111111111111\n",
    )
    .expect("main");

    let resolved = resolve_ref_at(&git_dir, "HEAD").expect("head");
    assert_eq!(resolved, "1111111111111111111111111111111111111111");
}

#[test]
fn resolve_head_symref_at_returns_target_for_attached_head() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs").join("heads")).expect("refs");
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("head");

    let resolved = resolve_head_symref_at(&git_dir).expect("head");
    assert_eq!(resolved.as_deref(), Some("refs/heads/main"));
}

#[test]
fn resolve_head_symref_at_returns_none_for_detached_head() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(&git_dir).expect("git");
    std::fs::write(
        git_dir.join("HEAD"),
        b"1111111111111111111111111111111111111111\n",
    )
    .expect("head");

    let resolved = resolve_head_symref_at(&git_dir).expect("head");
    assert_eq!(resolved, None);
}

#[test]
fn missing_ref_is_structured() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs").join("heads")).expect("refs");
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("head");

    let err = resolve_ref_at(&git_dir, "refs/heads/missing").unwrap_err();
    assert!(matches!(err, RefResolveError::NotFound { name } if name == "refs/heads/missing"));
}
