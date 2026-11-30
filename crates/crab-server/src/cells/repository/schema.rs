use super::*;
use uuid::Uuid;

pub(in crate::cells) fn initialize(
    context: &Transaction<'_>,
    repository: Uuid,
    create: bool,
    operation: u32,
    mutation: bool,
) -> crate::cells::Result<()> {
    let tables = context.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'repository_identity'",
        &[],
    )?;
    if tables.rows.is_empty() {
        // Serving must not recreate a Cell whose catalog already says ready.
        // Only explicit initialization of an unpublished repository creates it.
        if !create {
            return Err(crate::cells::Error::Invalid(
                "repository Cell has not been initialized",
            ));
        }
        context.install_schema(include_str!("../schema.sql"))?;
        actors::initialize(context)?;
        collaboration::watches::preparation::initialize(context)?;
        labels::initialize(context)?;
        projection::preparation::initialize(context)?;
        super::issues::lifecycle::initialize(context)?;
        super::pulls::lifecycle::initialize(context)?;
        review_dismissals::initialize(context)?;
        pulls::storage::initialize_decisions(context)?;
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
    let maintenance = matches!(
        (operation, mutation),
        (crate::cells::application::INITIALIZE, false)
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
            | (actors::preparation::GetStatus::ID, false)
            | (actors::preparation::Inspect::ID, false)
            | (actors::preparation::Audit::ID, false)
            | (actors::preparation::Prepare::ID, true)
            | (actors::preparation::Certify::ID, true)
            | (collaboration::watches::preparation::GetState::ID, false)
            | (collaboration::watches::preparation::Inspect::ID, false)
            | (collaboration::watches::preparation::Prepare::ID, true)
            | (worker_accounts::Inspect::ID, false)
            | (worker_accounts::Prepare::ID, true)
            | (worker_accounts::Audit::ID, false)
            | (GetRepositoryLifecycle::ID, false)
            | (GetBranchProtections::ID, false)
            | (rulesets::GetRefPolicy::ID, false)
            | (search::index::GetSearchIndexStatus::ID, false)
    );
    #[cfg(test)]
    let maintenance = maintenance
        || (operation == assignments::migration::tests::InspectColumns::ID && !mutation)
        || (operation == collaboration::state::tests::FailedPreparation::ID && mutation)
        || (operation == collaboration::watches::preparation::tests::SeedRetained::ID && mutation)
        || (operation == collaboration::watches::preparation::tests::ReadOriginal::ID && !mutation)
        || operation == 66_600
        || (operation == actors::tests::InspectRetained::ID && !mutation)
        || (operation == 66_601 && mutation)
        || (operation == collaboration::links::commits::tests::Inspect::ID && !mutation)
        || (operation == collaboration::links::commits::tests::Edit::ID && mutation);
    if !maintenance {
        actors::ensure_ready(context)?;
        collaboration::watches::preparation::ensure_ready(context)?;
        assignments::ensure_ready(context)?;
    }
    Ok(())
}
