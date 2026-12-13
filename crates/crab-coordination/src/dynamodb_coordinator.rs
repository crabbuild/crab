//! DynamoDB coordinator control-plane backend.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{CoordinationError, Result};
use crate::write_coordinator::{
    CommitOutcome, CommitRequest, CoordinatorApplyStatus, CoordinatorCheckState,
    CoordinatorControlPlaneBackend, CoordinatorControlPlanePlan, CoordinatorControlPlaneRequest,
    CoordinatorControlPlaneStatus, CoordinatorFenceOutcome, CoordinatorGcSafetySnapshot,
    CoordinatorHealth, CoordinatorRepairSnapshot, CoordinatorRepoState, CoordinatorStateRecord,
    CoordinatorTransactionRecord, ManagedCoordinatorProvider, PushTransactionState,
    VersionedCoordinatorStateStore, VersionedStateWriteCoordinator, WriteCoordinator,
    coordination_error, coordinator_control_plane_check,
};
use async_trait::async_trait;

const OWNERSHIP_MANAGED: &str = "crab:managed";
const OWNERSHIP_RESOURCE: &str = "crab:resource";
const OWNERSHIP_COORDINATOR: &str = "crab:coordinator";
#[cfg(feature = "coordinator-dynamodb")]
const STATE_SORT_KEY: &str = "state";
const MAX_REPO_STATE_BYTES: usize = 350 * 1024;
const DEFAULT_CAS_ATTEMPTS: usize = 16;
const DEFAULT_COMPLETED_OPERATION_RECORDS: usize = 512;

/// Existing DynamoDB coordinator table state returned by a control-plane client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamoDbCoordinatorTable {
    pub table_name: String,
    pub regions: Vec<String>,
    pub witness_regions: Vec<String>,
    pub billing_mode: String,
    pub consistency_mode: String,
    pub same_account: bool,
    pub tags: BTreeMap<String, String>,
}

/// Create request for a DynamoDB MRSC coordinator table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamoDbCreateCoordinatorTable {
    pub table_name: String,
    pub regions: Vec<String>,
    pub witness_regions: Vec<String>,
    pub billing_mode: String,
    pub consistency_mode: String,
    pub tags: BTreeMap<String, String>,
}

/// Minimal DynamoDB control-plane client needed by Crab-owned coordinator setup.
pub trait DynamoDbCoordinatorControlPlaneClient {
    fn describe_table(&self, table_name: &str) -> Result<Option<DynamoDbCoordinatorTable>>;

    fn create_global_table(&self, request: DynamoDbCreateCoordinatorTable) -> Result<()>;

    fn tag_table(&self, table_name: &str, tags: &BTreeMap<String, String>) -> Result<()>;

    fn delete_table(&self, table_name: &str) -> Result<()>;
}

impl<T> DynamoDbCoordinatorControlPlaneClient for &T
where
    T: DynamoDbCoordinatorControlPlaneClient + ?Sized,
{
    fn describe_table(&self, table_name: &str) -> Result<Option<DynamoDbCoordinatorTable>> {
        (*self).describe_table(table_name)
    }

    fn create_global_table(&self, request: DynamoDbCreateCoordinatorTable) -> Result<()> {
        (*self).create_global_table(request)
    }

    fn tag_table(&self, table_name: &str, tags: &BTreeMap<String, String>) -> Result<()> {
        (*self).tag_table(table_name, tags)
    }

    fn delete_table(&self, table_name: &str) -> Result<()> {
        (*self).delete_table(table_name)
    }
}

/// One DynamoDB repo authority item read from the coordinator table.
pub type DynamoDbCoordinatorStateRecord = CoordinatorStateRecord;

/// Serialized active-active repository authority state stored in DynamoDB.
pub type DynamoDbRepoState = CoordinatorRepoState;

/// Serialized push transaction state stored inside the single repo authority item.
pub type DynamoDbTransactionRecord = CoordinatorTransactionRecord;

/// DynamoDB data-plane client for one serialized repo authority item.
#[allow(
    clippy::double_must_use,
    reason = "async-trait 0.1.89 injects must_use on boxed futures; MSRV Clippy does not report it"
)]
#[async_trait]
pub trait DynamoDbWriteCoordinatorClient {
    async fn read_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
    ) -> Result<Option<DynamoDbCoordinatorStateRecord>>;

    async fn compare_and_swap_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
        expected_version: Option<u64>,
        next_state: &DynamoDbRepoState,
    ) -> Result<bool>;
}

#[async_trait]
impl<T> DynamoDbWriteCoordinatorClient for &T
where
    T: DynamoDbWriteCoordinatorClient + Sync + ?Sized,
{
    async fn read_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
    ) -> Result<Option<DynamoDbCoordinatorStateRecord>> {
        (*self).read_repo_state(table_name, repo_key).await
    }

    async fn compare_and_swap_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
        expected_version: Option<u64>,
        next_state: &DynamoDbRepoState,
    ) -> Result<bool> {
        (*self)
            .compare_and_swap_repo_state(table_name, repo_key, expected_version, next_state)
            .await
    }
}

/// DynamoDB single-item CAS implementation of the active-active write coordinator.
pub struct DynamoDbWriteCoordinator<C> {
    inner: VersionedStateWriteCoordinator<DynamoDbStateStore<C>>,
}

impl<C> DynamoDbWriteCoordinator<C> {
    #[must_use]
    pub fn new(table_name: impl Into<String>, repo_key: impl Into<String>, client: C) -> Self {
        let table_name = table_name.into();
        let repo_key = repo_key.into();
        let state_store = DynamoDbStateStore { client };
        Self {
            inner: VersionedStateWriteCoordinator::new(
                "dynamodb",
                table_name,
                repo_key,
                state_store,
            )
            .with_max_cas_attempts(DEFAULT_CAS_ATTEMPTS)
            .with_max_state_bytes(MAX_REPO_STATE_BYTES)
            .with_max_completed_operations(DEFAULT_COMPLETED_OPERATION_RECORDS),
        }
    }

    #[must_use]
    pub fn with_max_cas_attempts(mut self, max_cas_attempts: usize) -> Self {
        self.inner = self.inner.with_max_cas_attempts(max_cas_attempts);
        self
    }

    #[must_use]
    pub fn with_max_completed_operations(mut self, max_completed_operations: usize) -> Self {
        self.inner = self
            .inner
            .with_max_completed_operations(max_completed_operations);
        self
    }
}

struct DynamoDbStateStore<C> {
    client: C,
}

#[async_trait]
impl<C> WriteCoordinator for DynamoDbWriteCoordinator<C>
where
    C: DynamoDbWriteCoordinatorClient + Send + Sync,
{
    async fn health(&self) -> crate::Result<CoordinatorHealth> {
        self.inner.health().await
    }

    async fn begin(&self, request: CommitRequest) -> crate::Result<PushTransactionState> {
        self.inner.begin(request).await
    }

    async fn mark_objects_uploaded(
        &self,
        operation_id: &str,
    ) -> crate::Result<PushTransactionState> {
        self.inner.mark_objects_uploaded(operation_id).await
    }

    async fn commit(&self, request: CommitRequest) -> crate::Result<CommitOutcome> {
        self.inner.commit(request).await
    }

    async fn mark_materialized(&self, operation_id: &str) -> crate::Result<PushTransactionState> {
        self.inner.mark_materialized(operation_id).await
    }

    async fn mark_region_materialized(
        &self,
        operation_id: &str,
        region: &str,
    ) -> crate::Result<PushTransactionState> {
        self.inner
            .mark_region_materialized(operation_id, region)
            .await
    }

    async fn abort(&self, operation_id: &str) -> crate::Result<PushTransactionState> {
        self.inner.abort(operation_id).await
    }

    async fn ref_value(&self, name: &str) -> crate::Result<Option<String>> {
        self.inner.ref_value(name).await
    }

    async fn gc_safety_snapshot(&self) -> crate::Result<CoordinatorGcSafetySnapshot> {
        self.inner.gc_safety_snapshot().await
    }

    async fn acquire_gc_fence(&self) -> crate::Result<CoordinatorGcSafetySnapshot> {
        self.inner.acquire_gc_fence().await
    }

    async fn release_gc_fence(&self, coordinator_epoch: u64) -> crate::Result<()> {
        self.inner.release_gc_fence(coordinator_epoch).await
    }

    async fn repair_snapshot(&self) -> crate::Result<CoordinatorRepairSnapshot> {
        self.inner.repair_snapshot().await
    }

    async fn fence_writes(&self, reason: Option<String>) -> crate::Result<CoordinatorFenceOutcome> {
        self.inner.fence_writes(reason).await
    }

    async fn resume_writes(&self) -> crate::Result<CoordinatorFenceOutcome> {
        self.inner.resume_writes().await
    }
}

#[async_trait]
impl<C> VersionedCoordinatorStateStore for DynamoDbStateStore<C>
where
    C: DynamoDbWriteCoordinatorClient + Send + Sync,
{
    async fn read_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
    ) -> crate::Result<Option<CoordinatorStateRecord>> {
        self.client
            .read_repo_state(table_name, repo_key)
            .await
            .map_err(coordination_error)
    }

    async fn compare_and_swap_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
        expected_version: Option<u64>,
        next_state: &CoordinatorRepoState,
    ) -> crate::Result<bool> {
        self.client
            .compare_and_swap_repo_state(table_name, repo_key, expected_version, next_state)
            .await
            .map_err(coordination_error)
    }
}

#[cfg(feature = "coordinator-dynamodb")]
#[derive(Debug, Clone)]
pub struct AwsDynamoDbWriteCoordinatorClient {
    client: aws_sdk_dynamodb::Client,
}

#[cfg(feature = "coordinator-dynamodb")]
impl AwsDynamoDbWriteCoordinatorClient {
    #[must_use]
    pub fn new(client: aws_sdk_dynamodb::Client) -> Self {
        Self { client }
    }

    pub async fn for_region(region: &str) -> Self {
        Self {
            client: dynamodb_sdk_client(region).await,
        }
    }
}

#[cfg(feature = "coordinator-dynamodb")]
#[async_trait]
impl DynamoDbWriteCoordinatorClient for AwsDynamoDbWriteCoordinatorClient {
    async fn read_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
    ) -> Result<Option<DynamoDbCoordinatorStateRecord>> {
        use aws_sdk_dynamodb::types::AttributeValue;

        let output = self
            .client
            .get_item()
            .table_name(table_name)
            .key("pk", AttributeValue::S(repo_key.to_owned()))
            .key("sk", AttributeValue::S(STATE_SORT_KEY.to_owned()))
            .consistent_read(true)
            .send()
            .await
            .map_err(|err| dynamodb_sdk_error("read coordinator state", err))?;
        let Some(item) = output.item else {
            return Ok(None);
        };
        let version = item
            .get("version")
            .and_then(|value| value.as_n().ok())
            .ok_or_else(|| dynamodb_state_shape_error(repo_key, "missing version"))?
            .parse::<u64>()
            .map_err(|err| {
                dynamodb_state_shape_error(repo_key, &format!("invalid version: {err}"))
            })?;
        let state_json = item
            .get("state")
            .and_then(|value| value.as_s().ok())
            .ok_or_else(|| dynamodb_state_shape_error(repo_key, "missing state"))?;
        let state = serde_json::from_str::<DynamoDbRepoState>(state_json).map_err(|err| {
            dynamodb_state_shape_error(repo_key, &format!("invalid serialized state: {err}"))
        })?;
        Ok(Some(DynamoDbCoordinatorStateRecord { version, state }))
    }

    async fn compare_and_swap_repo_state(
        &self,
        table_name: &str,
        repo_key: &str,
        expected_version: Option<u64>,
        next_state: &DynamoDbRepoState,
    ) -> Result<bool> {
        use aws_sdk_dynamodb::types::AttributeValue;

        ensure_dynamodb_state_size(next_state)?;
        let next_version = expected_version.unwrap_or_default().saturating_add(1);
        let state_json =
            serde_json::to_string(next_state).map_err(|err| CoordinationError::Configuration {
                key: "replication.coordinator.dynamodb".into(),
                origin: format!("failed to serialize DynamoDB coordinator state: {err}"),
            })?;
        let mut put = self
            .client
            .put_item()
            .table_name(table_name)
            .item("pk", AttributeValue::S(repo_key.to_owned()))
            .item("sk", AttributeValue::S(STATE_SORT_KEY.to_owned()))
            .item("version", AttributeValue::N(next_version.to_string()))
            .item("state", AttributeValue::S(state_json));

        put = if let Some(version) = expected_version {
            put.condition_expression("#version = :expected_version")
                .expression_attribute_names("#version", "version")
                .expression_attribute_values(
                    ":expected_version",
                    AttributeValue::N(version.to_string()),
                )
        } else {
            put.condition_expression("attribute_not_exists(#pk)")
                .expression_attribute_names("#pk", "pk")
        };

        match put.send().await {
            Ok(_) => Ok(true),
            Err(err) => {
                if matches!(
                    err.as_service_error(),
                    Some(err) if err.is_conditional_check_failed_exception()
                ) {
                    return Ok(false);
                }
                Err(dynamodb_sdk_error("write coordinator state", err))
            }
        }
    }
}

#[cfg(feature = "coordinator-dynamodb")]
fn ensure_dynamodb_state_size(state: &DynamoDbRepoState) -> Result<()> {
    let state_bytes = dynamodb_state_size_bytes(state)?;
    if state_bytes <= MAX_REPO_STATE_BYTES {
        return Ok(());
    }
    Err(CoordinationError::Configuration {
        key: "replication.coordinator.dynamodb.state_size".into(),
        origin: format!(
            "DynamoDB coordinator repo state is {} bytes; Crab's single-item CAS limit is {} bytes",
            state_bytes, MAX_REPO_STATE_BYTES
        ),
    })
}

#[cfg(feature = "coordinator-dynamodb")]
fn dynamodb_state_size_bytes(state: &DynamoDbRepoState) -> Result<usize> {
    serde_json::to_vec(state)
        .map(|bytes| bytes.len())
        .map_err(|err| CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb".into(),
            origin: format!("failed to serialize DynamoDB coordinator state: {err}"),
        })
}

#[cfg(feature = "coordinator-dynamodb")]
fn dynamodb_state_shape_error(repo_key: &str, reason: &str) -> CoordinationError {
    CoordinationError::Configuration {
        key: "replication.coordinator.dynamodb".into(),
        origin: format!("DynamoDB coordinator state for {repo_key} is invalid: {reason}"),
    }
}

/// DynamoDB implementation of the managed coordinator control-plane contract.
pub struct DynamoDbCoordinatorBackend<C> {
    client: C,
}

impl<C> DynamoDbCoordinatorBackend<C> {
    #[must_use]
    pub fn new(client: C) -> Self {
        Self { client }
    }
}

/// DynamoDB SDK-backed coordinator control-plane backend.
#[cfg(feature = "coordinator-dynamodb")]
#[derive(Debug, Clone, Copy, Default)]
pub struct AwsDynamoDbCoordinatorBackend;

#[cfg(feature = "coordinator-dynamodb")]
#[async_trait]
impl CoordinatorControlPlaneBackend for AwsDynamoDbCoordinatorBackend {
    fn provider(&self) -> ManagedCoordinatorProvider {
        ManagedCoordinatorProvider::DynamoDb
    }

    async fn apply(&self, plan: &CoordinatorControlPlanePlan) -> Result<CoordinatorApplyStatus> {
        ensure_dynamodb_plan(plan)?;
        let client = dynamodb_sdk_client(&plan.region).await;
        let mut actions = Vec::new();
        if describe_sdk_table(&client, plan).await?.is_none() {
            create_sdk_table(&client, plan).await?;
            actions.push("create-global-table".to_owned());
            tag_sdk_table(&client, plan).await?;
            actions.push("put-table-tags".to_owned());
        }

        Ok(CoordinatorApplyStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            applied: !actions.is_empty(),
            checked_drift: true,
            actions,
            message: format!("DynamoDB coordinator {} is applied", plan.name),
        })
    }

    async fn status(
        &self,
        plan: &CoordinatorControlPlanePlan,
    ) -> Result<CoordinatorControlPlaneStatus> {
        ensure_dynamodb_plan(plan)?;
        let client = dynamodb_sdk_client(&plan.region).await;
        let table = describe_sdk_table(&client, plan).await?;
        let checks = plan
            .requests
            .iter()
            .map(|request| dynamodb_check(plan, request, table.as_ref()))
            .collect();

        Ok(CoordinatorControlPlaneStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            name: plan.name.clone(),
            url: plan.url.clone(),
            region: plan.region.clone(),
            failover_regions: plan.failover_regions.clone(),
            backend_available: true,
            checked_drift: true,
            checks,
        })
    }

    async fn remove(&self, plan: &CoordinatorControlPlanePlan) -> Result<CoordinatorApplyStatus> {
        ensure_dynamodb_plan(plan)?;
        let client = dynamodb_sdk_client(&plan.region).await;
        let mut actions = Vec::new();
        if describe_sdk_table(&client, plan).await?.is_some() {
            client
                .delete_table()
                .table_name(&plan.name)
                .send()
                .await
                .map_err(|err| dynamodb_sdk_error("delete coordinator table", err))?;
            actions.push("remove:create-global-table".to_owned());
        }

        Ok(CoordinatorApplyStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            applied: !actions.is_empty(),
            checked_drift: true,
            actions,
            message: format!("DynamoDB coordinator {} is removed", plan.name),
        })
    }
}

#[cfg(feature = "coordinator-dynamodb")]
async fn dynamodb_sdk_client(region: &str) -> aws_sdk_dynamodb::Client {
    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new(region.to_owned()))
        .load()
        .await;
    aws_sdk_dynamodb::Client::new(&config)
}

#[cfg(feature = "coordinator-dynamodb")]
async fn describe_sdk_table(
    client: &aws_sdk_dynamodb::Client,
    plan: &CoordinatorControlPlanePlan,
) -> Result<Option<DynamoDbCoordinatorTable>> {
    let response = client.describe_table().table_name(&plan.name).send().await;
    let output = match response {
        Ok(output) => output,
        Err(err) => {
            if matches!(
                err.as_service_error(),
                Some(err) if err.is_resource_not_found_exception()
            ) {
                return Ok(None);
            }
            return Err(dynamodb_sdk_error("describe coordinator table", err));
        }
    };
    let Some(description) = output.table() else {
        return Ok(None);
    };
    let tags = match description.table_arn() {
        Some(arn) => list_sdk_tags(client, arn).await?,
        None => BTreeMap::new(),
    };
    Ok(Some(table_from_sdk_description(plan, description, tags)))
}

#[cfg(feature = "coordinator-dynamodb")]
async fn create_sdk_table(
    client: &aws_sdk_dynamodb::Client,
    plan: &CoordinatorControlPlanePlan,
) -> Result<()> {
    use aws_sdk_dynamodb::client::Waiters;
    use aws_sdk_dynamodb::types::{
        AttributeDefinition, BillingMode, CreateGlobalTableWitnessGroupMemberAction,
        CreateReplicationGroupMemberAction, GlobalTableWitnessGroupUpdate, KeySchemaElement,
        KeyType, MultiRegionConsistency, ReplicationGroupUpdate, ScalarAttributeType,
    };
    let topology = dynamodb_mrsc_topology(plan)?;

    let partition = AttributeDefinition::builder()
        .attribute_name("pk")
        .attribute_type(ScalarAttributeType::S)
        .build()
        .map_err(dynamodb_build_error)?;
    let sort = AttributeDefinition::builder()
        .attribute_name("sk")
        .attribute_type(ScalarAttributeType::S)
        .build()
        .map_err(dynamodb_build_error)?;
    let partition_key = KeySchemaElement::builder()
        .attribute_name("pk")
        .key_type(KeyType::Hash)
        .build()
        .map_err(dynamodb_build_error)?;
    let sort_key = KeySchemaElement::builder()
        .attribute_name("sk")
        .key_type(KeyType::Range)
        .build()
        .map_err(dynamodb_build_error)?;

    let mut create = client
        .create_table()
        .table_name(&plan.name)
        .attribute_definitions(partition)
        .attribute_definitions(sort)
        .key_schema(partition_key)
        .key_schema(sort_key)
        .billing_mode(BillingMode::PayPerRequest);
    for tag in sdk_tags(plan)? {
        create = create.tags(tag);
    }
    create
        .send()
        .await
        .map_err(|err| dynamodb_sdk_error("create coordinator table", err))?;

    client
        .wait_until_table_exists()
        .table_name(&plan.name)
        .wait(std::time::Duration::from_secs(600))
        .await
        .map_err(|err| CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb".into(),
            origin: format!(
                "timed out waiting for coordinator table {}: {err}",
                plan.name
            ),
        })?;

    let mut update = client
        .update_table()
        .table_name(&plan.name)
        .multi_region_consistency(MultiRegionConsistency::Strong);
    let mut has_replica_updates = false;
    for region in topology
        .table_regions
        .iter()
        .filter(|region| *region != &plan.region)
    {
        let create = CreateReplicationGroupMemberAction::builder()
            .region_name(region)
            .build()
            .map_err(dynamodb_build_error)?;
        update = update.replica_updates(ReplicationGroupUpdate::builder().create(create).build());
        has_replica_updates = true;
    }
    for region in &topology.witness_regions {
        let create = CreateGlobalTableWitnessGroupMemberAction::builder()
            .region_name(region)
            .build()
            .map_err(dynamodb_build_error)?;
        update = update.global_table_witness_updates(
            GlobalTableWitnessGroupUpdate::builder()
                .create(create)
                .build(),
        );
        has_replica_updates = true;
    }
    if has_replica_updates {
        update
            .send()
            .await
            .map_err(|err| dynamodb_sdk_error("create coordinator replicas", err))?;
    }
    Ok(())
}

#[cfg(feature = "coordinator-dynamodb")]
async fn tag_sdk_table(
    client: &aws_sdk_dynamodb::Client,
    plan: &CoordinatorControlPlanePlan,
) -> Result<()> {
    let Some(table) = client
        .describe_table()
        .table_name(&plan.name)
        .send()
        .await
        .map_err(|err| dynamodb_sdk_error("describe coordinator table for tagging", err))?
        .table()
        .cloned()
    else {
        return Err(CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb".into(),
            origin: format!(
                "DynamoDB coordinator table {} was not returned after create",
                plan.name
            ),
        });
    };
    let arn = table
        .table_arn()
        .ok_or_else(|| CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb".into(),
            origin: format!(
                "DynamoDB coordinator table {} has no ARN for tagging",
                plan.name
            ),
        })?;
    let mut tag = client.tag_resource().resource_arn(arn);
    for sdk_tag in sdk_tags(plan)? {
        tag = tag.tags(sdk_tag);
    }
    tag.send()
        .await
        .map_err(|err| dynamodb_sdk_error("tag coordinator table", err))?;
    Ok(())
}

#[cfg(feature = "coordinator-dynamodb")]
async fn list_sdk_tags(
    client: &aws_sdk_dynamodb::Client,
    arn: &str,
) -> Result<BTreeMap<String, String>> {
    let mut tags = BTreeMap::new();
    let mut next_token = None;
    loop {
        let mut request = client.list_tags_of_resource().resource_arn(arn);
        if let Some(token) = next_token.take() {
            request = request.next_token(token);
        }
        let output = request
            .send()
            .await
            .map_err(|err| dynamodb_sdk_error("list coordinator table tags", err))?;
        for tag in output.tags() {
            tags.insert(tag.key().to_owned(), tag.value().to_owned());
        }
        next_token = output.next_token().map(str::to_owned);
        if next_token.is_none() {
            return Ok(tags);
        }
    }
}

#[cfg(feature = "coordinator-dynamodb")]
fn table_from_sdk_description(
    plan: &CoordinatorControlPlanePlan,
    description: &aws_sdk_dynamodb::types::TableDescription,
    tags: BTreeMap<String, String>,
) -> DynamoDbCoordinatorTable {
    let mut regions = BTreeSet::from([plan.region.clone()]);
    let mut witness_regions = BTreeSet::new();
    let mut replica_accounts = Vec::new();
    for replica in description.replicas() {
        if let Some(region) = replica.region_name() {
            regions.insert(region.to_owned());
        }
        if let Some(account) = replica.replica_arn().and_then(arn_account_id) {
            replica_accounts.push(account);
        }
    }
    for witness in description.global_table_witnesses() {
        if let Some(region) = witness.region_name() {
            witness_regions.insert(region.to_owned());
        }
    }
    let table_account = description.table_arn().and_then(arn_account_id);
    let same_account = table_account.is_some_and(|account| {
        replica_accounts
            .iter()
            .all(|replica_account| *replica_account == account)
    });
    let billing_mode = description
        .billing_mode_summary()
        .and_then(|summary| summary.billing_mode())
        .map_or("UNKNOWN", |mode| mode.as_str())
        .to_owned();
    let consistency_mode = description
        .multi_region_consistency()
        .map_or("UNKNOWN", |mode| match mode.as_str() {
            "STRONG" => "MRSC",
            "EVENTUAL" => "MREC",
            other => other,
        })
        .to_owned();

    DynamoDbCoordinatorTable {
        table_name: description
            .table_name()
            .unwrap_or(plan.name.as_str())
            .to_owned(),
        regions: regions.into_iter().collect(),
        witness_regions: witness_regions.into_iter().collect(),
        billing_mode,
        consistency_mode,
        same_account,
        tags,
    }
}

#[cfg(feature = "coordinator-dynamodb")]
fn sdk_tags(plan: &CoordinatorControlPlanePlan) -> Result<Vec<aws_sdk_dynamodb::types::Tag>> {
    expected_ownership_tags(plan)
        .into_iter()
        .map(|(key, value)| {
            aws_sdk_dynamodb::types::Tag::builder()
                .key(key)
                .value(value)
                .build()
                .map_err(dynamodb_build_error)
        })
        .collect()
}

#[cfg(feature = "coordinator-dynamodb")]
fn arn_account_id(arn: &str) -> Option<&str> {
    arn.split(':').nth(4).filter(|account| !account.is_empty())
}

#[cfg(feature = "coordinator-dynamodb")]
fn dynamodb_build_error(err: aws_sdk_dynamodb::error::BuildError) -> CoordinationError {
    CoordinationError::Configuration {
        key: "replication.coordinator.dynamodb".into(),
        origin: format!("failed to build DynamoDB coordinator request: {err}"),
    }
}

#[cfg(feature = "coordinator-dynamodb")]
fn dynamodb_sdk_error(
    action: &str,
    err: impl std::error::Error + Send + Sync + 'static,
) -> CoordinationError {
    CoordinationError::Configuration {
        key: "replication.coordinator.dynamodb".into(),
        origin: format!("DynamoDB {action} failed: {err}"),
    }
}

#[async_trait]
impl<C> CoordinatorControlPlaneBackend for DynamoDbCoordinatorBackend<C>
where
    C: DynamoDbCoordinatorControlPlaneClient + Send + Sync,
{
    fn provider(&self) -> ManagedCoordinatorProvider {
        ManagedCoordinatorProvider::DynamoDb
    }

    async fn apply(&self, plan: &CoordinatorControlPlanePlan) -> Result<CoordinatorApplyStatus> {
        ensure_dynamodb_plan(plan)?;
        let mut actions = Vec::new();
        if self.client.describe_table(&plan.name)?.is_none() {
            self.client
                .create_global_table(create_table_request(plan)?)?;
            self.client
                .tag_table(&plan.name, &expected_ownership_tags(plan))?;
            actions.push("create-global-table".to_owned());
            actions.push("put-table-tags".to_owned());
        }

        Ok(CoordinatorApplyStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            applied: !actions.is_empty(),
            checked_drift: true,
            actions,
            message: format!("DynamoDB coordinator {} is applied", plan.name),
        })
    }

    async fn status(
        &self,
        plan: &CoordinatorControlPlanePlan,
    ) -> Result<CoordinatorControlPlaneStatus> {
        ensure_dynamodb_plan(plan)?;
        let table = self.client.describe_table(&plan.name)?;
        let checks = plan
            .requests
            .iter()
            .map(|request| dynamodb_check(plan, request, table.as_ref()))
            .collect();

        Ok(CoordinatorControlPlaneStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            name: plan.name.clone(),
            url: plan.url.clone(),
            region: plan.region.clone(),
            failover_regions: plan.failover_regions.clone(),
            backend_available: true,
            checked_drift: true,
            checks,
        })
    }

    async fn remove(&self, plan: &CoordinatorControlPlanePlan) -> Result<CoordinatorApplyStatus> {
        ensure_dynamodb_plan(plan)?;
        let mut actions = Vec::new();
        if self.client.describe_table(&plan.name)?.is_some() {
            self.client.delete_table(&plan.name)?;
            actions.push("remove:create-global-table".to_owned());
        }

        Ok(CoordinatorApplyStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            applied: !actions.is_empty(),
            checked_drift: true,
            actions,
            message: format!("DynamoDB coordinator {} is removed", plan.name),
        })
    }
}

fn ensure_dynamodb_plan(plan: &CoordinatorControlPlanePlan) -> Result<()> {
    if plan.provider == ManagedCoordinatorProvider::DynamoDb {
        return Ok(());
    }
    Err(CoordinationError::Configuration {
        key: "replication.coordinator".into(),
        origin: format!(
            "DynamoDB coordinator backend cannot manage {} coordinator plan",
            plan.provider.as_str()
        ),
    })
}

fn dynamodb_check(
    plan: &CoordinatorControlPlanePlan,
    request: &CoordinatorControlPlaneRequest,
    table: Option<&DynamoDbCoordinatorTable>,
) -> crate::write_coordinator::CoordinatorControlPlaneCheck {
    let action = request
        .action
        .strip_prefix("remove:")
        .unwrap_or(request.action.as_str());
    let (state, message) = match action {
        "create-global-table" => table_existence_state(plan, table),
        "validate-linearizable-contract" => linearizable_contract_state(plan, table),
        "put-table-tags" => ownership_state(plan, table),
        _ => (
            CoordinatorCheckState::Unsupported,
            format!(
                "DynamoDB coordinator action {} is unsupported",
                request.action
            ),
        ),
    };
    coordinator_control_plane_check(
        request,
        state,
        message,
        "repair coordinator resources through crab replica coordinator add --apply",
    )
}

fn table_existence_state(
    plan: &CoordinatorControlPlanePlan,
    table: Option<&DynamoDbCoordinatorTable>,
) -> (CoordinatorCheckState, String) {
    let topology = match dynamodb_mrsc_topology(plan) {
        Ok(topology) => topology,
        Err(err) => {
            return (
                CoordinatorCheckState::Drifted,
                format!(
                    "DynamoDB coordinator {} has invalid MRSC topology: {err}",
                    plan.name
                ),
            );
        }
    };
    let Some(table) = table else {
        return (
            CoordinatorCheckState::Missing,
            format!("DynamoDB MRSC global table {} is missing", plan.name),
        );
    };

    if table.table_name != plan.name {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB table {} does not match planned coordinator {}",
                table.table_name, plan.name
            ),
        );
    }
    if topology.table_regions != table.regions.iter().cloned().collect::<BTreeSet<_>>() {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} table replicas do not match planned MRSC topology",
                plan.name
            ),
        );
    }
    if topology.witness_regions
        != table
            .witness_regions
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
    {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} witnesses do not match planned MRSC topology",
                plan.name
            ),
        );
    }
    if table.billing_mode != "PAY_PER_REQUEST" {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} billing mode must be PAY_PER_REQUEST",
                plan.name
            ),
        );
    }
    (
        CoordinatorCheckState::Verified,
        format!("DynamoDB coordinator {} table matches the plan", plan.name),
    )
}

fn linearizable_contract_state(
    plan: &CoordinatorControlPlanePlan,
    table: Option<&DynamoDbCoordinatorTable>,
) -> (CoordinatorCheckState, String) {
    if let Err(err) = dynamodb_mrsc_topology(plan) {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} has invalid MRSC topology: {err}",
                plan.name
            ),
        );
    }
    let Some(table) = table else {
        return (
            CoordinatorCheckState::Verified,
            format!(
                "DynamoDB coordinator {} planned table satisfies the MRSC conditional-write contract",
                plan.name
            ),
        );
    };
    if table.consistency_mode != "MRSC" {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} must use multi-Region strong consistency",
                plan.name
            ),
        );
    }
    if !table.same_account {
        return (
            CoordinatorCheckState::Drifted,
            format!(
                "DynamoDB coordinator {} must be a same-account MRSC global table",
                plan.name
            ),
        );
    }
    (
        CoordinatorCheckState::Verified,
        format!(
            "DynamoDB coordinator {} satisfies the MRSC conditional-write contract",
            plan.name
        ),
    )
}

fn ownership_state(
    plan: &CoordinatorControlPlanePlan,
    table: Option<&DynamoDbCoordinatorTable>,
) -> (CoordinatorCheckState, String) {
    let Some(table) = table else {
        return (
            CoordinatorCheckState::Missing,
            format!(
                "DynamoDB coordinator {} ownership tags are missing",
                plan.name
            ),
        );
    };
    let expected = expected_ownership_tags(plan);
    if expected
        .iter()
        .all(|(key, value)| table.tags.get(key) == Some(value))
    {
        return (
            CoordinatorCheckState::Verified,
            format!(
                "DynamoDB coordinator {} ownership tags are verified",
                plan.name
            ),
        );
    }
    (
        CoordinatorCheckState::Drifted,
        format!(
            "DynamoDB coordinator {} is not tagged as a Crab-managed coordinator",
            plan.name
        ),
    )
}

fn create_table_request(
    plan: &CoordinatorControlPlanePlan,
) -> Result<DynamoDbCreateCoordinatorTable> {
    let topology = dynamodb_mrsc_topology(plan)?;
    Ok(DynamoDbCreateCoordinatorTable {
        table_name: plan.name.clone(),
        regions: topology.table_regions.into_iter().collect(),
        witness_regions: topology.witness_regions.into_iter().collect(),
        billing_mode: "PAY_PER_REQUEST".to_owned(),
        consistency_mode: "MRSC".to_owned(),
        tags: expected_ownership_tags(plan),
    })
}

fn planned_regions(plan: &CoordinatorControlPlanePlan) -> BTreeSet<String> {
    std::iter::once(plan.region.clone())
        .chain(plan.failover_regions.iter().cloned())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DynamoDbMrscTopology {
    table_regions: BTreeSet<String>,
    witness_regions: BTreeSet<String>,
}

fn dynamodb_mrsc_topology(plan: &CoordinatorControlPlanePlan) -> Result<DynamoDbMrscTopology> {
    let table_regions = planned_regions(plan);
    if table_regions.len() != plan.failover_regions.len().saturating_add(1) {
        return Err(CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb.failover_regions".into(),
            origin: "DynamoDB MRSC coordinator regions must be distinct".into(),
        });
    }
    if !(1..=2).contains(&plan.failover_regions.len()) {
        return Err(CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb.failover_regions".into(),
            origin: "DynamoDB MRSC requires one failover region plus a witness or two full failover replicas".into(),
        });
    }

    let supported_set = dynamodb_mrsc_region_set(&table_regions)?;
    let mut witness_regions = BTreeSet::new();
    if table_regions.len() == 2 {
        let Some(witness) = supported_set
            .iter()
            .find(|region| !table_regions.contains(**region))
        else {
            return Err(CoordinationError::Configuration {
                key: "replication.coordinator.dynamodb.failover_regions".into(),
                origin: "DynamoDB MRSC witness region could not be derived from the configured region set".into(),
            });
        };
        witness_regions.insert((*witness).to_owned());
    }

    Ok(DynamoDbMrscTopology {
        table_regions,
        witness_regions,
    })
}

fn dynamodb_mrsc_region_set(regions: &BTreeSet<String>) -> Result<&'static [&'static str]> {
    const REGION_SETS: &[&[&str]] = &[
        &["us-east-1", "us-east-2", "us-west-2"],
        &["eu-west-1", "eu-west-2", "eu-west-3", "eu-central-1"],
        &["ap-northeast-1", "ap-northeast-2", "ap-northeast-3"],
    ];

    REGION_SETS
        .iter()
        .copied()
        .find(|region_set| {
            regions
                .iter()
                .all(|region| region_set.contains(&region.as_str()))
        })
        .ok_or_else(|| CoordinationError::Configuration {
            key: "replication.coordinator.dynamodb.failover_regions".into(),
            origin: "DynamoDB MRSC regions must come from one supported AWS MRSC region set".into(),
        })
}

fn expected_ownership_tags(plan: &CoordinatorControlPlanePlan) -> BTreeMap<String, String> {
    BTreeMap::from([
        (OWNERSHIP_MANAGED.to_owned(), "true".to_owned()),
        (
            OWNERSHIP_RESOURCE.to_owned(),
            "write-coordinator".to_owned(),
        ),
        (OWNERSHIP_COORDINATOR.to_owned(), plan.name.clone()),
    ])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "dynamodb_coordinator_tests.rs"]
mod tests;
