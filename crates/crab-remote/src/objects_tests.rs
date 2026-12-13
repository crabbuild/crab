use super::*;

#[test]
fn tree_edits_reject_overlapping_paths_in_either_order() {
    for paths in [["a", "a/b"], ["a/b", "a"], ["a/b", "a/b"]] {
        let mut edits = TreeEdits::default();
        let first = crab_remote_git::GitPath::new(paths[0].as_bytes().to_vec()).unwrap();
        let second = crab_remote_git::GitPath::new(paths[1].as_bytes().to_vec()).unwrap();
        edits.insert(&first, None).unwrap();
        assert!(matches!(edits.insert(&second, None), Err(Error::Edit(_))));
    }
}

#[test]
fn tree_edits_share_ancestors_without_merging_distinct_byte_names() {
    let mut edits = TreeEdits::default();
    for path in [b"a/b".as_slice(), b"a/c", b"a/\xff", b"ab/c"] {
        let path = crab_remote_git::GitPath::new(path.to_vec()).unwrap();
        edits.insert(&path, None).unwrap();
    }
    assert!(matches!(
        edits.insert(&crab_remote_git::GitPath::root(), None),
        Err(Error::Edit(_))
    ));
}

#[tokio::test]
async fn tree_edits_rebuild_shared_ancestors_once_and_preserve_exact_names() {
    struct Source {
        trees: std::collections::BTreeMap<ObjectId, Vec<tree::Entry>>,
        reads: Vec<ObjectId>,
    }
    impl TreeSource for Source {
        fn read(
            &mut self,
            oid: ObjectId,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Vec<tree::Entry>, Error>> + Send + '_>>
        {
            self.reads.push(oid);
            let result = self
                .trees
                .get(&oid)
                .cloned()
                .ok_or(Error::Edit("test tree missing"));
            Box::pin(async move { result })
        }
    }
    fn entry(name: &[u8], kind: tree::EntryKind, oid: ObjectId) -> tree::Entry {
        tree::Entry {
            mode: kind.into(),
            filename: name.to_vec().into(),
            oid,
        }
    }
    let old_b = ObjectId::from([1; 20]);
    let old_remove = ObjectId::from([2; 20]);
    let stable = ObjectId::from([3; 20]);
    let mut base_objects = Vec::new();
    let a = encode_tree(
        vec![
            entry(b"b", tree::EntryKind::Blob, old_b),
            entry(b"remove", tree::EntryKind::Blob, old_remove),
        ],
        &mut base_objects,
    )
    .unwrap();
    let root = encode_tree(
        vec![
            entry(b"a", tree::EntryKind::Tree, a),
            entry(b"stable", tree::EntryKind::BlobExecutable, stable),
        ],
        &mut base_objects,
    )
    .unwrap();
    let trees = base_objects
        .into_iter()
        .map(|(_, bytes)| {
            let oid = object_id(Kind::Tree, &bytes).unwrap();
            let entries = gix_object::TreeRef::from_bytes(&bytes, gix_hash::Kind::Sha1)
                .unwrap()
                .into_owned()
                .entries;
            (oid, entries)
        })
        .collect();
    let mut source = Source {
        trees,
        reads: Vec::new(),
    };
    let new_b = ObjectId::from([4; 20]);
    let new_c = ObjectId::from([5; 20]);
    let new_sibling = ObjectId::from([6; 20]);
    let mut edits = TreeEdits::default();
    for (path, replacement) in [
        (
            b"a/b".as_slice(),
            Some((tree::EntryKind::Blob.into(), new_b)),
        ),
        (b"a/c", Some((tree::EntryKind::Blob.into(), new_c))),
        (b"a/remove", None),
        (b"ab/c", Some((tree::EntryKind::Blob.into(), new_sibling))),
    ] {
        edits
            .insert(
                &crab_remote_git::GitPath::new(path.to_vec()).unwrap(),
                replacement,
            )
            .unwrap();
    }
    let mut objects = Vec::new();
    let new_root = edits
        .apply_from(&mut source, root, &mut objects)
        .await
        .unwrap();
    assert_eq!(source.reads, vec![root, a]);
    let encoded: std::collections::BTreeMap<_, _> = objects
        .iter()
        .map(|(_, bytes)| (object_id(Kind::Tree, bytes).unwrap(), bytes))
        .collect();
    let root_tree =
        gix_object::TreeRef::from_bytes(encoded[&new_root], gix_hash::Kind::Sha1).unwrap();
    let root_entries = root_tree.entries;
    assert_eq!(
        root_entries
            .iter()
            .map(|entry| (entry.filename.as_ref(), entry.mode.kind()))
            .collect::<Vec<_>>(),
        vec![
            (b"a".as_slice(), tree::EntryKind::Tree),
            (b"ab".as_slice(), tree::EntryKind::Tree),
            (b"stable".as_slice(), tree::EntryKind::BlobExecutable),
        ]
    );
    let a_oid = root_entries[0].oid.to_owned();
    let a_tree = gix_object::TreeRef::from_bytes(encoded[&a_oid], gix_hash::Kind::Sha1).unwrap();
    assert_eq!(
        a_tree
            .entries
            .into_iter()
            .map(|entry| (entry.filename.to_vec(), entry.oid.to_owned()))
            .collect::<Vec<_>>(),
        vec![(b"b".to_vec(), new_b), (b"c".to_vec(), new_c)]
    );
}

#[test]
fn commit_preserves_independent_signatures_parent_order_and_message() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tree = ObjectId::from([1; 20]);
    let parents = [ObjectId::from([2; 20]), ObjectId::from([3; 20])];
    let author = Signature {
        name: "Zoë",
        email: "author@example.test",
        seconds: 1_234_567_890,
        offset_minutes: -210,
    };
    let committer = Signature {
        name: "Committer",
        email: "committer@example.test",
        seconds: 1_234_567_999,
        offset_minutes: 345,
    };
    let message = b"subject\n\nbody without trailing newline";
    let bytes = encode_commit(tree, &parents, author, committer, message).unwrap();
    let decoded = gix_object::CommitRef::from_bytes(&bytes, gix_hash::Kind::Sha1).unwrap();
    let decoded_author = decoded.author().unwrap();
    let decoded_committer = decoded.committer().unwrap();
    assert_eq!(
        (
            decoded.tree(),
            decoded.parents().collect::<Vec<_>>(),
            decoded.message.as_ref()
        ),
        (tree, parents.to_vec(), message.as_slice())
    );
    for (actual, expected) in [(decoded_author, author), (decoded_committer, committer)] {
        let time = actual.time().unwrap();
        assert_eq!(
            (
                actual.name.as_ref(),
                actual.email.as_ref(),
                time.seconds,
                time.offset
            ),
            (
                expected.name.as_bytes(),
                expected.email.as_bytes(),
                expected.seconds,
                i32::from(expected.offset_minutes) * 60
            )
        );
    }
    let mut child = Command::new("git")
        .args(["hash-object", "-t", "commit", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        object_id(Kind::Commit, &bytes).unwrap().to_string()
    );
}

#[test]
fn commit_rejects_identity_header_injection_and_unrepresentable_offsets() {
    let identity = Signature {
        name: "Name",
        email: "email@example.test",
        seconds: 0,
        offset_minutes: 0,
    };
    for invalid in [
        Signature {
            name: "Name\nparent injected",
            ..identity
        },
        Signature {
            email: "email> injected",
            ..identity
        },
        Signature {
            name: "Name\0",
            ..identity
        },
        Signature {
            email: "email\r",
            ..identity
        },
        Signature {
            offset_minutes: i16::MIN,
            ..identity
        },
    ] {
        for (author, committer) in [(invalid, identity), (identity, invalid)] {
            assert!(matches!(
                encode_commit(ObjectId::from([1; 20]), &[], author, committer, b"message"),
                Err(Error::Identity(_))
            ));
        }
    }
}
