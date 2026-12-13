use std::sync::Mutex;
#[cfg(feature = "coordinator-dynamodb")]
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::CoordinationError;

use super::*;
use crate::write_coordinator::{
    apply_coordinator_control_plane_plan_with_backend, commit_uploaded_push_refs,
    coordinator_control_plane_remove_plan, dynamodb_coordinator_plan,
    remove_coordinator_control_plane_plan_with_backend,
};
use crate::write_coordinator::{capsule_publication, capsule_run_key};

#[derive(Default)]
struct FakeDynamoDbClient {
    table: Mutex<Option<DynamoDbCoordinatorTable>>,
    created: Mutex<Vec<DynamoDbCreateCoordinatorTable>>,
    tagged: Mutex<Vec<(String, BTreeMap<String, String>)>>,
    deleted: Mutex<Vec<String>>,
}

impl FakeDynamoDbClient {
    fn with_table(table: DynamoDbCoordinatorTable) -> Self {
        Self {
            table: Mutex::new(Some(table)),
            ..Self::default()
        }
    }

    fn created_count(&self) -> usize {
        self.created.lock().unwrap().len()
    }

    fn deleted_count(&self) -> usize {
        self.deleted.lock().unwrap().len()
    }
}

impl DynamoDbCoordinatorControlPlaneClient for FakeDynamoDbClient {
    fn describe_table(&self, _table_name: &str) -> Result<Option<DynamoDbCoordinatorTable>> {
        Ok(self.table.lock().unwrap().clone())
    }

    fn create_global_table(&self, request: DynamoDbCreateCoordinatorTable) -> Result<()> {
        self.table
            .lock()
            .unwrap()
            .replace(DynamoDbCoordinatorTable {
                table_name: request.table_name.clone(),
                regions: request.regions.clone(),
                witness_regions: request.witness_regions.clone(),
                billing_mode: request.billing_mode.clone(),
                consistency_mode: request.consistency_mode.clone(),
                same_account: true,
                tags: request.tags.clone(),
            });
        self.created.lock().unwrap().push(request);
        Ok(())
    }

    fn tag_table(&self, table_name: &str, tags: &BTreeMap<String, String>) -> Result<()> {
        self.tagged
            .lock()
            .unwrap()
            .push((table_name.to_owned(), tags.clone()));
        Ok(())
    }

    fn delete_table(&self, table_name: &str) -> Result<()> {
        self.table.lock().unwrap().take();
        self.deleted.lock().unwrap().push(table_name.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct FakeDynamoDbWriteClient {
    state: Mutex<Option<DynamoDbCoordinatorStateRecord>>,
    failed_cas: Mutex<usize>,
    writes: Mutex<usize>,
}

impl FakeDynamoDbWriteClient {
    fn with_state(state: DynamoDbRepoState) -> Self {
        Self {
            state: Mutex::new(Some(DynamoDbCoordinatorStateRecord { version: 1, state })),
            ..Self::default()
        }
    }

    fn fail_next_cas(&self, count: usize) {
        *self.failed_cas.lock().unwrap() = count;
    }

    fn fence_epoch(&self) {
        let mut state = self.state.lock().unwrap();
        let mut repo_state = state
            .as_ref()
            .map_or_else(DynamoDbRepoState::default, |record| record.state.clone());
        repo_state.epoch = repo_state.epoch.saturating_add(1);
        let next_version = state
            .as_ref()
            .map_or(1, |record| record.version.saturating_add(1));
        state.replace(DynamoDbCoordinatorStateRecord {
            version: next_version,
            state: repo_state,
        });
    }

    fn state(&self) -> DynamoDbRepoState {
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .map_or_else(DynamoDbRepoState::default, |record| record.state.clone())
    }

    fn write_count(&self) -> usize {
        *self.writes.lock().unwrap()
    }
}

#[async_trait]
impl DynamoDbWriteCoordinatorClient for FakeDynamoDbWriteClient {
    async fn read_repo_state(
        &self,
        _table_name: &str,
        _repo_key: &str,
    ) -> Result<Option<DynamoDbCoordinatorStateRecord>> {
        Ok(self.state.lock().unwrap().clone())
    }

    async fn compare_and_swap_repo_state(
        &self,
        _table_name: &str,
        _repo_key: &str,
        expected_version: Option<u64>,
        next_state: &DynamoDbRepoState,
    ) -> Result<bool> {
        let mut failed_cas = self.failed_cas.lock().unwrap();
        if *failed_cas > 0 {
            *failed_cas -= 1;
            return Ok(false);
        }
        drop(failed_cas);

        let mut state = self.state.lock().unwrap();
        let current_version = state.as_ref().map(|record| record.version);
        if current_version != expected_version {
            return Ok(false);
        }
        let next_version = expected_version.unwrap_or_default().saturating_add(1);
        *state = Some(DynamoDbCoordinatorStateRecord {
            version: next_version,
            state: next_state.clone(),
        });
        *self.writes.lock().unwrap() += 1;
        Ok(true)
    }
}

#[tokio::test]
async fn dynamodb_write_coordinator_commits_refs_through_single_state_cas() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);

    let outcome = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap();

    assert_eq!(outcome.state, PushTransactionState::Materialized);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("b".to_owned())
    );
    let state = client.state();
    assert!(!state.transactions.contains_key("op-1"));
    assert_eq!(
        state.completed_operations["op-1"].state,
        PushTransactionState::Materialized
    );
}

#[tokio::test]
async fn dynamodb_write_coordinator_replays_operation_id_idempotently() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);
    let request = commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]);

    let first = commit_and_materialize_in_fixture(&coordinator, request.clone())
        .await
        .unwrap();
    let second = commit_and_materialize_in_fixture(&coordinator, request)
        .await
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("b".to_owned())
    );
}

#[tokio::test]
async fn dynamodb_completed_operation_cache_is_bounded_but_replays_recent_operation() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client)
        .with_max_completed_operations(1);

    commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap();
    let second_request = commit_request("op-2", Some("b"), Some("c"), &["xorb/2"]);
    let first = commit_and_materialize_in_fixture(&coordinator, second_request.clone())
        .await
        .unwrap();
    let state = client.state();

    assert_eq!(state.completed_operations.len(), 1);
    assert!(!state.transactions.contains_key("op-2"));
    assert!(!state.completed_operations.contains_key("op-1"));
    assert!(state.completed_operations.contains_key("op-2"));
    assert_eq!(
        commit_and_materialize_in_fixture(&coordinator, second_request)
            .await
            .unwrap(),
        first
    );
    assert_eq!(
        coordinator
            .mark_region_materialized("op-2", "us-east-1")
            .await
            .unwrap(),
        PushTransactionState::Materialized
    );
}

#[tokio::test]
async fn dynamodb_health_reports_state_summary() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client)
        .with_max_completed_operations(2);

    commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap();
    coordinator
        .begin(commit_request("op-2", Some("b"), Some("c"), &["xorb/2"]))
        .await
        .unwrap();

    let health = coordinator.health().await.unwrap();
    let summary = health.state_summary.unwrap();

    assert_eq!(summary.transaction_count, 1);
    assert_eq!(summary.completed_operation_count, 1);
    assert_eq!(summary.max_completed_operations, 2);
    assert!(summary.state_bytes > 0);
    assert_eq!(summary.max_state_bytes, Some(MAX_REPO_STATE_BYTES));
}

#[tokio::test]
async fn dynamodb_write_coordinator_epoch_fences_pending_transaction_commit() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);
    let request = commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]);

    coordinator.begin(request.clone()).await.unwrap();
    client.fence_epoch();
    let err = coordinator.commit(request).await.unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("a".to_owned())
    );
}

#[tokio::test]
async fn dynamodb_write_coordinator_epoch_keeps_committed_replay_idempotent() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);
    let request = commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]);

    let first = coordinator.commit(request.clone()).await.unwrap();
    client.fence_epoch();
    let second = coordinator.commit(request).await.unwrap();

    assert_eq!(first, second);
}

#[tokio::test]
async fn dynamodb_write_coordinator_failover_fence_blocks_writes_until_resume() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);

    let fence = coordinator
        .fence_writes(Some("operator fenced region-a".to_owned()))
        .await
        .unwrap();
    let err = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap_err();
    let resume = coordinator.resume_writes().await.unwrap();
    let outcome = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap();

    assert_eq!(fence.previous_epoch, 1);
    assert_eq!(fence.coordinator_epoch, 2);
    assert!(!fence.healthy);
    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert_eq!(resume.coordinator_epoch, 2);
    assert!(resume.healthy);
    assert_eq!(outcome.coordinator_epoch, 2);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("b".to_owned())
    );
}

#[tokio::test]
async fn dynamodb_write_coordinator_rejects_stale_ref_update() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);

    let err = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-1", Some("stale"), Some("b"), &["xorb/1"]),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, CoordinationError::NonFastForward { .. }));
    let state = client.state();
    assert!(!state.transactions.contains_key("op-1"));
    assert_eq!(
        state.completed_operations["op-1"].state,
        PushTransactionState::Aborted
    );
}

#[tokio::test]
async fn dynamodb_write_coordinator_retries_cas_conflict() {
    let client = FakeDynamoDbWriteClient::default();
    client.fail_next_cas(1);
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);

    let state = coordinator
        .begin(commit_request("op-1", None, Some("b"), &[]))
        .await
        .unwrap();

    assert_eq!(state, PushTransactionState::Pending);
    assert_eq!(client.write_count(), 1);
}

#[tokio::test]
async fn dynamodb_write_coordinator_reports_repair_gaps() {
    let client = FakeDynamoDbWriteClient::with_state(state_with_ref("refs/heads/main", "a"));
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);
    let mut request = commit_request("op-1", Some("a"), Some("b"), &["xorb/1"]);
    request.target_regions = vec!["us-east-1".to_owned(), "us-west-2".to_owned()];

    commit_and_materialize_in_fixture(&coordinator, request)
        .await
        .unwrap();
    let snapshot = coordinator.repair_snapshot().await.unwrap();

    assert_eq!(snapshot.materialization_gaps.len(), 1);
    assert_eq!(snapshot.materialization_gaps[0].region, "us-west-2");
    assert_eq!(
        snapshot.materialization_gaps[0].uploaded_objects,
        vec!["xorb/1".to_owned(), capsule_run_key()]
    );
}

#[tokio::test]
async fn dynamodb_write_coordinator_protects_unmaterialized_objects_from_gc() {
    let client = FakeDynamoDbWriteClient::default();
    let coordinator = DynamoDbWriteCoordinator::new("crab-coordinator", "org/repo", &client);
    let request = commit_request("op-1", None, Some("b"), &["xorb/1"]);

    coordinator.begin(request).await.unwrap();
    coordinator.mark_objects_uploaded("op-1").await.unwrap();
    let snapshot = coordinator.gc_safety_snapshot().await.unwrap();

    assert_eq!(
        snapshot.protected_keys(),
        std::collections::HashSet::from(["xorb/1".to_owned(), capsule_run_key()])
    );
}

#[cfg(feature = "coordinator-dynamodb")]
#[tokio::test]
#[ignore = "requires DynamoDB Local at CRAB_DYNAMODB_LOCAL_ENDPOINT or http://127.0.0.1:8000"]
async fn dynamodb_local_exercises_sdk_single_item_cas() {
    let endpoint = std::env::var("CRAB_DYNAMODB_LOCAL_ENDPOINT")
        .unwrap_or_else(|_| "http://127.0.0.1:8000".to_owned());
    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new("us-east-1"))
        .endpoint_url(endpoint)
        .load()
        .await;
    let client = aws_sdk_dynamodb::Client::new(&config);
    let table_name = unique_local_table_name();
    create_local_table(&client, &table_name).await;

    let coordinator = DynamoDbWriteCoordinator::new(
        table_name.clone(),
        "local/repo",
        AwsDynamoDbWriteCoordinatorClient::new(client.clone()),
    );

    let first = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-local-1", None, Some("a"), &["xorb/local-1"]),
    )
    .await
    .unwrap();
    let replay = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-local-1", None, Some("a"), &["xorb/local-1"]),
    )
    .await
    .unwrap();
    let stale = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-local-2", None, Some("b"), &["xorb/local-2"]),
    )
    .await
    .unwrap_err();
    let fence = coordinator
        .fence_writes(Some("local verification fence".to_owned()))
        .await
        .unwrap();
    let fenced_write = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-local-3", Some("a"), Some("c"), &["xorb/local-3"]),
    )
    .await
    .unwrap_err();
    let resume = coordinator.resume_writes().await.unwrap();
    let second = commit_and_materialize_in_fixture(
        &coordinator,
        commit_request("op-local-3", Some("a"), Some("c"), &["xorb/local-3"]),
    )
    .await
    .unwrap();
    let health = coordinator.health().await.unwrap();

    assert_eq!(first.state, PushTransactionState::Materialized);
    assert_eq!(first, replay);
    assert!(matches!(stale, CoordinationError::NonFastForward { .. }));
    assert!(!fence.healthy);
    assert!(matches!(
        fenced_write,
        CoordinationError::Configuration { .. }
    ));
    assert!(resume.healthy);
    assert_eq!(second.coordinator_epoch, resume.coordinator_epoch);
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("c".to_owned())
    );
    assert!(health.healthy);
    assert!(health.linearizable);

    let pending = commit_request("op-gc", Some("c"), Some("d"), &["xorb/gc"]);
    coordinator.begin(pending.clone()).await.unwrap();
    coordinator
        .mark_objects_uploaded(&pending.operation_id)
        .await
        .unwrap();
    let gc = coordinator.acquire_gc_fence().await.unwrap();
    assert_eq!(
        gc.protected_keys(),
        pending.uploaded_objects.iter().cloned().collect()
    );
    coordinator
        .fence_writes(Some("operator after GC".to_owned()))
        .await
        .unwrap();
    assert!(
        coordinator
            .release_gc_fence(gc.coordinator_epoch)
            .await
            .is_err()
    );
    assert!(!coordinator.health().await.unwrap().healthy);
    coordinator.resume_writes().await.unwrap();
    let gc = coordinator.acquire_gc_fence().await.unwrap();
    coordinator
        .release_gc_fence(gc.coordinator_epoch)
        .await
        .unwrap();
    assert!(coordinator.health().await.unwrap().healthy);

    let repair_request = commit_request("op-repair", Some("c"), Some("e"), &["xorb/repair"]);
    let committed = coordinator.commit(repair_request.clone()).await.unwrap();
    let fence = coordinator
        .fence_writes(Some("repair".to_owned()))
        .await
        .unwrap();
    let repair = coordinator.repair_snapshot().await.unwrap();
    assert_eq!(repair.coordinator_epoch, fence.coordinator_epoch);
    assert_eq!(repair.materialization_gaps.len(), 1);
    assert_eq!(
        repair.materialization_gaps[0].commit_sequence,
        committed.commit_sequence
    );
    // The SDK fixture models successful regional I/O before acknowledgement.
    assert_eq!(
        coordinator
            .mark_region_materialized("op-repair", "us-east-1")
            .await
            .unwrap(),
        PushTransactionState::Materialized
    );
    assert!(
        coordinator
            .repair_snapshot()
            .await
            .unwrap()
            .materialization_gaps
            .is_empty()
    );
    assert!(!coordinator.health().await.unwrap().healthy);
    assert!(coordinator.commit(repair_request).await.is_err());
    coordinator.resume_writes().await.unwrap();
    assert_eq!(
        coordinator.ref_value("refs/heads/main").await.unwrap(),
        Some("e".to_owned())
    );

    let _ = client.delete_table().table_name(table_name).send().await;
}

#[tokio::test]
async fn dynamodb_backend_apply_creates_missing_mrsc_table() {
    let plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);
    let client = FakeDynamoDbClient::default();
    let backend = DynamoDbCoordinatorBackend::new(&client);

    let status = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.created_count(), 1);
    assert_eq!(
        client.created.lock().unwrap()[0].regions,
        vec!["us-east-1".to_owned(), "us-west-2".to_owned()]
    );
    assert_eq!(
        client.created.lock().unwrap()[0].witness_regions,
        vec!["us-east-2".to_owned()]
    );
    assert_eq!(client.tagged.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn dynamodb_backend_apply_rejects_invalid_mrsc_region_set_before_mutation() {
    let plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["eu-west-1".to_owned()]);
    let client = FakeDynamoDbClient::default();
    let backend = DynamoDbCoordinatorBackend::new(&client);
    let status = backend.status(&plan).await.unwrap();

    assert!(status.checks.iter().any(|check| {
        check.state == CoordinatorCheckState::Drifted
            && check.message.contains("supported AWS MRSC region set")
    }));

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert_eq!(client.created_count(), 0);
}

#[tokio::test]
async fn dynamodb_backend_apply_rejects_drift_before_mutation() {
    let plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);
    let mut table = verified_table(&plan);
    table.consistency_mode = "MREC".to_owned();
    let client = FakeDynamoDbClient::with_table(table);
    let backend = DynamoDbCoordinatorBackend::new(&client);

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
    assert_eq!(client.created_count(), 0);
}

#[tokio::test]
async fn dynamodb_backend_remove_requires_owned_verified_table() {
    let apply_plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);
    let remove_plan = coordinator_control_plane_remove_plan(&apply_plan);
    let client = FakeDynamoDbClient::with_table(verified_table(&apply_plan));
    let backend = DynamoDbCoordinatorBackend::new(&client);

    let status = remove_coordinator_control_plane_plan_with_backend(&remove_plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.deleted_count(), 1);
}

#[tokio::test]
async fn dynamodb_backend_remove_rejects_unowned_table() {
    let apply_plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);
    let remove_plan = coordinator_control_plane_remove_plan(&apply_plan);
    let mut table = verified_table(&apply_plan);
    table.tags.clear();
    let client = FakeDynamoDbClient::with_table(table);
    let backend = DynamoDbCoordinatorBackend::new(&client);

    let err = remove_coordinator_control_plane_plan_with_backend(&remove_plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert_eq!(client.deleted_count(), 0);
}

fn verified_table(plan: &CoordinatorControlPlanePlan) -> DynamoDbCoordinatorTable {
    let topology = dynamodb_mrsc_topology(plan).unwrap();
    DynamoDbCoordinatorTable {
        table_name: plan.name.clone(),
        regions: topology.table_regions.into_iter().collect(),
        witness_regions: topology.witness_regions.into_iter().collect(),
        billing_mode: "PAY_PER_REQUEST".to_owned(),
        consistency_mode: "MRSC".to_owned(),
        same_account: true,
        tags: expected_ownership_tags(plan),
    }
}

fn state_with_ref(name: &str, value: &str) -> DynamoDbRepoState {
    let mut state = DynamoDbRepoState::default();
    state.refs.insert(name.to_owned(), value.to_owned());
    state
}

// These state-machine fixtures model completed regional I/O explicitly.
async fn commit_and_materialize_in_fixture(
    coordinator: &dyn WriteCoordinator,
    request: CommitRequest,
) -> Result<CommitOutcome> {
    let region = request.region.clone();
    let mut outcome = commit_uploaded_push_refs(coordinator, request).await?;
    outcome.state = coordinator
        .mark_region_materialized(&outcome.operation_id, &region)
        .await?;
    Ok(outcome)
}

fn commit_request(
    operation_id: &str,
    expected: Option<&str>,
    new: Option<&str>,
    uploaded_objects: &[&str],
) -> CommitRequest {
    CommitRequest {
        operation_id: operation_id.to_owned(),
        writer: "east".to_owned(),
        region: "us-east-1".to_owned(),
        capsule_publication: capsule_publication(),
        refs: vec![crate::write_coordinator::CoordinatedRefUpdate {
            name: "refs/heads/main".to_owned(),
            expected: expected.map(str::to_owned),
            new: new.map(str::to_owned),
        }],
        uploaded_objects: uploaded_objects
            .iter()
            .map(|object| (*object).to_owned())
            .chain(std::iter::once(capsule_run_key()))
            .collect(),
        target_regions: Vec::new(),
    }
}

#[cfg(feature = "coordinator-dynamodb")]
fn unique_local_table_name() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after Unix epoch")
        .as_nanos();
    format!("crab-active-active-local-{timestamp}")
}

#[cfg(feature = "coordinator-dynamodb")]
async fn create_local_table(client: &aws_sdk_dynamodb::Client, table_name: &str) {
    use aws_sdk_dynamodb::types::{
        AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType,
    };

    let pk = AttributeDefinition::builder()
        .attribute_name("pk")
        .attribute_type(ScalarAttributeType::S)
        .build()
        .expect("pk attribute definition should build");
    let sk = AttributeDefinition::builder()
        .attribute_name("sk")
        .attribute_type(ScalarAttributeType::S)
        .build()
        .expect("sk attribute definition should build");
    let hash_key = KeySchemaElement::builder()
        .attribute_name("pk")
        .key_type(KeyType::Hash)
        .build()
        .expect("pk key schema should build");
    let range_key = KeySchemaElement::builder()
        .attribute_name("sk")
        .key_type(KeyType::Range)
        .build()
        .expect("sk key schema should build");

    client
        .create_table()
        .table_name(table_name)
        .attribute_definitions(pk)
        .attribute_definitions(sk)
        .key_schema(hash_key)
        .key_schema(range_key)
        .billing_mode(BillingMode::PayPerRequest)
        .send()
        .await
        .expect("DynamoDB Local coordinator table should be created");
}
