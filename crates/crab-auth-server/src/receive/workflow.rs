use std::time::Duration;

use crab_auth::{PushFinalizeResponse, PushRefUpdate};
use crab_coordination::{GcFenceHeartbeat, GcFenceLease};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::capsule::{commit_capsule_candidate, verify_capsule_candidate};
use super::{
    PreparedViewScope, ReceiveContext, conflict, invalid, parse_active_active_receive_config,
};
use crate::error::{AuthServerError, Result};

const GC_FENCE_TTL: Duration = crab_coordination::DEFAULT_GC_FENCE_TTL;

struct ReceiveFenceLease {
    lease: GcFenceLease,
    heartbeat: GcFenceHeartbeat,
}

impl ReceiveFenceLease {
    async fn release(self) -> Result<()> {
        self.heartbeat.stop().await;
        self.lease.release().await.map_err(Into::into)
    }
}

struct ReceiveWriterFences {
    global: ReceiveFenceLease,
    repo: ReceiveFenceLease,
}

impl ReceiveWriterFences {
    async fn acquire(ctx: &ReceiveContext, cancel: &CancellationToken) -> Result<Self> {
        let global = GcFenceLease::acquire_writer(
            ctx.store().inner(),
            ctx.router().global_prefix(),
            GC_FENCE_TTL,
        )
        .await
        .map_err(AuthServerError::from)?;
        let global_heartbeat = GcFenceHeartbeat::spawn(&global, cancel.clone(), GC_FENCE_TTL / 3);
        let repo = match GcFenceLease::acquire_writer(
            ctx.store().inner(),
            ctx.repo_prefix(),
            GC_FENCE_TTL,
        )
        .await
        .map_err(AuthServerError::from)
        {
            Ok(repo) => repo,
            Err(error) => {
                global_heartbeat.stop().await;
                let _ = global.release().await;
                return Err(error);
            }
        };
        let repo_heartbeat = GcFenceHeartbeat::spawn(&repo, cancel.clone(), GC_FENCE_TTL / 3);
        Ok(Self {
            global: ReceiveFenceLease {
                lease: global,
                heartbeat: global_heartbeat,
            },
            repo: ReceiveFenceLease {
                lease: repo,
                heartbeat: repo_heartbeat,
            },
        })
    }

    async fn release(self) -> Result<()> {
        let repo_result = self.repo.release().await;
        let global_result = self.global.release().await;
        match repo_result {
            Err(error) => Err(error),
            Ok(()) => global_result,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VerifiedCapsuleReceiveEvidence {
    schema_version: u32,
    repo_prefix: String,
    push_id: String,
    source_plan_digest: String,
    prepare_digest: String,
    base_root_digest: String,
    transaction_id: String,
    run_hash: String,
    changed_paths: Vec<String>,
    replication_objects: Vec<String>,
}

/// Prepared protected-push receive state returned to the helper.
pub struct PreparedReceive {
    pub source_generation: u64,
}

/// Verified protected-push receive state returned to the helper.
pub struct VerifiedReceive {
    pub ref_updates: Vec<PushRefUpdate>,
    pub verified_changed_paths: Vec<String>,
    pub plan_digest: String,
    pub verified_staged_bytes: u64,
}

fn prepare_digest(prepare: &super::PushPrepareRecord) -> Result<String> {
    let bytes = serde_json::to_vec(prepare)
        .map_err(|error| invalid(format!("prepare record serialize failed: {error}")))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

async fn write_verified_capsule_receive_evidence(
    ctx: &ReceiveContext,
    plan: &super::ProtectedCapsulePushPlan,
    prepare: &super::PushPrepareRecord,
    changed_paths: Vec<String>,
    replication_objects: Vec<String>,
) -> Result<String> {
    let source_plan_digest = blake3::hash(
        &serde_json::to_vec(plan)
            .map_err(|error| invalid(format!("capsule push-plan serialize failed: {error}")))?,
    )
    .to_hex()
    .to_string();
    let evidence = VerifiedCapsuleReceiveEvidence {
        schema_version: 1,
        repo_prefix: ctx.repo_prefix().to_owned(),
        push_id: ctx.push_id().to_owned(),
        source_plan_digest,
        prepare_digest: prepare_digest(prepare)?,
        base_root_digest: plan.base_root_digest.clone(),
        transaction_id: plan.transaction_id.clone(),
        run_hash: plan.run_hash.clone(),
        changed_paths,
        replication_objects,
    };
    let body = serde_json::to_vec(&evidence).map_err(|error| {
        invalid(format!(
            "verified capsule receive serialize failed: {error}"
        ))
    })?;
    let digest = blake3::hash(&body).to_hex().to_string();
    ctx.write_verified_receive(bytes::Bytes::from(body)).await?;
    Ok(digest)
}

async fn read_verified_capsule_receive_evidence(
    ctx: &ReceiveContext,
    expected_digest: &str,
    plan: &super::ProtectedCapsulePushPlan,
    prepare: &super::PushPrepareRecord,
) -> Result<VerifiedCapsuleReceiveEvidence> {
    super::validate_hash_component(expected_digest, "verified receive digest")?;
    let body = ctx.read_verified_receive().await?;
    if blake3::hash(&body).to_hex().as_str() != expected_digest {
        return Err(conflict(
            "verified capsule receive evidence changed after authorization",
        ));
    }
    let evidence: VerifiedCapsuleReceiveEvidence =
        serde_json::from_slice(&body).map_err(|error| {
            invalid(format!(
                "invalid verified capsule receive evidence: {error}"
            ))
        })?;
    let source_plan_digest = blake3::hash(
        &serde_json::to_vec(plan)
            .map_err(|error| invalid(format!("capsule push-plan serialize failed: {error}")))?,
    )
    .to_hex()
    .to_string();
    if evidence.schema_version != 1
        || evidence.repo_prefix != ctx.repo_prefix()
        || evidence.push_id != ctx.push_id()
        || evidence.source_plan_digest != source_plan_digest
        || evidence.prepare_digest != prepare_digest(prepare)?
        || evidence.base_root_digest != plan.base_root_digest
        || evidence.transaction_id != plan.transaction_id
        || evidence.run_hash != plan.run_hash
    {
        return Err(conflict(
            "capsule source state changed after protected verification",
        ));
    }
    Ok(evidence)
}

/// Prepares a protected-push receive session after view authorization.
pub async fn prepare_receive(
    ctx: &ReceiveContext,
    ref_updates: Vec<PushRefUpdate>,
    view_scope: Option<PreparedViewScope>,
) -> Result<PreparedReceive> {
    ctx.validate_root().await?;
    let record = ctx.write_prepare_record(ref_updates, view_scope).await?;
    Ok(PreparedReceive {
        source_generation: record.source_manifest_generation,
    })
}

/// Verifies a staged protected-push receive plan.
pub async fn verify_receive(ctx: &ReceiveContext) -> Result<VerifiedReceive> {
    ctx.validate_root().await?;
    let plan = ctx.read_plan_document().await?;
    let verified = verify_capsule_candidate(ctx, &plan).await?;
    let digest = write_verified_capsule_receive_evidence(
        ctx,
        &plan,
        &verified.prepare,
        verified.changed_paths.clone(),
        verified.replication_objects,
    )
    .await?;
    Ok(VerifiedReceive {
        ref_updates: plan.ref_updates,
        verified_changed_paths: verified.changed_paths,
        plan_digest: digest,
        verified_staged_bytes: verified.staged_bytes,
    })
}

/// Commits a verified protected-push receive plan.
pub async fn commit_receive(
    ctx: &ReceiveContext,
    repo_url: &str,
    plan_digest: &str,
    active_active_json: Option<&str>,
) -> Result<PushFinalizeResponse> {
    ctx.validate_root().await?;
    // Unsupported plans cannot publish; reject them before acquiring writer
    // fences so stale protocol traffic cannot mutate coordination state.
    let plan = ctx.read_plan_document().await?;
    super::validate_protected_capsule_plan_shape(&plan, ctx.repo_prefix(), ctx.push_id())?;
    let active_active = parse_active_active_receive_config(active_active_json, repo_url)?;
    let operation_cancel = CancellationToken::new();
    let fences = ReceiveWriterFences::acquire(ctx, &operation_cancel).await?;
    // The operation owns ref leases and possibly in-flight publication. Fence
    // loss requests cancellation, but cleanup and commit resolution must drain
    // before either GC fence is released.
    let operation = commit_capsule_receive(
        ctx,
        plan,
        plan_digest,
        active_active.as_ref(),
        &operation_cancel,
    )
    .await;
    let release = fences.release().await;
    match (operation, release) {
        (Ok(response), release) => {
            if let Err(error) = release {
                tracing::warn!(%error, "protected receive committed; fence cleanup requires repair");
            }
            Ok(response)
        }
        (Err(error), _) => Err(error),
    }
}

pub(super) fn check_receive_cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(crab_write::WriteError::Cancelled.into());
    }
    Ok(())
}

async fn commit_capsule_receive(
    ctx: &ReceiveContext,
    plan: super::ProtectedCapsulePushPlan,
    plan_digest: &str,
    active_active: Option<&super::ActiveActiveReceiveConfig>,
    cancel: &CancellationToken,
) -> Result<PushFinalizeResponse> {
    check_receive_cancelled(cancel)?;
    let prepare = ctx.read_prepare_record().await?;
    let evidence =
        read_verified_capsule_receive_evidence(ctx, plan_digest, &plan, &prepare).await?;
    let outcome = commit_capsule_candidate(
        ctx,
        &plan,
        active_active,
        &evidence.replication_objects,
        cancel,
    )
    .await?;
    Ok(PushFinalizeResponse::updated_with_commit_outcome(
        plan.ref_updates,
        outcome.as_ref(),
    ))
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
