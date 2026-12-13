use super::*;

#[test]
fn encoded_branch_slash_is_decoded_once() {
    let address = object_address("feature%2Fdata/a%2Fb").unwrap();
    assert_eq!(address.reference, "refs/heads/feature/data");
    assert_eq!(address.path.as_bytes(), b"a%2Fb");
}

#[test]
fn ancestry_and_lossy_paths_are_rejected() {
    for key in ["main/a//b", "main/a/../b", "main/.git/config", "main/"] {
        assert!(object_address(key).is_err(), "{key}");
    }
    for key in ["main~/a", "main^/a", "main@{1}/a"] {
        assert!(object_address(key).is_err(), "{key}");
    }
}

#[test]
fn directory_markers_preserve_the_validated_object_address() {
    let address = directory_marker_address("main/path/to/table/")
        .unwrap()
        .unwrap();
    assert_eq!(address.reference, "refs/heads/main");
    assert_eq!(address.path.as_bytes(), b"path/to/table");
}

#[test]
fn invalid_directory_markers_are_rejected() {
    for key in ["main/", "main/path//"] {
        assert!(directory_marker_address(key).is_err(), "{key}");
    }
}

#[test]
fn ordinary_keys_are_not_directory_markers() {
    assert_eq!(directory_marker_address("main/path").unwrap(), None);
}

#[test]
fn listing_rejects_paths_outside_the_object_namespace() {
    for prefix in ["main/a//", "main/../", "main/.git/", "main/a\0"] {
        assert!(listing_reference(prefix).is_err(), "{prefix:?}");
    }
    assert!(listing_reference("main/prefix/").is_ok());
    assert!(listing_reference("main/prefix/part").is_ok());
}

#[test]
fn legacy_tree_paths_are_only_listed_when_they_are_readable_keys() {
    for path in [
        b"prefix/.git/config".as_slice(),
        b"prefix/../escape".as_slice(),
        b"prefix/a//b".as_slice(),
        b"prefix/\xff".as_slice(),
    ] {
        assert!(!listable_path(path), "{path:?}");
    }
    for path in [b"prefix/file".as_slice(), b"prefix/directory/".as_slice()] {
        assert!(listable_path(path), "{path:?}");
    }
}
