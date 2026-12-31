use super::*;
use crab_coordination::error::CoordinationError;

const ENTERPRISE_EVIDENCE_RUN_ID: &str = "replica-live-123456789-1";

struct VerifiedCoordinatorBackend {
    provider: ManagedCoordinatorProvider,
}

impl VerifiedCoordinatorBackend {
    fn new(provider: ManagedCoordinatorProvider) -> Self {
        Self { provider }
    }
}

#[async_trait::async_trait]
impl CoordinatorControlPlaneBackend for VerifiedCoordinatorBackend {
    fn provider(&self) -> ManagedCoordinatorProvider {
        self.provider
    }

    async fn apply(
        &self,
        plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorApplyStatus> {
        Ok(CoordinatorApplyStatus {
            provider: plan.provider,
            applied: true,
            checked_drift: true,
            actions: plan
                .requests
                .iter()
                .map(|request| request.action.clone())
                .collect(),
            message: format!("{} coordinator resources applied", plan.provider.as_str()),
        })
    }

    async fn status(
        &self,
        plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorControlPlaneStatus> {
        Ok(CoordinatorControlPlaneStatus {
            provider: plan.provider,
            name: plan.name.clone(),
            url: plan.url.clone(),
            region: plan.region.clone(),
            failover_regions: plan.failover_regions.clone(),
            backend_available: true,
            checked_drift: true,
            checks: plan
                .requests
                .iter()
                .map(
                    |request| crab_coordination::write_coordinator::CoordinatorControlPlaneCheck {
                        provider: request.provider,
                        code: format!(
                            "coordinator.{}.{}.verified",
                            request.provider.as_str(),
                            request.action.replace(':', "-")
                        ),
                        state: CoordinatorCheckState::Verified,
                        action: request.action.clone(),
                        target: request.target.clone(),
                        managed_resource_id: request.managed_resource_id.clone(),
                        message: "verified by test backend".to_owned(),
                        remediation: "no action required".to_owned(),
                    },
                )
                .collect(),
        })
    }

    async fn remove(
        &self,
        plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorApplyStatus> {
        Ok(CoordinatorApplyStatus {
            provider: plan.provider,
            applied: true,
            checked_drift: true,
            actions: plan
                .requests
                .iter()
                .map(|request| format!("remove:{}", request.action))
                .collect(),
            message: format!("{} coordinator resources removed", plan.provider.as_str()),
        })
    }
}

struct FailingCoordinatorBackend {
    provider: ManagedCoordinatorProvider,
    message: String,
}

impl FailingCoordinatorBackend {
    fn new(provider: ManagedCoordinatorProvider, message: &str) -> Self {
        Self {
            provider,
            message: message.to_owned(),
        }
    }

    fn error(&self, action: &str) -> CoordinationError {
        CoordinationError::Configuration {
            key: format!("replication.coordinator.{action}"),
            origin: self.message.clone(),
        }
    }
}

#[async_trait::async_trait]
impl CoordinatorControlPlaneBackend for FailingCoordinatorBackend {
    fn provider(&self) -> ManagedCoordinatorProvider {
        self.provider
    }

    async fn apply(
        &self,
        _plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorApplyStatus> {
        Err(self.error("apply"))
    }

    async fn status(
        &self,
        _plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorControlPlaneStatus> {
        Err(self.error("status"))
    }

    async fn remove(
        &self,
        _plan: &CoordinatorControlPlanePlan,
    ) -> crab_coordination::Result<CoordinatorApplyStatus> {
        Err(self.error("remove"))
    }
}

struct SingleCoordinatorBackend<'a> {
    backend: &'a dyn CoordinatorControlPlaneBackend,
}

impl CoordinatorBackendResolver for SingleCoordinatorBackend<'_> {
    fn backend_for(
        &self,
        provider: ManagedCoordinatorProvider,
    ) -> Option<&dyn CoordinatorControlPlaneBackend> {
        if self.backend.provider() == provider {
            Some(self.backend)
        } else {
            None
        }
    }
}

fn configured_replica(read: bool) -> ReplicaConfig {
    ReplicaConfig {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        backfill: false,
        read,
        rpo: ReplicationRpo::Standard,
    }
}

fn configured_write_replica(read: bool) -> ReplicaConfig {
    ReplicaConfig {
        url: "crab://replica/org/repo".into(),
        ..configured_replica(read)
    }
}

fn replica_status(ready: bool) -> ReplicaStatus {
    ReplicaStatus {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        backfill_required: false,
        read_enabled: true,
        primary_generation: Some(7),
        replica_generation: Some(6),
        ready,
        lag_generations: Some(1),
        last_fallback_reason: Some("replica manifest is stale".into()),
        last_fallback_class: Some(ReplicaFallbackClass::StaleManifest),
        last_fallback_at_ms: Some(123),
        last_fallback_operation: Some("clone".into()),
        fallback_count: 2,
        primary_fallback_bytes: 1024,
        last_selected_at_ms: Some(111),
        last_selected_operation: Some("fetch".into()),
        selected_count: 3,
        readiness_cache_hit: true,
        readiness_cache_age_ms: Some(42),
        readiness_check_latency_ms: Some(17),
        readiness_object_probe_count: 5,
        readiness_object_read_count: 2,
    }
}

async fn control_plane_status() -> ControlPlaneStatus {
    control_plane_statuses(
        Some("crab://primary/org/repo"),
        Some(&crate::replication::ReplicationConfig {
            primary: Some("crab://primary/org/repo".into()),
            replicas: vec![configured_replica(true)],
            ..Default::default()
        }),
    )
    .await
    .into_iter()
    .next()
    .unwrap()
}

fn doctor_payload_for_test() -> DoctorPayload {
    let replicas = vec![replica_status(false)];
    let health = vec![replica_health_for(
        "west",
        ReplicaHealthState::Lagging,
        "replica is behind the primary",
    )];
    DoctorPayload {
        primary: Some("crab://primary/org/repo".into()),
        deep: true,
        replicas,
        health,
        backfill: Vec::new(),
        control_plane: Vec::new(),
        coordinator: None,
        coordinator_health: None,
        active_active: active_active_status(None),
        findings: vec![DoctorFinding {
            code: "replica.unready".into(),
            severity: DoctorSeverity::Error,
            message: "replica west is not ready".into(),
            replica: Some("west".into()),
            remediation: Some("run crab replica verify --deep --name west".into()),
        }],
        fix_plan: vec![DoctorFixAction {
            code: "replica.unready".into(),
            severity: DoctorSeverity::Error,
            replica: Some("west".into()),
            description: "verify every referenced object before read cutover".into(),
            command: Some("crab replica verify --deep --name west".into()),
            cost_hints: Vec::new(),
            risk_hints: Vec::new(),
            destructive: false,
        }],
    }
}

fn verified_control_plane_status() -> ControlPlaneStatus {
    ControlPlaneStatus {
        provider: ReplicationProviderKind::S3,
        replica_name: "west".into(),
        primary: "crab://primary/org/repo".into(),
        replica: "s3://replica/org/repo".into(),
        backend_available: true,
        checked_drift: true,
        checks: vec![provider_check(
            "provider.s3.replication-rule",
            ControlPlaneCheckState::Verified,
        )],
    }
}

fn provider_check(code: &str, state: ControlPlaneCheckState) -> ControlPlaneCheck {
    ControlPlaneCheck {
        provider: ReplicationProviderKind::S3,
        code: code.into(),
        state,
        action: "check".into(),
        target: "s3://replica/org/repo".into(),
        managed_resource_id: format!("crab:replica:west:{code}"),
        message: format!("{code} is {}", state.as_str()),
        remediation: "repair provider resource".into(),
        progress_percent: None,
    }
}

fn backfill_replica() -> ReplicaConfig {
    ReplicaConfig {
        backfill: true,
        ..configured_replica(false)
    }
}

fn active_active_replication() -> crate::replication::ReplicationConfig {
    crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        mode: ReplicationMode::ActiveActive,
        coordinator: Some(ReplicationCoordinatorConfig {
            kind: ReplicationCoordinatorKind::Managed,
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
            consistency: ReplicationCoordinatorConsistency::Linearizable,
        }),
        writers: vec![WriterConfig {
            name: "east".into(),
            url: "crab://primary/org/repo".into(),
            region: "us-east-1".into(),
            enabled: true,
        }],
        replicas: Vec::new(),
    }
}

fn certified_replica_status() -> ReplicaStatus {
    ReplicaStatus {
        primary_generation: Some(7),
        replica_generation: Some(7),
        lag_generations: Some(0),
        last_fallback_reason: None,
        last_fallback_class: None,
        last_fallback_at_ms: None,
        last_fallback_operation: None,
        fallback_count: 0,
        primary_fallback_bytes: 0,
        readiness_cache_hit: false,
        readiness_cache_age_ms: None,
        ..replica_status(true)
    }
}

fn certified_backfill_status() -> BackfillReplicaStatus {
    BackfillReplicaStatus {
        name: "west".into(),
        provider: ReplicationProviderKind::S3,
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        required: false,
        read_enabled: true,
        state: BackfillState::NotRequired,
        blocks_read_enable: false,
        progress_percent: None,
        check_code: None,
        message: "replica was not added with --backfill".to_owned(),
        remediation: None,
    }
}

fn coordinator_health_with_summary(
    state_bytes: usize,
    max_state_bytes: Option<usize>,
    completed_operation_count: usize,
    max_completed_operations: usize,
) -> CoordinatorHealth {
    CoordinatorHealth {
        healthy: true,
        epoch: 7,
        linearizable: true,
        reason: None,
        state_summary: Some(
            crab_coordination::write_coordinator::CoordinatorStateSummary {
                transaction_count: 0,
                completed_operation_count,
                max_completed_operations,
                state_bytes,
                max_state_bytes,
            },
        ),
    }
}

fn certified_doctor_payload() -> DoctorPayload {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    DoctorPayload {
        primary: Some("crab://primary/org/repo".into()),
        deep: true,
        replicas: vec![certified_replica_status()],
        health: vec![replica_health_for(
            "west",
            ReplicaHealthState::Ready,
            "replica is read-enabled and manifest-referenced objects are ready",
        )],
        backfill: vec![certified_backfill_status()],
        control_plane: vec![verified_control_plane_status()],
        coordinator: None,
        coordinator_health: None,
        active_active: active_active_status(Some(&replication)),
        findings: Vec::new(),
        fix_plan: Vec::new(),
    }
}

fn certified_active_active_doctor_payload() -> DoctorPayload {
    DoctorPayload {
        primary: Some("crab://primary/org/repo".into()),
        deep: true,
        replicas: Vec::new(),
        health: Vec::new(),
        backfill: Vec::new(),
        control_plane: Vec::new(),
        coordinator: Some(CoordinatorControlPlaneStatus {
            provider: ManagedCoordinatorProvider::DynamoDb,
            name: "crab-coordinator".into(),
            url: "dynamodb://crab-coordinator".into(),
            region: "us-east-1".into(),
            failover_regions: vec!["us-west-2".into()],
            backend_available: true,
            checked_drift: true,
            checks: vec![CoordinatorControlPlaneCheck {
                provider: ManagedCoordinatorProvider::DynamoDb,
                code: "coordinator.dynamodb.global-table".into(),
                state: CoordinatorCheckState::Verified,
                action: "create-global-table".into(),
                target: "dynamodb://crab-coordinator".into(),
                managed_resource_id: "crab-coordinator-global-table".into(),
                message: "DynamoDB coordinator is verified".into(),
                remediation: "no action required".into(),
            }],
        }),
        coordinator_health: Some(coordinator_health_with_summary(1_024, Some(16_384), 4, 512)),
        active_active: ActiveActiveStatus {
            mode: ReplicationMode::ActiveActive,
            coordinator_configured: true,
            coordinator_ready: true,
            writes_enabled: true,
            enabled_writers: 2,
            reason: None,
        },
        findings: vec![DoctorFinding {
            code: "replica.none_configured".into(),
            severity: DoctorSeverity::Warning,
            message: "no read replicas are configured".into(),
            replica: None,
            remediation: Some("add a read replica when certifying read routing".into()),
        }],
        fix_plan: Vec::new(),
    }
}

fn verified_enterprise_evidence_payload() -> CertificationEvidencePayload {
    CertificationEvidencePayload {
        directory: "replica-live-evidence/customer-a".into(),
        verified: true,
        require_redacted: true,
        profile: EvidenceVerifyProfile::Enterprise,
        summary: EvidenceVerifySummary {
            files_seen: 64,
            files_verified: 64,
            files_failed: 0,
            control_plane_evidence: 30,
            smoke_evidence: 34,
            redacted: 64,
            unredacted: 0,
        },
        gates: vec![EvidenceVerifyGate {
            code: "enterprise-retained-proof".into(),
            state: CertificationGateState::Passed,
            message: "retained enterprise evidence verified".into(),
            labels: Vec::new(),
            remediation: None,
        }],
    }
}

fn certify_args(evidence_dir: &Path, expected_run_id: Option<&str>) -> CertifyArgs {
    CertifyArgs {
        profile: CertificationProfileArg::Enterprise,
        evidence_dir: Some(evidence_dir.to_path_buf()),
        expected_run_id: expected_run_id.map(str::to_owned),
        output: None,
        redact: false,
        json: false,
    }
}

fn finding_with_code<'a>(findings: &'a [DoctorFinding], code: &str) -> &'a DoctorFinding {
    findings
        .iter()
        .find(|finding| finding.code == code)
        .unwrap_or_else(|| panic!("missing finding code {code} in {findings:?}"))
}

fn add_args(path: &str) -> AddArgs {
    AddArgs {
        name: "west".into(),
        provider: ProviderArg::S3,
        primary: "crab://primary/org/repo".into(),
        replica: path.into(),
        region: "us-west-2".into(),
        backfill: false,
        rpo: RpoArg::Standard,
        dry_run: false,
        apply: false,
        json: false,
    }
}

fn status_args() -> StatusArgs {
    StatusArgs {
        deep: false,
        watch: false,
        interval: DEFAULT_STATUS_WATCH_INTERVAL_SECS,
        json: false,
        jsonl: false,
        prometheus: false,
    }
}

fn repair_args() -> RepairArgs {
    RepairArgs {
        from_coordinator: true,
        dry_run: false,
        service_template: None,
        service_name: "crab-replica-repair".into(),
        working_directory: None,
        container_image: "ghcr.io/crab-build/crab:latest".into(),
        output: None,
        watch: false,
        interval: DEFAULT_REPAIR_WATCH_INTERVAL_SECS,
        samples: None,
        json: false,
        jsonl: false,
    }
}

fn replica_health_for(name: &str, state: ReplicaHealthState, reason: &str) -> ReplicaHealth {
    ReplicaHealth {
        name: name.into(),
        provider: ReplicationProviderKind::S3,
        region: "us-west-2".into(),
        state,
        reason: reason.into(),
    }
}

#[test]
fn status_watch_rejects_invalid_output_modes_and_interval() {
    let mut args = status_args();
    args.watch = true;
    args.json = true;
    assert!(validate_status_args(&args).is_err());

    let mut args = status_args();
    args.watch = true;
    args.prometheus = true;
    assert!(validate_status_args(&args).is_err());

    let mut args = status_args();
    args.interval = 0;
    assert!(validate_status_args(&args).is_err());
}

#[test]
fn diagnostics_payload_preserves_doctor_evidence() {
    let payload = diagnostics_payload_from_doctor(doctor_payload_for_test(), true);

    assert_eq!(
        payload.status.primary.as_deref(),
        Some("crab://primary/org/repo")
    );
    assert!(payload.deep);
    assert!(payload.fix_plan_included);
    assert_eq!(payload.status.replicas.len(), 1);
    assert_eq!(payload.status.health[0].state, ReplicaHealthState::Lagging);
    assert_eq!(payload.findings[0].code, "replica.unready");
    assert_eq!(
        payload.fix_plan[0].command.as_deref(),
        Some("crab replica verify --deep --name west")
    );
}

#[test]
fn certification_payload_passes_with_verified_live_evidence() {
    let payload = certification_payload_from_doctor(
        certified_doctor_payload(),
        CertificationProfileArg::Enterprise,
        Some(verified_enterprise_evidence_payload()),
    );

    assert!(payload.certified);
    assert_eq!(payload.profile, CertificationProfileArg::Enterprise);
    assert!(
        payload
            .evidence
            .as_ref()
            .is_some_and(|evidence| evidence.verified)
    );
    assert!(!payload.redacted);
    assert!(
        payload
            .gates
            .iter()
            .all(|gate| gate.state == CertificationGateState::Passed)
    );
}

#[test]
fn enterprise_certification_requires_retained_live_evidence() {
    let payload = certification_payload_from_doctor(
        certified_doctor_payload(),
        CertificationProfileArg::Enterprise,
        None,
    );

    assert!(!payload.certified);
    assert_eq!(
        certification_gate_state(&payload, "certification.retained-evidence"),
        CertificationGateState::Failed
    );
}

#[test]
fn certification_evidence_requires_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let err = certification_evidence_payload(&certify_args(tmp.path(), None)).unwrap_err();

    assert!(
        err.to_string()
            .contains("enterprise certification requires --expected-run-id")
    );
}

#[test]
fn certification_evidence_accepts_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload =
        certification_evidence_payload(&certify_args(tmp.path(), Some(ENTERPRISE_EVIDENCE_RUN_ID)))
            .unwrap()
            .unwrap();

    assert!(payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id" && gate.state == CertificationGateState::Passed
    }));
}

#[test]
fn certification_evidence_rejects_unexpected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload =
        certification_evidence_payload(&certify_args(tmp.path(), Some("replica-live-12345-2")))
            .unwrap()
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id" && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn certification_evidence_rejects_malformed_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = certification_evidence_payload(&certify_args(tmp.path(), Some("test-live-run")))
        .unwrap()
        .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id"
            && gate.state == CertificationGateState::Failed
            && gate.labels.contains(&"malformed:test-live-run".to_owned())
    }));
}

#[test]
fn certification_payload_fails_on_cached_unverified_provider_evidence() {
    let mut doctor = certified_doctor_payload();
    doctor.replicas[0].readiness_cache_hit = true;
    doctor.control_plane[0].checks[0].state = ControlPlaneCheckState::Unknown;
    doctor.findings.push(DoctorFinding {
        code: "replica.cache_hit_unverified".into(),
        severity: DoctorSeverity::Warning,
        message: "replica readiness came from cache".into(),
        replica: Some("west".into()),
        remediation: Some("rerun deep doctor".into()),
    });

    let payload = certification_payload_from_doctor(
        doctor,
        CertificationProfileArg::Enterprise,
        Some(verified_enterprise_evidence_payload()),
    );

    assert!(!payload.certified);
    assert_eq!(
        certification_gate_state(&payload, "certification.deep-proof"),
        CertificationGateState::Failed
    );
    assert_eq!(
        certification_gate_state(&payload, "certification.provider-control-plane"),
        CertificationGateState::Failed
    );
    assert_eq!(
        certification_gate_state(&payload, "certification.doctor-findings"),
        CertificationGateState::Failed
    );
}

#[test]
fn active_active_certification_profile_allows_writer_only_smoke() {
    let payload = certification_payload_from_doctor(
        certified_active_active_doctor_payload(),
        CertificationProfileArg::ActiveActive,
        None,
    );

    assert!(payload.certified);
    assert!(
        payload
            .gates
            .iter()
            .all(|gate| gate.code != "certification.replica-inventory")
    );
    assert_eq!(
        certification_gate_state(&payload, "certification.active-active"),
        CertificationGateState::Passed
    );
    assert_eq!(
        certification_gate_state(&payload, "certification.doctor-findings"),
        CertificationGateState::Passed
    );
}

#[test]
fn active_active_certification_blocks_critical_coordinator_state_pressure() {
    let mut doctor = certified_active_active_doctor_payload();
    doctor.coordinator_health = Some(coordinator_health_with_summary(950, Some(1_000), 1, 512));

    let payload =
        certification_payload_from_doctor(doctor, CertificationProfileArg::ActiveActive, None);

    assert!(!payload.certified);
    assert_eq!(
        certification_gate_state(&payload, "certification.coordinator-state"),
        CertificationGateState::Failed
    );
}

#[test]
fn active_active_certification_allows_noncritical_coordinator_pressure_warning() {
    let mut doctor = certified_active_active_doctor_payload();
    doctor.coordinator_health = Some(coordinator_health_with_summary(800, Some(1_000), 80, 100));
    doctor.findings.extend([
        DoctorFinding {
            code: "coordinator.state_size_high".into(),
            severity: DoctorSeverity::Warning,
            message: "coordinator state is high".into(),
            replica: None,
            remediation: None,
        },
        DoctorFinding {
            code: "coordinator.completed_operations_high".into(),
            severity: DoctorSeverity::Warning,
            message: "coordinator replay cache is high".into(),
            replica: None,
            remediation: None,
        },
    ]);

    let payload =
        certification_payload_from_doctor(doctor, CertificationProfileArg::ActiveActive, None);

    assert!(payload.certified);
    assert_eq!(
        certification_gate_state(&payload, "certification.coordinator-state"),
        CertificationGateState::Passed
    );
    assert_eq!(
        certification_gate_state(&payload, "certification.doctor-findings"),
        CertificationGateState::Passed
    );
}

#[test]
fn evidence_verify_accepts_redacted_control_plane_and_smoke_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-control-plane.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "coordinator-status",
            "provider": "dynamodb",
            "redacted": true,
            "args": ["replica", "coordinator", "status", "--json"],
            "result": coordinator_status_result()
        }),
    );
    std::fs::create_dir_all(tmp.path().join("smoke")).unwrap();
    write_json(
        &tmp.path().join("smoke").join("002-smoke.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 2,
            "label": "active-active-certification",
            "coordinator_provider": "dynamodb",
            "redacted": true,
            "cwd": "writer-a",
            "args": ["replica", "certify", "--json"],
            "result": {
                "schema": "replica.certification",
                "data": {
                    "certified": true,
                    "deep": true,
                    "profile": "active-active",
                    "gates": [
                        {
                            "code": "certification.active-active",
                            "state": "passed",
                            "message": "active-active write admission is healthy"
                        },
                        {
                            "code": "certification.doctor-findings",
                            "state": "passed",
                            "message": "doctor has no blocking findings"
                        }
                    ],
                    "coordinator": {
                        "provider": "dynamodb"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(payload.verified);
    assert_eq!(payload.profile, EvidenceVerifyProfile::Artifacts);
    assert_eq!(payload.summary.files_seen, 2);
    assert_eq!(payload.summary.files_verified, 2);
    assert_eq!(payload.summary.control_plane_evidence, 1);
    assert_eq!(payload.summary.smoke_evidence, 1);
    assert_eq!(payload.summary.redacted, 2);
    assert_eq!(payload.files[0].state, EvidenceFileState::Verified);
    assert_eq!(payload.files[1].path, "smoke/002-smoke.json");
}

#[test]
fn evidence_verify_rejects_unredacted_artifacts_when_required() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-control-plane.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "coordinator-status",
            "provider": "dynamodb",
            "redacted": false,
            "args": ["replica", "coordinator", "status", "--json"],
            "result": coordinator_status_result()
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_seen, 1);
    assert_eq!(payload.summary.files_failed, 1);
    assert_eq!(payload.summary.unredacted, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("not redacted"))
    );
}

#[test]
fn evidence_verify_rejects_redacted_artifact_with_aws_access_key_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "storage-status");
    let entry = evidence_path_for_label(tmp.path(), "storage-status");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["redacted"] = serde_json::json!(true);
    value["result"]["audit_note"] =
        serde_json::json!("captured request id AKIAABCDEFGHIJKLMNOP before upload");
    write_json(&entry, value);

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("$.result.audit_note") && error.contains("aws-access-key-id")
    }));
}

#[test]
fn evidence_verify_rejects_redacted_artifact_with_sensitive_key_value() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "storage-status");
    let entry = evidence_path_for_label(tmp.path(), "storage-status");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["redacted"] = serde_json::json!(true);
    value["result"]["AWS_SECRET_ACCESS_KEY"] = serde_json::json!("not-redacted");
    write_json(&entry, value);

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("$.result.AWS_SECRET_ACCESS_KEY") && error.contains("aws-secret-access-key")
    }));
}

#[test]
fn evidence_verify_rejects_redacted_provider_log_with_signed_url() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example/s3-provider-log.json?X-Amz-Signature=abc123",
    );
    set_all_evidence_redacted(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("$.result.data.artifact_ref") && error.contains("aws-signed-url")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_bucket_only_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "s3://provider-log-bucket",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_query_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example/s3-provider-log.json?download=1",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_prefix_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "s3://provider-log-bucket/logs/",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_empty_segment_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example//s3-provider-log.json",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_parent_segment_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example/logs/../s3-provider-log.json",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_redacted_provider_log_local_artifact_with_secret() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("s3-provider-log.txt"),
        "request captured AKIAABCDEFGHIJKLMNOP before upload\n",
    )
    .unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "s3-provider-log.txt",
    );
    set_evidence_redacted_for_label(tmp.path(), STORAGE_PROVIDER_LOG_LABEL);

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("referenced local artifact s3-provider-log.txt")
            && error.contains("aws-access-key-id")
    }));
}

#[test]
fn evidence_verify_rejects_provider_log_with_dot_segment_local_artifact_ref() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("s3-provider-log.txt"),
        "{\"provider\":\"s3\"}",
    )
    .unwrap();
    write_control_plane_evidence_with_provider(tmp.path(), STORAGE_PROVIDER_LOG_LABEL, "s3");
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "./s3-provider-log.txt",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref")
            && error.contains("relative artifact inside the evidence directory")
    }));
}

#[test]
fn evidence_verify_rejects_redacted_repair_worker_local_artifact_with_secret() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("deployment-proof.txt"),
        "Authorization: Bearer not-redacted\n",
    )
    .unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "systemd",
        "deployment-proof.txt",
    );
    set_evidence_redacted_for_label(tmp.path(), "repair-worker-deployment");

    let payload =
        evidence_verify_payload(tmp.path(), true, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("referenced local artifact deployment-proof.txt")
            && error.contains("bearer-token")
    }));
}

#[test]
fn evidence_verify_rejects_empty_directory() {
    let tmp = tempfile::tempdir().unwrap();

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_seen, 0);
    assert_eq!(payload.summary.files_failed, 1);
    assert_eq!(payload.files[0].path, ".");
}

#[test]
fn evidence_verify_rejects_control_plane_evidence_without_provider_identity() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-coordinator-status.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "coordinator-status",
            "redacted": false,
            "args": ["replica", "coordinator", "status", "--json"],
            "result": coordinator_status_result()
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing coordinator provider"))
    );
}

#[test]
fn evidence_verify_rejects_storage_evidence_with_mismatched_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-storage-status.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "storage-status",
            "provider": "s3",
            "redacted": false,
            "args": ["replica", "status", "--json"],
            "result": {
                "provider": "gcs",
                "backend_available": true,
                "checked_drift": true,
                "checks": [control_plane_check_result("gcs", "storage.replication")]
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("storage provider s3 does not match provider=gcs"))
    );
}

#[test]
fn evidence_verify_rejects_control_plane_status_with_drifted_check() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-storage-status.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "storage-status",
            "provider": "s3",
            "redacted": false,
            "args": ["replica", "status", "--json"],
            "result": {
                "provider": "s3",
                "backend_available": true,
                "checked_drift": true,
                "checks": [{
                    "code": "storage.replication",
                    "state": "drifted",
                    "target": "s3://replica/org/repo",
                    "managed_resource_id": "crab:s3:storage.replication"
                }]
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("non-verified control-plane check state drifted"))
    );
}

#[test]
fn evidence_verify_rejects_control_plane_status_without_check_identity() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-coordinator-status.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "coordinator-status",
            "provider": "dynamodb",
            "redacted": false,
            "args": ["replica", "coordinator", "status", "--json"],
            "result": {
                "schema": "replica.coordinator.status",
                "data": {
                    "status": {
                        "provider": "dynamodb",
                        "backend_available": true,
                        "checked_drift": true,
                        "checks": [{"state": "verified"}]
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("control-plane check 0 is missing code"))
    );
}

#[test]
fn evidence_verify_rejects_coordinator_evidence_with_mismatched_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-coordinator-plan.json"),
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "coordinator-plan",
            "provider": "spanner",
            "redacted": false,
            "args": ["replica", "coordinator", "add", "--json"],
            "result": {
                "schema": "replica.coordinator",
                "data": {
                    "plan": {
                        "provider": "dynamodb"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("coordinator provider spanner does not match data.plan.provider=dynamodb")
    }));
}

#[test]
fn evidence_verify_rejects_provider_hydrate_evidence_with_mismatched_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-provider-hydrate-copy.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "provider-hydrate-copy",
            "provider": "azure",
            "redacted": false,
            "cwd": "repo",
            "args": ["copy-primary-to-replica"],
            "result": {
                "schema": "replica.live-hydrate",
                "data": {
                    "provider": "s3",
                    "copied_objects": 1
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0].errors.iter().any(|error| {
            error.contains("hydrate provider azure does not match data.provider=s3")
        })
    );
}

#[test]
fn evidence_verify_rejects_failover_status_with_mismatched_coordinator_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-initial-failover-status.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "initial-failover-status",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "status", "--json"],
            "result": {
                "schema": "replica.failover",
                "data": {
                    "active_active": {
                        "writes_enabled": true
                    },
                    "coordinator": {
                        "provider": "spanner"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains(
            "coordinator provider dynamodb does not match data.coordinator.provider=spanner",
        )
    }));
}

#[test]
fn evidence_verify_rejects_failover_operation_with_mismatched_coordinator_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-failover-fence.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "failover-fence",
            "coordinator_provider": "spanner",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "fence", "--apply", "--json"],
            "result": {
                "schema": "replica.failover.operation",
                "data": {
                    "operation": "fence",
                    "applied": true,
                    "outcome": {
                        "provider": "cosmosdb",
                        "healthy": false
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("coordinator provider spanner does not match data.outcome.provider=cosmosdb")
    }));
}

#[test]
fn evidence_verify_accepts_failover_run_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut result = failover_run_result("fence", false, false);
    result["data"]["operation"]["outcome"]["provider"] = serde_json::json!("dynamodb");
    write_json(
        &tmp.path().join("001-failover-fence.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "failover-fence",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": [
                "replica",
                "failover",
                "run",
                "--writer-unhealthy",
                "west",
                "--apply",
                "--json"
            ],
            "result": result
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(payload.verified);
}

#[test]
fn evidence_verify_rejects_failover_status_without_automation_policy() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-initial-failover-status.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "initial-failover-status",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "status", "--json"],
            "result": {
                "schema": "replica.failover",
                "data": {
                    "active_active": {
                        "writes_enabled": true
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("initial-failover-status is missing data.automation_policy")
    }));
}

#[test]
fn evidence_verify_rejects_failover_status_without_automation_plan() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-initial-failover-status.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "initial-failover-status",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "status", "--json"],
            "result": {
                "schema": "replica.failover",
                "data": {
                    "active_active": {
                        "writes_enabled": true
                    },
                    "automation_policy": failover_automation_policy_result()
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("initial-failover-status is missing data.automation_plan.action")
    }));
}

#[test]
fn evidence_verify_rejects_failover_operation_with_automatic_write_failover() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-failover-resume.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "failover-resume",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "resume", "--apply", "--json"],
            "result": {
                "schema": "replica.failover.operation",
                "data": {
                    "operation": "resume",
                    "applied": true,
                    "outcome": {
                        "healthy": true
                    },
                    "automation_policy": {
                        "automatic_write_failover_supported": true,
                        "orchestration": "automatic",
                        "split_brain_policy": "last-writer-wins",
                        "adr": "operator-local-note"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains(
            "failover-resume expected data.automation_policy.automatic_write_failover_supported to be false, got true",
        )
    }));
}

#[test]
fn evidence_verify_rejects_failover_resume_without_repair_verified() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-failover-resume.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "failover-resume",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "failover", "resume", "--apply", "--json"],
            "result": {
                "schema": "replica.failover.operation",
                "data": {
                    "operation": "resume",
                    "applied": true,
                    "repair_verified": false,
                    "outcome": {
                        "healthy": true
                    },
                    "automation_policy": failover_automation_policy_result()
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("failover-resume expected args to contain --repair-verified")
    }));
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("failover-resume expected data.repair_verified to be true, got false")
    }));
}

#[test]
fn evidence_verify_rejects_certification_with_mismatched_coordinator_provider() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-active-active-certification.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "active-active-certification",
            "coordinator_provider": "cosmosdb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "certify", "--profile", "active-active", "--json"],
            "result": {
                "schema": "replica.certification",
                "data": {
                    "certified": true,
                    "deep": true,
                    "profile": "active-active",
                    "gates": [
                        {
                            "code": "certification.active-active",
                            "state": "passed",
                            "message": "active-active write admission is healthy"
                        }
                    ],
                    "coordinator": {
                        "provider": "dynamodb"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains(
            "coordinator provider cosmosdb does not match data.coordinator.provider=dynamodb",
        )
    }));
}

#[test]
fn evidence_verify_profile_rejects_incomplete_active_active_smoke() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "active-active-certification");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "active-active-writer-pushes"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_control_plane_status_rejects_mutation_milestones() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "storage-status");
    write_control_plane_evidence(tmp.path(), "storage-apply");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ControlPlaneStatus)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "control-plane-status-known-evidence-labels"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .iter()
                .any(|label| label.contains("unexpected:storage-apply"))
    }));
}

#[test]
fn evidence_verify_rejects_storage_mutation_without_actions() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "storage-apply");
    let entry = evidence_path_for_label(tmp.path(), "storage-apply");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"].as_object_mut().unwrap().remove("actions");
    write_json(&entry, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("storage-apply is missing actions"))
    );
}

#[test]
fn evidence_verify_rejects_coordinator_mutation_without_actions() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "coordinator-apply");
    let entry = evidence_path_for_label(tmp.path(), "coordinator-apply");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["apply_status"]
        .as_object_mut()
        .unwrap()
        .remove("actions");
    write_json(&entry, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0].errors.iter().any(|error| {
            error.contains("coordinator-apply is missing data.apply_status.actions")
        })
    );
}

#[test]
fn evidence_verify_profile_accepts_complete_active_active_smoke() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .all(|gate| gate.state == CertificationGateState::Passed)
    );
}

#[test]
fn evidence_verify_profile_accepts_complete_provider_hydrate() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_provider_hydrate(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ProviderHydrate).unwrap();

    assert!(payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .all(|gate| gate.state == CertificationGateState::Passed)
    );
}

#[test]
fn evidence_verify_provider_hydrate_rejects_unknown_prefix_milestone() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_provider_hydrate(tmp.path());
    write_smoke_evidence_with_provider(
        tmp.path(),
        "provider-hydrate-note",
        Some("s3"),
        Some("dynamodb"),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ProviderHydrate).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "provider-hydrate-known-evidence-labels"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .iter()
                .any(|label| label.contains("unexpected:provider-hydrate-note"))
    }));
}

#[test]
fn evidence_verify_profile_rejects_incomplete_provider_hydrate() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "provider-hydrate-selected-replica");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ProviderHydrate).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(
        |gate| gate.code == "provider-hydrate" && gate.state == CertificationGateState::Failed
    ));
}

#[test]
fn evidence_verify_enterprise_requires_control_plane_and_smoke_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-storage-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-coordinator-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-hydrate-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_enterprise_requires_provider_hydrate_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_control_plane_mutation(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-hydrate-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_enterprise_requires_storage_and_coordinator_mutation_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-storage-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-coordinator-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_enterprise_requires_provider_log_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    for provider in STORAGE_EVIDENCE_PROVIDERS {
        for label in [
            "storage-status",
            "storage-apply",
            "storage-status-after-apply",
            "storage-remove-plan",
            "storage-remove",
        ] {
            write_control_plane_evidence_with_provider(tmp.path(), label, provider);
        }
    }
    for provider in COORDINATOR_EVIDENCE_PROVIDERS {
        for label in [
            "coordinator-plan",
            "coordinator-status",
            "coordinator-apply",
            "coordinator-status-after-apply",
            "coordinator-remove",
        ] {
            write_control_plane_evidence_with_provider(tmp.path(), label, provider);
        }
    }
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-storage-provider-logs"
            && gate.state == CertificationGateState::Failed
    }));
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-coordinator-provider-logs"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_reused_storage_provider_log_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example/shared/storage-provider-log.json",
    );
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "gcs",
        "https://evidence.example/shared/storage-provider-log.json",
    );
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-storage-provider-log-artifacts"
            && gate.state == CertificationGateState::Failed
            && gate.labels.iter().any(|label| {
                label.contains("duplicate-artifact:gcs,s3")
                    && label.contains("shared/storage-provider-log.json")
            })
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_reused_coordinator_provider_log_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        COORDINATOR_PROVIDER_LOG_LABEL,
        "dynamodb",
        "https://evidence.example/shared/coordinator-provider-log.json",
    );
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        COORDINATOR_PROVIDER_LOG_LABEL,
        "spanner",
        "https://evidence.example/shared/coordinator-provider-log.json",
    );
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-coordinator-provider-log-artifacts"
            && gate.state == CertificationGateState::Failed
            && gate.labels.iter().any(|label| {
                label.contains("duplicate-artifact:dynamodb,spanner")
                    && label.contains("shared/coordinator-provider-log.json")
            })
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_reused_provider_log_artifact_across_scopes() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        STORAGE_PROVIDER_LOG_LABEL,
        "s3",
        "https://evidence.example/shared/provider-log.json",
    );
    set_provider_log_artifact_ref_for_label_and_provider(
        tmp.path(),
        COORDINATOR_PROVIDER_LOG_LABEL,
        "dynamodb",
        "https://evidence.example/shared/provider-log.json",
    );
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-provider-log-artifact-scopes"
            && gate.state == CertificationGateState::Failed
            && gate.labels.iter().any(|label| {
                label.contains("duplicate-artifact-scope:dynamodb:coordinator-provider-log,s3:storage-provider-log")
                    && label.contains("shared/provider-log.json")
            })
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_single_provider_topology_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    write_complete_provider_hydrate(tmp.path());
    write_complete_control_plane_mutation(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-storage-provider-matrix"
            && gate.state == CertificationGateState::Failed
            && gate.labels.contains(&"s3:storage-remove".to_owned())
    }));
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-hydrate-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
    assert!(payload.gates.iter().any(|gate| gate.code
        == "enterprise-active-active-coordinator-matrix"
        && gate.state == CertificationGateState::Failed));
}

#[test]
fn evidence_verify_enterprise_rejects_single_region_pushes_for_one_coordinator() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_for(tmp.path(), "dynamodb", "us-west-2", "us-east-1");
    write_complete_active_active_smoke_for(tmp.path(), "spanner", "us-west2", "us-west2");
    write_complete_active_active_smoke_for(tmp.path(), "cosmosdb", "westus2", "eastus");
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-active-active-writer-region-matrix"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"spanner:us-west2:push-origin-main".to_owned())
            && gate
                .labels
                .contains(&"spanner:us-west2:push-west-feature".to_owned())
    }));
}

#[test]
fn evidence_verify_enterprise_requires_production_load_proof() {
    let tmp = tempfile::tempdir().unwrap();
    for provider in COORDINATOR_EVIDENCE_PROVIDERS {
        write_complete_active_active_smoke_for(tmp.path(), provider, "us-west-2", "us-east-1");
    }
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-production-load-matrix"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"dynamodb:missing-production-load".to_owned())
            && gate
                .labels
                .contains(&"spanner:missing-production-load".to_owned())
            && gate
                .labels
                .contains(&"cosmosdb:missing-production-load".to_owned())
    }));
}

#[test]
fn evidence_verify_enterprise_accepts_complete_storage_hydrate_and_active_active_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .all(|gate| gate.state == CertificationGateState::Passed)
    );
}

#[test]
fn evidence_verify_enterprise_accepts_dynamic_active_active_smoke_labels() {
    let tmp = tempfile::tempdir().unwrap();
    write_dynamic_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-active-active-coordinator-matrix"
            && gate.state == CertificationGateState::Passed
            && gate
                .labels
                .iter()
                .any(|label| label.contains("push-success:push-origin-crab-live-a-"))
    }));
}

#[test]
fn evidence_verify_enterprise_requires_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        None,
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id" && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_unredacted_complete_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-redacted-evidence"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"verification did not require redaction".to_owned())
    }));
}

#[test]
fn evidence_verify_enterprise_accepts_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id" && gate.state == CertificationGateState::Passed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_unexpected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        false,
        EvidenceVerifyProfile::Enterprise,
        Some("replica-live-12345-2"),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id" && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_malformed_expected_live_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some("test-live-run"),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "expected-live-evidence-run-id"
            && gate.state == CertificationGateState::Failed
            && gate.labels.contains(&"malformed:test-live-run".to_owned())
    }));
}

#[test]
fn evidence_verify_enterprise_requires_live_harness_provenance() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    remove_evidence_provenance_for_label(tmp.path(), "storage-status");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-live-evidence-provenance"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_mixed_live_run_ids() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_evidence_run_id_for_label(tmp.path(), "storage-status", "different-live-run");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-live-evidence-provenance"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_unknown_live_evidence_label() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_all_evidence_redacted(tmp.path());
    write_unknown_live_smoke_evidence(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-known-evidence-labels"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .iter()
                .any(|label| label.contains("unknown:operator-note"))
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_replayed_live_sequence() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    let replayed = evidence_sequence_for_label(tmp.path(), "storage-status");
    set_evidence_sequence_for_label(tmp.path(), "storage-apply", replayed);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-live-evidence-sequences"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_gapped_live_sequence() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_control_plane_matrix(tmp.path());
    set_evidence_sequence_for_label(tmp.path(), "storage-apply", 99);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "enterprise-live-evidence-sequences"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_rejects_control_plane_zero_collected_at_ms() {
    let tmp = tempfile::tempdir().unwrap();
    write_control_plane_evidence(tmp.path(), "storage-status");
    set_evidence_collected_at_for_label(tmp.path(), "storage-status", 0);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ControlPlaneStatus)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.files.iter().any(|file| {
        file.label.as_deref() == Some("storage-status")
            && file.state == EvidenceFileState::Failed
            && file
                .errors
                .iter()
                .any(|error| error.contains("collected_at_ms must be greater than zero"))
    }));
}

#[test]
fn evidence_verify_rejects_smoke_zero_collected_at_ms() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "initial-failover-status");
    set_evidence_collected_at_for_label(tmp.path(), "initial-failover-status", 0);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files.iter().any(|file| {
        file.label.as_deref() == Some("initial-failover-status")
            && file.state == EvidenceFileState::Failed
            && file
                .errors
                .iter()
                .any(|error| error.contains("collected_at_ms must be greater than zero"))
    }));
}

#[test]
fn evidence_verify_enterprise_rejects_out_of_order_storage_control_plane() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_coordinator_control_plane_for(tmp.path(), "dynamodb");
    write_complete_coordinator_control_plane_for(tmp.path(), "spanner");
    write_complete_coordinator_control_plane_for(tmp.path(), "cosmosdb");
    write_complete_storage_control_plane_for(tmp.path(), "gcs");
    write_complete_storage_control_plane_for(tmp.path(), "azure");
    for label in [
        "storage-status",
        "storage-remove",
        "storage-apply",
        "storage-status-after-apply",
        "storage-remove-plan",
        "coordinator-plan",
        "coordinator-status",
        "coordinator-apply",
        "coordinator-status-after-apply",
        "coordinator-remove",
    ] {
        write_control_plane_evidence(tmp.path(), label);
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Enterprise).unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "enterprise-storage-provider-matrix"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_orders_control_plane_by_collected_time_not_filename() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_matrix(tmp.path());
    write_complete_provider_hydrate_matrix(tmp.path());
    write_complete_storage_control_plane_for(tmp.path(), "gcs");
    write_complete_storage_control_plane_for(tmp.path(), "azure");
    write_complete_coordinator_control_plane_for(tmp.path(), "dynamodb");
    write_complete_coordinator_control_plane_for(tmp.path(), "spanner");
    write_complete_coordinator_control_plane_for(tmp.path(), "cosmosdb");
    write_control_plane_evidence_at(tmp.path(), "900-storage-status.json", "storage-status", 100);
    write_control_plane_evidence_at(tmp.path(), "800-storage-apply.json", "storage-apply", 101);
    write_control_plane_evidence_at(
        tmp.path(),
        "700-storage-status-after-apply.json",
        "storage-status-after-apply",
        102,
    );
    write_control_plane_evidence_at(
        tmp.path(),
        "600-storage-remove-plan.json",
        "storage-remove-plan",
        103,
    );
    write_control_plane_evidence_at(tmp.path(), "500-storage-remove.json", "storage-remove", 104);
    write_control_plane_evidence_at(
        tmp.path(),
        "400-storage-provider-log.json",
        STORAGE_PROVIDER_LOG_LABEL,
        105,
    );
    for label in [
        "coordinator-plan",
        "coordinator-status",
        "coordinator-apply",
        "coordinator-status-after-apply",
        "coordinator-remove",
    ] {
        write_control_plane_evidence(tmp.path(), label);
    }
    set_all_evidence_redacted(tmp.path());

    let payload = evidence_verify_payload_with_expected_run_id(
        tmp.path(),
        true,
        EvidenceVerifyProfile::Enterprise,
        Some(ENTERPRISE_EVIDENCE_RUN_ID),
    )
    .unwrap();

    assert!(payload.verified);
    assert!(
        payload
            .files
            .iter()
            .any(|file| file.label.as_deref() == Some("storage-status")
                && file.collected_at_ms == Some(100))
    );
}

#[test]
fn evidence_verify_provider_hydrate_rejects_out_of_order_milestones() {
    let tmp = tempfile::tempdir().unwrap();
    for label in [
        "provider-hydrate-selected-replica",
        "provider-hydrate-init",
        "provider-hydrate-push",
        "provider-hydrate-copy",
        "provider-hydrate-read-enabled",
        "provider-hydrate-primary-xorbs-deleted",
    ] {
        write_smoke_evidence(tmp.path(), label);
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ProviderHydrate).unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(
        |gate| gate.code == "provider-hydrate" && gate.state == CertificationGateState::Failed
    ));
}

#[test]
fn evidence_verify_active_active_rejects_out_of_order_fencing() {
    let tmp = tempfile::tempdir().unwrap();
    for label in [
        "mode-active-active",
        "initial-failover-status",
        "push-origin-main",
        "repair-snapshot",
        "clone-main",
        "hydrate-main",
        "failover-resume",
        "writes-enabled",
        "failover-fence",
        "writes-fenced",
        "push-rejected-fenced-west-main",
        "push-west-feature",
        "repair-snapshot",
        "clone-feature",
        "hydrate-feature",
        "push-rejected-west-main",
        "active-active-certification",
    ] {
        write_smoke_evidence(tmp.path(), label);
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "active-active-fencing"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_active_active_rejects_out_of_order_story() {
    let tmp = tempfile::tempdir().unwrap();
    for label in [
        "mode-active-active",
        "initial-failover-status",
        "repair-service-template",
        "repair-worker-deployment",
        "push-origin-main",
        "failover-fence",
        "writes-fenced",
        "push-rejected-fenced-west-feature",
        "failover-resume",
        "writes-enabled",
        "repair-snapshot",
        "clone-main",
        "hydrate-main",
        "push-west-feature",
        "repair-snapshot",
        "clone-feature",
        "hydrate-feature",
        "push-rejected-west-main",
        "active-active-certification",
    ] {
        write_smoke_evidence(tmp.path(), label);
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "active-active-smoke-sequence"
                && gate.state == CertificationGateState::Failed)
    );
}

#[test]
fn evidence_verify_active_active_rejects_single_writer_region_pushes() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke_with_writer_regions(tmp.path(), "us-west-2", "us-west-2");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(
        payload
            .gates
            .iter()
            .any(|gate| gate.code == "active-active-writer-pushes"
                && gate.state == CertificationGateState::Failed
                && gate.labels
                    == vec![
                        "us-west-2:push-origin-main".to_owned(),
                        "us-west-2:push-west-feature".to_owned()
                    ])
    );
}

#[test]
fn evidence_verify_active_active_rejects_single_reader_region() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    set_reader_region_for_label(tmp.path(), "clone-feature", "us-east-1");
    set_reader_region_for_label(tmp.path(), "hydrate-feature", "us-east-1");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-reader-regions-by-coordinator"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"dynamodb:us-east-1:clone-main".to_owned())
            && gate
                .labels
                .contains(&"dynamodb:us-east-1:clone-feature".to_owned())
    }));
}

#[test]
fn evidence_verify_active_active_rejects_writer_regions_split_across_coordinators() {
    let tmp = tempfile::tempdir().unwrap();
    for label in ACTIVE_ACTIVE_SMOKE_SEQUENCE {
        let coordinator_provider = if *label == "push-west-feature" {
            "spanner"
        } else {
            "dynamodb"
        };
        let writer_region = match *label {
            "push-origin-main" => Some("us-west-2"),
            "push-west-feature" => Some("us-east-1"),
            _ => None,
        };
        write_smoke_evidence_with_provider_and_writer_region(
            tmp.path(),
            label,
            None,
            Some(coordinator_provider),
            writer_region,
        );
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-writer-pushes" && gate.state == CertificationGateState::Passed
    }));
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-coordinator-provider-sequence"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"spanner:incomplete-active-active-sequence".to_owned())
    }));
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-writer-regions-by-coordinator"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"dynamodb:us-west-2:push-origin-main".to_owned())
            && gate
                .labels
                .contains(&"spanner:us-east-1:push-west-feature".to_owned())
    }));
}

#[test]
fn evidence_verify_active_active_rejects_duplicate_push_operation_ids() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    set_push_operation_id_for_label(tmp.path(), "push-west-feature", "op-push-origin-main");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-distinct-push-operations"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .contains(&"dynamodb:op-push-origin-main:push-origin-main".to_owned())
            && gate
                .labels
                .contains(&"dynamodb:op-push-origin-main:push-west-feature".to_owned())
    }));
}

#[test]
fn evidence_verify_active_active_requires_repair_service_template() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    std::fs::remove_file(evidence_path_for_label(
        tmp.path(),
        "repair-service-template",
    ))
    .unwrap();

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-repair-service-template"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_active_active_requires_repair_worker_deployment() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    std::fs::remove_file(evidence_path_for_label(
        tmp.path(),
        "repair-worker-deployment",
    ))
    .unwrap();

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-repair-worker-deployment"
            && gate.state == CertificationGateState::Failed
    }));
}

#[test]
fn evidence_verify_active_active_requires_matching_repair_worker_template() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    set_repair_service_template_for_label(tmp.path(), "repair-worker-deployment", "kubernetes");

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-repair-worker-template-match"
            && gate.state == CertificationGateState::Failed
            && gate
                .labels
                .iter()
                .any(|label| label.contains("repair-service-template=systemd"))
            && gate
                .labels
                .iter()
                .any(|label| label.contains("repair-worker-deployment=kubernetes"))
    }));
}

#[test]
fn evidence_verify_active_active_requires_matching_repair_worker_template_digest() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    set_repair_template_blake3_for_label(
        tmp.path(),
        "repair-worker-deployment",
        alternate_repair_worker_template_blake3_fixture(),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-repair-worker-template-match"
            && gate.state == CertificationGateState::Failed
            && gate.labels.iter().any(|label| {
                label.contains("repair-service-template=systemd")
                    && label.contains(repair_worker_template_blake3_fixture())
            })
            && gate.labels.iter().any(|label| {
                label.contains("repair-worker-deployment=systemd")
                    && label.contains(alternate_repair_worker_template_blake3_fixture())
            })
    }));
}

#[test]
fn evidence_verify_active_active_requires_matching_repair_worker_command_digest() {
    let tmp = tempfile::tempdir().unwrap();
    write_complete_active_active_smoke(tmp.path());
    set_repair_command_for_label(
        tmp.path(),
        "repair-worker-deployment",
        alternate_repair_worker_command_fixture(),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::ActiveActiveSmoke)
            .unwrap();

    assert!(!payload.verified);
    assert!(payload.gates.iter().any(|gate| {
        gate.code == "active-active-repair-worker-template-match"
            && gate.state == CertificationGateState::Failed
            && gate.labels.iter().any(|label| {
                label.contains("repair-service-template=systemd")
                    && label.contains(&repair_worker_command_blake3_fixture())
            })
            && gate.labels.iter().any(|label| {
                label.contains("repair-worker-deployment=systemd")
                    && label.contains(&command_blake3(&alternate_repair_worker_command_fixture()))
            })
    }));
}

#[test]
fn evidence_verify_rejects_semantically_invalid_required_smoke_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-origin-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-origin-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "result": {"schema": "replica.test"}
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected schema to be push"))
    );
}

#[test]
fn evidence_verify_rejects_push_evidence_without_push_command_args() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "push-origin-main");
    set_smoke_args_for_label(
        tmp.path(),
        "push-origin-main",
        &["crab", "storage", "status", "--json"],
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected args to contain push"))
    );
}

#[test]
fn evidence_verify_rejects_production_load_above_latency_budget() {
    let tmp = tempfile::tempdir().unwrap();
    write_production_load_evidence_for(tmp.path(), "dynamodb");
    let path = evidence_path_for_label(tmp.path(), PRODUCTION_LOAD_LABEL);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["result"]["data"]["push_latency_ms"] = serde_json::json!(120_000_u64);
    value["result"]["data"]["push_latency_budget_ms"] = serde_json::json!(60_000_u64);
    write_json(&path, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0].errors.iter().any(|error| {
            error.contains("production-load expected data.push_latency_ms (120000)")
        })
    );
}

#[test]
fn evidence_verify_rejects_production_load_without_xorb_count_source() {
    let tmp = tempfile::tempdir().unwrap();
    write_production_load_evidence_for(tmp.path(), "dynamodb");
    let path = evidence_path_for_label(tmp.path(), PRODUCTION_LOAD_LABEL);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["result"]["data"]
        .as_object_mut()
        .unwrap()
        .remove("xorb_count_source");
    write_json(&path, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("production-load is missing data.xorb_count_source"))
    );
}

#[test]
fn evidence_verify_rejects_production_load_with_mismatched_xorb_count_delta() {
    let tmp = tempfile::tempdir().unwrap();
    write_production_load_evidence_for(tmp.path(), "dynamodb");
    let path = evidence_path_for_label(tmp.path(), PRODUCTION_LOAD_LABEL);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["result"]["data"]["xorb_count_after"] = serde_json::json!(17_u64);
    write_json(&path, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("to equal data.xorb_count_after - data.xorb_count_before")
    }));
}

#[test]
fn evidence_verify_rejects_repair_service_template_without_watch_command() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-repair-service-template.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-service-template",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "repair", "--from-coordinator", "--service-template", "systemd"],
            "result": {
                "schema": "replica.repair.service-template",
                "data": {
                    "service_template": "systemd",
                    "from_coordinator": true,
                    "watch": false,
                    "jsonl": true,
                    "rendered": true,
                    "non_mutating": true,
                    "interval_seconds": 30,
                    "command": ["crab", "replica", "repair", "--from-coordinator"]
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("expected data.watch to be true")
            || error.contains("expected data.command to contain --watch")
    }));
}

#[test]
fn evidence_verify_rejects_repair_service_template_without_template_digest() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "repair-service-template");
    let path = evidence_path_for_label(tmp.path(), "repair-service-template");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["result"]["data"]
        .as_object_mut()
        .unwrap()
        .remove("template_blake3");
    write_json(&path, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing data.template_blake3"))
    );
}

#[test]
fn evidence_verify_rejects_repair_service_template_with_wrong_command_digest() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "repair-service-template");
    let path = evidence_path_for_label(tmp.path(), "repair-service-template");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["result"]["data"]["command_blake3"] =
        serde_json::json!(alternate_repair_worker_template_blake3_fixture());
    write_json(&path, value);

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("expected data.command_blake3 to equal Blake3 digest of data.command")
    }));
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_without_artifact_ref() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-repair-worker-deployment.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-worker-deployment",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "replica", "repair", "--service-template", "systemd"],
            "result": {
                "schema": "replica.repair.worker-deployment",
                "data": {
                    "deployment_verified": false,
                    "service_template": "systemd",
                    "command": ["crab", "replica", "repair", "--from-coordinator"]
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref")
            || error.contains("expected data.deployment_verified to be true")
    }));
}

#[test]
fn evidence_verify_accepts_supported_repair_worker_deployment_templates() {
    let tmp = tempfile::tempdir().unwrap();
    for (index, service_template) in ["launchd", "kubernetes"].into_iter().enumerate() {
        write_repair_worker_deployment_evidence(
            &tmp.path()
                .join(format!("{index:03}-repair-worker-deployment.json")),
            service_template,
        );
    }

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(payload.verified);
    assert_eq!(payload.summary.files_failed, 0);
}

#[test]
fn evidence_verify_rejects_unsupported_repair_worker_deployment_template() {
    let tmp = tempfile::tempdir().unwrap();
    write_repair_worker_deployment_evidence(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "cron",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("unsupported data.service_template cron"))
    );
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_with_missing_artifact_ref() {
    let tmp = tempfile::tempdir().unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "systemd",
        "missing-deployment-proof.txt",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("data.artifact_ref must be an artifact URI"))
    );
}

#[test]
fn evidence_verify_accepts_repair_worker_deployment_with_local_artifact_ref() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("deployment-proof.txt"), "deployment ok").unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "systemd",
        "deployment-proof.txt",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(payload.verified);
    assert_eq!(payload.summary.files_failed, 0);
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_with_http_artifact_ref() {
    let tmp = tempfile::tempdir().unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "systemd",
        "http://evidence.example/deployment-proof.txt",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_with_host_only_artifact_uri() {
    let tmp = tempfile::tempdir().unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &tmp.path().join("001-repair-worker-deployment.json"),
        "systemd",
        "https://evidence.example",
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref") && error.contains("secure artifact URI")
    }));
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_with_absolute_local_artifact_ref() {
    let root = tempfile::tempdir().unwrap();
    let evidence_dir = root.path().join("evidence");
    std::fs::create_dir(&evidence_dir).unwrap();
    let outside = root.path().join("deployment-proof.txt");
    std::fs::write(&outside, "deployment ok").unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &evidence_dir.join("001-repair-worker-deployment.json"),
        "systemd",
        &outside.display().to_string(),
    );

    let payload =
        evidence_verify_payload(&evidence_dir, false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref")
            && error.contains("relative artifact inside the evidence directory")
    }));
}

#[test]
fn evidence_verify_rejects_repair_worker_deployment_with_parent_dir_artifact_ref() {
    let root = tempfile::tempdir().unwrap();
    let evidence_dir = root.path().join("evidence");
    std::fs::create_dir(&evidence_dir).unwrap();
    std::fs::write(root.path().join("deployment-proof.txt"), "deployment ok").unwrap();
    write_repair_worker_deployment_evidence_with_ref(
        &evidence_dir.join("001-repair-worker-deployment.json"),
        "systemd",
        "../deployment-proof.txt",
    );

    let payload =
        evidence_verify_payload(&evidence_dir, false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("data.artifact_ref")
            && error.contains("relative artifact inside the evidence directory")
    }));
}

#[test]
fn evidence_verify_rejects_clone_evidence_without_checkout_details() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-clone-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "clone-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "clone", "--json"],
            "result": {"schema": "clone"}
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing data.directory"))
    );
}

#[test]
fn evidence_verify_rejects_clone_evidence_without_clone_command_args() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "clone-main");
    set_smoke_args_for_label(
        tmp.path(),
        "clone-main",
        &["crab", "storage", "status", "--json"],
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected args to contain clone"))
    );
}

#[test]
fn evidence_verify_rejects_hydrate_evidence_without_hydrated_file() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-hydrate-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "hydrate-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "hydrate", "--json"],
            "result": {
                "schema": "hydrate",
                "data": {
                    "hydrated": 0,
                    "failed": 0
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected data.hydrated to be at least 1"))
    );
}

#[test]
fn evidence_verify_rejects_hydrate_evidence_without_hydrate_command_args() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "hydrate-main");
    set_smoke_args_for_label(
        tmp.path(),
        "hydrate-main",
        &["crab", "storage", "status", "--json"],
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected args to contain hydrate"))
    );
}

#[test]
fn evidence_verify_rejects_repair_snapshot_not_from_coordinator() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-repair-snapshot.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-snapshot",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "repair", "--jsonl"],
            "result": {
                "schema": "replica.repair.event",
                "type": "snapshot",
                "data": {
                    "repair": {
                        "from_coordinator": false,
                        "blocked_reason": null
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| { error.contains("expected data.repair.from_coordinator to be true") })
    );
}

#[test]
fn evidence_verify_rejects_repair_snapshot_without_worker_lease_state() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-repair-snapshot.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-snapshot",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "repair", "--from-coordinator", "--watch", "--jsonl"],
            "result": {
                "schema": "replica.repair.event",
                "type": "snapshot",
                "data": {
                    "repair": {
                        "from_coordinator": true,
                        "blocked_reason": null
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("data.worker.worker_id"))
    );
}

#[test]
fn evidence_verify_rejects_repair_snapshot_without_bounded_worker_args() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-repair-snapshot.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-snapshot",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "repair", "--from-coordinator", "--jsonl"],
            "result": smoke_result_for_label("repair-snapshot")
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("repair-snapshot expected args to contain --watch")
            || error.contains("repair-snapshot expected args to contain --samples")
    }));
}

#[test]
fn evidence_verify_rejects_certification_without_gate_proof() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-active-active-certification.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "active-active-certification",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "certify", "--profile", "active-active", "--json"],
            "result": {
                "schema": "replica.certification",
                "data": {
                    "certified": true,
                    "deep": true,
                    "profile": "active-active",
                    "coordinator": {
                        "provider": "dynamodb"
                    }
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing data.gates"))
    );
}

#[test]
fn evidence_verify_rejects_certification_with_failed_gate() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-active-active-certification.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "active-active-certification",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["replica", "certify", "--profile", "active-active", "--json"],
            "result": {
                "schema": "replica.certification",
                "data": {
                    "certified": true,
                    "deep": true,
                    "profile": "active-active",
                    "coordinator": {
                        "provider": "dynamodb"
                    },
                    "gates": [
                        {
                            "code": "certification.active-active",
                            "state": "failed",
                            "message": "write admission is blocked"
                        }
                    ]
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(payload.files[0].errors.iter().any(|error| {
        error.contains("expected certification gate certification.active-active to be passed")
    }));
}

#[test]
fn evidence_verify_rejects_push_evidence_without_coordinator_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-origin-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-origin-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "result": {
                "schema": "push",
                "data": {
                    "refs_pushed": 1,
                    "operation_id": "op-1",
                    "writer_region": "us-west-2",
                    "commit_state": "materialized"
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing data.coordinator_epoch"))
    );
}

#[test]
fn evidence_verify_rejects_push_evidence_with_zero_coordinator_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-origin-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-origin-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "result": {
                "schema": "push",
                "data": {
                    "refs_pushed": 1,
                    "operation_id": "op-1",
                    "coordinator_epoch": 0,
                    "writer_region": "us-west-2",
                    "commit_state": "materialized"
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected data.coordinator_epoch to be at least 1"))
    );
}

#[test]
fn evidence_verify_rejects_clone_evidence_without_reader_region() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-clone-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "clone-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "clone", "--json"],
            "result": {
                "schema": "clone",
                "data": {
                    "url": "crab://bucket/repo",
                    "directory": "repo",
                    "lazy": false
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("missing data.reader_region"))
    );
}

#[test]
fn evidence_verify_rejects_push_evidence_before_manifest_materialization() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-origin-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-origin-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "result": {
                "schema": "push",
                "data": {
                    "refs_pushed": 1,
                    "operation_id": "op-1",
                    "coordinator_epoch": 7,
                    "writer_region": "us-west-2",
                    "commit_state": "committed"
                }
            }
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected data.commit_state to be materialized"))
    );
}

#[test]
fn evidence_verify_rejects_fenced_write_without_fencing_reason() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-rejected-fenced-west-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-rejected-fenced-west-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "exit_code": 1,
            "stdout": "",
            "stderr": "rejected"
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("must contain coordinator"))
    );
}

#[test]
fn evidence_verify_rejects_push_rejection_without_push_command_args() {
    let tmp = tempfile::tempdir().unwrap();
    write_smoke_evidence(tmp.path(), "push-rejected-fenced-west-main");
    set_smoke_args_for_label(
        tmp.path(),
        "push-rejected-fenced-west-main",
        &["crab", "storage", "status", "--json"],
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("expected args to contain push"))
    );
}

#[test]
fn evidence_verify_rejects_stale_ref_without_non_fast_forward_reason() {
    let tmp = tempfile::tempdir().unwrap();
    write_json(
        &tmp.path().join("001-push-rejected-west-main.json"),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "push-rejected-west-main",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": ["crab", "push", "--json"],
            "exit_code": 1,
            "stdout": "",
            "stderr": "rejected"
        }),
    );

    let payload =
        evidence_verify_payload(tmp.path(), false, EvidenceVerifyProfile::Artifacts).unwrap();

    assert!(!payload.verified);
    assert_eq!(payload.summary.files_failed, 1);
    assert!(
        payload.files[0]
            .errors
            .iter()
            .any(|error| error.contains("must contain non-fast-forward"))
    );
}

fn write_json(path: &Path, value: serde_json::Value) {
    let body = serde_json::to_string_pretty(&value).unwrap();
    std::fs::write(path, body).unwrap();
}

fn write_complete_active_active_smoke(dir: &Path) {
    write_complete_active_active_smoke_for(dir, "dynamodb", "us-west-2", "us-east-1");
}

fn write_complete_active_active_smoke_matrix(dir: &Path) {
    for provider in COORDINATOR_EVIDENCE_PROVIDERS {
        write_complete_active_active_smoke_for(dir, provider, "us-west-2", "us-east-1");
        write_production_load_evidence_for(dir, provider);
    }
}

fn write_dynamic_active_active_smoke_matrix(dir: &Path) {
    for provider in COORDINATOR_EVIDENCE_PROVIDERS {
        write_dynamic_active_active_smoke_for(dir, provider);
    }
}

fn write_dynamic_active_active_smoke_for(dir: &Path, coordinator_provider: &str) {
    let branch_a = format!("crab-live-a-{coordinator_provider}-123");
    let branch_b = format!("crab-live-b-{coordinator_provider}-123");
    let conflict = format!("crab-live-conflict-{coordinator_provider}-123");
    for label in [
        "mode-active-active".to_owned(),
        "initial-failover-status".to_owned(),
        "repair-service-template".to_owned(),
        "repair-worker-deployment".to_owned(),
        format!("push-origin-{branch_a}"),
        "repair-snapshot".to_owned(),
        format!("clone-{branch_a}"),
        format!("hydrate-{branch_a}"),
        "failover-fence".to_owned(),
        "writes-fenced".to_owned(),
        format!("push-rejected-fenced-west-{branch_b}"),
        "failover-resume".to_owned(),
        "writes-enabled".to_owned(),
        format!("push-west-{branch_b}"),
        "repair-snapshot".to_owned(),
        format!("clone-{branch_b}"),
        format!("hydrate-{branch_b}"),
        format!("push-origin-{conflict}"),
        format!("push-origin-{conflict}"),
        format!("push-rejected-west-{conflict}"),
        "active-active-certification".to_owned(),
    ] {
        let writer_region = if label.starts_with("push-origin-") {
            Some("us-west-2")
        } else if label.starts_with("push-west-") {
            Some("us-east-1")
        } else {
            None
        };
        write_smoke_evidence_with_provider_and_writer_region(
            dir,
            &label,
            None,
            Some(coordinator_provider),
            writer_region,
        );
    }
    write_production_load_evidence_for(dir, coordinator_provider);
}

fn write_production_load_evidence_for(dir: &Path, coordinator_provider: &str) {
    write_smoke_evidence_with_provider_and_writer_region(
        dir,
        PRODUCTION_LOAD_LABEL,
        None,
        Some(coordinator_provider),
        None,
    );
}

fn write_complete_active_active_smoke_with_writer_regions(
    dir: &Path,
    origin_region: &str,
    west_region: &str,
) {
    write_complete_active_active_smoke_for(dir, "dynamodb", origin_region, west_region);
}

fn write_complete_active_active_smoke_for(
    dir: &Path,
    coordinator_provider: &str,
    origin_region: &str,
    west_region: &str,
) {
    for &label in ACTIVE_ACTIVE_SMOKE_SEQUENCE {
        let writer_region = match label {
            "push-origin-main" => Some(origin_region),
            "push-west-feature" => Some(west_region),
            _ => None,
        };
        write_smoke_evidence_with_provider_and_writer_region(
            dir,
            label,
            None,
            Some(coordinator_provider),
            writer_region,
        );
    }
}

fn write_complete_provider_hydrate(dir: &Path) {
    write_complete_provider_hydrate_for(dir, "s3");
}

fn write_complete_provider_hydrate_matrix(dir: &Path) {
    for provider in STORAGE_EVIDENCE_PROVIDERS {
        write_complete_provider_hydrate_for(dir, provider);
    }
}

fn write_complete_provider_hydrate_for(dir: &Path, provider: &str) {
    for label in [
        "provider-hydrate-init",
        "provider-hydrate-push",
        "provider-hydrate-copy",
        "provider-hydrate-read-enabled",
        "provider-hydrate-primary-xorbs-deleted",
        "provider-hydrate-selected-replica",
    ] {
        write_smoke_evidence_with_provider(dir, label, Some(provider), Some("dynamodb"));
    }
}

fn write_complete_control_plane_mutation(dir: &Path) {
    write_complete_storage_control_plane_for(dir, "s3");
    write_complete_coordinator_control_plane_for(dir, "dynamodb");
}

fn write_complete_control_plane_matrix(dir: &Path) {
    for provider in STORAGE_EVIDENCE_PROVIDERS {
        write_complete_storage_control_plane_for(dir, provider);
    }
    for provider in COORDINATOR_EVIDENCE_PROVIDERS {
        write_complete_coordinator_control_plane_for(dir, provider);
    }
}

fn write_complete_storage_control_plane_for(dir: &Path, provider: &str) {
    for label in [
        "storage-status",
        "storage-apply",
        "storage-status-after-apply",
        "storage-remove-plan",
        "storage-remove",
        STORAGE_PROVIDER_LOG_LABEL,
    ] {
        write_control_plane_evidence_with_provider(dir, label, provider);
    }
}

fn write_complete_coordinator_control_plane_for(dir: &Path, provider: &str) {
    for label in [
        "coordinator-plan",
        "coordinator-status",
        "coordinator-apply",
        "coordinator-status-after-apply",
        "coordinator-remove",
        COORDINATOR_PROVIDER_LOG_LABEL,
    ] {
        write_control_plane_evidence_with_provider(dir, label, provider);
    }
}

fn remove_evidence_provenance_for_label(dir: &Path, label: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("harness");
    object.remove("run_id");
    object.remove("sequence");
    write_json(&entry, value);
}

fn set_evidence_run_id_for_label(dir: &Path, label: &str, run_id: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["run_id"] = serde_json::json!(run_id);
    write_json(&entry, value);
}

fn set_provider_log_artifact_ref_for_label_and_provider(
    dir: &Path,
    label: &str,
    provider: &str,
    artifact_ref: &str,
) {
    let entry = evidence_path_for_label_and_provider(dir, label, provider);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["artifact_ref"] = serde_json::json!(artifact_ref);
    write_json(&entry, value);
}

fn set_repair_service_template_for_label(dir: &Path, label: &str, service_template: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["service_template"] = serde_json::json!(service_template);
    write_json(&entry, value);
}

fn set_repair_template_blake3_for_label(dir: &Path, label: &str, template_blake3: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["template_blake3"] = serde_json::json!(template_blake3);
    write_json(&entry, value);
}

fn set_repair_command_for_label(dir: &Path, label: &str, command: Vec<String>) {
    let entry = evidence_path_for_label(dir, label);
    let command_blake3 = command_blake3(&command);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["command"] = serde_json::json!(command);
    value["result"]["data"]["command_blake3"] = serde_json::json!(command_blake3);
    write_json(&entry, value);
}

fn set_push_operation_id_for_label(dir: &Path, label: &str, operation_id: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["operation_id"] = serde_json::json!(operation_id);
    write_json(&entry, value);
}

fn set_reader_region_for_label(dir: &Path, label: &str, reader_region: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["result"]["data"]["reader_region"] = serde_json::json!(reader_region);
    write_json(&entry, value);
}

fn set_smoke_args_for_label(dir: &Path, label: &str, args: &[&str]) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["args"] = serde_json::json!(args);
    write_json(&entry, value);
}

fn set_all_evidence_redacted(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() {
            continue;
        }
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        value["redacted"] = serde_json::json!(true);
        write_json(&path, value);
    }
}

fn set_evidence_redacted_for_label(dir: &Path, label: &str) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["redacted"] = serde_json::json!(true);
    write_json(&entry, value);
}

fn evidence_sequence_for_label(dir: &Path, label: &str) -> u64 {
    let entry = evidence_path_for_label(dir, label);
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry).unwrap()).unwrap();
    value["sequence"].as_u64().unwrap()
}

fn set_evidence_sequence_for_label(dir: &Path, label: &str, sequence: u64) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["sequence"] = serde_json::json!(sequence);
    write_json(&entry, value);
}

fn set_evidence_collected_at_for_label(dir: &Path, label: &str, collected_at_ms: u64) {
    let entry = evidence_path_for_label(dir, label);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
    value["collected_at_ms"] = serde_json::json!(collected_at_ms);
    write_json(&entry, value);
}

fn evidence_path_for_label(dir: &Path, label: &str) -> PathBuf {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .find(|path| {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            value["label"].as_str() == Some(label)
        })
        .unwrap()
}

fn evidence_path_for_label_and_provider(dir: &Path, label: &str, provider: &str) -> PathBuf {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .find(|path| {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            value["label"].as_str() == Some(label) && value["provider"].as_str() == Some(provider)
        })
        .unwrap()
}

fn next_evidence_sequence(
    dir: &Path,
    harness: &str,
    provider: Option<&str>,
    coordinator_provider: Option<&str>,
) -> u64 {
    let discriminator = provider.or(coordinator_provider).unwrap_or_default();
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let Ok(value) =
                serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(path).unwrap())
            else {
                return false;
            };
            value["run_id"].as_str() == Some(ENTERPRISE_EVIDENCE_RUN_ID)
                && value["harness"].as_str() == Some(harness)
                && value["provider"]
                    .as_str()
                    .or_else(|| value["coordinator_provider"].as_str())
                    == Some(discriminator)
        })
        .count() as u64
        + 1
}

fn write_control_plane_evidence(dir: &Path, label: &str) {
    let provider = provider_for_control_plane_label(label);
    write_control_plane_evidence_with_provider(dir, label, provider);
}

fn write_control_plane_evidence_with_provider(dir: &Path, label: &str, provider: &str) {
    let index = std::fs::read_dir(dir).unwrap().count() + 1;
    let sequence =
        next_evidence_sequence(dir, CONTROL_PLANE_EVIDENCE_HARNESS, Some(provider), None);
    write_control_plane_evidence_with_time(
        &dir.join(format!("{index:03}-{label}.json")),
        label,
        provider,
        index as u64,
        sequence,
    );
}

fn write_control_plane_evidence_at(dir: &Path, file_name: &str, label: &str, collected_at: u64) {
    let provider = provider_for_control_plane_label(label);
    let sequence =
        next_evidence_sequence(dir, CONTROL_PLANE_EVIDENCE_HARNESS, Some(provider), None);
    write_control_plane_evidence_with_time(
        &dir.join(file_name),
        label,
        provider,
        collected_at,
        sequence,
    );
}

fn write_control_plane_evidence_with_time(
    path: &Path,
    label: &str,
    provider: &str,
    collected_at: u64,
    sequence: u64,
) {
    write_json(
        path,
        serde_json::json!({
            "schema": "replica.live-control-plane.evidence",
            "version": "1.0",
            "collected_at_ms": collected_at,
            "harness": CONTROL_PLANE_EVIDENCE_HARNESS,
            "run_id": ENTERPRISE_EVIDENCE_RUN_ID,
            "sequence": sequence,
            "label": label,
            "provider": provider,
            "redacted": false,
            "args": ["crab"],
            "result": control_plane_result_for_label(label, provider)
        }),
    );
}

fn provider_for_control_plane_label(label: &str) -> &'static str {
    if is_coordinator_control_plane_label(label) {
        "dynamodb"
    } else {
        "s3"
    }
}

fn write_smoke_evidence(dir: &Path, label: &str) {
    write_smoke_evidence_with_writer_region(dir, label, None);
}

fn write_unknown_live_smoke_evidence(dir: &Path) {
    let index = std::fs::read_dir(dir).unwrap().count() + 1;
    write_json(
        &dir.join(format!("{index:03}-operator-note.json")),
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": index as u64,
            "harness": ACTIVE_ACTIVE_EVIDENCE_HARNESS,
            "run_id": ENTERPRISE_EVIDENCE_RUN_ID,
            "sequence": 1,
            "label": "operator-note",
            "redacted": true,
            "cwd": "repo",
            "args": ["operator", "note"],
            "result": {
                "schema": "replica.operator-note",
                "data": {
                    "message": "not a supported release milestone"
                }
            }
        }),
    );
}

fn write_repair_worker_deployment_evidence(path: &Path, service_template: &str) {
    write_repair_worker_deployment_evidence_with_ref(
        path,
        service_template,
        "https://evidence.example/repair-worker-deployment.json",
    );
}

fn write_repair_worker_deployment_evidence_with_ref(
    path: &Path,
    service_template: &str,
    artifact_ref: &str,
) {
    write_json(
        path,
        serde_json::json!({
            "schema": "replica.live-smoke.evidence",
            "version": "1.0",
            "collected_at_ms": 1,
            "label": "repair-worker-deployment",
            "coordinator_provider": "dynamodb",
            "redacted": false,
            "cwd": "repo",
            "args": [
                "external",
                "repair-worker-deployment-evidence",
                artifact_ref
            ],
            "result": {
                "schema": "replica.repair.worker-deployment",
                "data": {
                    "artifact_ref": artifact_ref,
                    "deployment_verified": true,
                    "service_template": service_template,
                    "template_blake3": repair_worker_template_blake3_fixture(),
                    "command_blake3": repair_worker_command_blake3_fixture(),
                    "command": repair_worker_command_fixture()
                }
            }
        }),
    );
}

fn repair_worker_template_blake3_fixture() -> &'static str {
    "1111111111111111111111111111111111111111111111111111111111111111"
}

fn alternate_repair_worker_template_blake3_fixture() -> &'static str {
    "2222222222222222222222222222222222222222222222222222222222222222"
}

fn repair_worker_command_fixture() -> Vec<String> {
    [
        "crab",
        "replica",
        "repair",
        "--from-coordinator",
        "--watch",
        "--jsonl",
        "--interval",
        "30",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn alternate_repair_worker_command_fixture() -> Vec<String> {
    [
        "crab",
        "replica",
        "repair",
        "--from-coordinator",
        "--watch",
        "--jsonl",
        "--interval",
        "60",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn repair_worker_command_blake3_fixture() -> String {
    command_blake3(&repair_worker_command_fixture())
}

fn write_smoke_evidence_with_writer_region(dir: &Path, label: &str, writer_region: Option<&str>) {
    write_smoke_evidence_with_provider_and_writer_region(
        dir,
        label,
        None,
        Some("dynamodb"),
        writer_region,
    );
}

fn write_smoke_evidence_with_provider(
    dir: &Path,
    label: &str,
    provider: Option<&str>,
    coordinator_provider: Option<&str>,
) {
    write_smoke_evidence_with_provider_and_writer_region(
        dir,
        label,
        provider,
        coordinator_provider,
        None,
    );
}

fn write_smoke_evidence_with_provider_and_writer_region(
    dir: &Path,
    label: &str,
    provider: Option<&str>,
    coordinator_provider: Option<&str>,
    writer_region: Option<&str>,
) {
    let index = std::fs::read_dir(dir).unwrap().count() + 1;
    let sequence = next_evidence_sequence(
        dir,
        smoke_harness_for_label(label),
        provider,
        coordinator_provider,
    );
    let mut value = serde_json::json!({
        "schema": "replica.live-smoke.evidence",
        "version": "1.0",
        "collected_at_ms": index,
        "harness": smoke_harness_for_label(label),
        "run_id": ENTERPRISE_EVIDENCE_RUN_ID,
        "sequence": sequence,
        "label": label,
        "redacted": false,
        "cwd": "repo",
        "args": smoke_args_for_label(label),
    });
    if label == "repair-snapshot" {
        value["args"] = serde_json::json!([
            "replica",
            "repair",
            "--from-coordinator",
            "--watch",
            "--samples",
            "1",
            "--jsonl"
        ]);
    }
    if let Some(provider) = provider {
        value["provider"] = serde_json::json!(provider);
    }
    if let Some(coordinator_provider) = coordinator_provider {
        value["coordinator_provider"] = serde_json::json!(coordinator_provider);
    }
    if label.starts_with("push-rejected-") {
        value["exit_code"] = serde_json::json!(1);
        value["stdout"] = serde_json::json!("");
        value["stderr"] = serde_json::json!(rejection_stderr_for_label(label));
    } else {
        let mut result = smoke_result_for_label(label);
        if matches!(
            label,
            "provider-hydrate-copy" | "provider-hydrate-primary-xorbs-deleted"
        ) && let Some(provider) = provider
        {
            result["data"]["provider"] = serde_json::json!(provider);
        }
        if let Some(coordinator_provider) = coordinator_provider {
            match label {
                "initial-failover-status" | "writes-enabled" | "writes-fenced" => {
                    result["data"]["coordinator"]["provider"] =
                        serde_json::json!(coordinator_provider);
                }
                "failover-fence" | "failover-resume" => {
                    result["data"]["operation"]["outcome"]["provider"] =
                        serde_json::json!(coordinator_provider);
                }
                "active-active-certification" => {
                    result["data"]["coordinator"]["provider"] =
                        serde_json::json!(coordinator_provider);
                }
                PRODUCTION_LOAD_LABEL => {
                    result["data"]["coordinator_provider"] =
                        serde_json::json!(coordinator_provider);
                }
                _ => {}
            }
        }
        if let Some(writer_region) = writer_region
            && label.starts_with("push-")
            && !label.starts_with("push-rejected-")
        {
            result["data"]["writer_region"] = serde_json::json!(writer_region);
        }
        value["result"] = result;
    }
    write_json(&dir.join(format!("{index:03}-{label}.json")), value);
}

fn smoke_args_for_label(label: &str) -> Vec<&'static str> {
    if label.starts_with("push-") {
        vec!["push", "--json"]
    } else if label.starts_with("clone-") {
        vec!["clone", "--json"]
    } else if label.starts_with("hydrate-") {
        vec!["hydrate", "--all", "--json"]
    } else if label == "failover-fence" {
        vec![
            "replica",
            "failover",
            "run",
            "--writer-unhealthy",
            "west",
            "--apply",
            "--json",
        ]
    } else if label == "failover-resume" {
        vec![
            "replica",
            "failover",
            "run",
            "--repair-verified",
            "--apply",
            "--json",
        ]
    } else if label == PRODUCTION_LOAD_LABEL {
        vec!["external", "production-load", "--json"]
    } else {
        vec!["crab"]
    }
}

fn smoke_harness_for_label(label: &str) -> &'static str {
    if is_provider_hydrate_label(label) {
        PROVIDER_HYDRATE_EVIDENCE_HARNESS
    } else if is_production_load_label(label) {
        PRODUCTION_LOAD_EVIDENCE_HARNESS
    } else {
        ACTIVE_ACTIVE_EVIDENCE_HARNESS
    }
}

fn rejection_stderr_for_label(label: &str) -> &'static str {
    if label.starts_with("push-rejected-fenced-") {
        "coordinator write admission is fenced; fail closed"
    } else {
        "non-fast-forward"
    }
}

fn control_plane_result_for_label(label: &str, provider: &str) -> serde_json::Value {
    match label {
        "storage-status" | "storage-status-after-apply" => serde_json::json!({
            "provider": provider,
            "backend_available": true,
            "checked_drift": true,
            "checks": [control_plane_check_result(provider, "storage.replication")]
        }),
        "storage-apply" => serde_json::json!({
            "provider": provider,
            "applied": true,
            "checked_drift": true,
            "actions": ["apply"]
        }),
        "storage-remove" => serde_json::json!({
            "provider": provider,
            "applied": true,
            "checked_drift": true,
            "actions": ["remove"]
        }),
        "storage-plan" | "storage-remove-plan" => serde_json::json!({
            "setup": {
                "provider": provider
            },
            "actions": ["check", "apply"]
        }),
        STORAGE_PROVIDER_LOG_LABEL => serde_json::json!({
            "schema": "replica.live-provider-log",
            "data": {
                "provider": provider,
                "scope": "storage-control-plane",
                "artifact_ref": format!("https://evidence.example/{provider}/storage-provider-log.json")
            }
        }),
        "coordinator-plan" => serde_json::json!({
            "schema": "replica.coordinator",
            "data": {"plan": {"provider": provider}}
        }),
        "coordinator-status" | "coordinator-status-after-apply" => {
            coordinator_status_result_for(provider)
        }
        "coordinator-apply" => serde_json::json!({
            "schema": "replica.coordinator",
            "data": {
                "plan": {
                    "provider": provider
                },
                "provider": provider,
                "applied": true,
                "apply_status": {
                    "provider": provider,
                    "applied": true,
                    "checked_drift": true,
                    "actions": ["apply"]
                }
            }
        }),
        "coordinator-remove" => serde_json::json!({
            "schema": "replica.coordinator.remove",
            "data": {
                "plan": {
                    "provider": provider
                },
                "provider": provider,
                "applied": true,
                "apply_status": {
                    "provider": provider,
                    "applied": true,
                    "checked_drift": true,
                    "actions": ["remove"]
                }
            }
        }),
        COORDINATOR_PROVIDER_LOG_LABEL => serde_json::json!({
            "schema": "replica.live-provider-log",
            "data": {
                "provider": provider,
                "scope": "coordinator-control-plane",
                "artifact_ref": format!("https://evidence.example/{provider}/coordinator-provider-log.json")
            }
        }),
        _ => serde_json::json!({"schema": "replica.test"}),
    }
}

fn coordinator_status_result() -> serde_json::Value {
    coordinator_status_result_for("dynamodb")
}

fn coordinator_status_result_for(provider: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": "replica.coordinator.status",
        "data": {
            "status": {
                "provider": provider,
                "backend_available": true,
                "checked_drift": true,
                "checks": [control_plane_check_result(provider, "coordinator.global-state")]
            }
        }
    })
}

fn control_plane_check_result(provider: &str, code: &str) -> serde_json::Value {
    serde_json::json!({
        "code": code,
        "state": "verified",
        "target": format!("{provider}:target"),
        "managed_resource_id": format!("crab:{provider}:{code}")
    })
}

fn smoke_result_for_label(label: &str) -> serde_json::Value {
    match label {
        "mode-active-active" => serde_json::json!({
            "schema": "replica.mode",
            "data": {
                "mode": "active-active",
                "active_active": {
                    "coordinator_configured": true,
                    "enabled_writers": 2
                }
            }
        }),
        "initial-failover-status" | "writes-enabled" => failover_status_result(true),
        "writes-fenced" => failover_status_result(false),
        "failover-fence" => failover_run_result("fence", false, false),
        "failover-resume" => failover_run_result("resume", true, true),
        "repair-service-template" => serde_json::json!({
            "schema": "replica.repair.service-template",
            "data": {
                "service_template": "systemd",
                "from_coordinator": true,
                "watch": true,
                "jsonl": true,
                "rendered": true,
                "non_mutating": true,
                "interval_seconds": 30,
                "template_blake3": repair_worker_template_blake3_fixture(),
                "command_blake3": repair_worker_command_blake3_fixture(),
                "command": repair_worker_command_fixture()
            }
        }),
        "repair-worker-deployment" => serde_json::json!({
            "schema": "replica.repair.worker-deployment",
            "data": {
                "artifact_ref": "https://evidence.example/repair-worker-deployment.json",
                "deployment_verified": true,
                "service_template": "systemd",
                "template_blake3": repair_worker_template_blake3_fixture(),
                "command_blake3": repair_worker_command_blake3_fixture(),
                "command": repair_worker_command_fixture()
            }
        }),
        "repair-snapshot" => serde_json::json!({
            "schema": "replica.repair.event",
            "type": "snapshot",
            "data": {
                "sample": 1,
                "interval_seconds": 30,
                "worker": {
                    "schema_version": REPAIR_WATCH_LEASE_SCHEMA_VERSION,
                    "worker_id": "repair-watch-test",
                    "pid": 42,
                    "lease_path": ".crab/replication/repair-watch-lease.json",
                    "acquired_at_ms": 1,
                    "heartbeat_at_ms": 2,
                    "expires_at_ms": 302000,
                    "base_interval_seconds": 30,
                    "next_interval_seconds": 30,
                    "consecutive_errors": 0,
                    "dry_run": false
                },
                "repair": {
                    "from_coordinator": true,
                    "blocked_reason": null
                }
            }
        }),
        "active-active-certification" => serde_json::json!({
            "schema": "replica.certification",
            "data": {
                "certified": true,
                "deep": true,
                "profile": "active-active",
                "gates": [
                    {
                        "code": "certification.active-active",
                        "state": "passed",
                        "message": "active-active write admission is healthy"
                    },
                    {
                        "code": "certification.doctor-findings",
                        "state": "passed",
                        "message": "doctor has no blocking findings"
                    }
                ]
            }
        }),
        PRODUCTION_LOAD_LABEL => serde_json::json!({
            "schema": "replica.production-load",
            "data": {
                "profile": "production",
                "coordinator_provider": "dynamodb",
                "repository_bytes": 1_048_576_u64,
                "file_count": 128_u64,
                "xorb_count_source": "writer-store-delta",
                "xorb_count_before": 10_u64,
                "xorb_count_after": 18_u64,
                "xorb_count": 8_u64,
                "refs_pushed": 4_u64,
                "writer_regions": 2_u64,
                "reader_regions": 2_u64,
                "clone_count": 2_u64,
                "hydrate_count": 2_u64,
                "push_latency_ms": 9_000_u64,
                "push_latency_budget_ms": 60_000_u64,
                "read_latency_ms": 7_500_u64,
                "read_latency_budget_ms": 60_000_u64
            }
        }),
        "provider-hydrate-init" => serde_json::json!({"schema": "init"}),
        "provider-hydrate-push" => serde_json::json!({
            "schema": "push",
            "data": {
                "refs_pushed": 1
            }
        }),
        "provider-hydrate-copy" => serde_json::json!({
            "schema": "replica.live-hydrate",
            "data": {
                "copied_objects": 3
            }
        }),
        "provider-hydrate-read-enabled" => serde_json::json!({
            "schema": "replica.wait",
            "data": {
                "read_enabled": true
            }
        }),
        "provider-hydrate-primary-xorbs-deleted" => serde_json::json!({
            "schema": "replica.live-hydrate",
            "data": {
                "deleted_xorbs": 1
            }
        }),
        "provider-hydrate-selected-replica" => serde_json::json!({
            "schema": "hydrate",
            "data": {
                "hydrated": 1,
                "failed": 0
            }
        }),
        label if label.starts_with("push-") => {
            let operation_id = format!("op-{label}");
            serde_json::json!({
                "schema": "push",
                "data": {
                    "refs_pushed": 1,
                    "operation_id": operation_id,
                    "coordinator_epoch": 7,
                    "writer_region": "us-west-2",
                    "commit_state": "materialized"
                }
            })
        }
        label if label.starts_with("clone-") => {
            let reader_region = reader_region_for_smoke_label(label);
            serde_json::json!({
                "schema": "clone",
                "data": {
                    "url": "crab://bucket/repo",
                    "directory": "repo",
                    "branch": label.strip_prefix("clone-").unwrap_or("main"),
                    "lazy": false,
                    "duration_ms": 1,
                    "reader_region": reader_region
                }
            })
        }
        label if label.starts_with("hydrate-") => {
            let reader_region = reader_region_for_smoke_label(label);
            serde_json::json!({
                "schema": "hydrate",
                "data": {
                    "hydrated": 1,
                    "bytes_written": 12,
                    "skipped": 0,
                    "bytes_skipped": 0,
                    "failed": 0,
                    "duration_ms": 1,
                    "reader_region": reader_region
                }
            })
        }
        _ => serde_json::json!({"schema": "replica.test"}),
    }
}

fn reader_region_for_smoke_label(label: &str) -> &'static str {
    if label.contains("feature") || label.contains("crab-live-b") {
        "us-west-2"
    } else {
        "us-east-1"
    }
}

fn failover_automation_policy_result() -> serde_json::Value {
    serde_json::json!({
        "automatic_write_failover_supported": false,
        "orchestration": FAILOVER_ORCHESTRATION,
        "split_brain_policy": FAILOVER_SPLIT_BRAIN_POLICY,
        "adr": FAILOVER_ADR
    })
}

fn failover_automation_plan_result(action: &str) -> serde_json::Value {
    serde_json::json!({
        "action": action,
        "automatic_apply_supported": matches!(action, "fence" | "repair" | "resume"),
        "reason": "test failover plan",
        "unhealthy_writers": [],
        "repair_verified": false,
        "commands": ["crab replica failover status --json"],
        "required_evidence": [
            "coordinator control-plane status with verified drift checks",
            "coordinator data-plane health from the configured linearizable backend"
        ]
    })
}

fn failover_status_result(writes_enabled: bool) -> serde_json::Value {
    serde_json::json!({
        "schema": "replica.failover",
        "data": {
            "active_active": {
                "writes_enabled": writes_enabled
            },
            "automation_policy": failover_automation_policy_result(),
            "automation_plan": failover_automation_plan_result(if writes_enabled {
                "monitor"
            } else {
                "repair"
            })
        }
    })
}

fn failover_operation_result(
    operation: &str,
    healthy: bool,
    repair_verified: bool,
) -> serde_json::Value {
    serde_json::json!({
        "schema": "replica.failover.operation",
        "data": {
            "operation": operation,
            "applied": true,
            "repair_verified": repair_verified,
            "outcome": {
                "healthy": healthy
            },
            "automation_policy": failover_automation_policy_result()
        }
    })
}

fn failover_run_result(operation: &str, healthy: bool, repair_verified: bool) -> serde_json::Value {
    serde_json::json!({
        "schema": "replica.failover.run",
        "data": {
            "apply_requested": true,
            "applied": true,
            "active_active": {
                "writes_enabled": !healthy
            },
            "automation_policy": failover_automation_policy_result(),
            "automation_plan": failover_automation_plan_result(operation),
            "operation": failover_operation_result(operation, healthy, repair_verified)["data"]
                .clone()
        }
    })
}

#[test]
fn certification_bundle_writer_creates_redacted_json_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("replication").join("certification.json");
    let mut payload = certification_payload_from_doctor(
        certified_doctor_payload(),
        CertificationProfileArg::Enterprise,
        Some(verified_enterprise_evidence_payload()),
    );

    redact_certification_payload(&mut payload);
    write_certification_bundle(&path, &payload).unwrap();

    let body = std::fs::read_to_string(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["profile"], "enterprise");
    assert_eq!(parsed["certified"], true);
    assert_eq!(parsed["redacted"], true);
    assert_eq!(parsed["evidence"]["directory"], "<redacted>");
    assert!(body.contains("<redacted>"));
    for secret in [
        "crab://primary/org/repo",
        "s3://replica/org/repo",
        "replica-live-evidence/customer-a",
    ] {
        assert!(!body.contains(secret), "{secret} leaked into certification");
    }
}

fn certification_gate_state(payload: &CertificationPayload, code: &str) -> CertificationGateState {
    payload
        .gates
        .iter()
        .find(|gate| gate.code == code)
        .map(|gate| gate.state)
        .unwrap_or_else(|| panic!("missing certification gate {code}"))
}

#[test]
fn diagnostics_bundle_writer_creates_nested_json_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("replication").join("diagnostics.json");
    let payload = diagnostics_payload_from_doctor(doctor_payload_for_test(), true);

    write_diagnostics_bundle(&path, &payload).unwrap();

    let body = std::fs::read_to_string(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["status"]["primary"], "crab://primary/org/repo");
    assert_eq!(parsed["findings"][0]["code"], "replica.unready");
    assert_eq!(
        parsed["fix_plan"][0]["command"],
        "crab replica verify --deep --name west"
    );
}

#[test]
fn diagnostics_publication_key_stays_repo_scoped() {
    assert_eq!(
        diagnostics_publication_key("/org/repo/", 1234, 42),
        "org/repo/diagnostics/replica/1234-42.json"
    );
    assert_eq!(
        diagnostics_publication_key("", 1234, 42),
        "diagnostics/replica/1234-42.json"
    );
}

#[tokio::test]
async fn diagnostics_publish_rejects_unredacted_payload() {
    let payload = diagnostics_payload_from_doctor(doctor_payload_for_test(), true);
    let cancel = CancellationToken::new();

    let err = publish_diagnostics_bundle(&payload, Some("crab://primary/org/repo"), &cancel)
        .await
        .unwrap_err();

    assert!(err.to_string().contains("requires --redact"));
}

#[tokio::test]
async fn diagnostics_publish_rejects_missing_primary() {
    let mut payload = diagnostics_payload_from_doctor(doctor_payload_for_test(), true);
    redact_diagnostics_payload(&mut payload);
    let cancel = CancellationToken::new();

    let err = publish_diagnostics_bundle(&payload, None, &cancel)
        .await
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("requires a configured primary remote")
    );
}

#[test]
fn diagnostics_redaction_removes_publication_metadata() {
    let mut payload = diagnostics_payload_from_doctor(doctor_payload_for_test(), true);
    payload.published = Some(DiagnosticsPublicationPayload {
        primary: "crab://primary/org/repo".into(),
        object_key: "org/repo/diagnostics/replica/1234-42.json".into(),
        redacted: false,
    });

    redact_diagnostics_payload(&mut payload);

    let published = payload.published.as_ref().unwrap();
    assert_eq!(published.primary, "<redacted>");
    assert_eq!(published.object_key, "<redacted>");
    assert!(published.redacted);
}

#[test]
fn diagnostics_redaction_removes_cloud_and_repo_identifiers() {
    let primary = "crab://prod-primary-bucket/acme/secret-repo";
    let replica = "s3://prod-replica-bucket/acme/secret-repo";
    let coordinator_name = "prod-crab-coordinator";
    let coordinator_url = "dynamodb://prod-crab-coordinator";
    let coordinator_target = "arn:aws:dynamodb:us-east-1:123456789012:table/prod-crab-coordinator";

    let mut doctor = doctor_payload_for_test();
    doctor.primary = Some(primary.into());
    doctor.replicas[0].url = replica.into();
    doctor.control_plane = vec![ControlPlaneStatus {
        provider: ReplicationProviderKind::S3,
        replica_name: "west".into(),
        primary: primary.into(),
        replica: replica.into(),
        backend_available: true,
        checked_drift: true,
        checks: vec![ControlPlaneCheck {
            provider: ReplicationProviderKind::S3,
            code: "provider.s3.replication-rule".into(),
            state: ControlPlaneCheckState::Verified,
            action: "put-replication-rule".into(),
            target: "arn:aws:s3:::prod-primary-bucket".into(),
            managed_resource_id: "crab:replica:west:prod-primary-bucket".into(),
            message: format!("replication rule for {primary} is verified"),
            remediation: format!(
                "rerun crab replica add --primary {primary} --replica {replica} --apply"
            ),
            progress_percent: None,
        }],
    }];
    doctor.coordinator = Some(CoordinatorControlPlaneStatus {
        provider: ManagedCoordinatorProvider::DynamoDb,
        name: coordinator_name.into(),
        url: coordinator_url.into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
        backend_available: true,
        checked_drift: true,
        checks: vec![CoordinatorControlPlaneCheck {
            provider: ManagedCoordinatorProvider::DynamoDb,
            code: "coordinator.dynamodb.global-table".into(),
            state: CoordinatorCheckState::Verified,
            action: "create-global-table".into(),
            target: coordinator_target.into(),
            managed_resource_id: "prod-crab-coordinator-global-table".into(),
            message: format!("{coordinator_target} is healthy"),
            remediation: format!(
                "run crab replica coordinator add --name {coordinator_name} --apply"
            ),
        }],
    });
    doctor.findings[0].message = format!("replica {replica} is lagging behind {primary}");
    doctor.fix_plan[0].command = Some(format!(
        "crab replica add west --primary {primary} --replica {replica} --apply"
    ));
    let mut payload = diagnostics_payload_from_doctor(doctor, true);

    redact_diagnostics_payload(&mut payload);

    let body = serde_json::to_string(&payload).unwrap();
    assert!(payload.redacted);
    assert!(body.contains("<redacted>"));
    assert_eq!(payload.status.replicas[0].name, "west");
    assert_eq!(payload.status.replicas[0].region, "us-west-2");
    for secret in [
        "prod-primary-bucket",
        "prod-replica-bucket",
        "acme/secret-repo",
        "123456789012",
        coordinator_name,
    ] {
        assert!(!body.contains(secret), "{secret} leaked into diagnostics");
    }
}

#[test]
fn repair_watch_rejects_invalid_output_modes_and_interval() {
    let mut args = repair_args();
    args.watch = true;
    args.json = true;
    assert!(validate_repair_args(&args).is_err());

    let mut args = repair_args();
    args.watch = true;
    args.from_coordinator = false;
    assert!(validate_repair_args(&args).is_err());

    let mut args = repair_args();
    args.interval = 0;
    assert!(validate_repair_args(&args).is_err());

    let mut args = repair_args();
    args.watch = true;
    args.samples = Some(0);
    assert!(validate_repair_args(&args).is_err());

    let mut args = repair_args();
    args.samples = Some(1);
    assert!(validate_repair_args(&args).is_err());

    let mut args = repair_args();
    args.watch = true;
    args.samples = Some(1);
    assert!(validate_repair_args(&args).is_ok());
}

#[test]
fn repair_watch_backoff_scales_with_consecutive_errors() {
    assert_eq!(repair_watch_next_interval_seconds(10, 0), 10);
    assert_eq!(repair_watch_next_interval_seconds(10, 1), 20);
    assert_eq!(repair_watch_next_interval_seconds(10, 2), 40);
    assert_eq!(repair_watch_next_interval_seconds(30, 8), 300);
}

#[test]
fn repair_watch_lease_blocks_unexpired_worker_and_reclaims_stale() {
    let tmp = tempfile::tempdir().unwrap();
    let lease_path = tmp.path().join("repair-watch-lease.json");
    let mut args = repair_args();
    args.watch = true;
    args.interval = 10;

    let first = acquire_repair_watch_lease_at(&lease_path, &args, "worker-a", 1_000).unwrap();
    let err = acquire_repair_watch_lease_at(&lease_path, &args, "worker-b", 2_000)
        .unwrap_err()
        .to_string();
    assert!(err.contains("lease is held by worker-a"));
    drop(first);

    let stale = RepairWatchWorkerState {
        schema_version: REPAIR_WATCH_LEASE_SCHEMA_VERSION,
        worker_id: "stale-worker".into(),
        pid: 123,
        lease_path: lease_path.display().to_string(),
        acquired_at_ms: 1_000,
        heartbeat_at_ms: 1_000,
        expires_at_ms: 2_000,
        base_interval_seconds: 10,
        next_interval_seconds: 10,
        consecutive_errors: 0,
        dry_run: false,
    };
    write_repair_watch_lease(&lease_path, &stale).unwrap();
    let reclaimed = acquire_repair_watch_lease_at(&lease_path, &args, "worker-b", 3_000).unwrap();

    assert_eq!(reclaimed.state.worker_id, "worker-b");
}

#[test]
fn repair_watch_heartbeat_stops_after_lease_takeover() {
    let tmp = tempfile::tempdir().unwrap();
    let lease_path = tmp.path().join("repair-watch-lease.json");
    let mut args = repair_args();
    args.watch = true;

    let mut guard = acquire_repair_watch_lease_at(&lease_path, &args, "worker-a", 1_000).unwrap();
    let takeover = RepairWatchWorkerState {
        schema_version: REPAIR_WATCH_LEASE_SCHEMA_VERSION,
        worker_id: "worker-b".into(),
        pid: 456,
        lease_path: lease_path.display().to_string(),
        acquired_at_ms: 2_000,
        heartbeat_at_ms: 2_000,
        expires_at_ms: 3_000,
        base_interval_seconds: args.interval,
        next_interval_seconds: args.interval,
        consecutive_errors: 0,
        dry_run: false,
    };
    write_repair_watch_lease(&lease_path, &takeover).unwrap();

    let err = guard
        .heartbeat_at(2_100, 0, args.interval)
        .unwrap_err()
        .to_string();
    assert!(err.contains("lease was taken over by worker-b"));
}

#[test]
fn repair_service_template_systemd_runs_jsonl_watch_worker() {
    let mut args = repair_args();
    args.service_template = Some(RepairServiceTemplateArg::Systemd);
    args.service_name = "crab-repair-prod".into();
    args.working_directory = Some(PathBuf::from("/srv/crab repo"));
    args.interval = 45;

    let template = repair_service_template(&args).unwrap();

    assert!(template.contains("Description=Crab active-active replica repair worker"));
    assert!(template.contains("WorkingDirectory=/srv/crab repo"));
    assert!(template.contains(
        "ExecStart=/usr/bin/env crab replica repair --from-coordinator --watch --jsonl --interval 45"
    ));
    assert!(template.contains("Restart=always"));
}

#[test]
fn repair_service_template_launchd_escapes_service_fields() {
    let mut args = repair_args();
    args.service_template = Some(RepairServiceTemplateArg::Launchd);
    args.service_name = "com.example.crab&repair".into();
    args.working_directory = Some(PathBuf::from("/Users/example/Crab & Repo"));

    let template = repair_service_template(&args).unwrap();

    assert!(template.contains("<key>KeepAlive</key><true/>"));
    assert!(template.contains("<string>com.example.crab&amp;repair</string>"));
    assert!(template.contains("<string>/Users/example/Crab &amp; Repo</string>"));
    assert!(template.contains("<string>--jsonl</string>"));
}

#[test]
fn repair_service_template_kubernetes_normalizes_name_and_image() {
    let mut args = repair_args();
    args.service_template = Some(RepairServiceTemplateArg::Kubernetes);
    args.service_name = "Crab Repair Prod!".into();
    args.container_image = "registry.example.com/crab:prod".into();
    args.working_directory = Some(PathBuf::from("/workspace/repo"));
    args.dry_run = true;

    let template = repair_service_template(&args).unwrap();

    assert!(template.contains("name: crab-repair-prod"));
    assert!(template.contains("image: \"registry.example.com/crab:prod\""));
    assert!(template.contains("workingDir: \"/workspace/repo\""));
    assert!(template.contains("        - \"--dry-run\""));
}

#[test]
fn repair_service_template_validation_requires_from_coordinator() {
    let mut args = repair_args();
    args.service_template = Some(RepairServiceTemplateArg::Systemd);
    args.from_coordinator = false;

    let err = validate_repair_args(&args).unwrap_err().to_string();

    assert!(err.contains("--service-template requires --from-coordinator"));
}

#[test]
fn replica_health_transitions_report_state_changes_only() {
    let previous = vec![
        replica_health_for("west", ReplicaHealthState::Ready, "ready"),
        replica_health_for("east", ReplicaHealthState::Lagging, "behind"),
    ];
    let current = vec![
        replica_health_for("west", ReplicaHealthState::PolicyDrift, "rule drifted"),
        replica_health_for("east", ReplicaHealthState::Lagging, "still behind"),
        replica_health_for("central", ReplicaHealthState::Ready, "new replica"),
    ];

    let transitions = replica_health_transitions(2, &previous, &current);

    assert_eq!(transitions.len(), 1);
    assert_eq!(transitions[0].sample, 2);
    assert_eq!(transitions[0].name, "west");
    assert_eq!(transitions[0].previous_state, ReplicaHealthState::Ready);
    assert_eq!(transitions[0].state, ReplicaHealthState::PolicyDrift);
    assert_eq!(transitions[0].reason, "rule drifted");
}

#[test]
fn replica_health_classifies_alert_friendly_states() {
    let mut disabled = replica_status(true);
    disabled.read_enabled = false;
    assert_eq!(
        classify_replica_health(&disabled, None).state,
        ReplicaHealthState::Disabled
    );

    let mut auth_failed = replica_status(true);
    auth_failed.last_fallback_reason = Some("permission denied by replica".into());
    auth_failed.last_fallback_class = Some(ReplicaFallbackClass::Auth);
    assert_eq!(
        classify_replica_health(&auth_failed, Some(&verified_control_plane_status())).state,
        ReplicaHealthState::AuthFailed
    );

    let mut drifted = verified_control_plane_status();
    drifted.checks = vec![provider_check(
        "provider.s3.replication-rule",
        ControlPlaneCheckState::Drifted,
    )];
    assert_eq!(
        classify_replica_health(&replica_status(true), Some(&drifted)).state,
        ReplicaHealthState::PolicyDrift
    );

    let mut backfill = replica_status(true);
    backfill.backfill_required = true;
    let mut backfill_status = verified_control_plane_status();
    backfill_status.checks = vec![provider_check(
        "provider.s3.batch-replication",
        ControlPlaneCheckState::Unknown,
    )];
    assert_eq!(
        classify_replica_health(&backfill, Some(&backfill_status)).state,
        ReplicaHealthState::BackfillRunning
    );

    let mut lagging = replica_status(false);
    lagging.lag_generations = Some(3);
    assert_eq!(
        classify_replica_health(&lagging, Some(&verified_control_plane_status())).state,
        ReplicaHealthState::Lagging
    );

    let mut partial = replica_status(false);
    partial.lag_generations = Some(0);
    partial.last_fallback_reason = Some("missing referenced xorb".into());
    partial.last_fallback_class = Some(ReplicaFallbackClass::MissingObject);
    assert_eq!(
        classify_replica_health(&partial, Some(&verified_control_plane_status())).state,
        ReplicaHealthState::Partial
    );

    let mut ready = replica_status(true);
    ready.lag_generations = Some(0);
    ready.last_fallback_reason = None;
    ready.last_fallback_class = None;
    assert_eq!(
        classify_replica_health(&ready, Some(&verified_control_plane_status())).state,
        ReplicaHealthState::Ready
    );
}

#[test]
fn doctor_findings_report_missing_primary_and_replication_config() {
    let active_active = active_active_status(None);

    let findings = doctor_findings(
        None,
        None,
        &[],
        &[],
        None,
        None,
        None,
        &active_active,
        false,
    );

    assert_eq!(
        finding_with_code(&findings, "replication.primary_missing").severity,
        DoctorSeverity::Error
    );
    assert_eq!(
        finding_with_code(&findings, "replication.not_configured").severity,
        DoctorSeverity::Error
    );
}

#[tokio::test]
async fn doctor_findings_report_unready_replica_and_fallback_history() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(false)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(false)],
        &[control_plane_status().await],
        None,
        None,
        None,
        &active_active,
        false,
    );

    assert_eq!(
        finding_with_code(&findings, "replica.read_disabled").severity,
        DoctorSeverity::Warning
    );
    assert_eq!(
        finding_with_code(&findings, "replica.not_ready").severity,
        DoctorSeverity::Error
    );
    assert_eq!(
        finding_with_code(&findings, "replica.fallback_observed").severity,
        DoctorSeverity::Warning
    );
    assert_eq!(
        finding_with_code(&findings, "provider.control_plane_unavailable").severity,
        DoctorSeverity::Warning
    );
    assert_eq!(
        finding_with_code(&findings, "replica.cache_hit_unverified").severity,
        DoctorSeverity::Warning
    );
}

#[test]
fn doctor_findings_preserve_provider_status_probe_failure() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));
    let mut failed_check = provider_check(
        "provider.s3.replication-rule",
        ControlPlaneCheckState::Unknown,
    );
    failed_check.message =
        "S3 control-plane status failed: AccessDenied missing s3:GetReplicationConfiguration"
            .into();
    let failed_status = ControlPlaneStatus {
        provider: ReplicationProviderKind::S3,
        replica_name: "west".into(),
        primary: "crab://primary/org/repo".into(),
        replica: "s3://replica/org/repo".into(),
        backend_available: false,
        checked_drift: false,
        checks: vec![failed_check],
    };

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(true)],
        &[failed_status],
        None,
        None,
        None,
        &active_active,
        false,
    );

    let finding = finding_with_code(&findings, "provider.control_plane_unavailable");
    assert_eq!(finding.severity, DoctorSeverity::Warning);
    assert!(
        finding
            .message
            .contains("missing s3:GetReplicationConfiguration")
    );
    assert!(
        finding
            .remediation
            .as_deref()
            .is_some_and(|remediation| remediation.contains("credentials"))
    );
}

#[test]
fn doctor_findings_report_benign_cache_hit_when_provider_is_verified() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(true)],
        &[verified_control_plane_status()],
        None,
        None,
        None,
        &active_active,
        false,
    );

    assert_eq!(
        finding_with_code(&findings, "replica.cache_hit").severity,
        DoctorSeverity::Info
    );
    assert!(
        findings
            .iter()
            .all(|finding| finding.code != "replica.cache_hit_unverified")
    );
}

#[test]
fn doctor_findings_warn_when_cached_readiness_has_provider_drift() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));
    let mut drifted = verified_control_plane_status();
    drifted.checks = vec![provider_check(
        "provider.s3.replication-rule",
        ControlPlaneCheckState::Drifted,
    )];

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(true)],
        &[drifted],
        None,
        None,
        None,
        &active_active,
        false,
    );

    let cache_finding = finding_with_code(&findings, "replica.cache_hit_unverified");
    assert_eq!(cache_finding.severity, DoctorSeverity::Warning);
    assert!(
        cache_finding
            .remediation
            .as_deref()
            .is_some_and(|remediation| remediation.contains("provider check"))
    );
}

#[test]
fn doctor_findings_report_coordinator_state_pressure() {
    let replication = active_active_replication();
    let active_active = ActiveActiveStatus {
        mode: ReplicationMode::ActiveActive,
        coordinator_configured: true,
        coordinator_ready: true,
        writes_enabled: true,
        enabled_writers: 1,
        reason: None,
    };
    let coordinator_health = coordinator_health_with_summary(950, Some(1_000), 80, 100);

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &[],
        None,
        None,
        Some(&coordinator_health),
        &active_active,
        true,
    );

    assert_eq!(
        finding_with_code(&findings, "coordinator.state_size_critical").severity,
        DoctorSeverity::Error
    );
    assert_eq!(
        finding_with_code(&findings, "coordinator.completed_operations_high").severity,
        DoctorSeverity::Warning
    );
}

#[test]
fn doctor_findings_warn_before_coordinator_state_is_critical() {
    let replication = active_active_replication();
    let active_active = ActiveActiveStatus {
        mode: ReplicationMode::ActiveActive,
        coordinator_configured: true,
        coordinator_ready: true,
        writes_enabled: true,
        enabled_writers: 1,
        reason: None,
    };
    let coordinator_health = coordinator_health_with_summary(800, Some(1_000), 1, 100);

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &[],
        None,
        None,
        Some(&coordinator_health),
        &active_active,
        true,
    );

    assert_eq!(
        finding_with_code(&findings, "coordinator.state_size_high").severity,
        DoctorSeverity::Warning
    );
    assert!(
        findings
            .iter()
            .all(|finding| finding.code != "coordinator.state_size_critical")
    );
}

#[test]
fn doctor_fix_plan_recommends_verify_and_wait_for_disabled_unready_replica() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(false)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));
    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(false)],
        &[],
        None,
        None,
        None,
        &active_active,
        false,
    );

    let plan = doctor_fix_plan(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        None,
        &findings,
    );

    assert!(plan.iter().any(|action| {
        action.code == "replica.read_disabled"
            && action.command.as_deref() == Some("crab replica wait west --enable-read")
    }));
    assert!(plan.iter().any(|action| {
        action.code == "replica.not_ready"
            && action.command.as_deref() == Some("crab replica verify --deep --name west")
    }));
}

#[test]
fn doctor_fix_plan_recommends_deep_doctor_for_unverified_cache_hit() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    let findings = vec![finding(
        "replica.cache_hit_unverified",
        DoctorSeverity::Warning,
        "replica west readiness came from local cache while provider status is not verified",
        Some("west".into()),
        Some("provider check drifted".into()),
    )];

    let plan = doctor_fix_plan(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        None,
        &findings,
    );

    assert_eq!(
        plan[0].command.as_deref(),
        Some("crab replica doctor --deep --fix-plan")
    );
}

#[test]
fn doctor_fix_plan_recommends_provider_apply_for_missing_control_plane_check() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(false)],
        ..Default::default()
    };
    let check = ControlPlaneCheck {
        provider: ReplicationProviderKind::S3,
        code: "provider.s3.replication-rule".into(),
        state: ControlPlaneCheckState::Missing,
        action: "put-replication".into(),
        target: "s3://replica/org/repo".into(),
        managed_resource_id: "crab:replica:west:replication-rule".into(),
        message: "replication rule is missing".into(),
        remediation: "rerun crab replica add --apply".into(),
        progress_percent: None,
    };
    let status = ControlPlaneStatus {
        provider: ReplicationProviderKind::S3,
        replica_name: "west".into(),
        primary: "crab://primary/org/repo".into(),
        replica: "s3://replica/org/repo".into(),
        backend_available: true,
        checked_drift: true,
        checks: vec![check.clone()],
    };
    let findings = vec![finding(
        &check.code,
        DoctorSeverity::Error,
        check.message.clone(),
        Some("west".into()),
        Some(check.remediation.clone()),
    )];

    let plan = doctor_fix_plan(
        replication.primary.as_deref(),
        Some(&replication),
        &[status],
        None,
        &findings,
    );

    assert_eq!(
        plan[0].command.as_deref(),
        Some(
            "crab replica add west --provider s3 --primary crab://primary/org/repo --replica s3://replica/org/repo --region us-west-2 --rpo standard --apply"
        )
    );
    assert!(
        plan[0]
            .cost_hints
            .iter()
            .any(|hint| hint.contains("replicated storage"))
    );
    assert!(
        plan[0]
            .risk_hints
            .iter()
            .any(|hint| hint.contains("KMS keys"))
    );
}

#[test]
fn doctor_fix_plan_recommends_coordinator_dry_run_for_drift() {
    let check = CoordinatorControlPlaneCheck {
        provider: ManagedCoordinatorProvider::DynamoDb,
        code: "coordinator.dynamodb.global-table".into(),
        state: CoordinatorCheckState::Drifted,
        action: "update-table".into(),
        target: "dynamodb://crab-coordinator".into(),
        managed_resource_id: "crab:coordinator:crab-coordinator".into(),
        message: "coordinator table drifted".into(),
        remediation: "review coordinator drift".into(),
    };
    let status = CoordinatorControlPlaneStatus {
        provider: ManagedCoordinatorProvider::DynamoDb,
        name: "crab-coordinator".into(),
        url: "dynamodb://crab-coordinator".into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
        backend_available: true,
        checked_drift: true,
        checks: vec![check.clone()],
    };
    let findings = vec![finding(
        &check.code,
        DoctorSeverity::Error,
        check.message.clone(),
        None,
        Some(check.remediation.clone()),
    )];

    let plan = doctor_fix_plan(None, None, &[], Some(&status), &findings);

    assert_eq!(
        plan[0].command.as_deref(),
        Some(
            "crab replica coordinator add --provider dynamodb --name crab-coordinator --region us-east-1 --failover-region us-west-2 --dry-run --json"
        )
    );
    assert!(
        plan[0]
            .cost_hints
            .iter()
            .any(|hint| hint.contains("DynamoDB Global Table"))
    );
    assert!(
        plan[0]
            .risk_hints
            .iter()
            .any(|hint| hint.contains("MRSC global tables"))
    );
}

#[test]
fn shell_arg_quotes_spaces_and_single_quotes() {
    assert_eq!(shell_arg("west region's"), "'west region'\\''s'");
    assert_eq!(
        shell_arg("crab://primary/org/repo"),
        "crab://primary/org/repo"
    );
}

#[test]
fn cost_estimate_includes_fast_rpo_and_backfill_meters() {
    let replica = ReplicaConfig {
        provider: ReplicationProviderKind::Gcs,
        rpo: ReplicationRpo::Fast,
        backfill: true,
        ..configured_replica(false)
    };

    let estimate = replica_cost_estimate(
        &replica,
        CostAssumptions {
            monthly_write_gb: 120.0,
            monthly_read_gb: 30.0,
            backfill_gb: 500.0,
            monthly_requests_million: 2.5,
        },
    );

    assert!(
        estimate
            .meters
            .iter()
            .any(|meter| meter.code == "gcs.turbo-replication")
    );
    assert!(
        estimate
            .meters
            .iter()
            .any(|meter| meter.code == "gcs.storage-transfer")
    );
    assert!(
        estimate
            .warnings
            .iter()
            .any(|warning| warning.contains("read-egress"))
    );
}

#[test]
fn cost_payload_totals_scale_across_selected_replicas() {
    let east = ReplicaConfig {
        name: "east".into(),
        region: "us-east-1".into(),
        ..configured_replica(true)
    };
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true), east],
        ..Default::default()
    };

    let payload = cost_payload(
        Some("crab://primary/org/repo".into()),
        &replication,
        None,
        CostAssumptions {
            monthly_write_gb: 10.0,
            monthly_read_gb: 20.0,
            backfill_gb: 30.0,
            monthly_requests_million: 4.0,
        },
    )
    .unwrap();

    assert_eq!(payload.totals.replicas, 2);
    assert_eq!(payload.totals.monthly_replicated_write_gb, 20.0);
    assert_eq!(payload.totals.monthly_replica_read_gb, 40.0);
    assert_eq!(payload.totals.one_time_backfill_gb, 60.0);
    assert_eq!(payload.totals.monthly_request_millions, 8.0);
}

#[test]
fn cost_assumptions_reject_negative_and_nan_quantities() {
    let negative = CostArgs {
        name: None,
        monthly_write_gb: -1.0,
        monthly_read_gb: 0.0,
        backfill_gb: 0.0,
        monthly_requests_million: 0.0,
        json: false,
    };
    let nan = CostArgs {
        name: None,
        monthly_write_gb: f64::NAN,
        monthly_read_gb: 0.0,
        backfill_gb: 0.0,
        monthly_requests_million: 0.0,
        json: false,
    };

    assert!(cost_assumptions_from_args(&negative).is_err());
    assert!(cost_assumptions_from_args(&nan).is_err());
}

#[test]
fn runbook_primary_outage_for_read_replica_promotes_after_verification() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_write_replica(true)],
        ..Default::default()
    };

    let payload = runbook_payload(
        RunbookScenarioArg::PrimaryOutage,
        Some("crab://primary/org/repo".into()),
        Some(&replication),
        Some("west"),
    )
    .unwrap();

    assert_eq!(payload.scenario, RunbookScenarioArg::PrimaryOutage);
    assert!(payload.steps.iter().any(|step| {
        step.command.as_deref() == Some("crab replica promote west")
            && step.requires_external_verification
    }));
    assert!(payload.steps.iter().any(|step| {
        step.command
            .as_deref()
            .is_some_and(|command| command.contains("set-primary crab://replica/org/repo"))
    }));
}

#[test]
fn runbook_primary_outage_for_active_active_fences_before_repair() {
    let replication = active_active_replication();

    let payload = runbook_payload(
        RunbookScenarioArg::PrimaryOutage,
        Some("crab://primary/org/repo".into()),
        Some(&replication),
        None,
    )
    .unwrap();

    assert_eq!(payload.mode, Some(ReplicationMode::ActiveActive));
    assert_eq!(
        payload.steps[1].command.as_deref(),
        Some("crab replica failover fence --apply --reason primary-outage")
    );
    assert!(payload.steps.iter().any(|step| step.command.as_deref()
        == Some("crab replica repair --from-coordinator --dry-run --json")));
}

#[test]
fn runbook_warns_when_multiple_replicas_need_name() {
    let east = ReplicaConfig {
        name: "east".into(),
        region: "us-east-1".into(),
        ..configured_replica(true)
    };
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true), east],
        ..Default::default()
    };

    let payload = runbook_payload(
        RunbookScenarioArg::ReplicaStale,
        Some("crab://primary/org/repo".into()),
        Some(&replication),
        None,
    )
    .unwrap();

    assert!(
        payload
            .warnings
            .iter()
            .any(|warning| warning.contains("--name <replica>"))
    );
    assert!(
        payload
            .steps
            .iter()
            .any(|step| step.command.as_deref() == Some("crab replica disable <name>"))
    );
}

#[test]
fn runbook_destination_writes_marks_bucket_cleanup_as_destructive() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };

    let payload = runbook_payload(
        RunbookScenarioArg::DestinationWrites,
        Some("crab://primary/org/repo".into()),
        Some(&replication),
        Some("west"),
    )
    .unwrap();

    assert!(payload.steps.iter().any(|step| {
        step.title == "Avoid bucket-wide Crab GC during the incident" && step.destructive
    }));
}

#[test]
fn doctor_findings_suppress_cache_hit_when_deep_checks_run() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(true)],
        ..Default::default()
    };
    let active_active = active_active_status(Some(&replication));

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[replica_status(true)],
        &[],
        None,
        None,
        None,
        &active_active,
        true,
    );

    assert!(
        findings
            .iter()
            .all(|finding| finding.code != "replica.cache_hit")
    );
}

#[test]
fn verify_failure_reason_names_unready_replicas() {
    let reason = verify_failure_reason(&[replica_status(false)]).unwrap();

    assert!(reason.contains("west"));
    assert!(reason.contains("replica manifest is stale"));
}

#[test]
fn verify_failure_reason_is_none_when_all_replicas_ready() {
    let reason = verify_failure_reason(&[replica_status(true)]);

    assert!(reason.is_none());
}

#[test]
fn verify_summary_reports_cutover_inventory_and_blockers() {
    let mut ready = replica_status(true);
    ready.name = "east".into();
    ready.provider = ReplicationProviderKind::Gcs;
    ready.region = "us-east1".into();
    ready.read_enabled = false;
    ready.lag_generations = Some(0);
    ready.readiness_object_probe_count = 3;
    ready.readiness_object_read_count = 1;
    ready.primary_fallback_bytes = 0;

    let mut blocked = replica_status(false);
    blocked.name = "west".into();
    blocked.provider = ReplicationProviderKind::S3;
    blocked.region = "us-west-2".into();
    blocked.readiness_object_probe_count = 5;
    blocked.readiness_object_read_count = 2;
    blocked.primary_fallback_bytes = 1024;

    let summary = verify_summary(&[ready, blocked], VerifyProofMode::Exhaustive, None);

    assert_eq!(summary.proof_mode, VerifyProofMode::Exhaustive);
    assert!(summary.exhaustive);
    assert_eq!(summary.sample_size, None);
    assert_eq!(summary.replica_count, 2);
    assert_eq!(summary.ready_count, 1);
    assert_eq!(summary.not_ready_count, 1);
    assert_eq!(summary.read_enabled_count, 1);
    assert_eq!(summary.max_lag_generations, Some(1));
    assert_eq!(summary.readiness_object_probe_count, 8);
    assert_eq!(summary.readiness_object_read_count, 3);
    assert_eq!(summary.primary_fallback_bytes, 1024);
    assert!(!summary.cutover_ready);
    assert_eq!(
        summary.cutover_blockers,
        vec!["west: replica manifest is stale"]
    );
    assert_eq!(summary.provider_inventory.len(), 2);
    assert_eq!(
        summary.provider_inventory[0].provider,
        ReplicationProviderKind::Gcs
    );
    assert_eq!(summary.provider_inventory[0].regions, vec!["us-east1"]);
    assert_eq!(
        summary.provider_inventory[1].provider,
        ReplicationProviderKind::S3
    );
    assert_eq!(summary.provider_inventory[1].not_ready_count, 1);
}

#[test]
fn verify_summary_marks_all_ready_replicas_cutover_ready() {
    let mut ready = replica_status(true);
    ready.lag_generations = Some(0);
    ready.last_fallback_reason = None;
    ready.primary_fallback_bytes = 0;

    let summary = verify_summary(&[ready], VerifyProofMode::Exhaustive, None);

    assert!(summary.cutover_ready);
    assert!(summary.cutover_blockers.is_empty());
    assert_eq!(summary.not_ready_count, 0);
}

#[test]
fn verify_summary_marks_sampled_runs_not_cutover_ready() {
    let mut ready = replica_status(true);
    ready.lag_generations = Some(0);
    ready.last_fallback_reason = None;

    let summary = verify_summary(&[ready], VerifyProofMode::Sampled, Some(25));

    assert_eq!(summary.proof_mode, VerifyProofMode::Sampled);
    assert!(!summary.exhaustive);
    assert_eq!(summary.sample_size, Some(25));
    assert!(!summary.cutover_ready);
    assert_eq!(
        summary.cutover_blockers,
        vec![
            "verification used a bounded object sample; rerun with --exhaustive for cutover proof"
        ]
    );
}

#[test]
fn verify_sample_size_rejects_zero() {
    let args = VerifyArgs {
        name: None,
        deep: true,
        exhaustive: false,
        sample_size: Some(0),
        json: false,
    };

    let error = verify_sample_size(&args).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("sample size must be greater than zero")
    );
}

#[tokio::test]
async fn prometheus_status_exports_replica_and_control_plane_metrics() {
    let replicas = vec![replica_status(true)];
    let control_plane = vec![control_plane_status().await];
    let health = replica_health(&replicas, &control_plane);
    let mut backfill_status =
        backfill_replica_status(&configured_replica(true), control_plane.first());
    backfill_status.progress_percent = Some(90);
    let backfill = vec![backfill_status];
    let payload = StatusPayload {
        primary: Some("crab://primary/org/repo".into()),
        replicas,
        health,
        backfill,
        control_plane,
    };

    let output = prometheus_status(&payload);

    assert!(
        output.contains(
            "crab_replica_ready{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 1"
        )
    );
    assert!(output.contains(
        "crab_replica_generation_lag{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 1"
    ));
    assert!(output.contains(
        "crab_replica_selected_total{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 3"
    ));
    assert!(output.contains(
        "crab_replica_last_selected_timestamp_ms{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 111"
    ));
    assert!(output.contains(
        "crab_replica_readiness_latency_ms{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 17"
    ));
    assert!(output.contains(
        "crab_replica_readiness_object_probe_total{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 5"
    ));
    assert!(output.contains(
        "crab_replica_readiness_object_read_total{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 2"
    ));
    assert!(output.contains(
        "crab_replica_last_fallback_class{replica=\"west\",provider=\"s3\",region=\"us-west-2\",class=\"stale-manifest\"} 1"
    ));
    assert!(output.contains(
        "crab_replica_primary_fallback_bytes_total{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 1024"
    ));
    assert!(output.contains(
        "crab_replica_control_plane_backend_available{replica=\"west\",provider=\"s3\"} 0"
    ));
    assert!(output.contains(
        "crab_replica_health_state{replica=\"west\",provider=\"s3\",region=\"us-west-2\",state=\"lagging\"} 1"
    ));
    assert!(output.contains(
        "crab_replica_backfill_state{replica=\"west\",provider=\"s3\",region=\"us-west-2\",state=\"not-required\"} 1"
    ));
    assert!(output.contains(
        "crab_replica_backfill_progress_percent{replica=\"west\",provider=\"s3\",region=\"us-west-2\"} 90"
    ));
    assert!(output.contains("crab_replica_control_plane_check_ok{"));
}

#[test]
fn prometheus_label_value_escapes_special_characters() {
    let escaped = prometheus_label_value("west\"region\\line\nnext");

    assert_eq!(escaped, "west\\\"region\\\\line\\nnext");
}

#[test]
fn promotion_requires_read_enabled_replica_unless_forced() {
    let replica = configured_replica(false);

    let err = ensure_replica_promotable(&replica, false).unwrap_err();

    assert!(err.to_string().contains("not read-enabled"));
    ensure_replica_promotable(&replica, true).unwrap();
}

#[test]
fn promotion_allows_read_enabled_replica() {
    let replica = configured_replica(true);

    ensure_replica_promotable(&replica, false).unwrap();
}

#[test]
fn promotion_plan_blocks_non_crab_url_and_missing_read_proof() {
    let replica = configured_replica(false);

    let checks = promote_plan_checks(
        &replica,
        "crab://primary/org/repo",
        false,
        false,
        Some(&verified_control_plane_status()),
    );

    assert!(
        checks
            .iter()
            .any(|check| check.code == "promote.url.write-safe" && check.blocking)
    );
    assert!(
        checks
            .iter()
            .any(|check| check.code == "promote.read-enabled" && check.blocking)
    );
}

#[test]
fn promotion_plan_warns_for_force_and_blocks_provider_drift() {
    let replica = configured_replica(false);
    let mut drifted = verified_control_plane_status();
    drifted.checks = vec![provider_check(
        "provider.s3.replication-rule",
        ControlPlaneCheckState::Drifted,
    )];

    let checks = promote_plan_checks(
        &replica,
        "crab://primary/org/repo",
        true,
        true,
        Some(&drifted),
    );

    assert!(
        checks
            .iter()
            .any(|check| check.code == "promote.read-enabled"
                && check.state == PromotePlanCheckState::Warning
                && !check.blocking)
    );
    assert!(
        checks
            .iter()
            .any(|check| check.code == "promote.provider-control-plane" && check.blocking)
    );
}

#[test]
fn promotion_planned_actions_include_verify_wait_and_force_command() {
    let actions = promote_planned_actions("west", true, false, true);

    assert_eq!(actions[0], "crab replica verify --deep --name west");
    assert!(
        actions
            .iter()
            .any(|action| action == "crab replica wait west --enable-read")
    );
    assert!(
        actions
            .iter()
            .any(|action| action == "crab replica promote west --force")
    );
}

#[test]
fn replica_promote_audit_appends_local_event() {
    let dir = tempfile::tempdir().unwrap();
    let payload = PromotePayload {
        name: "west".to_owned(),
        old_primary: "crab://primary/org/repo".to_owned(),
        new_primary: "crab://replica/org/repo".to_owned(),
        dry_run: false,
        forced: true,
        read_enabled: false,
        new_primary_is_crab_url: true,
        provider: ReplicationProviderKind::S3,
        region: "us-west-2".to_owned(),
        plan_ready: true,
        plan_checks: vec![promote_plan_check(
            "promote.read-enabled",
            PromotePlanCheckState::Warning,
            "forced promotion without local read proof",
            "verify externally",
        )],
        planned_actions: vec!["crab replica promote west --force".to_owned()],
        control_plane: None,
    };

    record_replica_promote_audit(dir.path(), &payload).unwrap();

    let events = crate::audit::read_events(&dir.path().join(default_log_path())).unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.operation, "replica.promote");
    assert_eq!(event.outcome, AuditOutcome::Success);
    assert_eq!(event.repository.as_deref(), Some("crab://replica/org/repo"));
    assert_eq!(event.details["name"], "west");
    assert_eq!(event.details["forced"], true);
    assert_eq!(
        event.details["plan_checks"][0]["code"],
        "promote.read-enabled"
    );
    assert!(event.digest_valid());
}

#[test]
fn set_primary_plan_blocks_non_crab_url_and_unconfigured_target() {
    let checks = set_primary_plan_checks(None, "crab://primary/org/repo", false, false, None);

    assert!(
        checks
            .iter()
            .any(|check| check.code == "set-primary.url.write-safe" && check.blocking)
    );
    assert!(
        checks
            .iter()
            .any(|check| check.code == "set-primary.configured-target" && check.blocking)
    );
}

#[test]
fn set_primary_plan_allows_forced_unconfigured_crab_url_with_warning() {
    let checks = set_primary_plan_checks(None, "crab://primary/org/repo", true, true, None);

    assert!(!checks.iter().any(|check| check.blocking));
    assert!(checks.iter().any(|check| {
        check.code == "set-primary.configured-target"
            && check.state == PromotePlanCheckState::Warning
    }));
}

#[test]
fn set_primary_plan_blocks_provider_drift_for_configured_replica() {
    let replica = configured_write_replica(true);
    let mut drifted = verified_control_plane_status();
    drifted.checks = vec![provider_check(
        "provider.s3.replication-rule",
        ControlPlaneCheckState::Drifted,
    )];

    let checks = set_primary_plan_checks(
        Some(&replica),
        "crab://primary/org/repo",
        true,
        false,
        Some(&drifted),
    );

    assert!(
        checks
            .iter()
            .any(|check| { check.code == "set-primary.provider-control-plane" && check.blocking })
    );
}

#[test]
fn set_primary_planned_actions_include_force_apply_command() {
    let actions = set_primary_planned_actions(
        "crab://replica/org/repo",
        Some(&configured_write_replica(false)),
        true,
        true,
    );

    assert_eq!(actions[0], "crab replica verify --deep --name west");
    assert!(
        actions
            .iter()
            .any(|action| action == "crab replica wait west --enable-read")
    );
    assert!(actions.iter().any(|action| {
        action == "crab replica set-primary crab://replica/org/repo --force --apply"
    }));
}

#[test]
fn set_primary_apply_updates_remote_and_replication_primary() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    let mut project = ProjectConfig {
        version: 1,
        remote: RemoteConfig {
            url: "crab://primary/org/repo".into(),
        },
        track: None,
        hydrate: None,
        mirror: None,
        replication: Some(crate::replication::ReplicationConfig {
            primary: Some("crab://primary/org/repo".into()),
            replicas: vec![configured_write_replica(true)],
            ..Default::default()
        }),
        auth: None,
        prefetch: None,
        workflow: None,
    };

    write_primary_to_project_config(&path, &mut project, "crab://replica/org/repo").unwrap();
    let loaded = ProjectConfig::load(&path).unwrap();

    assert_eq!(loaded.remote.url, "crab://replica/org/repo");
    assert_eq!(
        loaded.replication.unwrap().primary.as_deref(),
        Some("crab://replica/org/repo")
    );
}

#[tokio::test]
async fn doctor_findings_report_unverified_backfill() {
    let replica = backfill_replica();
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![replica],
        ..Default::default()
    };
    let control_plane =
        control_plane_statuses(replication.primary.as_deref(), Some(&replication)).await;
    let active_active = active_active_status(Some(&replication));

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &control_plane,
        None,
        None,
        None,
        &active_active,
        true,
    );

    assert_eq!(
        finding_with_code(&findings, "replica.backfill_unverified").severity,
        DoctorSeverity::Warning
    );
}

#[tokio::test]
async fn backfill_status_reports_unknown_required_backfill() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![backfill_replica()],
        ..Default::default()
    };
    let mut config = Config::default();
    config.replication = Some(replication);

    let payload = backfill_payload(Some("crab://primary/org/repo"), &config, Some("west"))
        .await
        .unwrap();
    let status = &payload.replicas[0];

    assert_eq!(status.state, BackfillState::Unknown);
    assert!(status.blocks_read_enable);
    assert_eq!(
        status.check_code.as_deref(),
        Some("provider.s3.batch-replication.unverified")
    );
    assert_eq!(status.progress_percent, None);
}

#[test]
fn backfill_status_preserves_provider_progress_percent() {
    let mut check = provider_check(
        "provider.azure.backfill.unverified",
        ControlPlaneCheckState::Missing,
    );
    check.action = "track-existing-blob-backfill".into();
    check.progress_percent = Some(90);
    let control_plane = ControlPlaneStatus {
        provider: ReplicationProviderKind::Azure,
        replica_name: "west".into(),
        primary: "azure://primary/org/repo".into(),
        replica: "azure://replica/org/repo".into(),
        backend_available: true,
        checked_drift: true,
        checks: vec![check],
    };
    let mut replica = backfill_replica();
    replica.provider = ReplicationProviderKind::Azure;
    replica.url = "azure://replica/org/repo".into();

    let status = backfill_replica_status(&replica, Some(&control_plane));

    assert_eq!(status.state, BackfillState::Missing);
    assert_eq!(status.progress_percent, Some(90));
}

#[tokio::test]
async fn backfill_status_reports_not_required_for_incremental_replica() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(false)],
        ..Default::default()
    };
    let mut config = Config::default();
    config.replication = Some(replication);

    let payload = backfill_payload(Some("crab://primary/org/repo"), &config, None)
        .await
        .unwrap();
    let status = &payload.replicas[0];

    assert_eq!(status.state, BackfillState::NotRequired);
    assert!(!status.blocks_read_enable);
}

#[tokio::test]
async fn backfill_status_rejects_unknown_replica() {
    let replication = crate::replication::ReplicationConfig {
        primary: Some("crab://primary/org/repo".into()),
        replicas: vec![configured_replica(false)],
        ..Default::default()
    };
    let mut config = Config::default();
    config.replication = Some(replication);

    let err = backfill_payload(Some("crab://primary/org/repo"), &config, Some("east"))
        .await
        .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[tokio::test]
async fn doctor_findings_report_blocked_active_active_writes() {
    let replication = active_active_replication();
    let active_active = active_active_status(Some(&replication));
    let coordinator =
        coordinator_control_plane_status_with_backends(Some(&replication), &NoCoordinatorBackends)
            .await;

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &[],
        coordinator.as_ref(),
        None,
        None,
        &active_active,
        false,
    );

    assert_eq!(
        finding_with_code(&findings, "active_active.writes_blocked").severity,
        DoctorSeverity::Error
    );
    assert_eq!(
        finding_with_code(&findings, "coordinator.control_plane_unavailable").severity,
        DoctorSeverity::Warning
    );
}

#[test]
fn doctor_findings_do_not_report_crab_auth_active_active_blocker() {
    let replication = active_active_replication();
    let active_active = ActiveActiveStatus {
        mode: ReplicationMode::ActiveActive,
        coordinator_configured: true,
        coordinator_ready: true,
        writes_enabled: true,
        enabled_writers: 1,
        reason: None,
    };

    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &[],
        None,
        None,
        None,
        &active_active,
        false,
    );
    assert!(
        findings
            .iter()
            .all(|finding| finding.code != "active_active.crab_auth_unsupported")
    );
    assert!(
        findings
            .iter()
            .all(|finding| finding.code != "active_active.writes_blocked")
    );
}

#[tokio::test]
async fn doctor_findings_preserve_coordinator_status_probe_failure() {
    let replication = active_active_replication();
    let backend = FailingCoordinatorBackend::new(
        ManagedCoordinatorProvider::DynamoDb,
        "AccessDenied: missing dynamodb:DescribeTable",
    );
    let backends = SingleCoordinatorBackend { backend: &backend };

    let probe = coordinator_control_plane_probe_with_backends(Some(&replication), &backends).await;
    let mut active_active =
        active_active_status_with_coordinator_status(Some(&replication), probe.status.as_ref());
    apply_coordinator_probe_error_to_active_active_status(
        &mut active_active,
        probe.error.as_deref(),
    );
    let findings = doctor_findings(
        replication.primary.as_deref(),
        Some(&replication),
        &[],
        &[],
        probe.status.as_ref(),
        probe.error.as_deref(),
        None,
        &active_active,
        false,
    );

    assert!(!active_active.writes_enabled);
    assert!(
        active_active
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("missing dynamodb:DescribeTable"))
    );
    let finding = finding_with_code(&findings, "coordinator.status_probe_failed");
    assert_eq!(finding.severity, DoctorSeverity::Error);
    assert!(finding.message.contains("missing dynamodb:DescribeTable"));
}

#[tokio::test]
async fn coordinator_control_plane_status_infers_dynamodb_backend() {
    let replication = active_active_replication();

    let status =
        coordinator_control_plane_status_with_backends(Some(&replication), &NoCoordinatorBackends)
            .await
            .unwrap();

    assert_eq!(status.provider, ManagedCoordinatorProvider::DynamoDb);
    assert_eq!(status.name, "crab-coordinator");
    assert!(!status.backend_available);
    assert!(
        status
            .checks
            .iter()
            .any(|check| check.code == "coordinator.dynamodb.global-table.unverified")
    );
}

#[cfg(feature = "coordinator-cosmosdb")]
#[test]
fn default_coordinator_backends_register_cosmosdb() {
    let backends = DefaultCoordinatorBackends::new();

    assert!(
        backends
            .backend_for(ManagedCoordinatorProvider::CosmosDb)
            .is_some()
    );
}

#[cfg(feature = "coordinator-spanner")]
#[test]
fn default_coordinator_backends_register_spanner() {
    let backends = DefaultCoordinatorBackends::new();

    assert!(
        backends
            .backend_for(ManagedCoordinatorProvider::Spanner)
            .is_some()
    );
}

#[test]
fn coordinator_plan_from_explicit_target_requires_complete_args() {
    let err = coordinator_plan_from_args_or_config(
        Some(CoordinatorProviderArg::Dynamodb),
        None,
        Some("us-east-1"),
        &[],
        None,
    )
    .unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
}

#[test]
fn coordinator_plan_from_config_reports_configured_dynamodb() {
    let project = ProjectConfig {
        version: 1,
        remote: RemoteConfig {
            url: "crab://primary/org/repo".into(),
        },
        track: None,
        hydrate: None,
        mirror: None,
        replication: Some(active_active_replication()),
        auth: None,
        prefetch: None,
        workflow: None,
    };

    let (plan, configured) =
        coordinator_plan_from_args_or_config(None, None, None, &[], Some(&project)).unwrap();

    assert!(configured);
    assert_eq!(plan.provider, ManagedCoordinatorProvider::DynamoDb);
    assert_eq!(plan.url, "dynamodb://crab-coordinator");
}

#[test]
fn remove_coordinator_from_project_config_disables_active_active() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    let project = ProjectConfig {
        version: 1,
        remote: RemoteConfig {
            url: "crab://primary/org/repo".into(),
        },
        track: None,
        hydrate: None,
        mirror: None,
        replication: Some(active_active_replication()),
        auth: None,
        prefetch: None,
        workflow: None,
    };
    ProjectConfig::write(&path, &project).unwrap();

    assert!(remove_coordinator_from_project_config(&path).unwrap());
    let loaded = ProjectConfig::load(&path).unwrap();
    let replication = loaded.replication.unwrap();
    assert_eq!(replication.mode, ReplicationMode::ReadReplica);
    assert!(replication.coordinator.is_none());
    assert!(replication.writers.is_empty());
}

#[test]
fn add_replica_writes_project_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    add_replica_to_project_config(
        &path,
        &add_args("s3://replica/org/repo"),
        ReplicationProviderKind::S3,
        ReplicationRpo::Standard,
    )
    .unwrap();

    let loaded = ProjectConfig::load(&path).unwrap();
    let replication = loaded.replication.unwrap();
    assert_eq!(
        replication.primary.as_deref(),
        Some("crab://primary/org/repo")
    );
    assert_eq!(replication.replicas.len(), 1);
    assert_eq!(replication.replicas[0].name, "west");
    assert!(!replication.replicas[0].backfill);
    assert!(!replication.replicas[0].read);
}

#[test]
fn add_replica_records_backfill_requirement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    let mut args = add_args("s3://replica/org/repo");
    args.backfill = true;

    add_replica_to_project_config(
        &path,
        &args,
        ReplicationProviderKind::S3,
        ReplicationRpo::Standard,
    )
    .unwrap();

    let loaded = ProjectConfig::load(&path).unwrap();
    let replication = loaded.replication.unwrap();
    assert!(replication.replicas[0].backfill);
}

#[tokio::test]
async fn backfill_cutover_blocks_unknown_batch_status() {
    let replica = backfill_replica();
    let status = control_plane_statuses(
        Some("crab://primary/org/repo"),
        Some(&crate::replication::ReplicationConfig {
            primary: Some("crab://primary/org/repo".into()),
            replicas: vec![replica.clone()],
            ..Default::default()
        }),
    )
    .await
    .into_iter()
    .next();

    let blocker = backfill_cutover_blocker(&replica, status.as_ref());

    assert!(
        blocker
            .as_deref()
            .is_some_and(|reason| reason.contains("backfill is unknown"))
    );
}

#[test]
fn backfill_cutover_allows_replicas_without_backfill() {
    let replica = configured_replica(false);

    let blocker = backfill_cutover_blocker(&replica, None);

    assert!(blocker.is_none());
}

#[test]
fn read_cutover_blocks_unready_replica() {
    let replica = configured_replica(false);
    let status = replica_status(false);

    let blocker = replica_read_cutover_blocker(&status, &replica, &[]);

    assert!(
        blocker
            .as_deref()
            .is_some_and(|reason| reason.contains("replica manifest is stale"))
    );
}

#[tokio::test]
async fn read_cutover_blocks_unverified_backfill() {
    let replica = backfill_replica();
    let status = replica_status(true);
    let control_plane = control_plane_statuses(
        Some("crab://primary/org/repo"),
        Some(&crate::replication::ReplicationConfig {
            primary: Some("crab://primary/org/repo".into()),
            replicas: vec![replica.clone()],
            ..Default::default()
        }),
    )
    .await;

    let blocker = replica_read_cutover_blocker(&status, &replica, &control_plane);

    assert!(
        blocker
            .as_deref()
            .is_some_and(|reason| reason.contains("backfill is unknown"))
    );
}

#[test]
fn read_cutover_allows_ready_replica_without_backfill() {
    let replica = configured_replica(false);
    let status = replica_status(true);

    let blocker = replica_read_cutover_blocker(&status, &replica, &[]);

    assert!(blocker.is_none());
}

#[test]
fn remove_replica_deletes_matching_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crab.toml");
    add_replica_to_project_config(
        &path,
        &add_args("s3://replica/org/repo"),
        ReplicationProviderKind::S3,
        ReplicationRpo::Standard,
    )
    .unwrap();

    assert!(remove_replica_from_project_config(&path, "west").unwrap());
    let loaded = ProjectConfig::load(&path).unwrap();
    assert!(loaded.replication.unwrap().replicas.is_empty());
}

#[tokio::test]
async fn add_replica_rejects_provider_url_mismatch() {
    let mut args = add_args("s3://replica/org/repo");
    args.provider = ProviderArg::Azure;
    args.dry_run = true;

    let err = run_add(&args).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("provider azure does not match replica URL scheme")
    );
}

#[tokio::test]
async fn add_apply_fails_closed_before_config_write() {
    let mut args = add_args("az://replica/org/repo");
    args.provider = ProviderArg::Azure;
    args.apply = true;

    let err = run_add(&args).await.unwrap_err();

    assert!(matches!(err, CrabError::Configuration { .. }));
    assert!(
        err.to_string()
            .contains("backend is not wired or configured")
    );
    assert!(err.to_string().contains("no cloud resources were changed"));
}

#[tokio::test]
async fn coordinator_add_apply_fails_closed_without_backend() {
    let args = CoordinatorAddArgs {
        provider: CoordinatorProviderArg::Dynamodb,
        name: "crab-coordinator".into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
        dry_run: false,
        apply: true,
        json: false,
    };

    let err = run_coordinator_add_with_backends(&args, &NoCoordinatorBackends)
        .await
        .unwrap_err();

    assert!(err.to_string().contains("coordinator apply backend"));
}

#[tokio::test]
async fn coordinator_add_apply_uses_verified_backend() {
    let args = CoordinatorAddArgs {
        provider: CoordinatorProviderArg::Dynamodb,
        name: "crab-coordinator".into(),
        region: "us-east-1".into(),
        failover_regions: vec!["us-west-2".into()],
        dry_run: false,
        apply: true,
        json: false,
    };
    let backend = VerifiedCoordinatorBackend::new(ManagedCoordinatorProvider::DynamoDb);
    let backends = SingleCoordinatorBackend { backend: &backend };

    run_coordinator_add_with_backends(&args, &backends)
        .await
        .unwrap();
}

#[tokio::test]
async fn coordinator_status_uses_verified_backend_for_active_active() {
    let replication = active_active_replication();
    let backend = VerifiedCoordinatorBackend::new(ManagedCoordinatorProvider::DynamoDb);
    let backends = SingleCoordinatorBackend { backend: &backend };

    let status = coordinator_control_plane_status_with_backends(Some(&replication), &backends)
        .await
        .unwrap();

    assert!(status.backend_available);
    assert!(status.checked_drift);
    assert!(
        status
            .checks
            .iter()
            .all(|check| check.state == CoordinatorCheckState::Verified)
    );
}

#[tokio::test]
async fn coordinator_remove_apply_uses_verified_backend() {
    let plan =
        dynamodb_coordinator_plan("crab-coordinator", "us-east-1", &["us-west-2".to_owned()]);
    let remove_plan = coordinator_control_plane_remove_plan(&plan);
    let backend = VerifiedCoordinatorBackend::new(ManagedCoordinatorProvider::DynamoDb);
    let backends = SingleCoordinatorBackend { backend: &backend };

    let status = remove_coordinator_plan_with_backends(&remove_plan, &backends)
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
fn parse_writer_spec_accepts_name_url_region() {
    let writer =
        parse_writer_spec("west=crab://bucket/repo,region=us-west-2,enabled=false").unwrap();

    assert_eq!(writer.name, "west");
    assert_eq!(writer.url, "crab://bucket/repo");
    assert_eq!(writer.region, "us-west-2");
    assert!(!writer.enabled);
}

#[test]
fn parse_writer_spec_requires_region() {
    let err = parse_writer_spec("west=crab://bucket/repo").unwrap_err();

    assert!(err.to_string().contains("requires region"));
}

#[test]
fn coordinator_repair_payload_preserves_materialization_actions() {
    let writer = active_active_replication().writers[0].clone();
    let plan = ActiveActiveRepairPlan {
        coordinator_epoch: 9,
        actions: vec![crate::replication::ActiveActiveRepairAction {
            operation_id: "op-1".into(),
            commit_sequence: 1,
            region: "us-east-1".into(),
            writer,
            source_region: "us-west-2".into(),
            refs: Vec::new(),
            uploaded_objects: vec!["xorbs/aa/object".into()],
            capsule_publication:
                crab_coordination::write_coordinator::CoordinatedCapsulePublication {
                    base_root_digest: "1".repeat(64),
                    transaction_id: "2".repeat(64),
                    activation_id: "3".repeat(64),
                    run_hash: "4".repeat(64),
                    run_size: 1024,
                },
        }],
    };

    let payload = repair_payload_from_coordinator_plan(true, Some(plan.clone()), None);

    assert_eq!(payload.coordinator_plan.as_ref(), Some(&plan));
    assert_eq!(payload.planned_actions.len(), 1);
    assert!(payload.planned_actions[0].contains(&format!(
        "Capsule transaction {} at commit 1",
        "2".repeat(64)
    )));
    assert!(payload.blocked_reason.is_none());
}

#[test]
fn coordinator_repair_payload_reports_missing_snapshot_adapter() {
    let payload = repair_payload_from_coordinator_plan(
        true,
        None,
        Some("managed coordinator repair snapshot adapter is not wired".into()),
    );

    assert!(payload.coordinator_plan.is_none());
    assert!(
        payload
            .blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not wired"))
    );
    assert!(
        payload
            .planned_actions
            .iter()
            .any(|action| action.contains("per-region repair plan"))
    );
}

#[test]
fn failover_planned_actions_describe_fence_and_resume() {
    let fence = failover_planned_actions(
        ActiveActiveFailoverOperation::Fence,
        "dynamodb://crab-coordinator",
        "org/repo",
    );
    let resume = failover_planned_actions(
        ActiveActiveFailoverOperation::Resume,
        "dynamodb://crab-coordinator",
        "org/repo",
    );

    assert!(
        fence
            .iter()
            .any(|action| action.contains("increment coordinator epoch"))
    );
    assert!(
        resume
            .iter()
            .any(|action| action.contains("mark writes healthy"))
    );
    assert!(
        resume
            .iter()
            .any(|action| action.contains("--repair-verified"))
    );
}

#[test]
fn failover_resume_apply_requires_repair_verified_confirmation() {
    let err =
        validate_failover_apply_confirmation(ActiveActiveFailoverOperation::Resume, true, false)
            .unwrap_err();

    assert!(err.to_string().contains("--repair-verified"));
    validate_failover_apply_confirmation(ActiveActiveFailoverOperation::Resume, true, true)
        .unwrap();
    validate_failover_apply_confirmation(ActiveActiveFailoverOperation::Resume, false, false)
        .unwrap();
    validate_failover_apply_confirmation(ActiveActiveFailoverOperation::Fence, true, false)
        .unwrap();
}

#[test]
fn failover_plan_monitors_healthy_coordinator_without_external_signal() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(true, true, true);

    let decision = failover_automation_decision(&snapshot, Some(&replication), &[], false);

    assert_eq!(decision.action, FailoverAutomationAction::Monitor);
    assert!(!decision.automatic_apply_supported);
    assert!(decision.reason.contains("healthy"));
}

#[test]
fn failover_plan_recommends_fence_for_verified_unhealthy_writer_signal() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(true, true, true);

    let decision =
        failover_automation_decision(&snapshot, Some(&replication), &["west".into()], false);

    assert_eq!(decision.action, FailoverAutomationAction::Fence);
    assert!(decision.automatic_apply_supported);
    assert!(decision.commands.iter().any(|command| {
        command.contains("failover fence") && command.contains("writer-unhealthy:west")
    }));
}

#[test]
fn failover_plan_holds_for_unknown_unhealthy_writer_signal() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(true, true, true);

    let decision = failover_automation_decision(
        &snapshot,
        Some(&replication),
        &["disabled".into(), "missing".into()],
        false,
    );

    assert_eq!(decision.action, FailoverAutomationAction::Hold);
    assert!(!decision.automatic_apply_supported);
    assert!(decision.reason.contains("unknown or disabled"));
}

#[test]
fn failover_plan_recommends_repair_when_coordinator_is_fenced() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(false, true, false);

    let decision = failover_automation_decision(&snapshot, Some(&replication), &[], false);

    assert_eq!(decision.action, FailoverAutomationAction::Repair);
    assert!(decision.automatic_apply_supported);
    assert!(decision.commands.iter().any(|command| {
        command.contains("repair --from-coordinator") && command.contains("--dry-run")
    }));
}

#[test]
fn failover_plan_recommends_resume_after_repair_proof() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(false, true, false);

    let decision = failover_automation_decision(&snapshot, Some(&replication), &[], true);

    assert_eq!(decision.action, FailoverAutomationAction::Resume);
    assert!(decision.automatic_apply_supported);
    assert!(decision.repair_verified);
    assert!(decision.commands.iter().any(|command| {
        command.contains("failover resume") && command.contains("--repair-verified")
    }));
}

#[test]
fn failover_plan_holds_without_linearizable_health() {
    let replication = active_active_replication_for_failover_plan();
    let snapshot = failover_snapshot(true, false, true);

    let decision =
        failover_automation_decision(&snapshot, Some(&replication), &["west".into()], false);

    assert_eq!(decision.action, FailoverAutomationAction::Hold);
    assert!(!decision.automatic_apply_supported);
    assert!(decision.reason.contains("linearizable"));
}

#[test]
fn failover_run_apply_blocks_hold_and_monitor_decisions() {
    let replication = active_active_replication_for_failover_plan();
    let monitor_snapshot = failover_snapshot(true, true, true);
    let monitor = failover_automation_decision(&monitor_snapshot, Some(&replication), &[], false);
    let hold_snapshot = failover_snapshot(true, false, true);
    let hold =
        failover_automation_decision(&hold_snapshot, Some(&replication), &["west".into()], false);

    assert!(failover_automation_apply_blocker(&monitor, true).is_some());
    assert!(failover_automation_apply_blocker(&hold, true).is_some());
    assert!(failover_automation_apply_blocker(&monitor, false).is_none());
}

#[test]
fn failover_run_apply_allows_actionable_decisions() {
    let replication = active_active_replication_for_failover_plan();
    let healthy = failover_snapshot(true, true, true);
    let fenced = failover_snapshot(false, true, false);
    let fence = failover_automation_decision(&healthy, Some(&replication), &["west".into()], false);
    let repair = failover_automation_decision(&fenced, Some(&replication), &[], false);
    let resume = failover_automation_decision(&fenced, Some(&replication), &[], true);

    assert!(failover_automation_apply_blocker(&fence, true).is_none());
    assert!(failover_automation_apply_blocker(&repair, true).is_none());
    assert!(failover_automation_apply_blocker(&resume, true).is_none());
}

#[test]
fn failover_policy_disables_automatic_write_failover() {
    let policy = failover_automation_policy();

    assert!(!policy.automatic_write_failover_supported);
    assert_eq!(policy.orchestration, "manual-fence-repair-resume");
    assert_eq!(policy.split_brain_policy, "fail-closed");
    assert!(
        policy
            .required_operator_steps
            .iter()
            .any(|step| step.contains("fence writes"))
    );
    assert_eq!(
        policy.adr,
        "crab/docs/design/replica-active-active-failover.md"
    );
}

fn active_active_replication_for_failover_plan() -> ReplicationConfig {
    let mut replication = active_active_replication();
    replication.writers.push(WriterConfig {
        name: "west".into(),
        url: "s3://replica/org/repo".into(),
        region: "us-west-2".into(),
        enabled: true,
    });
    replication.writers.push(WriterConfig {
        name: "disabled".into(),
        url: "s3://disabled/org/repo".into(),
        region: "us-west-1".into(),
        enabled: false,
    });
    replication
}

fn failover_snapshot(
    healthy: bool,
    linearizable: bool,
    writes_enabled: bool,
) -> FailoverStatusSnapshot {
    FailoverStatusSnapshot {
        active_active: ActiveActiveStatus {
            mode: ReplicationMode::ActiveActive,
            coordinator_configured: true,
            coordinator_ready: writes_enabled,
            writes_enabled,
            enabled_writers: 2,
            reason: if writes_enabled {
                None
            } else {
                Some("coordinator data-plane health does not admit active-active writes".into())
            },
        },
        replication: Some(active_active_replication_for_failover_plan()),
        coordinator: None,
        coordinator_health: Some(CoordinatorHealth {
            healthy,
            epoch: 7,
            linearizable,
            reason: None,
            state_summary: None,
        }),
    }
}
