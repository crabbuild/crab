use std::sync::{Arc, Mutex};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    AcceptedRef, CapsuleGitPack, CapsuleRefEdit, CapsuleSection, CapsuleSectionKind,
    CapsuleTransaction, CapsuleVisibilityDelta, CheckpointPointer, HistorySegment,
    HistorySegmentState, PackLayer, PackRange, RepositoryRoot,
};
use crab_metadata::git_visibility::GitVisibilityEdit;
use crab_storage::{StorageObservation, StorageObserver, StorageOperation, StorageOutcome};
use object_store::memory::InMemory;

use super::*;

const TEST_LIMITS: CapsuleReadLimits = CapsuleReadLimits {
    max_capsule_bytes: 1024 * 1024,
    max_frontier_bytes: 8 * 1024 * 1024,
};

#[tokio::test]
async fn partial_retained_runs_do_not_become_complete_repack_input() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let mut view = open_view_from_root_for_repack(&router, root, TEST_LIMITS)
        .await
        .unwrap();
    assert!(matches!(
        view.repack_capsules().unwrap(),
        std::borrow::Cow::Owned(capsules) if capsules.len() == 1
    ));

    // Model another admitted source whose body was not selected for retention.
    // The complete tiny cached run cannot stand in for this missing source.
    let pointer = &view.capsule_run_pointers()[0];
    let uncached = CapsulePointer::new(
        "f".repeat(64),
        pointer.size(),
        pointer.control_offset(),
        pointer.control_size(),
        pointer.footer_hash(),
        pointer.level(),
        pointer.transaction_ids().to_vec(),
        pointer.newest_base_root_digest(),
    )
    .unwrap();
    view.capsule_run_pointers.push(uncached);
    assert!(matches!(
        view.repack_capsules().unwrap(),
        std::borrow::Cow::Borrowed(capsules) if capsules.is_empty()
    ));
}

#[derive(Default)]
struct RecordingObserver {
    observations: Mutex<Vec<StorageObservation>>,
}

fn visibility_index(
    refs: BTreeMap<String, Vec<String>>,
) -> crab_metadata::git_visibility::GitVisibilityIndex {
    let pack_index_hash = if refs.is_empty() {
        String::new()
    } else {
        "0".repeat(64)
    };
    crab_metadata::git_visibility::GitVisibilityIndex::new(0, pack_index_hash, "0".repeat(64), refs)
        .unwrap()
}

impl StorageObserver for RecordingObserver {
    fn started(&self, _operation: StorageOperation) {}

    fn finished(&self, observation: StorageObservation) {
        self.observations.lock().unwrap().push(observation);
    }
}

async fn seed_one_capsule(inner: Arc<InMemory>, pointer_transaction_id: Option<String>) {
    seed_one_capsule_with_visibility(inner, pointer_transaction_id, None).await;
}

async fn seed_one_capsule_with_visibility(
    inner: Arc<InMemory>,
    pointer_transaction_id: Option<String>,
    visibility: Option<CapsuleVisibilityDelta>,
) {
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from_static(b"PACK capsule-protocol read test"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        visibility
            .map(|delta| {
                CapsuleSection::new(CapsuleSectionKind::VisibilityDelta, delta.encode().unwrap())
            })
            .into_iter()
            .collect(),
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    store
        .put(&router.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let mut transaction_ids = run.transaction_ids();
    if let Some(pointer_transaction_id) = pointer_transaction_id {
        transaction_ids[0] = pointer_transaction_id;
    }
    let pointer_transaction_id = transaction_ids[0].clone();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        transaction_ids,
        run.newest_base_root_digest(),
    )
    .unwrap();
    let next = initial
        .root()
        .advance(
            initial.digest(),
            std::collections::BTreeMap::from([("refs/heads/main".to_owned(), "2".repeat(40))]),
            std::collections::BTreeMap::new(),
            vec![pointer],
            &pointer_transaction_id,
        )
        .unwrap();
    let root = RootRecord::encode(next).unwrap();
    store
        .create_strict(&router.capsule_root_path(), root.bytes().clone())
        .await
        .unwrap();
}

async fn seed_prepared_multi_ref(
    inner: Arc<InMemory>,
    commit_record: bool,
    publish_marker: bool,
) -> crab_metadata::capsule_protocol::CapsuleTransactionRecord {
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    seed_multi_ref_at_root(inner, commit_record, publish_marker, initial).await
}

async fn seed_multi_ref_at_root(
    inner: Arc<InMemory>,
    commit_record: bool,
    publish_marker: bool,
    initial: RootRecord,
) -> crab_metadata::capsule_protocol::CapsuleTransactionRecord {
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    store
        .create_strict(&router.capsule_root_path(), initial.bytes().clone())
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![
            CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None),
            CapsuleRefEdit::new("refs/heads/feature", None, Some("3".repeat(40)), None),
        ],
    )
    .unwrap();
    let transaction_id = transaction.id().unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([
        (
            "refs/heads/main".to_owned(),
            GitVisibilityEdit::from_delta_objects(
                None,
                "2".repeat(40),
                vec!["2".repeat(40)],
                Vec::new(),
            ),
        ),
        (
            "refs/heads/feature".to_owned(),
            GitVisibilityEdit::from_delta_objects(
                None,
                "3".repeat(40),
                vec!["3".repeat(40)],
                Vec::new(),
            ),
        ),
    ]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from_static(b"PACK capsule-protocol multi-ref read test"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    store
        .put(&router.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let activation_id = "5".repeat(64);
    for edit in transaction.edits() {
        let head = crab_metadata::capsule_protocol::CapsuleRefHead::from_root(
            edit.ref_name(),
            initial.root().ref_epoch().to_owned(),
            None,
            None,
        )
        .unwrap();
        let state = if initial.root().linked_refs() {
            head.visible(&BTreeSet::new()).append_linked(
                edit.ref_name(),
                edit.new_oid(),
                edit.peeled_oid(),
                &pointer,
                &Default::default(),
            )
        } else {
            head.visible(&BTreeSet::new()).successor(
                edit.new_oid().map(str::to_owned),
                edit.peeled_oid().map(str::to_owned),
                transaction_id.clone(),
                vec![pointer.clone()],
            )
        }
        .unwrap();
        let prepared = head
            .prepare(
                head.visible(&BTreeSet::new()).clone(),
                activation_id.clone(),
                state,
            )
            .unwrap();
        store
            .create_strict(
                &router.capsule_ref_head_path(
                    &crab_metadata::capsule_protocol::capsule_ref_name_key(edit.ref_name()),
                ),
                prepared.encode().unwrap(),
            )
            .await
            .unwrap();
    }
    let preparing = crab_metadata::capsule_protocol::CapsuleTransactionRecord::preparing(
        activation_id.clone(),
        transaction_id,
    )
    .unwrap();
    let record = if commit_record {
        preparing.commit().unwrap()
    } else {
        preparing
    };
    store
        .create_strict(
            &router.capsule_transaction_path(&activation_id),
            record.encode().unwrap(),
        )
        .await
        .unwrap();
    if publish_marker {
        store
            .create_strict(
                &router.capsule_committed_transaction_path(&activation_id),
                record.encode().unwrap(),
            )
            .await
            .unwrap();
    }
    record
}

fn layered_member_read(path: &str, start: u64, seed: char) -> LayeredMemberRead {
    layered_member_read_with_pack_size(path, start, seed, 10)
}

fn layered_member_read_with_pack_size(
    path: &str,
    start: u64,
    seed: char,
    pack_size: usize,
) -> LayeredMemberRead {
    let bytes = |length: usize| vec![seed as u8; length];
    let sidecar_start = start + pack_size as u64;
    let pack = PackRange::new(start, &bytes(pack_size)).unwrap();
    let index = PackRange::new(sidecar_start, &bytes(10)).unwrap();
    let reverse = PackRange::new(sidecar_start + 10, &bytes(10)).unwrap();
    let locator = PackRange::new(sidecar_start + 20, &bytes(10)).unwrap();
    let member =
        PackMemberDescriptor::new(pack, index, reverse, locator, "0".repeat(40), 1, Vec::new())
            .unwrap();
    LayeredMemberRead {
        source_path: object_store::path::Path::from(path),
        source_size: sidecar_start + 30,
        pack_id: crab_xet::hash::MerkleHash::from_hex(&seed.to_string().repeat(64)).unwrap(),
        member,
    }
}

fn dense_layered_payload_members(
    count: usize,
    pack_size: usize,
) -> (Vec<LayeredPayloadMemberRead>, u64) {
    let stride = u64::try_from(pack_size).unwrap() + 30;
    let source_size = stride * u64::try_from(count).unwrap();
    let members = (0..count)
        .map(|index| {
            let start = u64::try_from(index).unwrap() * stride;
            let seed = char::from(b"0123456789abcdef"[index % 16]);
            let mut member = layered_member_read_with_pack_size("runs/a", start, seed, pack_size);
            member.source_size = source_size;
            LayeredPayloadMemberRead {
                member,
                complete_local: false,
            }
        })
        .collect();
    (members, source_size)
}

#[test]
fn dense_layered_admission_uses_one_combined_window() {
    let (members, source_size) = dense_layered_payload_members(16, 1024 * 1024);
    let selected = (0..members.len()).collect::<BTreeSet<_>>();
    let plan =
        plan_layered_admission_payload_windows(&members, &selected, &BTreeSet::new(), 0).unwrap();
    assert!(matches!(plan, LayeredPayloadWindowPlan::Separate { .. }));
    let plan = plan_layered_admission_payload_windows(&members, &selected, &selected, 0).unwrap();
    let LayeredPayloadWindowPlan::Combined(windows) = plan else {
        panic!("authenticated dense members should share one combined source window");
    };

    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].range, 0..source_size);
}

#[test]
fn authenticated_run_admission_allows_combined_payload_before_index_reads() {
    let (members, _) = dense_layered_payload_members(1, 1024);
    let member = &members[0].member.member;
    let oid = ObjectId::from_hex(b"0123456789012345678901234567890123456789").unwrap();
    let admitted = BTreeMap::from([(
        member.pack().blake3().to_owned(),
        vec![oid.as_bytes().try_into().unwrap()],
    )]);
    let allowed = BTreeSet::from([oid]);
    let required = allowed.clone();

    let result = pre_admit_layered_members(
        &members,
        Path::new("."),
        Some(&admitted),
        Some((&allowed, &required)),
    )
    .unwrap();

    assert_eq!(result, LayeredMemberPreAdmission::Proven);
}

#[test]
fn unauthorized_run_member_is_rejected_before_payload_planning() {
    let (members, _) = dense_layered_payload_members(1, 1024);
    let member = &members[0].member.member;
    let oid = ObjectId::from_hex(b"0123456789012345678901234567890123456789").unwrap();
    let admitted = BTreeMap::from([(
        member.pack().blake3().to_owned(),
        vec![oid.as_bytes().try_into().unwrap()],
    )]);
    let unauthorized = ObjectId::from_hex(b"1123456789012345678901234567890123456789").unwrap();
    let allowed = BTreeSet::from([unauthorized]);
    let required = BTreeSet::from([unauthorized]);

    let result = pre_admit_layered_members(
        &members,
        Path::new("."),
        Some(&admitted),
        Some((&allowed, &required)),
    )
    .unwrap();

    assert_eq!(result, LayeredMemberPreAdmission::Rejected);
}

#[test]
fn missing_run_admission_requires_sidecar_first_fallback() {
    let (members, _) = dense_layered_payload_members(1, 1024);
    let oid = ObjectId::from_hex(b"0123456789012345678901234567890123456789").unwrap();
    let allowed = BTreeSet::from([oid]);
    let required = allowed.clone();

    let result =
        pre_admit_layered_members(&members, Path::new("."), None, Some((&allowed, &required)))
            .unwrap();

    assert_eq!(result, LayeredMemberPreAdmission::NeedsSidecars);
}

#[test]
fn sparse_layered_admission_keeps_split_ranges_when_combining_overfetches() {
    let (members, _) = dense_layered_payload_members(16, 1024 * 1024);
    let selected = BTreeSet::from([0, 15]);
    let plan = plan_layered_admission_payload_windows(&members, &selected, &selected, 0).unwrap();
    let LayeredPayloadWindowPlan::Separate { sidecars, packs } = plan else {
        panic!("sparse selected members should keep bounded split ranges");
    };

    assert_eq!(sidecars.len(), 2);
    assert_eq!(packs.len(), 2);
}

#[test]
fn layered_payload_windows_coalesce_selected_members() {
    let members = vec![
        LayeredPayloadMemberRead {
            member: layered_member_read("runs/a", 0, 'a'),
            complete_local: false,
        },
        LayeredPayloadMemberRead {
            member: layered_member_read("runs/a", 50, 'b'),
            complete_local: false,
        },
    ];
    let windows = plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Full).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].range, 0..90);
    assert_eq!(windows[0].member_indices, [0, 1]);
    assert_eq!(windows[0].useful_bytes, 80);
}

#[test]
fn layered_pack_windows_coalesce_selected_members_up_to_sixty_four_mib() {
    let pack_size = 4 * 1024 * 1024;
    let members = (0..5)
        .map(|index| LayeredPayloadMemberRead {
            member: layered_member_read_with_pack_size(
                "runs/a",
                index * (pack_size as u64 + 30),
                char::from(b'a' + u8::try_from(index).unwrap()),
                pack_size,
            ),
            complete_local: false,
        })
        .collect::<Vec<_>>();

    let windows = plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Packs).unwrap();

    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].range.end, 5 * pack_size as u64 + 120);
    assert_eq!(windows[0].useful_bytes, 5 * pack_size as u64);
}

#[test]
fn layered_payload_windows_skip_local_pack_bodies() {
    let members = vec![LayeredPayloadMemberRead {
        member: layered_member_read("runs/a", 0, 'a'),
        complete_local: true,
    }];
    let windows = plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Full).unwrap();
    assert_eq!(windows[0].range, 10..40);
}

#[test]
fn layered_pack_identity_uses_authenticated_descriptor_hashes() {
    let member = layered_member_read("runs/a", 0, 'a').member;
    let identity = verified_layered_pack_identity(&member).unwrap();

    assert_eq!(identity.git_sha1, [0; 20]);
    assert_eq!(identity.content_hash, *blake3::hash(&[b'a'; 10]).as_bytes());
}

#[test]
fn layered_payload_windows_split_direct_fetch_ranges() {
    let members = vec![LayeredPayloadMemberRead {
        member: layered_member_read("runs/a", 0, 'a'),
        complete_local: false,
    }];
    let sidecars =
        plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Sidecars).unwrap();
    let packs = plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Packs).unwrap();
    assert_eq!(sidecars[0].range, 10..40);
    assert_eq!(packs[0].range, 0..10);
}

#[test]
fn full_layered_windows_coalesce_metadata_gaps_but_bound_reads() {
    let members = vec![
        LayeredPayloadMemberRead {
            member: layered_member_read("runs/a", 0, 'a'),
            complete_local: false,
        },
        LayeredPayloadMemberRead {
            member: layered_member_read("runs/a", 8 * 1024 * 1024, 'b'),
            complete_local: false,
        },
    ];
    let full = plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Full).unwrap();
    let sidecars =
        plan_layered_payload_windows(&members, LayeredPayloadWindowMode::Sidecars).unwrap();
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].range, 0..(8 * 1024 * 1024 + 40));
    assert_eq!(sidecars.len(), 2);
}

#[tokio::test]
async fn stale_ref_epoch_is_invisible_to_ref_reads() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    let root =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    store
        .create_strict(&router.capsule_root_path(), root.bytes().clone())
        .await
        .unwrap();
    let transaction_id = "2".repeat(64);
    let pointer = CapsulePointer::new(
        "3".repeat(64),
        2,
        1,
        1,
        "5".repeat(64),
        0,
        vec![transaction_id.clone()],
        root.digest(),
    )
    .unwrap();
    let old = crab_metadata::capsule_protocol::CapsuleRefHead::from_root(
        "refs/heads/main",
        "9".repeat(64),
        None,
        None,
    )
    .unwrap();
    let state = old
        .successor_state(
            &BTreeSet::new(),
            Some("4".repeat(40)),
            None,
            transaction_id,
            vec![pointer],
        )
        .unwrap();
    let stale = old.commit(state).unwrap();
    store
        .create_strict(
            &router.capsule_ref_head_path(&crab_metadata::capsule_protocol::capsule_ref_name_key(
                "refs/heads/main",
            )),
            stale.encode().unwrap(),
        )
        .await
        .unwrap();
    let snapshot = load_root(&router).await.unwrap();

    let refs = read_visible_refs_from_root(&router, &snapshot)
        .await
        .unwrap();

    assert!(refs.is_empty());
}

#[tokio::test]
async fn one_compacted_capsule_view_captures_stable_transaction_and_ref_indexes() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());

    let view = open_view(&router, TEST_LIMITS).await.unwrap();

    assert_eq!(view.root().root().generation(), 1);
    assert_eq!(view.capsules().len(), 1);
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::List,
            StorageOperation::List,
            StorageOperation::Get,
        ]
    );
}

#[tokio::test]
async fn metadata_run_control_preserves_missing_dependency_error() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let store = Store::new(inner);
    let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let pointer = &root.record().root().capsule_frontier()[0];
    store
        .delete(&router.capsule_path(pointer.hash()))
        .await
        .unwrap();
    assert!(matches!(
        load_run_control(&router, pointer).await,
        Err(ReadError::Metadata(
            crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::NotFound { .. }
            }
        ))
    ));
}

#[tokio::test]
async fn fetch_only_catalog_capture_is_distinct_from_an_authenticated_miss() {
    for frontier in [false, true] {
        let inner = Arc::new(InMemory::new());
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner.clone()).with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".into());
        if frontier {
            seed_one_capsule(inner, None).await;
        } else {
            let root = RootRecord::encode(
                RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
            )
            .unwrap();
            router
                .store()
                .create_strict(&router.capsule_root_path(), root.bytes().clone())
                .await
                .unwrap();
        }
        let root = load_root(&router).await.unwrap();
        let fetch = open_view_from_root_with_layered_control(&router, root.clone(), TEST_LIMITS)
            .await
            .unwrap();
        observer.observations.lock().unwrap().clear();
        if !frontier {
            let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
            let cancel = CancellationToken::new();
            let repository = fetch
                .git_repository_from_store(
                    router.clone(),
                    crab_remote_git::RepositoryIdentity::new("memory", "raw-fetch", 1).unwrap(),
                    runtime.clone(),
                    crab_remote_git::RepositoryOptions::default(),
                    1024 * 1024,
                    &cancel,
                    None,
                )
                .await
                .unwrap();
            let operation = repository
                .operation(crab_remote_git::OperationKind::UploadPack, &cancel)
                .await
                .unwrap();
            assert!(matches!(
                operation.literal_blobs().await,
                Err(crab_remote_git::Error::RepositoryState {
                    reason: crab_remote_git::RepositoryStateError::IncompletePointerCatalog
                })
            ));
            operation.finish(Ok(())).await.unwrap();
            runtime.shutdown().await;
        }
        assert!(matches!(
            fetch.pointer_catalog_lookup(&router, 1024 * 1024),
            Err(ReadError::IncompleteCatalogView)
        ));
        assert!(matches!(
            fetch.pointer_catalog().await,
            Err(ReadError::IncompleteCatalogView)
        ));
        assert!(matches!(
            fetch.pointer_catalog_shard_hashes().await,
            Err(ReadError::IncompleteCatalogView)
        ));
        assert!(matches!(
            verify_reachable_dependencies(
                &router,
                &fetch,
                CapsuleDependencyLimits {
                    max_git_bytes: 1024 * 1024,
                    pointer_scan: crab_git::walk::PointerScanLimits {
                        objects: 16,
                        lookups: 64,
                        allocation_bytes: 1024 * 1024
                    },
                },
                &CancellationToken::new(),
            )
            .await,
            Err(ReadError::IncompleteCatalogView)
        ));
        let workspace = tempfile::tempdir().unwrap();
        for cancelled in [false, true] {
            let cancel = CancellationToken::new();
            if cancelled {
                cancel.cancel();
            }
            let result = verify_captured_installed_pointer_bytes(
                &router,
                &workspace.path().join("absent.git"),
                &fetch,
                crab_git::walk::PointerScanLimits {
                    objects: 16,
                    lookups: 64,
                    allocation_bytes: 1024 * 1024,
                },
                &cancel,
            )
            .await;
            if cancelled {
                assert!(matches!(result, Err(ReadError::Cancelled)));
            } else {
                assert!(matches!(result, Err(ReadError::IncompleteCatalogView)));
            }
        }
        assert!(observer.observations.lock().unwrap().is_empty());
        let complete = open_git_view_from_root(&router, root, TEST_LIMITS)
            .await
            .unwrap();
        assert!(
            complete
                .pointer_catalog_shard_hashes()
                .await
                .unwrap()
                .is_empty()
        );
        let lookup = complete
            .pointer_catalog_lookup(&router, 1024 * 1024)
            .unwrap();
        assert!(
            lookup
                .files(router.store(), &["f".repeat(64)])
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn metadata_view_preserves_complete_state_without_frontier_body_reads() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let complete = open_view_from_root_with_control(&router, root.clone(), TEST_LIMITS)
        .await
        .unwrap();
    observer.observations.lock().unwrap().clear();

    let metadata = open_view_from_root_with_metadata(&router, root, TEST_LIMITS)
        .await
        .unwrap();

    assert_eq!(
        metadata.git_snapshot().unwrap(),
        complete.git_snapshot().unwrap()
    );
    assert_eq!(
        metadata.pointer_catalog().await.unwrap(),
        complete.pointer_catalog().await.unwrap()
    );
    assert!(metadata.capsules().is_empty());
    let observations = observer.observations.lock().unwrap();
    assert!(
        !observations
            .iter()
            .any(|read| read.operation == StorageOperation::Get)
    );
    assert!(
        observations
            .iter()
            .any(|read| read.operation == StorageOperation::Range)
    );
}

#[tokio::test]
async fn reconciled_visibility_remains_pinned_and_returns_independent_indexes() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".into());
    let root = load_root(&router).await.unwrap();
    for metadata_only in [false, true] {
        let view = if metadata_only {
            open_view_from_root_with_metadata(&router, root.clone(), TEST_LIMITS).await
        } else {
            open_view_from_root_with_control(&router, root.clone(), TEST_LIMITS).await
        }
        .unwrap();
        let expected = view.git_visibility_index().await.unwrap();
        let clone = view.clone();
        let mut edited = view.git_visibility_index().await.unwrap();
        for name in view.refs().keys() {
            edited.remove_ref(name);
        }
        assert_eq!(clone.git_visibility_index().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn owned_visibility_transfer_reuses_dictionary_and_preserves_captured_state() {
    for committed in [false, true] {
        let inner = Arc::new(InMemory::new());
        seed_prepared_multi_ref(inner.clone(), committed, committed).await;
        let router = StoreLayout::new(Store::new(inner), "repositories/test".into());
        let root = load_root(&router).await.unwrap();
        let mut view = open_view_from_root_with_metadata(&router, root, TEST_LIMITS)
            .await
            .unwrap();
        let expected = view.git_visibility_index().await.unwrap();
        let snapshot = view.git_snapshot().unwrap();
        let dictionary = view
            .reconciled_visibility
            .as_ref()
            .unwrap()
            .objects()
            .as_ptr();
        let taken = view.take_git_visibility_index().await.unwrap();
        assert_eq!(taken.objects().as_ptr(), dictionary);
        assert_eq!(taken, expected);
        assert_eq!(view.git_visibility_index().await.unwrap(), expected);
        assert_eq!(view.git_snapshot().unwrap(), snapshot);
    }
}

#[tokio::test]
async fn shared_and_paged_visibility_transfer_preserves_independent_proofs() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".into());
    let root = load_root(&router).await.unwrap();
    for paged in [false, true] {
        let mut view = if paged {
            open_git_view_from_root(&router, root.clone(), TEST_LIMITS).await
        } else {
            open_view_from_root_with_metadata(&router, root.clone(), TEST_LIMITS).await
        }
        .unwrap();
        let other = view.clone();
        let expected = other.git_visibility_index().await.unwrap();
        let mut taken = view.take_git_visibility_index().await.unwrap();
        assert_eq!(taken, expected);
        for name in view.refs().keys() {
            taken.remove_ref(name);
        }
        assert_eq!(view.git_visibility_index().await.unwrap(), expected);
        assert_eq!(other.git_visibility_index().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn git_metadata_view_preserves_references_visibility_and_catalog() {
    for committed in [false, true] {
        let inner = Arc::new(InMemory::new());
        seed_prepared_multi_ref(inner.clone(), committed, committed).await;
        let router = StoreLayout::new(Store::new(inner), "repositories/test".into());
        let root = load_root(&router).await.unwrap();
        let complete = open_view_from_root_with_metadata(&router, root.clone(), TEST_LIMITS)
            .await
            .unwrap();
        let git = open_git_view_from_root(&router, root, TEST_LIMITS)
            .await
            .unwrap();
        assert_eq!(
            (
                git.git_snapshot().unwrap(),
                git.git_visibility_index().await.unwrap(),
                git.pointer_catalog().await.unwrap()
            ),
            (
                complete.git_snapshot().unwrap(),
                complete.git_visibility_index().await.unwrap(),
                complete.pointer_catalog().await.unwrap()
            )
        );
    }
}

#[tokio::test]
async fn git_catalog_queries_leave_unrelated_run_history_cold() {
    use crab_metadata::capsule_protocol::{
        FileCatalogEntry, ShardCatalogEntry, XorbCatalogEntry, XorbChunkEntry,
    };
    for count in [100, 10_000] {
        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(observer.clone());
        let router = StoreLayout::new(store.clone(), "repositories/catalog-query".into());
        let initial = RootRecord::encode(
            RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap(),
        )
        .unwrap();
        let transaction = CapsuleTransaction::new(
            initial.digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                None,
                Some("2".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let mut catalog = PointerCatalog::new();
        for index in 0..count {
            let xorb = format!("{:064x}", index + 1_000_000);
            let shard = format!("{:064x}", index + 3_000_000);
            catalog
                .insert_xorb(
                    xorb.clone(),
                    XorbCatalogEntry::new(
                        99,
                        "e".repeat(64),
                        vec![XorbChunkEntry::new(
                            format!("{:064x}", index + 2_000_000),
                            7,
                        )],
                    ),
                )
                .unwrap();
            catalog
                .insert_shard(shard.clone(), ShardCatalogEntry::new(80, vec![xorb]))
                .unwrap();
            catalog
                .insert_file(format!("{index:064x}"), FileCatalogEntry::new(7, shard))
                .unwrap();
        }
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![CapsuleSection::new(
                CapsuleSectionKind::CatalogDelta,
                catalog.encode_delta().unwrap(),
            )],
        )
        .unwrap();
        let run = CapsuleRun::leaf(capsule).unwrap();
        store
            .put(&router.capsule_path(run.hash()), run.bytes().clone())
            .await
            .unwrap();
        let pointer = CapsulePointer::new(
            run.hash(),
            run.bytes().len() as u64,
            run.control_offset(),
            run.control_size(),
            run.footer_hash(),
            run.level(),
            run.transaction_ids(),
            run.newest_base_root_digest(),
        )
        .unwrap();
        let next = initial
            .root()
            .advance(
                initial.digest(),
                BTreeMap::from([("refs/heads/main".into(), "2".repeat(40))]),
                BTreeMap::new(),
                vec![pointer],
                &transaction.id().unwrap(),
            )
            .unwrap();
        let root = RootRecord::encode(next).unwrap();
        store
            .create_strict(&router.capsule_root_path(), root.bytes().clone())
            .await
            .unwrap();
        observer.observations.lock().unwrap().clear();
        let root = load_root(&router).await.unwrap();
        let view = open_git_view_from_root(
            &router,
            root,
            CapsuleReadLimits {
                max_capsule_bytes: 64 * 1024 * 1024,
                max_frontier_bytes: 64 * 1024 * 1024,
            },
        )
        .await
        .unwrap();
        let opening = observer
            .observations
            .lock()
            .unwrap()
            .iter()
            .map(|read| read.bytes_read)
            .sum::<u64>();
        assert!(
            opening <= 64 * 1024,
            "opening decoded catalog history: {opening}"
        );
        let lookup = view.pointer_catalog_lookup(&router, 256 * 1024).unwrap();
        observer.observations.lock().unwrap().clear();
        let file = format!("{:064x}", 42);
        let selected = lookup
            .files(router.store(), std::slice::from_ref(&file))
            .await
            .unwrap();
        assert_eq!(selected.files().get(&file), catalog.files().get(&file));
        assert!(
            observer
                .observations
                .lock()
                .unwrap()
                .iter()
                .map(|read| read.bytes_read)
                .sum::<u64>()
                <= 256 * 1024
        );
        observer.observations.lock().unwrap().clear();
        lookup.files(router.store(), &[file]).await.unwrap();
        assert!(observer.observations.lock().unwrap().is_empty());
        assert_eq!(
            view.pointer_catalog_shard_hashes().await.unwrap(),
            catalog.shards().keys().cloned().collect::<Vec<_>>()
        );
        assert_eq!(view.pointer_catalog().await.unwrap(), catalog);
    }
}

#[tokio::test]
async fn metadata_views_deduplicate_shared_capsules_across_compacted_origins() {
    for conflicting in [false, true] {
        let inner = Arc::new(InMemory::new());
        // Tagged repositories can retain multiple capsules at one physical origin.
        let initial = RootRecord::decode(Bytes::from_static(include_bytes!(
            "../../../crab-metadata/tests/fixtures/capsule-v1/root.bin"
        )))
        .unwrap();
        seed_multi_ref_at_root(inner.clone(), true, true, initial).await;
        let store = Store::new(inner);
        let router = StoreLayout::new(store.clone(), "repositories/test".to_owned());
        let root = load_root(&router).await.unwrap();
        let (heads, active) =
            crab_metadata::capsule_protocol::capture_ref_heads(&router, root.record().root())
                .await
                .unwrap();
        let feature = heads
            .iter()
            .find(|head| head.ref_name() == "refs/heads/feature")
            .unwrap();
        let first_pointer = &feature.visible(&active).frontier()[0];
        let first = crab_metadata::capsule_protocol::load_capsule_run(&router, first_pointer)
            .await
            .unwrap();
        let transaction = CapsuleTransaction::new(
            root.record().digest(),
            vec![CapsuleRefEdit::new(
                "refs/heads/feature",
                Some("3".repeat(40)),
                Some("6".repeat(40)),
                None,
            )],
        )
        .unwrap();
        let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
            "refs/heads/feature".to_owned(),
            GitVisibilityEdit::from_delta_objects(
                Some("3".repeat(40)),
                "6".repeat(40),
                vec!["6".repeat(40)],
                vec!["3".repeat(40)],
            ),
        )]))
        .unwrap();
        let second = CapsuleRun::leaf(
            Capsule::build(
                &transaction,
                vec![
                    CapsuleGitPack::new(
                        Bytes::from_static(b"PACK next feature metadata fixture"),
                        Bytes::from_static(b"index"),
                        Bytes::from_static(b"reverse"),
                        Bytes::from_static(b"locator"),
                        "7".repeat(40),
                        1,
                    )
                    .unwrap(),
                ],
                vec![CapsuleSection::new(
                    CapsuleSectionKind::VisibilityDelta,
                    visibility.encode().unwrap(),
                )],
            )
            .unwrap(),
        )
        .unwrap();
        let first = if conflicting {
            let capsule = &first.capsules()[0];
            CapsuleRun::leaf(
                Capsule::build(
                    &capsule.transaction().unwrap(),
                    Vec::new(),
                    vec![CapsuleSection::new(
                        CapsuleSectionKind::VisibilityDelta,
                        capsule
                            .visibility_delta()
                            .unwrap()
                            .unwrap()
                            .encode()
                            .unwrap(),
                    )],
                )
                .unwrap(),
            )
            .unwrap()
        } else {
            first
        };
        let compacted = CapsuleRun::compact(vec![first, second]).unwrap();
        store
            .put(
                &router.capsule_path(compacted.hash()),
                compacted.bytes().clone(),
            )
            .await
            .unwrap();
        let pointer = CapsulePointer::new(
            compacted.hash(),
            compacted.bytes().len() as u64,
            compacted.control_offset(),
            compacted.control_size(),
            compacted.footer_hash(),
            compacted.level(),
            compacted.transaction_ids(),
            compacted.newest_base_root_digest(),
        )
        .unwrap();
        let next = feature
            .visible(&active)
            .successor(
                Some("6".repeat(40)),
                None,
                transaction.id().unwrap(),
                vec![pointer],
            )
            .unwrap();
        store
            .put_overwrite(
                &router.capsule_ref_head_path(
                    &crab_metadata::capsule_protocol::capsule_ref_name_key("refs/heads/feature"),
                ),
                feature.commit(next).unwrap().encode().unwrap(),
            )
            .await
            .unwrap();

        // Main retains the shared leaf; feature now contains that exact capsule
        // at a different physical origin. Compaction cannot change its identity.
        let complete = open_view_from_root_with_control(&router, root.clone(), TEST_LIMITS).await;
        let others = [
            open_view_from_root_with_metadata(&router, root.clone(), TEST_LIMITS).await,
            open_git_view_from_root(&router, root, TEST_LIMITS).await,
        ];
        if conflicting {
            for view in std::iter::once(complete).chain(others) {
                assert!(
                    matches!(view, Err(ReadError::CorruptObject { path, reason })
                if path == "capsule-protocol ref heads"
                && reason == "transaction identity names conflicting capsules")
                );
            }
        } else {
            let complete = complete.unwrap();
            assert_eq!(complete.refs()["refs/heads/feature"], "6".repeat(40));
            for view in others {
                let view = view.unwrap();
                assert_eq!(
                    (
                        view.refs(),
                        view.git_pack_count(),
                        view.git_pack_bytes().unwrap(),
                        view.git_snapshot().unwrap()
                    ),
                    (
                        complete.refs(),
                        complete.git_pack_count(),
                        complete.git_pack_bytes().unwrap(),
                        complete.git_snapshot().unwrap()
                    )
                );
            }
        }
    }
}

#[tokio::test]
async fn metadata_view_preserves_multi_ref_activation_and_visibility() {
    for committed in [false, true] {
        let inner = Arc::new(InMemory::new());
        seed_prepared_multi_ref(inner.clone(), committed, committed).await;
        let store = Store::new(inner);
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let root = load_root(&router).await.unwrap();
        let complete = open_view_from_root_with_control(&router, root.clone(), TEST_LIMITS)
            .await
            .unwrap();
        let metadata = open_view_from_root_with_metadata(&router, root, TEST_LIMITS)
            .await
            .unwrap();
        assert_eq!(
            metadata.git_snapshot().unwrap(),
            complete.git_snapshot().unwrap()
        );
        assert_eq!(
            metadata.git_visibility_index().await.unwrap(),
            complete.git_visibility_index().await.unwrap()
        );
    }
}

#[tokio::test]
async fn layered_control_rejects_mismatched_transition_before_hint_expansion() {
    let inner = Arc::new(InMemory::new());
    let delta = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit::from_replacement_objects(None, "6".repeat(40), vec!["6".repeat(40)]),
    )]))
    .unwrap();
    seed_one_capsule_with_visibility(inner.clone(), None, Some(delta)).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let capture = CapsuleRepositoryCapture::from_root(router.clone(), root.clone())
        .await
        .unwrap();
    let paged = capture.tip_bound_control_view(TEST_LIMITS).await;
    let paged_error = paged.as_ref().err().map(ToString::to_string);
    assert!(
        matches!(
            paged,
            Err(error) if error.to_string().contains("visibility evidence differs from its ref edit")
        ),
        "paged intake error: {paged_error:?}"
    );
    let result = open_view_from_root_with_layered_control(&router, root, TEST_LIMITS).await;
    let Err(error) = result else {
        panic!("mismatched transition must reject the view");
    };
    assert!(
        error
            .to_string()
            .contains("visibility transition does not match its ref edit")
    );
}

#[test]
fn transition_hints_retain_authenticated_memberships_without_expansion() {
    use crab_metadata::git_visibility::{
        GIT_VISIBILITY_EDIT_VERSION, GitVisibilityDictionary, GitVisibilityObjects,
    };
    for count in [4_u32, 4096] {
        let objects = (1..=count)
            .map(|value| format!("{value:040x}"))
            .collect::<Vec<_>>();
        let dictionary = GitVisibilityDictionary::new(objects.clone()).unwrap();
        let added =
            GitVisibilityObjects::from_shared_ordinals(dictionary, (0..count - 1).collect())
                .unwrap();
        let names = ["refs/heads/main", "refs/heads/alias"];
        let transaction = CapsuleTransaction::new(
            &"a".repeat(64),
            names
                .iter()
                .map(|name| {
                    CapsuleRefEdit::new(*name, Some("f".repeat(40)), Some(objects[0].clone()), None)
                })
                .collect(),
        )
        .unwrap();
        let delta = CapsuleVisibilityDelta::new(
            names
                .iter()
                .map(|name| {
                    (
                        (*name).to_owned(),
                        GitVisibilityEdit {
                            version: GIT_VISIBILITY_EDIT_VERSION,
                            old_oid: Some("f".repeat(40)),
                            new_oid: objects[0].clone(),
                            replaces: false,
                            added: added.clone(),
                            removed: Default::default(),
                            borrows: false,
                        },
                    )
                })
                .collect(),
        )
        .unwrap();
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                delta.encode().unwrap(),
            )],
        )
        .unwrap();
        let run = CapsuleRun::leaf(capsule).unwrap();
        let (_, controls) = run.verified_controls().unwrap();
        let retained = controls[0].visibility_delta().unwrap().unwrap();
        let hints = build_tip_bound_transitions(&[], &controls).unwrap();
        for (name, edit) in retained.edits() {
            let hint = &hints[name][0];
            assert_eq!(hint.added, edit.added);
            assert!(!hint.added.contains(objects.last().unwrap()));
            assert!(
                hint.added
                    .iter()
                    .zip(edit.added.iter())
                    .all(|(hint, retained)| std::ptr::eq(hint, retained)),
                "transition hints must retain the authenticated set instead of expanding it"
            );
        }
    }
}

#[tokio::test]
async fn frontier_control_inventory_matches_complete_metadata_without_a_checkpoint() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    assert!(root.record().root().checkpoint().is_none());
    let complete = open_view_from_root_with_metadata(&router, root.clone(), TEST_LIMITS)
        .await
        .unwrap();
    let capture = CapsuleRepositoryCapture::from_root(router.clone(), root.clone())
        .await
        .unwrap();
    for controls in [
        open_view_from_root_with_layered_control(&router, root, TEST_LIMITS)
            .await
            .unwrap(),
        capture.tip_bound_control_view(TEST_LIMITS).await.unwrap(),
    ] {
        assert_eq!(
            (
                controls.git_pack_count(),
                controls.git_pack_bytes().unwrap(),
                controls.git_object_count().unwrap(),
                controls.git_snapshot().unwrap()
            ),
            (
                complete.git_pack_count(),
                complete.git_pack_bytes().unwrap(),
                complete.git_object_count().unwrap(),
                complete.git_snapshot().unwrap()
            ),
        );
    }
}

#[tokio::test]
async fn layered_control_defers_transition_objects_until_requested() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let view = open_view_from_root_with_layered_control(&router, root.clone(), TEST_LIMITS)
        .await
        .unwrap();
    assert!(
        view.tip_bound_transitions.is_empty(),
        "capability discovery must retain compact controls without expanding memberships"
    );
    let complete = open_view_from_root_with_metadata(&router, root, TEST_LIMITS)
        .await
        .unwrap();
    let names = view.refs().keys().cloned().collect::<Vec<_>>();
    let expected = complete.tip_bound_transitions(&names).await.unwrap();
    assert_eq!(expected.len(), 2);
    assert_eq!(view.tip_bound_transitions(&names).await.unwrap(), expected);
    assert_eq!(view.tip_bound_transitions(&names).await.unwrap(), expected);
}

#[tokio::test]
async fn layered_control_view_range_reads_checkpoint_suffix_without_pack_body() {
    for include_visibility in [false, true] {
        let inner = Arc::new(InMemory::new());
        seed_one_capsule(inner.clone(), None).await;
        let seed_store = Store::new(inner.clone());
        let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
        let current = load_root(&seed_router).await.unwrap();
        let layer = PackLayer::build(
            &CapsuleGitPack::new(
                Bytes::from_static(b"PACK checkpoint control test body"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        )
        .unwrap();
        seed_store
            .put(
                &seed_router.capsule_pack_layer_path(layer.hash()),
                layer.bytes().clone(),
            )
            .await
            .unwrap();
        let source = layer.source_descriptor().unwrap();
        let visibility = include_visibility.then(|| {
            crab_metadata::capsule_protocol::LayeredVisibilitySnapshot::from_index(
                &visibility_index(
                    current
                        .record()
                        .root()
                        .refs()
                        .iter()
                        .map(|(name, tip)| (name.clone(), vec![tip.clone()]))
                        .collect(),
                ),
                &crab_metadata::capsule_protocol::source_catalog_digest(std::slice::from_ref(
                    &source,
                ))
                .unwrap(),
            )
            .unwrap()
        });
        let checkpoint = LayeredCheckpoint::build(
            current.record().root().generation(),
            current.record().digest(),
            vec![layer.source_descriptor().unwrap()],
            crab_metadata::capsule_protocol::PointerCatalog::new(),
            visibility,
        )
        .unwrap();
        let checkpoint_pointer = CheckpointPointer::new_layered(
            checkpoint.hash(),
            checkpoint.bytes().len() as u64,
            checkpoint.control_offset(),
            checkpoint.control_size(),
            checkpoint.footer_hash(),
            checkpoint.covered_generation(),
            checkpoint.covered_root_digest(),
            checkpoint.pack_count().unwrap(),
            checkpoint.object_count().unwrap(),
        )
        .unwrap();
        let history = HistorySegment::build(
            checkpoint_pointer.clone(),
            None,
            HistorySegmentState::new(
                current.record().root().refs().clone(),
                current.record().root().peeled_refs().clone(),
                current.record().root().head().to_owned(),
                current.record().root().compacted_ref_transactions().clone(),
                current.record().root().capsule_frontier().to_vec(),
            ),
        )
        .unwrap();
        let root = current
            .record()
            .root()
            .install_checkpoint(
                current.record().digest(),
                checkpoint_pointer.clone(),
                Some(history.pointer().unwrap()),
            )
            .unwrap();
        let root = RootRecord::encode(root).unwrap();
        seed_store
            .put(
                &seed_router.capsule_checkpoint_path(checkpoint.hash()),
                checkpoint.bytes().clone(),
            )
            .await
            .unwrap();
        seed_store
            .update(
                &seed_router.capsule_root_path(),
                root.bytes().clone(),
                current.etag().clone(),
            )
            .await
            .unwrap();

        let observer = Arc::new(RecordingObserver::default());
        let store = Store::new(inner).with_storage_observer(observer.clone());
        let router = StoreLayout::new(store, "repositories/test".to_owned());
        let view = open_view_from_root_with_layered_control(
            &router,
            load_root(&router).await.unwrap(),
            TEST_LIMITS,
        )
        .await
        .unwrap();

        assert_eq!(
            view.layered_checkpoint().unwrap().sources(),
            &[layer.source_descriptor().unwrap()]
        );
        assert!(view.layered_checkpoint().unwrap().is_control_only());
        {
            let observations = observer.observations.lock().unwrap();
            assert_eq!(
                observations.iter().map(|read| read.bytes_read).sum::<u64>(),
                root.bytes().len() as u64 + checkpoint.bytes().len() as u64
                    - checkpoint.control_offset()
            );
            let operations = observations
                .iter()
                .filter(|observation| observation.outcome == StorageOutcome::Success)
                .map(|observation| observation.operation)
                .collect::<Vec<_>>();
            assert_eq!(
                operations,
                vec![
                    StorageOperation::Get,
                    StorageOperation::List,
                    StorageOperation::List,
                    StorageOperation::Range
                ]
            );
        }

        let mut capture =
            CapsuleRepositoryCapture::from_root(router.clone(), load_root(&router).await.unwrap())
                .await
                .unwrap();
        if include_visibility {
            let complete =
                open_view_from_root_with_metadata(&router, capture.root.clone(), TEST_LIMITS)
                    .await
                    .unwrap();
            assert!(
                complete
                    .layered_checkpoint()
                    .unwrap()
                    .cached_visibility_bytes()
                    .is_some_and(|bytes| bytes > 0),
                "complete metadata view lost its decoded checkpoint proof"
            );
            let captured = capture.metadata_view(TEST_LIMITS).await.unwrap();
            assert!(
                captured
                    .layered_checkpoint()
                    .unwrap()
                    .cached_visibility_bytes()
                    .is_some_and(|bytes| bytes > 0)
            );
            let git = capture.owned_git_metadata_view(TEST_LIMITS).await.unwrap();
            assert_eq!(
                git.layered_checkpoint().unwrap().cached_visibility_bytes(),
                None
            );
            assert_eq!(
                git.git_snapshot().unwrap(),
                complete.git_snapshot().unwrap()
            );
            assert_eq!(
                git.git_visibility_index().await.unwrap(),
                complete.git_visibility_index().await.unwrap()
            );
        }
        observer.observations.lock().unwrap().clear();
        assert!(capture.may_have_layered_cold_clone_packs());
        let base = crab_metadata::capsule_protocol::CapsuleRefHead::from_root(
            "refs/heads/main",
            capture.root.record().root().ref_epoch().to_owned(),
            Some("2".repeat(40)),
            None,
        )
        .unwrap();
        let mut heads = vec![base.clone()];
        let mut active = BTreeSet::new();
        assert!(may_have_layered_cold_clone_packs(
            capture.root.record().root(),
            &heads,
            &active
        ));
        let prior = current.record().root().capsule_frontier()[0].clone();
        let compacted_root = current
            .record()
            .root()
            .install_ref_checkpoint(
                current.record().digest(),
                checkpoint_pointer,
                history.pointer().unwrap(),
                current.record().root().refs().clone(),
                current.record().root().peeled_refs().clone(),
                BTreeMap::from([(
                    "refs/heads/main".to_owned(),
                    prior.transaction_ids()[0].clone(),
                )]),
            )
            .unwrap();
        capture.root = current
            .committed_successor(
                RootRecord::encode(compacted_root).unwrap(),
                current.etag().clone(),
            )
            .unwrap();
        let compacted = base
            .successor_state(
                &active,
                Some("2".repeat(40)),
                None,
                prior.transaction_ids()[0].clone(),
                vec![prior.clone()],
            )
            .unwrap();
        heads = vec![base.commit(compacted).unwrap()];
        assert!(may_have_layered_cold_clone_packs(
            capture.root.record().root(),
            &heads,
            &active
        ));
        let next_id = "7".repeat(64);
        let next = CapsulePointer::new(
            prior.hash(),
            prior.size(),
            prior.control_offset(),
            prior.control_size(),
            prior.footer_hash(),
            prior.level(),
            vec![next_id.clone()],
            prior.newest_base_root_digest(),
        )
        .unwrap();
        for oid in [None, Some("3".repeat(40))] {
            let state = base
                .successor_state(
                    &BTreeSet::new(),
                    oid,
                    None,
                    next_id.clone(),
                    vec![next.clone()],
                )
                .unwrap();
            heads = vec![base.commit(state.clone()).unwrap()];
            active.clear();
            assert!(!may_have_layered_cold_clone_packs(
                capture.root.record().root(),
                &heads,
                &active
            ));
            let activation = "6".repeat(64);
            heads = vec![
                base.prepare(
                    base.visible(&BTreeSet::new()).clone(),
                    activation.clone(),
                    state,
                )
                .unwrap(),
            ];
            assert!(may_have_layered_cold_clone_packs(
                capture.root.record().root(),
                &heads,
                &active
            ));
            active.insert(activation);
            assert!(!may_have_layered_cold_clone_packs(
                capture.root.record().root(),
                &heads,
                &active
            ));
        }
        assert!(observer.observations.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn run_control_loads_large_detached_visibility_section() {
    let inner = Arc::new(InMemory::new());
    let seed_store = Store::new(inner.clone());
    let seed_router = StoreLayout::new(seed_store.clone(), "repositories/test".to_owned());
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let tip = format!("{:040x}", 19_999);
    let objects = (0..20_000)
        .map(|index| format!("{index:040x}"))
        .collect::<Vec<_>>();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit::from_replacement_objects(None, tip, objects),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    seed_store
        .put(&seed_router.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();

    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let (control, capsules) =
        crab_metadata::capsule_protocol::load_capsule_run_control(&router, &pointer)
            .await
            .unwrap();

    assert!(
        control
            .capsule_locations()
            .first()
            .and_then(|location| location.visibility())
            .is_some()
    );
    assert_eq!(capsules.len(), 1);
    assert_eq!(
        capsules[0]
            .visibility_delta()
            .unwrap()
            .unwrap()
            .edits()
            .len(),
        1
    );
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![StorageOperation::Range, StorageOperation::Range]
    );
}

#[tokio::test]
async fn ref_view_does_not_fetch_capsule_payloads() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());

    let root = load_root(&router).await.unwrap();
    let view = open_ref_view_from_root(&router, root).await.unwrap();

    assert_eq!(view.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::List,
            StorageOperation::List,
        ]
    );
}

#[tokio::test]
async fn push_discovery_keeps_checkpoint_refs_without_payload_reads() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let view = open_ref_view_from_root_for_push_discovery(&router, root)
        .await
        .unwrap();
    assert_eq!(view.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![StorageOperation::Get, StorageOperation::List]
    );
}

#[tokio::test]
async fn push_discovery_resolves_prepared_transaction_visibility() {
    for committed in [false, true] {
        let inner = Arc::new(InMemory::new());
        seed_prepared_multi_ref(inner.clone(), committed, false).await;
        let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
        let root = load_root(&router).await.unwrap();
        let view = open_ref_view_from_root_for_push_discovery(&router, root)
            .await
            .unwrap();
        let expected = if committed {
            BTreeMap::from([
                ("refs/heads/main".to_owned(), "2".repeat(40)),
                ("refs/heads/feature".to_owned(), "3".repeat(40)),
            ])
        } else {
            BTreeMap::new()
        };
        assert_eq!(view.refs(), &expected);
    }
}

#[tokio::test]
async fn activity_poll_matches_full_view_without_fetching_capsules() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());

    let root = load_root(&router).await.unwrap();
    let activity = read_activity_from_root(&router, &root).await.unwrap();
    let poll_operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        poll_operations,
        vec![
            StorageOperation::Get,
            StorageOperation::List,
            StorageOperation::List,
        ]
    );

    let view = open_view_from_root(&router, root, TEST_LIMITS)
        .await
        .unwrap();
    assert_eq!(activity.state_digest(), view.state_digest());
    assert_eq!(activity.capsule_count(), view.capsule_count().unwrap());
    assert_eq!(activity.ref_count(), view.refs().len() as u64);
    assert_eq!(view.git_object_count().unwrap(), 1);
}

#[tokio::test]
async fn a_capture_of_unchanged_refs_takes_one_round_trip() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, false).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let mut operations = Vec::new();
    let mut last = None;
    for _ in 0..2 {
        let capture = CapsuleRepositoryCapture::current(router.clone(), last.as_ref(), None);
        last = Some(capture.await.unwrap());
        let observed = std::mem::take(&mut *observer.observations.lock().unwrap());
        let observed = observed.iter().map(|observation| observation.operation);
        operations.push(observed.collect::<Vec<_>>());
    }
    operations[1].sort_unstable_by_key(|operation| format!("{operation:?}"));
    assert_eq!(
        operations[1],
        [StorageOperation::Get, StorageOperation::List],
        "after {:?}",
        operations[0]
    );
}

#[tokio::test]
async fn a_capture_shares_only_the_refs_that_are_still_there() {
    let inner = Arc::new(InMemory::new());
    let preparing = seed_prepared_multi_ref(inner.clone(), false, false).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let current = async |last: Option<&CapsuleRepositoryCapture>| {
        let capture = CapsuleRepositoryCapture::current(router.clone(), last, None);
        capture.await.unwrap()
    };
    // Its publication is still open, so a write elsewhere can move its refs.
    let open = current(None).await;
    let path = router.capsule_transaction_path(preparing.activation_id());
    let committed = preparing.commit().unwrap().encode().unwrap();
    router
        .store()
        .put_overwrite(&path, committed)
        .await
        .unwrap();
    let committed = current(Some(&open)).await;
    assert!(!committed.shows_the_same(&open));
    assert_eq!(committed.ref_view().unwrap().refs().len(), 2);
    let again = current(Some(&committed)).await;
    assert!(again.shows_the_same(&committed));
    // The root names the default branch, and its heads stay as they are.
    let root = again.root_snapshot().record();
    let (last, next) = ("refs/heads/main", "refs/heads/feature");
    let moved = root
        .root()
        .retarget_head(root.digest(), last, next)
        .unwrap();
    let moved = RootRecord::encode(moved).unwrap().bytes().clone();
    let path = router.capsule_root_path();
    router.store().put_overwrite(&path, moved).await.unwrap();
    let moved = current(Some(&again)).await;
    assert!(!moved.shows_the_same(&again));
    assert_eq!(moved.ref_view().unwrap().head(), next);
    let before = again.git_view(TEST_LIMITS).await.unwrap();
    let after = moved.git_view(TEST_LIMITS).await.unwrap();
    assert!(!before.git_capture_is_current(&router, 2).await.unwrap());
    assert!(after.git_capture_is_current(&router, 2).await.unwrap());
    assert_ne!(
        before.git_capture_digest().unwrap(),
        after.git_capture_digest().unwrap()
    );
}

#[tokio::test]
async fn capsule_must_match_every_root_pointer_identity() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), Some("3".repeat(64))).await;
    let store = Store::new(inner);
    let router = StoreLayout::new(store, "repositories/test".to_owned());

    let error = open_view(&router, TEST_LIMITS)
        .await
        .expect_err("mismatched transaction identity must fail");

    assert!(matches!(error, ReadError::CorruptObject { .. }));
}

#[tokio::test]
async fn git_view_reports_an_attached_overlay_even_before_it_has_objects() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let origin = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let overlay = origin.with_pending_objects(&PendingObjects::default());
    for (router, expected) in [(&origin, false), (&overlay, true)] {
        let root = load_root(router).await.unwrap();
        let view = open_git_view_from_root(router, root, TEST_LIMITS)
            .await
            .unwrap();
        assert_eq!(view.has_pending_overlay(), expected);
        assert_eq!(view.git_capture_digest().is_none(), expected);
    }
}

#[tokio::test]
async fn git_capture_digest_is_local_and_refuses_an_active_gc_fence() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let view = open_git_view_from_root(&router, root.clone(), TEST_LIMITS)
        .await
        .unwrap();
    observer.observations.lock().unwrap().clear();
    assert!(view.git_capture_digest().is_some());
    assert!(observer.observations.lock().unwrap().is_empty());

    let fence = crab_metadata::capsule_protocol::GcFence::new("6".repeat(64), 1).unwrap();
    let record = root.record();
    let fenced = record.root().begin_gc(record.digest(), fence).unwrap();
    let bytes = RootRecord::encode(fenced).unwrap().bytes().clone();
    router
        .store()
        .put_overwrite(&router.capsule_root_path(), bytes)
        .await
        .unwrap();
    let current = load_root(&router).await.unwrap();
    let view = open_git_view_from_root(&router, current, TEST_LIMITS)
        .await
        .unwrap();
    assert!(view.git_capture_digest().is_none());
}

#[tokio::test]
async fn git_view_keeps_the_probed_activation_until_the_next_capture() {
    let inner = Arc::new(InMemory::new());
    let preparing = seed_prepared_multi_ref(inner.clone(), false, false).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let capture = CapsuleRepositoryCapture::from_root(router.clone(), root.clone())
        .await
        .unwrap();
    let activity = capture.activity().unwrap();

    // Publish both refs between the change probe and the Git reader open.
    let path = router.capsule_transaction_path(preparing.activation_id());
    let (_, etag) = router.store().get_with_etag(&path).await.unwrap();
    let committed = preparing.commit().unwrap().encode().unwrap();
    router.store().update(&path, committed, etag).await.unwrap();

    let pinned = capture.git_view(TEST_LIMITS).await.unwrap();
    assert_eq!(pinned.state_digest(), activity.state_digest());
    assert!(pinned.git_capture_digest().is_none());
    assert!(pinned.git_committed_heads().is_none());
    assert!(!pinned.git_capture_is_current(&router, 2).await.unwrap());
    assert!(pinned.refs().is_empty());
    let current = open_git_view_from_root(&router, root, TEST_LIMITS)
        .await
        .unwrap();
    assert_ne!(current.state_digest(), activity.state_digest());
    let digest = current.git_capture_digest().unwrap();
    let reopened = open_git_view_from_root(&router, current.root_snapshot().clone(), TEST_LIMITS)
        .await
        .unwrap();
    assert_eq!(reopened.git_capture_digest(), Some(digest));
    assert!(!current.git_capture_is_current(&router, 1).await.unwrap());
    assert!(current.git_capture_is_current(&router, 2).await.unwrap());
    assert_eq!(current.refs().len(), 2);
}

#[tokio::test]
async fn committed_git_frontier_reopens_after_mutable_activation_and_heads_disappear() {
    use crab_metadata::capsule_protocol::{CapsuleRefHead, capsule_ref_name_key};

    let inner = Arc::new(InMemory::new());
    let committed = seed_prepared_multi_ref(inner.clone(), true, false).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let view = open_git_view_from_root(&router, root.clone(), TEST_LIMITS)
        .await
        .unwrap();
    let mut heads = Vec::new();
    for head in view.git_committed_heads().unwrap() {
        let bytes = head.unwrap().encode().unwrap();
        let decoded = CapsuleRefHead::decode(&bytes).unwrap();
        assert!(decoded.prepared_activation_id().is_none());
        let key = capsule_ref_name_key(decoded.ref_name());
        router
            .store()
            .delete(&router.capsule_ref_head_path(&key))
            .await
            .unwrap();
        heads.push(decoded);
    }
    assert_eq!(heads.len(), 2);
    router
        .store()
        .delete(&router.capsule_transaction_path(committed.activation_id()))
        .await
        .unwrap();
    router
        .store()
        .delete(&router.capsule_root_path())
        .await
        .unwrap();
    let reopened = open_git_view_from_committed_frontier(&router, root, &heads, TEST_LIMITS)
        .await
        .unwrap();
    assert_eq!(reopened.refs(), view.refs());
    assert_eq!(reopened.state_digest(), view.state_digest());
    assert_eq!(reopened.capsule_run_pointers(), view.capsule_run_pointers());
    assert!(reopened.git_committed_heads().is_none());
}

#[tokio::test]
async fn multi_ref_prepared_heads_are_visible_from_their_committed_record() {
    let preparing = Arc::new(InMemory::new());
    seed_prepared_multi_ref(preparing.clone(), false, false).await;
    let router = StoreLayout::new(Store::new(preparing), "repositories/test".to_owned());
    let old = open_view(&router, TEST_LIMITS).await.unwrap();
    assert!(old.refs().is_empty());
    assert!(old.capsules().is_empty());

    let without_marker = Arc::new(InMemory::new());
    seed_prepared_multi_ref(without_marker.clone(), true, false).await;
    let router = StoreLayout::new(Store::new(without_marker), "repositories/test".to_owned());
    let recovered = open_view(&router, TEST_LIMITS).await.unwrap();
    assert_eq!(
        recovered.refs().get("refs/heads/main"),
        Some(&"2".repeat(40))
    );
    assert_eq!(
        recovered.refs().get("refs/heads/feature"),
        Some(&"3".repeat(40))
    );
    assert_eq!(recovered.capsules().len(), 1);

    let with_marker = Arc::new(InMemory::new());
    seed_prepared_multi_ref(with_marker.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(with_marker), "repositories/test".to_owned());
    let new = open_view(&router, TEST_LIMITS).await.unwrap();
    assert_eq!(new.refs().get("refs/heads/main"), Some(&"2".repeat(40)));
    assert_eq!(new.refs().get("refs/heads/feature"), Some(&"3".repeat(40)));
    assert_eq!(new.capsules().len(), 1);
}

#[tokio::test]
async fn visible_ref_read_resolves_committed_multi_ref_updates() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, false).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());

    let refs = read_visible_refs(&router).await.unwrap();

    assert_eq!(refs.get("refs/heads/main"), Some(&"2".repeat(40)));
    assert_eq!(refs.get("refs/heads/feature"), Some(&"3".repeat(40)));
}

#[tokio::test]
async fn selected_visible_ref_read_avoids_repository_wide_objects() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, false).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();

    fn send<F: std::future::Future + Send>(future: F) -> F {
        future
    }
    let selected = BTreeSet::from(["refs/heads/feature".to_owned()]);
    let refs = send(read_visible_refs_from_root_for_refs(
        &router, &root, &selected,
    ))
    .await
    .unwrap();

    assert_eq!(
        refs,
        BTreeMap::from([("refs/heads/feature".to_owned(), "3".repeat(40))])
    );
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::Get,
            StorageOperation::Get,
            StorageOperation::Get,
        ]
    );
}

#[tokio::test]
async fn a_capture_shows_accepted_heads_that_the_origin_lacks() {
    let inner = Arc::new(InMemory::new());
    seed_prepared_multi_ref(inner.clone(), true, true).await;
    let router = StoreLayout::new(Store::new(inner), "repositories/test".to_owned());
    let root = load_root(&router).await.unwrap();
    let origin = CapsuleRepositoryCapture::from_root(router.clone(), root.clone())
        .await
        .unwrap();
    let name = "refs/heads/feature";
    let head = origin.committed_ref_head(name).unwrap().unwrap();
    let shown = head.visible(&BTreeSet::new());
    let old = shown.oid().map(str::to_owned);
    let edit = CapsuleRefEdit::new(name, old, Some("6".repeat(40)), None);
    let transaction = CapsuleTransaction::new(root.record().digest(), vec![edit]).unwrap();
    let run = CapsuleRun::leaf(Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap());
    let run = run.unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let accepted = AcceptedPublication {
        ref_epoch: root.record().root().ref_epoch().to_owned(),
        leaf: pointer,
        refs: vec![AcceptedRef {
            name: name.to_owned(),
            predecessor: shown.transaction_id().map(str::to_owned),
            oid: Some("6".repeat(40)),
            peeled_oid: None,
            lender: None,
        }],
    };

    let live = origin.with_accepted([&accepted]).await.unwrap();
    let selected = BTreeSet::from([name.to_owned()]);
    assert_eq!(
        live.selected_ref_view(&selected).unwrap().refs(),
        &BTreeMap::from([(name.to_owned(), "6".repeat(40))])
    );
    assert_eq!(
        live.ref_view().unwrap().refs().get("refs/heads/main"),
        Some(&"2".repeat(40))
    );
    let head = live.committed_ref_head(name).unwrap().unwrap();
    let id = transaction.id().unwrap();
    assert_eq!(
        head.visible(&BTreeSet::new()).transaction_id(),
        Some(id.as_str())
    );
    assert!(
        live.committed_ref_head("refs/heads/none")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        read_visible_refs(&router).await.unwrap().get(name),
        Some(&"3".repeat(40))
    );
}

#[tokio::test]
async fn frontier_admission_fails_before_capsule_gets() {
    let inner = Arc::new(InMemory::new());
    seed_one_capsule(inner.clone(), None).await;
    let observer = Arc::new(RecordingObserver::default());
    let store = Store::new(inner).with_storage_observer(observer.clone());
    let router = StoreLayout::new(store, "repositories/test".to_owned());

    let error = open_view(
        &router,
        CapsuleReadLimits {
            max_capsule_bytes: 1,
            max_frontier_bytes: 1,
        },
    )
    .await
    .expect_err("oversized frontier must fail admission");

    assert!(matches!(error, ReadError::CapsuleReadLimit { .. }));
    let operations = observer
        .observations
        .lock()
        .unwrap()
        .iter()
        .filter(|observation| observation.outcome == StorageOutcome::Success)
        .map(|observation| observation.operation)
        .collect::<Vec<_>>();
    assert_eq!(
        operations,
        vec![
            StorageOperation::Get,
            StorageOperation::List,
            StorageOperation::List,
        ]
    );
}

#[tokio::test]
async fn candidate_git_packs_share_the_base_intake_limit() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    crab_metadata::capsule_protocol::create_root(&router, initial.clone())
        .await
        .unwrap();
    let view = open_view(&router, TEST_LIMITS).await.unwrap();
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let candidate = Capsule::build(
        &transaction,
        vec![
            CapsuleGitPack::new(
                Bytes::from_static(b"PACK candidate"),
                Bytes::from_static(b"index"),
                Bytes::from_static(b"reverse"),
                Bytes::from_static(b"locator"),
                "4".repeat(40),
                1,
            )
            .unwrap(),
        ],
        Vec::new(),
    )
    .unwrap();
    let git_dir = tempfile::tempdir().unwrap();

    let error = install_git_packs_with_candidates(&view, &[candidate], git_dir.path(), 1)
        .await
        .expect_err("candidate pack must count against the shared intake limit");

    assert!(matches!(error, ReadError::CapsuleReadLimit { .. }));
}

#[tokio::test]
async fn dependency_verification_checks_large_blobs_in_a_bare_workspace() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let source = tempfile::tempdir().unwrap();
    let source_git = source.path().join("source.git");
    let initialized = Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&source_git)
        .output()
        .unwrap();
    assert!(initialized.status.success());
    let run_git = |arguments: &[&str], input: &[u8]| {
        let mut child = Command::new("git")
            .arg("--git-dir")
            .arg(&source_git)
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "Crab Test")
            .env("GIT_AUTHOR_EMAIL", "crab@example.invalid")
            .env("GIT_COMMITTER_NAME", "Crab Test")
            .env("GIT_COMMITTER_EMAIL", "crab@example.invalid")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let blob_oid = run_git(&["hash-object", "-w", "--stdin"], &[0xa5; 4096]);
    let tree_input = format!("100644 blob {blob_oid}\tlarge.bin\n");
    let tree_oid = run_git(&["mktree"], tree_input.as_bytes());
    let commit_oid = run_git(&["commit-tree", &tree_oid, "-m", "large blob"], b"");
    run_git(&["update-ref", "refs/heads/main", &commit_oid], b"");
    run_git(&["repack", "-a", "-d"], b"");

    let pack_path = std::fs::read_dir(source_git.join("objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "pack")
        })
        .unwrap();
    let pack_bytes = std::fs::read(&pack_path).unwrap();
    let indexed_dir = tempfile::tempdir().unwrap();
    let indexed = crab_git::pack::install_pack_file_from_path(
        indexed_dir.path(),
        &pack_path,
        blake3::hash(&pack_bytes).to_hex().as_ref(),
        0,
    )
    .unwrap();
    let mut locations = crab_git::pack_locator::PackLocationIter::open(
        &indexed.idx_path,
        &indexed.rev_path,
        pack_bytes.len() as u64,
    )
    .unwrap();
    let object_count = locations.object_count();
    let object_ids = locations
        .by_ref()
        .map(|location| location.unwrap().oid)
        .collect::<Vec<_>>();
    let kinds = crab_git::object_kinds_from_git_dir(&source_git, &object_ids).unwrap();
    let ordered_kinds = object_ids
        .iter()
        .map(|oid| *kinds.get(oid).unwrap())
        .collect::<Vec<_>>();
    let checksum = gix_hash::ObjectId::from_hex(indexed.git_sha1.as_bytes()).unwrap();
    let locator =
        crab_git::pack_locator::encode_pack_kind_metadata(checksum, &ordered_kinds).unwrap();
    let pack = crab_metadata::capsule_protocol::CapsuleGitPack::new(
        Bytes::from(pack_bytes),
        Bytes::from(std::fs::read(&indexed.idx_path).unwrap()),
        Bytes::from(std::fs::read(&indexed.rev_path).unwrap()),
        Bytes::from(locator),
        indexed.git_sha1,
        object_count,
    )
    .unwrap();

    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "repositories/large-blob".to_owned());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(commit_oid.clone()),
            None,
        )],
    )
    .unwrap();
    let transaction_id = transaction.id().unwrap();
    let capsule = Capsule::build(&transaction, vec![pack], Vec::new()).unwrap();
    let run = CapsuleRun::leaf(capsule).unwrap();
    store
        .put(&router.capsule_path(run.hash()), run.bytes().clone())
        .await
        .unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let root = initial
        .root()
        .advance(
            initial.digest(),
            BTreeMap::from([("refs/heads/main".to_owned(), commit_oid)]),
            BTreeMap::new(),
            vec![pointer],
            &transaction_id,
        )
        .unwrap();
    let root = RootRecord::encode(root).unwrap();
    store
        .create_strict(&router.capsule_root_path(), root.bytes().clone())
        .await
        .unwrap();
    let view = open_view(&router, TEST_LIMITS).await.unwrap();
    let proof = verify_reachable_dependencies(
        &router,
        &view,
        CapsuleDependencyLimits {
            max_git_bytes: 8 * 1024 * 1024,
            pointer_scan: crab_git::walk::PointerScanLimits {
                objects: 16,
                lookups: 64,
                allocation_bytes: 1024 * 1024,
            },
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(proof.reachable_crab_pointers, 0);
    assert_eq!(proof.reachable_lfs_objects, 0);
}

#[tokio::test]
async fn candidate_visibility_materializes_without_publication() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store, "repositories/test".to_owned());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    crab_metadata::capsule_protocol::create_root(&router, initial.clone())
        .await
        .unwrap();
    let view = open_view(&router, TEST_LIMITS).await.unwrap();
    let tip = "2".repeat(40);
    let transaction = CapsuleTransaction::new(
        initial.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(tip.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit::from_replacement_objects(None, tip.clone(), vec![tip.clone()]),
    )]))
    .unwrap();
    let candidate = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();

    let actual = view.candidate_git_visibility(&candidate).await.unwrap();

    assert_eq!(
        actual,
        BTreeMap::from([("refs/heads/main".to_owned(), vec![tip])])
    );
    assert!(view.refs().is_empty());
}

#[test]
fn capsule_visibility_retains_incremental_fetch_transition() {
    let old_tip = "a".repeat(40);
    let new_tip = "b".repeat(40);
    let added = "c".repeat(40);
    let transaction = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(old_tip.clone()),
            Some(new_tip.clone()),
            None,
        )],
    )
    .unwrap();
    let visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit::from_delta_objects(
            Some(old_tip),
            new_tip.clone(),
            vec![added, new_tip],
            Vec::new(),
        ),
    )]))
    .unwrap();
    let capsule = Capsule::build(
        &transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let mut index = crab_metadata::git_visibility::GitVisibilityIndex::new(
        0,
        "0".repeat(64),
        "0".repeat(64),
        BTreeMap::from([("refs/heads/main".to_owned(), vec!["a".repeat(40)])]),
    )
    .unwrap();

    apply_capsule_visibility_index(&capsule, &mut index).unwrap();

    assert_eq!(
        index.incremental_objects("refs/heads/main", &[0xbb; 20], &[[0xaa; 20]]),
        Some(vec![[0xbb; 20], [0xcc; 20]])
    );
}

#[test]
fn full_and_control_visibility_reject_uncommitted_evidence() {
    for case in ["extra", "missing", "deleted", "new-tip", "old-tip"] {
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let transaction = CapsuleTransaction::new(
            &"a".repeat(64),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                Some(old.clone()),
                (case != "deleted").then_some(new.clone()),
                None,
            )],
        )
        .unwrap();
        let evidence_tip = if case == "new-tip" {
            "3".repeat(40)
        } else {
            new
        };
        let evidence_old = if case == "old-tip" {
            "3".repeat(40)
        } else {
            old.clone()
        };
        let edit = GitVisibilityEdit::from_replacement_objects(
            Some(evidence_old),
            evidence_tip.clone(),
            vec![evidence_tip],
        );
        let mut edits = BTreeMap::from([("refs/heads/main".to_owned(), edit.clone())]);
        if case == "extra" || case == "missing" {
            edits.insert("refs/heads/feature".to_owned(), edit);
        }
        if case == "missing" {
            edits.remove("refs/heads/main");
        }
        let delta = CapsuleVisibilityDelta::new(edits).unwrap();
        let capsule = Capsule::build(
            &transaction,
            Vec::new(),
            vec![CapsuleSection::new(
                CapsuleSectionKind::VisibilityDelta,
                delta.encode().unwrap(),
            )],
        )
        .unwrap();
        let run = CapsuleRun::leaf(capsule.clone()).unwrap();
        let (_, controls) = run.verified_controls().unwrap();
        let refs = BTreeMap::from([("refs/heads/main".to_owned(), old.clone())]);
        let index = visibility_index(BTreeMap::from([("refs/heads/main".to_owned(), vec![old])]));
        assert_eq!(
            (
                capsule_is_ready(&capsule, &refs, &index).is_err(),
                visibility_is_ready(
                    controls[0].transaction(),
                    controls[0].visibility_delta().unwrap(),
                    &refs,
                    &index
                )
                .is_err(),
                apply_capsule_visibility_index(&capsule, &mut index.clone()).is_err(),
                apply_capsule_control_visibility_index(&controls[0], &mut index.clone()).is_err(),
            ),
            (true, true, true, true),
            "{case}",
        );
    }
}

#[test]
fn ref_capsules_wait_for_cross_ref_visibility_dependencies() {
    let old_tip = "1".repeat(40);
    let new_tip = "2".repeat(40);
    let source_transaction = CapsuleTransaction::new(
        &"a".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            Some(old_tip.clone()),
            Some(new_tip.clone()),
            None,
        )],
    )
    .unwrap();
    let source_visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/main".to_owned(),
        GitVisibilityEdit::from_delta_objects(
            Some(old_tip.clone()),
            new_tip.clone(),
            vec![new_tip.clone()],
            Vec::new(),
        ),
    )]))
    .unwrap();
    let source = Capsule::build(
        &source_transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            source_visibility.encode().unwrap(),
        )],
    )
    .unwrap();

    let branch_transaction = CapsuleTransaction::new(
        &"a".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/feature",
            None,
            Some(new_tip.clone()),
            None,
        )],
    )
    .unwrap();
    let branch_visibility = CapsuleVisibilityDelta::new(BTreeMap::from([(
        "refs/heads/feature".to_owned(),
        GitVisibilityEdit {
            borrows: true,
            ..GitVisibilityEdit::from_delta_objects(
                Some(new_tip.clone()),
                new_tip.clone(),
                Vec::new(),
                Vec::new(),
            )
        },
    )]))
    .unwrap();
    let branch = Capsule::build(
        &branch_transaction,
        Vec::new(),
        vec![CapsuleSection::new(
            CapsuleSectionKind::VisibilityDelta,
            branch_visibility.encode().unwrap(),
        )],
    )
    .unwrap();
    let pending = BTreeMap::from([
        ("a-branch".to_owned(), branch.clone()),
        ("z-source".to_owned(), source.clone()),
    ]);

    let ordered = order_ref_capsules(
        &BTreeMap::from([("refs/heads/main".to_owned(), old_tip.clone())]),
        &BTreeMap::new(),
        &mut visibility_index(BTreeMap::from([(
            "refs/heads/main".to_owned(),
            vec![old_tip],
        )])),
        &BTreeMap::new(),
        pending,
    )
    .unwrap();

    assert_eq!(
        ordered
            .iter()
            .map(Capsule::transaction_id)
            .collect::<Vec<_>>(),
        vec![source.transaction_id(), branch.transaction_id()]
    );
    // Fetch hints must accept the same authenticated borrowed base as the
    // ref-ordering reader, rather than rejecting this valid new branch.
    let full = build_tip_bound_transitions(&ordered, &[]).unwrap();
    assert_eq!(
        full["refs/heads/feature"][0].old_oid.unwrap().to_string(),
        new_tip
    );
}

#[test]
fn full_ref_ordering_keeps_the_exact_tip_of_a_deleted_ref() {
    let tip = "1".repeat(40);
    let mut pending = BTreeMap::new();
    for (key, name, old, new, evidence) in [
        (
            "a-delete",
            "refs/heads/transient",
            Some(tip.clone()),
            None,
            None,
        ),
        (
            "b-borrow",
            "refs/heads/borrow",
            None,
            Some(tip.clone()),
            Some(GitVisibilityEdit {
                borrows: true,
                ..GitVisibilityEdit::from_delta_objects(
                    Some(tip.clone()),
                    tip.clone(),
                    Vec::new(),
                    Vec::new(),
                )
            }),
        ),
        (
            "z-source",
            "refs/heads/source",
            None,
            Some(tip.clone()),
            Some(GitVisibilityEdit::from_replacement_objects(
                None,
                tip.clone(),
                vec![tip.clone()],
            )),
        ),
    ] {
        let transaction = CapsuleTransaction::new(
            &"a".repeat(64),
            vec![CapsuleRefEdit::new(name, old, new, None)],
        )
        .unwrap();
        let sections = evidence
            .map(|edit| {
                CapsuleSection::new(
                    CapsuleSectionKind::VisibilityDelta,
                    CapsuleVisibilityDelta::new(BTreeMap::from([(name.to_owned(), edit)]))
                        .unwrap()
                        .encode()
                        .unwrap(),
                )
            })
            .into_iter()
            .collect();
        pending.insert(
            key.to_owned(),
            Capsule::build(&transaction, Vec::new(), sections).unwrap(),
        );
    }
    let expected =
        ["a-delete", "b-borrow", "z-source"].map(|key| pending[key].transaction_id().to_owned());
    let ordered = order_ref_capsules(
        &BTreeMap::from([("refs/heads/transient".to_owned(), tip.clone())]),
        &BTreeMap::new(),
        &mut visibility_index(BTreeMap::from([(
            "refs/heads/transient".to_owned(),
            vec![tip],
        )])),
        &BTreeMap::new(),
        pending,
    )
    .unwrap();
    assert_eq!(
        ordered
            .iter()
            .map(|capsule| capsule.transaction_id().to_owned())
            .collect::<Vec<_>>(),
        expected,
    );
}

#[test]
fn ref_capsules_follow_authenticated_predecessors_when_oid_repeats() {
    let oid_a = "1".repeat(40);
    let oid_b = "2".repeat(40);
    let oid_c = "3".repeat(40);
    let capsule = |expected_old: Option<String>, new_oid: String| {
        let transaction = CapsuleTransaction::new(
            &"a".repeat(64),
            vec![CapsuleRefEdit::new(
                "refs/heads/main",
                expected_old,
                Some(new_oid),
                None,
            )],
        )
        .unwrap();
        Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap()
    };
    let first = capsule(None, oid_a.clone());
    let second = capsule(Some(oid_a.clone()), oid_b.clone());
    let third = capsule(Some(oid_b), oid_a.clone());
    let fourth = capsule(Some(oid_a), oid_c.clone());
    let predecessors = BTreeMap::from([
        (
            second.transaction_id().to_owned(),
            BTreeSet::from([first.transaction_id().to_owned()]),
        ),
        (
            third.transaction_id().to_owned(),
            BTreeSet::from([second.transaction_id().to_owned()]),
        ),
        (
            fourth.transaction_id().to_owned(),
            BTreeSet::from([third.transaction_id().to_owned()]),
        ),
    ]);
    let pending = BTreeMap::from([
        ("a-first".to_owned(), first.clone()),
        ("b-fourth".to_owned(), fourth.clone()),
        ("c-second".to_owned(), second.clone()),
        ("d-third".to_owned(), third.clone()),
    ]);

    let ordered = order_ref_capsules(
        &BTreeMap::new(),
        &BTreeMap::new(),
        &mut visibility_index(BTreeMap::new()),
        &predecessors,
        pending,
    )
    .unwrap();

    assert_eq!(
        ordered
            .iter()
            .map(Capsule::transaction_id)
            .collect::<Vec<_>>(),
        vec![
            first.transaction_id(),
            second.transaction_id(),
            third.transaction_id(),
            fourth.transaction_id(),
        ]
    );
    let mut refs = BTreeMap::new();
    let mut peeled = BTreeMap::new();
    for capsule in &ordered {
        apply_capsule_refs(capsule, &mut refs, &mut peeled).unwrap();
    }
    assert_eq!(refs["refs/heads/main"], oid_c);
}
