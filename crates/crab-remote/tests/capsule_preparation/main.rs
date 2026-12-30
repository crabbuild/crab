#![cfg(feature = "publication")]

use std::sync::Arc;

use bytes::Bytes;
use crab_remote::prepare::{ContentArtifact, ContentFile, PreparedContent};
use crab_xet::hash::{MerkleHash, compute_data_hash};
use crab_xet::shard::{PushShardSession, file_info_from_placements, xorb_info_from_placements};
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;
use tokio_util::sync::CancellationToken;

const LIMIT: u64 = 8 * 1024 * 1024;

async fn content_fixture() -> (tempfile::TempDir, PreparedContent) {
    let directory = tempfile::tempdir().unwrap();
    let data = Bytes::from_static(b"prepared capsule content must remain reconstructable");
    let chunk_hash = compute_data_hash(&data);
    let file_hash = MerkleHash::from(*blake3::hash(&data).as_bytes());
    let mut builder = XorbBuilder::new();
    builder
        .push(
            &Chunk {
                hash: chunk_hash,
                data: data.clone(),
            },
            RunId(0),
        )
        .unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let placements = xorb
        .placements
        .iter()
        .map(|placement| (placement.chunk_hash, placement.clone()))
        .collect();
    let file = file_info_from_placements(file_hash, &[chunk_hash], &placements).unwrap();
    let xorb_info = Arc::new(xorb_info_from_placements(xorb.hash, &xorb.placements).unwrap());
    let mut shards = PushShardSession::new();
    shards.add_file_bundle(file, &[xorb_info]).unwrap();
    let (shard, shard_hash) = shards.finalize().unwrap().pop().unwrap();
    let xorb_path = directory.path().join("content.xorb");
    let shard_path = directory.path().join("content.shard");
    std::fs::write(&xorb_path, &xorb.bytes).unwrap();
    std::fs::write(&shard_path, &shard).unwrap();
    let pointer = crab_types::pointer::Pointer {
        file_hash: file_hash.into(),
        size: data.len() as u64,
        shard_hint: None,
    }
    .serialize();
    let pointer_blobs = std::collections::BTreeMap::from([(
        crab_git::pointer_intent::blob_id(&pointer).unwrap(),
        pointer.len() as u64,
    )]);
    let content = PreparedContent::new(
        vec![ContentArtifact::new(
            xorb.hash.into(),
            *blake3::hash(&xorb.bytes).as_bytes(),
            xorb.bytes.len() as u64,
            xorb_path,
        )],
        vec![ContentArtifact::new(
            shard_hash.into(),
            *blake3::hash(&shard).as_bytes(),
            shard.len() as u64,
            shard_path,
        )],
        vec![ContentFile::new(
            file_hash.into(),
            data.len() as u64,
            shard_hash.into(),
        )],
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .with_pointer_blobs(std::collections::BTreeMap::from([(
        file_hash.into(),
        pointer_blobs,
    )]))
    .unwrap();
    (directory, content)
}

#[tokio::test]
async fn prepared_catalog_preserves_raw_blake3_body_identity() {
    let (directory, content) = content_fixture().await;
    let expected = blake3::hash(&std::fs::read(directory.path().join("content.xorb")).unwrap())
        .to_hex()
        .to_string();
    let actual = content
        .pointer_catalog()
        .xorbs()
        .values()
        .next()
        .unwrap()
        .body_digest();
    assert_eq!(
        actual, expected,
        "body digests use raw Blake3 hex; only protocol identities use Xet word order"
    );
}

#[derive(Default)]
struct Reads(std::sync::atomic::AtomicUsize);

impl crab_storage::StorageObserver for Reads {
    fn started(&self, _: crab_storage::StorageOperation) {}

    fn finished(&self, observation: crab_storage::StorageObservation) {
        if matches!(
            observation.operation,
            crab_storage::StorageOperation::Get | crab_storage::StorageOperation::Range
        ) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn git(directory: &std::path::Path, args: &[&str]) -> Vec<u8> {
    git_input(directory, args, b"")
}

fn git_input(directory: &std::path::Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn source_commit(directory: &std::path::Path, content: &PreparedContent) {
    git(directory, &["init", "-b", "main"]);
    let file = &content.files()[0];
    let pointer = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize {}\n",
        blake3::Hash::from_bytes(*file.file_hash()).to_hex(),
        file.size()
    );
    std::fs::write(directory.join("model.bin"), pointer).unwrap();
    git(directory, &["add", "model.bin"]);
    git(directory, &["commit", "-m", "publish pointer"]);
}

async fn layout() -> (crab_storage::StoreLayout<crab_storage::Store>, Arc<Reads>) {
    let reads = Arc::new(Reads::default());
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_storage_observer(reads.clone());
    let layout = crab_storage::StoreLayout::new(store, "repositories/prepared".to_owned());
    crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    (layout, reads)
}

fn proof_limits() -> crab_read::dependency_proof::DependencyProofLimits {
    crab_read::dependency_proof::DependencyProofLimits {
        max_dependencies: 16,
        max_total_file_bytes: LIMIT,
        max_duration: std::time::Duration::from_secs(60),
        lookup: crab_metadata::file_index_lookup::FileIndexLookupLimits {
            max_files: 16,
            max_shard_visits: 16,
            max_shard_bytes: LIMIT,
            max_recipe_entries: 1024,
        },
        content: crab_read::pointer_proof::PointerProofLimits {
            max_file_bytes: LIMIT,
            max_shard_bytes: LIMIT,
            max_xorb_bytes: LIMIT,
            max_read_bytes: LIMIT,
            max_chunks: 1024,
            max_duration: std::time::Duration::from_secs(60),
        },
    }
}

async fn prepare(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    content: Option<PreparedContent>,
) -> (
    crab_remote::prepare::Prepared,
    crab_read::capsule_protocol::CapsuleRepositoryView,
    Arc<crab_remote_git::RemoteGitRuntime>,
    crab_remote::publication::PublicationLeases,
) {
    let oid = gix_hash::ObjectId::from_hex(
        String::from_utf8(git(directory, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .as_bytes(),
    )
    .unwrap();
    prepare_update(layout, directory, content, "refs/heads/main", Some(oid)).await
}

async fn prepare_update(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    content: Option<PreparedContent>,
    ref_name: &str,
    new: Option<gix_hash::ObjectId>,
) -> (
    crab_remote::prepare::Prepared,
    crab_read::capsule_protocol::CapsuleRepositoryView,
    Arc<crab_remote_git::RemoteGitRuntime>,
    crab_remote::publication::PublicationLeases,
) {
    prepare_updates(
        layout,
        directory,
        content,
        &[(ref_name, new)],
        Default::default(),
        None,
    )
    .await
}

/// Prepares one publication of several refs.
async fn prepare_updates(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    directory: &std::path::Path,
    content: Option<PreparedContent>,
    updates: &[(&str, Option<gix_hash::ObjectId>)],
    retained_tips: std::collections::BTreeMap<String, String>,
    subtree: Option<crab_git::receive_plan::SubtreeObserver>,
) -> (
    crab_remote::prepare::Prepared,
    crab_read::capsule_protocol::CapsuleRepositoryView,
    Arc<crab_remote_git::RemoteGitRuntime>,
    crab_remote::publication::PublicationLeases,
) {
    let cancel = CancellationToken::new();
    let leases = crab_remote::publication::acquire_leases(
        layout.store(),
        layout,
        updates.iter().map(|(name, _)| (*name).to_owned()),
        crab_remote::publication::LeaseOptions::renewing(std::time::Duration::from_secs(60)),
        &cancel,
    )
    .await
    .unwrap();
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_git_view_from_root(
        layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: LIMIT,
            max_frontier_bytes: LIMIT,
        },
    )
    .await
    .unwrap();
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let repository = view
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("memory", "prepared", 1).unwrap(),
            runtime.clone(),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    // Like Git, send an empty body to delete refs.
    let mut pack = Vec::new();
    if updates.iter().any(|(_, new)| new.is_some()) {
        let mut revisions = String::new();
        for new in updates.iter().filter_map(|(_, new)| *new) {
            revisions.push_str(&format!("{new}\n"));
        }
        // Whoever stores files as well sends a commit without asking who has it.
        for old in view.refs().values().filter(|_| content.is_none()) {
            revisions.push_str(&format!("^{old}\n"));
        }
        pack = git_input(
            directory,
            &["pack-objects", "--stdout", "--revs"],
            revisions.as_bytes(),
        );
    }
    let incoming = directory.join("incoming.pack");
    std::fs::write(&incoming, pack).unwrap();
    let incoming = std::io::BufReader::new(std::fs::File::open(incoming).unwrap());
    let limits = crab_git::incoming_pack::ReceiveLimits {
        max_pack_bytes: LIMIT,
        max_objects: 1024,
        max_object_bytes: LIMIT as usize,
        max_inflated_bytes: LIMIT,
        max_delta_depth: 128,
    };
    let prepared = crab_remote::prepare::prepare_capsule(
        repository,
        view.git_visibility_index().await.unwrap(),
        crab_git::incoming_pack::ScratchSpace::new(directory, limits),
        Some(incoming),
        updates
            .iter()
            .map(|(name, new)| crab_git::receive_plan::RefUpdate {
                name: (*name).to_owned(),
                old: view
                    .refs()
                    .get(*name)
                    .map(|oid| gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap()),
                new: *new,
            })
            .collect(),
        std::collections::BTreeMap::new(),
        &cancel,
        crab_remote::prepare::Options {
            inspect_visible_tip: None,
            subtree,
            watched_directory: None,
            retained_tips,
            borrow_closures: false,
            history: None,
            layout: layout.clone(),
            graph: crab_git::receive_plan::GraphLimits {
                max_ref_updates: 16,
                max_graph_steps: 1024,
                max_object_bytes: LIMIT as usize,
                max_read_bytes: LIMIT,
            },
            pack: limits,
            // Tags may move, as a permitted force push does; branches only advance.
            policy: |name: &str| crab_git::receive_plan::RefPolicy {
                allow_delete: true,
                allow_non_fast_forward: name.starts_with("refs/tags/"),
                inspect_linear_history: false,
            },
        },
    )
    .await
    .unwrap();
    let prepared = match content {
        Some(content) => prepared.attach_content(content).unwrap(),
        None => prepared,
    };
    (prepared, view, runtime, leases)
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_only_literal_ref_retains_intent_through_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "--initial-branch=main"]);
    std::fs::write(directory.path().join("README"), b"main branch\n").unwrap();
    git(directory.path(), &["add", "README"]);
    git(directory.path(), &["commit", "-m", "ordinary base"]);
    let main = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned();
    let (layout, _) = layout().await;
    let cancel = CancellationToken::new();
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), None).await;
    assert!(matches!(
        prepared
            .upload_capsule(&view, proof_limits(), &cancel)
            .await
            .unwrap()
            .commit(None, std::time::Duration::from_secs(60), &cancel)
            .await
            .unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;
    let report = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 999999999\n",
        "07".repeat(32)
    );
    std::fs::write(directory.path().join("report"), &report).unwrap();
    git(directory.path(), &["add", "report"]);
    git(
        directory.path(),
        &["commit", "-m", "literal on isolated feature"],
    );
    let oid = crab_git::pointer_intent::blob_id(report.as_bytes()).unwrap();
    let tip = gix_hash::ObjectId::from_hex(
        String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .as_bytes(),
    )
    .unwrap();
    let rows = std::collections::BTreeMap::from([(oid.to_string(), report.len() as u64)]);
    let (prepared, view, runtime, leases) = prepare_update(
        &layout,
        directory.path(),
        None,
        "refs/heads/feature",
        Some(tip),
    )
    .await;
    assert!(matches!(
        prepared
            .attach_literal_blobs(&rows)
            .unwrap()
            .upload_capsule(&view, proof_limits(), &cancel)
            .await
            .unwrap()
            .commit(None, std::time::Duration::from_secs(60), &cancel)
            .await
            .unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;
    let (prepared, view, runtime, leases) =
        prepare_update(&layout, directory.path(), None, "refs/heads/feature", None).await;
    assert!(matches!(
        prepared
            .upload_capsule(&view, proof_limits(), &cancel)
            .await
            .unwrap()
            .commit(None, std::time::Duration::from_secs(60), &cancel)
            .await
            .unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;
    for checkpoint in [false, true] {
        if checkpoint {
            assert!(
                crab_remote::checkpoint::publish_capsule_checkpoint(&layout, 1, LIMIT, &cancel)
                    .await
                    .unwrap()
                    .published
            );
        }
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        let captured = crab_read::capsule_protocol::open_view_from_root(
            &layout,
            root.clone(),
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: LIMIT,
                max_frontier_bytes: LIMIT,
            },
        )
        .await
        .unwrap();
        assert!(!captured.refs().contains_key("refs/heads/feature"));
        assert_eq!(captured.refs()["refs/heads/main"], main);
        assert_eq!(
            captured
                .pointer_catalog_lookup(&layout, LIMIT)
                .unwrap()
                .all_literals(layout.store())
                .await
                .unwrap(),
            rows
        );
        assert_eq!(
            crab_metadata::capsule_protocol::load_pointer_catalog_lookup_from_root(&layout, &root)
                .await
                .unwrap()
                .all_literals(layout.store())
                .await
                .unwrap(),
            rows
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_literal_selection_includes_visible_symlink_leaves_and_refuses_target_ambiguity() {
    for (target_literal, source_literal, source_mode) in [
        (false, true, "100644"),
        (true, true, "100644"),
        (true, false, "100644"),
        (true, false, "120000"),
    ] {
        let (directory, content) = content_fixture().await;
        let file = &content.files()[0];
        let bytes = crab_types::pointer::Pointer {
            file_hash: *file.file_hash(),
            size: file.size(),
            shard_hint: None,
        }
        .serialize();
        let oid = crab_git::pointer_intent::blob_id(&bytes).unwrap();
        let rows = std::collections::BTreeMap::from([(oid.to_string(), bytes.len() as u64)]);
        git(directory.path(), &["init", "--initial-branch=main"]);
        let stored = String::from_utf8(git_input(
            directory.path(),
            &["hash-object", "-w", "--stdin"],
            &bytes,
        ))
        .unwrap();
        assert_eq!(stored.trim(), oid.to_string());
        git(
            directory.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{oid},report.bin"),
            ],
        );
        git(directory.path(), &["commit", "-m", "existing symlink leaf"]);
        let (target, _) = layout().await;
        let cancel = CancellationToken::new();
        let (prepared, view, runtime, leases) = prepare(
            &target,
            directory.path(),
            if target_literal {
                None
            } else {
                Some(content.clone())
            },
        )
        .await;
        let prepared = if target_literal {
            prepared.attach_literal_blobs(&rows).unwrap()
        } else {
            prepared
        };
        assert!(matches!(
            prepared
                .upload_capsule(&view, proof_limits(), &cancel)
                .await
                .unwrap()
                .commit(None, std::time::Duration::from_secs(60), &cancel)
                .await
                .unwrap(),
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        leases.release_after_commit().await;
        runtime.shutdown().await;
        let before = crab_write::capsule_protocol::open_root(&target)
            .await
            .unwrap();
        git(
            directory.path(),
            &[
                "update-index",
                "--cacheinfo",
                &format!("{source_mode},{oid},report.bin"),
            ],
        );
        git(
            directory.path(),
            &[
                "commit",
                "--allow-empty",
                "-m",
                "exact-byte leaf from shared source",
            ],
        );
        let source = crab_storage::StoreLayout::new(
            target.store().clone(),
            "repositories/source".to_owned(),
        );
        crab_write::capsule_protocol::initialize(&source, &"2".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        let (prepared, source_before, runtime, leases) =
            prepare(&source, directory.path(), None).await;
        let prepared = if source_literal {
            prepared.attach_literal_blobs(&rows).unwrap()
        } else {
            prepared.attach_content(content).unwrap()
        };
        assert!(matches!(
            prepared
                .upload_capsule(&source_before, proof_limits(), &cancel)
                .await
                .unwrap()
                .commit(None, std::time::Duration::from_secs(60), &cancel)
                .await
                .unwrap(),
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        leases.release_after_commit().await;
        runtime.shutdown().await;
        let source_view = crab_read::capsule_protocol::open_git_view_from_root(
            &source,
            crab_write::capsule_protocol::open_root(&source)
                .await
                .unwrap(),
            crab_read::capsule_protocol::CapsuleReadLimits {
                max_capsule_bytes: LIMIT,
                max_frontier_bytes: LIMIT,
            },
        )
        .await
        .unwrap();
        let (prepared, target_view, runtime, leases) =
            prepare(&target, directory.path(), None).await;
        assert!(
            prepared.plan().pointers().is_empty(),
            "authenticated visible leaf is deliberately omitted by graph preparation"
        );
        let result = prepared
            .upload_capsule_from_shared_source(
                &target_view,
                source.repo_prefix(),
                &source_view,
                proof_limits(),
                &cancel,
            )
            .await;
        if target_literal && source_literal {
            assert!(matches!(
                result
                    .unwrap()
                    .commit(None, std::time::Duration::from_secs(60), &cancel)
                    .await
                    .unwrap(),
                crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
            ));
            let current = crab_read::capsule_protocol::open_git_view_from_root(
                &target,
                crab_write::capsule_protocol::open_root(&target)
                    .await
                    .unwrap(),
                crab_read::capsule_protocol::CapsuleReadLimits {
                    max_capsule_bytes: LIMIT,
                    max_frontier_bytes: LIMIT,
                },
            )
            .await
            .unwrap();
            assert_eq!(
                current
                    .pointer_catalog_lookup(&target, LIMIT)
                    .unwrap()
                    .all_literals(target.store())
                    .await
                    .unwrap(),
                rows
            );
        } else {
            assert!(
                result.is_err(),
                "captured source/target intent cannot be masked: target_literal={target_literal}, source_literal={source_literal}, source_mode={source_mode}; error={:?}",
                result.as_ref().err()
            );
            let after = crab_write::capsule_protocol::open_root(&target)
                .await
                .unwrap();
            assert_eq!(after.record().bytes(), before.record().bytes());
        }
        leases.release_after_commit().await;
        runtime.shutdown().await;
    }
}

/// A fork receives all branches of its source at once. The evidence of one can start
/// from the new tip of another one, whatever their names are.
#[tokio::test(flavor = "multi_thread")]
async fn shared_source_accepts_a_branch_that_continues_one_with_a_later_name() {
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "--initial-branch=main"]);
    std::fs::write(directory.path().join("README"), b"both branches\n").unwrap();
    git(directory.path(), &["add", "README"]);
    let line = |bytes| String::from_utf8(bytes).unwrap().trim().to_owned();
    let tree = line(git(directory.path(), &["write-tree"]));
    let blob = line(git(directory.path(), &["rev-parse", ":README"]));
    let commit = |parent: &str, written: u32| {
        let person = format!("Test <test@example.invalid> {written} +0000");
        let body = format!("tree {tree}\n{parent}author {person}\ncommitter {person}\n\ncommit\n");
        let args = ["hash-object", "-t", "commit", "-w", "--stdin"];
        line(git_input(directory.path(), &args, body.as_bytes()))
    };
    let main = commit("", 1);
    let feature = commit(&format!("parent {main}\n"), 2);

    let (target, _) = layout().await;
    let source =
        crab_storage::StoreLayout::new(target.store().clone(), "repositories/source".to_owned());
    let root =
        crab_write::capsule_protocol::initialize(&source, &"2".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: LIMIT,
        max_frontier_bytes: LIMIT,
    };
    let source_view = crab_read::capsule_protocol::open_git_view_from_root(&source, root, limits)
        .await
        .unwrap();
    let new = |oid: &str| Some(gix_hash::ObjectId::from_hex(oid.as_bytes()).unwrap());
    let updates = [
        ("refs/heads/feature", new(&feature)),
        ("refs/heads/main", new(&main)),
    ];
    let (prepared, view, runtime, leases) = prepare_updates(
        &target,
        directory.path(),
        None,
        &updates,
        Default::default(),
        None,
    )
    .await;
    let cancel = CancellationToken::new();
    let outcome = prepared
        .upload_capsule_from_shared_source(
            &view,
            source.repo_prefix(),
            &source_view,
            proof_limits(),
            &cancel,
        )
        .await
        .unwrap()
        .commit(None, std::time::Duration::from_secs(60), &cancel)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;

    let root = crab_write::capsule_protocol::open_root(&target)
        .await
        .unwrap();
    let view = crab_read::capsule_protocol::open_git_view_from_root(&target, root, limits)
        .await
        .unwrap();
    let mut closures = view.git_visibility_index().await.unwrap().ref_closures();
    closures.values_mut().for_each(|closure| closure.sort());
    let mut expected = [
        vec![&main, &tree, &blob],
        vec![&feature, &main, &tree, &blob],
    ];
    expected.iter_mut().for_each(|closure| closure.sort());
    assert_eq!(
        closures["refs/heads/main"].iter().collect::<Vec<_>>(),
        expected[0]
    );
    assert_eq!(
        closures["refs/heads/feature"].iter().collect::<Vec<_>>(),
        expected[1]
    );
}

/// Two requests that write the same file to two branches in one second build one commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_the_repository_has_needs_its_content_only_once() {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let head = git(directory.path(), &["rev-parse", "HEAD"]);
    let head = gix_hash::ObjectId::from_hex(head.trim_ascii()).unwrap();
    let (layout, _) = layout().await;
    let cancel = CancellationToken::new();
    for branch in ["refs/heads/main", "refs/heads/other"] {
        let (prepared, view, runtime, leases) = prepare_update(
            &layout,
            directory.path(),
            Some(content.clone()),
            branch,
            Some(head),
        )
        .await;
        let is_new = view.refs().is_empty();
        assert_eq!(prepared.content().is_some(), is_new, "{branch}");
        let outcome = prepared
            .upload_capsule(&view, proof_limits(), &cancel)
            .await
            .unwrap()
            .commit(None, std::time::Duration::from_secs(60), &cancel)
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        leases.release_after_commit().await;
        runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_native_attachment_refuses_unbound_wrong_oid_wrong_length_and_dual_literal_claims() {
    const TAGGED_PAYLOAD: ContentFile = ContentFile::new([1; 32], 7, [2; 32]);
    assert!(TAGGED_PAYLOAD.pointer_blobs().is_empty());
    for case in [
        "unbound",
        "wrong_oid",
        "wrong_length",
        "native_then_literal",
        "literal_then_native",
    ] {
        let (directory, content) = content_fixture().await;
        source_commit(directory.path(), &content);
        let (layout, _) = layout().await;
        let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), None).await;
        let original = &content.files()[0];
        let (oid, length) = original.pointer_blobs().first_key_value().unwrap();
        let (oid, length) = (*oid, *length);
        let file_hash = *original.file_hash();
        let file_size = original.size();
        let shard_hash = *original.shard_hash();
        let before = layout
            .store()
            .list_prefix(&layout.repo_path(""))
            .await
            .unwrap();
        let rows = std::collections::BTreeMap::from([(oid.to_string(), length)]);
        let result = match case {
            "unbound" => {
                let payload = PreparedContent::new(
                    content.xorbs().to_vec(),
                    content.shards().to_vec(),
                    vec![ContentFile::new(file_hash, file_size, shard_hash)],
                    LIMIT,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
                prepared.attach_content(payload)
            }
            "wrong_oid" | "wrong_length" => {
                let (claim, size) = if case == "wrong_oid" {
                    (
                        gix_hash::ObjectId::from_hex(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                            .unwrap(),
                        length,
                    )
                } else {
                    (oid, length + 1)
                };
                let content = content
                    .with_pointer_blobs(std::collections::BTreeMap::from([(
                        file_hash,
                        std::collections::BTreeMap::from([(claim, size)]),
                    )]))
                    .unwrap();
                prepared.attach_content(content)
            }
            "native_then_literal" => prepared
                .attach_content(content)
                .unwrap()
                .attach_literal_blobs(&rows),
            "literal_then_native" => prepared
                .attach_literal_blobs(&rows)
                .unwrap()
                .attach_content(content),
            _ => unreachable!(),
        };
        assert!(
            result.is_err(),
            "{case} cannot authorize native publication"
        );
        assert_eq!(
            crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            view.root().digest()
        );
        assert_eq!(
            layout
                .store()
                .list_prefix(&layout.repo_path(""))
                .await
                .unwrap(),
            before
        );
        leases.release().await;
        runtime.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_upload_rejects_changed_prepared_bytes() {
    let mut rejected = Vec::new();
    for artifact in ["content.xorb", "content.shard"] {
        let (directory, content) = content_fixture().await;
        source_commit(directory.path(), &content);
        let (layout, _) = layout().await;
        let (prepared, view, runtime, leases) =
            prepare(&layout, directory.path(), Some(content)).await;
        std::fs::write(directory.path().join(artifact), b"changed after inspection").unwrap();
        let result = prepared
            .upload_capsule(&view, proof_limits(), &CancellationToken::new())
            .await;
        leases.release().await;
        runtime.shutdown().await;
        rejected.push((artifact, result.is_err()));
    }
    assert!(
        rejected.iter().all(|(_, failed)| *failed),
        "changed artifacts must fail before ref publication: {rejected:?}"
    );
}

async fn verify_indexed_publication(
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    occupied: bool,
) {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let chunk = content
        .pointer_catalog()
        .xorbs()
        .values()
        .next()
        .unwrap()
        .chunks()[0]
        .hash()
        .to_owned();
    if occupied {
        let artifact = &content.xorbs()[0];
        layout
            .store()
            .put(
                &layout.xorb_path(&MerkleHash::from(*artifact.protocol_hash())),
                Bytes::from(std::fs::read(directory.path().join("content.xorb")).unwrap()),
            )
            .await
            .unwrap();
    }
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &CancellationToken::new())
        .await
        .unwrap();
    let result = artifacts
        .commit(
            None,
            std::time::Duration::from_secs(60),
            &CancellationToken::new(),
        )
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    assert!(matches!(
        result.unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    let hash = MerkleHash::from_hex(&chunk).unwrap();
    let candidates = crab_metadata::capsule_protocol::CapsuleChunkIndex::new(&layout)
        .candidates(layout.store(), &[hash], LIMIT)
        .await
        .expect("shared publication must populate cold native-add candidates");
    let placement = candidates.placements[&<[u8; 32]>::from(hash)].clone();
    let anchor = candidates.anchors[&placement.source_anchor_id].clone();
    let path = layout.xorb_path(&MerkleHash::from(placement.xorb_hash));
    let (body, identity) = layout.store().get_with_etag(&path).await.unwrap();
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let current = crab_read::capsule_protocol::open_git_view_from_root(
        &layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: LIMIT,
            max_frontier_bytes: LIMIT,
        },
    )
    .await
    .unwrap();
    let catalog = current.pointer_catalog().await.unwrap();
    anchor
        .validate_placement(&placement, &catalog, path.as_ref())
        .unwrap();
    assert_eq!(
        (
            anchor.origin.etag,
            anchor.origin.object_version,
            anchor.body_digest
        ),
        (
            identity.e_tag,
            identity.version,
            blake3::hash(&body).to_hex().to_string()
        )
    );
    let crab_git::pointer_detect::PointerKind::Crab(pointer) = crab_git::pointer_detect::classify(
        &std::fs::read(directory.path().join("model.bin")).unwrap(),
    ) else {
        panic!("fixture pointer");
    };
    crab_read::pointer_proof::verify_crab_pointer(
        &layout,
        &pointer,
        MerkleHash::from_hex(catalog.files().values().next().unwrap().shard_hash()).unwrap(),
        proof_limits().content,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn capsule_commit_indexes_verified_native_payload() {
    for occupied in [false, true] {
        let (layout, _) = layout().await;
        verify_indexed_publication(layout, occupied).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires CRAB_E2E_FLAT_BUCKET and explicit scratch S3 credentials"]
async fn live_capsule_preparation_publishes_and_reconstructs_native_content() {
    let bucket = std::env::var("CRAB_E2E_FLAT_BUCKET").expect("explicit scratch bucket required");
    let store =
        crab_storage::build_static_env_store(&bucket, crab_storage::StorageProviderKind::S3)
            .unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for occupied in [false, true] {
        let prefix = format!("shared-preparation/{nonce}/{occupied}");
        let layout = crab_storage::StoreLayout::with_global_prefix(
            store.clone(),
            format!("{prefix}/repo"),
            format!("{prefix}/global"),
        );
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
        verify_indexed_publication(layout, occupied).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn git_only_capsule_upload_does_not_read_historical_catalog() {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let (layout, reads) = layout().await;
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &CancellationToken::new())
        .await
        .unwrap();
    let committed = artifacts
        .commit(
            None,
            std::time::Duration::from_secs(60),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        committed,
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;
    git(directory.path(), &["rm", "model.bin"]);
    std::fs::write(directory.path().join("README.md"), b"ordinary Git update").unwrap();
    git(directory.path(), &["add", "README.md"]);
    git(
        directory.path(),
        &["commit", "-m", "replace pointer with ordinary Git file"],
    );
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), None).await;
    assert!(prepared.plan().pointers().is_empty());
    reads.0.store(0, std::sync::atomic::Ordering::Relaxed);
    let result = prepared
        .upload_capsule(&view, proof_limits(), &CancellationToken::new())
        .await;
    let count = reads.0.load(std::sync::atomic::Ordering::Relaxed);
    leases.release().await;
    runtime.shutdown().await;
    result.unwrap();
    assert_eq!(
        count, 0,
        "ordinary Git publication must not read unrelated Xet history"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn committed_capsule_survives_candidate_index_failure() {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let file = content.files()[0].clone();
    let (layout, _) = layout().await;
    // Inject the failure in the capsule owner. A retired manifest database
    // no longer participates in this publication or proves a repair boundary.
    layout
        .store()
        .put_exact(
            &layout.capsule_chunk_index_path(),
            Bytes::from_static(b"invalid capsule hint root"),
        )
        .await
        .unwrap();
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &CancellationToken::new())
        .await
        .unwrap();
    let result = artifacts
        .commit(
            None,
            std::time::Duration::from_secs(60),
            &CancellationToken::new(),
        )
        .await;
    leases.release_after_commit().await;
    runtime.shutdown().await;
    assert!(
        matches!(
            result.unwrap(),
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ),
        "repairable hint-index failure must not reject committed refs"
    );
    assert!(
        crab_metadata::capsule_protocol::CapsuleChunkIndex::new(&layout)
            .available(layout.store(), LIMIT)
            .await
            .is_err()
    );
    let tip = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(
        crab_read::capsule_protocol::read_visible_refs(&layout)
            .await
            .unwrap()
            .get("refs/heads/main"),
        Some(&tip)
    );
    let crab_git::pointer_detect::PointerKind::Crab(pointer) = crab_git::pointer_detect::classify(
        &std::fs::read(directory.path().join("model.bin")).unwrap(),
    ) else {
        panic!("fixture pointer");
    };
    crab_read::pointer_proof::verify_crab_pointer(
        &layout,
        &pointer,
        MerkleHash::from(*file.shard_hash()),
        proof_limits().content,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logged_commit_leaves_its_refs_to_the_log_owner() {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let (layout, _) = layout().await;
    let cancel = CancellationToken::new();
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    assert!(matches!(
        prepared
            .upload_capsule(&view, proof_limits(), &cancel)
            .await
            .unwrap()
            .commit(None, std::time::Duration::from_secs(60), &cancel)
            .await
            .unwrap(),
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    leases.release_after_commit().await;
    runtime.shutdown().await;
    let tip = || String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"])).unwrap();
    let first = tip();
    git(
        directory.path(),
        &["commit", "--allow-empty", "-m", "logged"],
    );
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), None).await;
    let artifacts = prepared
        .upload_capsule(&view, proof_limits(), &cancel)
        .await
        .unwrap();
    let capture = async || {
        let root = crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap();
        crab_read::capsule_protocol::CapsuleRepositoryCapture::capture(layout.clone(), root, None)
            .await
            .unwrap()
    };
    let main = "refs/heads/main";
    let head = capture().await.committed_ref_head(main).unwrap().unwrap();
    let mut accepted = None;
    let committed = artifacts
        .commit_logged(
            &"a".repeat(64),
            &std::collections::BTreeMap::from([(main.to_owned(), head)]),
            &cancel,
            |_, logged| {
                accepted = Some(logged);
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        committed,
        crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
    ));
    let logged: crab_write::capsule_protocol::LoggedPublication = accepted.unwrap();
    let leaf = layout.capsule_path(logged.accepted.leaf.hash());
    let origin = async || capture().await.ref_view().unwrap().refs()[main].clone();
    assert!(layout.store().head(&leaf).await.is_err());
    assert_eq!(origin().await, first.trim());

    let entry = crab_write::capsule_protocol::LogEntry {
        accepted: &logged.accepted,
        leaf: Some(&logged.leaf),
    };
    crab_write::capsule_protocol::install_logged(
        &layout,
        capture().await.root_snapshot().record().root(),
        &[entry],
        &mut Default::default(),
        &Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(origin().await, tip().trim());
    leases.release().await;
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn historical_pointer_lookup_preserves_declared_size_checks() {
    for size_delta in [0, 1] {
        let (directory, content) = content_fixture().await;
        let file = content.files()[0].clone();
        source_commit(directory.path(), &content);
        let (layout, _) = layout().await;
        let (prepared, view, runtime, leases) =
            prepare(&layout, directory.path(), Some(content)).await;
        let artifacts = prepared
            .upload_capsule(&view, proof_limits(), &CancellationToken::new())
            .await
            .unwrap();
        let committed = artifacts
            .commit(
                None,
                std::time::Duration::from_secs(60),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(matches!(
            committed,
            crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
        ));
        leases.release_after_commit().await;
        runtime.shutdown().await;
        // A hint changes the Git blob identity while retaining the existing file.
        // Native negotiation therefore sends a real historical-pointer dependency.
        let pointer = format!(
            "version https://crab.build/spec/v1\nfile-hash {}\nsize {}\nshard-hint {}\n",
            blake3::Hash::from_bytes(*file.file_hash()).to_hex(),
            file.size() + size_delta,
            blake3::Hash::from_bytes(*file.shard_hash()).to_hex()
        );
        std::fs::write(directory.path().join("model.bin"), pointer).unwrap();
        git(directory.path(), &["add", "model.bin"]);
        git(
            directory.path(),
            &["commit", "-m", "update pointer binding"],
        );
        let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), None).await;
        assert_eq!(prepared.plan().pointers().len(), 1);
        let result = prepared
            .upload_capsule(&view, proof_limits(), &CancellationToken::new())
            .await;
        leases.release().await;
        runtime.shutdown().await;
        assert_eq!(
            result.is_ok(),
            size_delta == 0,
            "historical pointer size delta {size_delta}"
        );
    }
}

mod ref_visibility;

mod cancellation;

mod lfs;

#[tokio::test(flavor = "multi_thread")]
async fn protected_preparation_stages_a_native_capsule_without_publishing_refs() {
    let (directory, content) = content_fixture().await;
    source_commit(directory.path(), &content);
    let (layout, _) = layout().await;
    let (prepared, view, runtime, leases) = prepare(&layout, directory.path(), Some(content)).await;
    let upload_prefix = format!("{}/staging/{}", layout.repo_prefix(), "7".repeat(32));
    let staged_layout = crab_storage::StoreLayout::new(
        layout
            .store()
            .clone()
            .with_staging_writes(upload_prefix.clone()),
        layout.repo_prefix().to_owned(),
    );
    let prepared = prepared.with_staging_layout(staged_layout).unwrap();
    let target = String::from_utf8(git(directory.path(), &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned();
    let updates = vec![crab_auth::PushRefUpdate {
        ref_name: "refs/heads/main".to_owned(),
        old_oid: None,
        new_oid: target,
    }];
    let plan = prepared
        .upload_capsule(&view, proof_limits(), &CancellationToken::new())
        .await
        .unwrap()
        .stage_protected_plan(
            &"7".repeat(32),
            &upload_prefix,
            updates.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let run_key = layout.capsule_path(&plan.run_hash).to_string();
    let staged = plan
        .staged_objects
        .iter()
        .find(|object| object.canonical_key == run_key)
        .unwrap();
    let (bytes, _) = layout
        .store()
        .get_with_etag(&object_store::path::Path::from(staged.staged_key.clone()))
        .await
        .unwrap();
    let run = crab_metadata::capsule_protocol::CapsuleRun::decode(bytes).unwrap();
    let root = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    leases.release().await;
    runtime.shutdown().await;
    assert!(
        plan.schema_version == crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION
            && plan.base_root_digest == view.root().digest()
            && plan.ref_updates == updates
            && run.transaction_ids() == [plan.transaction_id]
            && root.record().root().refs().is_empty()
    );
}
