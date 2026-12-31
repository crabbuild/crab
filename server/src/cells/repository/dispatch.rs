use super::collaboration::milestones::{
    AssignMilestone, CreateMilestone, EditMilestone, GetAssignment, GetMilestone,
    ListMilestoneItems, ListMilestones,
};
use super::collaboration::reactions::{GetReactions, SetReaction};
use super::collaboration::{
    attachments,
    links::{
        GetLink, ListLinks, SetLink, branches::promotion::cross, commits as commit_closures,
        keywords::projection as descriptions,
    },
    mention_settings, mentions, watches,
};
use super::*;
use crate::cells::application::{invoke_mutation, invoke_read};

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    id: u32,
    input: serde_json::Value,
) -> crate::cells::Result<MutationResult<serde_json::Value>> {
    let maintenance = id == releases::asset_state::Prepare::ID
        || id == projects::preparation::Prepare::ID
        || id == projection::preparation::Prepare::ID
        || id == <search::index::RebuildIndex as Mutation>::ID
        || id == <assignments::MigrateAssignments as Mutation>::ID
        || id == issues::lifecycle::PrepareIssueLifecycle::ID
        || id == PreparePullLifecycle::ID
        || id == review_dismissals::PrepareReviewState::ID
        || id == collaboration::submissions::preparation::Prepare::ID
        // Audit delivery/preparation touches its own ledger, never projections.
        || id == deploy_tokens::PrepareAudit::ID
        || id == deploy_tokens::Acknowledge::ID
        || matches!(id, dataset_jobs::Admit::ID | dataset_jobs::Claim::ID | dataset_jobs::Advance::ID | dataset_jobs::Control::ID | dataset_jobs::FenceTicket::ID)
        || matches!(id, iceberg_maintenance::Configure::ID | iceberg_maintenance::Claim::ID | iceberg_maintenance::Finish::ID | iceberg_maintenance::Schedule::ID)
        || id == iceberg_controls::Change::ID
        || id == iceberg_append::Change::ID
        || id == iceberg_compute::Set::ID
        || id == dataset_exports::Change::ID
        || matches!(id, lance::ReplaceGrants::ID | lance::namespace::Commit::ID | lance::retention::Retire::ID | lance::Change::ID | lance::Reconcile::ID)
        || id == lance_releases::Activate::ID
        || id == dataset_sql::Change::ID || id == iceberg_query::Change::ID
        || id == iceberg_history::Cancel::ID
        || id == agents::Prepare::ID
        || id == agents::Admit::ID
        || id == agents::Control::ID
        || id == agents::Retired::ID
        || id == agents::SetDrain::ID
        || id == agents::SelectProfiles::ID
        || id == agents::ArchiveDeleted::ID
        || id == actions::Prepare::ID
        || id == actions::CancelRun::ID
        || id == actions::permits::ExecutorPermit::ID
        || id == actions::publication::Published::ID
        || id == actions::publication::Owned::ID
        || id == actions::publication::Deleted::ID
        || id == actions::cache::Reserve::ID
        || id == actions::cache::Find::ID
        || id == actions::cache::Collect::ID
        || id == actions::caches::Remove::ID
        || id == actions::captures::Settle::ID
        || id == actions::reports::Report::ID
        || id == actions::push::Resolve::ID
        || id == actions::lines::Removed::ID
        || id == actions::queue::Request::ID
        || id == actions::pull::Resolve::ID
        || id == actions::refresh::Advance::ID
        || id == actions::refresh::Approved::ID
        || id == actions::schedules::Refuse::ID
        || id == actions::Finish::ID
        || id == file_commands::Prepare::ID
        || id == iceberg_replay::Reserve::ID
        || id == iceberg_replay::Reclaim::ID
        || id == file_commands::Reserve::ID
        || id == file_commands::Freeze::ID
        || id == file_commands::FreezeIceberg::ID
        || id == git_publication::Decide::ID
        || id == git_publication::DecideBatch::ID
        || id == git_publication::Finish::ID
        || id == git_publication::ReserveRoot::ID
        || id == git_publication::ReleaseRoot::ID
        || matches!(id, git_log::Append::ID | git_log::Settle::ID);
    // Check reports, pipeline runs and Git push attribution have independent
    // storage. They can commit while the discussion index is being prepared.
    let maintenance = maintenance
        || matches!(
            id,
            CreateCommitStatus::ID
                | CreateCheckRun::ID
                | UpdateCheckRun::ID
                | integrations::pipelines::Claim::ID
                | integrations::pipelines::Save::ID
                | integrations::pipelines::Review::ID
                | integrations::pipelines::Confirm::ID
                | push_attribution::Record::ID
        );
    #[cfg(test)]
    let maintenance = maintenance
        || id == releases::asset_state::Historical::ID
        || id == projects::tests::Historical::ID
        || id == assignments::migration::SeedSubjects::ID
        || id == reviewers::PreviousIndex::ID
        || id == rollups::PreviousFormat::ID
        || id == rollups::BeforeCommitSummaries::ID
        || id == search::reviews::status::PreviousFormat::ID
        || id == collaboration::conversation::tests::Inspect::ID
        || id == collaboration::submissions::preparation::Historical::ID
        || id == collaboration::submissions::preparation::Interrupted::ID
        || id == collaboration::state::Historical::ID
        || id == collaboration::state::FailedPreparation::ID
        || id == issues::lifecycle::tests::Historical::ID
        || id == pulls::lifecycle::Historical::ID;
    #[cfg(test)]
    let maintenance = maintenance
        || id == projection::tests::Historical::ID
        || id == search::index::tests::IndexFixture::ID
        || id == file_commands::Unprepare::ID
        || id == dataset_jobs::ExpireLease::ID
        || id == dataset_jobs::RetireReceipt::ID;
    if !maintenance {
        search::index::ensure_ready(context)?;
    }
    let result = match id {
        git_publication::DecideBatch::ID => {
            invoke_mutation::<git_publication::DecideBatch>(context, input)
        }
        git_publication::Decide::ID => invoke_mutation::<git_publication::Decide>(context, input),
        git_publication::Finish::ID => invoke_mutation::<git_publication::Finish>(context, input),
        git_publication::ReserveRoot::ID => {
            invoke_mutation::<git_publication::ReserveRoot>(context, input)
        }
        git_publication::ReleaseRoot::ID => {
            invoke_mutation::<git_publication::ReleaseRoot>(context, input)
        }
        git_log::Append::ID => invoke_mutation::<git_log::Append>(context, input),
        #[cfg(test)]
        git_log::tests::Exercise::ID => invoke_mutation::<git_log::tests::Exercise>(context, input),
        git_log::Settle::ID => invoke_mutation::<git_log::Settle>(context, input),
        github_import::Import::ID => invoke_mutation::<github_import::Import>(context, input),
        stars::Set::ID => invoke_mutation::<stars::Set>(context, input),
        <issues::transfer::Stage as Mutation>::ID => {
            invoke_mutation::<issues::transfer::Stage>(context, input)
        }
        issues::transfer::publication::Prepare::ID => {
            invoke_mutation::<issues::transfer::publication::Prepare>(context, input)
        }
        issues::transfer::publication::Retire::ID => {
            invoke_mutation::<issues::transfer::publication::Retire>(context, input)
        }
        issues::transfer::publication::Publish::ID => {
            invoke_mutation::<issues::transfer::publication::Publish>(context, input)
        }
        issues::transfer::publication::Fence::ID => {
            invoke_mutation::<issues::transfer::publication::Fence>(context, input)
        }
        recent_pushes::Record::ID => invoke_mutation::<recent_pushes::Record>(context, input),
        push_attribution::Record::ID => invoke_mutation::<push_attribution::Record>(context, input),
        #[cfg(test)]
        SeedHistoricalMerges::ID => invoke_mutation::<SeedHistoricalMerges>(context, input),
        attachments::Reserve::ID => invoke_mutation::<attachments::Reserve>(context, input),
        attachments::Finish::ID => invoke_mutation::<attachments::Finish>(context, input),
        attachments::Expire::ID => invoke_mutation::<attachments::Expire>(context, input),
        attachments::Collect::ID => invoke_mutation::<attachments::Collect>(context, input),
        mentions::Acknowledge::ID => invoke_mutation::<mentions::Acknowledge>(context, input),
        mentions::Enroll::ID => invoke_mutation::<mentions::Enroll>(context, input),
        mention_settings::Set::ID => invoke_mutation::<mention_settings::Set>(context, input),
        watches::Set::ID => invoke_mutation::<watches::Set>(context, input),
        watches::SetThread::ID => invoke_mutation::<watches::SetThread>(context, input),
        #[cfg(test)]
        watches::SetFollowTimes::ID => invoke_mutation::<watches::SetFollowTimes>(context, input),
        watches::UnsubscribeDiscussions::ID => {
            invoke_mutation::<watches::UnsubscribeDiscussions>(context, input)
        }
        watches::Dismiss::ID => invoke_mutation::<watches::Dismiss>(context, input),
        watches::AcknowledgeRelease::ID => {
            invoke_mutation::<watches::AcknowledgeRelease>(context, input)
        }
        #[cfg(test)]
        projection::tests::Historical::ID => {
            invoke_mutation::<projection::tests::Historical>(context, input)
        }
        #[cfg(test)]
        projection::tests::Released::ID => {
            invoke_mutation::<projection::tests::Released>(context, input)
        }
        #[cfg(test)]
        projects::tests::Historical::ID => {
            invoke_mutation::<projects::tests::Historical>(context, input)
        }
        projects::Change::ID => invoke_mutation::<projects::Change>(context, input),
        projects::organization_issue::Publish::ID => {
            invoke_mutation::<projects::organization_issue::Publish>(context, input)
        }
        projects::organization_issue::Fence::ID => {
            invoke_mutation::<projects::organization_issue::Fence>(context, input)
        }
        projects::preparation::Prepare::ID => {
            invoke_mutation::<projects::preparation::Prepare>(context, input)
        }
        projection::preparation::Prepare::ID => {
            invoke_mutation::<projection::preparation::Prepare>(context, input)
        }
        #[cfg(test)]
        collaboration::creation::ExhaustProgress::ID => {
            invoke_mutation::<collaboration::creation::ExhaustProgress>(context, input)
        }
        #[cfg(test)]
        collaboration::submissions::preparation::Historical::ID => {
            invoke_mutation::<collaboration::submissions::preparation::Historical>(context, input)
        }
        #[cfg(test)]
        collaboration::submissions::preparation::Interrupted::ID => {
            invoke_mutation::<collaboration::submissions::preparation::Interrupted>(context, input)
        }
        #[cfg(test)]
        collaboration::state::Historical::ID => {
            invoke_mutation::<collaboration::state::Historical>(context, input)
        }
        #[cfg(test)]
        collaboration::state::FailedPreparation::ID => {
            invoke_mutation::<collaboration::state::FailedPreparation>(context, input)
        }
        collaboration::submissions::preparation::Prepare::ID => {
            invoke_mutation::<collaboration::submissions::preparation::Prepare>(context, input)
        }
        issues::views::Replace::ID => invoke_mutation::<issues::views::Replace>(context, input),
        issues::pins::SetPins::ID => invoke_mutation::<issues::pins::SetPins>(context, input),
        issues::issue_type::Set::ID => invoke_mutation::<issues::issue_type::Set>(context, input),
        collaboration::bulk::Edit::ID => {
            invoke_mutation::<collaboration::bulk::Edit>(context, input)
        }
        collaboration::state::ChangeState::ID => {
            invoke_mutation::<collaboration::state::ChangeState>(context, input)
        }
        collaboration::edit_history::Redact::ID => {
            invoke_mutation::<collaboration::edit_history::Redact>(context, input)
        }
        collaboration::dependencies::Set::ID => {
            invoke_mutation::<collaboration::dependencies::Set>(context, input)
        }
        collaboration::duplicates::Undo::ID => {
            invoke_mutation::<collaboration::duplicates::Undo>(context, input)
        }
        collaboration::minimization::Set::ID => {
            invoke_mutation::<collaboration::minimization::Set>(context, input)
        }
        #[cfg(test)]
        search::index::tests::IndexFixture::ID => {
            invoke_mutation::<search::index::tests::IndexFixture>(context, input)
        }
        collaboration::locks::Set::ID => {
            invoke_mutation::<collaboration::locks::Set>(context, input)
        }
        #[cfg(test)]
        search::reviews::status::PreviousFormat::ID => {
            invoke_mutation::<search::reviews::status::PreviousFormat>(context, input)
        }
        #[cfg(test)]
        rollups::PreviousFormat::ID => invoke_mutation::<rollups::PreviousFormat>(context, input),
        #[cfg(test)]
        rollups::BeforeCommitSummaries::ID => {
            invoke_mutation::<rollups::BeforeCommitSummaries>(context, input)
        }
        #[cfg(test)]
        issues::lifecycle::tests::Historical::ID => {
            invoke_mutation::<issues::lifecycle::tests::Historical>(context, input)
        }
        #[cfg(test)]
        pulls::lifecycle::Historical::ID => {
            invoke_mutation::<pulls::lifecycle::Historical>(context, input)
        }
        review_dismissals::PrepareReviewState::ID => {
            invoke_mutation::<review_dismissals::PrepareReviewState>(context, input)
        }
        #[cfg(test)]
        review_dismissals::Historical::ID => {
            invoke_mutation::<review_dismissals::Historical>(context, input)
        }
        review_dismissals::DismissReview::ID => {
            invoke_mutation::<review_dismissals::DismissReview>(context, input)
        }
        PreparePullLifecycle::ID => invoke_mutation::<PreparePullLifecycle>(context, input),
        issues::lifecycle::PrepareIssueLifecycle::ID => {
            invoke_mutation::<issues::lifecycle::PrepareIssueLifecycle>(context, input)
        }
        #[cfg(test)]
        collaboration::conversation::tests::Inspect::ID => {
            invoke_mutation::<collaboration::conversation::tests::Inspect>(context, input)
        }
        #[cfg(test)]
        reviewers::PreviousIndex::ID => invoke_mutation::<reviewers::PreviousIndex>(context, input),
        #[cfg(test)]
        search::contributions::tests::DeleteSource::ID => {
            invoke_mutation::<search::contributions::tests::DeleteSource>(context, input)
        }
        #[cfg(test)]
        assignments::migration::SeedSubjects::ID => {
            invoke_mutation::<assignments::migration::SeedSubjects>(context, input)
        }
        <assignments::MigrateAssignments as Mutation>::ID => {
            invoke_mutation::<assignments::MigrateAssignments>(context, input)
        }
        <search::index::RebuildIndex as Mutation>::ID => {
            invoke_mutation::<search::index::RebuildIndex>(context, input)
        }
        <review_requests::SetReviewRequest as Mutation>::ID => {
            invoke_mutation::<review_requests::SetReviewRequest>(context, input)
        }
        <review_requests::teams::SetTeamReviewRequest as Mutation>::ID => {
            invoke_mutation::<review_requests::teams::SetTeamReviewRequest>(context, input)
        }
        <SetPullReadiness as Mutation>::ID => invoke_mutation::<SetPullReadiness>(context, input),
        <SetLink as Mutation>::ID => invoke_mutation::<SetLink>(context, input),
        collaboration::links::branches::Set::ID => {
            invoke_mutation::<collaboration::links::branches::Set>(context, input)
        }
        collaboration::links::branches::creation::Reserve::ID => {
            invoke_mutation::<collaboration::links::branches::creation::Reserve>(context, input)
        }
        collaboration::links::branches::creation::Settle::ID => {
            invoke_mutation::<collaboration::links::branches::creation::Settle>(context, input)
        }
        collaboration::links::branches::promotion::Prepare::ID => {
            invoke_mutation::<collaboration::links::branches::promotion::Prepare>(context, input)
        }
        cross::Complete::ID => invoke_mutation::<cross::Complete>(context, input),
        cross::Advance::ID => invoke_mutation::<cross::Advance>(context, input),
        pulls::CreatePullWithLinks::ID => {
            invoke_mutation::<pulls::CreatePullWithLinks>(context, input)
        }
        commit_closures::Reserve::ID => invoke_mutation::<commit_closures::Reserve>(context, input),
        commit_closures::Resolve::ID => invoke_mutation::<commit_closures::Resolve>(context, input),
        descriptions::Acknowledge::ID => {
            invoke_mutation::<descriptions::Acknowledge>(context, input)
        }
        descriptions::Backfill::ID => invoke_mutation::<descriptions::Backfill>(context, input),
        commit_closures::CloseCross::ID => {
            invoke_mutation::<commit_closures::CloseCross>(context, input)
        }
        <SetReaction as Mutation>::ID => invoke_mutation::<SetReaction>(context, input),
        <CreateMilestone as Mutation>::ID => invoke_mutation::<CreateMilestone>(context, input),
        <EditMilestone as Mutation>::ID => invoke_mutation::<EditMilestone>(context, input),
        <AssignMilestone as Mutation>::ID => invoke_mutation::<AssignMilestone>(context, input),
        <CreateIssue as Mutation>::ID => invoke_mutation::<CreateIssue>(context, input),
        <CreateComment as Mutation>::ID => invoke_mutation::<CreateComment>(context, input),
        <UpdateIssue as Mutation>::ID => invoke_mutation::<UpdateIssue>(context, input),
        <UpdateComment as Mutation>::ID => invoke_mutation::<UpdateComment>(context, input),
        <CreateLabel as Mutation>::ID => invoke_mutation::<CreateLabel>(context, input),
        <UpdateLabel as Mutation>::ID => invoke_mutation::<UpdateLabel>(context, input),
        <DeleteLabel as Mutation>::ID => invoke_mutation::<DeleteLabel>(context, input),
        <CreateCommitStatus as Mutation>::ID => {
            invoke_mutation::<CreateCommitStatus>(context, input)
        }
        <CreateCheckRun as Mutation>::ID => invoke_mutation::<CreateCheckRun>(context, input),
        <UpdateCheckRun as Mutation>::ID => invoke_mutation::<UpdateCheckRun>(context, input),
        <rulesets::ReplaceRulesets as Mutation>::ID => {
            invoke_mutation::<rulesets::ReplaceRulesets>(context, input)
        }
        <ReplaceMergeMethods as Mutation>::ID => {
            invoke_mutation::<ReplaceMergeMethods>(context, input)
        }
        <ReplaceBranchProtections as Mutation>::ID => {
            invoke_mutation::<ReplaceBranchProtections>(context, input)
        }
        <ReplaceRepositoryLifecycle as Mutation>::ID => {
            invoke_mutation::<ReplaceRepositoryLifecycle>(context, input)
        }
        <CreatePull as Mutation>::ID => invoke_mutation::<CreatePull>(context, input),
        RejectStalePullComparison::ID => {
            invoke_mutation::<RejectStalePullComparison>(context, input)
        }
        viewed::SetViewedFile::ID => invoke_mutation::<viewed::SetViewedFile>(context, input),
        pending_reviews::Change::ID => invoke_mutation::<pending_reviews::Change>(context, input),
        pending_reviews::Submit::ID => invoke_mutation::<pending_reviews::Submit>(context, input),
        #[cfg(test)]
        file_commands::ReclaimLater::ID => {
            invoke_mutation::<file_commands::ReclaimLater>(context, input)
        }
        #[cfg(test)]
        file_commands::Unprepare::ID => invoke_mutation::<file_commands::Unprepare>(context, input),
        dataset_exports::Change::ID => invoke_mutation::<dataset_exports::Change>(context, input),
        lance_releases::Activate::ID => invoke_mutation::<lance_releases::Activate>(context, input),
        lance::ReplaceGrants::ID => invoke_mutation::<lance::ReplaceGrants>(context, input),
        lance::namespace::Commit::ID => invoke_mutation::<lance::namespace::Commit>(context, input),
        #[cfg(test)]
        lance::tests::AgeVersions::ID => {
            invoke_mutation::<lance::tests::AgeVersions>(context, input)
        }
        #[cfg(test)]
        lance::tests::SeedLedger::ID => invoke_mutation::<lance::tests::SeedLedger>(context, input),
        lance::retention::Retire::ID => invoke_mutation::<lance::retention::Retire>(context, input),
        lance::Change::ID => invoke_mutation::<lance::Change>(context, input),
        lance::Reconcile::ID => invoke_mutation::<lance::Reconcile>(context, input),
        dataset_sql::Change::ID => invoke_mutation::<dataset_sql::Change>(context, input),
        iceberg_controls::Change::ID => invoke_mutation::<iceberg_controls::Change>(context, input),
        iceberg_compute::Set::ID => invoke_mutation::<iceberg_compute::Set>(context, input),
        #[cfg(test)]
        iceberg_history::Age::ID => invoke_mutation::<iceberg_history::Age>(context, input),
        iceberg_history::Cancel::ID => invoke_mutation::<iceberg_history::Cancel>(context, input),
        iceberg_append::Change::ID => invoke_mutation::<iceberg_append::Change>(context, input),
        iceberg_query::Change::ID => invoke_mutation::<iceberg_query::Change>(context, input),
        iceberg_maintenance::Configure::ID => {
            invoke_mutation::<iceberg_maintenance::Configure>(context, input)
        }
        iceberg_maintenance::Claim::ID => {
            invoke_mutation::<iceberg_maintenance::Claim>(context, input)
        }
        iceberg_maintenance::Schedule::ID => {
            invoke_mutation::<iceberg_maintenance::Schedule>(context, input)
        }
        iceberg_maintenance::Finish::ID => {
            invoke_mutation::<iceberg_maintenance::Finish>(context, input)
        }
        dataset_jobs::Admit::ID => invoke_mutation::<dataset_jobs::Admit>(context, input),
        dataset_jobs::Claim::ID => invoke_mutation::<dataset_jobs::Claim>(context, input),
        dataset_jobs::FenceTicket::ID => {
            invoke_mutation::<dataset_jobs::FenceTicket>(context, input)
        }
        dataset_jobs::Advance::ID => invoke_mutation::<dataset_jobs::Advance>(context, input),
        dataset_jobs::Control::ID => invoke_mutation::<dataset_jobs::Control>(context, input),
        #[cfg(test)]
        dataset_jobs::ExpireLease::ID => {
            invoke_mutation::<dataset_jobs::ExpireLease>(context, input)
        }
        actions::publication::Published::ID => {
            invoke_mutation::<actions::publication::Published>(context, input)
        }
        actions::publication::Owned::ID => {
            invoke_mutation::<actions::publication::Owned>(context, input)
        }
        actions::publication::Deleted::ID => {
            invoke_mutation::<actions::publication::Deleted>(context, input)
        }
        #[cfg(test)]
        actions::cache::Exercise::ID => invoke_mutation::<actions::cache::Exercise>(context, input),
        actions::cache::Find::ID => invoke_mutation::<actions::cache::Find>(context, input),
        actions::cache::Collect::ID => invoke_mutation::<actions::cache::Collect>(context, input),
        actions::cache::Reserve::ID => invoke_mutation::<actions::cache::Reserve>(context, input),
        actions::caches::Remove::ID => invoke_mutation::<actions::caches::Remove>(context, input),
        actions::captures::Settle::ID => {
            invoke_mutation::<actions::captures::Settle>(context, input)
        }
        actions::reports::Report::ID => invoke_mutation::<actions::reports::Report>(context, input),
        actions::permits::ExecutorPermit::ID => {
            invoke_mutation::<actions::permits::ExecutorPermit>(context, input)
        }
        #[cfg(test)]
        actions::refresh::Exercise::ID => {
            invoke_mutation::<actions::refresh::Exercise>(context, input)
        }
        actions::refresh::Advance::ID => {
            invoke_mutation::<actions::refresh::Advance>(context, input)
        }
        actions::schedules::Refuse::ID => {
            invoke_mutation::<actions::schedules::Refuse>(context, input)
        }
        actions::refresh::Approved::ID => {
            invoke_mutation::<actions::refresh::Approved>(context, input)
        }
        actions::queue::Request::ID => invoke_mutation::<actions::queue::Request>(context, input),
        actions::pull::Resolve::ID => invoke_mutation::<actions::pull::Resolve>(context, input),
        actions::push::Resolve::ID => invoke_mutation::<actions::push::Resolve>(context, input),
        actions::lines::Removed::ID => invoke_mutation::<actions::lines::Removed>(context, input),
        agents::ArchiveDeleted::ID => invoke_mutation::<agents::ArchiveDeleted>(context, input),
        agents::SetDrain::ID => invoke_mutation::<agents::SetDrain>(context, input),
        agents::SelectProfiles::ID => invoke_mutation::<agents::SelectProfiles>(context, input),
        agents::Prepare::ID => invoke_mutation::<agents::Prepare>(context, input),
        agents::Admit::ID => invoke_mutation::<agents::Admit>(context, input),
        agents::Retired::ID => invoke_mutation::<agents::Retired>(context, input),
        agents::Control::ID => invoke_mutation::<agents::Control>(context, input),
        actions::Prepare::ID => invoke_mutation::<actions::Prepare>(context, input),
        actions::Reserve::ID => invoke_mutation::<actions::Reserve>(context, input),
        #[cfg(test)]
        actions::tests::Exercise::ID => invoke_mutation::<actions::tests::Exercise>(context, input),
        #[cfg(test)]
        actions::tests::SetQueue::ID => invoke_mutation::<actions::tests::SetQueue>(context, input),
        #[cfg(test)]
        actions::tests::Rely::ID => invoke_mutation::<actions::tests::Rely>(context, input),
        #[cfg(test)]
        actions::tests::Settle::ID => invoke_mutation::<actions::tests::Settle>(context, input),
        #[cfg(test)]
        actions::skips::Exercise::ID => invoke_mutation::<actions::skips::Exercise>(context, input),
        actions::rerun::Rerun::ID => invoke_mutation::<actions::rerun::Rerun>(context, input),
        actions::Admit::ID => invoke_mutation::<actions::Admit>(context, input),
        actions::CancelRun::ID => invoke_mutation::<actions::CancelRun>(context, input),
        actions::Finish::ID => invoke_mutation::<actions::Finish>(context, input),
        #[cfg(test)]
        dataset_jobs::RetireReceipt::ID => {
            invoke_mutation::<dataset_jobs::RetireReceipt>(context, input)
        }
        file_commands::Prepare::ID => invoke_mutation::<file_commands::Prepare>(context, input),
        iceberg_replay::Reserve::ID => invoke_mutation::<iceberg_replay::Reserve>(context, input),
        iceberg_replay::Reclaim::ID => invoke_mutation::<iceberg_replay::Reclaim>(context, input),
        file_commands::Reserve::ID => invoke_mutation::<file_commands::Reserve>(context, input),
        file_commands::Freeze::ID => invoke_mutation::<file_commands::Freeze>(context, input),
        file_commands::FreezeIceberg::ID => {
            invoke_mutation::<file_commands::FreezeIceberg>(context, input)
        }
        deploy_tokens::PrepareAudit::ID => {
            invoke_mutation::<deploy_tokens::PrepareAudit>(context, input)
        }
        deploy_tokens::Acknowledge::ID => {
            invoke_mutation::<deploy_tokens::Acknowledge>(context, input)
        }
        #[cfg(test)]
        deploy_tokens::tests::Seed::ID => {
            invoke_mutation::<deploy_tokens::tests::Seed>(context, input)
        }
        deploy_tokens::Change::ID => invoke_mutation::<deploy_tokens::Change>(context, input),
        webhooks::QueuePublication::ID => {
            invoke_mutation::<webhooks::QueuePublication>(context, input)
        }
        webhooks::Configure::ID => invoke_mutation::<webhooks::Configure>(context, input),
        webhooks::Claim::ID => invoke_mutation::<webhooks::Claim>(context, input),
        webhooks::ClaimBatch::ID => invoke_mutation::<webhooks::ClaimBatch>(context, input),
        webhooks::Finish::ID => invoke_mutation::<webhooks::Finish>(context, input),
        webhooks::Retry::ID => invoke_mutation::<webhooks::Retry>(context, input),
        webhooks::BulkRetry::ID => invoke_mutation::<webhooks::BulkRetry>(context, input),
        webhooks::sync::Reserve::ID => invoke_mutation::<webhooks::sync::Reserve>(context, input),
        webhooks::sync::Advance::ID => invoke_mutation::<webhooks::sync::Advance>(context, input),
        integrations::pipelines::Claim::ID => {
            invoke_mutation::<integrations::pipelines::Claim>(context, input)
        }
        integrations::pipelines::Save::ID => {
            invoke_mutation::<integrations::pipelines::Save>(context, input)
        }
        integrations::pipelines::Retry::ID => {
            invoke_mutation::<integrations::pipelines::Retry>(context, input)
        }
        integrations::pipelines::Review::ID => {
            invoke_mutation::<integrations::pipelines::Review>(context, input)
        }
        integrations::pipelines::Confirm::ID => {
            invoke_mutation::<integrations::pipelines::Confirm>(context, input)
        }
        integrations::Configure::ID => invoke_mutation::<integrations::Configure>(context, input),
        integrations::Edit::ID => invoke_mutation::<integrations::Edit>(context, input),
        <UpdatePull as Mutation>::ID => invoke_mutation::<UpdatePull>(context, input),
        pull_base::Retarget::ID => invoke_mutation::<pull_base::Retarget>(context, input),
        pull_base::stacked::Apply::ID => {
            invoke_mutation::<pull_base::stacked::Apply>(context, input)
        }
        pull_head::Switch::ID => invoke_mutation::<pull_head::Switch>(context, input),
        pull_auto_merge::Edit::ID => invoke_mutation::<pull_auto_merge::Edit>(context, input),
        <CreatePullComment as Mutation>::ID => invoke_mutation::<CreatePullComment>(context, input),
        <UpdatePullComment as Mutation>::ID => invoke_mutation::<UpdatePullComment>(context, input),
        <CreatePullReview as Mutation>::ID => invoke_mutation::<CreatePullReview>(context, input),
        <UpdatePullReview as Mutation>::ID => invoke_mutation::<UpdatePullReview>(context, input),
        <CreatePullReviewThread as Mutation>::ID => {
            invoke_mutation::<CreatePullReviewThread>(context, input)
        }
        <UpdatePullReviewThread as Mutation>::ID => {
            invoke_mutation::<UpdatePullReviewThread>(context, input)
        }
        <CreatePullReviewReply as Mutation>::ID => {
            invoke_mutation::<CreatePullReviewReply>(context, input)
        }
        <UpdatePullReviewReply as Mutation>::ID => {
            invoke_mutation::<UpdatePullReviewReply>(context, input)
        }
        <ReservePullMerge as Mutation>::ID => invoke_mutation::<ReservePullMerge>(context, input),
        CaptureMergeEffects::ID => invoke_mutation::<CaptureMergeEffects>(context, input),
        pull_branch::FinishCleanup::ID => {
            invoke_mutation::<pull_branch::FinishCleanup>(context, input)
        }
        <TransitionPullMerge as Mutation>::ID => {
            invoke_mutation::<TransitionPullMerge>(context, input)
        }
        releases::protection::Abort::ID => {
            invoke_mutation::<releases::protection::Abort>(context, input)
        }
        releases::protection::SetPolicy::ID => {
            invoke_mutation::<releases::protection::SetPolicy>(context, input)
        }
        <CreateRelease as Mutation>::ID => invoke_mutation::<CreateRelease>(context, input),
        <UpdateRelease as Mutation>::ID => invoke_mutation::<UpdateRelease>(context, input),
        <CompleteReleasePublication as Mutation>::ID => {
            invoke_mutation::<CompleteReleasePublication>(context, input)
        }
        <DeleteRelease as Mutation>::ID => invoke_mutation::<DeleteRelease>(context, input),
        #[cfg(test)]
        releases::asset_state::Historical::ID => {
            invoke_mutation::<releases::asset_state::Historical>(context, input)
        }
        releases::asset_state::Prepare::ID => {
            invoke_mutation::<releases::asset_state::Prepare>(context, input)
        }
        <ReserveReleaseAsset as Mutation>::ID => {
            invoke_mutation::<ReserveReleaseAsset>(context, input)
        }
        <AttachReleaseAsset as Mutation>::ID => {
            invoke_mutation::<AttachReleaseAsset>(context, input)
        }
        <DeleteReleaseAsset as Mutation>::ID => {
            invoke_mutation::<DeleteReleaseAsset>(context, input)
        }
        <projection::ApplyProjectionBatch as Mutation>::ID => {
            invoke_mutation::<projection::ApplyProjectionBatch>(context, input)
        }
        _ => Err(crate::cells::Error::Invalid("unknown repository operation")),
    }?;
    // Domain writes, metadata projections, and their receipt share the SDK
    // transaction. Failed projection work must roll the domain write back.
    if !maintenance && matches!(result, MutationResult::Success(_)) {
        search::index::flush(context)?;
    }
    Ok(result)
}

// Reads share one operation namespace. A duplicate ID would silently
// decode the second query as the first one.
#[deny(unreachable_patterns)]
pub(in crate::cells) fn dispatch_read(
    context: &mut Transaction<'_>,
    id: u32,
    input: serde_json::Value,
) -> crate::cells::Result<serde_json::Value> {
    match id {
        github_import::ReviewSources::ID => {
            invoke_read::<github_import::ReviewSources>(context, input)
        }
        asset_retention::List::ID => invoke_read::<asset_retention::List>(context, input),
        asset_retention::Baseline::ID => invoke_read::<asset_retention::Baseline>(context, input),
        asset_retention::VerifyEmpty::ID => {
            invoke_read::<asset_retention::VerifyEmpty>(context, input)
        }
        git_publication::Admit::ID => invoke_read::<git_publication::Admit>(context, input),
        git_publication::GetPending::ID => {
            invoke_read::<git_publication::GetPending>(context, input)
        }
        git_publication::Get::ID => invoke_read::<git_publication::Get>(context, input),
        git_publication::BillingPosition::ID => {
            invoke_read::<git_publication::BillingPosition>(context, input)
        }
        git_publication::ReservedRoot::ID => {
            invoke_read::<git_publication::ReservedRoot>(context, input)
        }
        git_log::Load::ID => invoke_read::<git_log::Load>(context, input),
        git_log::FindRequest::ID => invoke_read::<git_log::FindRequest>(context, input),
        stars::Get::ID => invoke_read::<stars::Get>(context, input),
        recent_pushes::List::ID => invoke_read::<recent_pushes::List>(context, input),
        push_attribution::Verify::ID => invoke_read::<push_attribution::Verify>(context, input),
        push_attribution::Latest::ID => invoke_read::<push_attribution::Latest>(context, input),
        pull_branch::HasPullForPush::ID => {
            invoke_read::<pull_branch::HasPullForPush>(context, input)
        }
        pull_branch::FindOpenComparison::ID => {
            invoke_read::<pull_branch::FindOpenComparison>(context, input)
        }
        attachments::Get::ID => invoke_read::<attachments::Get>(context, input),
        attachments::Due::ID => invoke_read::<attachments::Due>(context, input),
        mentions::Pending::ID => invoke_read::<mentions::Pending>(context, input),
        mention_settings::Get::ID => invoke_read::<mention_settings::Get>(context, input),
        watches::Get::ID => invoke_read::<watches::Get>(context, input),
        watches::GetThread::ID => invoke_read::<watches::GetThread>(context, input),
        watches::ListDiscussions::ID => invoke_read::<watches::ListDiscussions>(context, input),
        watches::ListTimedDiscussions::ID => {
            invoke_read::<watches::ListTimedDiscussions>(context, input)
        }
        watches::InboxVisibility::ID => invoke_read::<watches::InboxVisibility>(context, input),
        watches::PublishedReleases::ID => invoke_read::<watches::PublishedReleases>(context, input),
        watches::ReleaseWatchers::ID => invoke_read::<watches::ReleaseWatchers>(context, input),
        watches::ListWatchers::ID => invoke_read::<watches::ListWatchers>(context, input),
        watches::Unmuted::ID => invoke_read::<watches::Unmuted>(context, input),
        #[cfg(test)]
        projection::tests::Inspect::ID => invoke_read::<projection::tests::Inspect>(context, input),
        #[cfg(test)]
        projection::tests::InspectHistorical::ID => {
            invoke_read::<projection::tests::InspectHistorical>(context, input)
        }
        projection::preparation::GetState::ID => {
            invoke_read::<projection::preparation::GetState>(context, input)
        }
        projects::preparation::GetState::ID => {
            invoke_read::<projects::preparation::GetState>(context, input)
        }
        projects::ListProjects::ID => invoke_read::<projects::ListProjects>(context, input),
        projects::GetProject::ID => invoke_read::<projects::GetProject>(context, input),
        projects::GetHistory::ID => invoke_read::<projects::GetHistory>(context, input),
        projects::Candidates::ID => invoke_read::<projects::Candidates>(context, input),
        projects::WorkSummaries::ID => invoke_read::<projects::WorkSummaries>(context, input),
        issues::issue_type::search::Match::ID => {
            invoke_read::<issues::issue_type::search::Match>(context, input)
        }
        projects::Items::ID => invoke_read::<projects::Items>(context, input),
        projects::Memberships::ID => invoke_read::<projects::Memberships>(context, input),
        projects::hierarchy::GetHierarchy::ID => {
            invoke_read::<projects::hierarchy::GetHierarchy>(context, input)
        }
        #[cfg(test)]
        collaboration::submissions::preparation::Inspect::ID => {
            invoke_read::<collaboration::submissions::preparation::Inspect>(context, input)
        }
        #[cfg(test)]
        collaboration::state::Inspect::ID => {
            invoke_read::<collaboration::state::Inspect>(context, input)
        }
        collaboration::submissions::preparation::GetPreparation::ID => {
            invoke_read::<collaboration::submissions::preparation::GetPreparation>(context, input)
        }
        pulls::rollups::GetRollups::ID => invoke_read::<pulls::rollups::GetRollups>(context, input),
        issues::views::List::ID => invoke_read::<issues::views::List>(context, input),
        issues::pins::GetPins::ID => invoke_read::<issues::pins::GetPins>(context, input),
        collaboration::bulk::Select::ID => {
            invoke_read::<collaboration::bulk::Select>(context, input)
        }
        GetPullLifecycleStatus::ID => invoke_read::<GetPullLifecycleStatus>(context, input),
        search::heads::GetSourceState::ID => {
            invoke_read::<search::heads::GetSourceState>(context, input)
        }
        search::heads::ListForkRefs::ID => {
            invoke_read::<search::heads::ListForkRefs>(context, input)
        }
        review_dismissals::GetReviewState::ID => {
            invoke_read::<review_dismissals::GetReviewState>(context, input)
        }
        review_dismissals::GetReviewDetail::ID => {
            invoke_read::<review_dismissals::GetReviewDetail>(context, input)
        }
        review_dismissals::ListReviewDetails::ID => {
            invoke_read::<review_dismissals::ListReviewDetails>(context, input)
        }
        GetPullDetail::ID => invoke_read::<GetPullDetail>(context, input),
        issues::lifecycle::GetIssueLifecycleStatus::ID => {
            invoke_read::<issues::lifecycle::GetIssueLifecycleStatus>(context, input)
        }
        #[cfg(test)]
        assignments::migration::InspectColumns::ID => {
            invoke_read::<assignments::migration::InspectColumns>(context, input)
        }
        <assignments::GetAssignmentBatch as Read>::ID => {
            invoke_read::<assignments::GetAssignmentBatch>(context, input)
        }
        <search::index::GetSearchIndexStatus as Read>::ID => {
            invoke_read::<search::index::GetSearchIndexStatus>(context, input)
        }
        <search::assignees::AssigneeOptions as Read>::ID => {
            invoke_read::<search::assignees::AssigneeOptions>(context, input)
        }
        <search::labels::LabelOptions as Read>::ID => {
            invoke_read::<search::labels::LabelOptions>(context, input)
        }
        search::index::references::FindReferences::ID => {
            invoke_read::<search::index::references::FindReferences>(context, input)
        }
        <search::milestones::MilestoneOptions as Read>::ID => {
            invoke_read::<search::milestones::MilestoneOptions>(context, input)
        }
        <search::completion::CompleteSearch as Read>::ID => {
            invoke_read::<search::completion::CompleteSearch>(context, input)
        }
        <GetLink as Read>::ID => invoke_read::<GetLink>(context, input),
        <ListLinks as Read>::ID => invoke_read::<ListLinks>(context, input),
        collaboration::GetDevelopmentEndpoint::ID => {
            invoke_read::<collaboration::GetDevelopmentEndpoint>(context, input)
        }
        collaboration::links::branches::Get::ID => {
            invoke_read::<collaboration::links::branches::Get>(context, input)
        }
        collaboration::links::branches::creation::Get::ID => {
            invoke_read::<collaboration::links::branches::creation::Get>(context, input)
        }
        collaboration::links::branches::creation::Due::ID => {
            invoke_read::<collaboration::links::branches::creation::Due>(context, input)
        }
        collaboration::links::branches::creation::PendingForPull::ID => {
            invoke_read::<collaboration::links::branches::creation::PendingForPull>(context, input)
        }
        cross::Get::ID => invoke_read::<cross::Get>(context, input),
        cross::Backfill::ID => invoke_read::<cross::Backfill>(context, input),
        cross::Pending::ID => invoke_read::<cross::Pending>(context, input),
        <collaboration::conversation::ListConversation as Read>::ID => {
            invoke_read::<collaboration::conversation::ListConversation>(context, input)
        }
        collaboration::edit_history::List::ID => {
            invoke_read::<collaboration::edit_history::List>(context, input)
        }
        collaboration::edit_history::Get::ID => {
            invoke_read::<collaboration::edit_history::Get>(context, input)
        }
        collaboration::dependencies::GetImpact::ID => {
            invoke_read::<collaboration::dependencies::GetImpact>(context, input)
        }
        collaboration::dependencies::List::ID => {
            invoke_read::<collaboration::dependencies::List>(context, input)
        }
        collaboration::dependencies::Get::ID => {
            invoke_read::<collaboration::dependencies::Get>(context, input)
        }
        collaboration::locks::Get::ID => invoke_read::<collaboration::locks::Get>(context, input),
        <collaboration::activity::ListActivity as Read>::ID => {
            invoke_read::<collaboration::activity::ListActivity>(context, input)
        }
        <GetReactions as Read>::ID => invoke_read::<GetReactions>(context, input),
        <ListMilestoneItems as Read>::ID => invoke_read::<ListMilestoneItems>(context, input),
        <GetMilestone as Read>::ID => invoke_read::<GetMilestone>(context, input),
        <ListMilestones as Read>::ID => invoke_read::<ListMilestones>(context, input),
        <GetAssignment as Read>::ID => invoke_read::<GetAssignment>(context, input),
        <GetIssue as Read>::ID => invoke_read::<GetIssue>(context, input),
        <GetIssueDetail as Read>::ID => invoke_read::<GetIssueDetail>(context, input),
        <issues::transfer::Capture as Read>::ID => {
            invoke_read::<issues::transfer::Capture>(context, input)
        }
        issues::transfer::publication::GetMove::ID => {
            invoke_read::<issues::transfer::publication::GetMove>(context, input)
        }
        issues::transfer::publication::GetLocation::ID => {
            invoke_read::<issues::transfer::publication::GetLocation>(context, input)
        }
        issues::transfer::publication::GetLocations::ID => {
            invoke_read::<issues::transfer::publication::GetLocations>(context, input)
        }
        projects::organization_issue::GetCreatedIssue::ID => {
            invoke_read::<projects::organization_issue::GetCreatedIssue>(context, input)
        }
        issues::transfer::publication::HasReservations::ID => {
            invoke_read::<issues::transfer::publication::HasReservations>(context, input)
        }
        <GetComment as Read>::ID => invoke_read::<GetComment>(context, input),
        <ListDiscussions as Read>::ID => invoke_read::<ListDiscussions>(context, input),
        search::index::work::ListWorkspaceWork::ID => {
            invoke_read::<search::index::work::ListWorkspaceWork>(context, input)
        }
        <ListComments as Read>::ID => invoke_read::<ListComments>(context, input),
        <ListLabels as Read>::ID => invoke_read::<ListLabels>(context, input),
        <ListCommitStatuses as Read>::ID => invoke_read::<ListCommitStatuses>(context, input),
        <GetCommitStatusSubmission as Read>::ID => {
            invoke_read::<GetCommitStatusSubmission>(context, input)
        }
        <ListCheckRuns as Read>::ID => invoke_read::<ListCheckRuns>(context, input),
        <GetCheckRun as Read>::ID => invoke_read::<GetCheckRun>(context, input),
        <check_scans::CountByCommit as Read>::ID => {
            invoke_read::<check_scans::CountByCommit>(context, input)
        }
        <GetCheckCreateSubmission as Read>::ID => {
            invoke_read::<GetCheckCreateSubmission>(context, input)
        }
        <GetCheckUpdateSubmission as Read>::ID => {
            invoke_read::<GetCheckUpdateSubmission>(context, input)
        }
        <GetBranchProtections as Read>::ID => invoke_read::<GetBranchProtections>(context, input),
        <rulesets::GetRulesets as Read>::ID => invoke_read::<rulesets::GetRulesets>(context, input),
        <rulesets::GetRefPolicy as Read>::ID => {
            invoke_read::<rulesets::GetRefPolicy>(context, input)
        }
        <GetMergeMethods as Read>::ID => invoke_read::<GetMergeMethods>(context, input),
        <GetEffectiveMergeMethods as Read>::ID => {
            invoke_read::<GetEffectiveMergeMethods>(context, input)
        }
        pull_auto_merge::Get::ID => invoke_read::<pull_auto_merge::Get>(context, input),
        pull_auto_merge::Pending::ID => invoke_read::<pull_auto_merge::Pending>(context, input),
        pull_auto_merge::list::List::ID => {
            invoke_read::<pull_auto_merge::list::List>(context, input)
        }
        <GetRepositoryLifecycle as Read>::ID => {
            invoke_read::<GetRepositoryLifecycle>(context, input)
        }
        <GetPull as Read>::ID => invoke_read::<GetPull>(context, input),
        pull_reopen::ForReopen::ID => invoke_read::<pull_reopen::ForReopen>(context, input),
        pull_branch::InUse::ID => invoke_read::<pull_branch::InUse>(context, input),
        pull_branch::PendingCleanup::ID => {
            invoke_read::<pull_branch::PendingCleanup>(context, input)
        }
        pull_branch::HasCleanup::ID => invoke_read::<pull_branch::HasCleanup>(context, input),
        pull_base::stacked::Inspect::ID => {
            invoke_read::<pull_base::stacked::Inspect>(context, input)
        }
        pull_base::stacked::Resolve::ID => {
            invoke_read::<pull_base::stacked::Resolve>(context, input)
        }
        viewed::GetViewedFiles::ID => invoke_read::<viewed::GetViewedFiles>(context, input),
        pending_reviews::Get::ID => invoke_read::<pending_reviews::Get>(context, input),
        dataset_exports::Inspect::ID => invoke_read::<dataset_exports::Inspect>(context, input),
        lance_releases::Current::ID => invoke_read::<lance_releases::Current>(context, input),
        lance_releases::Serving::ID => invoke_read::<lance_releases::Serving>(context, input),
        lance_releases::Resolve::ID => invoke_read::<lance_releases::Resolve>(context, input),
        lance_releases::Preflight::ID => invoke_read::<lance_releases::Preflight>(context, input),
        lance::Ancestors::ID => invoke_read::<lance::Ancestors>(context, input),
        lance::Pending::ID => invoke_read::<lance::Pending>(context, input),
        lance::History::ID => invoke_read::<lance::History>(context, input),
        lance::Unsettled::ID => invoke_read::<lance::Unsettled>(context, input),
        lance::Permissions::ID => invoke_read::<lance::Permissions>(context, input),
        lance::namespace::Load::ID => invoke_read::<lance::namespace::Load>(context, input),
        lance::Inspect::ID => invoke_read::<lance::Inspect>(context, input),
        dataset_sql::Inspect::ID => invoke_read::<dataset_sql::Inspect>(context, input),
        dataset_sql::History::ID => invoke_read::<dataset_sql::History>(context, input),
        iceberg_controls::Overview::ID => invoke_read::<iceberg_controls::Overview>(context, input),
        iceberg_controls::Inspect::ID => invoke_read::<iceberg_controls::Inspect>(context, input),
        iceberg_controls::Monitors::ID => invoke_read::<iceberg_controls::Monitors>(context, input),
        iceberg_compute::Get::ID => invoke_read::<iceberg_compute::Get>(context, input),
        iceberg_history::Status::ID => invoke_read::<iceberg_history::Status>(context, input),
        iceberg_history::History::ID => invoke_read::<iceberg_history::History>(context, input),
        iceberg_history::ResultBlocks::ID => {
            invoke_read::<iceberg_history::ResultBlocks>(context, input)
        }
        iceberg_results::Fetch::ID => invoke_read::<iceberg_results::Fetch>(context, input),
        iceberg_append::Wait::ID => invoke_read::<iceberg_append::Wait>(context, input),
        iceberg_query::Admission::ID => invoke_read::<iceberg_query::Admission>(context, input),
        iceberg_query::Reader::ID => invoke_read::<iceberg_query::Reader>(context, input),
        iceberg_query::Inspect::ID => invoke_read::<iceberg_query::Inspect>(context, input),
        iceberg_maintenance::Operations::ID => {
            invoke_read::<iceberg_maintenance::Operations>(context, input)
        }
        iceberg_maintenance::Status::ID => {
            invoke_read::<iceberg_maintenance::Status>(context, input)
        }
        dataset_jobs::GetSearch::ID => invoke_read::<dataset_jobs::GetSearch>(context, input),
        dataset_jobs::Get::ID => invoke_read::<dataset_jobs::Get>(context, input),
        dataset_jobs::Summaries::ID => invoke_read::<dataset_jobs::Summaries>(context, input),
        dataset_jobs::Assistance::ID => invoke_read::<dataset_jobs::Assistance>(context, input),
        dataset_jobs::Due::ID => invoke_read::<dataset_jobs::Due>(context, input),
        dataset_jobs::Checkpoints::ID => invoke_read::<dataset_jobs::Checkpoints>(context, input),
        dataset_jobs::GetJob::ID => invoke_read::<dataset_jobs::GetJob>(context, input),
        actions::publication::Tracking::ID => {
            invoke_read::<actions::publication::Tracking>(context, input)
        }
        actions::gate::Available::ID => invoke_read::<actions::gate::Available>(context, input),
        agents::InspectAdmission::ID => invoke_read::<agents::InspectAdmission>(context, input),
        agents::GetState::ID => invoke_read::<agents::GetState>(context, input),
        agents::Find::ID => invoke_read::<agents::Find>(context, input),
        agents::Pins::ID => invoke_read::<agents::Pins>(context, input),
        agents::List::ID => invoke_read::<agents::List>(context, input),
        agents::Check::ID => invoke_read::<agents::Check>(context, input),
        actions::GetState::ID => invoke_read::<actions::GetState>(context, input),
        actions::Receipt::ID => invoke_read::<actions::Receipt>(context, input),
        actions::Submission::ID => invoke_read::<actions::Submission>(context, input),
        actions::History::ID => invoke_read::<actions::History>(context, input),
        actions::caches::List::ID => invoke_read::<actions::caches::List>(context, input),
        actions::push::QueueFull::ID => invoke_read::<actions::push::QueueFull>(context, input),
        actions::skips::List::ID => invoke_read::<actions::skips::List>(context, input),
        actions::rerun::Attempt::ID => invoke_read::<actions::rerun::Attempt>(context, input),
        actions::Lookup::ID => invoke_read::<actions::Lookup>(context, input),
        actions::permits::Authority::ID => {
            invoke_read::<actions::permits::Authority>(context, input)
        }
        actions::permits::Active::ID => invoke_read::<actions::permits::Active>(context, input),
        file_commands::GetState::ID => invoke_read::<file_commands::GetState>(context, input),
        file_commands::Get::ID => invoke_read::<file_commands::Get>(context, input),
        deploy_tokens::GetAuditStatus::ID => {
            invoke_read::<deploy_tokens::GetAuditStatus>(context, input)
        }
        deploy_tokens::PendingAudit::ID => {
            invoke_read::<deploy_tokens::PendingAudit>(context, input)
        }
        deploy_tokens::List::ID => invoke_read::<deploy_tokens::List>(context, input),
        deploy_tokens::Verify::ID => invoke_read::<deploy_tokens::Verify>(context, input),
        webhooks::View::ID => invoke_read::<webhooks::View>(context, input),
        webhooks::HasSubscribers::ID => invoke_read::<webhooks::HasSubscribers>(context, input),
        webhooks::HasWork::ID => invoke_read::<webhooks::HasWork>(context, input),
        webhooks::Current::ID => invoke_read::<webhooks::Current>(context, input),
        webhooks::QueueStats::ID => invoke_read::<webhooks::QueueStats>(context, input),
        webhooks::sync::Next::ID => invoke_read::<webhooks::sync::Next>(context, input),
        commit_closures::Next::ID => invoke_read::<commit_closures::Next>(context, input),
        commit_closures::Cross::ID => invoke_read::<commit_closures::Cross>(context, input),
        descriptions::View::ID => invoke_read::<descriptions::View>(context, input),
        descriptions::Pending::ID => invoke_read::<descriptions::Pending>(context, input),
        commit_closures::OpenStateVersion::ID => {
            invoke_read::<commit_closures::OpenStateVersion>(context, input)
        }
        integrations::pipelines::Due::ID => {
            invoke_read::<integrations::pipelines::Due>(context, input)
        }
        integrations::pipelines::Get::ID => {
            invoke_read::<integrations::pipelines::Get>(context, input)
        }
        integrations::Configuration::ID => {
            invoke_read::<integrations::Configuration>(context, input)
        }
        integrations::List::ID => invoke_read::<integrations::List>(context, input),
        integrations::RunHistory::ID => invoke_read::<integrations::RunHistory>(context, input),
        required_checks::Get::ID => invoke_read::<required_checks::Get>(context, input),
        GetPullCreation::ID => invoke_read::<GetPullCreation>(context, input),
        <GetPullSubmission as Read>::ID => invoke_read::<GetPullSubmission>(context, input),
        <review_requests::GetReviewRequest as Read>::ID => {
            invoke_read::<review_requests::GetReviewRequest>(context, input)
        }
        review_requests::routing::ReadHistory::ID => {
            invoke_read::<review_requests::routing::ReadHistory>(context, input)
        }
        <reviewers::ListReviewers as Read>::ID => {
            invoke_read::<reviewers::ListReviewers>(context, input)
        }

        <ListPulls as Read>::ID => invoke_read::<ListPulls>(context, input),
        <ListMergedPullsForRelease as Read>::ID => {
            invoke_read::<ListMergedPullsForRelease>(context, input)
        }
        <GetPullComment as Read>::ID => invoke_read::<GetPullComment>(context, input),
        <ListPullComments as Read>::ID => invoke_read::<ListPullComments>(context, input),
        <GetPullReview as Read>::ID => invoke_read::<GetPullReview>(context, input),
        <ListPullReviews as Read>::ID => invoke_read::<ListPullReviews>(context, input),
        <GetPullReviewSubmission as Read>::ID => {
            invoke_read::<GetPullReviewSubmission>(context, input)
        }
        <CountUnresolvedConversations as Read>::ID => {
            invoke_read::<CountUnresolvedConversations>(context, input)
        }
        <GetPullReviewThread as Read>::ID => invoke_read::<GetPullReviewThread>(context, input),
        <suggestions::PrepareSuggestions as Read>::ID => {
            invoke_read::<suggestions::PrepareSuggestions>(context, input)
        }
        <suggestions::VerifySuggestionVersions as Read>::ID => {
            invoke_read::<suggestions::VerifySuggestionVersions>(context, input)
        }
        <GetReviewNavigation as Read>::ID => invoke_read::<GetReviewNavigation>(context, input),
        <ListPullReviewThreads as Read>::ID => invoke_read::<ListPullReviewThreads>(context, input),
        <GetPullReviewThreadSubmission as Read>::ID => {
            invoke_read::<GetPullReviewThreadSubmission>(context, input)
        }
        <GetPullReviewReply as Read>::ID => invoke_read::<GetPullReviewReply>(context, input),
        <ListPullReviewReplies as Read>::ID => invoke_read::<ListPullReviewReplies>(context, input),
        <GetPullReviewReplySubmission as Read>::ID => {
            invoke_read::<GetPullReviewReplySubmission>(context, input)
        }
        <GetPullMergeSubmission as Read>::ID => {
            invoke_read::<GetPullMergeSubmission>(context, input)
        }
        releases::asset_state::GetState::ID => {
            invoke_read::<releases::asset_state::GetState>(context, input)
        }
        releases::asset_state::GetWorkspace::ID => {
            invoke_read::<releases::asset_state::GetWorkspace>(context, input)
        }
        releases::protection::GetPolicy::ID => {
            invoke_read::<releases::protection::GetPolicy>(context, input)
        }
        releases::protection::CheckTags::ID => {
            invoke_read::<releases::protection::CheckTags>(context, input)
        }
        <GetRelease as Read>::ID => invoke_read::<GetRelease>(context, input),
        <GetReleaseByTag as Read>::ID => invoke_read::<GetReleaseByTag>(context, input),
        <GetReleaseSubmission as Read>::ID => invoke_read::<GetReleaseSubmission>(context, input),
        <ListReleases as Read>::ID => invoke_read::<ListReleases>(context, input),
        <projection::GetProjectionState as Read>::ID => {
            invoke_read::<projection::GetProjectionState>(context, input)
        }
        _ => Err(crate::cells::Error::Invalid("unknown repository operation")),
    }
}
