use super::*;
use crate::{RepositoryAccess, RepositoryConfig};
use crab_coordination::GIT_OBJECT_LOCATOR_RESOURCE;
use gix_object::WriteTo as _;
use std::collections::BTreeMap;

fn mutation(path: &[u8], upload_id: Option<&str>) -> Mutation {
    Mutation {
        path: crab_remote_git::GitPath::new(path.to_vec()).unwrap(),
        change: Change::Put {
            bytes: Bytes::from_static(b"content"),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes {
                completion_upload_id: upload_id.map(str::to_owned),
                ..Default::default()
            }),
            condition: PutCondition::None,
        },
        principal: "user".to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_jobs_bound_retained_manifests_and_drain_on_shutdown() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let scheduler = Arc::new(CheckpointScheduler::new(cancel, Metrics::new().unwrap()));
    // Hold serialization closed so every scheduled ref retains one manifest,
    // whether its owner has taken the job from the queue yet or not.
    let _blocked = Arc::clone(&scheduler.permits)
        .acquire_many_owned(CHECKPOINT_PUBLICATION_CONCURRENCY as u32)
        .await
        .unwrap();
    let mut manifest = attributes::Manifest::empty_complete();
    let oid = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let mut file = 0;
    while manifest.estimated_bytes() < 16 * 1024 * 1024 {
        manifest.update(
            format!("objects/{file}"),
            Some(attributes::ObjectAttributes::new(
                oid,
                "1".repeat(32),
                1,
                1,
                attributes::PutAttributes {
                    metadata: BTreeMap::from([("value".to_owned(), "x".repeat(4096))]),
                    ..Default::default()
                },
            )),
        );
        file += 1;
    }
    for branch in 0..9 {
        scheduler.schedule(
            &repository,
            &format!("refs/heads/ref-{branch}"),
            oid,
            &manifest,
        );
    }
    let retained_bytes = scheduler.active.load(Ordering::Acquire) * manifest.estimated_bytes();
    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .unwrap();
    runtime.shutdown().await;
    assert!(
        retained_bytes <= MAX_WARM_BRANCH_STATE_BYTES,
        "checkpoint owners retained {retained_bytes} manifest bytes",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_pool_bounds_empty_jobs_and_reclaims_cancelled_work() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let scheduler = Arc::new(CheckpointScheduler::new(cancel, Metrics::new().unwrap()));
    let _blocked = Arc::clone(&scheduler.permits)
        .acquire_many_owned(CHECKPOINT_PUBLICATION_CONCURRENCY as u32)
        .await
        .unwrap();
    let manifest = attributes::Manifest::empty_complete();
    for branch in 0..=MAX_TRACKED_REFS {
        scheduler.schedule(
            &repository,
            &format!("refs/heads/ref-{branch}"),
            ObjectId::empty_tree(gix_hash::Kind::Sha1),
            &manifest,
        );
    }
    let owners = scheduler.active.load(Ordering::Acquire);
    tokio::time::timeout(Duration::from_secs(5), scheduler.shutdown())
        .await
        .unwrap();
    runtime.shutdown().await;
    assert_eq!(
        (owners, scheduler.manifest_bytes.available_permits()),
        (MAX_TRACKED_REFS, MAX_WARM_BRANCH_STATE_BYTES),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_pool_pressure_preserves_cold_reads_and_later_checkpoints() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let metrics = Metrics::new().unwrap();
    let admission = crate::admission::Admission::new(8, cancel.clone(), metrics.clone());
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        metrics.clone(),
    );
    let blocked = Arc::clone(&coordinator.checkpoints.manifest_bytes)
        .acquire_many_owned(MAX_WARM_BRANCH_STATE_BYTES as u32)
        .await
        .unwrap();
    coordinated_put(&coordinator, &repository, &cancel, "first", b"original").await;
    let first_tip = tip(&repository, Arc::clone(&runtime), &cancel).await;
    let reader = Repository::new(repository.config.clone(), repository.store.clone()).unwrap();
    let cold_runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let replayed = read(
        &reader,
        Arc::clone(&cold_runtime),
        &CancellationToken::new(),
        "first",
    )
    .await;
    let oid = object_id(Kind::Blob, b"original").unwrap();
    let replayed_manifest = reader.attributes.load(first_tip).await.unwrap();
    let replayed_etag = replayed_manifest.object("first", oid).unwrap().etag.clone();
    cold_runtime.shutdown().await;
    drop(blocked);
    for file in 0..ATTRIBUTE_CHECKPOINT_BATCHES {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("later/{file}"),
            b"later",
        )
        .await;
    }
    coordinator.checkpoints.wait_idle().await;
    let tip = tip(&repository, Arc::clone(&runtime), &cancel).await;
    coordinator.shutdown().await;
    runtime.shutdown().await;

    // New owners prove durable delta/checkpoint recovery, not warm process state.
    let reader = Repository::new(repository.config.clone(), repository.store.clone()).unwrap();
    let cold_runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let content = read(
        &reader,
        Arc::clone(&cold_runtime),
        &CancellationToken::new(),
        "first",
    )
    .await;
    let manifest = reader.attributes.load(tip).await.unwrap();
    let oid = object_id(Kind::Blob, b"original").unwrap();
    let etag = manifest.object("first", oid).unwrap().etag.clone();
    cold_runtime.shutdown().await;
    let report = metrics.render(&admission);
    assert_eq!(
        (
            (replayed, replayed_etag),
            (content, etag),
            report.contains("crab_s3_gateway_attribute_checkpoints_skipped_total 1"),
            report.contains("crab_s3_gateway_attribute_checkpoints_published_total 1"),
        ),
        (
            (
                Bytes::from_static(b"original"),
                crate::gateway::md5_hex(b"original")
            ),
            (
                Bytes::from_static(b"original"),
                crate::gateway::md5_hex(b"original")
            ),
            true,
            true
        ),
    );
}

#[test]
fn generated_pack_reservation_covers_peak_temporary_copies() {
    let objects = vec![
        GeneratedObject::new(Kind::Blob, vec![0; 64 * 1024]).unwrap(),
        GeneratedObject::new(Kind::Tree, vec![0; 1024]).unwrap(),
    ];
    let bytes = 64 * 1024 + 1024;

    assert_eq!(
        pack_scratch_reservation(&objects),
        bytes * 4 + bytes / 4 + 2 * 64 + PACK_SCRATCH_BASE_BYTES
    );
}

#[test]
fn tree_encoder_matches_the_canonical_git_encoding() {
    let mut entries = vec![
        tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from("z.txt"),
            oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
        },
        tree::Entry {
            mode: tree::EntryKind::Tree.into(),
            filename: BString::from("a"),
            oid: ObjectId::empty_tree(gix_hash::Kind::Sha1),
        },
    ];
    entries.sort();
    let mut expected = Vec::new();
    gix_object::Tree {
        entries: entries.clone(),
    }
    .write_to(&mut expected)
    .unwrap();
    let mut objects = Vec::new();
    let mut delta_bases = Vec::new();

    let (oid, ancestors, _, _, _) = encode_tree_with_edits(
        &DirectoryState {
            oid: None,
            entries: entries.clone(),
            encoding: TreeEncoding::new(&entries),
            delta_anchor: None,
            pending_object: None,
            delta_ancestors: Vec::new(),
            generated_in_batch: false,
            append_only_since_anchor: false,
        },
        &[],
        &mut objects,
        &mut delta_bases,
        &PreparedAppends::default(),
    )
    .unwrap();

    assert_eq!(oid, object_id(Kind::Tree, &expected).unwrap());
    assert!(ancestors.is_empty());
    assert_eq!(
        objects
            .into_iter()
            .map(|object| (object.oid(), object.kind(), object.data().to_vec()))
            .collect::<Vec<_>>(),
        vec![(oid, Kind::Tree, expected)]
    );
    assert!(delta_bases.is_empty());
}

#[test]
fn virtual_tree_edits_match_canonical_insert_replace_and_delete() {
    let original = vec![
        tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from("a.txt"),
            oid: ObjectId::from([1; 20]),
        },
        tree::Entry {
            mode: tree::EntryKind::Tree.into(),
            filename: BString::from("folder"),
            oid: ObjectId::from([2; 20]),
        },
        tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from("z.txt"),
            oid: ObjectId::from([3; 20]),
        },
    ];
    let edits = vec![
        TreeEntryEdit {
            name: b"a.txt".to_vec(),
            replacement: None,
        },
        TreeEntryEdit {
            name: b"middle.txt".to_vec(),
            replacement: Some(tree::Entry {
                mode: tree::EntryKind::Blob.into(),
                filename: BString::from("middle.txt"),
                oid: ObjectId::from([4; 20]),
            }),
        },
        TreeEntryEdit {
            name: b"z.txt".to_vec(),
            replacement: Some(tree::Entry {
                mode: tree::EntryKind::BlobExecutable.into(),
                filename: BString::from("z.txt"),
                oid: ObjectId::from([5; 20]),
            }),
        },
    ];
    let mut expected_entries = vec![
        original[1].clone(),
        edits[1].replacement.clone().unwrap(),
        edits[2].replacement.clone().unwrap(),
    ];
    expected_entries.sort();
    let mut expected = Vec::new();
    gix_object::Tree {
        entries: expected_entries,
    }
    .write_to(&mut expected)
    .unwrap();
    let mut objects = Vec::new();
    let mut delta_bases = Vec::new();

    let (oid, ancestors, _, _, _) = encode_tree_with_edits(
        &DirectoryState {
            oid: Some(ObjectId::from([9; 20])),
            entries: original.clone(),
            encoding: TreeEncoding::new(&original),
            delta_anchor: None,
            pending_object: None,
            delta_ancestors: Vec::new(),
            generated_in_batch: true,
            append_only_since_anchor: false,
        },
        &edits,
        &mut objects,
        &mut delta_bases,
        &PreparedAppends::default(),
    )
    .unwrap();

    assert_eq!(tree_entry_count_after_edits(&original, &edits), 3);
    assert!(tree_entries_changed(&original, &edits));
    assert_eq!(oid, object_id(Kind::Tree, &expected).unwrap());
    assert_eq!(
        objects
            .into_iter()
            .map(|object| (object.oid(), object.kind(), object.data().to_vec()))
            .collect::<Vec<_>>(),
        vec![(oid, Kind::Tree, expected)]
    );
    assert_eq!(delta_bases.len(), 1);
    assert_eq!(delta_bases[0].object, oid);
    assert_eq!(delta_bases[0].base, ObjectId::from([9; 20]));
    assert!(delta_bases[0].external.is_none());
    assert_eq!(ancestors, vec![ObjectId::from([9; 20])]);
    assert_eq!(original[0].oid, ObjectId::from([1; 20]));
}

#[test]
fn cached_tree_edits_preserve_canonical_order_and_memory_accounting() {
    use tree::EntryKind::{Blob, BlobExecutable, Commit, Link, Tree};

    let cases = [
        vec![("name", Some(Tree)), ("name.", Some(Blob))],
        vec![("name0", Some(Link)), ("z", Some(Commit))],
        vec![("name", Some(BlobExecutable)), ("a", Some(Blob))],
        vec![("name", Some(Tree)), ("name!", Some(Link))],
        vec![("name0", None), ("missing", None)],
        vec![("name.", None), ("name!", None)],
        vec![("a", None), ("z", None)],
        vec![("name", None)],
        vec![("recreated", Some(Blob))],
    ];
    let state = DirectoryState {
        oid: None,
        entries: Vec::new(),
        encoding: TreeEncoding::new(&[]),
        delta_anchor: None,
        pending_object: None,
        delta_ancestors: Vec::new(),
        generated_in_batch: false,
        append_only_since_anchor: false,
    };
    let mut tree_state = MutableTree::new(
        None,
        Some(WarmTree {
            estimated_bytes: estimated_directory_bytes(&[], &state),
            directories: HashMap::from([(Vec::new(), state)]),
            ..Default::default()
        }),
    );
    let mut expected_entries = Vec::<tree::Entry>::new();
    for (round, changes) in cases.into_iter().enumerate() {
        let edits = changes
            .into_iter()
            .map(|(name, kind)| TreeEntryEdit {
                name: name.as_bytes().to_vec(),
                replacement: kind.map(|kind| tree::Entry {
                    mode: kind.into(),
                    filename: name.into(),
                    oid: ObjectId::from([round as u8; 20]),
                }),
            })
            .collect::<Vec<_>>();
        for edit in &edits {
            expected_entries.retain(|entry| entry.filename.as_slice() != edit.name);
            if let Some(replacement) = &edit.replacement {
                expected_entries.push(replacement.clone());
            }
        }
        expected_entries.sort();
        let mut expected = Vec::new();
        gix_object::Tree {
            entries: expected_entries.clone(),
        }
        .write_to(&mut expected)
        .unwrap();
        let mut objects = Vec::new();
        let (oid, delta_ancestors, encoding, generated_object, append_only) =
            encode_tree_with_edits(
                &tree_state.directories[&Vec::new()],
                &edits,
                &mut objects,
                &mut Vec::new(),
                &PreparedAppends::default(),
            )
            .unwrap();
        assert_eq!(objects[0].data(), expected, "round {round}");
        tree_state
            .commit(
                vec![DirectoryEdit {
                    path: Vec::new(),
                    oid: Some(oid),
                    entries: edits,
                    encoding: Some(encoding),
                    generated_object: Some(generated_object),
                    generated: true,
                    append_only,
                    delta_ancestors,
                }],
                None,
            )
            .unwrap();
        let state = &tree_state.directories[&Vec::new()];
        assert_eq!(state.entries, expected_entries, "round {round}");
        assert_eq!(
            tree_state.estimated_bytes,
            estimated_directory_bytes(&[], state),
            "round {round}"
        );
    }
}

#[test]
fn warm_tree_reuses_full_anchors_and_forgets_repacked_provenance() {
    let original = vec![tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: BString::from("existing"),
        oid: ObjectId::from([1; 20]),
    }];
    let edit = TreeEntryEdit {
        name: b"z-added".to_vec(),
        replacement: Some(tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from("z-added"),
            oid: ObjectId::from([2; 20]),
        }),
    };
    let old_oid = object_id(Kind::Tree, &encode_tree(&original)).unwrap();
    let mut objects = Vec::new();
    let mut bases = Vec::new();
    let state = DirectoryState {
        oid: Some(ObjectId::from([9; 20])),
        entries: original.clone(),
        encoding: TreeEncoding::new(&original),
        delta_anchor: Some(TreeDeltaAnchor {
            object: GeneratedObject::new(Kind::Tree, encode_tree(&original)).unwrap(),
            reused_batches: 0,
            reuse_limit: GENERATED_TREE_ANCHOR_REUSE_BATCHES,
        }),
        pending_object: None,
        delta_ancestors: Vec::new(),
        generated_in_batch: false,
        append_only_since_anchor: true,
    };

    let (target, ancestors, encoding, object, append_only) = encode_tree_with_edits(
        &state,
        std::slice::from_ref(&edit),
        &mut objects,
        &mut bases,
        &PreparedAppends::default(),
    )
    .unwrap();

    assert_eq!(bases.len(), 1);
    assert_eq!(bases[0].object, target);
    assert_eq!(bases[0].base, old_oid);
    let external = bases[0].external.as_ref().unwrap();
    assert_eq!(external.oid(), old_oid);
    assert_eq!(external.data(), encode_tree(&original));
    assert_eq!(ancestors, vec![old_oid]);
    assert!(append_only);
    let mut expected_entries = original.clone();
    expected_entries.push(edit.replacement.clone().unwrap());
    expected_entries.sort_unstable();
    let expected = encode_tree(&expected_entries);
    assert_eq!(encoding.bytes.as_ref(), expected.as_slice());
    assert_eq!(object.data(), expected);
    assert_eq!(object.oid(), target);

    let path = b"directory".to_vec();
    let estimated_bytes = estimated_directory_bytes(&path, &state);
    let provenance_bytes = estimated_tree_provenance_bytes(&state);
    let mut warm = WarmTree {
        directories: HashMap::from([(path.clone(), state)]),
        estimated_bytes,
        ..Default::default()
    };
    assert!(provenance_bytes >= encode_tree(&original).len());
    warm.forget_pack_provenance();
    assert_eq!(warm.estimated_bytes(), estimated_bytes - provenance_bytes);
    let mut objects = Vec::new();
    let mut bases = Vec::new();
    encode_tree_with_edits(
        &warm.directories[&path],
        &[edit],
        &mut objects,
        &mut bases,
        &PreparedAppends::default(),
    )
    .unwrap();
    assert!(bases.is_empty());
}

#[test]
fn generated_tree_anchor_refresh_phases_are_stable_and_bounded() {
    assert_eq!(
        generated_tree_anchor_reuse_limit(ObjectId::from([0; 20]), false),
        1
    );
    assert_eq!(
        generated_tree_anchor_reuse_limit(ObjectId::from([1; 20]), false),
        2
    );
    assert_eq!(
        generated_tree_anchor_reuse_limit(ObjectId::from([63; 20]), false),
        GENERATED_TREE_ANCHOR_REUSE_BATCHES
    );
    assert_eq!(
        generated_tree_anchor_reuse_limit(ObjectId::from([0; 20]), true),
        GENERATED_TREE_ANCHOR_REUSE_BATCHES
    );
}

#[test]
fn prepared_full_tree_becomes_the_identity_bound_warm_anchor() {
    use std::sync::atomic::AtomicBool;

    let temp = tempfile::tempdir().unwrap();
    let entries = vec![tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: BString::from("file"),
        oid: ObjectId::from([7; 20]),
    }];
    let object = GeneratedObject::new(Kind::Tree, encode_tree(&entries)).unwrap();
    let oid = object.oid();
    let state = DirectoryState {
        oid: Some(oid),
        entries: entries.clone(),
        encoding: TreeEncoding::new(&entries),
        delta_anchor: None,
        pending_object: Some(object.clone()),
        delta_ancestors: Vec::new(),
        generated_in_batch: true,
        append_only_since_anchor: false,
    };
    let path = Vec::new();
    let estimated_bytes = estimated_directory_bytes(&path, &state);
    let mut tree = WarmTree {
        directories: HashMap::from([(path.clone(), state)]),
        estimated_bytes,
        ..Default::default()
    };
    let limits = crab_git::incoming_pack::ReceiveLimits {
        max_pack_bytes: 1024 * 1024,
        max_objects: 10,
        max_object_bytes: 1024 * 1024,
        max_inflated_bytes: 1024 * 1024,
        max_delta_depth: 1,
    };
    let incoming = crab_git::incoming_pack::IncomingPack::from_verified_objects(
        [object],
        temp.path(),
        limits,
        || false,
    )
    .unwrap();
    let pack = incoming
        .prepare(temp.path(), limits.max_pack_bytes, &AtomicBool::new(false))
        .unwrap()
        .unwrap();

    tree.bind_prepared_pack(&pack).unwrap();

    let state = &tree.directories[&path];
    let anchor = state.delta_anchor.as_ref().unwrap();
    assert_eq!(anchor.object.oid(), oid);
    assert_eq!(anchor.object.data(), encode_tree(&entries));
    assert_eq!(anchor.reused_batches, 0);
    assert_eq!(
        anchor.reuse_limit,
        generated_tree_anchor_reuse_limit(oid, false)
    );
    assert!(state.pending_object.is_none());
    assert_eq!(
        tree.estimated_bytes,
        estimated_directory_bytes(&path, state)
    );
}

#[test]
fn warm_tree_delta_does_not_point_back_to_an_ancestor() {
    let original = vec![tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: BString::from("existing"),
        oid: ObjectId::from([1; 20]),
    }];
    let target_oid = object_id(Kind::Tree, &encode_tree(&original)).unwrap();
    let base_entries = vec![tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: BString::from("existing"),
        oid: ObjectId::from([9; 20]),
    }];
    let base_oid = object_id(Kind::Tree, &encode_tree(&base_entries)).unwrap();
    let state = DirectoryState {
        oid: Some(base_oid),
        entries: base_entries.clone(),
        encoding: TreeEncoding::new(&base_entries),
        delta_anchor: None,
        pending_object: None,
        delta_ancestors: vec![target_oid],
        generated_in_batch: true,
        append_only_since_anchor: false,
    };
    let edit = TreeEntryEdit {
        name: b"existing".to_vec(),
        replacement: Some(original[0].clone()),
    };
    let mut objects = Vec::new();
    let mut bases = Vec::new();

    let (oid, ancestors, _, _, append_only) = encode_tree_with_edits(
        &state,
        &[edit],
        &mut objects,
        &mut bases,
        &PreparedAppends::default(),
    )
    .unwrap();

    assert_eq!(oid, target_oid);
    assert!(!append_only);
    assert!(ancestors.is_empty());
    assert!(bases.is_empty());
}

#[test]
fn append_detection_rejects_replacements_in_git_tree_order() {
    let original = ["name", "name.ext"].map(|name| tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: name.into(),
        oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
    });
    for (name, kind, expected) in [
        ("z-added", Some(tree::EntryKind::Blob), true),
        ("z-added", Some(tree::EntryKind::Tree), true),
        ("earlier", Some(tree::EntryKind::Blob), false),
        ("name", Some(tree::EntryKind::Tree), false),
        ("name.ext", Some(tree::EntryKind::Blob), false),
        ("name", None, false),
    ] {
        let edit = TreeEntryEdit {
            name: name.as_bytes().to_vec(),
            replacement: kind.map(|kind| tree::Entry {
                mode: kind.into(),
                filename: name.into(),
                oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
            }),
        };
        assert_eq!(
            append_only_entries(&original, &[edit]).is_some(),
            expected,
            "{name}: {kind:?}"
        );
    }
}

#[test]
fn entry_lookup_preserves_git_tree_order_around_directories() {
    let mut entries = vec![
        tree::Entry {
            mode: tree::EntryKind::Tree.into(),
            filename: BString::from("name"),
            oid: ObjectId::empty_tree(gix_hash::Kind::Sha1),
        },
        tree::Entry {
            mode: tree::EntryKind::Blob.into(),
            filename: BString::from("name.ext"),
            oid: ObjectId::empty_blob(gix_hash::Kind::Sha1),
        },
    ];
    entries.sort();

    assert_eq!(
        find_entry(&entries, b"name").map(|entry| entry.mode.kind()),
        Some(tree::EntryKind::Tree)
    );
    assert!(find_entry(&entries, b"missing").is_none());
}

#[test]
fn multipart_completion_stays_outside_ordinary_batches() {
    let admission = WriteAdmission::default();
    let first = admission
        .enqueue("repo", "refs/heads/main", mutation(b"first", None))
        .unwrap();
    let planned = admission
        .enqueue(
            "repo",
            "refs/heads/main",
            mutation(b"planned", Some("upload")),
        )
        .unwrap();
    let last = admission
        .enqueue("repo", "refs/heads/main", mutation(b"last", None))
        .unwrap();
    assert!(Arc::ptr_eq(&first.queue, &planned.queue));
    assert!(Arc::ptr_eq(&first.queue, &last.queue));

    let ordinary = first.queue.take_batch().unwrap();
    assert_eq!(ordinary.len(), 1);
    assert!(ordinary[0].mutation.completion_plan().is_none());
    let completion = first.queue.take_batch().unwrap();
    assert_eq!(completion.len(), 1);
    assert!(completion[0].mutation.completion_plan().is_some());
    let trailing = first.queue.take_batch().unwrap();
    assert_eq!(trailing.len(), 1);
    assert!(trailing[0].mutation.completion_plan().is_none());
}

#[test]
fn warm_branch_state_is_reused_only_for_the_exact_tip() {
    let cache = BranchState::new(Arc::new(AtomicUsize::new(0)));
    let tip = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    let blob = ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let mut manifest = attributes::Manifest::default();
    manifest.update(
        "object".to_owned(),
        Some(attributes::ObjectAttributes::new(
            blob,
            "etag".to_owned(),
            0,
            0,
            attributes::PutAttributes::default(),
        )),
    );
    cache.store(Some(tip), None, manifest, WarmTree::default(), 0, None);

    assert!(
        cache
            .manifest(Some(tip))
            .unwrap()
            .object("object", blob)
            .is_some()
    );
    let state = cache.take(Some(tip)).unwrap();
    assert!(state.manifest.object("object", blob).is_some());
    cache.store(
        Some(tip),
        state.transaction,
        Arc::try_unwrap(state.manifest).unwrap(),
        state.tree,
        0,
        state.capsule_frontier,
    );
    assert!(cache.take(None).is_none());
}

#[test]
fn idle_branch_state_is_retained_below_memory_pressure() {
    let admission = WriteAdmission::default();
    let first = admission
        .enqueue("repo", "refs/heads/first", mutation(b"first", None))
        .unwrap();
    let first_queue = Arc::clone(&first.queue);
    drop(first);
    let tip = ObjectId::empty_tree(gix_hash::Kind::Sha1);
    first_queue.state.store(
        Some(tip),
        None,
        attributes::Manifest::default(),
        WarmTree::default(),
        0,
        None,
    );

    let second = admission
        .enqueue("repo", "refs/heads/second", mutation(b"second", None))
        .unwrap();

    assert!(first_queue.state.take(Some(tip)).is_some());
    drop(second);
}

#[tokio::test]
async fn known_partial_namespace_does_not_replay_history_before_git_listing() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    let tip = ObjectId::from([1; 20]);
    let queued = coordinator
        .admission
        .enqueue(
            &repository.config.name,
            "refs/heads/main",
            mutation(b"object", None),
        )
        .unwrap();
    queued.queue.state.store(
        Some(tip),
        None,
        attributes::Manifest::default(),
        WarmTree::default(),
        0,
        None,
    );
    // A cached partial namespace already proves that Git listing is needed.
    // Unreadable remote history must not delay that decision.
    repository
        .store
        .put_exact(
            &repository
                .layout
                .repo_path(&format!("s3/attributes/{tip}.json")),
            Bytes::from_static(b"unreadable history"),
        )
        .await
        .unwrap();
    let result = coordinator
        .complete_manifest(&repository, "refs/heads/main", tip)
        .await;
    drop(queued);
    coordinator.shutdown().await;
    runtime.shutdown().await;

    assert!(result.unwrap().is_none());
}

pub(super) async fn capsule_fixture() -> (
    Repository,
    Arc<crab_remote_git::RemoteGitRuntime>,
    CancellationToken,
) {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let prefix = "s3-capsule-test";
    let layout = crab_storage::StoreLayout::new(store.clone(), prefix.to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"a".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let repository = Repository::new(
        RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "repo".to_owned(),
            provider: crab_storage::StorageProviderKind::Local,
            bucket: "memory".to_owned(),
            prefix: prefix.to_owned(),
            default_branch: "main".to_owned(),
            members: vec![crate::RepositoryMember {
                principal: "user".to_owned(),
                access: RepositoryAccess::Write,
            }],
            protected_branches: vec![],
            git_blob_max_bytes: 1024 * 1024,
            max_active_multipart_uploads: 16,
            multipart_staging_bytes_per_upload: 50_000_000_000_000,
            multipart_upload_ttl_seconds: 604_800,
        },
        store,
    )
    .unwrap();
    (
        repository,
        Arc::new(crab_remote_git::RemoteGitRuntime::default()),
        CancellationToken::new(),
    )
}

async fn capsule_view(
    repository: &Repository,
) -> crab_read::capsule_protocol::CapsuleRepositoryView {
    crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap()
}

pub(super) async fn read(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &CancellationToken,
    path: &str,
) -> Bytes {
    let view = repository
        .read_views
        .current(
            repository,
            runtime,
            crab_remote_git::RepositoryOptions::default(),
            cancel,
        )
        .await
        .unwrap();
    let operation = view
        .remote()
        .operation(OperationKind::Repository, cancel)
        .await
        .unwrap();
    let snapshot = view.snapshot("refs/heads/main", &operation).await.unwrap();
    let blob = snapshot
        .read_blob(
            &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
            &operation,
        )
        .await
        .unwrap();
    operation.finish(Ok(())).await.unwrap();
    blob.bytes
}

async fn tip(
    repository: &Repository,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    cancel: &CancellationToken,
) -> ObjectId {
    repository
        .read_views
        .current(
            repository,
            runtime,
            crab_remote_git::RepositoryOptions::default(),
            cancel,
        )
        .await
        .unwrap()
        .remote()
        .refs()
        .entries
        .iter()
        .find(|reference| reference.name == "refs/heads/main")
        .unwrap()
        .target
}

pub(super) async fn coordinated_put(
    coordinator: &Coordinator,
    repository: &Repository,
    cancel: &CancellationToken,
    path: &str,
    body: &[u8],
) {
    coordinator
        .apply(
            repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
            Change::Put {
                bytes: Bytes::copy_from_slice(body),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::None,
            },
            "user",
            cancel,
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_repository_mutations_publish_and_read_without_v1_metadata() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );

    coordinated_put(&coordinator, &repository, &cancel, "first", b"one").await;
    coordinated_put(&coordinator, &repository, &cancel, "second", b"two").await;

    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "first").await,
        Bytes::from_static(b"one")
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "second").await,
        Bytes::from_static(b"two")
    );
    let root = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_view_from_root(
        &repository.layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    assert_eq!(view.ref_capsule_count("refs/heads/main"), 2);
    assert!(
        crab_remote::checkpoint::publish_capsule_checkpoint(
            &repository.layout,
            2,
            MAX_CAPSULE_READ_BYTES,
            &cancel,
        )
        .await
        .unwrap()
        .published
    );
    repository.invalidate_read_views().await;
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "second").await,
        Bytes::from_static(b"two")
    );
    let checkpointed = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    let layered = checkpointed.layered_checkpoint().unwrap();
    assert_eq!(layered.sources(), view.capsule_run_sources());
    assert_eq!(checkpointed.refs(), view.refs());
    assert_eq!(checkpointed.root().root().refs(), view.refs());
    assert_eq!(
        checkpointed.root().root().compacted_ref_transactions(),
        view.visible_ref_transactions()
    );
    assert_eq!(checkpointed.ref_capsule_count("refs/heads/main"), 0);
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "first").await,
        Bytes::from_static(b"one")
    );
    assert!(matches!(
        repository
            .store
            .head(&repository.layout.manifest_path())
            .await,
        Err(crab_storage::StorageError::NotFound { .. })
    ));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sustained_capsule_mutations_checkpoint_at_the_linked_history_limit() {
    checkpoint_at_linked_history_limit(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_capsule_writer_checkpoints_before_its_first_append() {
    checkpoint_at_linked_history_limit(true).await;
}

async fn checkpoint_at_linked_history_limit(cold: bool) {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.child_token(),
        Metrics::new().unwrap(),
    );
    // A slow background owner must never weaken foreground admission.
    let _blocked = Arc::clone(&coordinator.checkpoints.physical_permits)
        .acquire_owned()
        .await
        .unwrap();
    let path = crab_remote_git::GitPath::new(b"object".to_vec()).unwrap();
    for index in 0..FOREGROUND_CAPSULE_THRESHOLD {
        coordinator
            .apply(
                &repository,
                "refs/heads/main",
                &path,
                Change::Put {
                    bytes: Bytes::from(index.to_string()),
                    track_lfs: false,
                    attributes: Box::default(),
                    condition: PutCondition::None,
                },
                "user",
                &cancel,
            )
            .await
            .unwrap();
    }
    let before = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        before.ref_capsule_count("refs/heads/main"),
        FOREGROUND_CAPSULE_THRESHOLD
    );

    let coordinator = if cold {
        coordinator.shutdown().await;
        Coordinator::new(
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            cancel.child_token(),
            Metrics::new().unwrap(),
        )
    } else {
        coordinator
    };

    coordinator
        .apply(
            &repository,
            "refs/heads/main",
            &path,
            Change::Put {
                bytes: Bytes::from_static(b"after-checkpoint"),
                track_lfs: false,
                attributes: Box::default(),
                condition: PutCondition::None,
            },
            "user",
            &cancel,
        )
        .await
        .unwrap();

    if !cold {
        assert_eq!(
            runtime.snapshot().await.object_entries,
            0,
            "checkpointing an unchanged tip must retain logical write state without rereading Git objects"
        );
    }
    let after = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    let layered = after.layered_checkpoint().unwrap();
    // Five hundred linked leaves exceed the physical source limit. Consolidation
    // must preserve the complete pre-append object set across the new packs.
    assert!(layered.sources().len() < before.capsule_run_sources().len());
    let store = repository.layout.store();
    let visible = layered
        .visibility_reader(&repository.layout, MAX_CAPSULE_READ_BYTES)
        .unwrap()
        .unwrap();
    let index = visible.index(store).await.unwrap();
    // Checkpoints sort the dictionary, while incremental reads retain append ordinals.
    let mut expected = before
        .git_visibility_index()
        .await
        .unwrap()
        .objects()
        .to_vec();
    expected.sort_unstable();
    assert_eq!(index.objects(), expected);
    let members = visible.object_members(store, &expected).await.unwrap();
    assert!(members.iter().all(Option::is_some));
    assert_eq!(after.root().root().refs(), before.refs());
    assert_eq!(
        after.root().root().compacted_ref_transactions(),
        before.visible_ref_transactions()
    );
    assert_eq!(after.ref_capsule_count("refs/heads/main"), 1);
    assert_ne!(
        after.refs()["refs/heads/main"],
        before.refs()["refs/heads/main"]
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "object").await,
        Bytes::from_static(b"after-checkpoint")
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_frontier_bytes_trigger_checkpoint_before_the_count_window() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    let blocked = Arc::clone(&coordinator.checkpoints.physical_permits)
        .acquire_owned()
        .await
        .unwrap();
    for index in 0..40 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("object-{index}"),
            b"before",
        )
        .await;
    }
    let before = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    assert!(before.layered_checkpoint().is_none());
    assert_eq!(before.capsule_run_pointers().len(), 40);
    let physical_bytes = before
        .capsule_run_pointers()
        .iter()
        .map(crab_metadata::capsule_protocol::CapsulePointer::size)
        .sum::<u64>();
    assert_eq!(before.ref_frontier_bytes("refs/heads/main"), physical_bytes);
    let key = format!("{}\0refs/heads/main", repository.config.name);
    let queue = Arc::clone(&coordinator.admission.refs.lock().unwrap()[&key]);
    {
        let mut cached = queue.state.cached.lock().unwrap();
        let frontier = cached.as_mut().unwrap().capsule_frontier.as_mut().unwrap();
        assert_eq!(frontier.bytes, physical_bytes);
        // Simulate admission pressure without allocating a gigabyte. The
        // actual checkpoint still publishes and verifies these real runs.
        frontier.bytes = FOREGROUND_CAPSULE_BYTES;
    }
    coordinated_put(&coordinator, &repository, &cancel, "after", b"after").await;
    let after = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        after.layered_checkpoint().unwrap().sources(),
        before.capsule_run_sources()
    );
    assert_eq!(after.ref_capsule_count("refs/heads/main"), 1);

    // The write kept every pack. Its checkpoint queued their merge instead.
    drop(blocked);
    coordinator.checkpoints.wait_idle().await;
    let root = crab_metadata::capsule_protocol::load_root(&repository.layout)
        .await
        .unwrap();
    assert!(root.record().root().checkpoint().unwrap().pack_count() < 40);
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "object-0").await,
        Bytes::from_static(b"before")
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "after").await,
        Bytes::from_static(b"after")
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_rejects_warm_state_after_an_external_writer_advances_the_tip() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    for index in 0..FOREGROUND_CAPSULE_THRESHOLD {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("objects/item-{index:02}"),
            b"original",
        )
        .await;
    }
    let other = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&other, &repository, &cancel, "external", b"other writer").await;
    coordinated_put(&coordinator, &repository, &cancel, "after", b"new write").await;

    let external = read(&repository, Arc::clone(&runtime), &cancel, "external").await;
    let after = read(&repository, Arc::clone(&runtime), &cancel, "after").await;
    assert_eq!(
        (external.as_ref(), after.as_ref()),
        (b"other writer".as_slice(), b"new write".as_slice())
    );
    other.shutdown().await;
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capsule_warm_tree_deltas_survive_checkpoint_and_cold_reads() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    for index in 0..16 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("objects/item-{index:02}"),
            b"value",
        )
        .await;
    }
    let view = crab_read::capsule_protocol::open_view(
        &repository.layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: MAX_CAPSULE_READ_BYTES,
            max_frontier_bytes: MAX_CAPSULE_READ_BYTES,
        },
    )
    .await
    .unwrap();
    assert!(
        view.capsules()
            .iter()
            .flat_map(|capsule| capsule.git_packs())
            .any(|pack| !pack.external_delta_bases().is_empty()),
        "native warm writes repeat whole directory trees instead of declared cross-pack deltas"
    );
    let repacked = crab_remote::checkpoint::repack_capsule_repository_from_view(
        &repository.layout,
        &view,
        MAX_CAPSULE_READ_BYTES,
        &cancel,
    )
    .await
    .unwrap();
    assert!(repacked.work.published && repacked.work.pack_bytes_written > 0);
    let reader = Repository::new(repository.config.clone(), repository.store.clone()).unwrap();
    let cold_runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    for index in 0..16 {
        assert_eq!(
            read(
                &reader,
                Arc::clone(&cold_runtime),
                &cancel,
                &format!("objects/item-{index:02}")
            )
            .await,
            b"value".as_slice()
        );
    }
    cold_runtime.shutdown().await;
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn growing_directory_does_not_accumulate_stale_delta_payloads() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let metrics = Metrics::new().unwrap();
    let admission = crate::admission::Admission::new(8, cancel.clone(), metrics.clone());
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        metrics.clone(),
    );
    let mut windows = Vec::new();
    let mut previous = 0;
    for index in 0_u32..256 {
        let body = blake3::hash(&index.to_le_bytes());
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("objects/item-{index:06}"),
            body.as_bytes(),
        )
        .await;
        if (index + 1) % 64 == 0 {
            let packed: u64 = metrics
                .render(&admission)
                .lines()
                .find_map(|line| {
                    line.strip_prefix("crab_s3_gateway_mutation_generated_pack_bytes_total ")
                })
                .unwrap()
                .parse()
                .unwrap();
            windows.push(packed - previous);
            previous = packed;
        }
    }
    // Equal append cohorts must not keep retransmitting every entry added
    // since the first full tree. Measure real generated pack bytes.
    assert!(
        windows[3] <= windows[1] * 3 / 2,
        "generated pack bytes by cohort: {windows:?}"
    );
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn growing_directory_keeps_cross_batch_delta_reads_shallow() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    for index in 0..192 {
        let body = if index % 2 == 0 {
            b"even".as_slice()
        } else {
            b"odd".as_slice()
        };
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("objects/item-{index:06}"),
            body,
        )
        .await;
    }
    let options = crab_remote_git::RepositoryOptions::new(
        crab_remote_git::ObjectLimits {
            max_delta_depth: 1,
            ..Default::default()
        },
        crab_remote_git::OperationLimits::default(),
    )
    .unwrap();
    let cold = crate::repository::ReadViewCache::new();
    let view = cold
        .current(&repository, Arc::clone(&runtime), options, &cancel)
        .await
        .unwrap();
    let operation = view
        .remote()
        .operation(OperationKind::Repository, &cancel)
        .await
        .unwrap();
    let snapshot = view.snapshot("refs/heads/main", &operation).await.unwrap();
    for index in 0..192 {
        let path = crab_remote_git::GitPath::new(format!("objects/item-{index:06}")).unwrap();
        let blob = snapshot.read_blob(&path, &operation).await.unwrap();
        assert_eq!(blob.bytes, if index % 2 == 0 { "even" } else { "odd" });
    }
    operation.finish(Ok(())).await.unwrap();
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sustained_warm_directory_writes_publish_readable_bounded_cross_pack_deltas() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    for index in 0..16 {
        coordinated_put(
            &coordinator,
            &repository,
            &cancel,
            &format!("objects/item-{index:02}"),
            b"value",
        )
        .await;
    }
    assert_eq!(
        read(
            &repository,
            Arc::clone(&runtime),
            &cancel,
            "objects/item-15"
        )
        .await,
        "value"
    );

    let view = repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            &cancel,
        )
        .await
        .unwrap();
    let operation = view
        .remote()
        .operation(OperationKind::Repository, &cancel)
        .await
        .unwrap();
    let snapshot = view.snapshot("refs/heads/main", &operation).await.unwrap();
    let directory = snapshot
        .entry(
            &crab_remote_git::GitPath::new(b"objects".to_vec()).unwrap(),
            &operation,
        )
        .await
        .unwrap()
        .unwrap();
    let published = capsule_view(&repository).await;
    let capsule = published.capsules().last().unwrap();
    let pack = capsule.git_packs().first().unwrap();
    let pack_bytes = capsule.section_bytes(pack.pack_section()).unwrap();
    let index_bytes = capsule.section_bytes(pack.index_section()).unwrap();
    let reverse_bytes = capsule.section_bytes(pack.reverse_index_section()).unwrap();
    let files = tempfile::tempdir().unwrap();
    let index_path = files.path().join("pack.idx");
    let reverse_path = files.path().join("pack.rev");
    std::fs::write(&index_path, index_bytes).unwrap();
    std::fs::write(&reverse_path, reverse_bytes).unwrap();
    let mut locations =
        crab_git::PackLocationIter::open(&index_path, &reverse_path, pack_bytes.len() as u64)
            .unwrap();
    let location = locations
        .find_map(|location| {
            let location = location.unwrap();
            (location.oid == directory.oid).then_some(location)
        })
        .unwrap();
    let start = usize::try_from(location.pack_offset).unwrap();
    let end = usize::try_from(location.pack_offset + location.entry_len).unwrap();
    let entry =
        gix_pack::data::Entry::from_bytes(&pack_bytes[start..end], location.pack_offset, 20)
            .unwrap();
    let gix_pack::data::entry::Header::RefDelta { base_id } = entry.header else {
        panic!("warm broad-directory tree must use a cross-pack REF_DELTA")
    };
    let base = operation.read_object(base_id).await.unwrap();
    assert_eq!(base.kind, Kind::Tree);
    let target = operation.read_object(directory.oid).await.unwrap();
    assert_eq!(target.kind, Kind::Tree);
    assert_eq!(object_id(Kind::Tree, &target.data).unwrap(), directory.oid);
    operation.finish(Ok(())).await.unwrap();
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_initialize_branch_and_preserve_unrelated_files() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    for (path, body) in [("a.txt", "alpha"), ("nested/b.txt", "bravo")] {
        apply(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            "refs/heads/main",
            &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
            Change::Put {
                bytes: Bytes::copy_from_slice(body.as_bytes()),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::None,
            },
            "user",
            &cancel,
        )
        .await
        .unwrap();
    }
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "a.txt").await,
        "alpha"
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "nested/b.txt").await,
        "bravo"
    );
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &crab_remote_git::GitPath::new(b"a.txt".to_vec()).unwrap(),
        Change::Delete {
            condition: DeleteCondition::default(),
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "nested/b.txt").await,
        "bravo"
    );
    runtime.shutdown().await;
}

#[test]
fn literal_lfs_attribute_pattern_matches_only_the_exact_filename() {
    let directory = tempfile::tempdir().unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(directory.path())
        .status()
        .unwrap();
    let filename = "model [v1] #*?.bin";
    std::fs::write(
        directory.path().join(".gitattributes"),
        format!("{}\n", lfs_attributes_line(filename.as_bytes())),
    )
    .unwrap();

    let exact = std::process::Command::new("git")
        .args(["check-attr", "filter", "--", filename])
        .current_dir(directory.path())
        .output()
        .unwrap();
    let similar = std::process::Command::new("git")
        .args(["check-attr", "filter", "--", "model av1] #xx.bin"])
        .current_dir(directory.path())
        .output()
        .unwrap();
    let descendant = std::process::Command::new("git")
        .args(["check-attr", "filter", "--", &format!("deeper/{filename}")])
        .current_dir(directory.path())
        .output()
        .unwrap();

    assert_eq!(
        String::from_utf8(exact.stdout).unwrap(),
        format!("{filename}: filter: lfs\n")
    );
    assert_eq!(
        String::from_utf8(similar.stdout).unwrap(),
        "model av1] #xx.bin: filter: unspecified\n"
    );
    assert_eq!(
        String::from_utf8(descendant.stdout).unwrap(),
        format!("deeper/{filename}: filter: unspecified\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lfs_put_commits_a_same_directory_tracking_rule() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let attributes_path = crab_remote_git::GitPath::new(b"nested/.gitattributes".to_vec()).unwrap();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &attributes_path,
        Change::Put {
            bytes: Bytes::from_static(b"README.md text\n"),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let filename = "model [v1] #*?.bin";
    let path = crab_remote_git::GitPath::new(format!("nested/{filename}").into_bytes()).unwrap();
    let pointer = crab_git::LfsPointer {
        oid: [7; 32],
        size: 10 * 1024 * 1024,
        extensions: Vec::new(),
    }
    .serialize();
    let change = Change::Put {
        bytes: Bytes::from(pointer.clone()),
        track_lfs: true,
        attributes: Box::new(attributes::PutAttributes {
            logical_size: Some(10 * 1024 * 1024),
            ..Default::default()
        }),
        condition: PutCondition::None,
    };
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        change.clone(),
        "user",
        &cancel,
    )
    .await
    .unwrap();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        change,
        "user",
        &cancel,
    )
    .await
    .unwrap();

    let stored_attributes = read(
        &repository,
        Arc::clone(&runtime),
        &cancel,
        "nested/.gitattributes",
    )
    .await;
    assert_eq!(
        stored_attributes,
        format!(
            "README.md text\n{}\n",
            lfs_attributes_line(filename.as_bytes())
        )
    );
    let commit = tip(&repository, Arc::clone(&runtime), &cancel).await;
    let manifest = repository.attributes.load(commit).await.unwrap();
    let attributes_oid = object_id(Kind::Blob, &stored_attributes).unwrap();
    let attributes_etag = crate::gateway::md5_hex(&stored_attributes);
    assert!(manifest.is_complete());
    assert_eq!(
        manifest
            .object("nested/.gitattributes", attributes_oid)
            .map(|attributes| attributes.etag.as_str()),
        Some(attributes_etag.as_str())
    );
    assert_eq!(
        read(
            &repository,
            Arc::clone(&runtime),
            &cancel,
            &format!("nested/{filename}"),
        )
        .await,
        pointer
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn batched_lfs_puts_extend_the_generated_attribute_blob() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let metrics = Metrics::new().unwrap();
    let mutation = |name: &str, marker: u8| Mutation {
        path: crab_remote_git::GitPath::new(format!("nested/{name}").into_bytes()).unwrap(),
        change: Change::Put {
            bytes: Bytes::from(
                crab_git::LfsPointer {
                    oid: [marker; 32],
                    size: 10 * 1024 * 1024,
                    extensions: Vec::new(),
                }
                .serialize(),
            ),
            track_lfs: true,
            attributes: Box::new(attributes::PutAttributes {
                logical_size: Some(10 * 1024 * 1024),
                ..Default::default()
            }),
            condition: PutCondition::None,
        },
        principal: "user".to_owned(),
    };
    let results = apply_batch_admitted(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        vec![mutation("first.bin", 1), mutation("second.bin", 2)],
        ApplyRequest {
            branch: "refs/heads/main",
            plan_id: None,
            metrics: &metrics,
            state: None,
            checkpoints: None,
        },
        &cancel,
    )
    .await
    .unwrap();
    assert!(results.iter().all(Result::is_ok));

    let stored = read(
        &repository,
        Arc::clone(&runtime),
        &cancel,
        "nested/.gitattributes",
    )
    .await;
    assert_eq!(
        stored,
        format!(
            "{}\n{}\n",
            lfs_attributes_line(b"first.bin"),
            lfs_attributes_line(b"second.bin")
        )
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lfs_put_rejects_pointer_backed_attributes() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let attributes_path = crab_remote_git::GitPath::new(b"nested/.gitattributes".to_vec()).unwrap();
    let attributes_pointer = crab_git::LfsPointer {
        oid: [3; 32],
        size: 1,
        extensions: Vec::new(),
    }
    .serialize();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &attributes_path,
        Change::Put {
            bytes: Bytes::from(attributes_pointer),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();

    let result = apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &crab_remote_git::GitPath::new(b"nested/object.bin".to_vec()).unwrap(),
        Change::Put {
            bytes: Bytes::from_static(b"pointer"),
            track_lfs: true,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await;

    assert!(matches!(result, Err(Error::InvalidAttributes)));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_multipart_completion_retry_uses_the_v2_receipt() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"object.bin".to_vec()).unwrap();
    let change = Change::Put {
        bytes: Bytes::from_static(b"multipart content"),
        track_lfs: false,
        attributes: Box::new(attributes::PutAttributes {
            etag_override: Some("multipart-etag-1".to_owned()),
            completion_upload_id: Some("upload-id".to_owned()),
            ..Default::default()
        }),
        condition: PutCondition::None,
    };
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        change.clone(),
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let first = tip(&repository, Arc::clone(&runtime), &cancel).await;
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Put {
            bytes: Bytes::from_static(b"newer content"),
            track_lfs: false,
            attributes: Box::default(),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let overwritten = tip(&repository, Arc::clone(&runtime), &cancel).await;
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        change,
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let recovered = tip(&repository, Arc::clone(&runtime), &cancel).await;
    let plan_id = crate::multipart::publication_plan_id("upload-id");

    assert!(first != overwritten && recovered == overwritten);
    assert!(
        crab_metadata::capsule_protocol::resolve_capsule_plan_receipt(
            &repository.store,
            &repository.layout,
            &plan_id,
        )
        .await
        .unwrap()
        .is_some()
    );
    assert!(
        crab_metadata::plan_receipt::resolve_plan_receipt(
            &repository.store,
            &repository.layout,
            &plan_id,
        )
        .await
        .unwrap()
        .is_none()
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attribute_only_mutation_preserves_object_bytes() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"object.bin".to_vec()).unwrap();
    let bytes = Bytes::from_static(b"stable content");
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Put {
            bytes: bytes.clone(),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let oid = object_id(Kind::Blob, &bytes).unwrap();
    let mut tags = BTreeMap::new();
    tags.insert("project".to_owned(), "crab".to_owned());
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Attributes {
            expected: oid,
            attributes: Box::new(attributes::PutAttributes {
                etag_override: Some(crate::gateway::md5_hex(&bytes)),
                logical_size: Some(bytes.len() as u64),
                tags,
                ..Default::default()
            }),
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();

    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "object.bin").await,
        bytes
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn if_match_rejects_a_stale_object_identity() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"manifest".to_vec()).unwrap();
    let put = |bytes, condition| {
        apply(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            "refs/heads/main",
            &path,
            Change::Put {
                bytes,
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition,
            },
            "user",
            &cancel,
        )
    };
    put(Bytes::from_static(b"first"), PutCondition::None)
        .await
        .unwrap();
    let first_oid = object_id(Kind::Blob, b"first").unwrap();
    put(
        Bytes::from_static(b"second"),
        PutCondition::IfMatch {
            object: first_oid,
            etag: crate::gateway::md5_hex(b"first"),
            attributes_present: true,
        },
    )
    .await
    .unwrap();
    let stale = put(
        Bytes::from_static(b"third"),
        PutCondition::IfMatch {
            object: first_oid,
            etag: crate::gateway::md5_hex(b"first"),
            attributes_present: true,
        },
    )
    .await;

    assert!(matches!(stale, Err(Error::PreconditionFailed)));
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "manifest").await,
        "second"
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn if_match_rejects_a_stale_etag_for_unchanged_bytes() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"manifest".to_vec()).unwrap();
    let bytes = Bytes::from_static(b"same bytes");
    let oid = object_id(Kind::Blob, &bytes).unwrap();
    let apply_with = |etag: &str, condition| {
        apply(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            "refs/heads/main",
            &path,
            Change::Put {
                bytes: bytes.clone(),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes {
                    etag_override: Some(etag.to_owned()),
                    ..Default::default()
                }),
                condition,
            },
            "user",
            &cancel,
        )
    };
    apply_with("first-etag", PutCondition::None).await.unwrap();
    apply_with("replacement-etag", PutCondition::None)
        .await
        .unwrap();

    let stale = apply_with(
        "third-etag",
        PutCondition::IfMatch {
            object: oid,
            etag: "first-etag".to_owned(),
            attributes_present: true,
        },
    )
    .await;

    assert!(matches!(stale, Err(Error::PreconditionFailed)));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn if_none_match_wildcard_preserves_an_existing_object() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"manifest".to_vec()).unwrap();
    let put = |bytes, condition| {
        apply(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            "refs/heads/main",
            &path,
            Change::Put {
                bytes,
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition,
            },
            "user",
            &cancel,
        )
    };
    put(Bytes::from_static(b"first"), PutCondition::IfNoneMatchAny)
        .await
        .unwrap();
    let result = put(
        Bytes::from_static(b"replacement"),
        PutCondition::IfNoneMatchAny,
    )
    .await;

    assert!(matches!(result, Err(Error::PreconditionFailed)));
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "manifest").await,
        "first"
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cold_write_batch_preserves_each_requests_read_budget() {
    for (batch_size, max_entries, directories) in [
        (1, 128, [0, 1, 2, 3]),
        (4, 128, [0, 1, 2, 3]),
        (4, 32, [0, 4, 2, 5]),
    ] {
        let (repository, runtime, cancel) = capsule_fixture().await;
        let metrics = Metrics::new().unwrap();
        let mutation = |directory, entry| Mutation {
            path: crab_remote_git::GitPath::new(format!("directory-{directory}/entry-{entry:03}"))
                .unwrap(),
            change: Change::Put {
                bytes: Bytes::from_static(b"value"),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::None,
            },
            principal: "user".to_owned(),
        };
        let setup = (0..4)
            .flat_map(|directory| (0..32).map(move |entry| mutation(directory, entry)))
            .collect();
        let request = || ApplyRequest {
            branch: "refs/heads/main",
            plan_id: None,
            metrics: &metrics,
            state: None,
            checkpoints: None,
        };
        let seeded = apply_batch_admitted(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            setup,
            request(),
            &cancel,
        )
        .await
        .unwrap();
        assert!(seeded.iter().all(Result::is_ok), "seed: {seeded:?}");
        let options = crab_remote_git::RepositoryOptions::new(
            Default::default(),
            crab_remote_git::OperationLimits {
                max_entries,
                ..Default::default()
            },
        )
        .unwrap();
        let mut results = Vec::new();
        for directories in directories.chunks(batch_size) {
            results.extend(
                apply_batch_admitted(
                    &repository,
                    Arc::clone(&runtime),
                    options,
                    directories
                        .iter()
                        .map(|directory| mutation(*directory, 32))
                        .collect(),
                    request(),
                    &cancel,
                )
                .await
                .unwrap(),
            );
        }
        let tip = tip(&repository, Arc::clone(&runtime), &cancel).await;
        let manifest = repository.attributes.load(tip).await.unwrap();
        let oid = object_id(Kind::Blob, b"value").unwrap();
        let published = directories.map(|directory| {
            manifest
                .object(&format!("directory-{directory}/entry-032"), oid)
                .is_some()
        });
        let admitted = directories.map(|directory| max_entries == 128 || directory >= 4);
        runtime.shutdown().await;
        assert!(
            results.iter().zip(admitted).all(|(result, admitted)| {
                if admitted {
                    result.is_ok()
                } else {
                    matches!(
                        result,
                        Err(Error::Remote(crab_remote_git::Error::LimitExceeded {
                            limit: "entries",
                            maximum: 32,
                            ..
                        }))
                    )
                }
            }),
            "batch size {batch_size}, limit {max_entries}: {results:?}"
        );
        assert_eq!(published, admitted);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_conditions_observe_prior_successes_in_fifo_order() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"manifest".to_vec()).unwrap();
    let mutation = |bytes, condition| Mutation {
        path: path.clone(),
        change: Change::Put {
            bytes,
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition,
        },
        principal: "user".to_owned(),
    };
    let first = object_id(Kind::Blob, b"first").unwrap();
    let metrics = Metrics::new().unwrap();
    let results = apply_batch_admitted(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        vec![
            mutation(Bytes::from_static(b"first"), PutCondition::IfNoneMatchAny),
            mutation(
                Bytes::from_static(b"rejected"),
                PutCondition::IfNoneMatchAny,
            ),
            mutation(
                Bytes::from_static(b"third"),
                PutCondition::IfMatch {
                    object: first,
                    etag: crate::gateway::md5_hex(b"first"),
                    attributes_present: true,
                },
            ),
        ],
        ApplyRequest {
            branch: "refs/heads/main",
            plan_id: None,
            metrics: &metrics,
            state: None,
            checkpoints: None,
        },
        &cancel,
    )
    .await
    .unwrap();

    assert!(results[0].is_ok());
    assert!(matches!(&results[1], Err(Error::PreconditionFailed)));
    assert!(results[2].is_ok());
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "manifest").await,
        "third"
    );
    let published = capsule_view(&repository).await;
    assert_eq!(published.capsules().len(), 1);
    assert_eq!(published.capsules()[0].git_packs().len(), 1);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conditional_delete_rejects_a_missing_object() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"missing".to_vec()).unwrap();
    let result = apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Delete {
            condition: DeleteCondition::IfMatch {
                object: object_id(Kind::Blob, b"missing").unwrap(),
                etag: crate::gateway::md5_hex(b"missing"),
                attributes_present: false,
                missing: MissingDeleteResult::PreconditionFailed,
            },
        },
        "user",
        &cancel,
    )
    .await;

    assert!(matches!(result, Err(Error::PreconditionFailed)));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conditional_multi_delete_reports_a_missing_object() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"missing".to_vec()).unwrap();
    let result = apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Delete {
            condition: DeleteCondition::IfMatchAny {
                missing: MissingDeleteResult::NotFound,
            },
        },
        "user",
        &cancel,
    )
    .await;

    assert!(matches!(result, Err(Error::ConditionalTargetMissing)));
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conditional_delete_rejects_a_replaced_object() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let path = crab_remote_git::GitPath::new(b"manifest".to_vec()).unwrap();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Put {
            bytes: Bytes::from_static(b"first"),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let first = object_id(Kind::Blob, b"first").unwrap();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Put {
            bytes: Bytes::from_static(b"second"),
            track_lfs: false,
            attributes: Box::new(attributes::PutAttributes::default()),
            condition: PutCondition::None,
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    let stale = apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Delete {
            condition: DeleteCondition::IfMatch {
                object: first,
                etag: crate::gateway::md5_hex(b"first"),
                attributes_present: false,
                missing: MissingDeleteResult::PreconditionFailed,
            },
        },
        "user",
        &cancel,
    )
    .await;
    assert!(matches!(stale, Err(Error::PreconditionFailed)));
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "manifest").await,
        "second"
    );

    let second = object_id(Kind::Blob, b"second").unwrap();
    apply(
        &repository,
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        "refs/heads/main",
        &path,
        Change::Delete {
            condition: DeleteCondition::IfMatch {
                object: second,
                etag: crate::gateway::md5_hex(b"second"),
                attributes_present: false,
                missing: MissingDeleteResult::PreconditionFailed,
            },
        },
        "user",
        &cancel,
    )
    .await
    .unwrap();
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_ref_writes_share_one_pack_and_keep_one_commit_each() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let repository = Arc::new(repository);
    let blocker = PushLock::acquire_internal(
        repository.store.inner(),
        repository.layout.repo_prefix(),
        GIT_OBJECT_LOCATOR_RESOURCE,
        LOCK_TTL,
    )
    .await
    .unwrap();
    let coordinator = Arc::new(Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    ));
    let start = Arc::new(tokio::sync::Barrier::new(9));
    let mut writes = tokio::task::JoinSet::new();
    for index in 0..8 {
        let repository = Arc::clone(&repository);
        let coordinator = Arc::clone(&coordinator);
        let cancel = cancel.clone();
        let start = Arc::clone(&start);
        writes.spawn(async move {
            start.wait().await;
            let path = format!("queued/{index}.txt");
            coordinator
                .apply(
                    &repository,
                    "refs/heads/main",
                    &crab_remote_git::GitPath::new(path.into_bytes()).unwrap(),
                    Change::Put {
                        bytes: Bytes::from(format!("value-{index}")),
                        track_lfs: false,
                        attributes: Box::new(attributes::PutAttributes::default()),
                        condition: PutCondition::None,
                    },
                    "user",
                    &cancel,
                )
                .await
        });
    }
    start.wait().await;
    while let Some(result) = writes.join_next().await {
        result.unwrap().unwrap();
    }
    let published = capsule_view(&repository).await;
    assert_eq!(published.capsules().len(), 1);
    let capsule = &published.capsules()[0];
    assert_eq!(capsule.transaction().unwrap().edits().len(), 1);
    assert_eq!(capsule.git_packs().len(), 1);

    let view = repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            &cancel,
        )
        .await
        .unwrap();
    let tip = view.remote().refs().find("refs/heads/main").unwrap().target;
    let operation = view
        .remote()
        .operation(OperationKind::Repository, &cancel)
        .await
        .unwrap();
    let snapshot = view
        .remote()
        .snapshot(&crab_remote_git::Revision::Commit(tip), &operation)
        .await
        .unwrap();
    let history = snapshot
        .history(
            crab_remote_git::HistoryTraversal::FirstParent,
            &crab_remote_git::PageRequest::new(16, None).unwrap(),
            &operation,
        )
        .await
        .unwrap();
    assert_eq!(history.items.len(), 8);
    operation.finish(Ok(())).await.unwrap();
    blocker.release().await.unwrap();

    for index in 0..8 {
        assert_eq!(
            read(
                &repository,
                Arc::clone(&runtime),
                &cancel,
                &format!("queued/{index}.txt"),
            )
            .await,
            format!("value-{index}")
        );
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fence_burst_preserves_batch_transactions_and_commit_history() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let blocker = PushLock::acquire_internal(
        repository.store.inner(),
        repository.layout.repo_prefix(),
        GIT_OBJECT_LOCATOR_RESOURCE,
        LOCK_TTL,
    )
    .await
    .unwrap();
    let metrics = Metrics::new().unwrap();
    let coordinator = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        metrics.clone(),
    );
    let mut queued = Vec::new();
    for index in 0..40 {
        let path = format!("burst/{index}.txt");
        queued.push(
            coordinator
                .admission
                .enqueue(
                    &repository.config.name,
                    "refs/heads/main",
                    mutation(path.as_bytes(), None),
                )
                .unwrap(),
        );
    }
    let queue = Arc::clone(&queued[0].queue);
    let first = queue.take_batch().unwrap();
    assert_eq!(first.len(), MAX_MUTATIONS_PER_BATCH);

    repository.maintenance.begin();
    Coordinator::apply_batch(
        &repository,
        BatchContext {
            runtime: Arc::clone(&runtime),
            options: crab_remote_git::RepositoryOptions::default(),
            checkpoints: Arc::clone(&coordinator.checkpoints),
            tasks: coordinator.tasks.clone(),
            metrics: metrics.clone(),
        },
        "refs/heads/main",
        &queue,
        first,
        &cancel,
    )
    .await;
    for mut queued in queued {
        (&mut queued.result).await.unwrap().unwrap();
    }

    let published = capsule_view(&repository).await;
    assert_eq!(
        (
            published.capsules().len(),
            repository.maintenance.current_epoch()
        ),
        (2, 2)
    );
    assert_eq!(
        published
            .capsules()
            .iter()
            .map(|capsule| capsule.git_packs().len())
            .sum::<usize>(),
        2
    );

    let view = repository
        .read_views
        .current(
            &repository,
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            &cancel,
        )
        .await
        .unwrap();
    let tip = view.remote().refs().find("refs/heads/main").unwrap().target;
    let operation = view
        .remote()
        .operation(OperationKind::Repository, &cancel)
        .await
        .unwrap();
    let snapshot = view
        .remote()
        .snapshot(&crab_remote_git::Revision::Commit(tip), &operation)
        .await
        .unwrap();
    let history = snapshot
        .history(
            crab_remote_git::HistoryTraversal::FirstParent,
            &crab_remote_git::PageRequest::new(64, None).unwrap(),
            &operation,
        )
        .await
        .unwrap();
    assert_eq!(history.items.len(), 40);
    operation.finish(Ok(())).await.unwrap();

    let admission = crate::admission::Admission::new(8, cancel.clone(), metrics.clone());
    let body = metrics.render(&admission);
    assert!(body.contains("crab_s3_gateway_mutation_fence_bursts_total 1"));
    assert!(body.contains("crab_s3_gateway_mutation_fence_burst_batches_total 2"));

    blocker.release().await.unwrap();
    coordinator.shutdown().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admitted_batch_survives_all_callers_being_dropped() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let repository = Arc::new(repository);
    let lock = PushLock::acquire_ref(
        repository.store.inner(),
        repository.layout.repo_prefix(),
        "refs/heads/main",
        LOCK_TTL,
    )
    .await
    .unwrap();
    let coordinator = Arc::new(Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    ));
    let mut callers = Vec::new();
    for index in 0..2 {
        let repository = Arc::clone(&repository);
        let coordinator = Arc::clone(&coordinator);
        let cancel = cancel.clone();
        callers.push(tokio::spawn(async move {
            coordinated_put(
                &coordinator,
                &repository,
                &cancel,
                &format!("detached/{index}.txt"),
                b"durable",
            )
            .await;
        }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    for caller in callers {
        caller.abort();
    }
    lock.release().await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let published = capsule_view(&repository).await;
            if published.capsules().len() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "detached/0.txt").await,
        "durable"
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "detached/1.txt").await,
        "durable"
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_coordinators_reprepare_against_the_winning_tip() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let repository = Arc::new(repository);
    let first = Arc::new(Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    ));
    let second = Arc::new(Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    ));
    let start = Arc::new(tokio::sync::Barrier::new(3));
    let mut writes = tokio::task::JoinSet::new();
    for (coordinator, path, bytes) in [
        (first, "first.txt", Bytes::from_static(b"first")),
        (second, "second.txt", Bytes::from_static(b"second")),
    ] {
        let repository = Arc::clone(&repository);
        let cancel = cancel.clone();
        let start = Arc::clone(&start);
        writes.spawn(async move {
            start.wait().await;
            coordinator
                .apply(
                    &repository,
                    "refs/heads/main",
                    &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
                    Change::Put {
                        bytes,
                        track_lfs: false,
                        attributes: Box::new(attributes::PutAttributes::default()),
                        condition: PutCondition::None,
                    },
                    "user",
                    &cancel,
                )
                .await
        });
    }
    start.wait().await;
    while let Some(result) = writes.join_next().await {
        result.unwrap().unwrap();
    }

    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "first.txt").await,
        "first"
    );
    assert_eq!(
        read(&repository, Arc::clone(&runtime), &cancel, "second.txt").await,
        "second"
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn warm_precondition_failure_revalidates_the_object_store_ref() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let local = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    let competing = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    coordinated_put(&local, &repository, &cancel, "seed.txt", b"seed").await;
    coordinated_put(
        &competing,
        &repository,
        &cancel,
        "created-elsewhere.txt",
        b"winner",
    )
    .await;

    let result = local
        .apply(
            &repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(b"created-elsewhere.txt".to_vec()).unwrap(),
            Change::Put {
                bytes: Bytes::from_static(b"loser"),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::IfNoneMatchAny,
            },
            "user",
            &cancel,
        )
        .await;

    assert!(matches!(result, Err(Error::PreconditionFailed)));
    assert_eq!(
        read(
            &repository,
            Arc::clone(&runtime),
            &cancel,
            "created-elsewhere.txt",
        )
        .await,
        "winner"
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_commit_persists_only_its_path_attribute_delta() {
    let (repository, runtime, cancel) = capsule_fixture().await;
    let first = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    first
        .apply(
            &repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(b"first.txt".to_vec()).unwrap(),
            Change::Put {
                bytes: Bytes::from_static(b"first.txt"),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::None,
            },
            "user",
            &cancel,
        )
        .await
        .unwrap();
    first.checkpoints.wait_idle().await;
    let first_commit = tip(&repository, Arc::clone(&runtime), &cancel).await;
    let first_manifest = repository.attributes.load(first_commit).await.unwrap();
    let stale = attributes::prepare_checkpoint("refs/heads/main", first_commit, &first_manifest)
        .unwrap()
        .unwrap();

    let second = Coordinator::new(
        Arc::clone(&runtime),
        crab_remote_git::RepositoryOptions::default(),
        cancel.clone(),
        Metrics::new().unwrap(),
    );
    second
        .apply(
            &repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(b"second.txt".to_vec()).unwrap(),
            Change::Put {
                bytes: Bytes::from_static(b"second.txt"),
                track_lfs: false,
                attributes: Box::new(attributes::PutAttributes::default()),
                condition: PutCondition::None,
            },
            "user",
            &cancel,
        )
        .await
        .unwrap();
    second.checkpoints.wait_idle().await;
    let commit = tip(&repository, Arc::clone(&runtime), &cancel).await;
    let path = repository
        .layout
        .repo_path(&format!("s3/attributes/{commit}.json"));
    let (bytes, _) = repository.store.get_with_etag(&path).await.unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(stored["version"], 2);
    assert_eq!(stored["checkpoint"], true);
    assert!(stored.get("checkpoint_parent").is_none());
    assert!(stored.get("objects").is_none());
    assert_eq!(stored["changes"].as_object().unwrap().len(), 1);
    assert!(stored["changes"].get("second.txt").is_some());
    let checkpoint_slot = stored["checkpoint_slot"].as_str().unwrap();
    let checkpoint = repository.layout.repo_path(&format!(
        "s3/attribute-checkpoints/branches/{checkpoint_slot}.json"
    ));
    repository.store.head(&checkpoint).await.unwrap();

    let manifest = repository.attributes.load(commit).await.unwrap();
    let current = attributes::prepare_checkpoint("refs/heads/main", commit, &manifest)
        .unwrap()
        .unwrap();
    repository
        .store
        .put_overwrite(&checkpoint, stale.bytes())
        .await
        .unwrap();
    // A new reader proves physical checkpoint fallback rather than reusing
    // the immutable logical manifest already cached for this commit.
    let fallback = attributes::Cache::new(repository.layout.clone())
        .load(commit)
        .await
        .unwrap();
    for path in ["first.txt", "second.txt"] {
        let oid = object_id(Kind::Blob, path.as_bytes()).unwrap();
        assert!(fallback.object(path, oid).is_some());
    }
    assert!(
        attributes::publish_checkpoint(&repository, &current)
            .await
            .unwrap()
    );
    assert!(
        !attributes::publish_checkpoint(&repository, &stale)
            .await
            .unwrap()
    );

    let parent = stored["parent"].as_str().unwrap();
    let parent_delta = repository
        .layout
        .repo_path(&format!("s3/attributes/{parent}.json"));
    repository.store.delete(&parent_delta).await.unwrap();

    let manifest = attributes::Cache::new(repository.layout.clone())
        .load(commit)
        .await
        .unwrap();
    for path in ["first.txt", "second.txt"] {
        let oid = object_id(Kind::Blob, path.as_bytes()).unwrap();
        assert!(manifest.object(path, oid).is_some());
    }
    runtime.shutdown().await;
}
