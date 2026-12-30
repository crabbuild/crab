use super::*;
use crab_git::incoming_pack::{ExternalDeltaBase, IncomingPack, ReceiveLimits};
use object_store::ObjectStoreExt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

async fn publish_dependent_blob(
    layout: &StoreLayout<Store>,
    name: &str,
    base: &[u8],
    target: &[u8],
) {
    advance_tag(layout, name, None, dependent_blob_pack(base, target)).await;
}

/// Pack `target` as a delta against a blob that the pack leaves out.
fn dependent_blob_pack(base: &[u8], target: &[u8]) -> (String, CapsuleGitPack) {
    let (mut targets, pack) = dependent_blobs_pack(&[(base.to_vec(), target.to_vec())]);
    (targets.remove(0), pack)
}

/// Pack the second blob of each pair as a delta against the first one, which the pack
/// leaves out.
fn dependent_blobs_pack(blobs: &[(Vec<u8>, Vec<u8>)]) -> (Vec<String>, CapsuleGitPack) {
    let kind = gix_object::Kind::Blob;
    let oid = |data: &[u8]| crab_remote::objects::object_id(kind, data).unwrap();
    let blobs = blobs
        .iter()
        .map(|(base, target)| ((oid(base), base), (oid(target), target)));
    let blobs = blobs.collect::<Vec<_>>();
    let directory = tempfile::tempdir().unwrap();
    let incoming = IncomingPack::from_generated_objects(
        blobs.iter().map(|(_, (_, target))| (kind, target.to_vec())),
        directory.path(),
        ReceiveLimits {
            max_pack_bytes: LIMIT,
            max_objects: 2 * blobs.len() as u32,
            max_object_bytes: LIMIT as usize,
            max_inflated_bytes: LIMIT,
            max_delta_depth: 8,
        },
        || false,
    )
    .unwrap();
    let bases = blobs
        .iter()
        .map(|((base, _), (target, _))| (*target, *base));
    let bodies = blobs.iter().map(|((base, data), (target, _))| {
        let base = ExternalDeltaBase::new(*base, kind, data.to_vec(), 0);
        (*target, base)
    });
    let prepared = incoming
        .prepare_with_external_delta_bases(
            directory.path(),
            LIMIT,
            &AtomicBool::new(false),
            &bases.collect(),
            &bodies.collect(),
            8,
            LIMIT as usize,
        )
        .unwrap()
        .unwrap();
    let bases = prepared.external_delta_bases().iter();
    let bases = bases.map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(bases.len(), blobs.len());
    let pack = CapsuleGitPack::new_with_external_delta_bases(
        prepared.body().read().unwrap(),
        prepared.index().clone(),
        prepared.reverse_index().clone(),
        prepared.kinds().clone(),
        prepared.git_sha1().to_string(),
        u64::from(prepared.object_count()),
        bases,
    )
    .unwrap();
    let targets = blobs.iter().map(|(_, (target, _))| target.to_string());
    (targets.collect(), pack)
}

/// Every push needs so many objects of the first one that a checkpoint can't name them
/// all. Neighbours of a push hold none of them, and the first pack can be too large to
/// merge.
#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_stores_the_bases_that_it_has_no_room_to_name() {
    const BLOBS: u32 = 48 * 1024;
    let version = |blob: u32, push: u8| {
        let mut data = vec![0; 96];
        let seed = blake3::Hasher::new()
            .update(&blob.to_be_bytes())
            .finalize_xof();
        { seed }.fill(&mut data);
        data.push(push);
        data
    };
    let (layout, _) = empty_fixture().await;
    let publish = async |name: &str, oids: Vec<String>, pack| {
        let evidence = GitVisibilityEdit::from_replacement_objects(None, oids[0].clone(), oids);
        publish_prepared(
            &layout,
            tag_capsule_with(&layout, name, evidence, vec![pack]).await,
        )
        .await;
    };
    let first = (0..BLOBS).map(|blob| version(blob, 0)).collect::<Vec<_>>();
    let oid = |data: &Vec<u8>| crab_remote::objects::object_id(gix_object::Kind::Blob, data);
    let oids = first.iter().map(|data| oid(data).unwrap().to_string());
    let pack = blob_group_pack(&first.iter().map(Vec::as_slice).collect::<Vec<_>>());
    publish("first", oids.collect(), pack).await;
    for push in 1..5 {
        let blobs = first
            .iter()
            .zip(0..)
            .map(|(base, blob)| (base.clone(), version(blob, push)));
        let (oids, pack) = dependent_blobs_pack(&blobs.collect::<Vec<_>>());
        publish(&format!("push-{push}"), oids, pack).await;
    }

    let maximum = 64 * LIMIT;
    let limits = CapsuleReadLimits {
        max_capsule_bytes: maximum,
        max_frontier_bytes: maximum,
    };
    let open = async || {
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        crab_read::capsule_protocol::open_view_from_root_with_metadata(&layout, root, limits)
            .await
            .unwrap()
    };
    let before = open().await;
    let cancel = CancellationToken::new();
    let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
        &layout, &before, 0, maximum, &cancel,
    )
    .await
    .unwrap();
    assert!(outcome.published);

    let after = open().await;
    let sources = after.layered_checkpoint().unwrap().sources();
    assert_eq!(
        sources[0],
        before.capsule_run_sources()[0],
        "the first pack was copied"
    );
    let named = sources.iter().flat_map(|source| source.members());
    let named = named.map(|member| member.external_delta_bases().len());
    assert_eq!(named.collect::<Vec<_>>(), [0, 0, 0, 0, BLOBS as usize]);

    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let reader = after
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("memory", "many-bases", 1).unwrap(),
            Arc::clone(&runtime),
            crab_remote_git::RepositoryOptions::default(),
            maximum,
            &cancel,
            None,
        )
        .await
        .unwrap();
    let operation = reader.operation(crab_remote_git::OperationKind::Repository, &cancel);
    let operation = operation.await.unwrap();
    let blobs = (0..BLOBS).step_by(997);
    let expected = blobs.flat_map(|blob| (0..5).map(move |push| version(blob, push)));
    let expected = expected.collect::<Vec<_>>();
    let oids = expected
        .iter()
        .map(|data| oid(data).unwrap())
        .collect::<Vec<_>>();
    let read = operation.read_objects(&oids).await;
    let read = operation.finish(read).await.unwrap();
    assert!(
        read.iter()
            .map(|blob| &*blob.data)
            .eq(expected.iter().map(Vec::as_slice))
    );
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn candidate_install_shares_intake_and_resolves_captured_external_bases() {
    for checkpointed in [false, true] {
        let (layout, observations) = empty_fixture().await;
        let base = (0..4096_u32)
            .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
            .collect::<Vec<_>>();
        let mut target = base.clone();
        for byte in &mut target[..64 * 1024] {
            *byte ^= 0xa5;
        }
        publish_blobs(&layout, &[("base", &base)]).await;
        if checkpointed {
            checkpoint(&layout).await;
        }
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let captured = crab_read::capsule_protocol::open_git_view_from_root(&layout, root, LIMITS)
            .await
            .unwrap();
        let pack = dependent_blob_pack(&base, &target);
        let (root, candidate) = tag_capsule(&layout, "candidate", None, pack).await;
        assert_eq!(root.record().digest(), captured.root().digest());
        let candidate_size = candidate
            .section_bytes(candidate.git_packs()[0].pack_section())
            .unwrap()
            .len() as u64;
        let base_sizes = captured
            .layered_checkpoint()
            .into_iter()
            .flat_map(|checkpoint| checkpoint.sources())
            .chain(captured.capsule_run_sources())
            .flat_map(|source| source.members())
            .map(|member| (member.pack().blake3().to_owned(), member.pack().length()))
            .collect::<BTreeMap<_, _>>();
        let base_size = base_sizes.values().sum::<u64>();
        let budget = 160 * 1024;
        assert!(
            base_size < budget && candidate_size < budget && base_size + candidate_size > budget
        );
        let bounded = tempfile::tempdir().unwrap();
        crab_git::initialize_bare_git_dir(bounded.path()).unwrap();
        let result = crab_read::capsule_protocol::install_git_packs_with_candidates_from_store(
            &captured,
            std::slice::from_ref(&candidate),
            &layout,
            bounded.path(),
            budget,
            None,
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(
            result,
            Err(crab_read::ReadError::CapsuleReadLimit {
                resource: "Git pack intake",
                ..
            })
        ));
        assert_eq!(
            std::fs::read_dir(bounded.path().join("objects/pack"))
                .unwrap()
                .count(),
            0,
        );
        let directory = tempfile::tempdir().unwrap();
        crab_git::initialize_bare_git_dir(directory.path()).unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        observations.0.lock().unwrap().clear();
        let result = crab_read::capsule_protocol::install_git_packs_with_candidates_from_store(
            &captured,
            std::slice::from_ref(&candidate),
            &layout,
            directory.path(),
            LIMIT,
            None,
            &cancelled,
        )
        .await;
        assert!(matches!(result, Err(crab_read::ReadError::Cancelled)));
        assert!(observations.0.lock().unwrap().is_empty());
        let installed = crab_read::capsule_protocol::install_git_packs_with_candidates_from_store(
            &captured,
            std::slice::from_ref(&candidate),
            &layout,
            directory.path(),
            LIMIT,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!installed.complete_visibility);
        let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, &target).unwrap();
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(directory.path())
            .args(["cat-file", "blob", &oid.to_string()])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, target);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_capsule_install_repairs_uncheckpointed_delta_chains_and_reuses_content_names() {
    for metadata_only in [false, true] {
        let (layout, _) = empty_fixture().await;
        let base = vec![b'a'; 32 * 1024];
        let mut first = base.clone();
        first[1024] = b'b';
        let mut second = first.clone();
        second[2048] = b'c';
        publish_blobs(&layout, &[("z-base", &base)]).await;
        publish_dependent_blob(&layout, "m-first", &base, &first).await;
        publish_dependent_blob(&layout, "a-second", &first, &second).await;
        let view = if metadata_only {
            let root = crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap();
            crab_read::capsule_protocol::open_view_from_root_with_metadata(&layout, root, LIMITS)
                .await
                .unwrap()
        } else {
            view(&layout).await
        };
        assert!(view.layered_checkpoint().is_none());
        let directory = tempfile::tempdir().unwrap();
        crab_git::initialize_bare_git_dir(directory.path()).unwrap();
        let original_packs = view
            .capsule_run_sources()
            .iter()
            .flat_map(|source| source.members())
            .filter(|pack| !pack.external_delta_bases().is_empty())
            .count();
        assert_eq!(original_packs, 2);
        let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
        let cancel = CancellationToken::new();
        let reader = view
            .git_repository_from_store(
                layout.clone(),
                crab_remote_git::RepositoryIdentity::new("memory", "delta-reader", 1).unwrap(),
                Arc::clone(&runtime),
                crab_remote_git::RepositoryOptions::default(),
                LIMIT,
                &cancel,
                None,
            )
            .await
            .unwrap();
        let operation = reader
            .operation(crab_remote_git::OperationKind::Repository, &cancel)
            .await
            .unwrap();
        let oids = ["a-second", "m-first", "z-base"].map(|name| {
            gix_hash::ObjectId::from_hex(view.refs()[&format!("refs/tags/{name}")].as_bytes())
                .unwrap()
        });
        let objects = operation.read_objects(&oids).await;
        let objects = operation.finish(objects).await;
        runtime.shutdown().await;
        for (actual, expected) in objects.unwrap().iter().zip([&second, &first, &base]) {
            assert_eq!(actual.data.as_ref(), expected);
        }
        let mut prior = None;
        for _ in 0..2 {
            let installed = crab_read::capsule_protocol::install_git_packs_from_store(
                &view,
                &layout,
                directory.path(),
                LIMIT,
                None,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let paths = installed
                .paths
                .iter()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>();
            // The complete pack, and one with the deltas of both others.
            assert_eq!(paths.len(), 2);
            if let Some(prior) = prior.replace(paths.clone()) {
                assert_eq!(paths, prior);
            }
            for path in paths {
                let body = std::fs::read(&path).unwrap();
                assert_eq!(
                    path.file_name().unwrap().to_str().unwrap(),
                    format!("pack-{}.pack", blake3::hash(&body).to_hex())
                );
            }
            for (name, expected) in [
                ("z-base", &base),
                ("m-first", &first),
                ("a-second", &second),
            ] {
                let oid = &view.refs()[&format!("refs/tags/{name}")];
                let output = std::process::Command::new("git")
                    .arg("--git-dir")
                    .arg(directory.path())
                    .args(["cat-file", "blob", oid])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(output.stdout, *expected);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_install_rejects_missing_or_cyclic_bases_before_installing_any_pack() {
    for cyclic in [false, true] {
        let (layout, _) = empty_fixture().await;
        publish_blob(&layout, "unrelated").await;
        let first = vec![b'a'; 32 * 1024];
        let mut second = first.clone();
        second[1024] = b'b';
        publish_dependent_blob(&layout, "first", &second, &first).await;
        if cyclic {
            publish_dependent_blob(&layout, "second", &first, &second).await;
        }
        let view = view(&layout).await;
        let directory = tempfile::tempdir().unwrap();
        crab_git::initialize_bare_git_dir(directory.path()).unwrap();
        let result = crab_read::capsule_protocol::install_git_packs_from_store(
            &view,
            &layout,
            directory.path(),
            LIMIT,
            None,
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(
            result,
            Err(crab_read::ReadError::CorruptObject { .. })
        ));
        assert!(
            std::fs::read_dir(directory.path().join("objects/pack"))
                .unwrap()
                .next()
                .is_none()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suffix_internal_delta_bases_are_not_reconstructed_from_origin() {
    let (layout, observations) = empty_fixture().await;
    let stable = (0..32768_u32)
        .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
        .collect::<Vec<_>>();
    let base = vec![b'a'; 1024 * 1024];
    let mut first = base.clone();
    first[..256 * 1024].copy_from_slice(&stable[..256 * 1024]);
    let mut second = first.clone();
    second[256 * 1024..512 * 1024].copy_from_slice(&stable[256 * 1024..512 * 1024]);
    publish_blobs(&layout, &[("stable", &stable)]).await;
    publish_blobs(&layout, &[("base", &base)]).await;
    publish_dependent_blob(&layout, "first", &base, &first).await;
    publish_dependent_blob(&layout, "second", &first, &second).await;
    let before = checkpoint(&layout).await;
    observations.0.lock().unwrap().clear();

    let outcome = crab_remote::checkpoint::repack_capsule_checkpoint_from_root(
        &layout,
        before.root_snapshot().clone(),
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let read_bytes = observations
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.bytes_read)
        .sum::<u64>();
    assert!(
        read_bytes <= outcome.pack_bytes_read + 64 * 1024,
        "read {read_bytes} bytes for {outcome:?}; selected bodies already contain their bases"
    );
    let after = view(&layout).await;
    verify_git_blobs(
        &layout,
        &after,
        &[
            ("stable", &stable),
            ("base", &base),
            ("first", &first),
            ("second", &second),
        ],
    )
    .await;
}

async fn repack_for_base_verification(
    layout: &StoreLayout<Store>,
    root: crab_metadata::capsule_protocol::RootSnapshot,
    cancel: &CancellationToken,
    bounded: bool,
) -> Result<crab_remote::checkpoint::CheckpointOutcome, crab_remote::checkpoint::CheckpointError> {
    if bounded {
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root_with_scratch_limit(
            layout,
            root,
            LIMIT,
            128 * 1024 * 1024,
            cancel,
        )
        .await
    } else {
        crab_remote::checkpoint::repack_capsule_checkpoint_from_root(layout, root, LIMIT, cancel)
            .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_base_repack_verifies_bytes_and_fails_closed_on_corruption_or_cancellation() {
    for bounded in [false, true] {
        for scenario in ["valid", "corrupt-base", "extended-base", "cancel-base"] {
            let (layout, observations) = empty_fixture().await;
            let base = (0..8192_u32)
                .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
                .collect::<Vec<_>>();
            publish_blobs(&layout, &[("base", &base)]).await;
            checkpoint(&layout).await;
            let mut first = base.clone();
            first[base.len() / 2] ^= 1;
            let mut second = base.clone();
            second[base.len() / 2] ^= 2;
            publish_dependent_blob(&layout, "first", &base, &first).await;
            publish_dependent_blob(&layout, "second", &base, &second).await;
            let before = checkpoint(&layout).await;
            let sources = before.layered_checkpoint().unwrap().sources();
            assert_eq!(sources.len(), 3);
            let stable = sources[0].clone();
            assert!(
                sources[1..]
                    .iter()
                    .flat_map(|source| source.members())
                    .all(|member| !member.external_delta_bases().is_empty())
            );
            let cancel = CancellationToken::new();
            if scenario == "corrupt-base" || scenario == "extended-base" {
                let path = layout.capsule_path(stable.object_hash());
                let (bytes, _) = layout.store().get_with_etag(&path).await.unwrap();
                let mut corrupt = bytes.to_vec();
                // Corrupt the first object's entry, not the pack header outside a
                // selective base read. The authenticated entry must be rejected.
                if scenario == "extended-base" {
                    corrupt.push(0);
                } else {
                    corrupt[stable.members()[0].pack().offset() as usize + 12] ^= 1;
                }
                layout
                    .store()
                    .inner()
                    .put(&path, Bytes::from(corrupt).into())
                    .await
                    .unwrap();
            } else if scenario == "cancel-base" {
                *observations.1.lock().unwrap() = Some(cancel.clone());
            }
            observations.0.lock().unwrap().clear();
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                repack_for_base_verification(
                    &layout,
                    before.root_snapshot().clone(),
                    &cancel,
                    bounded,
                ),
            )
            .await
            .expect("external-base maintenance must return after cancellation or failure");
            *observations.1.lock().unwrap() = None;
            if scenario != "valid" {
                if scenario == "cancel-base" {
                    assert!(
                        cancel.is_cancelled(),
                        "the base-read cancellation hook must run"
                    );
                }
                assert!(result.is_err(), "{scenario}");
                let current = crab_write::capsule_protocol::open_root(&layout)
                    .await
                    .unwrap();
                assert_eq!(
                    current.record().digest(),
                    before.root().digest(),
                    "{scenario}"
                );
                continue;
            }
            assert!(result.unwrap().published);
            let after = view(&layout).await;
            let sources = after.layered_checkpoint().unwrap().sources();
            assert_eq!(sources.len(), 2);
            assert_eq!(sources[0], stable);
            assert_eq!(sources[1].members()[0].object_count(), 2);
            assert_eq!(sources[1].members()[0].external_delta_bases().len(), 1);
            assert_eq!(after.refs(), before.refs());
            verify_git_blobs(
                &layout,
                &after,
                &[("base", &base), ("first", &first), ("second", &second)],
            )
            .await;
        }
    }
}

/// Two pushes store each object of 1 MiB as a delta of the other. The pack that has one of
/// them in full stays out of the merge.
async fn checkpoint_of_a_circle(
    layout: &StoreLayout<Store>,
) -> crab_read::capsule_protocol::CapsuleRepositoryView {
    let base = (0..32768_u32)
        .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
        .collect::<Vec<_>>();
    let mut changed = base.clone();
    changed[..16].fill(b'x');
    publish_blobs(layout, &[("base", &base)]).await;
    publish_dependent_blob(layout, "changed", &base, &changed).await;
    publish_dependent_blob(layout, "revisited", &changed, &base).await;
    checkpoint(layout).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_merge_needs_room_for_the_objects_that_it_stores_in_full() {
    let mib = 1024 * 1024;
    // Beside the fixed 32 MiB, the packs of the two small deltas need far less than 1 MiB.
    for (scratch, is_merged) in [(34 * mib, false), (36 * mib, true)] {
        for is_whole_pass in [false, true] {
            let (layout, _) = empty_fixture().await;
            let before = checkpoint_of_a_circle(&layout).await;
            let is_due = crab_remote::checkpoint::maintenance_is_due(
                before.layered_checkpoint().unwrap(),
                LIMIT,
                scratch,
            );
            assert!(is_due.unwrap());

            let cancel = CancellationToken::new();
            let outcome = if is_whole_pass {
                crab_remote::checkpoint::maintain_capsule_repository(
                    &layout, 32, LIMIT, scratch, &cancel,
                )
                .await
            } else {
                crab_remote::checkpoint::repack_capsule_checkpoint_from_root_with_scratch_limit(
                    &layout,
                    before.root_snapshot().clone(),
                    LIMIT,
                    scratch,
                    &cancel,
                )
                .await
            };

            assert_eq!(outcome.unwrap().published, is_merged, "{scratch}");
            let after = view(&layout).await;
            let is_same = after.root().digest() == before.root().digest();
            assert_eq!(is_same, !is_merged, "{scratch}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_of_deltas_in_a_circle_stores_one_object_in_full() {
    let (layout, _) = empty_fixture().await;
    let before = checkpoint_of_a_circle(&layout).await;
    let merged = crab_remote::checkpoint::repack_capsule_checkpoint_from_root_with_scratch_limit(
        &layout,
        before.root_snapshot().clone(),
        LIMIT,
        64 * 1024 * 1024,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(merged.published);
    let after = view(&layout).await;
    let source = after
        .layered_checkpoint()
        .unwrap()
        .sources()
        .last()
        .unwrap();
    let range = source.members()[0].pack();
    let bytes = layout
        .store()
        .range_get(
            &layout.capsule_pack_layer_path(source.object_hash()),
            range.offset()..range.offset() + range.length(),
        )
        .await
        .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("replacement.pack");
    std::fs::write(&path, bytes).unwrap();
    let output = std::process::Command::new("git")
        .args(["index-pack", "--strict"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_base_verification_rejects_transitive_source_corruption() {
    for bounded in [false, true] {
        for corrupt_anchor in [false, true] {
            let (layout, _) = empty_fixture().await;
            let anchor = (0..8192_u32)
                .flat_map(|ordinal| *blake3::hash(&ordinal.to_le_bytes()).as_bytes())
                .collect::<Vec<_>>();
            publish_blobs(&layout, &[("anchor", &anchor)]).await;
            checkpoint(&layout).await;
            let mut base = anchor.clone();
            for byte in &mut base[..anchor.len() / 2] {
                *byte ^= 0xa5;
            }
            publish_dependent_blob(&layout, "base", &anchor, &base).await;
            checkpoint(&layout).await;
            let mut first = base.clone();
            first[base.len() - 1] ^= 1;
            let mut second = base.clone();
            second[base.len() - 1] ^= 2;
            publish_dependent_blob(&layout, "first", &base, &first).await;
            publish_dependent_blob(&layout, "second", &base, &second).await;
            let before = checkpoint(&layout).await;
            let sources = before.layered_checkpoint().unwrap().sources();
            assert_eq!(sources.len(), 4);
            assert!(!sources[1].members()[0].external_delta_bases().is_empty());
            if corrupt_anchor {
                let source = &sources[0];
                let path = layout.capsule_path(source.object_hash());
                let (bytes, _) = layout.store().get_with_etag(&path).await.unwrap();
                let mut bytes = bytes.to_vec();
                bytes[source.members()[0].pack().offset() as usize + 12] ^= 1;
                layout
                    .store()
                    .inner()
                    .put(&path, Bytes::from(bytes).into())
                    .await
                    .unwrap();
            }
            let result = repack_for_base_verification(
                &layout,
                before.root_snapshot().clone(),
                &CancellationToken::new(),
                bounded,
            )
            .await;
            if corrupt_anchor {
                assert!(
                    result.is_err(),
                    "transitive corruption must fail: bounded={bounded}"
                );
                let root = crab_write::capsule_protocol::open_root(&layout)
                    .await
                    .unwrap();
                assert_eq!(root.record().digest(), before.root().digest());
            } else {
                assert!(result.unwrap().published);
                let after = view(&layout).await;
                assert_eq!(
                    after.layered_checkpoint().unwrap().sources().len(),
                    3,
                    "the external base must stay outside the selected suffix"
                );
                verify_git_blobs(
                    &layout,
                    &after,
                    &[
                        ("anchor", &anchor),
                        ("base", &base),
                        ("first", &first),
                        ("second", &second),
                    ],
                )
                .await;
            }
        }
    }
}

/// A large commit whose object later deltas build on must not fail every later checkpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_resolves_deltas_against_a_large_pending_commit() {
    let (layout, _) = empty_fixture().await;
    publish_blob(&layout, "checkpointed").await;
    checkpoint(&layout).await;
    let base = noise(1, 1024 * 1024);
    publish_blobs(&layout, &[("base", &base)]).await;
    let deltas = (0..63_usize)
        .map(|ordinal| {
            let mut target = base.clone();
            target[ordinal * 16] ^= 0xa5;
            (format!("delta-{ordinal:02}"), target)
        })
        .collect::<Vec<_>>();
    for (name, target) in &deltas {
        publish_dependent_blob(&layout, name, &base, target).await;
    }

    let after = checkpoint(&layout).await;

    assert!(after.layered_checkpoint().unwrap().sources().len() <= 64);
    let mut expected = vec![
        ("checkpointed", b"checkpointed".as_slice()),
        ("base", base.as_slice()),
    ];
    expected.extend(
        deltas
            .iter()
            .map(|(name, target)| (name.as_str(), target.as_slice())),
    );
    verify_git_blobs(&layout, &after, &expected).await;
}

/// Pending commits that exceed one merge are split. Later groups then build on
/// earlier ones, also where a group ends inside a branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_merges_keep_deltas_of_each_branch_readable() {
    let (layout, _) = empty_fixture().await;
    publish_blob(&layout, "checkpointed").await;
    checkpoint(&layout).await;
    let mut tips = Vec::new();
    for (seed, name, commits) in [(0, "first", 30), (100, "second", 42)] {
        let base = noise(seed, 512 * 1024);
        let mut tip = base.clone();
        let mut previous = advance_tag(&layout, name, None, blob_pack(&base)).await;
        for ordinal in 1..commits {
            // Large commits push later deltas away from the pack with their base.
            let pack = if ordinal % 9 == 0 {
                tip = noise(seed + ordinal, 512 * 1024);
                blob_pack(&tip)
            } else {
                tip.clone_from(&base);
                tip[ordinal as usize] ^= 0xa5;
                dependent_blob_pack(&base, &tip)
            };
            previous = advance_tag(&layout, name, previous, pack).await;
        }
        tips.push((name, tip));
    }
    let blobs = tips
        .iter()
        .map(|(name, tip)| (*name, tip.as_slice()))
        .collect::<Vec<_>>();
    let before = view(&layout).await;
    assert_eq!(before.capsule_run_sources().len(), 72);

    let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
        &layout,
        &before,
        0,
        LIMIT / 2,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(outcome.published);
    let after = view(&layout).await;
    let groups = &after.layered_checkpoint().unwrap().sources()[1..];
    let outside_bases = groups
        .iter()
        .map(|group| group.members()[0].external_delta_bases().len())
        .collect::<Vec<_>>();
    assert_eq!(outside_bases, [0, 1, 1, 1]);
    verify_git_blobs(&layout, &after, &blobs).await;
}

/// Pending commits are listed by the names of their tags, so one can come before the
/// commit that brought the base of its delta.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_merges_keep_deltas_between_branches_readable() {
    let (layout, _) = empty_fixture().await;
    publish_blob(&layout, "checkpointed").await;
    checkpoint(&layout).await;
    let older = noise(0, 700 * 1024);
    let mut newer = older.clone();
    newer[0] ^= 0xa5;
    let large = noise(1, 990 * 1024);
    for (name, pack) in [
        ("b-older", blob_pack(&older)),
        ("d-newer", dependent_blob_pack(&older, &newer)),
        ("e-newer", blob_pack(&newer)),
        ("a-older", dependent_blob_pack(&newer, &older)),
        // It fills a merge, so those listed before and after it merge apart.
        ("c-large", blob_pack(&large)),
    ] {
        advance_tag(&layout, name, None, pack).await;
    }
    for ordinal in 0..60 {
        publish_blob(&layout, &format!("f-{ordinal:02}")).await;
    }
    let before = view(&layout).await;
    assert_eq!(before.capsule_run_sources().len(), 65);
    let first = &before.capsule_run_sources()[0].members()[0];
    assert_eq!(first.external_delta_bases().len(), 1);

    let outcome = crab_remote::checkpoint::publish_capsule_checkpoint_from_view(
        &layout,
        &before,
        0,
        LIMIT / 4,
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(outcome.published);
    let blobs = [("a-older", older.as_slice()), ("e-newer", newer.as_slice())];
    verify_git_blobs(&layout, &view(&layout).await, &blobs).await;
}
