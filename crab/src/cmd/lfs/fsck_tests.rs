use super::*;

#[test]
fn object_verification_requires_the_exact_sha256_hex_digest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("object");
    std::fs::write(&path, b"abc").unwrap();
    for (oid, valid) in [
        (
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            true,
        ),
        (
            "0000000000000000000000000000000000000000000000000000000000000000",
            false,
        ),
    ] {
        assert_eq!(verify_object_file(&path, oid).unwrap(), valid);
    }
}

#[test]
fn parse_ls_tree_output_extracts_blob_entries() {
    let output = b"100644 blob abcdef\tfile.bin\n040000 tree 123456\tdir\n";

    let entries = parse_ls_tree_output(output);

    assert_eq!(entries, vec![("abcdef".to_owned(), "file.bin".to_owned())]);
}

#[test]
fn parse_rev_list_objects_output_keeps_paths_with_spaces() {
    let output =
        b"1111111111111111111111111111111111111111\n2222222222222222222222222222222222222222 path with spaces.bin\n";

    let entries = parse_rev_list_objects_output(output);

    assert_eq!(
        entries,
        vec![(
            "2222222222222222222222222222222222222222".to_owned(),
            "path with spaces.bin".to_owned()
        )]
    );
}

#[test]
fn ls_tree_range_rejects_open_ended_ranges() {
    let err = ls_tree_range("main..").unwrap_err();

    assert!(err.to_string().contains("expected A..B revision range"));
}

#[test]
fn ls_tree_revision_rejects_three_dot_ranges() {
    let err = ls_tree_revision("main...feature").unwrap_err();

    assert!(err.to_string().contains("only A..B ranges are supported"));
}

#[test]
fn lfs_object_path_uses_git_lfs_fanout() {
    let oid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    let path = lfs_object_path(Path::new(".git/lfs/objects"), oid);

    assert_eq!(
        path,
        PathBuf::from(
            ".git/lfs/objects/ab/cd/abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        )
    );
}

#[test]
fn bad_object_path_uses_git_lfs_bad_dir() {
    let oid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    let path = bad_object_path(Path::new(".git/lfs/objects"), oid);

    assert_eq!(
        path,
        PathBuf::from(
            ".git/lfs/bad/abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        )
    );
}

#[test]
fn unique_bad_object_path_adds_suffix_when_needed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oid");
    std::fs::write(&path, b"existing").unwrap();

    let unique = unique_bad_object_path(&path);

    assert_eq!(unique, dir.path().join("oid.1"));
}
