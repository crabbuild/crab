use super::*;
use crate::incoming_pack::GeneratedObject;
use std::collections::HashMap;

#[derive(Default)]
struct Objects(HashMap<ObjectId, (Kind, Vec<u8>)>);

impl Objects {
    fn add(&mut self, kind: Kind, data: Vec<u8>) -> ObjectId {
        let oid = GeneratedObject::new(kind, data.clone()).unwrap().oid();
        self.0.insert(oid, (kind, data));
        oid
    }

    fn tree(&mut self, entries: &[(&[u8], u32, ObjectId)]) -> ObjectId {
        let mut bytes = Vec::new();
        for (name, mode, oid) in entries {
            bytes.extend_from_slice(format!("{mode:o} ").as_bytes());
            bytes.extend_from_slice(name);
            bytes.push(0);
            bytes.extend_from_slice(oid.as_bytes());
        }
        self.add(Kind::Tree, bytes)
    }

    fn commit(&mut self, tree: ObjectId, parent: Option<ObjectId>) -> ObjectId {
        let parent = parent
            .map(|oid| format!("parent {oid}\n"))
            .unwrap_or_default();
        self.add(Kind::Commit, format!("tree {tree}\n{parent}author Crab <test@example.invalid> 1700000000 +0000\ncommitter Crab <test@example.invalid> 1700000000 +0000\n\nfixture\n").into_bytes())
    }

    fn managed(
        &self,
        roots: &[ObjectId],
        candidates: &[ObjectId],
    ) -> Result<BTreeSet<ObjectId>, IntentError> {
        managed_blobs(
            roots,
            &candidates.iter().copied().collect(),
            limits(),
            &mut |oid| {
                Ok(self.0.get(oid).map(|(kind, data)| BaseObject {
                    kind: *kind,
                    data: data.clone(),
                }))
            },
            &mut |_, _| Ok(false),
            || false,
        )
    }
}

fn limits() -> GraphLimits {
    GraphLimits {
        max_ref_updates: 32,
        max_graph_steps: 1000,
        max_object_bytes: 1 << 20,
        max_read_bytes: 1 << 24,
    }
}

#[test]
fn historical_managed_occurrence_cannot_be_masked_by_unattributed_tip() {
    let mut objects = Objects::default();
    let blob = objects.add(Kind::Blob, b"candidate".to_vec());
    let attrs = objects.add(Kind::Blob, b"*.txt filter=crab\n".to_vec());
    let old_tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"file.txt", 0o100644, blob),
    ]);
    let old = objects.commit(old_tree, None);
    let tree = objects.tree(&[(b"report", 0o100644, blob)]);
    let tip = objects.commit(tree, Some(old));
    assert_eq!(
        objects.managed(&[tip], &[blob]).unwrap(),
        BTreeSet::from([blob])
    );
}

#[test]
fn committed_macro_and_nested_override_match_git_filter_precedence() {
    let mut objects = Objects::default();
    let literal = objects.add(Kind::Blob, b"literal".to_vec());
    let native = objects.add(Kind::Blob, b"managed".to_vec());
    let attrs = objects.add(
        Kind::Blob,
        b"[attr]native filter=crab\n*.dat native\n".to_vec(),
    );
    let nested_attrs = objects.add(
        Kind::Blob,
        b"*.dat -filter\nmanaged.dat filter=crab\n".to_vec(),
    );
    let nested = objects.tree(&[
        (b".gitattributes", 0o100644, nested_attrs),
        (b"literal.dat", 0o100644, literal),
        (b"managed.dat", 0o100644, native),
    ]);
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"nested", 0o040000, nested),
    ]);
    let tip = objects.commit(tree, None);
    assert_eq!(
        objects.managed(&[tip], &[literal, native]).unwrap(),
        BTreeSet::from([native])
    );
}

#[test]
fn shared_subtree_is_rechecked_under_each_attributes_context() {
    let mut objects = Objects::default();
    let blob = objects.add(Kind::Blob, b"candidate".to_vec());
    let subtree = objects.tree(&[(b"file.dat", 0o100644, blob)]);
    let attrs = objects.add(Kind::Blob, b"managed/** filter=crab\n".to_vec());
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"literal", 0o040000, subtree),
        (b"managed", 0o040000, subtree),
    ]);
    let tip = objects.commit(tree, None);
    assert_eq!(
        objects.managed(&[tip], &[blob]).unwrap(),
        BTreeSet::from([blob])
    );
}

#[test]
fn attributes_symlink_and_symlink_pointer_are_never_followed() {
    let mut objects = Objects::default();
    let blob = objects.add(Kind::Blob, b"candidate".to_vec());
    let attrs = objects.add(Kind::Blob, b"* filter=crab\n".to_vec());
    let tree = objects.tree(&[
        (b".gitattributes", 0o120000, attrs),
        (b"file", 0o100644, blob),
    ]);
    let tip = objects.commit(tree, None);
    let ordinary = objects.managed(&[tip], &[blob]).unwrap();
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"file", 0o120000, blob),
    ]);
    let tip = objects.commit(tree, Some(tip));
    assert!(ordinary.is_empty() && objects.managed(&[tip], &[blob]).unwrap().is_empty());
}

#[test]
fn explicit_unspecified_and_non_utf8_paths_preserve_git_semantics() {
    let mut objects = Objects::default();
    let literal = objects.add(Kind::Blob, b"literal".to_vec());
    let native = objects.add(Kind::Blob, b"managed".to_vec());
    let attrs = objects.add(Kind::Blob, b"* filter=crab\nliteral !filter\n".to_vec());
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"literal", 0o100644, literal),
        (b"raw-\xff", 0o100644, native),
    ]);
    let tip = objects.commit(tree, None);
    assert_eq!(
        objects.managed(&[tip], &[literal, native]).unwrap(),
        BTreeSet::from([native])
    );
}

#[test]
fn missing_objects_limits_and_cancellation_fail_closed() {
    let oid = ObjectId::Sha1([1; 20]);
    let candidates = BTreeSet::from([oid]);
    let missing = managed_blobs(
        &[oid],
        &candidates,
        limits(),
        &mut |_| Ok(None),
        &mut |_, _| Ok(false),
        || false,
    );
    let cancelled = managed_blobs(
        &[oid],
        &candidates,
        limits(),
        &mut |_| Ok(None),
        &mut |_, _| Ok(false),
        || true,
    );
    let limited = managed_blobs(
        &[oid],
        &candidates,
        GraphLimits {
            max_graph_steps: 0,
            ..limits()
        },
        &mut |_| Ok(None),
        &mut |_, _| Ok(false),
        || false,
    );
    assert!(
        matches!(missing, Err(IntentError::Missing(_)))
            && matches!(cancelled, Err(IntentError::Cancelled))
            && matches!(limited, Err(IntentError::Limit(_)))
    );
}

#[test]
fn captured_literal_under_reused_tree_is_rechecked_under_new_parent_attributes() {
    let mut objects = Objects::default();
    let blob = objects.add(Kind::Blob, b"candidate".to_vec());
    let subtree = objects.tree(&[(b"report.dat", 0o100644, blob)]);
    let old_tree = objects.tree(&[(b"nested", 0o040000, subtree)]);
    let old = objects.commit(old_tree, None);
    let attrs = objects.add(Kind::Blob, b"nested/** filter=crab\n".to_vec());
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"nested", 0o040000, subtree),
    ]);
    let tip = objects.commit(tree, Some(old));
    let mut reads = HashMap::<ObjectId, usize>::new();
    let managed = managed_blobs(
        &[tip],
        &BTreeSet::from([blob]),
        limits(),
        &mut |oid| {
            *reads.entry(*oid).or_default() += 1;
            Ok(objects.0.get(oid).map(|(kind, data)| BaseObject {
                kind: *kind,
                data: data.clone(),
            }))
        },
        &mut |oid, _| Ok([blob, subtree, old_tree, old].contains(oid)),
        || false,
    )
    .unwrap();
    assert_eq!(managed, BTreeSet::from([blob]));
    assert_eq!(reads.get(&old), None, "admitted history is immutable");
    assert_eq!(
        reads.get(&subtree),
        Some(&1),
        "new attributes reach a previously literal blob"
    );
}

#[test]
fn tree_pruning_requires_authenticated_candidate_absence_not_physical_presence() {
    let mut objects = Objects::default();
    let old_blob = objects.add(Kind::Blob, b"ordinary".to_vec());
    let old_tree = objects.tree(&[(b"ordinary", 0o100644, old_blob)]);
    let candidate = objects.add(Kind::Blob, b"candidate".to_vec());
    let attrs = objects.add(Kind::Blob, b"new.dat filter=crab\n".to_vec());
    let tree = objects.tree(&[
        (b".gitattributes", 0o100644, attrs),
        (b"known", 0o040000, old_tree),
        (b"new.dat", 0o100644, candidate),
    ]);
    let tip = objects.commit(tree, None);
    for authenticated in [false, true] {
        let mut reads = HashMap::<ObjectId, usize>::new();
        let managed = managed_blobs(
            &[tip],
            &BTreeSet::from([candidate]),
            limits(),
            &mut |oid| {
                *reads.entry(*oid).or_default() += 1;
                Ok(objects.0.get(oid).map(|(kind, data)| BaseObject {
                    kind: *kind,
                    data: data.clone(),
                }))
            },
            &mut |oid, kind| Ok(authenticated && kind == Kind::Tree && *oid == old_tree),
            || false,
        )
        .unwrap();
        assert_eq!(managed, BTreeSet::from([candidate]));
        assert_eq!(reads.contains_key(&old_tree), !authenticated);
        assert!(
            !reads.contains_key(&old_blob),
            "ordinary blobs never need intent body reads"
        );
    }
}
