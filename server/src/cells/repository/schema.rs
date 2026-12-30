use super::*;
use crate::cells::OperationId;
use uuid::Uuid;

/// Checks that this Cell belongs to `repository`, or creates its tables.
///
/// Returns whether it found the tables. A transaction that creates them can
/// still be undone.
pub(in crate::cells) fn identify(
    context: &Transaction<'_>,
    repository: Uuid,
    create: bool,
) -> crate::cells::Result<bool> {
    let tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'repository_identity'",
        &[],
    )?;
    let found = !tables.rows.is_empty();
    if !found {
        // Serving must not recreate a Cell whose catalog already says ready.
        // Only explicit initialization of an unpublished repository creates it.
        if !create {
            return Err(crate::cells::Error::NotInitialized);
        }
        context.install_schema(include_str!("../schema.sql"))?;
        labels::initialize(context)?;
        deploy_tokens::initialize(context)?;
        file_commands::initialize(context)?;
        actions::initialize(context)?;
        agents::initialize(context)?;
        releases::asset_state::initialize(context)?;
        projection::preparation::initialize(context)?;
        super::issues::lifecycle::initialize(context)?;
        super::pulls::lifecycle::initialize(context)?;
        review_dismissals::initialize(context)?;
        projects::preparation::initialize(context)?;
        collaboration::submissions::initialize(context)?;
        search::index::initialize(context, repository)?;
        assignments::initialize(context)?;
        context.query(
            "INSERT INTO repository_identity(singleton, repository_uuid) VALUES (1, ?)",
            &[SqlValue::Blob(repository.as_bytes().to_vec())],
        )?;
    }
    let identity = context.query(
        "SELECT repository_uuid FROM repository_identity WHERE singleton = 1",
        &[],
    )?;
    if identity.rows.as_slice() != [vec![SqlValue::Blob(repository.as_bytes().to_vec())]] {
        return Err(crate::cells::Error::Invalid(
            "repository Cell identity does not match its catalog",
        ));
    }
    Ok(found)
}

/// Refuses an operation whose records a preparation has yet to convert.
pub(in crate::cells) fn ensure_ready(
    context: &Transaction<'_>,
    operation: u32,
    mutation: bool,
) -> crate::cells::Result<()> {
    let maintenance = matches!(
        (operation, mutation),
        (crate::cells::application::INITIALIZE, false)
            | (asset_retention::List::ID, false)
            | (asset_retention::Baseline::ID, false)
            | (asset_retention::VerifyEmpty::ID, false)
            | (assignments::GetAssignmentBatch::ID, false)
            | (assignments::MigrateAssignments::ID, true)
            | (issues::lifecycle::GetIssueLifecycleStatus::ID, false)
            | (issues::lifecycle::PrepareIssueLifecycle::ID, true)
            | (GetPullLifecycleStatus::ID, false)
            | (PreparePullLifecycle::ID, true)
            | (review_dismissals::GetReviewState::ID, false)
            | (review_dismissals::PrepareReviewState::ID, true)
            | (
                collaboration::submissions::preparation::GetPreparation::ID,
                false
            )
            | (collaboration::submissions::preparation::Prepare::ID, true)
            | (projects::preparation::GetState::ID, false)
            | (projects::preparation::Prepare::ID, true)
            | (projection::preparation::GetState::ID, false)
            | (projection::preparation::Prepare::ID, true)
            | (agents::GetState::ID, false)
            | (agents::InspectAdmission::ID, false)
            | (agents::ArchiveDeleted::ID, true)
            | (agents::Prepare::ID, true)
            | (actions::GetState::ID, false)
            | (actions::Prepare::ID, true)
            | (actions::Finish::ID, true)
            | (file_commands::GetState::ID, false)
            | (file_commands::Get::ID, false)
            | (file_commands::Prepare::ID, true)
            | (iceberg_replay::Reserve::ID, true)
            | (iceberg_replay::Reclaim::ID, true)
            | (file_commands::Reserve::ID, true)
            | (file_commands::Freeze::ID, true)
            | (file_commands::FreezeIceberg::ID, true)
            | (iceberg_append::Change::ID, true)
            | (iceberg_append::Wait::ID, false)
            | (iceberg_maintenance::Operations::ID, false)
            | (iceberg_maintenance::Status::ID, false)
            | (iceberg_maintenance::Configure::ID, true)
            | (iceberg_maintenance::Claim::ID, true)
            | (iceberg_maintenance::Finish::ID, true)
            | (iceberg_maintenance::Schedule::ID, true)
            | (dataset_exports::Change::ID, true)
            | (lance::ReplaceGrants::ID, true)
            | (lance::namespace::Commit::ID, true)
            | (lance::retention::Retire::ID, true)
            | (lance::Change::ID, true)
            | (lance::Reconcile::ID, true)
            | (lance_releases::Activate::ID, true)
            | (lance_releases::Current::ID, false)
            | (lance_releases::Serving::ID, false)
            | (lance_releases::Resolve::ID, false)
            | (lance_releases::Preflight::ID, false)
            | (dataset_exports::Inspect::ID, false)
            | (lance::History::ID, false)
            | (lance::Unsettled::ID, false)
            | (lance::Permissions::ID, false)
            | (lance::namespace::Load::ID, false)
            | (lance::Inspect::ID, false)
            | (lance::Ancestors::ID, false)
            | (lance::Pending::ID, false)
            | (dataset_sql::Change::ID, true)
            | (iceberg_controls::Change::ID, true)
            | (iceberg_compute::Set::ID, true)
            | (iceberg_controls::Overview::ID, false)
            | (iceberg_controls::Inspect::ID, false)
            | (iceberg_controls::Monitors::ID, false)
            | (iceberg_compute::Get::ID, false)
            | (iceberg_history::History::ID, false)
            | (iceberg_history::ResultBlocks::ID, false)
            | (iceberg_history::Status::ID, false)
            | (iceberg_history::Cancel::ID, true)
            | (iceberg_query::Change::ID, true)
            | (dataset_sql::Inspect::ID, false)
            | (dataset_sql::History::ID, false)
            | (iceberg_results::Fetch::ID, false)
            | (iceberg_query::Reader::ID, false)
            | (iceberg_query::Inspect::ID, false)
            | (dataset_jobs::Get::ID, false)
            | (dataset_jobs::GetSearch::ID, false)
            | (dataset_jobs::Summaries::ID, false)
            | (dataset_jobs::Assistance::ID, false)
            | (dataset_jobs::Due::ID, false)
            | (dataset_jobs::Checkpoints::ID, false)
            | (dataset_jobs::GetJob::ID, false)
            | (dataset_jobs::Admit::ID, true)
            | (dataset_jobs::Claim::ID, true)
            | (dataset_jobs::FenceTicket::ID, true)
            | (dataset_jobs::Advance::ID, true)
            | (dataset_jobs::Control::ID, true)
            | (releases::asset_state::GetState::ID, false)
            | (releases::asset_state::Prepare::ID, true)
            | (deploy_tokens::GetAuditStatus::ID, false)
            | (deploy_tokens::PendingAudit::ID, false)
            | (deploy_tokens::PrepareAudit::ID, true)
            | (deploy_tokens::Acknowledge::ID, true)
            | (GetRepositoryLifecycle::ID, false)
            | (GetBranchProtections::ID, false)
            | (rulesets::GetRefPolicy::ID, false)
            | (search::index::GetSearchIndexStatus::ID, false)
    );
    #[cfg(test)]
    let maintenance =
        maintenance || (operation == assignments::migration::InspectColumns::ID && !mutation);
    if !maintenance {
        assignments::ensure_ready(context)?;
    }
    Ok(())
}
