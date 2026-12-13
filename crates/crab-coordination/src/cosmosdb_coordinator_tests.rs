use std::sync::Mutex;

use crate::error::CoordinationError;
use crate::write_coordinator::{capsule_publication, capsule_run_key};
use async_trait::async_trait;

use super::*;
use crate::write_coordinator::{
    CommitRequest, CoordinatedRefUpdate, CoordinatorRepoState, CoordinatorStateRecord,
    VersionedCoordinatorStateStore, apply_coordinator_control_plane_plan_with_backend,
    commit_uploaded_push_refs, coordinator_control_plane_remove_plan, cosmosdb_coordinator_plan,
    remove_coordinator_control_plane_plan_with_backend,
};

#[derive(Default)]
struct FakeCosmosDbClient {
    account: Mutex<Option<CosmosDbCoordinatorAccount>>,
    created: Mutex<Vec<CosmosDbCreateCoordinatorAccount>>,
    databases: Mutex<Vec<CosmosDbCoordinatorDatabase>>,
    deleted: Mutex<Vec<String>>,
}

impl FakeCosmosDbClient {
    fn with_account(account: CosmosDbCoordinatorAccount) -> Self {
        Self {
            account: Mutex::new(Some(account)),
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
impl CosmosDbCoordinatorControlPlaneClient for FakeCosmosDbClient {
    async fn describe_account(
        &self,
        _account_name: &str,
    ) -> Result<Option<CosmosDbCoordinatorAccount>> {
        Ok(self.account.lock().unwrap().clone())
    }

    async fn create_account(&self, request: CosmosDbCreateCoordinatorAccount) -> Result<()> {
        self.account
            .lock()
            .unwrap()
            .replace(CosmosDbCoordinatorAccount {
                account_name: request.account_name.clone(),
                regions: request.regions.clone(),
                failover_priority_regions: request.failover_priority_regions.clone(),
                consistency: request.consistency.clone(),
                write_mode: request.write_mode.clone(),
                multi_region_writes_enabled: false,
                automatic_failover: request.automatic_failover,
                tags: request.tags.clone(),
                database: None,
            });
        self.created.lock().unwrap().push(request);
        Ok(())
    }

    async fn create_database_and_containers(
        &self,
        _account_name: &str,
        database: CosmosDbCoordinatorDatabase,
    ) -> Result<()> {
        if let Some(account) = self.account.lock().unwrap().as_mut() {
            account.database = Some(database.clone());
        }
        self.databases.lock().unwrap().push(database);
        Ok(())
    }

    async fn delete_account(&self, account_name: &str) -> Result<()> {
        self.account.lock().unwrap().take();
        self.deleted.lock().unwrap().push(account_name.to_owned());
        Ok(())
    }
}

#[tokio::test]
async fn cosmosdb_backend_apply_creates_strong_single_write_account() {
    let plan = cosmosdb_coordinator_plan("crab-coordinator", "eastus", &["westus2".to_owned()]);
    let client = FakeCosmosDbClient::default();
    let backend = CosmosDbCoordinatorBackend::new(&client);

    let status = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.created.lock().unwrap().len(), 1);
    assert_eq!(client.databases.lock().unwrap().len(), 1);
    assert_eq!(client.created.lock().unwrap()[0].consistency, "Strong");
    assert_eq!(
        client.created.lock().unwrap()[0].failover_priority_regions,
        vec!["eastus".to_owned(), "westus2".to_owned()]
    );
}

#[tokio::test]
async fn cosmosdb_backend_apply_rejects_multi_region_writes_before_mutation() {
    let plan = cosmosdb_coordinator_plan("crab-coordinator", "eastus", &["westus2".to_owned()]);
    let mut account = verified_account(&plan);
    account.multi_region_writes_enabled = true;
    let client = FakeCosmosDbClient::with_account(account);
    let backend = CosmosDbCoordinatorBackend::new(&client);

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
    assert!(client.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cosmosdb_backend_apply_rejects_failover_order_drift_before_mutation() {
    let plan = cosmosdb_coordinator_plan("crab-coordinator", "eastus", &["westus2".to_owned()]);
    let mut account = verified_account(&plan);
    account.failover_priority_regions = vec!["westus2".to_owned(), "eastus".to_owned()];
    account.database = None;
    let client = FakeCosmosDbClient::with_account(account);
    let backend = CosmosDbCoordinatorBackend::new(&client);

    let err = apply_coordinator_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CoordinationError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
    assert!(client.databases.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cosmosdb_backend_remove_requires_owned_verified_account() {
    let apply_plan =
        cosmosdb_coordinator_plan("crab-coordinator", "eastus", &["westus2".to_owned()]);
    let remove_plan = coordinator_control_plane_remove_plan(&apply_plan);
    let client = FakeCosmosDbClient::with_account(verified_account(&apply_plan));
    let backend = CosmosDbCoordinatorBackend::new(&client);

    let status = remove_coordinator_control_plane_plan_with_backend(&remove_plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(client.deleted.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cosmosdb_write_coordinator_rejects_stale_same_ref() {
    let store = FakeStateStore::default();
    store.seed_ref("refs/heads/main", "a");
    let coordinator =
        CosmosDbWriteCoordinator::new("global", "crab-coordinator", "org/repo", &store);

    let first = commit_uploaded_push_refs(&coordinator, commit_request("op-1", Some("a"), "b"))
        .await
        .unwrap();
    let err = commit_uploaded_push_refs(&coordinator, commit_request("op-2", Some("a"), "c"))
        .await
        .unwrap_err();

    assert_eq!(first.coordinator_epoch, 1);
    assert!(matches!(err, CoordinationError::NonFastForward { .. }));
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn cosmosdb_state_document_body_uses_hashed_id_and_repo_partition() {
    let mut state = CoordinatorRepoState::default();
    state.refs.insert("refs/heads/main".into(), "abc".into());
    let doc_id = cosmosdb_state_document_id("org/repo");

    let body = cosmosdb_state_document_body("org/repo", &doc_id, 7, &state).unwrap();

    assert_eq!(body["id"], doc_id);
    assert_eq!(body["repo"], "org/repo");
    assert_eq!(body["version"], 7);
    assert_eq!(cosmosdb_partition_key_header("org/repo"), "[\"org/repo\"]");
    assert_eq!(doc_id.len(), 69);
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn cosmosdb_state_document_from_json_parses_version_and_etag() {
    let mut state = CoordinatorRepoState::default();
    state.refs.insert("refs/heads/main".into(), "abc".into());
    let state_json = serde_json::to_string(&state).unwrap();
    let value = serde_json::json!({
        "id": cosmosdb_state_document_id("org/repo"),
        "repo": "org/repo",
        "version": "9",
        "state": state_json,
        "_etag": "\"etag-1\"",
    });

    let document = cosmosdb_state_document_from_json("org/repo", &value).unwrap();

    assert_eq!(document.record.version, 9);
    assert_eq!(
        document.record.state.refs.get("refs/heads/main"),
        Some(&"abc".to_owned())
    );
    assert_eq!(document.etag, "\"etag-1\"");
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn cosmosdb_http_date_formats_rfc1123() {
    let date = cosmosdb_http_date(UNIX_EPOCH + std::time::Duration::from_secs(0)).unwrap();

    assert_eq!(date, "Thu, 01 Jan 1970 00:00:00 GMT");
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn cosmosdb_failover_priority_regions_sort_provider_policy_order() {
    let properties = serde_json::json!({
        "locations": [
            {"locationName": "eastus", "failoverPriority": 0},
            {"locationName": "westus2", "failoverPriority": 1}
        ],
        "failoverPolicies": [
            {"locationName": "westus2", "failoverPriority": 1},
            {"locationName": "eastus", "failoverPriority": 0}
        ]
    });

    assert_eq!(
        cosmosdb_failover_priority_regions(&properties),
        vec!["eastus".to_owned(), "westus2".to_owned()]
    );
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn cosmosdb_account_body_uses_planned_failover_priority_order() {
    let request = create_account_request(&cosmosdb_coordinator_plan(
        "crab-coordinator",
        "eastus",
        &["westus2".to_owned()],
    ));

    let body = cosmosdb_account_body(&request);

    assert_eq!(body["location"], "eastus");
    assert_eq!(body["properties"]["locations"][0]["locationName"], "eastus");
    assert_eq!(
        body["properties"]["locations"][0]["failoverPriority"],
        serde_json::json!(0)
    );
    assert_eq!(
        body["properties"]["locations"][1]["locationName"],
        "westus2"
    );
    assert_eq!(
        body["properties"]["locations"][1]["failoverPriority"],
        serde_json::json!(1)
    );
}

fn verified_account(plan: &CoordinatorControlPlanePlan) -> CosmosDbCoordinatorAccount {
    CosmosDbCoordinatorAccount {
        account_name: plan.name.clone(),
        regions: planned_regions(plan).into_iter().collect(),
        failover_priority_regions: planned_failover_priority_regions(plan),
        consistency: "Strong".to_owned(),
        write_mode: "single-write-region-with-fenced-failover".to_owned(),
        multi_region_writes_enabled: false,
        automatic_failover: true,
        tags: expected_tags(plan),
        database: Some(planned_database()),
    }
}

fn commit_request(operation_id: &str, expected: Option<&str>, new: &str) -> CommitRequest {
    CommitRequest {
        operation_id: operation_id.to_owned(),
        writer: "west".to_owned(),
        region: "westus2".to_owned(),
        capsule_publication: capsule_publication(),
        refs: vec![CoordinatedRefUpdate {
            name: "refs/heads/main".to_owned(),
            expected: expected.map(str::to_owned),
            new: Some(new.to_owned()),
        }],
        uploaded_objects: vec![capsule_run_key()],
        target_regions: vec!["eastus".to_owned()],
    }
}
