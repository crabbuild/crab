use std::sync::Mutex;

use super::*;

#[test]
fn coordinator_wire_roundtrips_native_authority() {
    let mut state = CoordinatorRepoState::default();
    state
        .refs
        .insert("refs/heads/main".to_owned(), "abc".to_owned());
    let encoded = serde_json::to_value(&state).unwrap();
    assert_eq!(encoded["format"], "capsule_v2");
    assert_eq!(
        serde_json::from_value::<CoordinatorRepoState>(encoded).unwrap(),
        state
    );
}

#[test]
fn coordinator_wire_rejects_force_bypass() {
    let edit = json!({"name": "refs/heads/main", "expected": "old", "new": "new", "force": true});
    assert!(serde_json::from_value::<CoordinatedRefUpdate>(edit).is_err());
}

#[test]
fn coordinator_wire_rejects_unversioned_state_with_refs() {
    let mut state = serde_json::to_value(CoordinatorRepoState::default()).unwrap();
    state.as_object_mut().unwrap().remove("format");
    state["refs"] = json!({"refs/heads/main": "retired-ref"});
    assert!(serde_json::from_value::<CoordinatorRepoState>(state).is_err());
}

#[test]
fn coordinator_wire_rejects_manifest_authority() {
    let request = json!({
        "operation_id": "retired", "writer": "east", "region": "east",
        "manifest_generation": 7, "refs": [], "uploaded_objects": ["packs/old"]
    });
    assert!(serde_json::from_value::<CommitRequest>(request).is_err());
}

#[test]
fn coordinator_wire_rejects_mixed_authority() {
    let mut request = serde_json::to_value(request("mixed")).unwrap();
    request["manifest_generation"] = json!(7);
    request["capsule_publication"] = json!({
        "base_root_digest": "1".repeat(64), "transaction_id": "2".repeat(64),
        "activation_id": "3".repeat(64), "run_hash": "4".repeat(64), "run_size": 1024
    });
    assert!(serde_json::from_value::<CommitRequest>(request).is_err());
}

#[tokio::test]
async fn coordinator_wire_rejects_retired_state_before_gc_or_mutation() {
    struct SerializedState(Vec<u8>);
    #[async_trait::async_trait]
    impl VersionedCoordinatorStateStore for SerializedState {
        async fn read_repo_state(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<CoordinatorStateRecord>> {
            let state =
                serde_json::from_slice(&self.0).map_err(|source| CoordinationError::Serialize {
                    key: "test-repository".to_owned(),
                    context: "decode coordinator state",
                    source,
                })?;
            Ok(Some(CoordinatorStateRecord { version: 1, state }))
        }
        async fn compare_and_swap_repo_state(
            &self,
            _: &str,
            _: &str,
            _: Option<u64>,
            _: &CoordinatorRepoState,
        ) -> Result<bool> {
            panic!("retired authority must not be rewritten");
        }
    }
    let mut stored = serde_json::to_value(CoordinatorRepoState::default()).unwrap();
    stored.as_object_mut().unwrap().remove("format");
    stored["refs"] = json!({"refs/heads/main": "abc"});
    let coordinator = VersionedStateWriteCoordinator::new(
        "test",
        "test",
        "repo",
        SerializedState(serde_json::to_vec(&stored).unwrap()),
    );
    assert!(coordinator.gc_safety_snapshot().await.is_err());
    assert!(coordinator.repair_snapshot().await.is_err());
    assert!(coordinator.ref_value("refs/heads/main").await.is_err());
    assert!(coordinator.begin(request("new")).await.is_err());
}

#[test]
fn gc_safety_snapshot_reports_protected_keys() {
    let snapshot = CoordinatorGcSafetySnapshot {
        coordinator_epoch: 4,
        protected_objects: vec![
            CoordinatorProtectedObject {
                key: "repo/.crab/xorbs/a".to_owned(),
                operation_id: "op-1".to_owned(),
                state: PushTransactionState::ObjectsUploaded,
                writer: "writer-a".to_owned(),
                region: "us-west-2".to_owned(),
            },
            CoordinatorProtectedObject {
                key: "repo/.crab/xorbs/b".to_owned(),
                operation_id: "op-2".to_owned(),
                state: PushTransactionState::Committed,
                writer: "writer-b".to_owned(),
                region: "us-east-1".to_owned(),
            },
        ],
    };

    let keys = snapshot.protected_keys();
    assert!(keys.contains("repo/.crab/xorbs/a"));
    assert!(keys.contains("repo/.crab/xorbs/b"));
}

#[test]
fn managed_provider_strings_match_wire_values() {
    assert_eq!(ManagedCoordinatorProvider::DynamoDb.as_str(), "dynamodb");
    assert_eq!(ManagedCoordinatorProvider::Spanner.as_str(), "spanner");
    assert_eq!(ManagedCoordinatorProvider::CosmosDb.as_str(), "cosmosdb");
}

#[test]
fn dynamodb_plan_uses_witness_for_two_region_mrsc_topology() {
    let plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);

    let create = &plan.requests[0].request;

    assert_eq!(
        create["deployment_topology"].as_str(),
        Some("two-replicas-one-witness")
    );
    assert_eq!(create["witness_regions"].as_array().map(Vec::len), Some(1));
    assert_eq!(create["witness_regions"][0].as_str(), Some("us-east-2"));
}

#[test]
fn remove_plan_keeps_only_reversible_actions() {
    let plan = spanner_coordinator_plan("crab-coordinator", "nam3", &["eur3".to_owned()]);

    let remove = coordinator_control_plane_remove_plan(&plan);

    assert_eq!(remove.requests.len(), 2);
    assert!(remove.requests.iter().all(|request| request.reversible));
    assert!(
        remove
            .requests
            .iter()
            .all(|request| request.action.starts_with("remove:"))
    );
}

#[test]
fn unknown_inspection_builds_stable_check_codes() {
    let plan = cosmosdb_coordinator_plan("crab-coordinator", "eastus", &["westus2".to_owned()]);

    let status = inspect_coordinator_control_plane_plan(&plan);

    assert!(!status.backend_available);
    assert!(!status.checked_drift);
    assert_eq!(
        status.checks[0].code,
        "coordinator.cosmosdb.account.unverified"
    );
    assert_eq!(status.checks[0].state, CoordinatorCheckState::Unknown);
}

#[tokio::test]
async fn versioned_state_coordinator_commits_and_materializes_ref() {
    let store = TestVersionedStateStore::default();
    store.seed_ref("refs/heads/main", "abc");
    let coordinator = VersionedStateWriteCoordinator::new("test", "namespace", "repo", &store);
    let mut request = request("op-versioned-1");
    request
        .uploaded_objects
        .push("repo/.crab/xorbs/a".to_owned());

    assert_eq!(
        coordinator.begin(request.clone()).await.unwrap(),
        PushTransactionState::Pending
    );
    assert_eq!(
        coordinator
            .mark_objects_uploaded(&request.operation_id)
            .await
            .unwrap(),
        PushTransactionState::ObjectsUploaded
    );
    let outcome = coordinator.commit(request.clone()).await.unwrap();

    assert_eq!(outcome.state, PushTransactionState::Committed);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("bcd".to_owned())
    );
    assert_eq!(
        coordinator
            .mark_region_materialized(&request.operation_id, "us-west-2")
            .await
            .unwrap(),
        PushTransactionState::Materialized
    );
}

#[tokio::test]
async fn versioned_state_coordinator_reports_non_fast_forward() {
    let store = TestVersionedStateStore::default();
    store.seed_ref("refs/heads/main", "actual");
    let coordinator = VersionedStateWriteCoordinator::new("test", "namespace", "repo", &store);

    let err = coordinator
        .commit(request("op-versioned-2"))
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        CoordinationError::NonFastForward {
            ref_name,
            have,
            want
        } if ref_name == "refs/heads/main" && have == "actual" && want == "abc"
    ));
}

#[tokio::test]
async fn in_memory_coordinator_commits_and_materializes_ref() {
    let coordinator = InMemoryWriteCoordinator::new();
    coordinator.seed_ref("refs/heads/main", "abc").await;
    let mut request = request("op-memory-1");
    request
        .uploaded_objects
        .push("repo/.crab/xorbs/a".to_owned());

    assert_eq!(
        coordinator.begin(request.clone()).await.unwrap(),
        PushTransactionState::Pending
    );
    assert_eq!(
        coordinator
            .mark_objects_uploaded(&request.operation_id)
            .await
            .unwrap(),
        PushTransactionState::ObjectsUploaded
    );
    let outcome = coordinator.commit(request.clone()).await.unwrap();

    assert_eq!(outcome.state, PushTransactionState::Committed);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("bcd".to_owned())
    );
    assert_eq!(
        coordinator
            .mark_region_materialized(&request.operation_id, "us-west-2")
            .await
            .unwrap(),
        PushTransactionState::Materialized
    );
}

#[tokio::test]
async fn in_memory_coordinator_reports_non_fast_forward() {
    let coordinator = InMemoryWriteCoordinator::new();
    coordinator.seed_ref("refs/heads/main", "actual").await;

    let err = coordinator
        .commit(request("op-memory-2"))
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        CoordinationError::NonFastForward {
            ref_name,
            have,
            want
        } if ref_name == "refs/heads/main" && have == "actual" && want == "abc"
    ));
}

#[tokio::test]
async fn repair_snapshot_orders_exact_capsule_publications_by_commit_sequence() {
    let coordinator = InMemoryWriteCoordinator::new();
    coordinator.seed_ref("refs/heads/main", "abc").await;
    let mut first = request("op-z");
    first.target_regions = vec!["us-east-1".to_owned()];
    first.capsule_publication = capsule_publication();
    first.uploaded_objects = vec![capsule_run_key()];
    let first_outcome = coordinator.commit(first.clone()).await.unwrap();

    let mut second = request("op-a");
    second.refs[0].expected = Some("bcd".to_owned());
    second.refs[0].new = Some("cde".to_owned());
    second.target_regions = vec!["us-east-1".to_owned()];
    let second_outcome = coordinator.commit(second).await.unwrap();
    let snapshot = coordinator.repair_snapshot().await.unwrap();

    assert_eq!(first_outcome.commit_sequence, 1);
    assert_eq!(second_outcome.commit_sequence, 2);
    assert_eq!(snapshot.materialization_gaps[0].operation_id, "op-z");
    assert_eq!(
        snapshot.materialization_gaps[0].capsule_publication,
        first.capsule_publication
    );
    assert_eq!(snapshot.materialization_gaps[2].operation_id, "op-a");
}

#[test]
fn completed_operation_record_requires_terminal_state() {
    let err = coordinator_completed_operation_record(
        &request("op-1"),
        None,
        PushTransactionState::Committed,
        3,
        1,
    )
    .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
}

#[test]
fn materialized_completed_operation_preserves_outcome() {
    let request = request("op-1");
    let outcome = CommitOutcome {
        operation_id: request.operation_id.clone(),
        coordinator_epoch: 4,
        writer: request.writer.clone(),
        region: request.region.clone(),
        commit_sequence: 9,
        state: PushTransactionState::Materialized,
    };

    let record = coordinator_completed_operation_record(
        &request,
        Some(outcome.clone()),
        PushTransactionState::Materialized,
        4,
        7,
    )
    .unwrap();

    assert_eq!(
        coordinator_completed_operation_outcome(&record, &request).unwrap(),
        outcome
    );
}

#[test]
fn completed_operation_rejects_operation_id_collision() {
    let request = request("op-1");
    let record =
        coordinator_completed_operation_record(&request, None, PushTransactionState::Aborted, 4, 7)
            .unwrap();
    let mut different = request;
    different.refs[0].new = Some("def".to_owned());

    let err = coordinator_completed_operation_state(&record, &different).unwrap_err();

    assert!(matches!(err, CoordinationError::CasConflict { .. }));
}

#[test]
fn target_regions_are_trimmed_and_deduplicated() {
    let mut request = request("op-1");
    request.region = "us-west-2".to_owned();
    request.target_regions = vec![
        "us-east-1".to_owned(),
        " ".to_owned(),
        "us-west-2".to_owned(),
    ];

    let regions = coordinator_effective_target_regions(&request);

    assert_eq!(
        regions,
        BTreeSet::from(["us-east-1".to_owned(), "us-west-2".to_owned()])
    );
}

#[derive(Default)]
struct TestVersionedStateStore {
    record: Mutex<Option<CoordinatorStateRecord>>,
}

fn gc_coordinators() -> Vec<Box<dyn WriteCoordinator>> {
    vec![
        Box::new(InMemoryWriteCoordinator::new()),
        Box::new(VersionedStateWriteCoordinator::new(
            "test",
            "namespace",
            "repo",
            TestVersionedStateStore::default(),
        )),
    ]
}

#[tokio::test]
async fn fenced_repair_snapshot_retains_only_committed_authority() {
    for coordinator in gc_coordinators() {
        for operation in ["pending", "uploaded", "aborted", "committed"] {
            let mut request = request(operation);
            request.refs[0].expected = None;
            request.target_regions = vec!["us-east-1".to_owned()];
            coordinator.begin(request.clone()).await.unwrap();
            match operation {
                "uploaded" => {
                    coordinator.mark_objects_uploaded(operation).await.unwrap();
                }
                "aborted" => {
                    coordinator.abort(operation).await.unwrap();
                }
                "committed" => {
                    coordinator.commit(request).await.unwrap();
                }
                _ => {}
            }
        }
        let mut expected = coordinator.repair_snapshot().await.unwrap();
        assert_eq!(expected.materialization_gaps.len(), 2);
        assert!(
            expected
                .materialization_gaps
                .iter()
                .all(|gap| gap.operation_id == "committed")
        );
        let fence = coordinator
            .fence_writes(Some("repair".to_owned()))
            .await
            .unwrap();
        expected.coordinator_epoch = fence.coordinator_epoch;
        assert_eq!(coordinator.repair_snapshot().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn fenced_repair_acknowledges_committed_regions_without_resuming_writes() {
    for coordinator in gc_coordinators() {
        let mut committed = request("committed");
        committed.refs[0].expected = None;
        committed.target_regions = vec!["us-east-1".to_owned()];
        coordinator.commit(committed.clone()).await.unwrap();
        let fence = coordinator
            .fence_writes(Some("repair".to_owned()))
            .await
            .unwrap();
        for (region, expected) in [
            ("us-west-2", PushTransactionState::Committed),
            ("us-east-1", PushTransactionState::Materialized),
            ("us-west-2", PushTransactionState::Materialized),
        ] {
            assert_eq!(
                coordinator
                    .mark_region_materialized("committed", region)
                    .await
                    .unwrap(),
                expected
            );
            assert!(
                coordinator
                    .mark_region_materialized("committed", "unknown")
                    .await
                    .is_err()
            );
        }
        assert!(
            coordinator
                .repair_snapshot()
                .await
                .unwrap()
                .materialization_gaps
                .is_empty()
        );
        assert!(coordinator.begin(request("new")).await.is_err());
        assert!(coordinator.commit(committed).await.is_err());
        let health = coordinator.health().await.unwrap();
        assert!(!health.healthy);
        assert_eq!(health.epoch, fence.coordinator_epoch);
        assert_eq!(health.reason.as_deref(), Some("repair"));
        assert_eq!(
            coordinator.ref_value("refs/heads/main").await.unwrap(),
            Some("bcd".to_owned())
        );
    }
}

#[tokio::test]
async fn fenced_repair_rejects_uncommitted_or_aborted_acknowledgements() {
    for coordinator in gc_coordinators() {
        for operation in ["pending", "uploaded", "aborted"] {
            coordinator.begin(request(operation)).await.unwrap();
            if operation == "uploaded" {
                coordinator.mark_objects_uploaded(operation).await.unwrap();
            } else if operation == "aborted" {
                coordinator.abort(operation).await.unwrap();
            }
        }
        coordinator
            .fence_writes(Some("repair".to_owned()))
            .await
            .unwrap();
        let before = coordinator.health().await.unwrap();
        for operation in ["pending", "uploaded", "aborted", "missing"] {
            assert!(coordinator.mark_materialized(operation).await.is_err());
            assert!(
                coordinator
                    .mark_region_materialized(operation, "us-west-2")
                    .await
                    .is_err()
            );
        }
        assert!(coordinator.mark_objects_uploaded("pending").await.is_err());
        assert_eq!(coordinator.health().await.unwrap(), before);
    }
}

#[tokio::test]
async fn fenced_repair_completion_preserves_owned_gc_protection() {
    for coordinator in gc_coordinators() {
        let mut committed = request("committed");
        committed.refs[0].expected = None;
        coordinator.commit(committed.clone()).await.unwrap();
        let gc = coordinator.acquire_gc_fence().await.unwrap();
        // This state-machine fixture models already-durable regional I/O.
        // GC owns its captured protection even if acknowledgement compacts the record.
        for _ in 0..2 {
            assert_eq!(
                coordinator.mark_materialized("committed").await.unwrap(),
                PushTransactionState::Materialized
            );
        }
        assert_eq!(
            gc.protected_keys(),
            committed.uploaded_objects.into_iter().collect()
        );
        let health = coordinator.health().await.unwrap();
        assert!(!health.healthy);
        assert_eq!(health.epoch, gc.coordinator_epoch);
        assert_eq!(health.state_summary.unwrap().transaction_count, 0);
        coordinator
            .release_gc_fence(gc.coordinator_epoch)
            .await
            .unwrap();
        assert!(coordinator.health().await.unwrap().healthy);
    }
}

#[tokio::test]
async fn gc_fence_captures_protection_and_excludes_writes_until_release() {
    for coordinator in gc_coordinators() {
        let mut pending = request("gc-protected");
        pending.refs[0].expected = None;
        coordinator.begin(pending.clone()).await.unwrap();
        coordinator
            .mark_objects_uploaded(&pending.operation_id)
            .await
            .unwrap();
        let snapshot = coordinator.acquire_gc_fence().await.unwrap();
        assert_eq!(
            snapshot.protected_keys(),
            pending.uploaded_objects.iter().cloned().collect()
        );
        assert!(matches!(
            coordinator.commit(pending).await,
            Err(CoordinationError::Configuration { .. })
        ));
        coordinator
            .release_gc_fence(snapshot.coordinator_epoch)
            .await
            .unwrap();
        assert!(coordinator.health().await.unwrap().healthy);
    }
}

#[tokio::test]
async fn gc_release_preserves_a_later_fence_even_with_the_same_reason() {
    for coordinator in gc_coordinators() {
        let snapshot = coordinator.acquire_gc_fence().await.unwrap();
        coordinator
            .fence_writes(Some("repo garbage collection".to_owned()))
            .await
            .unwrap();
        let replacement = coordinator.health().await.unwrap();
        assert!(matches!(
            coordinator
                .release_gc_fence(snapshot.coordinator_epoch)
                .await,
            Err(CoordinationError::CasConflict { .. })
        ));
        assert_eq!(coordinator.health().await.unwrap(), replacement);
        assert!(!replacement.healthy);
    }
}

#[tokio::test]
async fn gc_admission_leaves_a_preexisting_operator_fence_unchanged() {
    for coordinator in gc_coordinators() {
        coordinator
            .fence_writes(Some("operator maintenance".to_owned()))
            .await
            .unwrap();
        let before = coordinator.health().await.unwrap();
        assert!(coordinator.acquire_gc_fence().await.is_err());
        assert_eq!(coordinator.health().await.unwrap(), before);
    }
}

#[tokio::test]
async fn gc_stale_release_cannot_clear_a_new_owner_after_verified_resume() {
    for coordinator in gc_coordinators() {
        let old = coordinator.acquire_gc_fence().await.unwrap();
        coordinator.resume_writes().await.unwrap();
        let current = coordinator.acquire_gc_fence().await.unwrap();
        assert!(
            coordinator
                .release_gc_fence(old.coordinator_epoch)
                .await
                .is_err()
        );
        assert!(!coordinator.health().await.unwrap().healthy);
        coordinator
            .release_gc_fence(current.coordinator_epoch)
            .await
            .unwrap();
        assert!(coordinator.health().await.unwrap().healthy);
    }
}

#[test]
fn gc_and_operator_fences_reject_epoch_exhaustion_without_mutation() {
    let mut state = CoordinatorRepoState {
        epoch: u64::MAX,
        ..Default::default()
    };
    let before = state.clone();
    assert!(acquire_coordinator_gc_fence("test", &mut state).is_err());
    assert_eq!(state, before);
    assert!(fence_coordinator_state(&mut state, Some("operator".to_owned())).is_err());
    assert_eq!(state, before);
}

#[tokio::test]
async fn gc_cas_retry_does_not_replace_a_racing_operator_fence() {
    struct RacingStore(TestVersionedStateStore);
    #[async_trait::async_trait]
    impl VersionedCoordinatorStateStore for RacingStore {
        async fn read_repo_state(
            &self,
            namespace: &str,
            repo: &str,
        ) -> Result<Option<CoordinatorStateRecord>> {
            self.0.read_repo_state(namespace, repo).await
        }

        async fn compare_and_swap_repo_state(
            &self,
            _: &str,
            _: &str,
            _: Option<u64>,
            _: &CoordinatorRepoState,
        ) -> Result<bool> {
            let mut record = self.0.record.lock().unwrap();
            assert!(
                record.is_none(),
                "GC retried a mutation against fenced state"
            );
            record.replace(CoordinatorStateRecord {
                version: 1,
                state: CoordinatorRepoState {
                    epoch: 2,
                    healthy: false,
                    fence_reason: Some("operator won CAS".to_owned()),
                    ..Default::default()
                },
            });
            Ok(false)
        }
    }
    let coordinator = VersionedStateWriteCoordinator::new(
        "test",
        "namespace",
        "repo",
        RacingStore(TestVersionedStateStore::default()),
    );
    assert!(coordinator.acquire_gc_fence().await.is_err());
    let health = coordinator.health().await.unwrap();
    assert!(!health.healthy);
    assert_eq!(health.reason.as_deref(), Some("operator won CAS"));
}

async fn assert_commit_replay_rejects_changed_authority(coordinator: &dyn WriteCoordinator) {
    let mut original = request("replay-identity");
    original.refs[0].expected = None;
    let committed = coordinator.commit(original.clone()).await.unwrap();
    for materialized in [false, true] {
        if materialized {
            coordinator
                .mark_materialized(&original.operation_id)
                .await
                .unwrap();
        }
        assert_eq!(
            coordinator
                .commit(original.clone())
                .await
                .unwrap()
                .commit_sequence,
            committed.commit_sequence
        );
        for change_publication in [false, true] {
            let mut changed = original.clone();
            if change_publication {
                changed.capsule_publication.activation_id = "5".repeat(64);
            } else {
                changed.refs[0].new = Some("different-ref".to_owned());
            }
            assert!(
                matches!(
                    coordinator.commit(changed).await,
                    Err(CoordinationError::CasConflict { .. })
                ),
                "materialized={materialized}, change_publication={change_publication}"
            );
        }
        assert_eq!(
            coordinator.ref_value("refs/heads/main").await.unwrap(),
            original.refs[0].new
        );
    }
}

#[tokio::test]
async fn versioned_commit_replay_rejects_changed_authority() {
    let coordinator = VersionedStateWriteCoordinator::new(
        "test",
        "namespace",
        "repo",
        TestVersionedStateStore::default(),
    );
    assert_commit_replay_rejects_changed_authority(&coordinator).await;
}

#[tokio::test]
async fn in_memory_commit_replay_rejects_changed_authority() {
    assert_commit_replay_rejects_changed_authority(&InMemoryWriteCoordinator::new()).await;
}

impl TestVersionedStateStore {
    fn seed_ref(&self, name: &str, value: &str) {
        let mut state = CoordinatorRepoState::default();
        state.refs.insert(name.to_owned(), value.to_owned());
        self.record
            .lock()
            .unwrap()
            .replace(CoordinatorStateRecord { version: 1, state });
    }
}

#[async_trait::async_trait]
impl VersionedCoordinatorStateStore for TestVersionedStateStore {
    async fn read_repo_state(
        &self,
        _namespace: &str,
        _repo_key: &str,
    ) -> Result<Option<CoordinatorStateRecord>> {
        Ok(self.record.lock().unwrap().clone())
    }

    async fn compare_and_swap_repo_state(
        &self,
        _namespace: &str,
        _repo_key: &str,
        expected_version: Option<u64>,
        next_state: &CoordinatorRepoState,
    ) -> Result<bool> {
        let mut record = self.record.lock().unwrap();
        let current_version = record.as_ref().map(|record| record.version);
        if current_version != expected_version {
            return Ok(false);
        }
        record.replace(CoordinatorStateRecord {
            version: expected_version.unwrap_or_default().saturating_add(1),
            state: next_state.clone(),
        });
        Ok(true)
    }
}

pub(crate) fn capsule_publication() -> CoordinatedCapsulePublication {
    CoordinatedCapsulePublication {
        base_root_digest: "1".repeat(64),
        transaction_id: "2".repeat(64),
        activation_id: "3".repeat(64),
        run_hash: "4".repeat(64),
        run_size: 1024,
    }
}

pub(crate) fn capsule_run_key() -> String {
    format!("repo/v2/capsules/44/{}", "4".repeat(64))
}

fn request(operation_id: &str) -> CommitRequest {
    CommitRequest {
        operation_id: operation_id.to_owned(),
        writer: "writer-a".to_owned(),
        region: "us-west-2".to_owned(),
        capsule_publication: capsule_publication(),
        refs: vec![CoordinatedRefUpdate {
            name: "refs/heads/main".to_owned(),
            expected: Some("abc".to_owned()),
            new: Some("bcd".to_owned()),
        }],
        uploaded_objects: vec![capsule_run_key()],
        target_regions: Vec::new(),
    }
}
