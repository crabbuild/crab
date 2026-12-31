use super::*;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::{
    GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

use crate::metadata::manifest::{Manifest, create_manifest};
use crab_coordination::write_coordinator::{
    CoordinatorCheckState, CoordinatorControlPlaneCheck, CoordinatorControlPlaneStatus,
    ManagedCoordinatorProvider,
};

#[tokio::test]
async fn active_active_gc_retains_pending_capsule_and_deletes_unowned_old_object() {
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use std::time::Duration;

    let storage = Arc::new(crate::cmd::gc::captured_index_tests::AgedObjects::new(
        Arc::new(InMemory::new()),
        SystemTime::now() - Duration::from_secs(24 * 3600),
    ));
    let store = Store::new(storage.clone());
    let router = StoreLayout::new(store.clone(), "repo".to_owned());
    let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), "repo".to_owned());
    let base =
        crab_write::capsule_protocol::initialize(&layout, &"1".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    let prepared = crab_write::capsule_protocol::prepare_coordinated_publication(
        &layout,
        base,
        &transaction,
        capsule,
    )
    .await
    .unwrap();
    let protected_path = layout.capsule_path(&prepared.descriptor().run_hash);
    let (expected_bytes, _) = store.get_with_etag(&protected_path).await.unwrap();
    let orphan_path = layout.capsule_path(&"f".repeat(64));
    store
        .put(&orphan_path, Bytes::from_static(b"unowned"))
        .await
        .unwrap();
    storage.age(&[protected_path.clone(), orphan_path.clone()]);
    let plan = plan_active_active_capsule_push(
        &active_active_replication_for_push(),
        Some("east"),
        prepared.descriptor().clone(),
        vec![active_active_ref_update(
            "refs/heads/main",
            None,
            Some(&"2".repeat(40)),
        )],
        vec![protected_path.to_string()],
    )
    .unwrap();
    let coordinator = Arc::new(crab_coordination::InMemoryWriteCoordinator::new());
    coordinator.begin(plan.request.clone()).await.unwrap();
    coordinator
        .mark_objects_uploaded(&plan.request.operation_id)
        .await
        .unwrap();
    let fence = ActiveActiveGcFence::acquire_with_coordinator(coordinator.clone())
        .await
        .unwrap();
    let outcome = crate::cmd::gc::run_repo_remote_gc(
        &crate::cmd::gc::GcArgs::default(),
        &store,
        &router,
        fence.protected_keys(),
        &CancellationToken::new(),
        Duration::from_secs(3600),
        None,
    )
    .await
    .unwrap();
    fence.release().await.unwrap();

    assert_eq!(outcome.packs_deleted, 1);
    assert!(matches!(store.head(&orphan_path).await,
        Err(CrabError::NotFound { path }) if path == orphan_path.as_ref()));
    assert_eq!(
        store.get_with_etag(&protected_path).await.unwrap().0,
        expected_bytes
    );
    assert!(coordinator.health().await.unwrap().healthy);
}

#[tokio::test]
async fn active_active_gc_cleanup_does_not_resume_a_later_operator_fence() {
    let coordinator = Arc::new(crab_coordination::InMemoryWriteCoordinator::new());
    let fence = ActiveActiveGcFence::acquire_with_coordinator(coordinator.clone())
        .await
        .unwrap();
    coordinator
        .fence_writes(Some("operator maintenance".to_owned()))
        .await
        .unwrap();
    let operator = coordinator.health().await.unwrap();
    assert!(fence.release().await.is_err());
    assert_eq!(coordinator.health().await.unwrap(), operator);
    assert!(!operator.healthy);
}

struct TestControlPlaneBackend {
    provider: ReplicationProviderKind,
    state: ControlPlaneCheckState,
    backend_available: bool,
    checked_drift: bool,
    replica_name: Option<String>,
    validation_state: Option<ControlPlaneCheckState>,
}

impl TestControlPlaneBackend {
    fn verified(provider: ReplicationProviderKind) -> Self {
        Self {
            provider,
            state: ControlPlaneCheckState::Verified,
            backend_available: true,
            checked_drift: true,
            replica_name: None,
            validation_state: None,
        }
    }

    fn drifted(provider: ReplicationProviderKind) -> Self {
        Self {
            provider,
            state: ControlPlaneCheckState::Drifted,
            backend_available: true,
            checked_drift: true,
            replica_name: None,
            validation_state: None,
        }
    }

    fn missing(provider: ReplicationProviderKind) -> Self {
        Self {
            provider,
            state: ControlPlaneCheckState::Missing,
            backend_available: true,
            checked_drift: true,
            replica_name: None,
            validation_state: None,
        }
    }

    fn unchecked(provider: ReplicationProviderKind) -> Self {
        Self {
            provider,
            state: ControlPlaneCheckState::Unknown,
            backend_available: true,
            checked_drift: false,
            replica_name: None,
            validation_state: None,
        }
    }

    fn for_replica(mut self, replica_name: &str) -> Self {
        self.replica_name = Some(replica_name.to_owned());
        self
    }

    fn with_validation_state(mut self, state: ControlPlaneCheckState) -> Self {
        self.validation_state = Some(state);
        self
    }
}

#[async_trait]
impl ReplicationControlPlaneBackend for TestControlPlaneBackend {
    fn provider(&self) -> ReplicationProviderKind {
        self.provider
    }

    async fn apply(&self, plan: &ReplicationControlPlanePlan) -> Result<ControlPlaneApplyStatus> {
        Ok(ControlPlaneApplyStatus {
            provider: plan.setup.provider,
            applied: true,
            checked_drift: true,
            actions: plan
                .requests
                .iter()
                .map(|request| request.action.clone())
                .collect(),
            message: "applied through test backend".to_owned(),
        })
    }

    async fn status(&self, plan: &ReplicationControlPlanePlan) -> Result<ControlPlaneStatus> {
        Ok(ControlPlaneStatus {
            provider: plan.setup.provider,
            replica_name: self
                .replica_name
                .clone()
                .unwrap_or_else(|| plan.ownership.replica_name.clone()),
            primary: plan.ownership.primary.clone(),
            replica: plan.ownership.replica.clone(),
            backend_available: self.backend_available,
            checked_drift: self.checked_drift,
            checks: plan
                .requests
                .iter()
                .map(|request| {
                    let state =
                        if base_control_plane_action(&request.action).starts_with("validate-") {
                            self.validation_state.unwrap_or(self.state)
                        } else {
                            self.state
                        };
                    control_plane_check(
                        request,
                        state,
                        format!("{} checked by test backend", request.managed_resource_id),
                        "repair provider replication through crab replica add --apply",
                    )
                })
                .collect(),
        })
    }

    async fn remove(&self, plan: &ReplicationControlPlanePlan) -> Result<ControlPlaneApplyStatus> {
        Ok(ControlPlaneApplyStatus {
            provider: plan.setup.provider,
            applied: true,
            checked_drift: true,
            actions: plan
                .requests
                .iter()
                .map(|request| request.action.clone())
                .collect(),
            message: "removed through test backend".to_owned(),
        })
    }
}

#[derive(Clone, Default)]
struct TestS3ControlPlaneClient {
    state: Arc<TestS3ControlPlaneState>,
}

#[derive(Default)]
struct TestS3ControlPlaneState {
    versioned_buckets: Mutex<HashSet<String>>,
    roles: Mutex<HashMap<String, S3ReplicationRoleState>>,
    rules: Mutex<HashMap<(String, String), S3ReplicationRuleState>>,
    batches: Mutex<HashMap<String, S3BatchReplicationState>>,
    policy_states: Mutex<HashMap<String, ControlPlaneCheckState>>,
    calls: Mutex<Vec<String>>,
}

impl TestS3ControlPlaneClient {
    fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    fn set_policy_state(&self, action: &str, state: ControlPlaneCheckState) {
        self.state
            .policy_states
            .lock()
            .unwrap()
            .insert(action.to_owned(), state);
    }

    fn insert_rule(&self, source_bucket: &str, rule_id: &str, state: S3ReplicationRuleState) {
        self.state
            .rules
            .lock()
            .unwrap()
            .insert((source_bucket.to_owned(), rule_id.to_owned()), state);
    }

    fn insert_batch(&self, job_id: &str, state: S3BatchReplicationState) {
        self.state
            .batches
            .lock()
            .unwrap()
            .insert(job_id.to_owned(), state);
    }
}

#[async_trait]
impl S3ReplicationControlPlaneClient for TestS3ControlPlaneClient {
    async fn bucket_versioning_enabled(&self, bucket: &str) -> Result<bool> {
        Ok(self
            .state
            .versioned_buckets
            .lock()
            .unwrap()
            .contains(bucket))
    }

    async fn enable_bucket_versioning(&self, bucket: &str) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("enable-bucket-versioning:{bucket}"));
        self.state
            .versioned_buckets
            .lock()
            .unwrap()
            .insert(bucket.to_owned());
        Ok(())
    }

    async fn replication_role(
        &self,
        spec: &S3ReplicationRoleSpec,
    ) -> Result<Option<S3ReplicationRoleState>> {
        Ok(self
            .state
            .roles
            .lock()
            .unwrap()
            .get(&spec.role_name)
            .cloned())
    }

    async fn create_replication_role(
        &self,
        spec: &S3ReplicationRoleSpec,
    ) -> Result<S3ReplicationRoleState> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("create-role:{}", spec.role_name));
        let state = S3ReplicationRoleState {
            role_arn: format!("arn:aws:iam::123456789012:role/{}", spec.role_name),
            crab_managed: true,
            trust_policy_matches: true,
            policy_matches: true,
            source_bucket: spec.source_bucket.clone(),
            destination_bucket: spec.destination_bucket.clone(),
        };
        self.state
            .roles
            .lock()
            .unwrap()
            .insert(spec.role_name.clone(), state.clone());
        Ok(state)
    }

    async fn delete_replication_role(&self, spec: &S3ReplicationRoleSpec) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("delete-role:{}", spec.role_name));
        self.state.roles.lock().unwrap().remove(&spec.role_name);
        Ok(())
    }

    async fn replication_rule(
        &self,
        spec: &S3ReplicationRuleSpec,
    ) -> Result<Option<S3ReplicationRuleState>> {
        Ok(self
            .state
            .rules
            .lock()
            .unwrap()
            .get(&(spec.source_bucket.clone(), spec.rule_id.clone()))
            .cloned())
    }

    async fn put_replication_rule(&self, spec: &S3ReplicationRuleSpec) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("put-rule:{}", spec.rule_id));
        self.state.rules.lock().unwrap().insert(
            (spec.source_bucket.clone(), spec.rule_id.clone()),
            S3ReplicationRuleState {
                crab_managed: true,
                enabled: true,
                destination_bucket: spec.destination_bucket.clone(),
                destination_region: spec.destination_region.clone(),
                role_arn: spec.role_arn.clone(),
                rtc_enabled: spec.rtc_enabled,
            },
        );
        Ok(())
    }

    async fn remove_replication_rule(&self, source_bucket: &str, rule_id: &str) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("remove-rule:{rule_id}"));
        self.state
            .rules
            .lock()
            .unwrap()
            .remove(&(source_bucket.to_owned(), rule_id.to_owned()));
        Ok(())
    }

    async fn batch_replication_job(
        &self,
        spec: &S3BatchReplicationSpec,
    ) -> Result<Option<S3BatchReplicationState>> {
        Ok(self
            .state
            .batches
            .lock()
            .unwrap()
            .get(&spec.job_id)
            .cloned())
    }

    async fn create_batch_replication_job(&self, spec: &S3BatchReplicationSpec) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("create-batch:{}", spec.job_id));
        self.state.batches.lock().unwrap().insert(
            spec.job_id.clone(),
            S3BatchReplicationState {
                job_id: spec.job_id.clone(),
                crab_managed: true,
                destination_bucket: spec.destination_bucket.clone(),
                status: "Complete".to_owned(),
                complete: true,
            },
        );
        Ok(())
    }

    async fn validate_policy(
        &self,
        spec: &S3PolicyValidationSpec,
    ) -> Result<ControlPlaneCheckState> {
        Ok(*self
            .state
            .policy_states
            .lock()
            .unwrap()
            .get(&spec.action)
            .unwrap_or(&ControlPlaneCheckState::Verified))
    }
}

#[derive(Clone, Default)]
struct TestGcsControlPlaneClient {
    state: Arc<TestGcsControlPlaneState>,
}

#[derive(Default)]
struct TestGcsControlPlaneState {
    buckets: Mutex<HashMap<String, GcsBucketReplicationState>>,
    backfills: Mutex<HashMap<String, GcsStorageTransferBackfillState>>,
    policy_states: Mutex<HashMap<String, ControlPlaneCheckState>>,
    rpo_metageneration_race: Mutex<HashSet<String>>,
    calls: Mutex<Vec<String>>,
}

impl TestGcsControlPlaneClient {
    fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    fn insert_bucket(&self, bucket: GcsBucketReplicationState) {
        self.state
            .buckets
            .lock()
            .unwrap()
            .insert(bucket.bucket.clone(), bucket);
    }

    fn insert_backfill(&self, job: GcsStorageTransferBackfillState) {
        self.state
            .backfills
            .lock()
            .unwrap()
            .insert(job.job_id.clone(), job);
    }

    fn race_rpo_metageneration_once(&self, bucket: &str) {
        self.state
            .rpo_metageneration_race
            .lock()
            .unwrap()
            .insert(bucket.to_owned());
    }
}

#[async_trait]
impl GcsReplicationControlPlaneClient for TestGcsControlPlaneClient {
    async fn bucket_state(&self, bucket: &str) -> Result<Option<GcsBucketReplicationState>> {
        Ok(self.state.buckets.lock().unwrap().get(bucket).cloned())
    }

    async fn set_bucket_rpo(
        &self,
        bucket: &str,
        rpo: &str,
        if_metageneration_match: i64,
    ) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("set-rpo:{bucket}:{rpo}:{if_metageneration_match}"));
        let mut buckets = self.state.buckets.lock().unwrap();
        let Some(state) = buckets.get_mut(bucket) else {
            return Err(CrabError::Configuration {
                key: "replication.control_plane.gcs.bucket".into(),
                origin: format!("GCS bucket {bucket} does not exist in test backend"),
            });
        };
        if self
            .state
            .rpo_metageneration_race
            .lock()
            .unwrap()
            .remove(bucket)
        {
            state.metageneration = state.metageneration.saturating_add(1);
        }
        if state.metageneration != if_metageneration_match {
            return Err(CrabError::Configuration {
                key: "replication.control_plane.gcs.rpo".into(),
                origin: format!("GCS bucket {bucket} metadata changed before Crab could patch RPO"),
            });
        }
        state.rpo = Some(rpo.to_owned());
        state.metageneration = state.metageneration.saturating_add(1);
        Ok(())
    }

    async fn backfill_job(
        &self,
        spec: &GcsStorageTransferBackfillSpec,
    ) -> Result<Option<GcsStorageTransferBackfillState>> {
        Ok(self
            .state
            .backfills
            .lock()
            .unwrap()
            .get(&spec.job_id)
            .cloned())
    }

    async fn create_backfill_job(&self, spec: &GcsStorageTransferBackfillSpec) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("create-transfer:{}", spec.job_id));
        self.state.backfills.lock().unwrap().insert(
            spec.job_id.clone(),
            GcsStorageTransferBackfillState {
                job_id: spec.job_id.clone(),
                crab_managed: true,
                destination_bucket: spec.destination_bucket.clone(),
                status: "SUCCESS".to_owned(),
                complete: true,
                operation_name: Some(format!("transferOperations/{}", spec.job_id)),
                objects_found: Some(1),
                objects_copied: Some(1),
                objects_skipped: Some(0),
                objects_failed: Some(0),
                bytes_found: Some(1),
                bytes_copied: Some(1),
                bytes_skipped: Some(0),
                bytes_failed: Some(0),
                error_message: None,
            },
        );
        Ok(())
    }

    async fn validate_policy(
        &self,
        spec: &GcsPolicyValidationSpec,
    ) -> Result<ControlPlaneCheckState> {
        Ok(*self
            .state
            .policy_states
            .lock()
            .unwrap()
            .get(&spec.action)
            .unwrap_or(&ControlPlaneCheckState::Verified))
    }
}

#[derive(Clone, Default)]
struct TestAzureControlPlaneClient {
    state: Arc<TestAzureControlPlaneState>,
}

#[derive(Default)]
struct TestAzureControlPlaneState {
    accounts: Mutex<HashMap<String, AzureBlobServiceState>>,
    policies: Mutex<HashMap<String, AzureObjectReplicationPolicyState>>,
    backfills: Mutex<HashMap<String, AzureExistingBlobBackfillState>>,
    policy_states: Mutex<HashMap<String, ControlPlaneCheckState>>,
    calls: Mutex<Vec<String>>,
}

impl TestAzureControlPlaneClient {
    fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    fn insert_account(&self, account: AzureBlobServiceState) {
        self.state
            .accounts
            .lock()
            .unwrap()
            .insert(account.account.clone(), account);
    }

    fn insert_policy(&self, policy: AzureObjectReplicationPolicyState) {
        self.state
            .policies
            .lock()
            .unwrap()
            .insert(policy.policy_id.clone(), policy);
    }

    fn insert_backfill(&self, backfill: AzureExistingBlobBackfillState) {
        self.state
            .backfills
            .lock()
            .unwrap()
            .insert(backfill.job_id.clone(), backfill);
    }
}

#[async_trait]
impl AzureReplicationControlPlaneClient for TestAzureControlPlaneClient {
    async fn blob_service_state(&self, account: &str) -> Result<Option<AzureBlobServiceState>> {
        Ok(self.state.accounts.lock().unwrap().get(account).cloned())
    }

    async fn set_change_feed(&self, account: &str, enabled: bool) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("set-change-feed:{account}:{enabled}"));
        let mut accounts = self.state.accounts.lock().unwrap();
        let Some(state) = accounts.get_mut(account) else {
            return Err(CrabError::Configuration {
                key: "replication.control_plane.azure.account".into(),
                origin: format!("Azure storage account {account} does not exist in test backend"),
            });
        };
        state.change_feed_enabled = enabled;
        Ok(())
    }

    async fn set_blob_versioning(&self, account: &str, enabled: bool) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("set-versioning:{account}:{enabled}"));
        let mut accounts = self.state.accounts.lock().unwrap();
        let Some(state) = accounts.get_mut(account) else {
            return Err(CrabError::Configuration {
                key: "replication.control_plane.azure.account".into(),
                origin: format!("Azure storage account {account} does not exist in test backend"),
            });
        };
        state.versioning_enabled = enabled;
        Ok(())
    }

    async fn object_replication_policy(
        &self,
        spec: &AzureObjectReplicationPolicySpec,
    ) -> Result<Option<AzureObjectReplicationPolicyState>> {
        Ok(self
            .state
            .policies
            .lock()
            .unwrap()
            .get(&spec.policy_id)
            .cloned())
    }

    async fn put_object_replication_policy(
        &self,
        spec: &AzureObjectReplicationPolicySpec,
    ) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("put-policy:{}", spec.policy_id));
        self.state.policies.lock().unwrap().insert(
            spec.policy_id.clone(),
            AzureObjectReplicationPolicyState {
                policy_id: spec.policy_id.clone(),
                crab_managed: true,
                enabled: true,
                source_account: spec.source_account.clone(),
                source_container: spec.source_container.clone(),
                destination_account: spec.destination_account.clone(),
                destination_container: spec.destination_container.clone(),
                destination_region: spec.destination_region.clone(),
                prefix_scope: spec.prefix_scope.clone(),
                priority: spec.priority,
                existing_blob_replication: spec.existing_blob_replication,
            },
        );
        Ok(())
    }

    async fn remove_object_replication_policy(
        &self,
        spec: &AzureObjectReplicationPolicySpec,
    ) -> Result<()> {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("remove-policy:{}", spec.policy_id));
        self.state.policies.lock().unwrap().remove(&spec.policy_id);
        Ok(())
    }

    async fn existing_blob_backfill(
        &self,
        spec: &AzureExistingBlobBackfillSpec,
    ) -> Result<Option<AzureExistingBlobBackfillState>> {
        Ok(self
            .state
            .backfills
            .lock()
            .unwrap()
            .get(&spec.job_id)
            .cloned())
    }

    async fn validate_policy(
        &self,
        spec: &AzurePolicyValidationSpec,
    ) -> Result<ControlPlaneCheckState> {
        Ok(*self
            .state
            .policy_states
            .lock()
            .unwrap()
            .get(&spec.action)
            .unwrap_or(&ControlPlaneCheckState::Verified))
    }
}

fn test_gcs_bucket(bucket: &str, location_type: &str) -> GcsBucketReplicationState {
    GcsBucketReplicationState {
        bucket: bucket.to_owned(),
        metageneration: 1,
        location_type: location_type.to_owned(),
        rpo: None,
        public_access_prevention_enforced: true,
        requester_pays: false,
        has_cmek: false,
        has_retention_policy: false,
        has_delete_lifecycle_rule: false,
    }
}

fn test_azure_account(account: &str) -> AzureBlobServiceState {
    AzureBlobServiceState {
        account: account.to_owned(),
        change_feed_enabled: false,
        versioning_enabled: false,
    }
}

#[test]
fn azure_policy_spec_uses_account_container_and_relative_prefixes() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/src-container/org/repo",
        "azure://replica/dst-container/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        false,
    );

    let spec = azure_object_replication_policy_spec(&plan).unwrap();

    assert_eq!(spec.source_account, "primary");
    assert_eq!(spec.source_container, "src-container");
    assert_eq!(spec.destination_account, "replica");
    assert_eq!(spec.destination_container, "dst-container");
    assert_eq!(spec.prefix_scope, vec!["org/repo/", ".crab/"]);
}

#[test]
fn azure_backfill_spec_uses_source_and_destination_prefixes() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/src-container/org/repo",
        "azure://replica/dst-container/mirror/repo",
        "westus2",
        ReplicationRpo::Standard,
        true,
    );

    let spec = azure_existing_blob_backfill_spec(&plan).unwrap();

    assert_eq!(spec.source_account, "primary");
    assert_eq!(spec.source_container, "src-container");
    assert_eq!(spec.destination_account, "replica");
    assert_eq!(spec.destination_container, "dst-container");
    assert_eq!(spec.prefix_scope, vec!["org/repo/", ".crab/"]);
    assert_eq!(
        spec.destination_prefix_scope,
        vec!["mirror/repo/", ".crab/"]
    );
}

#[tokio::test]
async fn azure_backfill_verifier_requires_destination_object_set() {
    let source = Store::new(Arc::new(InMemory::new()));
    let destination = Store::new(Arc::new(InMemory::new()));
    let spec = AzureExistingBlobBackfillSpec {
        job_id: "crab-replication-west-existing-blob-backfill".to_owned(),
        source_account: "primary".to_owned(),
        source_container: "src-container".to_owned(),
        destination_account: "replica".to_owned(),
        destination_container: "dst-container".to_owned(),
        prefix_scope: vec!["org/repo/".to_owned(), ".crab/".to_owned()],
        destination_prefix_scope: vec!["mirror/repo/".to_owned(), ".crab/".to_owned()],
    };
    source
        .put(
            &ObjectPath::from("org/repo/manifest"),
            Bytes::from_static(b"manifest"),
        )
        .await
        .unwrap();
    source
        .put(
            &ObjectPath::from("org/repo/packs/pack-a.pack"),
            Bytes::from_static(b"pack"),
        )
        .await
        .unwrap();
    source
        .put(
            &ObjectPath::from(".crab/xorbs/aa"),
            Bytes::from_static(b"xorb"),
        )
        .await
        .unwrap();
    destination
        .put(
            &ObjectPath::from("mirror/repo/manifest"),
            Bytes::from_static(b"manifest"),
        )
        .await
        .unwrap();
    destination
        .put(
            &ObjectPath::from(".crab/xorbs/aa"),
            Bytes::from_static(b"xorb"),
        )
        .await
        .unwrap();

    let incomplete = verify_existing_object_backfill(&source, &destination, &spec)
        .await
        .unwrap();

    assert_eq!(incomplete.objects_checked, 3);
    assert_eq!(incomplete.missing_objects, 1);
    assert_eq!(
        incomplete.first_missing.as_deref(),
        Some("mirror/repo/packs/pack-a.pack")
    );

    destination
        .put(
            &ObjectPath::from("mirror/repo/packs/pack-a.pack"),
            Bytes::from_static(b"pack"),
        )
        .await
        .unwrap();
    let complete = verify_existing_object_backfill(&source, &destination, &spec)
        .await
        .unwrap();

    assert_eq!(complete.objects_checked, 3);
    assert_eq!(complete.missing_objects, 0);
    assert!(complete.first_missing.is_none());
}

#[tokio::test]
async fn azure_backfill_verifier_fails_closed_for_root_prefix() {
    let source = Store::new(Arc::new(InMemory::new()));
    let destination = Store::new(Arc::new(InMemory::new()));
    let spec = AzureExistingBlobBackfillSpec {
        job_id: "crab-replication-west-existing-blob-backfill".to_owned(),
        source_account: "primary".to_owned(),
        source_container: "src-container".to_owned(),
        destination_account: "replica".to_owned(),
        destination_container: "dst-container".to_owned(),
        prefix_scope: Vec::new(),
        destination_prefix_scope: Vec::new(),
    };

    let verification = verify_existing_object_backfill(&source, &destination, &spec)
        .await
        .unwrap();

    assert_eq!(verification.objects_checked, 0);
    assert_eq!(verification.missing_objects, 1);
    assert_eq!(
        verification.first_missing.as_deref(),
        Some("root-prefix-inventory-required")
    );
}

#[test]
fn azure_replication_url_requires_account_and_container() {
    let err = azure_storage_target_from_url("azure://primary").unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("account/container"));
}

#[cfg(feature = "replication-azure-control-plane")]
#[test]
fn azure_sdk_policy_model_uses_container_rule_and_prefixes() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/src-container/org/repo",
        "azure://replica/dst-container/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        false,
    );
    let spec = azure_object_replication_policy_spec(&plan).unwrap();
    let model = azure_object_replication_policy_model(&spec);
    let properties = model.properties.unwrap();
    let rule = properties.rules.into_iter().next().unwrap();

    assert_eq!(properties.source_account, "primary");
    assert_eq!(properties.destination_account, "replica");
    assert_eq!(rule.source_container, "src-container");
    assert_eq!(rule.destination_container, "dst-container");
    assert_eq!(
        rule.filters.unwrap().prefix_match,
        vec!["org/repo/".to_owned(), ".crab/".to_owned()]
    );
}

#[cfg(feature = "replication-azure-control-plane")]
#[test]
fn azure_lifecycle_delete_covering_crab_prefix_is_drift() {
    let policy = azure_delete_lifecycle_policy("src-container/org/repo/");
    let prefix_scope = vec!["org/repo/".to_owned(), ".crab/".to_owned()];

    let state = azure_lifecycle_policy_check_state(
        &prefix_scope,
        "src-container",
        Some(&policy),
        &prefix_scope,
        "dst-container",
        None,
    );

    assert_eq!(state, ControlPlaneCheckState::Drifted);
}

#[cfg(feature = "replication-azure-control-plane")]
#[test]
fn azure_lifecycle_delete_outside_crab_prefix_is_verified() {
    let policy = azure_delete_lifecycle_policy("src-container/other/");
    let prefix_scope = vec!["org/repo/".to_owned(), ".crab/".to_owned()];

    let state = azure_lifecycle_policy_check_state(
        &prefix_scope,
        "src-container",
        Some(&policy),
        &prefix_scope,
        "dst-container",
        None,
    );

    assert_eq!(state, ControlPlaneCheckState::Verified);
}

#[cfg(feature = "replication-azure-control-plane")]
fn azure_delete_lifecycle_policy(prefix: &str) -> azure_models::ManagementPolicy {
    let mut base_blob = azure_models::ManagementPolicyBaseBlob::new();
    base_blob.delete = Some(azure_models::DateAfterModification {
        days_after_modification_greater_than: Some(1.0),
        ..Default::default()
    });
    let mut filter = azure_models::ManagementPolicyFilter::new(vec!["blockBlob".to_owned()]);
    filter.prefix_match = vec![prefix.to_owned()];
    let definition = azure_models::ManagementPolicyDefinition {
        actions: azure_models::ManagementPolicyAction {
            base_blob: Some(base_blob),
            ..Default::default()
        },
        filters: Some(filter),
    };
    let rule = azure_models::ManagementPolicyRule::new(
        "delete-crab".to_owned(),
        azure_models::management_policy_rule::Type::Lifecycle,
        definition,
    );
    let mut policy = azure_models::ManagementPolicy::new();
    policy.properties = Some(azure_models::ManagementPolicyProperties::new(
        azure_models::ManagementPolicySchema::new(vec![rule]),
    ));
    policy
}

#[cfg(feature = "replication-gcs-control-plane")]
fn test_gcs_backfill_spec() -> GcsStorageTransferBackfillSpec {
    GcsStorageTransferBackfillSpec {
        job_id: "crab-replication-west-storage-transfer-backfill".to_owned(),
        source_bucket: "primary".to_owned(),
        destination_bucket: "replica".to_owned(),
        prefix_scope: vec!["org/repo/".to_owned(), ".crab/".to_owned()],
    }
}

#[cfg(feature = "replication-gcs-control-plane")]
#[test]
fn gcs_storage_transfer_request_is_non_destructive() {
    let spec = test_gcs_backfill_spec();
    let request = gcs_transfer_create_request(&spec, "project-a").unwrap();

    assert_eq!(
        request["name"],
        "transferJobs/crab-replication-west-storage-transfer-backfill"
    );
    assert_eq!(request["projectId"], "project-a");
    assert_eq!(
        request["transferSpec"]["gcsDataSource"]["bucketName"],
        "primary"
    );
    assert_eq!(
        request["transferSpec"]["gcsDataSink"]["bucketName"],
        "replica"
    );
    assert_eq!(
        request["transferSpec"]["objectConditions"]["includePrefixes"],
        serde_json::json!(["org/repo/", ".crab/"])
    );
    assert_eq!(
        request["transferSpec"]["transferOptions"]["overwriteWhen"],
        "DIFFERENT"
    );
    assert_eq!(
        request["transferSpec"]["transferOptions"]["deleteObjectsUniqueInSink"],
        false
    );
    assert_eq!(
        request["transferSpec"]["transferOptions"]["deleteObjectsFromSourceAfterTransfer"],
        false
    );
}

#[cfg(feature = "replication-gcs-control-plane")]
#[test]
fn gcs_storage_transfer_state_requires_successful_operation() {
    let spec = test_gcs_backfill_spec();
    let job = gcs_transfer_create_request(&spec, "project-a").unwrap();
    let operation = serde_json::json!({
        "name": "transferOperations/123",
        "done": true,
        "metadata": {
            "status": "SUCCESS",
            "transferJobName": "transferJobs/crab-replication-west-storage-transfer-backfill",
            "counters": {
                "objectsFoundFromSource": "10",
                "objectsCopiedToSink": "7",
                "objectsFromSourceSkippedBySync": "3",
                "objectsFromSourceFailed": "0",
                "bytesFoundFromSource": "1000",
                "bytesCopiedToSink": "700",
                "bytesFromSourceSkippedBySync": "300",
                "bytesFromSourceFailed": "0"
            }
        },
        "response": {},
    });

    let state = gcs_transfer_state_from_job(&spec, &job, Some(&operation)).unwrap();

    assert!(gcs_backfill_state_matches(&spec, &state));
    assert_eq!(state.status, "SUCCESS");
    assert_eq!(
        state.operation_name.as_deref(),
        Some("transferOperations/123")
    );
    assert_eq!(state.objects_found, Some(10));
    assert_eq!(state.objects_copied, Some(7));
    assert_eq!(state.objects_skipped, Some(3));
    assert_eq!(gcs_backfill_progress_percent(&state), Some(100));
}

#[cfg(feature = "replication-gcs-control-plane")]
#[test]
fn gcs_storage_transfer_state_surfaces_failed_operation_details() {
    let spec = test_gcs_backfill_spec();
    let job = gcs_transfer_create_request(&spec, "project-a").unwrap();
    let operation = serde_json::json!({
        "name": "transferOperations/failed",
        "done": true,
        "metadata": {
            "counters": {
                "objectsFoundFromSource": 10,
                "objectsCopiedToSink": 4,
                "objectsFromSourceSkippedBySync": 1,
                "objectsFromSourceFailed": 5
            }
        },
        "error": { "message": "permission denied on source object" },
    });

    let state = gcs_transfer_state_from_job(&spec, &job, Some(&operation)).unwrap();

    assert_eq!(state.status, "FAILED");
    assert_eq!(state.objects_failed, Some(5));
    assert_eq!(
        state.error_message.as_deref(),
        Some("permission denied on source object")
    );
    assert_eq!(gcs_backfill_progress_percent(&state), Some(50));
    assert!(
        gcs_backfill_remediation(ControlPlaneCheckState::Missing, Some(&state))
            .contains("service agent")
    );
}

#[cfg(feature = "replication-gcs-control-plane")]
#[test]
fn gcs_storage_transfer_state_rejects_drifted_destination() {
    let spec = test_gcs_backfill_spec();
    let mut job = gcs_transfer_create_request(&spec, "project-a").unwrap();
    job["transferSpec"]["gcsDataSink"]["bucketName"] = serde_json::json!("other-replica");
    let operation = serde_json::json!({
        "name": "transferOperations/123",
        "done": true,
        "metadata": { "status": "SUCCESS" },
        "response": {},
    });

    let state = gcs_transfer_state_from_job(&spec, &job, Some(&operation)).unwrap();

    assert!(!gcs_backfill_state_matches(&spec, &state));
    assert!(state.complete);
}

#[cfg(feature = "replication-gcs-control-plane")]
#[test]
fn gcs_storage_transfer_prefixes_reject_overlapping_scope() {
    let mut spec = test_gcs_backfill_spec();
    spec.prefix_scope = vec!["org/".to_owned(), "org/repo/".to_owned()];

    let err = gcs_transfer_create_request(&spec, "project-a").unwrap_err();

    assert!(err.to_string().contains("is a prefix of another"));
}

#[test]
fn s3_fast_plan_includes_rtc_and_backfill() {
    let plan = setup_plan(
        ReplicationProviderKind::S3,
        "crab://primary/repo",
        "s3://replica/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        true,
    );
    assert!(
        plan.actions
            .iter()
            .any(|a| a.description.contains("Replication Time Control"))
    );
    assert!(
        plan.actions
            .iter()
            .any(|a| a.description.contains("Batch Replication"))
    );
}

#[test]
fn gcs_backfill_plan_includes_storage_transfer_check() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Gcs,
        "gs://primary/org/repo",
        "gs://replica/org/repo",
        "nam4",
        ReplicationRpo::Fast,
        true,
    );
    let status = inspect_control_plane_plan(&plan);

    assert!(
        plan.requests
            .iter()
            .any(|request| request.action == "create-storage-transfer-backfill-job")
    );
    assert!(
        status
            .checks
            .iter()
            .any(|check| check.code == "provider.gcs.backfill.unverified")
    );
}

#[test]
fn azure_backfill_plan_tracks_existing_blobs() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        true,
    );
    let status = inspect_control_plane_plan(&plan);

    assert!(
        plan.requests
            .iter()
            .any(|request| request.action == "track-existing-blob-backfill")
    );
    assert!(
        status
            .checks
            .iter()
            .any(|check| check.code == "provider.azure.backfill.unverified")
    );
}

#[test]
fn provider_policy_validation_checks_are_planned() {
    let cases = [
        (
            ReplicationProviderKind::S3,
            "s3://primary/org/repo",
            "s3://replica/org/repo",
            "us-west-2",
            vec![
                "provider.s3.replication-permissions.unverified",
                "provider.s3.encryption.unverified",
                "provider.s3.lifecycle-retention.unverified",
                "provider.s3.immutability.unverified",
                "provider.s3.public-access.unverified",
                "provider.s3.requester-pays.unverified",
                "provider.s3.cross-account-ownership.unverified",
            ],
        ),
        (
            ReplicationProviderKind::Gcs,
            "gs://primary/org/repo",
            "gs://replica/org/repo",
            "nam4",
            vec![
                "provider.gcs.replication-permissions.unverified",
                "provider.gcs.encryption.unverified",
                "provider.gcs.lifecycle-retention.unverified",
                "provider.gcs.public-access.unverified",
                "provider.gcs.requester-pays.unverified",
            ],
        ),
        (
            ReplicationProviderKind::Azure,
            "azure://primary/org/repo",
            "azure://replica/org/repo",
            "westus2",
            vec![
                "provider.azure.replication-permissions.unverified",
                "provider.azure.encryption.unverified",
                "provider.azure.lifecycle-retention.unverified",
                "provider.azure.immutability.unverified",
                "provider.azure.public-access.unverified",
                "provider.azure.cross-tenant-replication.unverified",
            ],
        ),
    ];

    for (provider, primary, replica, region, expected_codes) in cases {
        let plan = control_plane_plan(
            "west",
            provider,
            primary,
            replica,
            region,
            ReplicationRpo::Standard,
            false,
        );
        let status = inspect_control_plane_plan(&plan);

        for expected_code in expected_codes {
            assert!(
                status
                    .checks
                    .iter()
                    .any(|check| check.code == expected_code),
                "missing {expected_code} in {status:?}"
            );
        }
    }
}

#[test]
fn control_plane_plan_marks_crab_owned_s3_requests() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        true,
    );

    assert_eq!(plan.ownership.owner, "crab");
    assert!(
        plan.requests
            .iter()
            .any(|request| request.action == "put-replication-configuration")
    );
    assert!(
        plan.requests
            .iter()
            .any(|request| request.action == "create-replication-role")
    );
    assert!(
        plan.requests
            .iter()
            .any(|request| request.request.to_string().contains("crab:managed"))
    );
}

#[test]
fn s3_control_plane_orders_role_before_replication_rule() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        false,
    );

    let role_index = plan
        .requests
        .iter()
        .position(|request| request.action == "create-replication-role")
        .unwrap();
    let rule_index = plan
        .requests
        .iter()
        .position(|request| request.action == "put-replication-configuration")
        .unwrap();

    assert!(role_index < rule_index);
    assert!(
        plan.requests
            .iter()
            .filter(|request| request.action == "put-bucket-versioning")
            .all(|request| !request.reversible)
    );
}

#[test]
fn control_plane_remove_only_includes_reversible_requests() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Standard,
    };

    let plan = control_plane_remove_plan(&replica, "s3://primary/org/repo");

    assert!(!plan.requests.is_empty());
    assert!(
        plan.requests
            .iter()
            .all(|request| request.reversible && request.action.starts_with("remove:"))
    );
    assert_eq!(
        plan.requests
            .iter()
            .map(|request| request.action.as_str())
            .collect::<Vec<_>>(),
        vec![
            "remove:put-replication-configuration",
            "remove:create-replication-role"
        ]
    );
}

#[test]
fn s3_batch_prefix_scope_resolves_repo_placeholder() {
    let prefixes = s3_resolved_prefix_scope(
        "s3://primary/org/repo",
        vec!["{repo}/".to_owned(), ".crab/".to_owned()],
    )
    .unwrap();

    assert_eq!(prefixes, vec!["org/repo/", ".crab/"]);
}

#[cfg(feature = "replication-s3-control-plane")]
#[test]
fn s3_batch_tag_match_requires_crab_ownership() {
    let spec = S3BatchReplicationSpec {
        replica_name: "west".to_owned(),
        job_id: "crab-replication-west-batch-replication".to_owned(),
        source_bucket: "primary".to_owned(),
        destination_bucket: "replica".to_owned(),
        role_arn: "arn:aws:iam::123456789012:role/crab-replication-west-replication-role"
            .to_owned(),
        prefix_scope: vec!["org/repo/".to_owned(), ".crab/".to_owned()],
    };
    let mut tags = s3_batch_tags(&spec).unwrap();

    assert!(s3_batch_tags_match(&spec, &tags));

    tags.retain(|tag| tag.key() != "crab:replica");

    assert!(!s3_batch_tags_match(&spec, &tags));
}

#[cfg(not(feature = "replication-azure-control-plane"))]
#[tokio::test]
async fn control_plane_apply_fails_closed_without_backend() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Fast,
        false,
    );

    let err = apply_control_plane_plan(&plan).await.unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[tokio::test]
async fn control_plane_backend_apply_and_status_verify_resources() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        true,
    );
    let backend = TestControlPlaneBackend::verified(ReplicationProviderKind::S3);

    let apply = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(apply.applied);
    assert_eq!(apply.actions.len(), plan.requests.len());
    assert!(status.backend_available);
    assert!(status.checked_drift);
    assert!(
        status
            .checks
            .iter()
            .all(|check| check.state == ControlPlaneCheckState::Verified)
    );
}

#[tokio::test]
async fn control_plane_backend_provider_mismatch_fails() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        false,
    );
    let backend = TestControlPlaneBackend::verified(ReplicationProviderKind::Azure);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[tokio::test]
async fn control_plane_apply_allows_missing_resources_after_drift_check() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let backend = TestControlPlaneBackend::missing(ReplicationProviderKind::S3)
        .with_validation_state(ControlPlaneCheckState::Verified);

    let apply = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(apply.applied);
}

#[tokio::test]
async fn control_plane_apply_rejects_missing_policy_validation_proof() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let backend = TestControlPlaneBackend::missing(ReplicationProviderKind::S3);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("missing safety proof"));
}

#[tokio::test]
async fn s3_backend_apply_creates_missing_resources_and_verifies_status() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        true,
    );
    let client = TestS3ControlPlaneClient::default();
    let backend = S3ReplicationControlPlaneBackend::new(client.clone());

    let apply = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(apply.applied);
    assert!(
        status
            .checks
            .iter()
            .all(|check| check.state == ControlPlaneCheckState::Verified)
    );
    assert_eq!(
        client.calls(),
        vec![
            "enable-bucket-versioning:primary",
            "enable-bucket-versioning:replica",
            "create-role:crab-replication-west-replication-role",
            "put-rule:crab-replication-west-replication-rule",
            "create-batch:crab-replication-west-batch-replication",
        ]
    );
}

#[tokio::test]
async fn s3_backend_status_blocks_incomplete_batch_replication_job() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        true,
    );
    let client = TestS3ControlPlaneClient::default();
    let backend = S3ReplicationControlPlaneBackend::new(client.clone());
    apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    client.insert_batch(
        "crab-replication-west-batch-replication",
        S3BatchReplicationState {
            job_id: "aws-job-123".to_owned(),
            crab_managed: true,
            destination_bucket: "replica".to_owned(),
            status: "Active".to_owned(),
            complete: false,
        },
    );

    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    let batch_check = status
        .checks
        .iter()
        .find(|check| check.action == "create-batch-replication-job")
        .unwrap();
    assert_eq!(batch_check.state, ControlPlaneCheckState::Missing);
    assert!(batch_check.message.contains("Active"));
}

#[tokio::test]
async fn s3_backend_status_detects_replication_rule_drift() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let client = TestS3ControlPlaneClient::default();
    let backend = S3ReplicationControlPlaneBackend::new(client.clone());
    apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    client.insert_rule(
        "primary",
        "crab-replication-west-replication-rule",
        S3ReplicationRuleState {
            crab_managed: true,
            enabled: true,
            destination_bucket: "other-replica".to_owned(),
            destination_region: "us-west-2".to_owned(),
            role_arn: "arn:aws:iam::123456789012:role/crab-replication-west-replication-role"
                .to_owned(),
            rtc_enabled: false,
        },
    );

    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    let rule_check = status
        .checks
        .iter()
        .find(|check| check.action == "put-replication-configuration")
        .unwrap();
    assert_eq!(rule_check.state, ControlPlaneCheckState::Drifted);
}

#[tokio::test]
async fn s3_backend_apply_rejects_failed_policy_validation() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let client = TestS3ControlPlaneClient::default();
    client.set_policy_state(
        "validate-encryption-compatibility",
        ControlPlaneCheckState::Unsupported,
    );
    let backend = S3ReplicationControlPlaneBackend::new(client);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("unsupported"));
}

#[tokio::test]
async fn gcs_backend_apply_sets_turbo_rpo_and_verifies_status() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Gcs,
        "gs://primary/org/repo",
        "gs://replica/org/repo",
        "nam4",
        ReplicationRpo::Fast,
        false,
    );
    let client = TestGcsControlPlaneClient::default();
    client.insert_bucket(test_gcs_bucket("primary", "DUAL_REGION"));
    client.insert_bucket(test_gcs_bucket("replica", "DUAL_REGION"));
    let backend = GcsReplicationControlPlaneBackend::new(client.clone());

    let apply = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(apply.applied);
    assert!(
        status
            .checks
            .iter()
            .all(|check| check.state == ControlPlaneCheckState::Verified)
    );
    assert_eq!(client.calls(), vec!["set-rpo:replica:ASYNC_TURBO:1"]);
}

#[tokio::test]
async fn gcs_backend_apply_uses_metageneration_precondition_for_turbo_rpo() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Gcs,
        "gs://primary/org/repo",
        "gs://replica/org/repo",
        "nam4",
        ReplicationRpo::Fast,
        false,
    );
    let client = TestGcsControlPlaneClient::default();
    client.insert_bucket(test_gcs_bucket("primary", "DUAL_REGION"));
    client.insert_bucket(test_gcs_bucket("replica", "DUAL_REGION"));
    client.race_rpo_metageneration_once("replica");
    let backend = GcsReplicationControlPlaneBackend::new(client.clone());

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();
    let replica = client.bucket_state("replica").await.unwrap().unwrap();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("metadata changed"));
    assert_eq!(replica.rpo, None);
    assert_eq!(client.calls(), vec!["set-rpo:replica:ASYNC_TURBO:1"]);
}

#[tokio::test]
async fn gcs_backend_rejects_turbo_rpo_on_non_dual_region_bucket() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Gcs,
        "gs://primary/org/repo",
        "gs://replica/org/repo",
        "us",
        ReplicationRpo::Fast,
        false,
    );
    let client = TestGcsControlPlaneClient::default();
    client.insert_bucket(test_gcs_bucket("primary", "MULTI_REGION"));
    client.insert_bucket(test_gcs_bucket("replica", "MULTI_REGION"));
    let backend = GcsReplicationControlPlaneBackend::new(client);

    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    let rpo_check = status
        .checks
        .iter()
        .find(|check| check.action == "patch-bucket-rpo")
        .unwrap();
    assert_eq!(rpo_check.state, ControlPlaneCheckState::Unsupported);
    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("unsupported"));
}

#[tokio::test]
async fn gcs_backend_apply_rejects_incomplete_storage_transfer_backfill() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Gcs,
        "gs://primary/org/repo",
        "gs://replica/org/repo",
        "nam4",
        ReplicationRpo::Standard,
        true,
    );
    let client = TestGcsControlPlaneClient::default();
    client.insert_bucket(test_gcs_bucket("primary", "DUAL_REGION"));
    client.insert_bucket(test_gcs_bucket("replica", "DUAL_REGION"));
    client.insert_backfill(GcsStorageTransferBackfillState {
        job_id: "crab-replication-west-storage-transfer-backfill".to_owned(),
        crab_managed: true,
        destination_bucket: "replica".to_owned(),
        status: "IN_PROGRESS".to_owned(),
        complete: false,
        operation_name: Some("transferOperations/in-progress".to_owned()),
        objects_found: Some(10),
        objects_copied: Some(4),
        objects_skipped: Some(2),
        objects_failed: Some(0),
        bytes_found: Some(1000),
        bytes_copied: Some(400),
        bytes_skipped: Some(200),
        bytes_failed: Some(0),
        error_message: None,
    });
    let backend = GcsReplicationControlPlaneBackend::new(client);

    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    let check = status
        .checks
        .iter()
        .find(|check| check.action == "create-storage-transfer-backfill-job")
        .unwrap();
    assert_eq!(check.progress_percent, Some(60));
    assert!(check.message.contains("objects copied 4/10"));
    assert!(check.remediation.contains("service agent"));
    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("has not completed"));
}

#[test]
fn gcs_remove_plan_does_not_revert_bucket_level_turbo_rpo() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::Gcs,
        url: "gs://replica/org/repo".into(),
        region: "nam4".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Fast,
    };

    let plan = control_plane_remove_plan(&replica, "gs://primary/org/repo");

    assert!(plan.requests.is_empty());
}

#[tokio::test]
async fn azure_backend_apply_sets_prerequisites_policy_and_verifies_status() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Fast,
        false,
    );
    let client = TestAzureControlPlaneClient::default();
    client.insert_account(test_azure_account("primary"));
    client.insert_account(test_azure_account("replica"));
    let backend = AzureReplicationControlPlaneBackend::new(client.clone());

    let apply = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();
    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(apply.applied);
    assert!(
        status
            .checks
            .iter()
            .all(|check| check.state == ControlPlaneCheckState::Verified)
    );
    assert_eq!(
        client.calls(),
        vec![
            "set-change-feed:primary:true",
            "set-versioning:primary:true",
            "set-versioning:replica:true",
            "put-policy:crab-replication-west-object-replication-policy",
        ]
    );
}

#[tokio::test]
async fn azure_backend_apply_rejects_drifted_object_replication_policy() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        false,
    );
    let client = TestAzureControlPlaneClient::default();
    let mut primary = test_azure_account("primary");
    primary.change_feed_enabled = true;
    primary.versioning_enabled = true;
    let mut replica = test_azure_account("replica");
    replica.versioning_enabled = true;
    client.insert_account(primary);
    client.insert_account(replica);
    let spec = azure_object_replication_policy_spec(&plan).unwrap();
    client.insert_policy(AzureObjectReplicationPolicyState {
        policy_id: spec.policy_id,
        crab_managed: true,
        enabled: true,
        source_account: spec.source_account,
        source_container: spec.source_container,
        destination_account: "other-replica".to_owned(),
        destination_container: spec.destination_container,
        destination_region: spec.destination_region,
        prefix_scope: spec.prefix_scope,
        priority: spec.priority,
        existing_blob_replication: spec.existing_blob_replication,
    });
    let backend = AzureReplicationControlPlaneBackend::new(client);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
}

#[tokio::test]
async fn azure_backend_status_blocks_incomplete_existing_blob_backfill() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        true,
    );
    let client = TestAzureControlPlaneClient::default();
    let mut primary = test_azure_account("primary");
    primary.change_feed_enabled = true;
    primary.versioning_enabled = true;
    let mut replica = test_azure_account("replica");
    replica.versioning_enabled = true;
    client.insert_account(primary);
    client.insert_account(replica);
    let spec = azure_object_replication_policy_spec(&plan).unwrap();
    client.insert_policy(AzureObjectReplicationPolicyState {
        policy_id: spec.policy_id.clone(),
        crab_managed: true,
        enabled: true,
        source_account: spec.source_account,
        source_container: spec.source_container,
        destination_account: spec.destination_account.clone(),
        destination_container: spec.destination_container.clone(),
        destination_region: spec.destination_region,
        prefix_scope: spec.prefix_scope,
        priority: spec.priority,
        existing_blob_replication: spec.existing_blob_replication,
    });
    client.insert_backfill(AzureExistingBlobBackfillState {
        job_id: "crab-replication-west-existing-blob-backfill".to_owned(),
        crab_managed: true,
        destination_account: spec.destination_account,
        destination_container: spec.destination_container,
        status: "in_progress".to_owned(),
        complete: false,
        objects_checked: 10,
        missing_objects: 1,
        first_missing: Some("org/repo/packs/missing.pack".to_owned()),
    });
    let backend = AzureReplicationControlPlaneBackend::new(client);

    let status = inspect_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    let backfill_check = status
        .checks
        .iter()
        .find(|check| check.action == "track-existing-blob-backfill")
        .unwrap();
    assert_eq!(backfill_check.state, ControlPlaneCheckState::Missing);
    assert!(backfill_check.message.contains("in_progress"));
    assert!(
        backfill_check
            .message
            .contains("first missing destination object")
    );
    assert!(backfill_check.remediation.contains("HEAD the destination"));
    assert_eq!(backfill_check.progress_percent, Some(90));
}

#[test]
fn azure_remove_plan_preserves_account_level_toggles() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::Azure,
        url: "azure://replica/org/repo".into(),
        region: "westus2".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Fast,
    };

    let plan = control_plane_remove_plan(&replica, "azure://primary/org/repo");

    assert_eq!(
        plan.requests
            .iter()
            .map(|request| request.action.as_str())
            .collect::<Vec<_>>(),
        vec!["remove:put-object-replication-policy"]
    );
}

#[tokio::test]
async fn azure_backend_remove_deletes_only_object_replication_policy() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::Azure,
        url: "azure://replica/org/repo".into(),
        region: "westus2".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Standard,
    };
    let plan = control_plane_remove_plan(&replica, "azure://primary/org/repo");
    let client = TestAzureControlPlaneClient::default();
    let spec = azure_object_replication_policy_spec(&plan).unwrap();
    client.insert_policy(AzureObjectReplicationPolicyState {
        policy_id: spec.policy_id.clone(),
        crab_managed: true,
        enabled: true,
        source_account: spec.source_account,
        source_container: spec.source_container,
        destination_account: spec.destination_account,
        destination_container: spec.destination_container,
        destination_region: spec.destination_region,
        prefix_scope: spec.prefix_scope,
        priority: spec.priority,
        existing_blob_replication: spec.existing_blob_replication,
    });
    let backend = AzureReplicationControlPlaneBackend::new(client.clone());

    let status = remove_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert_eq!(
        client.calls(),
        vec!["remove-policy:crab-replication-west-object-replication-policy"]
    );
}

#[tokio::test]
async fn control_plane_apply_rejects_drifted_resources() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let backend = TestControlPlaneBackend::drifted(ReplicationProviderKind::S3);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("drifted"));
}

#[tokio::test]
async fn control_plane_apply_requires_drift_checked_status() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let backend = TestControlPlaneBackend::unchecked(ReplicationProviderKind::S3);

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("drift"));
}

#[tokio::test]
async fn control_plane_apply_rejects_status_for_different_replica() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Standard,
        false,
    );
    let backend =
        TestControlPlaneBackend::verified(ReplicationProviderKind::S3).for_replica("east");

    let err = apply_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("does not match"));
}

#[tokio::test]
async fn control_plane_remove_requires_verified_status() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Standard,
    };
    let plan = control_plane_remove_plan(&replica, "s3://primary/org/repo");
    let backend = TestControlPlaneBackend::drifted(ReplicationProviderKind::S3);

    let err = remove_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[tokio::test]
async fn control_plane_remove_uses_verified_backend_status() {
    let replica = ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        backfill: false,
        read: false,
        rpo: ReplicationRpo::Standard,
    };
    let plan = control_plane_remove_plan(&replica, "s3://primary/org/repo");
    let backend = TestControlPlaneBackend::verified(ReplicationProviderKind::S3);

    let status = remove_control_plane_plan_with_backend(&plan, &backend)
        .await
        .unwrap();

    assert!(status.applied);
    assert!(
        status
            .actions
            .iter()
            .all(|action| action.starts_with("remove:"))
    );
}

#[test]
fn control_plane_export_contains_request_shape() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::Azure,
        "azure://primary/org/repo",
        "azure://replica/org/repo",
        "westus2",
        ReplicationRpo::Standard,
        false,
    );

    let export = export_control_plane_plan(&plan, ControlPlaneExportFormat::Bicep).unwrap();

    assert!(export.contains("put-object-replication-policy"));
}

#[test]
fn control_plane_status_reports_unverified_checks_without_backend() {
    let plan = control_plane_plan(
        "west",
        ReplicationProviderKind::S3,
        "s3://primary/org/repo",
        "s3://replica/org/repo",
        "us-west-2",
        ReplicationRpo::Fast,
        true,
    );

    let status = inspect_control_plane_plan(&plan);

    assert_eq!(status.provider, ReplicationProviderKind::S3);
    assert_eq!(status.replica_name, "west");
    assert!(!status.backend_available);
    assert!(!status.checked_drift);
    assert!(status.checks.iter().all(|check| {
        check.state == ControlPlaneCheckState::Unknown && !check.managed_resource_id.is_empty()
    }));
    assert!(
        status
            .checks
            .iter()
            .any(|check| check.code == "provider.s3.replication-rule.unverified")
    );
    assert!(
        status
            .checks
            .iter()
            .any(|check| check.code == "provider.s3.batch-replication.unverified")
    );
}

#[test]
fn provider_parse_accepts_aliases() {
    assert_eq!(
        ReplicationProviderKind::parse("aws").unwrap(),
        ReplicationProviderKind::S3
    );
    assert_eq!(
        ReplicationProviderKind::parse("gs").unwrap(),
        ReplicationProviderKind::Gcs
    );
    assert_eq!(
        ReplicationProviderKind::parse("az").unwrap(),
        ReplicationProviderKind::Azure
    );
}

#[test]
fn replica_url_provider_must_match_raw_scheme() {
    assert!(validate_replica_url_provider(ReplicationProviderKind::S3, "s3://bucket/repo").is_ok());
    assert!(
        validate_replica_url_provider(ReplicationProviderKind::Gcs, "gs://bucket/repo").is_ok()
    );
    assert!(
        validate_replica_url_provider(ReplicationProviderKind::Azure, "s3://bucket/repo").is_err()
    );
    assert!(
        validate_replica_url_provider(ReplicationProviderKind::Azure, "crab://bucket/repo").is_ok()
    );
}

#[test]
fn active_active_requires_coordinator_and_writer() {
    let mut replication = ReplicationConfig {
        mode: ReplicationMode::ActiveActive,
        ..ReplicationConfig::default()
    };

    assert!(validate_active_active_config(&replication).is_err());

    replication.coordinator = Some(ReplicationCoordinatorConfig {
        kind: ReplicationCoordinatorKind::Managed,
        url: "dynamodb://crab-coordinator".into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
        consistency: ReplicationCoordinatorConsistency::Linearizable,
    });
    replication.writers.push(WriterConfig {
        name: "east".into(),
        url: "crab://primary/repo".into(),
        region: "us-east-1".into(),
        enabled: true,
    });

    assert!(validate_active_active_config(&replication).is_ok());
}

#[test]
fn active_active_write_admission_fails_closed_without_adapter() {
    let mut config = Config::default();
    config.replication = Some(ReplicationConfig {
        mode: ReplicationMode::ActiveActive,
        coordinator: Some(ReplicationCoordinatorConfig {
            kind: ReplicationCoordinatorKind::Managed,
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: Vec::new(),
            consistency: ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![WriterConfig {
            name: "east".into(),
            url: "crab://primary/repo".into(),
            region: "us-east-1".into(),
            enabled: true,
        }],
        ..ReplicationConfig::default()
    });

    let err = ensure_active_active_write_admitted(&config).unwrap_err();
    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[tokio::test]
async fn active_active_gc_snapshot_fails_closed_without_data_plane() {
    let mut config = Config::default();
    config.replication = Some(ReplicationConfig {
        mode: ReplicationMode::ActiveActive,
        coordinator: Some(ReplicationCoordinatorConfig {
            kind: ReplicationCoordinatorKind::Managed,
            url: "cosmosdb://crab-coordinator".into(),
            region: "eastus".into(),
            failover_regions: vec!["westus2".into()],
            consistency: ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![WriterConfig {
            name: "east".into(),
            url: "crab://primary/repo".into(),
            region: "eastus".into(),
            enabled: true,
        }],
        ..ReplicationConfig::default()
    });

    let err = active_active_gc_protected_keys(&config, "org/repo")
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("maintenance fails closed"));
}

#[tokio::test]
async fn active_active_bucket_gc_requires_current_repo_registration() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());
    let registry = RefRegistry::default();

    let err = active_active_bucket_gc_protection(&config, &registry, Some("org/repo"))
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("org/repo"));
}

#[tokio::test]
async fn active_active_bucket_gc_rejects_mismatched_current_repo_registration() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());
    let mut registry = RefRegistry::default();
    registry.register_active_active_coordinator(
        "org/repo",
        ActiveActiveCoordinatorRegistration {
            provider: "dynamodb".into(),
            url: "dynamodb://other-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
        },
    );

    let err = active_active_bucket_gc_protection(&config, &registry, Some("org/repo"))
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("does not match"));
}

#[tokio::test]
async fn active_active_bucket_gc_fails_closed_for_unwired_registered_provider() {
    let config = Config::default();
    let mut registry = RefRegistry::default();
    registry.register_active_active_coordinator(
        "org/repo",
        ActiveActiveCoordinatorRegistration {
            provider: "spanner".into(),
            url: "spanner://crab-coordinator".into(),
            region: "nam3".into(),
            failover_regions: vec!["eur3".into()],
        },
    );

    let err = active_active_bucket_gc_protection(&config, &registry, None)
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("bucket maintenance fails closed"));
}

#[test]
fn active_active_status_enables_writes_for_verified_coordinator() {
    let replication = active_active_replication_for_push();
    let status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://crab-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    let active_active =
        active_active_status_with_coordinator_status(Some(&replication), Some(&status));

    assert!(active_active.coordinator_ready);
    assert!(active_active.writes_enabled);
    assert!(active_active.reason.is_none());
}

#[test]
fn active_active_status_blocks_missing_coordinator_resource() {
    let replication = active_active_replication_for_push();
    let status = coordinator_status(
        CoordinatorCheckState::Missing,
        "dynamodb://crab-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    let active_active =
        active_active_status_with_coordinator_status(Some(&replication), Some(&status));

    assert!(!active_active.coordinator_ready);
    assert!(!active_active.writes_enabled);
    assert!(
        active_active
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("missing"))
    );
}

#[test]
fn active_active_status_blocks_mismatched_coordinator_status() {
    let replication = active_active_replication_for_push();
    let status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://other-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    let active_active =
        active_active_status_with_coordinator_status(Some(&replication), Some(&status));

    assert!(!active_active.coordinator_ready);
    assert!(!active_active.writes_enabled);
    assert!(
        active_active
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("does not match"))
    );
}

#[test]
fn active_active_status_blocks_wrong_provider_for_coordinator_url() {
    let replication = active_active_replication_for_push();
    let mut status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://crab-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );
    status.provider = ManagedCoordinatorProvider::Spanner;

    let active_active =
        active_active_status_with_coordinator_status(Some(&replication), Some(&status));

    assert!(!active_active.coordinator_ready);
    assert!(!active_active.writes_enabled);
    assert!(
        active_active
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("provider"))
    );
}

#[test]
fn active_active_maintenance_fails_closed_without_adapter() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());

    let err = ensure_active_active_maintenance_admitted(&config, "garbage collection").unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("garbage collection"));
}

#[test]
fn active_active_resume_requires_repair_verified_proof() {
    let err = validate_active_active_resume_proof(ActiveActiveResumeProof {
        repair_verified: false,
    })
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("repair"));
    validate_active_active_resume_proof(ActiveActiveResumeProof::verified_after_repair()).unwrap();
}

#[test]
fn active_active_write_admission_accepts_verified_coordinator_status() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());
    let status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://crab-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    ensure_active_active_write_admitted_with_coordinator_status(&config, &status).unwrap();
}

#[test]
fn active_active_write_admission_rejects_mismatched_coordinator_status() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());
    let status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://other-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    let err =
        ensure_active_active_write_admitted_with_coordinator_status(&config, &status).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("verified coordinator status"));
}

#[test]
fn active_active_maintenance_admission_accepts_verified_coordinator_status() {
    let mut config = Config::default();
    config.replication = Some(active_active_replication_for_push());
    let status = coordinator_status(
        CoordinatorCheckState::Verified,
        "dynamodb://crab-coordinator",
        "us-east-1",
        &["us-west-2".to_owned()],
    );

    ensure_active_active_maintenance_admitted_with_coordinator_status(
        &config,
        "garbage collection",
        &status,
    )
    .unwrap();
}

#[test]
fn maintenance_guard_allows_read_replica_mode() {
    let mut config = Config::default();
    config.replication = Some(ReplicationConfig {
        mode: ReplicationMode::ReadReplica,
        ..ReplicationConfig::default()
    });

    ensure_active_active_maintenance_admitted(&config, "garbage collection").unwrap();
}

#[derive(Debug)]
struct GatedRepairStore {
    inner: Arc<InMemory>,
    path: String,
    block_put: bool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
    drained: std::sync::atomic::AtomicBool,
}

impl GatedRepairStore {
    async fn wait(&self) {
        if self.drained.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.entered.notify_one();
        self.resume.notified().await;
        self.drained
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl fmt::Display for GatedRepairStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GatedRepairStore")
    }
}

#[async_trait]
impl ObjectStore for GatedRepairStore {
    async fn put_opts(
        &self,
        location: &ObjectPath,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        if self.block_put && location.as_ref().starts_with(&self.path) {
            self.wait().await;
        }
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &ObjectPath,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &ObjectPath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if !self.block_put && location.as_ref() == self.path {
            self.wait().await;
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &ObjectPath,
        to: &ObjectPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fenced_repair_publishes_capsule_before_acknowledgement_and_resume() {
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use crab_write::capsule_protocol::{
        initialize, materialize_coordinated_publication, prepare_coordinated_publication,
    };
    use std::time::Duration;

    let source = Store::new(Arc::new(InMemory::new()));
    let target = Store::new(Arc::new(InMemory::new()));
    let source_layout =
        crab_storage::StoreLayout::new(source.as_storage().clone(), "repo".to_owned());
    let target_layout =
        crab_storage::StoreLayout::new(target.as_storage().clone(), "repo".to_owned());
    let router = StoreLayout::new(target.clone(), "repo".to_owned());
    let base = initialize(&source_layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    let prepared = prepare_coordinated_publication(&source_layout, base, &transaction, capsule)
        .await
        .unwrap();
    let run_path = source_layout.capsule_path(&prepared.descriptor().run_hash);
    // Model provider replication of the bootstrap root and immutable run;
    // regional mutable ref publication still belongs to the repair path.
    for path in [source_layout.capsule_root_path(), run_path.clone()] {
        let bytes = source.get_with_etag(&path).await.unwrap().0;
        target.put(&path, bytes).await.unwrap();
    }
    let replication = active_active_replication_for_push();
    let plan = plan_active_active_capsule_push(
        &replication,
        Some("east"),
        prepared.descriptor().clone(),
        vec![active_active_ref_update(
            "refs/heads/main",
            None,
            Some(&"2".repeat(40)),
        )],
        vec![run_path.to_string()],
    )
    .unwrap();
    let coordinator = crab_coordination::InMemoryWriteCoordinator::new();
    crab_coordination::commit_uploaded_push_refs(&coordinator, plan.request.clone())
        .await
        .unwrap();
    materialize_coordinated_publication(&source_layout, prepared)
        .await
        .unwrap();
    coordinator
        .mark_region_materialized(&plan.request.operation_id, "us-east-1")
        .await
        .unwrap();
    let fence = coordinator
        .fence_writes(Some("regional repair".to_owned()))
        .await
        .unwrap();
    let snapshot = coordinator.repair_snapshot().await.unwrap();
    let repair = plan_active_active_repair(&replication, &snapshot).unwrap();
    assert_eq!(repair.actions.len(), 1);
    let action = &repair.actions[0];
    assert_eq!(action.region, "us-west-2");
    let limits = crab_read::capsule_protocol::CapsuleReadLimits {
        max_capsule_bytes: 16 * 1024 * 1024,
        max_frontier_bytes: 16 * 1024 * 1024,
    };
    assert!(
        crab_read::capsule_protocol::open_view(&target_layout, limits)
            .await
            .unwrap()
            .refs()
            .is_empty()
    );

    let sweep = crab_coordination::GcFenceLease::acquire_sweep(
        target.inner(),
        "repo",
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    assert!(
        matches!(apply_active_active_repair_action(action, "repo", &router, &cancel).await, Err(CrabError::PushLockHeld { ref_name, .. }) if ref_name == "gc-fence/repo")
    );
    sweep.release().await.unwrap();
    assert_eq!(coordinator.repair_snapshot().await.unwrap(), snapshot);
    for _ in 0..2 {
        apply_active_active_repair_action(action, "repo", &router, &cancel)
            .await
            .unwrap();
    }
    assert_eq!(
        crab_read::capsule_protocol::open_view(&target_layout, limits)
            .await
            .unwrap()
            .refs()
            .get("refs/heads/main"),
        Some(&"2".repeat(40))
    );
    coordinator
        .mark_region_materialized(&action.operation_id, &action.region)
        .await
        .unwrap();
    assert!(
        coordinator
            .repair_snapshot()
            .await
            .unwrap()
            .materialization_gaps
            .is_empty()
    );
    let health = coordinator.health().await.unwrap();
    assert!(!health.healthy);
    assert_eq!(health.epoch, fence.coordinator_epoch);
    assert!(coordinator.commit(plan.request.clone()).await.is_err());
    coordinator.resume_writes().await.unwrap();
    assert_eq!(
        coordinator.commit(plan.request).await.unwrap().state,
        crab_coordination::PushTransactionState::Materialized
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn repair_cancellation_drains_verification_before_releasing_gc_admission() {
    repair_cancellation_drains_io(false, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn repair_cancellation_preserves_verification_error_after_draining() {
    repair_cancellation_drains_io(false, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn repair_cancellation_drains_publication_before_releasing_gc_admission() {
    repair_cancellation_drains_io(true, false).await;
}

async fn repair_cancellation_drains_io(block_put: bool, missing_object: bool) {
    use crab_metadata::capsule_protocol::{Capsule, CapsuleRefEdit, CapsuleTransaction};
    use crab_write::capsule_protocol::{initialize, prepare_coordinated_publication};
    use object_store::ObjectStoreExt;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let inner = Arc::new(InMemory::new());
    let store = Store::new(inner.clone());
    let layout = crab_storage::StoreLayout::new(store.as_storage().clone(), "repo".to_owned());
    let base = initialize(&layout, &"1".repeat(64), "refs/heads/main")
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        base.record().digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, Vec::new(), Vec::new()).unwrap();
    let prepared = prepare_coordinated_publication(&layout, base, &transaction, capsule)
        .await
        .unwrap();
    let mut plan = plan_active_active_repair(
        &active_active_replication_for_push(),
        &coordinator_repair_snapshot(vec![repair_gap("op", "us-west-2")]),
    )
    .unwrap();
    let action = &mut plan.actions[0];
    action.capsule_publication = prepared.descriptor().clone();
    action.refs = vec![active_active_ref_update(
        "refs/heads/main",
        None,
        Some(&"2".repeat(40)),
    )];
    action.uploaded_objects = vec!["repo/verified-object".to_owned()];
    if !missing_object {
        inner
            .put(
                &ObjectPath::from("repo/verified-object"),
                Bytes::from_static(b"verified").into(),
            )
            .await
            .unwrap();
    }
    let gated = Arc::new(GatedRepairStore {
        inner,
        path: if block_put {
            layout.capsule_transactions_prefix().to_string()
        } else {
            action.uploaded_objects[0].clone()
        },
        block_put,
        entered: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
        drained: std::sync::atomic::AtomicBool::new(false),
    });
    let target = StoreLayout::new(Store::new(gated.clone()), "repo".to_owned());
    let cancel = CancellationToken::new();
    let mut repair = Box::pin(apply_active_active_repair_action(
        action, "repo", &target, &cancel,
    ));
    tokio::select! {
        () = gated.entered.notified() => {},
        result = &mut repair => panic!("repair did not reach the storage gate: {result:?}"),
        () = tokio::time::sleep(Duration::from_secs(5)) => panic!("repair storage gate timed out"),
    }
    cancel.cancel();
    // Poll the real repair after cancellation, without dropping a pending operation.
    let early = tokio::time::timeout(Duration::from_millis(100), &mut repair)
        .await
        .ok();
    let returned_early = early.is_some();
    let mut swept_while_blocked = false;
    for domain in [target.global_prefix(), target.repo_prefix()] {
        match crab_coordination::GcFenceLease::acquire_sweep(
            target.store().inner(),
            domain,
            Duration::from_secs(30),
        )
        .await
        {
            Ok(sweep) => {
                swept_while_blocked = true;
                sweep.release().await.unwrap();
            }
            Err(crab_coordination::CoordinationError::GcFenceHeld { .. }) => {}
            Err(error) => panic!("unexpected sweep admission failure: {error}"),
        }
    }
    gated.resume.notify_one();
    let outcome = match early {
        Some(result) => result,
        None => tokio::time::timeout(Duration::from_secs(5), repair)
            .await
            .unwrap(),
    };
    for domain in [target.global_prefix(), target.repo_prefix()] {
        crab_coordination::GcFenceLease::acquire_sweep(
            target.store().inner(),
            domain,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
    }
    assert!(
        !returned_early && !swept_while_blocked && gated.drained.load(Ordering::SeqCst),
        "repair returned_early={returned_early}, swept_while_blocked={swept_while_blocked} before storage drained",
    );
    if missing_object {
        assert!(
            matches!(outcome, Err(CrabError::Configuration { ref key, .. })
            if key == "replication.repair.object"),
            "{outcome:?}"
        );
    } else {
        assert!(matches!(outcome, Err(CrabError::Cancelled)), "{outcome:?}");
    }
    let view = crab_read::capsule_protocol::open_view(
        &layout,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 16 * 1024 * 1024,
            max_frontier_bytes: 16 * 1024 * 1024,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        view.refs().get("refs/heads/main").cloned(),
        block_put.then(|| "2".repeat(40))
    );
}

#[test]
fn active_active_repair_plan_maps_gaps_to_enabled_writers() {
    let replication = active_active_replication_for_push();
    let snapshot = coordinator_repair_snapshot(vec![
        repair_gap("op-2", "us-west-2"),
        repair_gap("op-1", "us-east-1"),
    ]);

    let plan = plan_active_active_repair(&replication, &snapshot).unwrap();

    assert_eq!(plan.coordinator_epoch, 7);
    assert_eq!(plan.actions.len(), 2);
    assert_eq!(plan.actions[0].operation_id, "op-1");
    assert_eq!(plan.actions[0].writer.name, "east");
    assert_eq!(plan.actions[1].operation_id, "op-2");
    assert_eq!(plan.actions[1].writer.name, "west");
}

#[test]
fn active_active_repair_plan_rejects_disabled_writer_region() {
    let replication = active_active_replication_for_push();
    let snapshot = coordinator_repair_snapshot(vec![repair_gap("op-1", "us-west-1")]);

    let err = plan_active_active_repair(&replication, &snapshot).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("disabled"));
}

#[test]
fn active_active_repair_plan_rejects_missing_writer_region() {
    let replication = active_active_replication_for_push();
    let snapshot = coordinator_repair_snapshot(vec![repair_gap("op-1", "eu-west-1")]);

    let err = plan_active_active_repair(&replication, &snapshot).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("eu-west-1"));
}

#[test]
fn repair_object_key_remaps_repo_local_prefix() {
    assert_eq!(
        repair_object_key_for_target_prefix(
            "source/repo/packs/pack-a.pack",
            "source/repo",
            "target/repo"
        )
        .unwrap(),
        "target/repo/packs/pack-a.pack"
    );
    assert_eq!(
        repair_object_key_for_target_prefix(".crab/xorbs/aa", "source/repo", "target/repo")
            .unwrap(),
        ".crab/xorbs/aa"
    );
}

#[test]
fn repair_lfs_key_requires_canonical_sha256_layout() {
    let oid = "ab".repeat(32);
    assert_eq!(
        lfs_oid_for_repair_key(
            &format!("target/repo/lfs/objects/ab/ab/{oid}"),
            "target/repo"
        )
        .unwrap(),
        Some([0xab; 32])
    );
    assert!(
        lfs_oid_for_repair_key(
            &format!("target/repo/lfs/objects/ff/ab/{oid}"),
            "target/repo"
        )
        .is_err()
    );
}

#[tokio::test]
async fn repair_materialization_refuses_missing_transaction_object() {
    let store = Store::new(Arc::new(InMemory::new()));

    let err = verify_repair_uploaded_objects_present(
        &store,
        &["source/repo/packs/pack-a.pack".to_owned()],
        "source/repo",
        "target/repo",
    )
    .await
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("target/repo/packs/pack-a.pack"));
}

#[tokio::test]
async fn repair_materialization_hashes_lfs_body_before_ref_visibility() {
    let store = Store::new(Arc::new(InMemory::new()));
    let oid = "00".repeat(32);
    let key = format!("target/repo/lfs/objects/00/00/{oid}");
    store
        .put(
            &ObjectPath::from(key.as_str()),
            Bytes::from_static(b"corrupt"),
        )
        .await
        .unwrap();

    let err = verify_repair_uploaded_objects_present(&store, &[key], "target/repo", "target/repo")
        .await
        .unwrap_err();

    assert!(err.to_string().contains("corrupt"));
}

#[test]
fn active_active_config_rejects_duplicate_enabled_writer_regions() {
    let mut replication = active_active_replication_for_push();
    replication.writers.push(WriterConfig {
        name: "east-again".into(),
        url: "s3://another/repo".into(),
        region: "us-east-1".into(),
        enabled: true,
    });

    let err = validate_active_active_config(&replication).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("us-east-1"));
}

#[test]
fn active_active_config_rejects_unsupported_coordinator_url() {
    let mut replication = active_active_replication_for_push();
    replication.coordinator.as_mut().unwrap().url = "postgres://crab-coordinator".into();

    let err = validate_active_active_config(&replication).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("postgres"));
}

#[test]
fn active_active_config_rejects_empty_coordinator_name() {
    let mut replication = active_active_replication_for_push();
    replication.coordinator.as_mut().unwrap().url = "dynamodb://".into();

    let err = validate_active_active_config(&replication).unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(err.to_string().contains("resource name"));
}

fn active_active_replication_for_push() -> ReplicationConfig {
    ReplicationConfig {
        mode: ReplicationMode::ActiveActive,
        coordinator: Some(ReplicationCoordinatorConfig {
            kind: ReplicationCoordinatorKind::Managed,
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
            consistency: ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![
            WriterConfig {
                name: "east".into(),
                url: "crab://primary/repo".into(),
                region: "us-east-1".into(),
                enabled: true,
            },
            WriterConfig {
                name: "west".into(),
                url: "s3://replica/repo".into(),
                region: "us-west-2".into(),
                enabled: true,
            },
            WriterConfig {
                name: "disabled".into(),
                url: "s3://disabled/repo".into(),
                region: "us-west-1".into(),
                enabled: false,
            },
        ],
        ..ReplicationConfig::default()
    }
}

fn active_active_ref_update(
    name: &str,
    expected: Option<&str>,
    new: Option<&str>,
) -> CoordinatedRefUpdate {
    CoordinatedRefUpdate {
        name: name.to_owned(),
        expected: expected.map(str::to_owned),
        new: new.map(str::to_owned),
    }
}

fn coordinator_repair_snapshot(
    materialization_gaps: Vec<crab_coordination::write_coordinator::CoordinatorMaterializationGap>,
) -> CoordinatorRepairSnapshot {
    CoordinatorRepairSnapshot {
        coordinator_epoch: 7,
        materialization_gaps,
    }
}

fn repair_gap(
    operation_id: &str,
    region: &str,
) -> crab_coordination::write_coordinator::CoordinatorMaterializationGap {
    crab_coordination::write_coordinator::CoordinatorMaterializationGap {
        operation_id: operation_id.to_owned(),
        commit_sequence: 1,
        region: region.to_owned(),
        writer: "west".into(),
        source_region: "us-west-2".into(),
        refs: vec![active_active_ref_update(
            "refs/heads/main",
            Some("a"),
            Some("b"),
        )],
        uploaded_objects: vec!["xorbs/aa/object".into()],
        capsule_publication: crab_coordination::write_coordinator::CoordinatedCapsulePublication {
            base_root_digest: "1".repeat(64),
            transaction_id: "2".repeat(64),
            activation_id: "3".repeat(64),
            run_hash: "4".repeat(64),
            run_size: 1024,
        },
    }
}

fn coordinator_status(
    state: CoordinatorCheckState,
    url: &str,
    region: &str,
    failover_regions: &[String],
) -> CoordinatorControlPlaneStatus {
    CoordinatorControlPlaneStatus {
        provider: ManagedCoordinatorProvider::DynamoDb,
        name: url.trim_start_matches("dynamodb://").to_owned(),
        url: url.to_owned(),
        region: region.to_owned(),
        failover_regions: failover_regions.to_vec(),
        backend_available: true,
        checked_drift: true,
        checks: vec![CoordinatorControlPlaneCheck {
            provider: ManagedCoordinatorProvider::DynamoDb,
            code: "coordinator.dynamodb.global-table.unverified".into(),
            state,
            action: "create-global-table".into(),
            target: url.to_owned(),
            managed_resource_id: "crab-coordinator-crab-coordinator-global-table".into(),
            message: "checked by test backend".into(),
            remediation:
                "repair coordinator resources through crab replica coordinator add --apply".into(),
        }],
    }
}

#[test]
fn readiness_cache_fingerprint_includes_effective_repo() {
    let replica = ReplicaConfig {
        name: "west".to_owned(),
        provider: ReplicationProviderKind::S3,
        url: "s3://bucket".to_owned(),
        region: "us-west-2".to_owned(),
        backfill: false,
        read: true,
        rpo: ReplicationRpo::Standard,
    };
    assert_ne!(
        readiness_cache_fingerprint(&replica, "org/repo-a"),
        readiness_cache_fingerprint(&replica, "org/repo-b")
    );

    let changed_url = ReplicaConfig {
        url: "s3://other-bucket".to_owned(),
        ..replica.clone()
    };
    assert_ne!(
        readiness_cache_fingerprint(&replica, "org/repo-a"),
        readiness_cache_fingerprint(&changed_url, "org/repo-a")
    );
}

#[test]
fn readiness_cache_requires_fresh_primary_state() {
    let replica = test_replica();
    let cache = test_readiness_cache(&replica, "org/repo", 7, "etag-a", 1_000);

    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_500,
            ReadinessCheckOptions::default(),
        ),
        Some(500)
    );
    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-b",
            1_500,
            ReadinessCheckOptions::default(),
        ),
        None
    );
}

#[test]
fn readiness_cache_expires_and_can_be_bypassed() {
    let replica = test_replica();
    let cache = test_readiness_cache(&replica, "org/repo", 7, "etag-a", 1_000);

    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_101,
            ReadinessCheckOptions {
                bypass_cache: false,
                cache_ttl_ms: 100,
                max_object_probes: None,
            },
        ),
        None
    );
    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_050,
            ReadinessCheckOptions::deep(),
        ),
        None
    );
}

#[test]
fn readiness_cache_invalidation_marker_blocks_cache_hits() {
    let _cache = isolated_replica_cache();
    let replica = named_test_replica("marker");
    clear_replica_test_cache(&replica);
    let cache = test_readiness_cache(&replica, "org/repo", 7, "etag-a", 1_000);

    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_500,
            ReadinessCheckOptions::default(),
        ),
        Some(500)
    );

    write_readiness_cache_invalidation(&replica, "org/repo", "provider drift", 1_400);

    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_500,
            ReadinessCheckOptions::default(),
        ),
        None
    );

    clear_readiness_cache_invalidation(&replica, "org/repo");

    assert_eq!(
        readiness_cache_age_ms(
            &cache,
            &replica,
            "org/repo",
            7,
            "etag-a",
            1_500,
            ReadinessCheckOptions::default(),
        ),
        Some(500)
    );
    clear_replica_test_cache(&replica);
}

#[test]
fn provider_control_plane_sync_invalidates_and_clears_readiness_cache() {
    let _cache = isolated_replica_cache();
    let replica = named_test_replica("sync-marker");
    clear_replica_test_cache(&replica);
    let replication = ReplicationConfig {
        primary: Some("crab://primary/org/repo".to_owned()),
        replicas: vec![replica.clone()],
        ..Default::default()
    };
    let drifted =
        control_plane_status_for_cache_test(&replica, true, true, ControlPlaneCheckState::Drifted);

    sync_readiness_cache_control_plane("org/repo", &replication, &[drifted]);

    assert!(readiness_cache_is_invalidated(&replica, "org/repo"));

    let verified =
        control_plane_status_for_cache_test(&replica, true, true, ControlPlaneCheckState::Verified);

    sync_readiness_cache_control_plane("org/repo", &replication, &[verified]);

    assert!(!readiness_cache_is_invalidated(&replica, "org/repo"));
    clear_replica_test_cache(&replica);
}

#[test]
fn readiness_env_bool_accepts_operator_values() {
    for value in ["1", "true", "yes", "on"] {
        assert!(parse_env_bool("CRAB_TEST_BOOL", value).unwrap());
    }
    for value in ["0", "false", "no", "off"] {
        assert!(!parse_env_bool("CRAB_TEST_BOOL", value).unwrap());
    }

    let error = parse_env_bool("CRAB_TEST_BOOL", "maybe").unwrap_err();

    assert!(error.to_string().contains("expected boolean value"));
}

#[test]
fn readiness_env_ttl_requires_integer_milliseconds() {
    assert_eq!(parse_env_u64("CRAB_TEST_TTL", "2500").unwrap(), 2500);

    let error = parse_env_u64("CRAB_TEST_TTL", "five-seconds").unwrap_err();

    assert!(
        error
            .to_string()
            .contains("expected non-negative integer milliseconds")
    );
}

#[test]
fn fallback_reason_classifies_operator_reasons() {
    assert_eq!(
        ReplicaFallbackClass::from_reason(Some("replica manifest is stale")),
        ReplicaFallbackClass::StaleManifest
    );
    assert_eq!(
        ReplicaFallbackClass::from_reason(Some("xorb missing at .crab/xorbs/abc")),
        ReplicaFallbackClass::MissingObject
    );
    assert_eq!(
        ReplicaFallbackClass::from_reason(Some("permission denied by replica")),
        ReplicaFallbackClass::Auth
    );
    assert_eq!(
        ReplicaFallbackClass::from_reason(Some("replica client unavailable: no token")),
        ReplicaFallbackClass::ClientUnavailable
    );
    assert_eq!(
        ReplicaFallbackClass::from_reason(Some("replica readiness failed: timeout")),
        ReplicaFallbackClass::ReadinessFailed
    );
    assert_eq!(
        ReplicaFallbackClass::from_reason(None),
        ReplicaFallbackClass::Unknown
    );
}

#[test]
fn replica_event_summary_tracks_read_selection_and_latest_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let replica = test_replica();

    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 5,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "clone".to_owned(),
            outcome: ReplicaReadOutcome::Selected,
            primary_generation: Some(3),
            replica_generation: Some(3),
            reason: None,
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 10,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "fetch".to_owned(),
            outcome: ReplicaReadOutcome::Fallback,
            primary_generation: Some(3),
            replica_generation: Some(2),
            reason: Some("replica manifest is stale".to_owned()),
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 20,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "hydrate".to_owned(),
            outcome: ReplicaReadOutcome::Fallback,
            primary_generation: Some(3),
            replica_generation: Some(3),
            reason: Some("xorb missing".to_owned()),
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 21,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "hydrate".to_owned(),
            outcome: ReplicaReadOutcome::PrimaryFallbackRead,
            primary_generation: None,
            replica_generation: None,
            reason: None,
            primary_fallback_bytes: Some(512),
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 22,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "hydrate".to_owned(),
            outcome: ReplicaReadOutcome::PrimaryFallbackRead,
            primary_generation: None,
            replica_generation: None,
            reason: None,
            primary_fallback_bytes: Some(256),
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 25,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "fetch".to_owned(),
            outcome: ReplicaReadOutcome::Selected,
            primary_generation: Some(4),
            replica_generation: Some(4),
            reason: None,
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 30,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/other".to_owned(),
            operation: "fetch".to_owned(),
            outcome: ReplicaReadOutcome::Fallback,
            primary_generation: Some(4),
            replica_generation: Some(1),
            reason: Some("wrong repo".to_owned()),
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 40,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/other".to_owned(),
            operation: "hydrate".to_owned(),
            outcome: ReplicaReadOutcome::Selected,
            primary_generation: Some(4),
            replica_generation: Some(4),
            reason: None,
            primary_fallback_bytes: None,
        },
    );

    let summary = read_replica_event_summary_from_path(&path, &replica, "org/repo");

    assert_eq!(summary.selected_count, 2);
    assert_eq!(summary.last_selected_at_ms, Some(25));
    assert_eq!(summary.last_selected_operation.as_deref(), Some("fetch"));
    assert_eq!(summary.fallback_count, 2);
    assert_eq!(summary.primary_fallback_bytes, 768);
    assert_eq!(summary.last_fallback_at_ms, Some(20));
    assert_eq!(summary.last_fallback_operation.as_deref(), Some("hydrate"));
    assert_eq!(
        summary.last_fallback_reason.as_deref(),
        Some("xorb missing")
    );
    assert_eq!(
        summary.last_fallback_class,
        Some(ReplicaFallbackClass::MissingObject)
    );
}

#[test]
fn status_with_events_preserves_live_readiness_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let replica = test_replica();
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 42,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "fetch".to_owned(),
            outcome: ReplicaReadOutcome::Fallback,
            primary_generation: Some(3),
            replica_generation: Some(2),
            reason: Some("old fallback".to_owned()),
            primary_fallback_bytes: None,
        },
    );
    append_replica_read_event(
        &path,
        &ReplicaReadEvent {
            version: READ_EVENT_VERSION,
            timestamp_ms: 43,
            replica_name: replica.name.clone(),
            provider: replica.provider,
            url: replica.url.clone(),
            region: replica.region.clone(),
            repo_prefix: "org/repo".to_owned(),
            operation: "hydrate".to_owned(),
            outcome: ReplicaReadOutcome::Selected,
            primary_generation: Some(4),
            replica_generation: Some(4),
            reason: None,
            primary_fallback_bytes: None,
        },
    );
    let summary = read_replica_event_summary_from_path(&path, &replica, "org/repo");
    let status = status_with_event_summary(
        status_with_reason(
            &replica,
            Some(4),
            Some(3),
            "current readiness failure".to_owned(),
        ),
        summary,
    );

    assert_eq!(
        status.last_fallback_reason.as_deref(),
        Some("current readiness failure")
    );
    assert_eq!(
        status.last_fallback_class,
        Some(ReplicaFallbackClass::ReadinessFailed)
    );
    assert_eq!(status.last_fallback_at_ms, Some(42));
    assert_eq!(status.fallback_count, 1);
    assert_eq!(status.last_selected_at_ms, Some(43));
    assert_eq!(status.last_selected_operation.as_deref(), Some("hydrate"));
    assert_eq!(status.selected_count, 1);
}

#[derive(Clone)]
struct ReadFailingInMemory {
    inner: Arc<InMemory>,
    fail_contains: String,
}

impl ReadFailingInMemory {
    fn new(fail_contains: &str) -> Self {
        Self {
            inner: Arc::new(InMemory::new()),
            fail_contains: fail_contains.to_owned(),
        }
    }

    fn injected_error() -> object_store::Error {
        object_store::Error::NotSupported {
            source: boxed_object_store_error("replica readiness probe unavailable"),
        }
    }
}

impl fmt::Debug for ReadFailingInMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadFailingInMemory")
            .field("fail_contains", &self.fail_contains)
            .finish()
    }
}

impl fmt::Display for ReadFailingInMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReadFailingInMemory")
    }
}

#[async_trait]
impl ObjectStore for ReadFailingInMemory {
    async fn put_opts(
        &self,
        location: &ObjectPath,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &ObjectPath,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &ObjectPath,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if location.as_ref().contains(&self.fail_contains) {
            return Err(Self::injected_error());
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<ObjectPath>>,
    ) -> BoxStream<'static, object_store::Result<ObjectPath>> {
        self.inner.delete_stream(locations)
    }

    fn list(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&ObjectPath>,
    ) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &ObjectPath,
        to: &ObjectPath,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

fn boxed_object_store_error(
    msg: &'static str,
) -> Box<dyn std::error::Error + Send + Sync + 'static> {
    Box::<dyn std::error::Error + Send + Sync>::from(msg)
}

fn test_replica() -> ReplicaConfig {
    ReplicaConfig {
        name: "west".to_owned(),
        provider: ReplicationProviderKind::S3,
        url: "s3://bucket".to_owned(),
        region: "us-west-2".to_owned(),
        backfill: false,
        read: true,
        rpo: ReplicationRpo::Standard,
    }
}

fn named_test_replica(name: &str) -> ReplicaConfig {
    ReplicaConfig {
        name: name.to_owned(),
        provider: ReplicationProviderKind::S3,
        url: format!("s3://bucket-{name}"),
        region: "us-west-2".to_owned(),
        backfill: false,
        read: true,
        rpo: ReplicationRpo::Standard,
    }
}

fn control_plane_status_for_cache_test(
    replica: &ReplicaConfig,
    backend_available: bool,
    checked_drift: bool,
    state: ControlPlaneCheckState,
) -> ControlPlaneStatus {
    ControlPlaneStatus {
        provider: replica.provider,
        replica_name: replica.name.clone(),
        primary: "crab://primary/org/repo".to_owned(),
        replica: replica.url.clone(),
        backend_available,
        checked_drift,
        checks: vec![ControlPlaneCheck {
            provider: replica.provider,
            code: "provider.test.replication".to_owned(),
            state,
            action: "check".to_owned(),
            target: replica.url.clone(),
            managed_resource_id: format!("crab:replica:{}:provider.test", replica.name),
            message: "test provider status".to_owned(),
            remediation: "repair provider drift".to_owned(),
            progress_percent: None,
        }],
    }
}

fn clear_replica_test_cache(replica: &ReplicaConfig) {
    let _ = std::fs::remove_dir_all(replica_cache_dir(replica, "org/repo"));
}

struct IsolatedReplicaCache {
    _guard: crate::test::git_repo::CacheDirGuard,
    _dir: tempfile::TempDir,
}

fn isolated_replica_cache() -> IsolatedReplicaCache {
    let dir = tempfile::tempdir().expect("tempdir for replica cache");
    let guard = crate::test::git_repo::CacheDirGuard::new(dir.path());
    IsolatedReplicaCache {
        _guard: guard,
        _dir: dir,
    }
}

fn test_readiness_cache(
    replica: &ReplicaConfig,
    repo_prefix: &str,
    generation: u64,
    primary_state_digest: &str,
    written_at_ms: u64,
) -> ReadinessCache {
    ReadinessCache {
        version: READINESS_CACHE_VERSION,
        replica_name: replica.name.clone(),
        provider: replica.provider,
        url: replica.url.clone(),
        region: replica.region.clone(),
        repo_prefix: repo_prefix.to_owned(),
        generation,
        primary_state_digest: primary_state_digest.to_owned(),
        written_at_ms,
    }
}

fn memory_store_with_layout(repo_prefix: &str) -> (Store, StoreLayout) {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), repo_prefix.to_owned());
    (store, router)
}

fn read_failing_memory_store_with_layout(
    repo_prefix: &str,
    fail_contains: &str,
) -> (Store, StoreLayout) {
    let store = Store::new(Arc::new(ReadFailingInMemory::new(fail_contains)));
    let router = StoreLayout::new(store.clone(), repo_prefix.to_owned());
    (store, router)
}

fn test_manifest(generation: u64) -> Manifest {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = generation;
    manifest.seal_git_validation();
    manifest
}

async fn write_test_manifest(store: &Store, router: &StoreLayout, manifest: &Manifest) {
    create_manifest(store, router, manifest)
        .await
        .expect("write test manifest");
}

#[tokio::test]
async fn readiness_rejects_primary_without_capsule_root() {
    for legacy_manifest in [true, false] {
        let (primary, primary_router) = memory_store_with_layout("org/repo");
        let (replica, replica_router) = memory_store_with_layout("org/repo");
        if legacy_manifest {
            for (store, router) in [(&primary, &primary_router), (&replica, &replica_router)] {
                write_test_manifest(store, router, &test_manifest(7)).await;
            }
        }
        let result = replica_readiness(
            &primary,
            &primary_router,
            &replica,
            &replica_router,
            &test_replica(),
            ReadinessCheckOptions::deep(),
        )
        .await;
        assert!(
            matches!(result, Err(CrabError::NotFound { ref path })
                if path == primary_router.capsule_root_path().as_ref()),
            "legacy_manifest={legacy_manifest}: {result:?}"
        );
    }
}

#[tokio::test]
async fn read_replica_validation_rejects_manifest_without_capsule_root() {
    let (store, router) = memory_store_with_layout("org/repo");
    write_test_manifest(&store, &router, &test_manifest(7)).await;

    assert!(matches!(
        validate_read_replica_store(&store, &router).await,
        Err(CrabError::NotFound { .. })
    ));
}

#[tokio::test]
async fn read_replica_validation_does_not_downgrade_a_corrupt_capsule_root() {
    let (store, router) = memory_store_with_layout("org/repo");
    write_test_manifest(&store, &router, &test_manifest(7)).await;
    store
        .put(
            &router.capsule_root_path(),
            Bytes::from_static(b"corrupt capsule root"),
        )
        .await
        .expect("write corrupt root fixture");

    assert!(validate_read_replica_store(&store, &router).await.is_err());
}

async fn write_capsule_generation(store: &Store, router: &StoreLayout, include_xorb: bool) {
    use crab_metadata::capsule_protocol::{
        CapsuleSection, CapsuleSectionKind, PointerCatalog, XorbCatalogEntry, XorbChunkEntry,
    };
    use crab_xet::xorb::{
        builder::{RunId, XorbBuilder},
        format::Chunk,
    };
    let base = initialize_capsule_repository(store, router).await;
    let chunk = Chunk::new(Bytes::from_static(b"replicated payload"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).unwrap();
    let xorb = builder.finalize().unwrap().pop().unwrap();
    let mut catalog = PointerCatalog::new();
    catalog
        .insert_xorb(
            xorb.hash.hex(),
            XorbCatalogEntry::new(
                xorb.bytes.len() as u64,
                blake3::hash(&xorb.bytes).to_hex().to_string(),
                vec![XorbChunkEntry::new(
                    chunk.hash.hex(),
                    chunk.data.len() as u32,
                )],
            ),
        )
        .unwrap();
    if include_xorb {
        store
            .put(&router.xorb_path(&xorb.hash), xorb.bytes)
            .await
            .unwrap();
    }
    let sections = vec![CapsuleSection::new(
        CapsuleSectionKind::CatalogDelta,
        catalog.encode_delta().unwrap(),
    )];
    publish_capsule_ref(store, router, base, sections).await;
}

#[tokio::test]
async fn read_resolver_uses_ready_replica_for_user_read_operations() {
    let _cache = isolated_replica_cache();
    for (operation, slug) in [
        ("clone:shard-sync", "clone"),
        ("fetch", "fetch"),
        ("hydrate", "hydrate"),
        ("mount", "mount"),
        ("sdk-read", "sdk-read"),
        ("smudge", "smudge"),
    ] {
        let (primary_store, primary_router) = memory_store_with_layout("org/repo");
        let (replica_store, replica_router) = memory_store_with_layout("org/repo");
        let replica = named_test_replica(&format!("ready-{slug}"));
        clear_replica_test_cache(&replica);
        let replicas = vec![replica.clone()];
        write_capsule_generation(&primary_store, &primary_router, true).await;
        write_capsule_generation(&replica_store, &replica_router, true).await;
        replica_store
            .put(
                &replica_router.repo_path("packs/replica-only"),
                Bytes::from_static(b"replica"),
            )
            .await
            .expect("write replica marker");

        let selection = select_read_store_with_replicas(
            primary_store,
            "org/repo",
            replicas.iter(),
            operation,
            ReadRoutingPolicy::PreferLocal,
            None,
            |_, _| Ok((replica_store.clone(), "org/repo".to_owned())),
        )
        .await
        .expect("select read store");

        assert_eq!(
            selection.source,
            ReadSource::Replica {
                name: replica.name.clone()
            }
        );
        let (marker, _etag) = selection
            .store
            .get_with_etag(&selection.router.repo_path("packs/replica-only"))
            .await
            .expect("read replica marker");
        assert_eq!(marker.as_ref(), b"replica");
    }
}

#[tokio::test]
async fn cdn_qualification_rejects_neighbor_replica_before_any_readiness_reads() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let approved = QualificationTarget {
        origin: "s3://qualification-bucket".into(),
        repository_prefix: "crab-cdn-qualification/current".into(),
        read: None,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let store = || {
        let count = Arc::clone(&reads);
        Store::from_storage(
            crab_storage::Store::new(Arc::new(InMemory::new()))
                .with_target_identity([1; 32])
                .with_native_cdn_origin(Some(approved.origin.clone()))
                .with_read_request_observer(Arc::new(move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                })),
        )
    };
    let candidates = [named_test_replica("neighbor")];
    let result = select_read_store_with_replicas(
        store(),
        &approved.repository_prefix,
        &candidates,
        "fetch",
        ReadRoutingPolicy::PreferLocal,
        Some(&approved),
        |_, _| Ok((store(), "crab-cdn-qualification/neighbor".into())),
    )
    .await;
    assert!(matches!(result, Err(CrabError::AuthFailed { .. })));
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn read_policy_can_force_primary_without_probe() {
    let _cache = isolated_replica_cache();
    for policy in [
        ReadRoutingPolicy::PreferPrimary,
        ReadRoutingPolicy::ReadDisabled,
    ] {
        let (primary_store, primary_router) = memory_store_with_layout("org/repo");
        let replica = named_test_replica("policy-primary");
        clear_replica_test_cache(&replica);
        let replicas = vec![replica];
        primary_store
            .put(
                &primary_router.repo_path("packs/primary-policy"),
                Bytes::from_static(b"primary"),
            )
            .await
            .expect("write primary marker");

        let selection = select_read_store_with_replicas(
            primary_store,
            "org/repo",
            replicas.iter(),
            "hydrate",
            policy,
            None,
            |_, _| panic!("primary policy must not build replica clients"),
        )
        .await
        .expect("select read store");

        assert_eq!(selection.source, ReadSource::Primary);
        let (marker, _etag) = selection
            .store
            .get_with_etag(&selection.router.repo_path("packs/primary-policy"))
            .await
            .expect("read primary marker");
        assert_eq!(marker.as_ref(), b"primary");
    }
}

#[tokio::test]
async fn read_policy_can_force_named_replica() {
    let _cache = isolated_replica_cache();
    let (primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (east_store, east_router) = memory_store_with_layout("org/repo");
    let (west_store, west_router) = memory_store_with_layout("org/repo");
    let east = named_test_replica("policy-east");
    let west = named_test_replica("policy-west");
    clear_replica_test_cache(&east);
    clear_replica_test_cache(&west);
    let replicas = vec![east.clone(), west.clone()];
    write_capsule_generation(&primary_store, &primary_router, true).await;
    write_capsule_generation(&east_store, &east_router, true).await;
    write_capsule_generation(&west_store, &west_router, true).await;
    east_store
        .put(
            &east_router.repo_path("packs/replica-policy"),
            Bytes::from_static(b"east"),
        )
        .await
        .expect("write east marker");
    west_store
        .put(
            &west_router.repo_path("packs/replica-policy"),
            Bytes::from_static(b"west"),
        )
        .await
        .expect("write west marker");

    let selection = select_read_store_with_replicas(
        primary_store,
        "org/repo",
        replicas.iter(),
        "fetch",
        ReadRoutingPolicy::ReplicaName(west.name.clone()),
        None,
        |replica, _| {
            if replica.name == east.name {
                Ok((east_store.clone(), "org/repo".to_owned()))
            } else {
                Ok((west_store.clone(), "org/repo".to_owned()))
            }
        },
    )
    .await
    .expect("select read store");

    assert_eq!(
        selection.source,
        ReadSource::Replica {
            name: west.name.clone()
        }
    );
    let (marker, _etag) = selection
        .store
        .get_with_etag(&selection.router.repo_path("packs/replica-policy"))
        .await
        .expect("read forced replica marker");
    assert_eq!(marker.as_ref(), b"west");
}

#[test]
fn read_policy_parses_operator_values() {
    assert_eq!(
        ReadRoutingPolicy::parse("prefer-local").unwrap(),
        ReadRoutingPolicy::PreferLocal
    );
    assert_eq!(
        ReadRoutingPolicy::parse("primary").unwrap(),
        ReadRoutingPolicy::PreferPrimary
    );
    assert_eq!(
        ReadRoutingPolicy::parse("disabled").unwrap(),
        ReadRoutingPolicy::ReadDisabled
    );
    assert_eq!(
        ReadRoutingPolicy::parse("replica:west").unwrap(),
        ReadRoutingPolicy::ReplicaName("west".into())
    );
}

#[test]
fn read_policy_env_adapter_preserves_env_key_for_parse_errors() {
    let error = read_routing_policy_from_env_value(Ok("replica:".into())).unwrap_err();

    match error {
        CrabError::Configuration { key, origin } => {
            assert_eq!(key, READ_ROUTING_POLICY_ENV);
            assert!(origin.contains("requires a replica name"));
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn direct_store_build_calls_are_classified() {
    let mut calls = direct_store_build_calls().expect("scan direct store builders");
    calls.sort();
    let mut expected = direct_store_classifications()
        .iter()
        .map(|classification| classification.call.to_owned())
        .collect::<Vec<_>>();
    expected.sort();

    for classification in direct_store_classifications() {
        assert!(
            !classification.reason.trim().is_empty(),
            "{} must explain why it bypasses StoreResolver read routing",
            classification.call
        );
        assert!(
            matches!(
                classification.class,
                "canonical-resolver"
                    | "primary-write-authority"
                    | "primary-maintenance"
                    | "primary-diagnostic"
                    | "domain-specific"
            ),
            "{} has unsupported direct-store classification {}",
            classification.call,
            classification.class
        );
    }

    assert_eq!(
        calls, expected,
        "new direct store construction must be routed through StoreResolver or classified with a primary-only/domain-specific reason"
    );
}

#[test]
fn cli_store_operations_are_classified() {
    let mut operations = cli_store_operations().expect("scan CLI store operations");
    operations.sort();
    operations.dedup();
    let mut expected = cli_store_operation_classifications()
        .iter()
        .map(|classification| classification.operation.to_owned())
        .collect::<Vec<_>>();
    expected.sort();

    for classification in cli_store_operation_classifications() {
        assert!(
            !classification.reason.trim().is_empty(),
            "{} must explain why it bypasses replica read routing",
            classification.operation
        );
        assert!(
            matches!(
                classification.class,
                "primary-maintenance" | "primary-diagnostic"
            ),
            "{} has unsupported CLI store classification {}",
            classification.operation,
            classification.class
        );
    }

    assert_eq!(
        operations, expected,
        "new create_cli_store operation must be classified as primary-bound or moved to StoreResolver"
    );
}

#[derive(Clone, Copy)]
struct DirectStoreClassification {
    call: &'static str,
    class: &'static str,
    reason: &'static str,
}

#[derive(Clone, Copy)]
struct CliStoreOperationClassification {
    operation: &'static str,
    class: &'static str,
    reason: &'static str,
}

fn direct_store_classifications() -> &'static [DirectStoreClassification] {
    &[
        DirectStoreClassification {
            call: "src/cmd/init.rs::initialize_remote_repository",
            class: "primary-write-authority",
            reason: "initialization must create the descriptor before repository validation can succeed",
        },
        DirectStoreClassification {
            call: "src/cmd/push.rs::run_push_once",
            class: "primary-write-authority",
            reason: "a direct push must pin the primary before reading its root, which write_store reads as it opens",
        },
        DirectStoreClassification {
            call: "src/cmd/push_stream.rs::run",
            class: "primary-write-authority",
            reason: "a streamed push must pin the primary before reading its root, which write_store reads as it opens",
        },
        DirectStoreClassification {
            call: "src/storage/resolver.rs::build_cloud_store",
            class: "domain-specific",
            reason: "raw import/export opens user-supplied source and target endpoints outside repository replica read routing",
        },
        DirectStoreClassification {
            call: "src/main.rs::create_cli_store",
            class: "primary-maintenance",
            reason: "bucket-level maintenance commands lack a repo read target and operate on primary storage state",
        },
    ]
}

fn cli_store_operation_classifications() -> &'static [CliStoreOperationClassification] {
    &[
        CliStoreOperationClassification {
            operation: "compact",
            class: "primary-maintenance",
            reason: "compaction rewrites remote storage layout state and must target primary storage",
        },
        CliStoreOperationClassification {
            operation: "gc",
            class: "primary-maintenance",
            reason: "garbage collection and registry deregistration delete primary-authority objects",
        },
    ]
}

fn direct_store_build_calls() -> std::io::Result<Vec<String>> {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    let mut files = Vec::new();
    collect_rust_sources(&src_dir, &mut files)?;

    let build_store_pattern = ["auth::", "build_", "store("].concat();
    let mut calls = Vec::new();
    for file in files {
        let body = std::fs::read_to_string(&file)?;
        let rel = file
            .strip_prefix(manifest_dir)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let mut function = String::from("<module>");
        for line in body.lines() {
            if let Some(name) = rust_function_name(line) {
                function = name;
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains(&build_store_pattern) {
                calls.push(format!("{rel}::{function}"));
            }
        }
    }
    Ok(calls)
}

fn cli_store_operations() -> std::io::Result<Vec<String>> {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let body = std::fs::read_to_string(manifest_dir.join("src/main.rs"))?;
    let mut operations = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || !trimmed.contains("create_cli_store(") {
            continue;
        }
        if let Some(operation) = quoted_argument(trimmed) {
            operations.push(operation);
        }
    }
    Ok(operations)
}

fn quoted_argument(line: &str) -> Option<String> {
    let first = line.find('"')?;
    let rest = &line[first + 1..];
    let second = rest.find('"')?;
    Some(rest[..second].to_owned())
}

fn collect_rust_sources(
    dir: &std::path::Path,
    files: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_rust_sources(&path, files)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    Ok(())
}

fn rust_function_name(line: &str) -> Option<String> {
    let index = line.find("fn ")?;
    let rest = &line[index + 3..];
    let name = rest
        .split(|ch: char| ch == '(' || ch == '<' || ch.is_whitespace())
        .next()
        .filter(|name| !name.is_empty())?;
    Some(name.to_owned())
}

#[tokio::test]
async fn read_resolver_falls_back_when_replica_catalog_precedes_payload_objects() {
    let _cache = isolated_replica_cache();
    for (operation, slug) in [
        ("clone:shard-sync", "clone"),
        ("fetch", "fetch"),
        ("hydrate", "hydrate"),
        ("mount", "mount"),
        ("sdk-read", "sdk-read"),
        ("smudge", "smudge"),
    ] {
        let (primary_store, primary_router) = memory_store_with_layout("org/repo");
        let (replica_store, replica_router) = memory_store_with_layout("org/repo");
        let replica = named_test_replica(&format!("delayed-{slug}"));
        clear_replica_test_cache(&replica);
        let replicas = vec![replica.clone()];
        write_capsule_generation(&primary_store, &primary_router, true).await;
        write_capsule_generation(&replica_store, &replica_router, false).await;
        primary_store
            .put(
                &primary_router.repo_path("packs/primary-only"),
                Bytes::from_static(b"primary"),
            )
            .await
            .expect("write primary marker");

        let selection = select_read_store_with_replicas(
            primary_store,
            "org/repo",
            replicas.iter(),
            operation,
            ReadRoutingPolicy::PreferLocal,
            None,
            |_, _| Ok((replica_store.clone(), "org/repo".to_owned())),
        )
        .await
        .expect("select read store");

        assert_eq!(selection.source, ReadSource::Primary);
        let (marker, _etag) = selection
            .store
            .get_with_etag(&selection.router.repo_path("packs/primary-only"))
            .await
            .expect("read primary marker");
        assert_eq!(marker.as_ref(), b"primary");
        let summary = read_replica_event_summary(&replica, "org/repo");
        assert_eq!(summary.fallback_count, 1);
        assert_eq!(summary.primary_fallback_bytes, 7);
        assert_eq!(summary.last_fallback_operation.as_deref(), Some(operation));
        assert_eq!(
            summary.last_fallback_class,
            Some(ReplicaFallbackClass::MissingObject)
        );
    }
}

#[tokio::test]
async fn read_resolver_falls_back_when_replica_client_auth_fails() {
    let _cache = isolated_replica_cache();
    for (operation, slug) in [
        ("clone:shard-sync", "clone"),
        ("fetch", "fetch"),
        ("hydrate", "hydrate"),
        ("mount", "mount"),
        ("sdk-read", "sdk-read"),
        ("smudge", "smudge"),
    ] {
        let (primary_store, primary_router) = memory_store_with_layout("org/repo");
        let replica = named_test_replica(&format!("auth-failed-{slug}"));
        clear_replica_test_cache(&replica);
        let replicas = vec![replica.clone()];
        primary_store
            .put(
                &primary_router.repo_path("packs/primary-auth-fallback"),
                Bytes::from_static(b"primary"),
            )
            .await
            .expect("write primary marker");

        let selection = select_read_store_with_replicas(
            primary_store,
            "org/repo",
            replicas.iter(),
            operation,
            ReadRoutingPolicy::PreferLocal,
            None,
            |replica, _| {
                Err(CrabError::AuthFailed {
                    path: replica.url.clone(),
                })
            },
        )
        .await
        .expect("select read store");

        assert_eq!(selection.source, ReadSource::Primary);
        let (marker, _etag) = selection
            .store
            .get_with_etag(&selection.router.repo_path("packs/primary-auth-fallback"))
            .await
            .expect("read primary marker");
        assert_eq!(marker.as_ref(), b"primary");
        let summary = read_replica_event_summary(&replica, "org/repo");
        assert_eq!(summary.fallback_count, 1);
        assert_eq!(summary.primary_fallback_bytes, 7);
        assert_eq!(summary.last_fallback_operation.as_deref(), Some(operation));
        assert_eq!(
            summary.last_fallback_class,
            Some(ReplicaFallbackClass::Auth)
        );
    }
}

#[tokio::test]
async fn read_resolver_falls_back_when_replica_readiness_probe_fails() {
    let _cache = isolated_replica_cache();
    for (operation, slug) in [
        ("clone:shard-sync", "clone"),
        ("fetch", "fetch"),
        ("hydrate", "hydrate"),
        ("mount", "mount"),
        ("sdk-read", "sdk-read"),
        ("smudge", "smudge"),
    ] {
        let (primary_store, primary_router) = memory_store_with_layout("org/repo");
        let fail_contains = "/xorbs/";
        let (replica_store, replica_router) =
            read_failing_memory_store_with_layout("org/repo", fail_contains);
        let replica = named_test_replica(&format!("probe-failed-{slug}"));
        clear_replica_test_cache(&replica);
        let replicas = vec![replica.clone()];
        write_capsule_generation(&primary_store, &primary_router, true).await;
        write_capsule_generation(&replica_store, &replica_router, true).await;
        primary_store
            .put(
                &primary_router.repo_path("packs/primary-probe-fallback"),
                Bytes::from_static(b"primary"),
            )
            .await
            .expect("write primary marker");

        let selection = select_read_store_with_replicas(
            primary_store,
            "org/repo",
            replicas.iter(),
            operation,
            ReadRoutingPolicy::PreferLocal,
            None,
            |_, _| Ok((replica_store.clone(), "org/repo".to_owned())),
        )
        .await
        .expect("select read store");

        assert_eq!(selection.source, ReadSource::Primary);
        let (marker, _etag) = selection
            .store
            .get_with_etag(&selection.router.repo_path("packs/primary-probe-fallback"))
            .await
            .expect("read primary marker");
        assert_eq!(marker.as_ref(), b"primary");
        let summary = read_replica_event_summary(&replica, "org/repo");
        assert_eq!(summary.fallback_count, 1);
        assert_eq!(summary.primary_fallback_bytes, 7);
        assert_eq!(summary.last_fallback_operation.as_deref(), Some(operation));
        assert_eq!(
            summary.last_fallback_class,
            Some(ReplicaFallbackClass::ReadinessFailed)
        );
    }
}

#[test]
fn gcs_fast_plan_sets_turbo_rpo() {
    let plan = setup_plan(
        ReplicationProviderKind::Gcs,
        "crab://primary/repo",
        "gs://replica/repo",
        "us",
        ReplicationRpo::Fast,
        false,
    );
    assert!(
        plan.actions
            .iter()
            .any(|action| action.description.contains("ASYNC_TURBO"))
    );
}

#[test]
fn azure_plan_requires_change_feed_and_versioning() {
    let plan = setup_plan(
        ReplicationProviderKind::Azure,
        "crab://primary/repo",
        "azure://replica/repo",
        "westus2",
        ReplicationRpo::Standard,
        false,
    );
    assert!(
        plan.actions
            .iter()
            .any(|action| action.description.contains("change feed"))
    );
    assert!(
        plan.actions
            .iter()
            .any(|action| action.description.contains("versioning"))
    );
}

fn capsule_layout(
    store: &Store,
    router: &StoreLayout,
) -> crab_storage::StoreLayout<crab_storage::Store> {
    crab_storage::StoreLayout::with_global_prefix(
        store.as_storage().clone(),
        router.repo_prefix().to_owned(),
        router.global_prefix().to_owned(),
    )
}

async fn initialize_capsule_repository(
    store: &Store,
    router: &StoreLayout,
) -> crab_write::capsule_protocol::RootSnapshot {
    crab_write::capsule_protocol::initialize(
        &capsule_layout(store, router),
        &"1".repeat(64),
        "refs/heads/main",
    )
    .await
    .expect("initialize capsule repository")
}

async fn publish_capsule_ref(
    store: &Store,
    router: &StoreLayout,
    base: crab_write::capsule_protocol::RootSnapshot,
    sections: Vec<crab_metadata::capsule_protocol::CapsuleSection>,
) {
    let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
        base.record().digest(),
        &"3".repeat(64),
        vec![crab_metadata::capsule_protocol::CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .expect("build capsule transaction");
    let capsule =
        crab_metadata::capsule_protocol::Capsule::build(&transaction, Vec::new(), sections)
            .expect("build capsule");
    crab_write::capsule_protocol::publish(
        &capsule_layout(store, router),
        base,
        &transaction,
        capsule,
    )
    .await
    .expect("publish capsule ref");
}

#[tokio::test]
async fn readiness_accepts_an_exact_capsule_view() {
    let (primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (replica_store, replica_router) = memory_store_with_layout("org/repo");
    let primary_root = initialize_capsule_repository(&primary_store, &primary_router).await;
    let replica_root = initialize_capsule_repository(&replica_store, &replica_router).await;
    publish_capsule_ref(&primary_store, &primary_router, primary_root, Vec::new()).await;
    publish_capsule_ref(&replica_store, &replica_router, replica_root, Vec::new()).await;

    let status = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &test_replica(),
        ReadinessCheckOptions::deep(),
    )
    .await
    .expect("readiness check");

    assert!(status.ready, "{status:?}");
    assert_eq!(status.lag_generations, Some(0));
}

#[tokio::test]
async fn readiness_cache_changes_with_per_ref_capsule_state() {
    let _cache = isolated_replica_cache();
    let (primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (replica_store, replica_router) = memory_store_with_layout("org/repo");
    let replica = named_test_replica("capsule-state-cache");
    clear_replica_test_cache(&replica);
    let primary_root = initialize_capsule_repository(&primary_store, &primary_router).await;
    initialize_capsule_repository(&replica_store, &replica_router).await;
    let initial = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::default(),
    )
    .await
    .expect("initial readiness check");
    assert!(initial.ready);

    let cached = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::default(),
    )
    .await
    .expect("cached readiness check");
    assert!(cached.ready);
    assert!(cached.readiness_cache_hit);

    publish_capsule_ref(&primary_store, &primary_router, primary_root, Vec::new()).await;
    let changed = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::default(),
    )
    .await
    .expect("changed readiness check");

    assert!(!changed.ready);
    assert!(!changed.readiness_cache_hit);
    assert!(
        changed
            .last_fallback_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("differs from primary"))
    );
}

#[tokio::test]
async fn cached_readiness_rechecks_the_authenticated_replica_view() {
    let _cache = isolated_replica_cache();
    let (primary_store, primary_router) = memory_store_with_layout("org/repo");
    let (replica_store, replica_router) = memory_store_with_layout("org/repo");
    let replica = named_test_replica("capsule-deep-cache");
    clear_replica_test_cache(&replica);
    initialize_capsule_repository(&primary_store, &primary_router).await;
    let replica_root = initialize_capsule_repository(&replica_store, &replica_router).await;
    let initial = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::default(),
    )
    .await
    .expect("initial readiness check");
    assert!(initial.ready);

    publish_capsule_ref(&replica_store, &replica_router, replica_root, Vec::new()).await;
    let cached = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::default(),
    )
    .await
    .expect("cached readiness check");
    assert!(!cached.ready);
    assert!(!cached.readiness_cache_hit);

    let deep = replica_readiness(
        &primary_store,
        &primary_router,
        &replica_store,
        &replica_router,
        &replica,
        ReadinessCheckOptions::deep(),
    )
    .await
    .expect("deep readiness check");
    assert!(!deep.ready);
    assert!(!deep.readiness_cache_hit);
}
