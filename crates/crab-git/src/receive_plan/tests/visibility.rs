use super::*;

#[derive(Default)]
pub(super) struct Visibility {
    source: Source,
    priors: Vec<ObjectId>,
    /// All that any prior tip reaches.
    members: HashSet<ObjectId>,
}

impl GraphSource for Visibility {
    fn trusted_kinds(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<Kind>>, SourceError> {
        self.source.trusted_kinds(oids)
    }

    fn may_hold(&mut self, oids: &[ObjectId]) -> std::result::Result<Vec<bool>, SourceError> {
        self.source.may_hold(oids)
    }

    fn read(&mut self, oid: &ObjectId) -> std::result::Result<Option<BaseObject>, SourceError> {
        self.source.read(oid)
    }

    fn read_proven_together(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<Option<BaseObject>>, SourceError> {
        self.source.read_proven_together(oids)
    }
}

impl VisibilitySource for Visibility {
    fn prior_tips(&self) -> Vec<ObjectId> {
        self.priors.clone()
    }

    fn in_prior_closures(
        &mut self,
        oids: &[ObjectId],
    ) -> std::result::Result<Vec<bool>, SourceError> {
        self.source.asked.push(oids.to_vec());
        Ok(oids.iter().map(|oid| self.members.contains(oid)).collect())
    }
}

/// Plan without what a validation would have learned.
fn plan_visibility_with_commits<R: Received>(
    incoming: &R,
    new: ObjectId,
    source: &mut Visibility,
    limits: GraphLimits,
    cancelled: impl Fn() -> bool,
    observe: Option<&mut CommitObserver<'_>>,
) -> Result<RefVisibility> {
    let mut graph = ReceivedGraph::new(incoming);
    super::plan_visibility_with_commits(&mut graph, new, source, limits, cancelled, observe)
}

fn plan_visibility<R: Received>(
    incoming: &R,
    new: ObjectId,
    source: &mut Visibility,
    limits: GraphLimits,
    cancelled: impl Fn() -> bool,
) -> Result<RefVisibility> {
    plan_visibility_with_commits(incoming, new, source, limits, cancelled, None)
}

fn sorted(objects: impl IntoIterator<Item = ObjectId>) -> Vec<ObjectId> {
    objects
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[test]
fn additive_visibility_reuses_only_the_reached_prior_tip_and_excludes_unreachable_uploads() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let body = commit(root, &[old], "new");
    let new = object_id(Kind::Commit, &body);
    let tag_body = tag(new, Kind::Commit, "v1");
    let tagged = object_id(Kind::Tag, &tag_body);
    let incoming = incoming(&[
        (Kind::Commit, body),
        (Kind::Tag, tag_body),
        (Kind::Blob, b"unreachable".to_vec()),
    ]);
    for (tip, added) in [(new, vec![new]), (tagged, sorted([new, tagged]))] {
        let mut commits = Vec::new();
        assert_eq!(
            plan_visibility_with_commits(
                &incoming,
                tip,
                &mut source,
                graph_limits(),
                || false,
                Some(&mut |oid, message| {
                    commits.push((oid, message.to_vec()));
                    Ok(())
                })
            )
            .unwrap(),
            RefVisibility::Additive { added }
        );
        assert_eq!(commits, vec![(new, b"new\n".to_vec())]);
    }
    assert!(
        source.source.reads.is_empty(),
        "reuse must not read old object bodies"
    );
}

#[test]
fn rewrite_expands_shared_subtrees_without_retaining_old_history_or_unrelated_visibility() {
    let shared = object_id(Kind::Blob, b"shared");
    let removed = object_id(Kind::Blob, b"removed");
    let subtree = tree(&[("100644", b"shared", shared)]);
    let subtree_oid = object_id(Kind::Tree, &subtree);
    let old_tree = tree(&[
        ("100644", b"removed", removed),
        ("40000", b"sub", subtree_oid),
    ]);
    let old_root = object_id(Kind::Tree, &old_tree);
    let old_commit = commit(old_root, &[], "old");
    let old = object_id(Kind::Commit, &old_commit);
    let unrelated_body = commit(old_root, &[], "other ref");
    let unrelated = object_id(Kind::Commit, &unrelated_body);
    let objects = HashMap::from([
        (shared, (Kind::Blob, b"shared".to_vec())),
        (removed, (Kind::Blob, b"removed".to_vec())),
        (subtree_oid, (Kind::Tree, subtree)),
        (old_root, (Kind::Tree, old_tree)),
        (old, (Kind::Commit, old_commit)),
        (unrelated, (Kind::Commit, unrelated_body)),
    ]);
    let mut source = Visibility {
        source: Source {
            objects,
            trusted: true,
            ..Source::default()
        },
        priors: vec![old],
        members: HashSet::from([old, old_root, subtree_oid, shared, removed]),
    };
    let new_tree = tree(&[("40000", b"sub", subtree_oid)]);
    let root = object_id(Kind::Tree, &new_tree);
    let body = commit(root, &[], "rewritten root");
    let new = object_id(Kind::Commit, &body);
    let incoming = incoming(&[(Kind::Tree, new_tree), (Kind::Commit, body)]);
    let mut commits = Vec::new();
    assert_eq!(
        plan_visibility_with_commits(
            &incoming,
            new,
            &mut source,
            graph_limits(),
            || false,
            Some(&mut |oid, _| {
                commits.push(oid);
                Ok(())
            })
        )
        .unwrap(),
        RefVisibility::Replacement {
            objects: sorted([new, root, subtree_oid, shared])
        }
    );
    assert_eq!(commits, vec![new]);
    assert_eq!(
        source.source.reads,
        vec![subtree_oid],
        "only the shared tree needs expansion; proven blobs are leaves"
    );
}

#[test]
fn replacement_traverses_trusted_objects_without_a_prior_ref_and_excludes_gitlinks() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: Vec::new(),
        members: HashSet::new(),
    };
    let linked_tree = tree(&[("160000", b"submodule", ObjectId::from([7; 20]))]);
    let linked_root = object_id(Kind::Tree, &linked_tree);
    let body = commit(linked_root, &[old], "new");
    let new = object_id(Kind::Commit, &body);
    let incoming = incoming(&[(Kind::Tree, linked_tree), (Kind::Commit, body)]);
    assert_eq!(
        plan_visibility(&incoming, new, &mut source, graph_limits(), || false).unwrap(),
        RefVisibility::Replacement {
            objects: sorted([new, linked_root, old, root])
        }
    );
    assert_eq!(
        source.source.reads.iter().copied().collect::<HashSet<_>>(),
        HashSet::from([old, root])
    );
}

#[test]
fn visibility_rejects_wrong_typed_edges_and_missing_or_corrupt_remote_objects() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: Vec::new(),
        members: HashSet::new(),
    };
    let wrong = tree(&[("100644", b"a", old)]);
    let oid = object_id(Kind::Tree, &wrong);
    let incoming = incoming(&[(Kind::Tree, wrong)]);
    assert!(
        matches!(plan_visibility(&incoming, oid, &mut source, graph_limits(), || false),
        Err(ReceivePlanError::Kind { oid, .. }) if oid == old)
    );
    source.source.objects.remove(&root);
    assert!(
        matches!(plan_visibility(&incoming, old, &mut source, graph_limits(), || false),
        Err(ReceivePlanError::Missing { oid }) if oid == root)
    );
    source
        .source
        .objects
        .insert(root, (Kind::Tree, b"bad".to_vec()));
    assert!(matches!(
        plan_visibility(&incoming, old, &mut source, graph_limits(), || false),
        Err(ReceivePlanError::Invalid {
            reason: "object identity mismatch",
            ..
        })
    ));
}

#[test]
fn visibility_honors_bounds_cancellation_and_prior_binding() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([root]),
    };
    let incoming = incoming(&[]);
    assert!(matches!(
        plan_visibility(&incoming, old, &mut source, graph_limits(), || false),
        Err(ReceivePlanError::Invalid {
            reason: "prior visibility does not contain its ref tip",
            ..
        })
    ));
    source.priors.clear();
    for limits in [
        GraphLimits {
            max_graph_steps: 0,
            ..graph_limits()
        },
        GraphLimits {
            max_object_bytes: 1,
            ..graph_limits()
        },
        GraphLimits {
            max_read_bytes: 1,
            ..graph_limits()
        },
    ] {
        assert!(matches!(
            plan_visibility(&incoming, old, &mut source, limits, || false),
            Err(ReceivePlanError::Limit(_))
        ));
    }
    assert!(matches!(
        plan_visibility(&incoming, old, &mut source, graph_limits(), || true),
        Err(ReceivePlanError::Cancelled)
    ));
}

#[test]
fn streamed_structure_validates_and_plans_exactly_like_a_quarantined_pack() {
    let (source, old, root) = base();
    let lfs = crate::lfs_pointer::LfsPointer {
        oid: [7; 32],
        size: 42,
        extensions: Vec::new(),
    }
    .serialize();
    let hello = b"hello".to_vec();
    let files = tree(&[
        ("100644", b"asset.bin", object_id(Kind::Blob, &lfs)),
        ("100644", b"hello", object_id(Kind::Blob, &hello)),
    ]);
    let files_oid = object_id(Kind::Tree, &files);
    let first = commit(files_oid, &[old], "first");
    let first_oid = object_id(Kind::Commit, &first);
    let side = commit(root, &[old], "side");
    let side_oid = object_id(Kind::Commit, &side);
    let merge = commit(files_oid, &[first_oid, side_oid], "merge");
    let merge_oid = object_id(Kind::Commit, &merge);
    let release = tag(merge_oid, Kind::Commit, "v1");
    let release_oid = object_id(Kind::Tag, &release);
    let objects = [
        (Kind::Blob, lfs),
        (Kind::Blob, hello),
        (Kind::Tree, files),
        (Kind::Commit, first),
        (Kind::Commit, side),
        (Kind::Commit, merge),
        (Kind::Tag, release),
    ];
    let quarantined = incoming(&objects);
    let mut verified = VerifiedObjects::new(10_000);
    for (kind, data) in &objects {
        verified.add(object_id(*kind, data), *kind, data).unwrap();
    }
    let base_refs = BTreeMap::from([("refs/heads/main".to_owned(), old)]);
    let updates = [
        update("refs/heads/main", Some(old), Some(merge_oid)),
        update("refs/heads/side", None, Some(side_oid)),
        update("refs/tags/v1", None, Some(release_oid)),
    ];
    let linear = |_: &str| RefPolicy {
        allow_delete: true,
        allow_non_fast_forward: false,
        inspect_linear_history: true,
    };
    let mut visibility = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let summary = |plan: ValidatedRefUpdates| {
        (
            plan.refs().clone(),
            plan.peeled().clone(),
            plan.pointers()
                .iter()
                .map(|dependency| (dependency.blob, format!("{:?}", dependency.pointer)))
                .collect::<Vec<_>>(),
            plan.changed_path_hashes().clone(),
            plan.linear_history().clone(),
            plan.rewritten_refs().clone(),
        )
    };
    let expected = summary(
        validate(
            &quarantined,
            &base_refs,
            &updates,
            linear,
            &mut visibility,
            graph_limits(),
            || false,
        )
        .unwrap(),
    );
    let streamed = summary(
        validate(
            &verified,
            &base_refs,
            &updates,
            linear,
            &mut visibility,
            graph_limits(),
            || false,
        )
        .unwrap(),
    );
    assert_eq!(streamed, expected);
    assert_eq!(expected.2.len(), 1, "the LFS pointer is a dependency");
    assert_eq!(expected.4.get("refs/heads/main"), Some(&false));
    for tip in [merge_oid, side_oid, release_oid] {
        let quarantine_plan =
            plan_visibility(&quarantined, tip, &mut visibility, graph_limits(), || false).unwrap();
        let streamed_plan =
            plan_visibility(&verified, tip, &mut visibility, graph_limits(), || false).unwrap();
        assert_eq!(streamed_plan, quarantine_plan, "{tip}");
    }
}

#[test]
fn streamed_structure_refuses_to_feed_commit_observers() {
    let (source, old, root) = base();
    let body = commit(root, &[old], "new");
    let new = object_id(Kind::Commit, &body);
    let mut verified = VerifiedObjects::new(100);
    verified.add(new, Kind::Commit, &body).unwrap();
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let observed = plan_visibility_with_commits(
        &verified,
        new,
        &mut source,
        graph_limits(),
        || false,
        Some(&mut |_, _| Ok(())),
    );
    assert!(matches!(observed, Err(ReceivePlanError::Invalid { .. })));
}

#[test]
fn received_frontier_stops_at_committed_and_known_commits() {
    let (_, old, root) = base();
    let side = object_id(Kind::Commit, &commit(root, &[], "side"));
    let first_body = commit(root, &[old], "first");
    let first = object_id(Kind::Commit, &first_body);
    let merge_body = commit(root, &[first, side], "merge");
    let merge = object_id(Kind::Commit, &merge_body);
    let tag_body = tag(merge, Kind::Commit, "v1");
    let tagged = object_id(Kind::Tag, &tag_body);
    let incoming = incoming(&[
        (Kind::Commit, first_body),
        (Kind::Commit, merge_body),
        (Kind::Tag, tag_body),
    ]);
    let graph = ReceivedGraph::new(&incoming);
    for (tip, known, expected) in [
        (tagged, None, BTreeSet::from([old, side])),
        (tagged, Some(first), BTreeSet::from([first, side])),
        (first, None, BTreeSet::from([old])),
        (first, Some(first), BTreeSet::from([first])),
        (old, None, BTreeSet::from([old])),
    ] {
        let frontier = graph.frontier([tip], |oid| Some(*oid) == known, 100, || false);
        assert_eq!(frontier.unwrap(), expected, "{tip} with {known:?}");
    }
    assert!(matches!(
        graph.frontier([tagged], |_| false, 5, || false),
        Err(ReceivePlanError::Limit("graph steps"))
    ));
    assert!(matches!(
        graph.frontier([tagged], |_| false, 100, || true),
        Err(ReceivePlanError::Cancelled)
    ));
}

#[test]
fn a_received_commit_that_the_repository_has_ends_the_frontier() {
    let (mut source, old, root) = base();
    let next = |parent, message| {
        let body = commit(root, &[parent], message);
        (object_id(Kind::Commit, &body), (Kind::Commit, body))
    };
    let (first, body) = next(old, "first");
    source.objects.insert(first, body.clone());
    let (second, last) = next(first, "second");
    let incoming = incoming(&[body, last]);
    let mut graph = ReceivedGraph::new(&incoming);
    let updates = [update("refs/heads/main", None, Some(second))];
    let refs = BTreeMap::new();
    let limits = graph_limits();
    super::super::validate(
        &mut graph,
        &refs,
        &updates,
        policy,
        &mut source,
        limits,
        || false,
    )
    .unwrap();
    let frontier = graph.frontier([second], |_| false, 100, || false);
    assert_eq!(frontier.unwrap(), BTreeSet::from([first]));
}

#[test]
fn a_line_counts_if_all_its_commits_were_received() {
    let (_, old, root) = base();
    let mut objects = Vec::new();
    let mut receive = |parents: &[ObjectId], message| {
        let body = commit(root, parents, message);
        let oid = object_id(Kind::Commit, &body);
        objects.push((Kind::Commit, body));
        oid
    };
    let first = receive(&[], "first");
    let second = receive(&[first], "second");
    let merge = receive(&[second, old], "merge");
    let side = receive(&[old], "side");
    let incoming = incoming(&objects);
    let graph = ReceivedGraph::new(&incoming);
    let lines = graph.lines([second, merge, side, old, first], || false);
    assert_eq!(lines.unwrap(), [2, 3, 0, 0, 1]);
    let cancelled = graph.lines([merge], || true);
    assert!(matches!(cancelled, Err(ReceivePlanError::Cancelled)));
}

#[test]
fn a_tip_is_peeled_without_reading_what_its_tags_name() {
    let (mut source, old, root) = base();
    source.trusted = true;
    let inner = tag(old, Kind::Commit, "inner");
    let inner_oid = object_id(Kind::Tag, &inner);
    let outer = tag(inner_oid, Kind::Tag, "outer");
    let outer_oid = object_id(Kind::Tag, &outer);
    let files = tag(root, Kind::Tree, "files");
    let files_oid = object_id(Kind::Tag, &files);
    let incoming = incoming(&[(Kind::Tag, inner), (Kind::Tag, outer), (Kind::Tag, files)]);
    let mut graph = ReceivedGraph::new(&incoming);
    let mut peel = |tip| {
        let peeled = graph.peel(tip, &mut source, graph_limits(), || false);
        let peeled = peeled.unwrap();
        (peeled.tags, peeled.commit)
    };
    assert_eq!(peel(outer_oid), (vec![outer_oid, inner_oid], Some(old)));
    assert_eq!(peel(old), (Vec::new(), Some(old)));
    assert_eq!(peel(files_oid), (vec![files_oid], None));
    assert!(source.reads.is_empty(), "{:?}", source.reads);
    let written = graph.written(old, &mut source, graph_limits(), || false);
    assert_eq!(written.unwrap(), 1_700_000_000);
}

#[test]
fn received_objects_that_an_earlier_tip_of_the_same_push_reaches_are_not_added() {
    let (source, old, root) = base();
    let blob = object_id(Kind::Blob, b"new");
    let files = tree(&[("100644", b"file", blob)]);
    let files_oid = object_id(Kind::Tree, &files);
    let first = commit(files_oid, &[old], "first");
    let first_oid = object_id(Kind::Commit, &first);
    let second = commit(files_oid, &[first_oid], "second");
    let new = object_id(Kind::Commit, &second);
    let mut source = Visibility {
        source,
        priors: vec![first_oid],
        members: HashSet::from([old, root, blob, files_oid, first_oid]),
    };
    let incoming = incoming(&[
        (Kind::Blob, b"new".to_vec()),
        (Kind::Tree, files),
        (Kind::Commit, first),
        (Kind::Commit, second),
    ]);
    assert_eq!(
        plan_visibility(&incoming, new, &mut source, graph_limits(), || false).unwrap(),
        RefVisibility::Additive { added: vec![new] }
    );
}

#[test]
fn received_objects_that_the_old_branch_already_reaches_are_not_added() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let blob = object_id(Kind::Blob, b"new");
    let files = tree(&[("100644", b"file", blob)]);
    let files_oid = object_id(Kind::Tree, &files);
    let first = commit(files_oid, &[old], "add");
    let first_oid = object_id(Kind::Commit, &first);
    let revert = commit(root, &[first_oid], "revert");
    let new = object_id(Kind::Commit, &revert);
    let incoming = incoming(&[
        (Kind::Tree, Vec::new()),
        (Kind::Blob, b"new".to_vec()),
        (Kind::Tree, files),
        (Kind::Commit, first),
        (Kind::Commit, revert),
    ]);
    assert_eq!(
        plan_visibility(&incoming, new, &mut source, graph_limits(), || false).unwrap(),
        RefVisibility::Additive {
            added: sorted([blob, files_oid, first_oid, new])
        }
    );
}

#[test]
fn a_plan_asks_prior_closures_only_about_objects_that_the_repository_knows() {
    let (source, old, root) = base();
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let blob = object_id(Kind::Blob, b"new");
    let files = tree(&[("100644", b"file", blob)]);
    let first = commit(object_id(Kind::Tree, &files), &[old], "add");
    let revert = commit(root, &[object_id(Kind::Commit, &first)], "revert");
    let new = object_id(Kind::Commit, &revert);
    let incoming = incoming(&[
        (Kind::Tree, Vec::new()),
        (Kind::Blob, b"new".to_vec()),
        (Kind::Tree, files),
        (Kind::Commit, first),
        (Kind::Commit, revert),
    ]);
    let mut graph = ReceivedGraph::new(&incoming);
    super::super::validate(
        &mut graph,
        &BTreeMap::from([("refs/heads/main".to_owned(), old)]),
        &[update("refs/heads/main", Some(old), Some(new))],
        policy,
        &mut source,
        graph_limits(),
        || false,
    )
    .unwrap();
    source.source.asked.clear();
    super::plan_visibility(&mut graph, new, &mut source, graph_limits(), || false).unwrap();
    assert_eq!(source.source.asked.concat(), [old, root]);
}

#[test]
fn refs_that_share_received_directories_each_get_their_complete_closure() {
    let kept = object_id(Kind::Blob, b"kept");
    let old_directory = tree(&[("100644", b"kept", kept)]);
    let old_directory_oid = object_id(Kind::Tree, &old_directory);
    let old_root = tree(&[("40000", b"src", old_directory_oid)]);
    let old_root_oid = object_id(Kind::Tree, &old_root);
    let old_body = commit(old_root_oid, &[], "old");
    let old = object_id(Kind::Commit, &old_body);
    let added = object_id(Kind::Blob, b"added");
    let directory = tree(&[("100644", b"added", added), ("100644", b"kept", kept)]);
    let directory_oid = object_id(Kind::Tree, &directory);
    let root = tree(&[("40000", b"src", directory_oid)]);
    let root_oid = object_id(Kind::Tree, &root);
    let next = commit(root_oid, &[old], "next");
    let next_oid = object_id(Kind::Commit, &next);
    let copy = commit(root_oid, &[], "copy");
    let copy_oid = object_id(Kind::Commit, &copy);
    let tag_body = tag(directory_oid, Kind::Tree, "files");
    let tagged = object_id(Kind::Tag, &tag_body);
    let mut source = Visibility {
        source: Source {
            objects: HashMap::from([
                (kept, (Kind::Blob, b"kept".to_vec())),
                (old_directory_oid, (Kind::Tree, old_directory)),
                (old_root_oid, (Kind::Tree, old_root)),
                (old, (Kind::Commit, old_body)),
            ]),
            trusted: true,
            ..Source::default()
        },
        priors: Vec::new(),
        members: HashSet::new(),
    };
    let incoming = incoming(&[
        (Kind::Blob, b"added".to_vec()),
        (Kind::Tree, directory),
        (Kind::Tree, root),
        (Kind::Commit, next),
        (Kind::Commit, copy),
        (Kind::Tag, tag_body),
    ]);
    // Validation learns that both new trees hold what the old ones do.
    let mut graph = ReceivedGraph::new(&incoming);
    super::super::validate(
        &mut graph,
        &BTreeMap::from([("refs/heads/main".to_owned(), old)]),
        &[
            update("refs/heads/main", Some(old), Some(next_oid)),
            update("refs/heads/copy", None, Some(copy_oid)),
            update("refs/tags/files", None, Some(tagged)),
        ],
        policy,
        &mut source,
        graph_limits(),
        || false,
    )
    .unwrap();
    let content = [added, kept, directory_oid];
    let everything = [old, old_root_oid, old_directory_oid, root_oid, next_oid];
    for (tip, objects) in [
        (
            copy_oid,
            sorted(content.into_iter().chain([root_oid, copy_oid])),
        ),
        (next_oid, sorted(content.into_iter().chain(everything))),
        (tagged, sorted(content.into_iter().chain([tagged]))),
    ] {
        let plan = super::plan_visibility(&mut graph, tip, &mut source, graph_limits(), || false);
        assert_eq!(plan.unwrap(), RefVisibility::Replacement { objects });
    }
    source.priors = vec![old];
    source.members = HashSet::from([old, old_root_oid, old_directory_oid, kept]);
    assert_eq!(
        super::plan_visibility(&mut graph, next_oid, &mut source, graph_limits(), || false)
            .unwrap(),
        RefVisibility::Additive {
            added: sorted([added, directory_oid, root_oid, next_oid])
        }
    );
}

#[test]
fn a_ref_that_named_a_tree_keeps_its_closure_when_a_commit_holds_that_tree() {
    let (source, _, root) = base();
    let mut source = Visibility {
        source,
        priors: vec![root],
        members: HashSet::from([root]),
    };
    let body = commit(root, &[], "new");
    let new = object_id(Kind::Commit, &body);
    let incoming = incoming(&[(Kind::Commit, body)]);
    assert_eq!(
        plan_visibility(&incoming, new, &mut source, graph_limits(), || false).unwrap(),
        RefVisibility::Additive { added: vec![new] }
    );
}

#[test]
fn new_commits_are_observed_once_from_the_newest_even_when_history_is_rewritten() {
    let (source, old, root) = base();
    let mut bodies = Vec::new();
    let mut new_commit = |parents: &[ObjectId], message: &str| {
        let body = commit(root, parents, message);
        let oid = object_id(Kind::Commit, &body);
        bodies.push((Kind::Commit, body));
        oid
    };
    let first = new_commit(&[], "first");
    let left = new_commit(&[first], "left");
    let right = new_commit(&[first], "right");
    let merge = new_commit(&[left, right], "merge");
    let mut source = Visibility {
        source,
        priors: vec![old],
        members: HashSet::from([old, root]),
    };
    let mut observed = Vec::new();
    let plan = plan_visibility_with_commits(
        &incoming(&bodies),
        merge,
        &mut source,
        graph_limits(),
        || false,
        Some(&mut |oid, _| {
            observed.push(oid);
            Ok(())
        }),
    );
    assert!(matches!(plan, Ok(RefVisibility::Replacement { .. })));
    assert_eq!(observed, [merge, left, right, first]);
}

/// Two branches that share `old`, each with a commit and a file of its own.
struct Branches {
    source: Source,
    old: ObjectId,
    /// Tip of each branch, and what it alone reaches.
    sides: [(ObjectId, Vec<ObjectId>); 2],
    /// The tree that holds both files.
    merged: Vec<u8>,
}

fn branches() -> Branches {
    let (mut source, old, _) = base();
    let names = [&b"left"[..], b"right"];
    let blobs = names.map(|name| object_id(Kind::Blob, name));
    let entry = |side: usize| ("100644", names[side], blobs[side]);
    let sides = [0, 1].map(|side| {
        let files = tree(&[entry(side)]);
        let files_oid = object_id(Kind::Tree, &files);
        let body = commit(files_oid, &[old], "side");
        let tip = object_id(Kind::Commit, &body);
        source.objects.extend([
            (blobs[side], (Kind::Blob, names[side].to_vec())),
            (files_oid, (Kind::Tree, files)),
            (tip, (Kind::Commit, body)),
        ]);
        (tip, sorted([tip, files_oid, blobs[side]]))
    });
    Branches {
        source,
        old,
        sides,
        merged: tree(&[entry(0), entry(1)]),
    }
}

#[test]
fn a_merge_of_known_tips_adds_only_its_own_objects() {
    let Branches {
        source,
        old,
        sides: [left, right],
        merged,
    } = branches();
    let root = object_id(Kind::Tree, b"");
    let mut source = Visibility {
        source,
        priors: vec![left.0, right.0],
        members: left.1.iter().chain(&right.1).copied().collect(),
    };
    source.members.extend([old, root]);
    let files = object_id(Kind::Tree, &merged);
    let body = commit(files, &[left.0, right.0], "merge");
    let new = object_id(Kind::Commit, &body);
    let incoming = incoming(&[(Kind::Tree, merged), (Kind::Commit, body)]);
    assert_eq!(
        plan_visibility(&incoming, new, &mut source, graph_limits(), || false).unwrap(),
        RefVisibility::Additive {
            added: sorted([files, new])
        }
    );
    assert!(source.source.reads.is_empty(), "{:?}", source.source.reads);
}

#[test]
fn a_known_tip_outside_the_new_history_forces_a_complete_walk() {
    let Branches {
        source,
        old,
        sides: [left, right],
        ..
    } = branches();
    let root = object_id(Kind::Tree, b"");
    let mut source = Visibility {
        source,
        priors: vec![left.0, right.0],
        members: left.1.iter().chain(&right.1).copied().collect(),
    };
    source.members.extend([old, root]);
    let body = commit(root, &[left.0], "revert");
    let new = object_id(Kind::Commit, &body);
    let expected = sorted(left.1.into_iter().chain([new, root, old]));
    assert_eq!(
        plan_visibility(
            &incoming(&[(Kind::Commit, body)]),
            new,
            &mut source,
            graph_limits(),
            || false
        )
        .unwrap(),
        RefVisibility::Replacement { objects: expected }
    );
}

#[test]
fn a_complete_walk_reads_old_trees_together_and_keeps_none_of_them() {
    let mut objects = HashMap::new();
    let mut add = |kind, body: Vec<u8>| {
        let oid = object_id(kind, &body);
        objects.insert(oid, (kind, body));
        oid
    };
    let shared = add(Kind::Blob, b"shared".to_vec());
    let mut tip = None;
    for number in 0..100 {
        let blob = add(Kind::Blob, format!("version {number}").into_bytes());
        let files = add(Kind::Tree, tree(&[("100644", b"file", blob)]));
        let root = tree(&[("40000", b"files", files), ("100644", b"shared", shared)]);
        let root = add(Kind::Tree, root);
        let parents = tip.into_iter().collect::<Vec<_>>();
        tip = Some(add(Kind::Commit, commit(root, &parents, "old")));
    }
    let mut source = Visibility {
        source: Source {
            objects,
            trusted: true,
            ..Source::default()
        },
        priors: Vec::new(),
        members: HashSet::new(),
    };
    let expected = sorted(source.source.objects.keys().copied());
    let nothing = incoming(&[]);
    let mut graph = ReceivedGraph::new(&nothing);
    let plan = super::plan_visibility_with_commits(
        &mut graph,
        tip.unwrap(),
        &mut source,
        graph_limits(),
        || false,
        None,
    );
    let objects = expected;
    assert_eq!(plan.unwrap(), RefVisibility::Replacement { objects });
    assert_eq!(graph.kept_trees(), 0);
    // Only the commits come one after another. No blob is read.
    assert_eq!(source.source.reads.len(), 300);
    assert_eq!(source.source.together.iter().sum::<usize>(), 200);
    assert_eq!(
        source.source.together.len(),
        2 * 100_usize.div_ceil(TOGETHER)
    );
}

#[test]
fn a_committed_tip_reaches_only_its_own_objects_beyond_the_known_tips() {
    let Branches {
        source,
        old,
        sides: [left, right],
        ..
    } = branches();
    let root = object_id(Kind::Tree, b"");
    let nothing = incoming(&[]);
    let mut source = Visibility {
        source,
        priors: vec![right.0],
        members: right.1.iter().copied().chain([old, root]).collect(),
    };
    for (tip, expected) in [(left.0, left.1), (old, Vec::new()), (right.0, Vec::new())] {
        let found = beyond_priors(
            &mut ReceivedGraph::new(&nothing),
            tip,
            &mut source,
            graph_limits(),
            || false,
        );
        assert_eq!(found.unwrap(), Some(expected));
    }
    let limits = GraphLimits {
        max_graph_steps: 3,
        ..graph_limits()
    };
    let mut graph = ReceivedGraph::new(&nothing);
    let found = beyond_priors(&mut graph, left.0, &mut source, limits, || false);
    assert_eq!(found.unwrap(), None);
}

#[test]
fn committed_history_is_followed_one_link_at_a_time() {
    let Branches {
        mut source,
        old,
        sides: [(left, _), (right, _)],
        ..
    } = branches();
    let body = tag(left, Kind::Commit, "v1");
    let tagged = object_id(Kind::Tag, &body);
    source.objects.insert(tagged, (Kind::Tag, body));
    let nothing = incoming(&[]);
    let mut graph = ReceivedGraph::new(&nothing);
    let mut earlier = |oids: &[ObjectId]| {
        let oids = oids.iter().copied();
        graph
            .earlier_history(oids, &mut source, graph_limits(), || false)
            .unwrap()
    };
    assert_eq!(earlier(&[tagged, right]), BTreeSet::from([left, old]));
    assert_eq!(earlier(&[left, right]), BTreeSet::from([old]));
    assert_eq!(earlier(&[old]), BTreeSet::new());
}

#[test]
fn commits_on_several_lines_of_history_are_read_at_once() {
    let Branches {
        mut source,
        sides: [(left, _), (right, _)],
        ..
    } = branches();
    let nothing = incoming(&[]);
    let mut graph = ReceivedGraph::new(&nothing);
    let earlier = graph.earlier_history([left, right], &mut source, graph_limits(), || false);
    earlier.unwrap();
    assert_eq!(source.together, [2]);
}

#[test]
fn a_file_that_a_ref_names_is_not_read_for_its_history() {
    let (mut source, _, _) = base();
    let file = object_id(Kind::Blob, b"content");
    source
        .objects
        .insert(file, (Kind::Blob, b"content".to_vec()));
    let nothing = incoming(&[]);
    let mut graph = ReceivedGraph::new(&nothing);
    super::super::validate(
        &mut graph,
        &BTreeMap::new(),
        &[update("refs/tags/file", None, Some(file))],
        policy,
        &mut source,
        graph_limits(),
        || false,
    )
    .unwrap();
    let earlier = graph.earlier_history([file], &mut source, graph_limits(), || false);
    earlier.unwrap();
    assert!(source.reads.is_empty(), "{:?}", source.reads);
}

/// A branch that changes, restores and moves files, and merges other branches.
fn long_branch(commits: usize) -> (Vec<(Kind, Vec<u8>)>, Vec<ObjectId>) {
    let mut objects = Vec::new();
    let mut known = HashSet::new();
    let mut add = |kind, body: Vec<u8>| {
        let oid = object_id(kind, &body);
        if known.insert(oid) {
            objects.push((kind, body));
        }
        oid
    };
    let mut branch = Vec::new();
    let mut versions = [0; 4];
    for number in 0..commits {
        // Squares repeat, so files and directories return to older versions.
        versions[number % 4] = number * number % 17;
        let blobs = versions.map(|version| add(Kind::Blob, version.to_string().into_bytes()));
        let inner = tree(&[("100644", b"x", blobs[0]), ("100644", b"y", blobs[1])]);
        let inner = add(Kind::Tree, inner);
        let outer = tree(&[("40000", b"inner", inner), ("100644", b"z", blobs[2])]);
        let outer = add(Kind::Tree, outer);
        let name: &[u8] = if number % 40 < 20 { b"left" } else { b"right" };
        let root = tree(&[("100644", b"file", blobs[3]), ("40000", name, outer)]);
        let root = add(Kind::Tree, root);
        let mut parents = branch.last().copied().into_iter().collect::<Vec<_>>();
        if number % 9 == 8 {
            let own = add(Kind::Blob, format!("side {number}").into_bytes());
            let files = add(Kind::Tree, tree(&[("100644", b"own", own)]));
            let side = commit(files, &[branch[number - 5]], "side");
            parents.push(add(Kind::Commit, side));
        }
        let body = commit(root, &parents, &number.to_string());
        branch.push(add(Kind::Commit, body));
    }
    (objects, branch)
}

fn many_steps() -> GraphLimits {
    GraphLimits {
        max_graph_steps: 1_000_000,
        ..graph_limits()
    }
}

fn steps_of(incoming: &IncomingPack, tip: ObjectId, max_objects: usize) -> Vec<HistoryStep> {
    let mut graph = ReceivedGraph::new(incoming);
    let mut source = Visibility::default();
    // Validation learns how each tree differs from an older one.
    super::super::validate(
        &mut graph,
        &BTreeMap::new(),
        &[update("refs/tags/tip", None, Some(tip))],
        policy,
        &mut source,
        many_steps(),
        || false,
    )
    .unwrap();
    history_steps(
        &mut graph,
        tip,
        &mut source,
        many_steps(),
        max_objects,
        || false,
    )
    .unwrap()
}

#[test]
fn the_history_steps_up_to_a_commit_make_up_its_closure() {
    let (objects, branch) = long_branch(400);
    let incoming = incoming(&objects);
    let mut listed = Vec::new();
    let mut commits = Vec::new();
    for HistoryStep { commit, added } in steps_of(&incoming, branch[399], usize::MAX) {
        listed.extend(added);
        let mut source = Visibility::default();
        let closure = plan_visibility(&incoming, commit, &mut source, many_steps(), || false);
        let objects = sorted(listed.iter().copied());
        assert_eq!(closure.unwrap(), RefVisibility::Replacement { objects });
        commits.push(commit);
    }
    assert_eq!(commits, branch);
}

#[test]
fn the_first_history_step_takes_in_all_beyond_a_number_of_objects() {
    let (objects, branch) = long_branch(200);
    let incoming = incoming(&objects);
    let mut all = steps_of(&incoming, branch[199], usize::MAX);
    let later = all.split_off(150);
    let listed = later.iter().map(|step| step.added.len()).sum::<usize>();
    let first = HistoryStep {
        commit: branch[149],
        added: sorted(all.into_iter().flat_map(|step| step.added)),
    };
    let mut steps = steps_of(&incoming, branch[199], listed).into_iter();
    assert_eq!(steps.next(), Some(first));
    assert_eq!(steps.collect::<Vec<_>>(), later);
}
