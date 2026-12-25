use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn acknowledged_branch_survives_source_deletion() {
    branch_survives_source_deletion(layout().await.0, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_branch_survives_source_deletion_before_commit() {
    branch_survives_source_deletion(layout().await.0, true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires CRAB_E2E_FLAT_BUCKET and explicit scratch S3 credentials"]
async fn live_branch_survives_source_deletion_and_source_removal() {
    let bucket = std::env::var("CRAB_E2E_FLAT_BUCKET").expect("explicit scratch bucket required");
    let store =
        crab_storage::build_static_env_store(&bucket, crab_storage::StorageProviderKind::S3)
            .unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for before_commit in [false, true] {
        let prefix = format!("ref-lifetime/{nonce}/{before_commit}");
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.clone(),
            format!("{prefix}/repo"),
            format!("{prefix}/global"),
        );
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        branch_survives_source_deletion(layout, before_commit).await;
    }
}

async fn branch_survives_source_deletion(
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    delete_before_commit: bool,
) {
    use crab_metadata::capsule_protocol::{CapsuleRefEdit, CapsuleTransaction};
    use crab_remote::prepare::CapsuleCommitOutcome;
    let cancel = CancellationToken::new();
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &cancel)
        .await
        .unwrap();
    let committed = artifacts
        .commit(None, std::time::Duration::from_secs(60), &cancel)
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    assert!(matches!(
        committed.unwrap(),
        CapsuleCommitOutcome::Committed { .. }
    ));
    let tip = gix_hash::ObjectId::from_hex(
        String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .as_bytes(),
    )
    .unwrap();
    let mut expected_objects = String::from_utf8(git(
        directory.path(),
        &["rev-list", "--objects", "--no-object-names", "HEAD"],
    ))
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    expected_objects.sort_unstable();
    let expected_bodies = expected_objects
        .iter()
        .map(|oid| {
            let kind = String::from_utf8(git(directory.path(), &["cat-file", "-t", oid])).unwrap();
            (
                gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap(),
                git(directory.path(), &["cat-file", kind.trim(), oid]),
            )
        })
        .collect::<Vec<_>>();
    let crab_git::pointer_detect::PointerKind::Crab(pointer) = crab_git::pointer_detect::classify(
        &std::fs::read(directory.path().join("model.bin")).unwrap(),
    ) else {
        panic!("fixture pointer");
    };
    let borrowed = "refs/heads/borrowed";
    let (prepared, view, runtime, leases) =
        prepare_update(&layout, directory.path(), None, borrowed, Some(tip)).await;
    let edit = CapsuleRefEdit::new(
        borrowed,
        None,
        Some(tip.to_string()),
        prepared
            .plan()
            .peeled()
            .get(borrowed)
            .map(ToString::to_string),
    );
    let (plan, expected_borrow) = (0..256)
        .find_map(|i| {
            let plan = blake3::hash(format!("borrow-lifetime:{i}").as_bytes())
                .to_hex()
                .to_string();
            let transaction = CapsuleTransaction::for_plan(
                view.root_snapshot().record().digest(),
                &plan,
                vec![edit.clone()],
            )
            .unwrap();
            let id = transaction.id().unwrap();
            (id.as_bytes()[0] >= b'8').then_some((plan, id))
        })
        .unwrap();
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &cancel)
        .await
        .unwrap();
    if delete_before_commit {
        delete_source(&layout, directory.path(), tip, &expected_borrow).await;
    }
    let committed = artifacts
        .commit(Some(&plan), std::time::Duration::from_secs(60), &cancel)
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    let CapsuleCommitOutcome::Committed { transaction_id } = committed.unwrap() else {
        panic!("borrowed ref publication must have a proven terminal outcome");
    };
    assert_eq!(transaction_id, expected_borrow);
    assert_eq!(
        committed_evidence(&layout, borrowed).await,
        (true, None, expected_objects.clone()),
    );
    if !delete_before_commit {
        delete_source(&layout, directory.path(), tip, &expected_borrow).await;
    }
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    std::fs::remove_dir_all(directory.path()).unwrap();
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: LIMIT,
        max_frontier_bytes: LIMIT,
    };
    for mode in ["full", "control", "paged"] {
        let view = match mode {
            "full" => {
                crab_read::capsule_protocol::open_view_from_root(&layout, root.clone(), limits)
                    .await
            }
            "control" => {
                crab_read::capsule_protocol::open_view_from_root_with_metadata(
                    &layout,
                    root.clone(),
                    limits,
                )
                .await
            }
            _ => {
                crab_read::capsule_protocol::open_git_view_from_root(&layout, root.clone(), limits)
                    .await
            }
        }
        .unwrap_or_else(|error| panic!("acknowledged state must reopen through {mode}: {error}"));
        let index = view.git_visibility_index().await.unwrap();
        assert_eq!(
            (
                view.refs().get(borrowed).map(String::as_str),
                view.refs().contains_key("refs/heads/main"),
                index.objects_for_ref(borrowed)
            ),
            (
                Some(tip.to_string().as_str()),
                false,
                Some(expected_objects.clone())
            ),
        );
        let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
        let repository = view
            .git_repository_from_store(
                layout.clone(),
                crab_remote_git::RepositoryIdentity::new("qualification", "branch", 1).unwrap(),
                runtime.clone(),
                crab_remote_git::RepositoryOptions::default(),
                LIMIT,
                &cancel,
                None,
            )
            .await
            .unwrap();
        let operation = repository
            .operation(crab_remote_git::OperationKind::Repository, &cancel)
            .await
            .unwrap();
        let oids = expected_bodies
            .iter()
            .map(|(oid, _)| *oid)
            .collect::<Vec<_>>();
        let result = operation.read_objects(&oids).await;
        let result = operation.finish(result).await;
        runtime.shutdown().await;
        assert_eq!(
            result
                .unwrap()
                .into_iter()
                .map(|object| (object.oid, object.data.to_vec()))
                .collect::<Vec<_>>(),
            expected_bodies,
            "cold {mode} object bytes after source removal",
        );
        let catalog = view.pointer_catalog().await.unwrap();
        let file_hash = crab_xet::hash::merkle_hex_from_bytes(&pointer.file_hash);
        let shard = MerkleHash::from_hex(catalog.files()[&file_hash].shard_hash()).unwrap();
        crab_read::pointer_proof::verify_crab_pointer(
            &layout,
            &pointer,
            shard,
            proof_limits().content,
            &cancel,
        )
        .await
        .unwrap();
    }
}

async fn delete_source(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    tip: gix_hash::ObjectId,
    expected_borrow: &str,
) {
    use crab_metadata::capsule_protocol::{CapsuleRefEdit, CapsuleTransaction};
    use crab_remote::prepare::CapsuleCommitOutcome;
    let cancel = CancellationToken::new();
    let (prepared, view, runtime, leases) =
        prepare_update(layout, directory, None, "refs/heads/main", None).await;
    let edit = CapsuleRefEdit::new("refs/heads/main", Some(tip.to_string()), None, None);
    // Reviewed plans provide stable transaction identities without a runtime
    // nonce hook. Force deletion ahead of borrowing in canonical ID order.
    let (plan, expected_delete) = (0..256)
        .find_map(|i| {
            let plan = blake3::hash(format!("delete-lifetime:{i}").as_bytes())
                .to_hex()
                .to_string();
            let transaction = CapsuleTransaction::for_plan(
                view.root_snapshot().record().digest(),
                &plan,
                vec![edit.clone()],
            )
            .unwrap();
            let id = transaction.id().unwrap();
            (id.as_str() < expected_borrow).then_some((plan, id))
        })
        .unwrap();
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &cancel)
        .await
        .unwrap();
    let committed = artifacts
        .commit(Some(&plan), std::time::Duration::from_secs(60), &cancel)
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    let CapsuleCommitOutcome::Committed { transaction_id } = committed.unwrap() else {
        panic!("source deletion must have a proven terminal outcome");
    };
    assert_eq!(transaction_id, expected_delete);
}

#[tokio::test(flavor = "multi_thread")]
async fn new_branch_borrows_its_base_closure_instead_of_walking_history() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "-b", "main"]);
    for batch in 0..10 {
        publish_batch(&layout, directory.path(), batch).await;
    }
    git(directory.path(), &["checkout", "-b", "feature"]);
    std::fs::write(directory.path().join("feature.txt"), b"feature\n").unwrap();
    git(directory.path(), &["add", "feature.txt"]);
    git(directory.path(), &["commit", "-m", "feature"]);
    publish(&layout, directory.path(), "refs/heads/feature").await;
    assert_eq!(
        committed_evidence(&layout, "refs/heads/feature").await,
        (
            true,
            None,
            objects(directory.path(), &["refs/heads/feature"])
        ),
        "a new branch records its exact closure",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn moved_tag_extends_its_own_closure_instead_of_walking_history() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "-b", "main"]);
    for batch in 0..10 {
        publish_batch(&layout, directory.path(), batch).await;
        if batch == 7 {
            publish(&layout, directory.path(), "refs/tags/v1").await;
        }
    }
    // No ref points at the new target, so only the tag's own old tip spares
    // a whole-history walk.
    git(directory.path(), &["checkout", "--detach", "main~10"]);
    publish(&layout, directory.path(), "refs/tags/v1").await;
    let old = String::from_utf8(git(directory.path(), &["rev-parse", "main~20"])).unwrap();
    assert_eq!(
        committed_evidence(&layout, "refs/tags/v1").await,
        (
            false,
            Some(old.trim().to_owned()),
            objects(directory.path(), &["HEAD", "^main~20"]),
        ),
        "a moved tag records only the objects it newly reaches",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retained_tip_is_created_only_after_its_ref_stops_reaching_it() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    let commit_file = |message| {
        git(
            directory.path(),
            &["commit", "--allow-empty", "-m", message],
        );
        let tip = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"])).unwrap();
        gix_hash::ObjectId::from_hex(tip.trim().as_bytes()).unwrap()
    };
    git(directory.path(), &["init", "-b", "main"]);
    let first = commit_file("first");
    for name in ["refs/heads/main", "refs/heads/deleted", "refs/tags/moved"] {
        publish(&layout, directory.path(), name).await;
    }
    let second = commit_file("second");
    let retained = [
        ("refs/kept/main", "refs/heads/main"),
        ("refs/kept/deleted", "refs/heads/deleted"),
        ("refs/kept/moved", "refs/tags/moved"),
        ("refs/kept/missing", "refs/heads/missing"),
    ];
    let (prepared, view, runtime, leases) = prepare_updates(
        &layout,
        directory.path(),
        None,
        &[
            ("refs/heads/main", Some(second)),
            ("refs/heads/deleted", None),
            ("refs/tags/moved", Some(second)),
        ],
        retained
            .map(|(name, reference)| (name.to_owned(), reference.to_owned()))
            .into(),
        None,
    )
    .await;
    let planned = prepared.plan().refs().clone();
    commit(prepared, view, runtime, leases).await;

    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: LIMIT,
        max_frontier_bytes: LIMIT,
    };
    let view = crab_read::capsule_protocol::open_git_view_from_root(&layout, root, limits)
        .await
        .unwrap();
    let expected = [
        ("refs/heads/main", second),
        ("refs/kept/deleted", first),
        ("refs/kept/moved", first),
        ("refs/tags/moved", second),
    ];
    let published = view
        .refs()
        .iter()
        .map(|(name, oid)| (name.as_str(), oid.clone()));
    assert_eq!(
        planned,
        expected.map(|(name, oid)| (name.into(), oid)).into()
    );
    assert_eq!(
        published.collect::<Vec<_>>(),
        expected.map(|(name, oid)| (name, oid.to_string()))
    );
    assert_eq!(
        committed_evidence(&layout, "refs/kept/moved").await,
        (true, None, objects(directory.path(), &["HEAD^"])),
        "a retained tip stores its own complete list",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_an_annotated_tag_retains_its_object_and_peeled_commit() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    git(path, &["init", "-b", "main"]);
    git(path, &["commit", "--allow-empty", "-m", "release"]);
    git(path, &["tag", "-a", "v1", "-m", "release"]);
    let oid = |name| {
        let value = String::from_utf8(git(path, &["rev-parse", name])).unwrap();
        gix_hash::ObjectId::from_hex(value.trim().as_bytes()).unwrap()
    };
    let (tag, kept) = ("refs/tags/v1", "refs/kept/v1");
    let (prepared, view, runtime, leases) =
        prepare_update(&layout, path, None, tag, Some(oid(tag))).await;
    commit(prepared, view, runtime, leases).await;
    let (prepared, view, runtime, leases) = prepare_updates(
        &layout,
        path,
        None,
        &[(tag, None)],
        [(kept.into(), tag.into())].into(),
        None,
    )
    .await;
    assert_eq!(prepared.plan().refs()[kept], oid(tag));
    assert_eq!(prepared.plan().peeled()[kept], oid("HEAD"));
    commit(prepared, view, runtime, leases).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_without_a_pack_retains_the_tip_of_its_ref() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "-b", "main"]);
    let [deleted, kept] = ["refs/heads/deleted", "refs/kept/deleted"];
    for name in ["refs/heads/main", deleted] {
        git(directory.path(), &["commit", "--allow-empty", "-m", name]);
        publish(&layout, directory.path(), name).await;
    }
    let tip = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"])).unwrap();
    let tip = gix_hash::ObjectId::from_hex(tip.trim().as_bytes()).unwrap();
    let (prepared, view, runtime, leases) = prepare_updates(
        &layout,
        directory.path(),
        None,
        &[(deleted, None)],
        [(kept.to_owned(), deleted.to_owned())].into(),
        None,
    )
    .await;
    assert_eq!(prepared.plan().refs()[kept], tip);
    commit(prepared, view, runtime, leases).await;
    assert_eq!(
        committed_evidence(&layout, kept).await,
        (true, None, objects(directory.path(), &["HEAD"])),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn damage_in_a_previous_commit_cannot_refuse_its_repair_or_removal() {
    let (layout, _) = layout().await;
    let directory = tempfile::tempdir().unwrap();
    let table = directory.path().join(".tables/orders");
    let commit_table = |content: &str| {
        std::fs::create_dir_all(table.parent().unwrap()).unwrap();
        std::fs::write(&table, content).unwrap();
        git(directory.path(), &["add", ".tables"]);
        git(directory.path(), &["commit", "-m", content]);
        let tip = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"])).unwrap();
        gix_hash::ObjectId::from_hex(tip.trim().as_bytes()).unwrap()
    };
    git(directory.path(), &["init", "-b", "main"]);
    let damaged = commit_table("damaged");
    // These publish without the inspection, as a client that writes to storage
    // itself does.
    for name in ["refs/heads/main", "refs/heads/deleted"] {
        publish(&layout, directory.path(), name).await;
    }
    let repaired = commit_table("repaired");
    let inspection = crab_git::receive_plan::SubtreeObserver {
        root: b".tables",
        max_file_bytes: 1024,
        visit_directory: |_| Ok(()),
        visit: Box::new(|_, _, content| match content {
            b"damaged" => Err("The table cannot be read".into()),
            _ => Ok(()),
        }),
    };
    let retained = [
        ("refs/kept/main", "refs/heads/main"),
        ("refs/kept/deleted", "refs/heads/deleted"),
    ];
    let (prepared, view, runtime, leases) = prepare_updates(
        &layout,
        directory.path(),
        None,
        &[
            ("refs/heads/main", Some(repaired)),
            ("refs/heads/deleted", None),
        ],
        retained
            .map(|(name, reference)| (name.to_owned(), reference.to_owned()))
            .into(),
        Some(inspection),
    )
    .await;
    let expected = [
        ("refs/heads/main".to_owned(), repaired),
        ("refs/kept/deleted".to_owned(), damaged),
    ];
    assert_eq!(prepared.plan().refs(), &expected.into());
    commit(prepared, view, runtime, leases).await;
}

/// Commits one file in each of ten directories, then publishes `main`.
///
/// Walking ten batches exceeds the helper's 1024-step graph budget; walking
/// one does not.
async fn publish_batch(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    batch: usize,
) {
    for file in 0..10 {
        let path = format!("d{file}/f{batch}");
        std::fs::create_dir_all(directory.join(format!("d{file}"))).unwrap();
        std::fs::write(directory.join(&path), format!("{batch}.{file}\n")).unwrap();
        // Stage only this file; `publish` leaves `incoming.pack` in the checkout.
        git(directory, &["add", &path]);
        git(
            directory,
            &["commit", "-m", &format!("history {batch}.{file}")],
        );
    }
    publish(layout, directory, "refs/heads/main").await;
}

/// Sorted IDs of the objects `git rev-list --objects` lists for `revisions`.
fn objects(directory: &std::path::Path, revisions: &[&str]) -> Vec<String> {
    let mut args = vec!["rev-list", "--objects", "--no-object-names"];
    args.extend_from_slice(revisions);
    let mut objects = String::from_utf8(git(directory, &args))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    objects.sort_unstable();
    objects
}

/// Publishes the checkout's `HEAD` to `name` and requires a committed outcome.
async fn publish(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    name: &str,
) {
    let tip = String::from_utf8(git(directory, &["rev-parse", "HEAD"])).unwrap();
    let tip = gix_hash::ObjectId::from_hex(tip.trim().as_bytes()).unwrap();
    let (prepared, view, runtime, leases) =
        prepare_update(layout, directory, None, name, Some(tip)).await;
    commit(prepared, view, runtime, leases).await;
}

/// Commits a prepared publication and requires a committed outcome.
async fn commit(
    prepared: crab_remote::prepare::Prepared,
    view: crab_read::capsule_protocol::CapsuleRepositoryView,
    runtime: Arc<crab_remote_git::RemoteGitRuntime>,
    leases: crab_remote::publication::PublicationLeases,
) {
    let cancel = CancellationToken::new();
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &cancel)
        .await
        .unwrap();
    let committed = artifacts
        .commit(None, std::time::Duration::from_secs(60), &cancel)
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    assert!(matches!(
        committed.unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
}

/// Visibility evidence that `name`'s latest committed capsule recorded for it.
async fn committed_evidence(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    name: &str,
) -> (bool, Option<String>, Vec<String>) {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let (heads, active) =
        crab_metadata::capsule_protocol::capture_ref_heads(layout, root.record().root())
            .await
            .unwrap();
    let head = heads.iter().find(|head| head.ref_name() == name).unwrap();
    let state = head.visible(&active);
    // The newest run ends with the ref's last transaction; the ref's earlier
    // capsules can be coalesced into the same run.
    let (_, controls) = crab_metadata::capsule_protocol::load_capsule_run_git_control(
        layout,
        state.frontier().last().unwrap(),
    )
    .await
    .unwrap();
    let control = controls
        .iter()
        .find(|control| Some(control.transaction_id()) == state.transaction_id())
        .unwrap()
        .materialize_visibility(layout.store())
        .await
        .unwrap();
    let evidence = &control.visibility_delta().unwrap().unwrap().edits()[name];
    (
        evidence.replaces,
        evidence.old_oid.clone(),
        evidence.added.iter().cloned().collect(),
    )
}
