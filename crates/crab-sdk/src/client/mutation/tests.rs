use std::{io::BufReader, path::Path, sync::Arc};

use super::*;
use crate::{GitPath, ObjectId, RefUpdate, Revision};

#[cfg(feature = "files")]
fn prepared_or_panic(result: crate::Result<PreparedMutation>) -> PreparedMutation {
    result.unwrap_or_else(|error| {
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(error) = source {
            message.push_str(&format!("\ncaused by: {error}"));
            source = error.source();
        }
        panic!("{message}");
    })
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=SDK write fixture",
            "-c",
            "user.email=sdk@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

async fn fixture(
    client: &Client,
    locator: &RepositoryLocator,
    scratch: &Path,
) -> (ObjectId, ObjectId) {
    let source = tempfile::tempdir_in(scratch).unwrap();
    git(
        source.path(),
        &["init", "--initial-branch=main", "--object-format=sha1"],
    );
    let mut commits = Vec::new();
    for content in ["first\n", "second\n"] {
        std::fs::write(source.path().join("README.md"), content).unwrap();
        git(source.path(), &["add", "README.md"]);
        git(source.path(), &["commit", "-m", "fixture"]);
        commits.push(
            ObjectId::from_hex(
                String::from_utf8(git(source.path(), &["rev-parse", "HEAD"]))
                    .unwrap()
                    .trim(),
            )
            .unwrap(),
        );
    }
    let pack = git(source.path(), &["pack-objects", "--stdout", "--all"]);
    // Subsequent preparation and SDK operations cannot use the oracle checkout.
    source.close().unwrap();
    let directory = tempfile::tempdir_in(scratch).unwrap();
    let path = directory.path().join("incoming");
    std::fs::write(&path, pack).unwrap();
    let layout = crab_storage::StoreLayout::new(
        client.0.store.clone(),
        locator.direct_prefix().unwrap().to_owned(),
    );
    client
        .initialize_remote(locator.clone(), "refs/heads/main")
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let updates = vec![
        RefUpdate::create("refs/heads/main", commits[1])
            .unwrap()
            .owner()
            .unwrap(),
        RefUpdate::create("refs/heads/old", commits[0])
            .unwrap()
            .owner()
            .unwrap(),
    ];
    let names = updates
        .iter()
        .map(|update| update.name.clone())
        .collect::<Vec<_>>();
    let ready = publication::with_leases(
        &client.0.store,
        &layout,
        names,
        LEASE_TTL,
        &cancel,
        |_, cancel| {
            let layout = &layout;
            async move {
                let captured = client
                    .0
                    .capture_repository(locator, &OperationOptions::default(), &cancel)
                    .await?;
                let repository = captured.repository;
                let visibility = captured
                    .capsule
                    .git_visibility_index()
                    .await
                    .map_err(crate::remote_error::read_error)?;
                let pack_limits = crab_git::incoming_pack::ReceiveLimits {
                    max_pack_bytes: 4 * 1024 * 1024,
                    max_objects: 1024,
                    max_object_bytes: 1024 * 1024,
                    max_inflated_bytes: 4 * 1024 * 1024,
                    max_delta_depth: 128,
                };
                let prepared = crab_remote::prepare::prepare_capsule(
                    repository,
                    visibility,
                    crab_git::incoming_pack::ScratchSpace::new(directory.path(), pack_limits),
                    Some(BufReader::new(std::fs::File::open(path)?)),
                    updates,
                    BTreeMap::new(),
                    &cancel,
                    crab_remote::prepare::Options {
                        inspect_visible_tip: None,
                        subtree: None,
                        watched_directory: None,
                        retained_tips: BTreeMap::new(),
                        borrow_closures: false,
                        history: None,
                        layout: layout.clone(),
                        graph: crab_git::receive_plan::GraphLimits {
                            max_ref_updates: 16,
                            max_graph_steps: 1024,
                            max_object_bytes: 1024 * 1024,
                            max_read_bytes: 4 * 1024 * 1024,
                        },
                        pack: pack_limits,
                        policy: |_: &str| crab_git::receive_plan::RefPolicy {
                            allow_delete: true,
                            allow_non_fast_forward: false,
                            inspect_linear_history: false,
                        },
                    },
                )
                .await?;
                let artifacts = prepared
                    .upload_capsule(
                        &captured.capsule,
                        dependency_limits(Default::default()),
                        &cancel,
                    )
                    .await?;
                assert!(matches!(
                    artifacts.commit(None, LEASE_TTL, &cancel).await?,
                    crab_remote::prepare::CapsuleCommitOutcome::Committed { .. }
                ));
                Ok::<_, Failure>(
                    readiness(client, locator, &OperationOptions::default(), &cancel).await,
                )
            }
        },
    )
    .await
    .unwrap();
    assert!(matches!(ready, Readiness::Ready { .. }));
    (commits[0], commits[1])
}

pub(super) fn memory_client() -> Client {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([42; 32])
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            crab_storage::StorageProviderKind::S3,
            "memory-test",
            "bucket",
        ));
    Client(Arc::new(super::super::ClientState {
        store,
        namespace: "memory-test".to_owned(),
        #[cfg(feature = "files")]
        cache: None,
        #[cfg(all(feature = "files", feature = "service"))]
        retention: Default::default(),
        operations: crate::runtime::Operations::default(),
        git: Arc::new(crab_remote_git::RemoteGitRuntime::default()),
        direct_store_configured: true,
        #[cfg(feature = "local")]
        local_store: None,
        #[cfg(feature = "local")]
        local_tools: None,
        #[cfg(feature = "local")]
        local_execution_policy: crate::LocalExecutionPolicy::Untrusted,
        #[cfg(feature = "service")]
        managed: None,
        #[cfg(feature = "service")]
        direct_cdn: None,
        #[cfg(feature = "service")]
        cdn_consumer: crab_storage::cdn::CdnConsumer::Sdk,
    }))
}

async fn tagged_repository_client() -> (
    Client,
    crab_storage::StoreLayout<crab_storage::Store>,
    Arc<crab_storage::test_support::CountingObjectStore>,
) {
    let counter = Arc::new(crab_storage::test_support::CountingObjectStore::new(
        Arc::new(object_store::memory::InMemory::new()),
    ));
    let mut client = memory_client();
    Arc::get_mut(&mut client.0).unwrap().store = crab_storage::Store::new(counter.clone())
        .with_target_identity([7; 32])
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            crab_storage::StorageProviderKind::S3,
            "memory-test",
            "bucket",
        ));
    let layout = crab_storage::StoreLayout::new(client.0.store.clone(), "repository".to_owned());
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crab-metadata/tests/fixtures/capsule-v1/repository");
    let mut pending = vec![directory.clone()];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
                continue;
            }
            let path = entry.path();
            let relative = path
                .strip_prefix(&directory)
                .unwrap()
                .components()
                .map(|component| component.as_os_str().to_str().unwrap())
                .collect::<Vec<_>>()
                .join("/");
            layout
                .store()
                .put_overwrite(
                    &layout.repo_path(&relative),
                    std::fs::read(path).unwrap().into(),
                )
                .await
                .unwrap();
        }
    }
    (client, layout, counter)
}

#[tokio::test(flavor = "multi_thread")]
async fn tagged_v6_resume_is_read_only_after_an_actual_format_upgrade() {
    for committed in [false, true] {
        let (client, layout, counter) = tagged_repository_client().await;
        let original = include_str!("../../../tests/fixtures/recovery-v6/direct-native.json");
        let token = RecoveryToken::from_json(original).unwrap();
        if committed {
            let root = crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap();
            let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
                root.record().digest(),
                token.plan_id(),
                token
                    .batch()
                    .edits()
                    .iter()
                    .map(|edit| {
                        let update = edit.owner().unwrap();
                        crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                            update.name,
                            update.old.map(|oid| oid.to_string()),
                            update.new.map(|oid| oid.to_string()),
                            None,
                        )
                    })
                    .collect(),
            )
            .unwrap();
            let intent = crab_metadata::capsule_protocol::prepare_capsule_plan(
                layout.store(),
                &layout,
                &transaction,
                &"c".repeat(64),
            )
            .await
            .unwrap();
            let record = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
                intent.activation_id().to_owned(),
                transaction.id().unwrap(),
            )
            .unwrap()
            .commit()
            .unwrap();
            layout
                .store()
                .put_overwrite(
                    &layout.capsule_committed_transaction_path(record.activation_id()),
                    record.encode().unwrap(),
                )
                .await
                .unwrap();
        }
        let upgraded = crab_remote::checkpoint::upgrade_repository_format(
            &layout,
            8 * 1024 * 1024,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(upgraded.record().root().format(), 2);
        let puts = counter.put_requests();
        let scratch = tempfile::tempdir().unwrap();
        let missing = scratch.path().join("must-not-be-created");
        let outcome = client
            .resume_mutation(token, missing.clone(), OperationOptions::default())
            .await
            .unwrap();
        let recovered = match outcome {
            MutationOutcome::Committed { receipt, .. } if committed => {
                receipt.recovery_token().to_json().unwrap()
            }
            MutationOutcome::Indeterminate { recovery } if !committed => {
                recovery.to_json().unwrap()
            }
            outcome => panic!("unexpected historical recovery: {outcome:?}"),
        };
        assert_eq!(recovered, original.trim());
        assert_eq!(counter.put_requests(), puts);
        assert!(!missing.exists());
        assert_eq!(
            crab_write::capsule_protocol::open_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            upgraded.record().digest()
        );
        client.close().await.unwrap();
    }
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn tagged_repository_refuses_new_native_commit_before_recovery_or_content_uploads() {
    let (client, layout, counter) = tagged_repository_client().await;
    let root = crab_write::capsule_protocol::open_root(&layout)
        .await
        .unwrap();
    let repository = client
        .open_remote_with_options(
            RepositoryLocator::new("repository").unwrap(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let base = repository
        .snapshot(Revision::branch("main").unwrap())
        .await
        .unwrap()
        .commit_id()
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0).unwrap();
    let before = (counter.put_requests(), counter.multipart_starts());
    let scratch = tempfile::tempdir().unwrap();
    let bytes = b"native content must not upload into a read-only tagged root".repeat(1024);
    let result = repository
        .prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"requires explicit upgrade\n".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::hydrated(
                    GitPath::new("model.bin").unwrap(),
                    crate::EntryMode::Regular,
                    bytes.len() as u64,
                    std::io::Cursor::new(bytes),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await;
    let error = result
        .err()
        .unwrap_or_else(|| panic!("a tagged root must refuse new durable preparation"));
    assert_eq!(error.kind(), ErrorKind::UnsupportedCapability);
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    let mut format_refusal = false;
    while let Some(error) = cause {
        format_refusal |= matches!(
            error.downcast_ref::<crab_metadata::error::MetadataError>(),
            Some(
                crab_metadata::error::MetadataError::RepositoryFormatUpgradeRequired {
                    found: 1,
                    supported: 2
                }
            )
        );
        cause = error.source();
    }
    assert!(
        format_refusal,
        "the exact captured format refusal must remain typed"
    );
    assert_eq!((counter.put_requests(), counter.multipart_starts()), before);
    assert_eq!(
        crab_write::capsule_protocol::open_root(&layout)
            .await
            .unwrap()
            .record()
            .digest(),
        root.record().digest()
    );
    client.close().await.unwrap();
}

#[cfg(feature = "service")]
#[tokio::test]
async fn tagged_v6_managed_resume_requires_no_http_resolver_or_scratch() {
    let client = memory_client();
    let original = include_str!("../../../tests/fixtures/recovery-v6/managed-native.json");
    let token = RecoveryToken::from_json(original).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let missing = scratch.path().join("must-not-be-created");
    let result = client
        .resume_mutation(token, missing.clone(), OperationOptions::default())
        .await
        .unwrap();
    let MutationOutcome::Indeterminate { recovery } = result else {
        panic!("tagged managed recovery must retain uncertainty");
    };
    assert_eq!(recovery.to_json().unwrap(), original.trim());
    assert!(!missing.exists());
    client.close().await.unwrap();
    assert!(
        client
            .resume_mutation(recovery, missing, OperationOptions::default())
            .await
            .is_err()
    );
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn remote_commit_deduplicates_identical_hydrated_edits_with_exact_oid_bindings() {
    let payload = b"identical verified native payload".repeat(4096);
    verify_two_native_payloads([payload.clone(), payload]).await;
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn remote_commit_reuses_verified_chunks_across_distinct_hydrated_edits() {
    let pattern = |bytes: usize, salt: u64| {
        (0..bytes)
            .map(|offset| {
                (offset as u64)
                    .wrapping_mul(2_654_435_761)
                    .wrapping_add(salt.wrapping_mul(1_103_515_245))
                    .wrapping_shr(11) as u8
            })
            .collect::<Vec<_>>()
    };
    let shared = pattern(3 * 1024 * 1024, 17);
    let payloads = [29, 41].map(|salt| {
        let mut bytes = pattern(1024 * 1024, salt);
        bytes.extend_from_slice(&shared);
        bytes
    });
    let chunks = payloads.each_ref().map(|bytes| {
        let mut chunker = crab_xet::chunker::GearChunker::new();
        let mut chunks = chunker.feed(bytes);
        chunks.extend(chunker.finalize());
        chunks
            .into_iter()
            .map(|chunk| chunk.hash)
            .collect::<std::collections::HashSet<_>>()
    });
    assert!(
        chunks[0].intersection(&chunks[1]).count() > 8,
        "fixture must exercise shared CDC chunks"
    );
    verify_two_native_payloads(payloads).await;
}

#[cfg(feature = "files")]
async fn verify_two_native_payloads(payloads: [Vec<u8>; 2]) {
    let mut client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    Arc::get_mut(&mut client.0).unwrap().cache = Some(
        crate::ContentCache::new(&scratch.path().join("content-cache"), 16 * 1024 * 1024).unwrap(),
    );
    let (_, base) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0).unwrap();
    let edits = ["first.bin", "second.bin"]
        .into_iter()
        .zip(&payloads)
        .map(|(path, payload)| {
            crate::FileEdit::hydrated(
                GitPath::new(path).unwrap(),
                crate::EntryMode::Regular,
                payload.len() as u64,
                std::io::Cursor::new(payload.clone()),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let prepared = prepared_or_panic(
        repo.prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"same payload twice\n".to_vec(),
            )
            .unwrap(),
            edits,
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await,
    );
    let commit = prepared.commit_id().unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&prepared.recovery_token().to_json().unwrap()).unwrap();
    assert_eq!(json["version"], 7);
    assert_eq!(
        json["request"]["content"]["files"]
            .as_array()
            .unwrap()
            .len(),
        if payloads[0] == payloads[1] { 1 } else { 2 }
    );
    assert!(matches!(
        prepared.execute().await.unwrap(),
        MutationOutcome::Committed { .. }
    ));
    let current = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let snapshot = current.snapshot(Revision::commit(commit)).await.unwrap();
    for (path, payload) in ["first.bin", "second.bin"].into_iter().zip(payloads) {
        let raw = snapshot
            .read_blob(GitPath::new(path).unwrap())
            .await
            .unwrap();
        let oid = crab_git::pointer_intent::blob_id(&raw).unwrap().to_string();
        let binding = json["request"]["content"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|file| file["git_blobs"].get(oid.as_str()))
            .unwrap();
        assert_eq!(*binding, raw.len() as u64);
        let mut stream = snapshot
            .open_file(GitPath::new(path).unwrap())
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await.unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, payload);
    }
    client.close().await.unwrap();
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn same_payload_native_and_literal_encodings_keep_distinct_exact_git_intent() {
    let mut client = memory_client();
    let scratch = tempfile::tempdir().unwrap();
    Arc::get_mut(&mut client.0).unwrap().cache = Some(
        crate::ContentCache::new(&scratch.path().join("content-cache"), 8 * 1024 * 1024).unwrap(),
    );
    let locator = RepositoryLocator::new("repository").unwrap();
    let (_, base) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0).unwrap();
    let payload = b"native bytes with a literal report describing the same hash".repeat(8192);
    let report = crab_types::pointer::Pointer {
        file_hash: *blake3::hash(&payload).as_bytes(),
        size: payload.len() as u64,
        shard_hint: None,
    }
    .serialize();
    let prepared = prepared_or_panic(
        repo.prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"separate exact Git meanings\n".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::hydrated(
                    GitPath::new("model.bin").unwrap(),
                    crate::EntryMode::Regular,
                    payload.len() as u64,
                    std::io::Cursor::new(payload.clone()),
                )
                .unwrap(),
                crate::FileEdit::git(
                    GitPath::new("report.bin").unwrap(),
                    crate::EntryMode::Regular,
                    report.len() as u64,
                    std::io::Cursor::new(report.clone()),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await,
    );
    let commit = prepared.commit_id().unwrap();
    let token = prepared.recovery_token().clone();
    drop(prepared);
    assert!(matches!(
        client
            .resume_mutation(
                token,
                scratch.path().to_owned(),
                OperationOptions::default()
            )
            .await
            .unwrap(),
        MutationOutcome::Committed { .. }
    ));
    let current = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let snapshot = current.snapshot(Revision::commit(commit)).await.unwrap();
    let native = snapshot
        .read_blob(GitPath::new("model.bin").unwrap())
        .await
        .unwrap();
    assert_ne!(
        native.as_ref(),
        report,
        "the advisory encoding remains a distinct Git identity"
    );
    for (path, expected) in [("model.bin", payload), ("report.bin", report)] {
        let mut stream = snapshot
            .open_file(GitPath::new(path).unwrap())
            .await
            .unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await.unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, expected);
    }
    client.close().await.unwrap();
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn explicit_git_pointer_shaped_edits_preserve_all_git_modes() {
    for mode in [
        crate::EntryMode::Regular,
        crate::EntryMode::Executable,
        crate::EntryMode::Symlink,
    ] {
        let client = memory_client();
        let locator = RepositoryLocator::new("repository").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let (_, base) = fixture(&client, &locator, scratch.path()).await;
        let repo = client
            .open_remote_with_options(locator.clone(), OperationOptions::default())
            .await
            .unwrap();
        let identity =
            crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0)
                .unwrap();
        let report = format!(
            "version https://crab.build/spec/v1\nfile-hash {}\nsize {}\n",
            "07".repeat(32),
            u64::MAX
        )
        .into_bytes();
        let prepared = prepared_or_panic(
            repo.prepare_commit(
                crate::CommitOptions::new(
                    base,
                    "refs/heads/main",
                    Some(base),
                    identity.clone(),
                    identity,
                    b"exact Git bytes\n".to_vec(),
                )
                .unwrap(),
                vec![
                    crate::FileEdit::git(
                        GitPath::new("report.bin").unwrap(),
                        mode,
                        report.len() as u64,
                        std::io::Cursor::new(report.clone()),
                    )
                    .unwrap(),
                ],
                scratch.path().to_owned(),
                OperationOptions::default(),
            )
            .await,
        );
        let commit = prepared.commit_id().unwrap();
        let token = prepared.recovery_token().clone();
        drop(prepared);
        assert!(matches!(
            client
                .resume_mutation(
                    token,
                    scratch.path().to_owned(),
                    OperationOptions::default()
                )
                .await
                .unwrap(),
            MutationOutcome::Committed { .. }
        ));
        let current = client
            .open_remote_with_options(locator, OperationOptions::default())
            .await
            .unwrap();
        let snapshot = current.snapshot(Revision::commit(commit)).await.unwrap();
        assert_eq!(
            snapshot
                .read_blob(GitPath::new("report.bin").unwrap())
                .await
                .unwrap()
                .as_ref(),
            report
        );
        client.close().await.unwrap();
    }
}

#[test]
fn recovery_downloads_are_admitted_as_one_aggregate_budget() {
    let content = crate::mutation::ContentBinding {
        lfs: Vec::new(),
        xorbs: vec![crate::mutation::ContentArtifactBinding {
            protocol_hash: [1; 32],
            body_hash: [2; 32],
            size: 6,
        }],
        shards: vec![crate::mutation::ContentArtifactBinding {
            protocol_hash: [3; 32],
            body_hash: [4; 32],
            size: 5,
        }],
        files: vec![crate::mutation::ContentFileBinding {
            file_hash: [5; 32],
            size: 7,
            shard_hash: [3; 32],
            git_blobs: None,
        }],
    };
    let input = PackInput::Staged {
        pack_id: "a".repeat(64),
        size: 2,
        plan_id: "b".repeat(64),
    };
    let limits = crate::ReadLimits {
        max_fetched_bytes: 12,
        ..Default::default()
    };

    let error = validate_recovery_budget(&input, Some(&content), limits).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::LimitExceeded);
}

#[test]
fn recovery_lfs_payloads_share_entry_request_and_byte_budgets() {
    let content = crate::mutation::ContentBinding {
        xorbs: Vec::new(),
        shards: Vec::new(),
        files: Vec::new(),
        lfs: [6, 5]
            .into_iter()
            .enumerate()
            .map(|(index, size)| crate::mutation::ContentArtifactBinding {
                protocol_hash: [index as u8; 32],
                body_hash: [3; 32],
                size,
            })
            .collect(),
    };
    let input = PackInput::Staged {
        pack_id: "a".repeat(64),
        plan_id: "b".repeat(64),
        size: 2,
    };
    for limits in [
        crate::ReadLimits {
            max_fetched_bytes: 12,
            ..Default::default()
        },
        crate::ReadLimits {
            max_storage_requests: 2,
            ..Default::default()
        },
        crate::ReadLimits {
            max_entries: 1,
            ..Default::default()
        },
    ] {
        assert!(
            matches!(validate_recovery_budget(&input, Some(&content), limits), Err(error) if error.kind() == ErrorKind::LimitExceeded)
        );
    }
}

#[tokio::test]
async fn reconciliation_deadline_drains_a_delayed_receipt_read() {
    let mut client = memory_client();
    let store = client.0.store.clone();
    let delayed = object_store::throttle::ThrottledStore::new(
        store.inner().clone(),
        object_store::throttle::ThrottleConfig {
            wait_get_per_call: Duration::from_secs(60),
            ..Default::default()
        },
    );
    Arc::get_mut(&mut client.0).unwrap().store = crab_storage::Store::new(Arc::new(delayed))
        .with_target_identity(*store.target_identity().unwrap());
    let token = RecoveryToken::new(
        *store.target_identity().unwrap(),
        &RepositoryLocator::new("repository").unwrap(),
        RefBatch::new(vec![
            RefUpdate::create("refs/tags/v1", ObjectId::from_hex(&"a".repeat(40)).unwrap())
                .unwrap(),
        ])
        .unwrap(),
        None,
        None,
        &std::collections::BTreeMap::new(),
        None,
    )
    .unwrap();
    let options = OperationOptions::default()
        .with_timeout(Duration::from_millis(10))
        .unwrap();
    let result =
        tokio::time::timeout(Duration::from_secs(1), client.reconcile(token, options)).await;
    let closed = tokio::time::timeout(Duration::from_secs(1), client.close()).await;
    assert!(matches!(result, Ok(Err(error)) if error.kind() == ErrorKind::Timeout));
    assert!(matches!(closed, Ok(Ok(()))));
}

#[tokio::test(flavor = "multi_thread")]
async fn atomic_ref_edits_preserve_recovery_after_refs_change() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (first, second) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let batch = RefBatch::new(vec![RefUpdate::create("refs/tags/v1", second).unwrap()]).unwrap();
    let prepared = repo
        .prepare_ref_update(
            batch,
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let token = RecoveryToken::from_json(&prepared.recovery_token().to_json().unwrap()).unwrap();
    assert!(matches!(
        client
            .reconcile(token.clone(), OperationOptions::default())
            .await
            .unwrap(),
        MutationOutcome::Indeterminate { .. }
    ));
    let MutationOutcome::Committed { receipt, readiness } = prepared.execute().await.unwrap()
    else {
        panic!("expected commitment")
    };
    assert!(matches!(readiness, Readiness::Ready { .. }));
    let transaction = receipt.transaction_id().to_owned();
    let changed = repo
        .prepare_ref_update(
            RefBatch::new(vec![
                RefUpdate::delete("refs/tags/v1", second).unwrap(),
                RefUpdate::update("refs/heads/main", second, first).unwrap(),
            ])
            .unwrap()
            .with_policy(WritePolicy::ForceWithLease),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        changed.execute().await.unwrap(),
        MutationOutcome::Committed { .. }
    ));
    let MutationOutcome::Committed { receipt, .. } = client
        .reconcile(token.clone(), OperationOptions::default())
        .await
        .unwrap()
    else {
        panic!("historical proof was lost")
    };
    assert_eq!(receipt.transaction_id(), transaction);
    let current = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let content = current
        .snapshot(Revision::branch("main").unwrap())
        .await
        .unwrap()
        .read_blob(GitPath::new("README.md").unwrap())
        .await
        .unwrap();
    assert_eq!(content.as_ref(), b"first\n");
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn competing_writer_rejects_the_whole_prepared_batch() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (first, second) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let first_batch = RefBatch::new(vec![
        RefUpdate::create("refs/tags/stale", second).unwrap(),
        RefUpdate::update("refs/heads/main", second, first).unwrap(),
    ])
    .unwrap()
    .with_policy(WritePolicy::ForceWithLease);
    let prepared = repo
        .prepare_ref_update(
            first_batch,
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let competitor = repo
        .prepare_ref_update(
            RefBatch::new(vec![
                RefUpdate::update("refs/heads/main", second, first).unwrap(),
            ])
            .unwrap()
            .with_policy(WritePolicy::ForceWithLease),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        competitor.execute().await.unwrap(),
        MutationOutcome::Committed { .. }
    ));
    assert!(matches!(
        prepared.execute().await.unwrap(),
        MutationOutcome::Rejected { .. }
    ));
    let refs = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .refs()
        .await
        .unwrap();
    assert!(
        !refs
            .entries()
            .iter()
            .any(|reference| reference.name() == "refs/tags/stale")
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_commit_retains_its_pack_and_executes_directly() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, base) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0).unwrap();
    let content = b"direct execution\n".to_vec();
    let prepared = repo
        .prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"direct commit\n".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::git(
                    GitPath::new("README.md").unwrap(),
                    crate::EntryMode::Regular,
                    content.len() as u64,
                    std::io::Cursor::new(content.clone()),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let commit = prepared.commit_id().unwrap();
    assert!(
        prepared
            .directories
            .iter()
            .all(|directory| directory.path().exists())
    );
    assert!(matches!(
        prepared.execute().await.unwrap(),
        MutationOutcome::Committed {
            readiness: Readiness::Ready { .. },
            ..
        }
    ));
    let snapshot = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .snapshot(Revision::commit(commit))
        .await
        .unwrap();
    assert_eq!(
        snapshot
            .read_blob(GitPath::new("README.md").unwrap())
            .await
            .unwrap()
            .as_ref(),
        content
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn initial_commit_bootstraps_an_initialized_repository() {
    let client = memory_client();
    let locator = RepositoryLocator::new("empty").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    client
        .initialize_remote(locator.clone(), "refs/heads/main")
        .await
        .unwrap();
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, 0).unwrap();
    let content = b"first content\n".to_vec();
    let prepared = repo
        .prepare_commit(
            crate::CommitOptions::initial(
                "refs/heads/main",
                identity.clone(),
                identity,
                b"initial commit\n".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::git(
                    GitPath::new("README.md").unwrap(),
                    crate::EntryMode::Regular,
                    content.len() as u64,
                    std::io::Cursor::new(content.clone()),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let commit = prepared.commit_id().unwrap();
    assert!(matches!(
        prepared.execute().await.unwrap(),
        MutationOutcome::Committed { .. }
    ));
    let snapshot = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .snapshot(Revision::commit(commit))
        .await
        .unwrap();
    assert!(snapshot.commit().await.unwrap().parents.is_empty());
    assert_eq!(
        snapshot
            .read_blob(GitPath::new("README.md").unwrap())
            .await
            .unwrap()
            .as_ref(),
        content
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_commit_rejects_mis_sized_streams_before_publication() {
    for (declared, bytes) in [(2, b"x".as_slice()), (1, b"xx".as_slice())] {
        let client = memory_client();
        let locator = RepositoryLocator::new("repository").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let (_, base) = fixture(&client, &locator, scratch.path()).await;
        let repo = client
            .open_remote_with_options(locator.clone(), OperationOptions::default())
            .await
            .unwrap();
        let identity =
            crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1, 0).unwrap();
        let result = repo
            .prepare_commit(
                crate::CommitOptions::new(
                    base,
                    "refs/heads/main",
                    Some(base),
                    identity.clone(),
                    identity,
                    b"invalid stream".to_vec(),
                )
                .unwrap(),
                vec![
                    crate::FileEdit::git(
                        GitPath::new("new.txt").unwrap(),
                        crate::EntryMode::Regular,
                        declared,
                        std::io::Cursor::new(bytes.to_vec()),
                    )
                    .unwrap(),
                ],
                scratch.path().to_owned(),
                OperationOptions::default(),
            )
            .await;
        let Err(error) = result else {
            panic!("mis-sized stream was accepted")
        };
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        let refs = client
            .open_remote_with_options(locator, OperationOptions::default())
            .await
            .unwrap()
            .refs()
            .await
            .unwrap();
        assert_eq!(
            refs.entries()
                .iter()
                .find(|entry| entry.name() == "refs/heads/main")
                .unwrap()
                .target(),
            base
        );
        client.close().await.unwrap();
    }
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn remote_commit_streams_git_and_hydrated_content_and_resumes_from_its_pack() {
    let mut client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let cache = scratch.path().join("content-cache");
    Arc::get_mut(&mut client.0).unwrap().cache =
        Some(crate::ContentCache::new(&cache, 4 * 1024 * 1024).unwrap());
    let (_, base) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity =
        crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1_700_000_000, -420)
            .unwrap();
    let text = b"created without a checkout\n".to_vec();
    let large = vec![b'x'; 2 * 1024 * 1024];
    let prepared = prepared_or_panic(
        repo.prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"remote edit\n".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::git(
                    GitPath::new("README.md").unwrap(),
                    crate::EntryMode::Regular,
                    text.len() as u64,
                    std::io::Cursor::new(text.clone()),
                )
                .unwrap(),
                crate::FileEdit::hydrated(
                    GitPath::new("large.bin").unwrap(),
                    crate::EntryMode::Executable,
                    large.len() as u64,
                    std::io::Cursor::new(large.clone()),
                )
                .unwrap(),
                crate::FileEdit::hydrated(
                    GitPath::new("empty.bin").unwrap(),
                    crate::EntryMode::Regular,
                    0,
                    std::io::Cursor::new(Vec::<u8>::new()),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await,
    );
    let commit = prepared.commit_id().unwrap();
    let token = RecoveryToken::from_json(&prepared.recovery_token().to_json().unwrap()).unwrap();
    drop(prepared);
    assert!(matches!(
        client
            .resume_mutation(
                token,
                scratch.path().to_owned(),
                OperationOptions::default()
            )
            .await
            .unwrap(),
        MutationOutcome::Committed {
            readiness: Readiness::Ready { .. },
            ..
        }
    ));
    let current = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let snapshot = current.snapshot(Revision::commit(commit)).await.unwrap();
    let actual_text = snapshot
        .read_blob(GitPath::new("README.md").unwrap())
        .await
        .unwrap();
    assert_eq!(actual_text.as_ref(), text);
    let raw_pointer = snapshot
        .read_blob(GitPath::new("large.bin").unwrap())
        .await
        .unwrap();
    assert!(raw_pointer.starts_with(b"version https://crab.build/spec/v1\n"));
    let mut stream = snapshot
        .open_file(GitPath::new("large.bin").unwrap())
        .await
        .unwrap();
    let mut hydrated = Vec::new();
    while let Some(chunk) = stream.next().await.unwrap() {
        hydrated.extend_from_slice(&chunk);
    }
    assert_eq!(hydrated, large);
    let mut empty = snapshot
        .open_file(GitPath::new("empty.bin").unwrap())
        .await
        .unwrap();
    assert!(empty.next().await.unwrap().is_none());
    client.close().await.unwrap();
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn recovered_hydrated_content_rejects_a_changed_xorb_without_moving_refs() {
    resume_with_changed(|layout, token| {
        let xorb = &token.content().unwrap().xorbs[0];
        let hash = crab_xet::hash::MerkleHash::from(xorb.protocol_hash);
        let path = layout.capsule_plan_recovery_xorb_path(token.plan_id(), &hash);
        (path, xorb.size)
    })
    .await;
}

#[cfg(feature = "files")]
#[tokio::test(flavor = "multi_thread")]
async fn a_recovered_pack_that_changed_moves_no_refs() {
    resume_with_changed(|layout, token| {
        let path = layout.capsule_plan_recovery_pack_path(token.plan_id());
        (path, token.pack().unwrap().1)
    })
    .await;
}

/// Resume a saved commit whose object at the named path has other bytes of that length.
#[cfg(feature = "files")]
async fn resume_with_changed(
    saved: impl FnOnce(
        &crab_storage::StoreLayout<crab_storage::Store>,
        &RecoveryToken,
    ) -> (object_store::path::Path, u64),
) {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, base) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let identity = crate::CommitIdentity::new("SDK author", "sdk@example.invalid", 1, 0).unwrap();
    let prepared = prepared_or_panic(
        repo.prepare_commit(
            crate::CommitOptions::new(
                base,
                "refs/heads/main",
                Some(base),
                identity.clone(),
                identity,
                b"native content".to_vec(),
            )
            .unwrap(),
            vec![
                crate::FileEdit::hydrated(
                    GitPath::new("large.bin").unwrap(),
                    crate::EntryMode::Regular,
                    2 * 1024 * 1024,
                    std::io::Cursor::new(vec![b'x'; 2 * 1024 * 1024]),
                )
                .unwrap(),
            ],
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await,
    );
    let token = prepared.recovery_token().clone();
    let layout = crab_storage::StoreLayout::new(
        client.0.store.clone(),
        locator.direct_prefix().unwrap().to_owned(),
    );
    let (path, size) = saved(&layout, &token);
    client.0.store.delete(&path).await.unwrap();
    client
        .0
        .store
        .put_exact(&path, bytes::Bytes::from(vec![0; size as usize]))
        .await
        .unwrap();
    drop(prepared);

    let error = client
        .resume_mutation(
            token,
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Corruption);
    let refs = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .refs()
        .await
        .unwrap();
    assert_eq!(
        refs.entries()
            .iter()
            .find(|entry| entry.name() == "refs/heads/main")
            .unwrap()
            .target(),
        base
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_never_replays_an_unresolved_prior_intent() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, tip) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let prepared = repo
        .prepare_ref_update(
            RefBatch::new(vec![RefUpdate::create("refs/tags/uncertain", tip).unwrap()]).unwrap(),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let token = prepared.recovery_token().clone();
    drop(prepared);
    let layout = crab_storage::StoreLayout::new(
        client.0.store.clone(),
        locator.direct_prefix().unwrap().to_owned(),
    );
    let root = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
        root.record().digest(),
        token.plan_id(),
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/tags/uncertain",
            None,
            Some(tip.to_string()),
            None,
        )],
    )
    .unwrap();
    crab_metadata::capsule_protocol::prepare_capsule_plan(
        &client.0.store,
        &layout,
        &transaction,
        &"a".repeat(64),
    )
    .await
    .unwrap();
    let outcome = client
        .resume_mutation(
            token.clone(),
            scratch.path().join("absent"),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let refs = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .refs()
        .await
        .unwrap();
    client.close().await.unwrap();
    assert!(
        matches!(outcome, MutationOutcome::Indeterminate { recovery } if recovery.plan_id() == token.plan_id())
    );
    assert!(
        !refs
            .entries()
            .iter()
            .any(|entry| entry.name() == "refs/tags/uncertain")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_ref_plan_resumes_after_preparation_is_dropped() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, tip) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let prepared = repo
        .prepare_ref_update(
            RefBatch::new(vec![RefUpdate::create("refs/tags/resumed", tip).unwrap()]).unwrap(),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let json = prepared.recovery_token().to_json().unwrap();
    let directory = prepared.directories[0].path().to_owned();
    drop(prepared);
    assert!(!directory.exists());
    let token = RecoveryToken::from_json(&json).unwrap();
    let first = client
        .resume_mutation(
            token.clone(),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    // A committed plan must resolve before touching scratch or rebuilding its now-stale request.
    let second = client
        .resume_mutation(
            token,
            scratch.path().join("absent"),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    client.close().await.unwrap();
    let transaction = |outcome| match outcome {
        MutationOutcome::Committed { receipt, .. } => receipt.transaction_id().to_owned(),
        outcome => panic!("resume did not retain commitment: {outcome:?}"),
    };
    assert_eq!(transaction(first), transaction(second));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_execution_of_one_token_never_replays() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (_, tip) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap();
    let batch = RefBatch::new(vec![
        RefUpdate::create("refs/tags/shared-plan", tip).unwrap(),
    ])
    .unwrap();
    let first = repo
        .prepare_ref_update(
            batch.clone(),
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .unwrap();
    let token = RecoveryToken::from_json(&first.recovery_token().to_json().unwrap()).unwrap();
    let (first, second) = tokio::join!(
        first.execute(),
        client.resume_mutation(
            token.clone(),
            scratch.path().to_owned(),
            OperationOptions::default()
        ),
    );
    let mut transactions = Vec::new();
    for result in [first, second] {
        match result {
            Ok(MutationOutcome::Committed { receipt, .. }) => {
                transactions.push(receipt.transaction_id().to_owned());
            }
            Err(error) if error.kind() == ErrorKind::Conflict => {}
            result => panic!("unexpected same-plan result: {result:?}"),
        }
    }
    let recovered = client
        .reconcile(token, OperationOptions::default())
        .await
        .unwrap();
    client.close().await.unwrap();
    let MutationOutcome::Committed { receipt, .. } = recovered else {
        panic!("same-plan recovery lost commitment: {recovered:?}");
    };
    assert!(
        !transactions.is_empty() && transactions.iter().all(|id| id == receipt.transaction_id())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_admission_respects_the_publication_boundary() {
    for during_execution in [true, false] {
        let client = memory_client();
        let locator = RepositoryLocator::new("repository").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let (_, tip) = fixture(&client, &locator, scratch.path()).await;
        let repo = client
            .open_remote_with_options(locator, OperationOptions::default())
            .await
            .unwrap();
        let prepared = repo
            .prepare_ref_update(
                RefBatch::new(vec![RefUpdate::create("refs/tags/budget", tip).unwrap()]).unwrap(),
                scratch.path().to_owned(),
                OperationOptions::default(),
            )
            .await
            .unwrap();
        let token = prepared.recovery_token().clone();
        let limited = OperationOptions::default()
            .with_limits(crate::ReadLimits {
                max_storage_requests: 1,
                ..Default::default()
            })
            .unwrap();
        let outcome = if during_execution {
            let result = prepared.execute().with_options(limited).await;
            let refs = repo.refresh().await.unwrap().refs().await.unwrap();
            let published = refs
                .entries()
                .iter()
                .any(|reference| reference.name() == "refs/tags/budget");
            client.close().await.unwrap();
            // Native capture precedes upload and must fit admission. Only a
            // readiness failure after commitment may return Committed/Pending.
            assert!(
                matches!(result, Err(error) if error.kind() == ErrorKind::LimitExceeded)
                    && !published
            );
            continue;
        } else {
            assert!(matches!(
                prepared.execute().await.unwrap(),
                MutationOutcome::Committed {
                    readiness: Readiness::Ready { .. },
                    ..
                }
            ));
            client.reconcile(token.clone(), limited).await.unwrap()
        };
        let MutationOutcome::Committed { receipt, readiness } = outcome else {
            panic!("readiness exhaustion must retain commitment");
        };
        assert_eq!(
            readiness,
            Readiness::Pending,
            "execution={during_execution}"
        );
        let recovered = client
            .reconcile(token, OperationOptions::default())
            .await
            .unwrap();
        assert!(
            matches!(recovered, MutationOutcome::Committed { receipt: recovered, readiness: Readiness::Ready { .. } } if recovered.transaction_id() == receipt.transaction_id())
        );
        client.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rewind_requires_explicit_force_with_lease() {
    let client = memory_client();
    let locator = RepositoryLocator::new("repository").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let (first, second) = fixture(&client, &locator, scratch.path()).await;
    let repo = client
        .open_remote_with_options(locator.clone(), OperationOptions::default())
        .await
        .unwrap();
    let batch = RefBatch::new(vec![
        RefUpdate::update("refs/heads/main", second, first).unwrap(),
    ])
    .unwrap();
    let error = repo
        .prepare_ref_update(
            batch,
            scratch.path().to_owned(),
            OperationOptions::default(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Conflict);
    let refs = client
        .open_remote_with_options(locator, OperationOptions::default())
        .await
        .unwrap()
        .refs()
        .await
        .unwrap();
    assert_eq!(
        refs.entries()
            .iter()
            .find(|reference| reference.name() == "refs/heads/main")
            .unwrap()
            .target(),
        second
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS prefix and environment credentials"]
async fn ref_batches_rustfs_recover_without_git_after_restart() {
    const PHASE: &str = "CRAB_SDK_REF_TEST_PHASE";
    const SCRATCH: &str = "CRAB_SDK_REF_TEST_SCRATCH";
    let bucket = std::env::var("QUALIFICATION_BUCKET").unwrap();
    let prefix = std::env::var("QUALIFICATION_PREFIX").unwrap();
    assert!(prefix.starts_with("qualification/sdk-ref-"));
    let locator = RepositoryLocator::new(&prefix).unwrap();
    let client = Client::builder()
        .direct_store(crate::DirectStoreOptions::s3_from_env(&bucket).unwrap())
        .build()
        .unwrap();
    if let Ok(phase) = std::env::var(PHASE) {
        let scratch = PathBuf::from(std::env::var_os(SCRATCH).unwrap());
        let saved = scratch.join("recovery.json");
        if phase == "initialize" {
            client
                .initialize_remote(locator.clone(), "refs/heads/main")
                .await
                .unwrap();
            let refs = client
                .open(crate::OpenOptions::remote(locator))
                .await
                .unwrap()
                .remote()
                .unwrap()
                .refs()
                .await
                .unwrap();
            assert_eq!(refs.head(), Some("refs/heads/main"));
            assert!(refs.entries().is_empty());
        } else if phase == "prepare" {
            let repo = client
                .open(crate::OpenOptions::remote(locator.clone()))
                .await
                .unwrap();
            let tip = repo
                .remote()
                .unwrap()
                .refs()
                .await
                .unwrap()
                .entries()
                .iter()
                .find(|reference| reference.name() == "refs/heads/main")
                .unwrap()
                .target();
            let prepared = repo
                .remote()
                .unwrap()
                .prepare_ref_update(
                    RefBatch::new(vec![RefUpdate::create("refs/tags/recover", tip).unwrap()])
                        .unwrap(),
                    scratch.clone(),
                )
                .await
                .unwrap();
            // Persist before crossing native publication; a new process gets only this token.
            std::fs::write(&saved, prepared.recovery_token().to_json().unwrap()).unwrap();
            // Windows FlushFileBuffers requires a writable handle.
            std::fs::OpenOptions::new()
                .write(true)
                .open(&saved)
                .unwrap()
                .sync_all()
                .unwrap();
            drop(prepared);
        } else if phase == "execute" {
            let token =
                RecoveryToken::from_json(&std::fs::read_to_string(&saved).unwrap()).unwrap();
            let MutationOutcome::Committed { receipt, readiness } =
                client.resume_remote(token, scratch.clone()).await.unwrap()
            else {
                panic!("expected direct commitment")
            };
            assert!(matches!(readiness, Readiness::Ready { .. }));
            std::fs::write(scratch.join("transaction"), receipt.transaction_id()).unwrap();
        } else if phase == "advance" {
            let repo = client
                .open(crate::OpenOptions::remote(locator.clone()))
                .await
                .unwrap();
            let tip = repo
                .remote()
                .unwrap()
                .refs()
                .await
                .unwrap()
                .entries()
                .iter()
                .find(|reference| reference.name() == "refs/tags/recover")
                .unwrap()
                .target();
            let prepared = repo
                .remote()
                .unwrap()
                .prepare_ref_update(
                    RefBatch::new(vec![RefUpdate::delete("refs/tags/recover", tip).unwrap()])
                        .unwrap(),
                    scratch.clone(),
                )
                .await
                .unwrap();
            assert!(matches!(
                prepared.execute().await.unwrap(),
                MutationOutcome::Committed {
                    readiness: Readiness::Ready { .. },
                    ..
                }
            ));
        } else {
            let options = if phase == "pending" {
                OperationOptions::default()
                    .with_limits(crate::ReadLimits {
                        max_storage_requests: 1,
                        ..Default::default()
                    })
                    .unwrap()
            } else {
                OperationOptions::default()
            };
            if phase == "pending" {
                assert_eq!(
                    client
                        .open(crate::OpenOptions::remote(locator.clone()))
                        .with_options(options.clone())
                        .await
                        .err()
                        .unwrap()
                        .kind(),
                    ErrorKind::LimitExceeded
                );
            } else {
                let refs = client
                    .open(crate::OpenOptions::remote(locator.clone()))
                    .await
                    .unwrap()
                    .remote()
                    .unwrap()
                    .refs()
                    .await
                    .unwrap();
                assert!(
                    !refs
                        .entries()
                        .iter()
                        .any(|reference| reference.name() == "refs/tags/recover")
                );
            }
            let token = RecoveryToken::from_json(&std::fs::read_to_string(saved).unwrap()).unwrap();
            if phase == "pending" {
                assert!(matches!(
                    client
                        .resume_remote(token.clone(), scratch.join("absent"))
                        .with_options(options.clone())
                        .await
                        .unwrap(),
                    MutationOutcome::Committed {
                        readiness: Readiness::Pending,
                        ..
                    }
                ));
            }
            let MutationOutcome::Committed { receipt, readiness } = client
                .reconcile_remote(token)
                .with_options(options)
                .await
                .unwrap()
            else {
                panic!("saved token must prove the historical commit")
            };
            assert_eq!(
                receipt.transaction_id(),
                std::fs::read_to_string(scratch.join("transaction")).unwrap()
            );
            if phase == "pending" {
                assert_eq!(readiness, Readiness::Pending);
            }
        }
        client.close().await.unwrap();
        return;
    }

    let scratch = tempfile::tempdir().unwrap();
    let no_tools = scratch.path().join("empty-path");
    std::fs::create_dir(&no_tools).unwrap();
    let run = |phase: &str| {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "client::mutation::tests::ref_batches_rustfs_recover_without_git_after_restart",
                "--ignored",
                "--nocapture",
            ])
            .env(PHASE, phase)
            .env(SCRATCH, scratch.path())
            .env("PATH", &no_tools)
            .env("GIT_EXEC_PATH", &no_tools)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "phase {phase}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    run("initialize");
    fixture(&client, &locator, scratch.path()).await;
    run("prepare");
    run("execute");
    run("pending");
    run("advance");
    let layout = crab_storage::StoreLayout::new(client.0.store.clone(), prefix);
    let cancel = CancellationToken::new();
    let checkpoint = publication::with_leases(
        &client.0.store,
        &layout,
        Vec::<String>::new(),
        LEASE_TTL,
        &cancel,
        |_, cancel| {
            let layout = &layout;
            async move {
                crab_remote::checkpoint::publish_capsule_checkpoint(
                    layout,
                    1,
                    16 * 1024 * 1024,
                    &cancel,
                )
                .await
                .map_err(|source| {
                    Failure::Sdk(Error::with_source(
                        ErrorKind::Io,
                        "native recovery checkpoint failed",
                        source,
                    ))
                })
            }
        },
    )
    .await
    .unwrap();
    assert!(checkpoint.published);
    let token = RecoveryToken::from_json(
        &std::fs::read_to_string(scratch.path().join("recovery.json")).unwrap(),
    )
    .unwrap();
    let receipt = crab_metadata::capsule_protocol::read_capsule_plan_receipt(
        &client.0.store,
        &layout,
        token.plan_id(),
    )
    .await
    .unwrap()
    .unwrap();
    // Compaction can retire a mutable coordinator. Historical SDK proof must
    // survive from the immutable committed activation in a fresh process.
    client
        .0
        .store
        .delete(&layout.capsule_transaction_path(receipt.committed_activation_id()))
        .await
        .unwrap();
    run("historical");
    client.close().await.unwrap();
}
