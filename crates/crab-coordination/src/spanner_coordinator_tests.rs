use std::sync::Mutex;

use crate::error::CoordinationError;
use crate::write_coordinator::{capsule_publication, capsule_run_key};
use async_trait::async_trait;

use super::*;
use crate::write_coordinator::{
    CommitRequest, CoordinatedRefUpdate, CoordinatorRepoState, CoordinatorStateRecord,
    VersionedCoordinatorStateStore, apply_coordinator_control_plane_plan_with_backend,
    commit_uploaded_push_refs, coordinator_control_plane_remove_plan,
    remove_coordinator_control_plane_plan_with_backend, spanner_coordinator_plan,
};

#[derive(Default)]
struct FakeSpannerClient {
    instance: Mutex<Option<SpannerCoordinatorInstance>>,
    created: Mutex<Vec<SpannerCreateCoordinator>>,
    databases: Mutex<Vec<SpannerCoordinatorDatabase>>,
    deleted: Mutex<Vec<String>>,
}

impl FakeSpannerClient {
    fn with_instance(instance: SpannerCoordinatorInstance) -> Self {
        Self {
            instance: Mutex::new(Some(instance)),
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct FakeStateStore {
    record: Mutex<Option<CoordinatorStateRecord>>,
}

impl FakeStateStore {
    fn seed_ref(&self, name: &str, value: &str) {
        let mut state = CoordinatorRepoState::default();
        state.refs.insert(name.to_owned(), value.to_owned());
        self.record
            .lock()
            .unwrap()
            .replace(CoordinatorStateRecord { version: 1, state });
    }
}

#[async_trait]
impl VersionedCoordinatorStateStore for FakeStateStore {
    async fn read_repo_state(
        &self,
        _namespace: &str,
        _repo_key: &str,
    ) -> crate::Result<Option<CoordinatorStateRecord>> {
        Ok(self.record.lock().unwrap().clone())
    }

    async fn compare_and_swap_repo_state(
        &self,
        _namespace: &str,
        _repo_key: &str,
        expected_version: Option<u64>,
        next_state: &CoordinatorRepoState,
    ) -> crate::Result<bool> {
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

#[async_trait]
impl SpannerCoordinatorControlPlaneClient for FakeSpannerClient {
    async fn describe_instance(
        &self,
        _instance_id: &str,
    ) -> Result<Option<SpannerCoordinatorInstance>> {
        Ok(self.instance.lock().unwrap().clone())
    }

    async fn create_instance(&self, request: SpannerCreateCoordinator) -> Result<()> {
        self.instance
            .lock()
            .unwrap()
            .replace(SpannerCoordinatorInstance {
                instance_id: request.instance_id.clone(),
                instance_config_id: request.instance_config_id.clone(),
                regions: request.regions.clone(),
                edition: request.edition.clone(),
                external_consistency: true,
                serializable_transactions: true,
                strong_reads: true,
                labels: request.labels.clone(),
                database: None,
            });
        self.created.lock().unwrap().push(request);
        Ok(())
    }

    async fn create_database(
        &self,
        _instance_id: &str,
        database: SpannerCoordinatorDatabase,
    ) -> Result<()> {
        if let Some(instance) = self.instance.lock().unwrap().as_mut() {
            instance.database = Some(database.clone());
        }
        self.databases.lock().unwrap().push(database);
        Ok(())
    }

    async fn delete_instance(&self, instance_id: &str) -> Result<()> {
        self.instance.lock().unwrap().take();
        self.deleted.lock().unwrap().push(instance_id.to_owned());
        Ok(())
    }
}

#[tokio::test]
async fn spanner_backend_apply_creates_missing_external_consistency_instance() {
    let plan = spanner_coordinator_plan("crab-coordinator", "nam3", &["eur3".to_owned()]);
    let client = FakeSpannerClient::default();
    let backend = SpannerCoordinatorBackend::new(&client);

    let status = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.created.lock().unwrap().len(), 1);
    assert_eq!(client.created.lock().unwrap()[0].instance_config_id, "nam3");
    assert_eq!(
        client.created.lock().unwrap()[0].database_id,
        "crab_coordinator"
    );
}

#[tokio::test]
async fn spanner_backend_apply_rejects_non_external_consistency_before_mutation() {
    let plan = spanner_coordinator_plan("crab-coordinator", "nam3", &["eur3".to_owned()]);
    let mut instance = verified_instance(&plan);
    instance.external_consistency = false;
    let client = FakeSpannerClient::with_instance(instance);
    let backend = SpannerCoordinatorBackend::new(&client);

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
    assert!(client.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn spanner_backend_apply_rejects_instance_config_drift_before_mutation() {
    let plan = spanner_coordinator_plan("crab-coordinator", "nam3", &["eur3".to_owned()]);
    let mut instance = verified_instance(&plan);
    instance.instance_config_id = "eur3".to_owned();
    instance.regions = planned_regions(&plan).into_iter().collect();
    let client = FakeSpannerClient::with_instance(instance);
    let backend = SpannerCoordinatorBackend::new(&client);

    let status = backend.status(&plan).await.unwrap();
    let check = status
        .checks
        .iter()
        .find(|check| check.managed_resource_id.ends_with("-instance"))
        .unwrap();
    assert_eq!(check.state, CoordinatorCheckState::Drifted);
    assert!(check.message.contains("instance config ID"));

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
    assert!(client.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn spanner_backend_remove_requires_owned_verified_instance() {
    let apply_plan = spanner_coordinator_plan("crab-coordinator", "nam3", &["eur3".to_owned()]);
    let remove_plan = coordinator_control_plane_remove_plan(&apply_plan);
    let client = FakeSpannerClient::with_instance(verified_instance(&apply_plan));
    let backend = SpannerCoordinatorBackend::new(&client);

    let status = remove_coordinator_control_plane_plan_with_backend(&remove_plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.deleted.lock().unwrap().len(), 1);
}

#[cfg(feature = "coordinator-spanner")]
#[test]
fn spanner_rest_instance_mapping_uses_config_replicas_and_ready_contract() {
    let plan = spanner_coordinator_plan(
        "crab-coordinator",
        "nam3",
        &["us-east1".to_owned(), "us-west1".to_owned()],
    );
    let instance = serde_json::json!({
        "name": "projects/test-project/instances/crab-coordinator",
        "config": "projects/test-project/instanceConfigs/nam3",
        "state": "READY",
        "edition": "ENTERPRISE_PLUS",
        "labels": expected_labels(&plan),
    });
    let config = serde_json::json!({
        "replicas": [
            {"location": "us-east1"},
            {"location": "us-west1"}
        ]
    });
    let database = SpannerCoordinatorDatabase {
        database_id: SPANNER_DATABASE_ID.to_owned(),
        tables: vec![
            "PushTransaction".to_owned(),
            "RepoEpoch".to_owned(),
            "RepoState".to_owned(),
            "RefState".to_owned(),
        ],
    };

    let mapped = spanner_instance_from_json(&instance, Some(&config), Some(database))
        .expect("map REST instance");

    assert_eq!(mapped.instance_id, "crab-coordinator");
    assert_eq!(mapped.instance_config_id, "nam3");
    assert_eq!(
        mapped.regions,
        vec![
            "nam3".to_owned(),
            "us-east1".to_owned(),
            "us-west1".to_owned()
        ]
    );
    assert!(mapped.external_consistency);
    assert!(mapped.serializable_transactions);
    assert!(mapped.strong_reads);
    assert_eq!(
        mapped.database.as_ref().unwrap().database_id,
        SPANNER_DATABASE_ID
    );
}

#[cfg(feature = "coordinator-spanner")]
#[test]
fn spanner_result_set_to_repo_state_parses_versioned_state() {
    let state = CoordinatorRepoState {
        epoch: 7,
        healthy: true,
        fence_reason: None,
        refs: BTreeMap::from([("refs/heads/main".to_owned(), "abc".to_owned())]),
        transactions: BTreeMap::new(),
        ..CoordinatorRepoState::default()
    };
    let state_json = serde_json::to_string(&state).unwrap();
    let result = serde_json::json!({
        "rows": [[
            "3",
            state_json
        ]]
    });

    let record = spanner_repo_state_from_result_set("org/repo", &result)
        .unwrap()
        .unwrap();

    assert_eq!(record.version, 3);
    assert_eq!(record.state, state);
}

#[cfg(feature = "coordinator-spanner")]
#[test]
fn spanner_state_mutation_body_uses_insert_or_update_shape() {
    let body = spanner_repo_state_commit_body("tx-1", "org/repo", 4, "{\"epoch\":1}", 123);

    assert_eq!(body["transactionId"], "tx-1");
    assert_eq!(
        body["mutations"][0]["insertOrUpdate"]["table"],
        SPANNER_STATE_TABLE
    );
    assert_eq!(
        body["mutations"][0]["insertOrUpdate"]["columns"],
        serde_json::json!(["Repo", "Version", "State", "UpdatedAtMs"])
    );
    assert_eq!(
        body["mutations"][0]["insertOrUpdate"]["values"][0],
        serde_json::json!(["org/repo", "4", "{\"epoch\":1}", "123"])
    );
}

#[tokio::test]
async fn spanner_write_coordinator_rejects_stale_same_ref() {
    let store = FakeStateStore::default();
    store.seed_ref("refs/heads/main", "a");
    let coordinator =
        SpannerWriteCoordinator::new("global", SPANNER_DATABASE_ID, "org/repo", &store);

    let first = commit_uploaded_push_refs(&coordinator, commit_request("op-1", Some("a"), "b"))
        .await
        .unwrap();
    let err = commit_uploaded_push_refs(&coordinator, commit_request("op-2", Some("a"), "c"))
        .await
        .unwrap_err();

    assert_eq!(first.coordinator_epoch, 1);
    assert!(matches!(err, CoordinationError::NonFastForward { .. }));
}

fn verified_instance(plan: &CoordinatorControlPlanePlan) -> SpannerCoordinatorInstance {
    SpannerCoordinatorInstance {
        instance_id: plan.name.clone(),
        instance_config_id: planned_instance_config_id(plan),
        regions: planned_regions(plan).into_iter().collect(),
        edition: "ENTERPRISE_PLUS".to_owned(),
        external_consistency: true,
        serializable_transactions: true,
        strong_reads: true,
        labels: expected_labels(plan),
        database: Some(planned_database()),
    }
}

fn commit_request(operation_id: &str, expected: Option<&str>, new: &str) -> CommitRequest {
    CommitRequest {
        operation_id: operation_id.to_owned(),
        writer: "west".to_owned(),
        region: "us-west1".to_owned(),
        capsule_publication: capsule_publication(),
        refs: vec![CoordinatedRefUpdate {
            name: "refs/heads/main".to_owned(),
            expected: expected.map(str::to_owned),
            new: Some(new.to_owned()),
        }],
        uploaded_objects: vec![capsule_run_key()],
        target_regions: vec!["us-east1".to_owned()],
    }
}
