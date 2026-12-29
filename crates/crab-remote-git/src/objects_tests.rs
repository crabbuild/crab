use proptest::prelude::*;
use sha1::{Digest, Sha1};

use super::*;

fn object(kind: gix_object::Kind, data: &[u8]) -> GitObject {
    let mut hasher = Sha1::new();
    hasher.update(kind.as_bytes());
    hasher.update(b" ");
    hasher.update(data.len().to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(data);
    let digest: [u8; 20] = hasher.finalize().into();
    GitObject {
        oid: ObjectId::from(digest),
        kind,
        data: Bytes::copy_from_slice(data),
        chain: None,
    }
}

fn tree(entries: &[(&[u8], u32)]) -> GitObject {
    let mut bytes = Vec::new();
    for (index, (name, mode)) in entries.iter().enumerate() {
        bytes.extend_from_slice(format!("{mode:o} ").as_bytes());
        bytes.extend_from_slice(name);
        bytes.push(0);
        bytes.extend_from_slice(&[index as u8 + 1; 20]);
    }
    object(gix_object::Kind::Tree, &bytes)
}

#[test]
fn pointer_shaped_symlink_keeps_literal_content() {
    let bytes = b"version https://git-lfs.github.com/spec/v1\noid sha256:1111111111111111111111111111111111111111111111111111111111111111\nsize 1048576\n";
    let regular = parse_blob(object(gix_object::Kind::Blob, bytes), EntryMode::Regular).unwrap();
    assert_eq!(
        regular.metadata.classification,
        ContentClassification::LfsPointer
    );
    let symlink = parse_blob(object(gix_object::Kind::Blob, bytes), EntryMode::Symlink).unwrap();
    assert_eq!(
        (
            symlink.metadata.classification,
            symlink.metadata.logical_size,
            symlink.bytes.as_ref()
        ),
        (
            ContentClassification::OrdinaryGit,
            Some(bytes.len() as u64),
            bytes.as_slice()
        )
    );
}

#[test]
fn exact_modes_round_trip_and_map_to_kinds() {
    for (raw, mode, kind) in [
        (0o040000, EntryMode::Tree, EntryKind::Tree),
        (0o100644, EntryMode::Regular, EntryKind::Blob),
        (0o100755, EntryMode::Executable, EntryKind::Blob),
        (0o120000, EntryMode::Symlink, EntryKind::Symlink),
        (0o160000, EntryMode::Submodule, EntryKind::Submodule),
    ] {
        let parsed = EntryMode::try_from(raw).expect("supported mode");
        assert_eq!(parsed, mode);
        assert_eq!(parsed.raw(), raw);
        assert_eq!(parsed.kind(), kind);
    }
}

#[test]
fn broader_git_blob_modes_are_not_coerced() {
    assert!(matches!(
        EntryMode::try_from(0o100664),
        Err(Error::InvalidTreeMode { raw: 0o100664 })
    ));
}

#[test]
fn commit_parser_preserves_root_identity_message_and_signature_header() {
    let tree_oid = "1111111111111111111111111111111111111111";
    let mut bytes = format!(
        "tree {tree_oid}\nauthor Author <author@crab.invalid> 1 +0130\ncommitter Committer <committer@crab.invalid> 2 -0230\nencoding ISO-8859-1\ngpgsig signed\n continuation\n\nmessage"
    )
    .into_bytes();
    bytes.push(0xff);
    let commit = parse_commit(&object(gix_object::Kind::Commit, &bytes)).expect("parse commit");
    assert!(commit.parents.is_empty());
    assert_eq!(commit.author.offset_seconds, 90 * 60);
    assert_eq!(commit.committer.offset_seconds, -150 * 60);
    assert_eq!(commit.encoding.as_deref(), Some(b"ISO-8859-1".as_slice()));
    assert_eq!(commit.signature_headers.len(), 1);
    assert!(commit.message.ends_with(b"\xff"));
}

#[test]
fn malformed_commit_identity_preserves_parser_failure() {
    let bytes = b"tree 1111111111111111111111111111111111111111\nauthor malformed\ncommitter Committer <committer@crab.invalid> 2 +0000\n\nmessage";
    assert!(matches!(
        parse_commit(&object(gix_object::Kind::Commit, bytes)),
        Err(Error::CommitParse { .. })
    ));
}

#[test]
fn typed_parser_rejects_wrong_object_kind() {
    assert!(matches!(
        parse_commit(&object(gix_object::Kind::Blob, b"blob")),
        Err(Error::ObjectKind {
            expected: gix_object::Kind::Commit,
            actual: gix_object::Kind::Blob,
            ..
        })
    ));
}

#[test]
fn tree_parser_rejects_duplicate_unsorted_and_non_exact_modes() {
    for object in [
        tree(&[(b"same", 0o100644), (b"same", 0o100644)]),
        tree(&[(b"z", 0o100644), (b"a", 0o100644)]),
    ] {
        assert!(matches!(
            parse_tree(&object, &GitPath::root()),
            Err(Error::Corrupt {
                stage: CorruptionStage::Tree
            })
        ));
    }
    assert!(matches!(
        parse_tree(&tree(&[(b"mode", 0o100664)]), &GitPath::root()),
        Err(Error::InvalidTreeMode { raw: 0o100664 })
    ));
}

#[test]
fn tree_parser_preserves_non_utf8_names() {
    let entries = parse_tree(
        &tree(&[(b"a", 0o100644), (b"\xff", 0o100755)]),
        &GitPath::root(),
    )
    .expect("parse tree");
    assert_eq!(entries[1].path.as_bytes(), b"\xff");
    assert_eq!(entries[1].mode, EntryMode::Executable);
}

#[test]
fn exact_tree_lookup_uses_git_directory_order() {
    let entries = parse_tree_raw(&tree(&[
        (b"foo.c", 0o100644),
        (b"foo", 0o040000),
        (b"foo0", 0o100755),
    ]))
    .expect("parse tree");
    for (name, kind) in [
        (b"foo.c".as_slice(), EntryKind::Blob),
        (b"foo".as_slice(), EntryKind::Tree),
        (b"foo0".as_slice(), EntryKind::Blob),
    ] {
        let (entry, comparisons) =
            find_tree_entry(&entries, &GitPath::root(), name).expect("find entry");
        assert_eq!(entry.expect("matching entry").kind, kind);
        assert!(comparisons <= 6);
    }
    let (entry, comparisons) =
        find_tree_entry(&entries, &GitPath::root(), b"missing").expect("missing entry");
    assert!(entry.is_none());
    assert!(comparisons <= 6);

    let entries = parse_tree_raw(&tree(&[
        (b"README.md", 0o100644),
        (b"README.md.extra", 0o100644),
    ]))
    .expect("parse interposed names");
    let (entry, _) =
        find_tree_entry(&entries, &GitPath::root(), b"README.md").expect("find interposed file");
    assert_eq!(
        entry.expect("matching interposed file").path.as_bytes(),
        b"README.md"
    );
}

proptest! {
    #[test]
    fn only_exact_supported_modes_round_trip(raw in any::<u32>()) {
        let supported = [0o040000, 0o100644, 0o100755, 0o120000, 0o160000];
        match EntryMode::try_from(raw) {
            Ok(mode) => prop_assert!(supported.contains(&mode.raw())),
            Err(Error::InvalidTreeMode { raw: rejected }) => {
                prop_assert_eq!(rejected, raw);
                prop_assert!(!supported.contains(&raw));
            }
            Err(error) => prop_assert!(false, "unexpected error: {error}"),
        }
    }

    #[test]
    fn byte_path_order_matches_exact_bytes(
        left in proptest::collection::vec(1u8..=254, 1..32),
        right in proptest::collection::vec(1u8..=254, 1..32),
    ) {
        prop_assume!(!left.contains(&b'/') && !right.contains(&b'/'));
        let left_path = GitPath::new(Bytes::from(left.clone())).expect("left path");
        let right_path = GitPath::new(Bytes::from(right.clone())).expect("right path");
        prop_assert_eq!(left_path.cmp(&right_path), left.cmp(&right));
    }

    #[test]
    fn duplicate_tree_names_are_always_rejected(name in proptest::collection::vec(1u8..=254, 1..32)) {
        prop_assume!(!name.contains(&0) && !name.contains(&b'/'));
        let object = tree(&[(&name, 0o100644), (&name, 0o100755)]);
        let rejected = matches!(
            parse_tree(&object, &GitPath::root()),
            Err(Error::Corrupt { stage: CorruptionStage::Tree })
        );
        prop_assert!(rejected);
    }
}
