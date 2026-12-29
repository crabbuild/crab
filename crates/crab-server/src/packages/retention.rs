//! Retention rules for package registries: saving and previewing them, and
//! applying them on request or from the daily sweep.

use std::{sync::Arc, time::Duration};

use uuid::Uuid;

use super::{ECOSYSTEM_OCI, PackageError, cell_identity, cells};
use crate::{
    cells::{
        Address, Error as CellError,
        package_registry::{
            PolicyUpdateOutcome, RegistryRecord,
            retention::{
                ApplyRetention, ApplyRetentionInput, PreviewRetention, PreviewRetentionInput,
                RetentionApplied, RetentionDue, RetentionPolicy, RetentionPreview,
                SetRetentionPolicy, SetRetentionPolicyInput, SweepWork,
            },
            uploads::{AckPartDeletes, DELETE_BATCH, ReapUploads},
        },
        package_registry_catalog::{ClaimDueRetention, NextRetentionDue, ScheduleRetention},
        unix_now_ms,
    },
    server::Server,
};

/// Removals by the sweep are recorded under this actor.
const SWEEP_ACTOR: &str = "retention";
/// Commands one pass sends a registry before leaving the rest to a later
/// pass, so a large backlog cannot hold up other registries.
const PASS_BATCHES: usize = 10;
const CLAIM_LIMIT: usize = 20;
const POLL: Duration = Duration::from_secs(60 * 60);

pub(crate) async fn save(
    server: &Server,
    record: &RegistryRecord,
    expected_policy_revision: u64,
    retention: Option<RetentionPolicy>,
    actor: String,
) -> Result<RegistryRecord, PackageError> {
    let cells = cells(server)?;
    if let Some(policy) = retention {
        check(record, policy)?;
        // Enroll before saving: a failure after this leaves an enrolled
        // registry without rules, which the sweep skips, never rules that
        // the sweep does not know about.
        cells
            .command::<ScheduleRetention>(
                Address::PackageRegistryCatalog,
                cell_identity()?,
                record.id,
            )
            .await?;
    }
    let outcome = cells
        .command::<SetRetentionPolicy>(
            Address::PackageRegistry(record.id),
            cell_identity()?,
            SetRetentionPolicyInput {
                expected_policy_revision,
                retention,
                actor,
            },
        )
        .await?
        .output;
    match outcome {
        PolicyUpdateOutcome::Updated(record) => Ok(record),
        PolicyUpdateOutcome::Conflict { .. } => {
            Err(PackageError::Conflict("registry policy revision changed"))
        }
        PolicyUpdateOutcome::Retired => Err(PackageError::NotFound),
    }
}

/// What `policy`, or the saved rules when it is `None`, would remove now.
pub(crate) async fn preview(
    server: &Server,
    record: &RegistryRecord,
    policy: Option<RetentionPolicy>,
    limit: usize,
) -> Result<RetentionPreview, PackageError> {
    if let Some(policy) = policy {
        check(record, policy)?;
    }
    Ok(cells(server)?
        .query::<PreviewRetention>(
            Address::PackageRegistry(record.id),
            None,
            PreviewRetentionInput { policy, limit },
        )
        .await?
        .output)
}

/// Removes what the saved rules remove now, up to one pass, and schedules
/// the registry for the sweep when more remains.
pub(crate) async fn apply(
    server: &Server,
    registry_id: Uuid,
    actor: &str,
) -> Result<RetentionApplied, PackageError> {
    let cells = cells(server)?;
    let mut applied = RetentionApplied {
        removed: 0,
        more: false,
    };
    for _ in 0..PASS_BATCHES {
        let batch = cells
            .command::<ApplyRetention>(
                Address::PackageRegistry(registry_id),
                cell_identity()?,
                ApplyRetentionInput {
                    actor: actor.to_owned(),
                },
            )
            .await?
            .output;
        applied.removed += batch.removed;
        applied.more = batch.more;
        if !batch.more {
            return Ok(applied);
        }
    }
    cells
        .command::<ScheduleRetention>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            registry_id,
        )
        .await?;
    Ok(applied)
}

/// Container images have no package versions for these rules to remove.
fn check(record: &RegistryRecord, policy: RetentionPolicy) -> Result<(), PackageError> {
    if record.ecosystem == ECOSYSTEM_OCI {
        return Err(PackageError::Invalid(
            "retention rules apply to package versions, not container images",
        ));
    }
    if !policy.is_valid() {
        return Err(PackageError::Invalid(
            "retention keeps 1 to 1000 versions and ages up to 3650 days",
        ));
    }
    Ok(())
}

/// Applies saved rules to each enrolled registry once a day. The catalog
/// hands each due registry to one replica, so replicas share the work.
pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let mut delay = Duration::from_secs(60);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            () = tokio::time::sleep(delay) => {}
        }
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            result = sweep(&server) => delay = result.unwrap_or_else(|error| {
                server.metrics.registry_retention_failure();
                tracing::warn!(%error, "package retention sweep will be retried");
                POLL
            }),
        }
    }
}

/// Runs one claim of due registries and returns how long to wait before the
/// next.
pub(crate) async fn sweep(server: &Server) -> Result<Duration, PackageError> {
    let cells = cells(server)?;
    let next = match cells
        .query::<NextRetentionDue>(Address::PackageRegistryCatalog, None, ())
        .await
    {
        Ok(observed) => observed.output,
        Err(CellError::NotInitialized) => None,
        Err(error) => return Err(error.into()),
    };
    let now = u64::try_from(unix_now_ms()?).unwrap_or_default();
    match next {
        None => return Ok(POLL),
        Some(due) if due > now => return Ok(Duration::from_millis(due - now).min(POLL)),
        Some(_) => {}
    }
    let claimed = cells
        .command::<ClaimDueRetention>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            CLAIM_LIMIT,
        )
        .await?
        .output;
    // An empty claim means another replica took the work, or this clock runs
    // ahead of the catalog's; either way, retrying at once would spin.
    if claimed.is_empty() {
        return Ok(Duration::from_secs(60));
    }
    for registry_id in claimed {
        if let Err(error) = apply_due(server, registry_id).await {
            server.metrics.registry_retention_failure();
            tracing::warn!(%registry_id, %error, "package retention was not applied");
        }
    }
    Ok(Duration::from_secs(1))
}

async fn apply_due(server: &Server, registry_id: Uuid) -> Result<(), PackageError> {
    let due = match cells(server)?
        .query::<RetentionDue>(Address::PackageRegistry(registry_id), None, ())
        .await
    {
        Ok(observed) => observed.output,
        // Retired since its rules were saved; retirement ends enrollment.
        Err(CellError::NotInitialized) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let result = match due {
        None => return Ok(()),
        Some(SweepWork::Versions) => apply(server, registry_id, SWEEP_ACTOR).await.map(drop),
        Some(SweepWork::Uploads) => reap_uploads(server, registry_id).await,
    };
    // An owner can pause content writes after the read.
    match result {
        Err(PackageError::Cell(CellError::AccessDenied)) => Ok(()),
        result => result,
    }
}

async fn reap_uploads(server: &Server, registry_id: Uuid) -> Result<(), PackageError> {
    let cells = cells(server)?;
    let address = Address::PackageRegistry(registry_id);
    for _ in 0..PASS_BATCHES {
        let keys = cells
            .command::<ReapUploads>(address, cell_identity()?, ())
            .await?
            .output;
        delete_parts(server, registry_id, &keys).await?;
        if cells
            .query::<RetentionDue>(address, None, ())
            .await?
            .output
            .is_none()
        {
            return Ok(());
        }
    }
    cells
        .command::<ScheduleRetention>(
            Address::PackageRegistryCatalog,
            cell_identity()?,
            registry_id,
        )
        .await?;
    Ok(())
}

// A completed upload is already durable. Return its original result even
// if cleanup has to finish on another replica during the next sweep.
pub(super) async fn discard_parts(server: &Server, registry_id: Uuid, keys: &[String]) {
    if let Err(error) = delete_parts(server, registry_id, keys).await {
        server.metrics.registry_retention_failure();
        tracing::warn!(%registry_id, %error, "upload part deletion deferred");
    }
}

async fn delete_parts(
    server: &Server,
    registry_id: Uuid,
    keys: &[String],
) -> Result<(), PackageError> {
    let storage = super::package_storage(server)?;
    for batch in keys.chunks(DELETE_BATCH) {
        for key in batch {
            match storage
                .store
                .delete(&object_store::path::Path::from(key.clone()))
                .await
            {
                Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {}
                Err(error) => {
                    return Err(super::storage::PackageStorageError::Storage(error).into());
                }
            }
        }
        cells(server)?
            .command::<AckPartDeletes>(
                Address::PackageRegistry(registry_id),
                cell_identity()?,
                batch.to_vec(),
            )
            .await?;
    }
    Ok(())
}
