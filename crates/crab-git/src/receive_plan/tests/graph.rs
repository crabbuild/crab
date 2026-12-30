//! Work that validation saves, and what it must still notice.

use super::*;

/// Objects of one history, in the order they were made.
#[derive(Default)]
struct Objects(Vec<(Kind, Vec<u8>)>);

impl Objects {
    fn add(&mut self, kind: Kind, data: Vec<u8>) -> ObjectId {
        let oid = object_id(kind, &data);
        self.0.push((kind, data));
        oid
    }

    fn blob(&mut self, content: &str) -> ObjectId {
        self.add(Kind::Blob, content.as_bytes().to_vec())
    }

    fn tree(&mut self, entries: &[(&str, &str, ObjectId)]) -> ObjectId {
        let entries = entries
            .iter()
            .map(|(mode, name, oid)| (*mode, name.as_bytes(), *oid))
            .collect::<Vec<_>>();
        self.add(Kind::Tree, tree(&entries))
    }

    fn commit(&mut self, tree: ObjectId, parents: &[ObjectId], message: &str) -> ObjectId {
        self.add(Kind::Commit, commit(tree, parents, message))
    }

    /// Commit everything made so far.
    fn committed(&mut self) -> Source {
        let objects = std::mem::take(&mut self.0);
        Source {
            objects: objects
                .into_iter()
                .map(|(kind, data)| (object_id(kind, &data), (kind, data)))
                .collect(),
            trusted: true,
            ..Source::default()
        }
    }

    /// Receive everything made since.
    fn received(&self) -> IncomingPack {
        incoming(&self.0)
    }
}

const FILE: &str = "100644";
const DIRECTORY: &str = "40000";

fn push(
    incoming: &IncomingPack,
    old: Option<ObjectId>,
    new: ObjectId,
    source: &mut Source,
) -> Result<ValidatedRefUpdates> {
    let refs = old.map(|old| ("refs/heads/main".to_owned(), old));
    validate(
        incoming,
        &refs.into_iter().collect(),
        &[update("refs/heads/main", old, Some(new))],
        |_| RefPolicy {
            allow_delete: true,
            allow_non_fast_forward: true,
            inspect_linear_history: false,
        },
        source,
        graph_limits(),
        || false,
    )
}

#[test]
fn one_changed_file_costs_the_same_in_a_large_directory() {
    let mut objects = Objects::default();
    let blob = objects.blob("content");
    let names = (0..500).map(|n| format!("{n:03}")).collect::<Vec<_>>();
    let mut entries = names
        .iter()
        .map(|name| (FILE, name.as_str(), blob))
        .collect::<Vec<_>>();
    let large = objects.tree(&entries);
    let root = objects.tree(&[(DIRECTORY, "src", large)]);
    let old = objects.commit(root, &[], "old");
    let mut source = objects.committed();
    entries[250].2 = objects.blob("changed");
    let changed = objects.tree(&entries);
    let new_root = objects.tree(&[(DIRECTORY, "src", changed)]);
    let new = objects.commit(new_root, &[old], "new");
    let plan = push(&objects.received(), Some(old), new, &mut source).unwrap();
    assert_eq!(
        plan.changed_path_hashes(),
        &BTreeSet::from([*blake3::hash(b"src/250").as_bytes()])
    );
    assert_eq!(
        source.reads,
        [old, root, large],
        "only the parent's versions of the changed directories are read"
    );
    let asked = source.asked.concat();
    assert!(asked.len() <= 8, "asked about {} objects", asked.len());
}

#[test]
fn content_that_the_repository_knows_needs_no_proof_when_it_is_sent_again() {
    let mut objects = Objects::default();
    let content = |objects: &mut Objects| {
        let blob = objects.blob("content");
        [blob, objects.tree(&[(FILE, "a", blob)])]
    };
    let [_, root] = content(&mut objects);
    let old = objects.commit(root, &[], "old");
    let mut source = objects.committed();
    let sent = content(&mut objects);
    let new = objects.commit(sent[1], &[], "unrelated");
    push(&objects.received(), Some(old), new, &mut source).unwrap();
    let asked = source.asked.concat();
    assert!(sent.iter().all(|oid| !asked.contains(oid)), "{asked:?}");
}

#[test]
fn trees_of_history_that_is_sent_again_need_no_check_of_their_links() {
    let mut objects = Objects::default();
    let blob = objects.blob("content");
    let known = |objects: &mut Objects| {
        let root = objects.tree(&[(FILE, "a", blob)]);
        objects.commit(root, &[], "old")
    };
    let old = known(&mut objects);
    let mut source = objects.committed();
    known(&mut objects);
    let other = objects.blob("other");
    let root = objects.tree(&[(FILE, "a", blob), (FILE, "b", other)]);
    let new = objects.commit(root, &[old], "new");
    push(&objects.received(), None, new, &mut source).unwrap();
    // The new tree names the file too, and its comparison with the old one covers that.
    let asked = source.asked.concat();
    assert!(!asked.contains(&blob), "{asked:?}");
}

#[test]
fn branches_at_old_commits_share_one_question() {
    let mut objects = Objects::default();
    let files = objects.tree(&[]);
    let mut updates = Vec::new();
    let mut last = None;
    for number in 0..20 {
        let commit = objects.commit(files, last.as_slice(), &number.to_string());
        updates.push(update(&format!("refs/heads/{number}"), None, Some(commit)));
        last = Some(commit);
    }
    let mut source = objects.committed();
    let refs = BTreeMap::new();
    let (nothing, limits) = (incoming(&[]), graph_limits());
    validate(
        &nothing,
        &refs,
        &updates,
        policy,
        &mut source,
        limits,
        || false,
    )
    .unwrap();
    assert_eq!(source.asked.len(), 1, "{:?}", source.asked);
}

/// A source whose caller looks for a directory that no commit has.
struct Inspecting(Source, SubtreeObserver);

impl GraphSource for Inspecting {
    fn trusted_kinds(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<Kind>>, SourceError> {
        self.0.trusted_kinds(oids)
    }

    fn read(&mut self, oid: &ObjectId) -> std::result::Result<Option<BaseObject>, SourceError> {
        self.0.read(oid)
    }

    fn read_proven_together(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<BaseObject>>, SourceError> {
        self.0.read_proven_together(oids)
    }

    fn subtree(&mut self) -> Option<&mut SubtreeObserver> {
        Some(&mut self.1)
    }
}

#[test]
fn the_commits_and_trees_of_branches_at_old_commits_are_read_together() {
    let mut objects = Objects::default();
    let mut updates = Vec::new();
    for number in 0..20 {
        let name = number.to_string();
        let blob = objects.blob(&name);
        let files = objects.tree(&[(FILE, "file", blob)]);
        let commit = objects.commit(files, &[], &name);
        updates.push(update(&format!("refs/heads/{name}"), None, Some(commit)));
    }
    let observer = SubtreeObserver {
        root: b"reserved",
        max_file_bytes: 1,
        visit_directory: |_| Ok(()),
        visit: Box::new(|_, _, _| Ok(())),
    };
    let mut source = Inspecting(objects.committed(), observer);
    let refs = BTreeMap::new();
    let (nothing, limits) = (incoming(&[]), graph_limits());
    validate(
        &nothing,
        &refs,
        &updates,
        policy,
        &mut source,
        limits,
        || false,
    )
    .unwrap();
    // First all commits, then all of their trees.
    assert_eq!(source.0.together, [16, 4, 16, 4]);
}

#[test]
fn missing_objects_are_found_whatever_another_commit_compares_them_with() {
    let missing = ObjectId::from([7; 20]);
    let mut objects = Objects::default();
    let blob = objects.blob("content");
    let plain = objects.tree(&[(FILE, "a", blob)]);
    let old = objects.commit(plain, &[], "old");
    let committed = objects.committed();
    let check = |build: &dyn Fn(&mut Objects) -> ObjectId| {
        let mut objects = Objects::default();
        let new = build(&mut objects);
        let mut source = Source {
            objects: committed.objects.clone(),
            trusted: true,
            ..Source::default()
        };
        let result = push(&objects.received(), Some(old), new, &mut source);
        assert!(
            matches!(result, Err(ReceivePlanError::Missing { oid }) if oid == missing),
            "{result:?}"
        );
    };
    // A new entry beside an unchanged one.
    check(&|objects| {
        let tree = objects.tree(&[(FILE, "a", blob), (FILE, "b", missing)]);
        objects.commit(tree, &[old], "add")
    });
    // The final tree is the old one again.
    check(&|objects| {
        let tree = objects.tree(&[(FILE, "a", missing)]);
        let changed = objects.commit(tree, &[old], "change");
        objects.commit(plain, &[changed], "revert")
    });
    // Both versions of the directory lack it, and the first has no parent.
    check(&|objects| {
        let first = objects.tree(&[(FILE, "a", missing)]);
        let second = objects.tree(&[(FILE, "a", missing), (FILE, "b", blob)]);
        let root = objects.commit(first, &[], "unrelated");
        objects.commit(second, &[root], "add")
    });
    // Two commits swap the versions, so each is the other's earlier version.
    check(&|objects| {
        let first = objects.tree(&[(FILE, "a", missing)]);
        let second = objects.tree(&[(FILE, "a", missing), (FILE, "b", blob)]);
        let one = objects.commit(first, &[old], "one");
        let two = objects.commit(second, &[one], "two");
        objects.commit(first, &[two], "three")
    });
    // A rewrite compares the old branch with a commit that has no parent.
    check(&|objects| {
        let tree = objects.tree(&[(FILE, "a", blob), (FILE, "b", missing)]);
        objects.commit(tree, &[], "rewrite")
    });
    // Nothing leads to the tree that names it.
    check(&|objects| {
        objects.tree(&[(FILE, "stray", missing)]);
        objects.commit(plain, &[old], "new")
    });
}

/// A delta against `base`, which the repository supplies.
fn thin(base: ObjectId, base_data: Vec<u8>, kind: Kind, data: &[u8]) -> IncomingPack {
    let mut delta = vec![base_data.len() as u8, data.len() as u8, data.len() as u8];
    delta.extend_from_slice(data);
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x01".to_vec();
    Header::RefDelta { base_id: base }
        .write_to(delta.len() as u64, &mut pack)
        .unwrap();
    let mut encoder = ZlibEncoder::new(&mut pack, Compression::default());
    encoder.write_all(&delta).unwrap();
    encoder.finish().unwrap();
    let hash = Sha1::digest(&pack);
    pack.extend_from_slice(&hash);
    quarantine(
        &pack[..],
        &ScratchSpace::new(&std::env::temp_dir(), 1024 * 1024),
        ReceiveLimits {
            max_pack_bytes: 1024,
            max_objects: 2,
            max_object_bytes: 1024,
            max_inflated_bytes: 4096,
            max_delta_depth: 1,
        },
        || false,
        |oid, _| {
            let data = base_data.clone();
            Ok((*oid == base).then(|| BaseObject { kind, data }.into()))
        },
    )
    .unwrap()
}

#[test]
fn a_delta_base_from_the_repository_needs_no_second_proof() {
    let base = b"base".to_vec();
    let oid = object_id(Kind::Blob, &base);
    let received = thin(oid, base, Kind::Blob, b"target");
    let mut source = Source::default();
    push(&received, None, ObjectId::from([7; 20]), &mut source).unwrap_err();
    assert!(!source.asked.concat().contains(&oid));
}

#[test]
fn a_moved_tag_keeps_linear_history_when_the_old_tag_reached_the_merge() {
    let mut objects = Objects::default();
    let tree = objects.tree(&[]);
    let root = objects.commit(tree, &[], "root");
    let side = objects.commit(tree, &[root], "side");
    let known = objects.commit(tree, &[root, side], "known merge");
    let tip = objects.commit(tree, &[known], "tip");
    let old = objects.add(Kind::Tag, tag(tip, Kind::Commit, "v1"));
    let mut source = objects.committed();
    let new = objects.commit(tree, &[known, side], "new merge");
    let received = objects.received();
    let closure = HashSet::from([tree, root, side, known, tip, old]);
    for closures in [HashMap::new(), HashMap::from([(old, closure)])] {
        source.closures = closures;
        for (tip, linear) in [(known, true), (new, false)] {
            let plan = validate(
                &received,
                &BTreeMap::from([("refs/tags/v1".to_owned(), old)]),
                &[update("refs/tags/v1", Some(old), Some(tip))],
                |_| RefPolicy {
                    allow_delete: true,
                    allow_non_fast_forward: true,
                    inspect_linear_history: true,
                },
                &mut source,
                graph_limits(),
                || false,
            )
            .unwrap();
            assert_eq!(plan.linear_history()["refs/tags/v1"], linear, "{tip}");
        }
    }
}

#[test]
fn a_proof_that_holds_both_commits_settles_a_fast_forward_without_history() {
    let mut objects = Objects::default();
    let tree = objects.tree(&[]);
    let old = objects.commit(tree, &[], "old");
    let mut tip = old;
    for n in 0..50 {
        tip = objects.commit(tree, &[tip], &format!("{n}"));
    }
    let mut source = objects.committed();
    source.closures = HashMap::from([(tip, HashSet::from([old]))]);
    let plan = push(&incoming(&[]), Some(old), tip, &mut source).unwrap();
    assert!(plan.rewritten_refs().is_empty());
    assert!(source.reads.is_empty(), "read {:?}", source.reads);
}
