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
use crate::cells::OperationId;

pub(in crate::cells) fn dispatch_mutation(
    context: &mut Transaction<'_>,
    id: u32,
    input: serde_json::Value,
) -> crate::cells::Result<MutationResult<serde_json::Value>> {
    let maintenance = id == releases::asset_state::Prepare::ID
        || id == projects::preparation::Prepare::ID
        || id == projection::preparation::Prepare::ID
        || id == search::index::RebuildIndex::ID
        || id == assignments::MigrateAssignments::ID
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
    let result = dispatch_command(context, id, input)?;
    // Domain writes, metadata projections, and their receipt share the SDK
    // transaction. Failed projection work must roll the domain write back.
    if !maintenance && matches!(result, MutationResult::Success(_)) {
        search::index::flush(context)?;
    }
    Ok(result)
}

crate::cells::operation::dispatch! {
    Mutation dispatch_command, "unknown repository operation";
    agents::ArchiveDeleted => "repository.agents.archive_deleted",
    agents::SetDrain => "repository.agents.set_drain",
    agents::SelectProfiles => "repository.agents.select_profiles",
    agents::Prepare => "repository.agents.prepare",
    agents::Admit => "repository.agents.admit",
    agents::Retired => "repository.agents.retired",
    agents::Control => "repository.agents.control",
    #[cfg(test)]
    crate::cells::operation::Counter => "repository.test.counter",
    git_publication::DecideBatch => "repository.git_publication.decide_batch",
    git_publication::Decide => "repository.git_publication.decide",
    git_publication::Finish => "repository.git_publication.finish",
    git_publication::ReserveRoot => "repository.git_publication.reserve_root",
    git_publication::ReleaseRoot => "repository.git_publication.release_root",
    git_log::Append => "repository.git_log.append",
    #[cfg(test)]
    git_log::tests::Exercise => "repository.git_log.tests.exercise",
    git_log::Settle => "repository.git_log.settle",
    github_import::Import => "repository.github_import.import",
    stars::Set => "repository.stars.set",
    issues::transfer::Stage => "repository.issues.transfer.stage",
    issues::transfer::publication::Prepare => "repository.issues.transfer.publication.prepare",
    issues::transfer::publication::Retire => "repository.issues.transfer.publication.retire",
    issues::transfer::publication::Publish => "repository.issues.transfer.publication.publish",
    issues::transfer::publication::Fence => "repository.issues.transfer.publication.fence",
    recent_pushes::Record => "repository.recent_pushes.record",
    push_attribution::Record => "repository.push_attribution.record",
    #[cfg(test)]
    SeedHistoricalMerges => "repository.seed_historical_merges",
    attachments::Reserve => "repository.attachments.reserve",
    attachments::Finish => "repository.attachments.finish",
    attachments::Expire => "repository.attachments.expire",
    attachments::Collect => "repository.attachments.collect",
    mentions::Acknowledge => "repository.mentions.acknowledge",
    mentions::Enroll => "repository.mentions.enroll",
    mention_settings::Set => "repository.mention_settings.set",
    watches::Set => "repository.watches.set",
    watches::SetThread => "repository.watches.set_thread",
    #[cfg(test)]
    watches::SetFollowTimes => "repository.watches.set_follow_times",
    watches::UnsubscribeDiscussions => "repository.watches.unsubscribe_discussions",
    watches::Dismiss => "repository.watches.dismiss",
    watches::AcknowledgeRelease => "repository.watches.acknowledge_release",
    #[cfg(test)]
    projection::tests::Historical => "repository.projection.tests.historical",
    #[cfg(test)]
    projection::tests::Released => "repository.projection.tests.released",
    #[cfg(test)]
    projects::tests::Historical => "repository.projects.tests.historical",
    projects::Change => "repository.projects.change",
    projects::organization_issue::Publish => "repository.projects.organization_issue.publish",
    projects::organization_issue::Fence => "repository.projects.organization_issue.fence",
    projects::preparation::Prepare => "repository.projects.preparation.prepare",
    projection::preparation::Prepare => "repository.projection.preparation.prepare",
    #[cfg(test)]
    collaboration::creation::ExhaustProgress => "repository.collaboration.creation.exhaust_progress",
    #[cfg(test)]
    collaboration::submissions::preparation::Historical => "repository.collaboration.submissions.preparation.historical",
    #[cfg(test)]
    collaboration::submissions::preparation::Interrupted => "repository.collaboration.submissions.preparation.interrupted",
    #[cfg(test)]
    collaboration::state::Historical => "repository.collaboration.state.historical",
    #[cfg(test)]
    collaboration::state::FailedPreparation => "repository.collaboration.state.failed_preparation",
    collaboration::submissions::preparation::Prepare => "repository.collaboration.submissions.preparation.prepare",
    issues::views::Replace => "repository.issues.views.replace",
    issues::pins::SetPins => "repository.issues.pins.set_pins",
    issues::issue_type::Set => "repository.issues.issue_type.set",
    collaboration::bulk::Edit => "repository.collaboration.bulk.edit",
    collaboration::state::ChangeState => "repository.collaboration.state.change_state",
    collaboration::edit_history::Redact => "repository.collaboration.edit_history.redact",
    collaboration::dependencies::Set => "repository.collaboration.dependencies.set",
    collaboration::duplicates::Undo => "repository.collaboration.duplicates.undo",
    collaboration::minimization::Set => "repository.collaboration.minimization.set",
    #[cfg(test)]
    search::index::tests::IndexFixture => "repository.search.index.tests.index_fixture",
    collaboration::locks::Set => "repository.collaboration.locks.set",
    #[cfg(test)]
    search::reviews::status::PreviousFormat => "repository.search.reviews.status.previous_format",
    #[cfg(test)]
    rollups::PreviousFormat => "repository.rollups.previous_format",
    #[cfg(test)]
    rollups::BeforeCommitSummaries => "repository.rollups.before_commit_summaries",
    #[cfg(test)]
    issues::lifecycle::tests::Historical => "repository.issues.lifecycle.tests.historical",
    #[cfg(test)]
    pulls::lifecycle::Historical => "repository.pulls.lifecycle.historical",
    review_dismissals::PrepareReviewState => "repository.review_dismissals.prepare_review_state",
    #[cfg(test)]
    review_dismissals::Historical => "repository.review_dismissals.historical",
    review_dismissals::DismissReview => "repository.review_dismissals.dismiss_review",
    PreparePullLifecycle => "repository.prepare_pull_lifecycle",
    issues::lifecycle::PrepareIssueLifecycle => "repository.issues.lifecycle.prepare_issue_lifecycle",
    #[cfg(test)]
    collaboration::conversation::tests::Inspect => "repository.collaboration.conversation.tests.inspect",
    #[cfg(test)]
    reviewers::PreviousIndex => "repository.reviewers.previous_index",
    #[cfg(test)]
    search::contributions::tests::DeleteSource => "repository.search.contributions.tests.delete_source",
    #[cfg(test)]
    assignments::migration::SeedSubjects => "repository.assignments.migration.seed_subjects",
    assignments::MigrateAssignments => "repository.assignments.migrate_assignments",
    search::index::RebuildIndex => "repository.search.index.rebuild_index",
    review_requests::SetReviewRequest => "repository.review_requests.set_review_request",
    review_requests::teams::SetTeamReviewRequest => "repository.review_requests.teams.set_team_review_request",
    SetPullReadiness => "repository.set_pull_readiness",
    SetLink => "repository.set_link",
    collaboration::links::branches::Set => "repository.collaboration.links.branches.set",
    collaboration::links::branches::creation::Reserve => "repository.collaboration.links.branches.creation.reserve",
    collaboration::links::branches::creation::Settle => "repository.collaboration.links.branches.creation.settle",
    collaboration::links::branches::promotion::Prepare => "repository.collaboration.links.branches.promotion.prepare",
    cross::Complete => "repository.cross.complete",
    cross::Advance => "repository.cross.advance",
    pulls::CreatePullWithLinks => "repository.pulls.create_pull_with_links",
    commit_closures::Reserve => "repository.commit_closures.reserve",
    commit_closures::Resolve => "repository.commit_closures.resolve",
    descriptions::Acknowledge => "repository.descriptions.acknowledge",
    descriptions::Backfill => "repository.descriptions.backfill",
    commit_closures::CloseCross => "repository.commit_closures.close_cross",
    SetReaction => "repository.set_reaction",
    CreateMilestone => "repository.create_milestone",
    EditMilestone => "repository.edit_milestone",
    AssignMilestone => "repository.assign_milestone",
    CreateIssue => "repository.create_issue",
    CreateComment => "repository.create_comment",
    UpdateIssue => "repository.update_issue",
    UpdateComment => "repository.update_comment",
    CreateLabel => "repository.create_label",
    UpdateLabel => "repository.update_label",
    DeleteLabel => "repository.delete_label",
    CreateCommitStatus => "repository.create_commit_status",
    CreateCheckRun => "repository.create_check_run",
    UpdateCheckRun => "repository.update_check_run",
    rulesets::ReplaceRulesets => "repository.rulesets.replace_rulesets",
    ReplaceMergeMethods => "repository.replace_merge_methods",
    ReplaceBranchProtections => "repository.replace_branch_protections",
    ReplaceRepositoryLifecycle => "repository.replace_repository_lifecycle",
    CreatePull => "repository.create_pull",
    RejectStalePullComparison => "repository.reject_stale_pull_comparison",
    viewed::SetViewedFile => "repository.viewed.set_viewed_file",
    pending_reviews::Change => "repository.pending_reviews.change",
    pending_reviews::Submit => "repository.pending_reviews.submit",
    #[cfg(test)]
    file_commands::ReclaimLater => "repository.file_commands.reclaim_later",
    #[cfg(test)]
    file_commands::Unprepare => "repository.file_commands.unprepare",
    dataset_exports::Change => "repository.dataset_exports.change",
    lance_releases::Activate => "repository.lance_releases.activate",
    lance::ReplaceGrants => "repository.lance.replace_grants",
    lance::namespace::Commit => "repository.lance.namespace.commit",
    #[cfg(test)]
    lance::tests::AgeVersions => "repository.lance.tests.age_versions",
    #[cfg(test)]
    lance::tests::SeedLedger => "repository.lance.tests.seed_ledger",
    lance::retention::Retire => "repository.lance.retention.retire",
    lance::Change => "repository.lance.change",
    lance::Reconcile => "repository.lance.reconcile",
    dataset_sql::Change => "repository.dataset_sql.change",
    iceberg_controls::Change => "repository.iceberg_controls.change",
    iceberg_compute::Set => "repository.iceberg_compute.set",
    #[cfg(test)]
    iceberg_history::Age => "repository.iceberg_history.age",
    iceberg_history::Cancel => "repository.iceberg_history.cancel",
    iceberg_append::Change => "repository.iceberg_append.change",
    iceberg_query::Change => "repository.iceberg_query.change",
    iceberg_maintenance::Configure => "repository.iceberg_maintenance.configure",
    iceberg_maintenance::Claim => "repository.iceberg_maintenance.claim",
    iceberg_maintenance::Schedule => "repository.iceberg_maintenance.schedule",
    iceberg_maintenance::Finish => "repository.iceberg_maintenance.finish",
    dataset_jobs::Admit => "repository.dataset_jobs.admit",
    dataset_jobs::Claim => "repository.dataset_jobs.claim",
    dataset_jobs::FenceTicket => "repository.dataset_jobs.fence_ticket",
    dataset_jobs::Advance => "repository.dataset_jobs.advance",
    dataset_jobs::Control => "repository.dataset_jobs.control",
    #[cfg(test)]
    dataset_jobs::ExpireLease => "repository.dataset_jobs.expire_lease",
    actions::publication::Published => "repository.actions.publication.published",
    actions::publication::Owned => "repository.actions.publication.owned",
    actions::publication::Deleted => "repository.actions.publication.deleted",
    #[cfg(test)]
    actions::cache::Exercise => "repository.actions.cache.exercise",
    actions::cache::Find => "repository.actions.cache.find",
    actions::cache::Collect => "repository.actions.cache.collect",
    actions::cache::Reserve => "repository.actions.cache.reserve",
    actions::caches::Remove => "repository.actions.caches.remove",
    actions::captures::Settle => "repository.actions.captures.settle",
    actions::reports::Report => "repository.actions.reports.report",
    actions::permits::ExecutorPermit => "repository.actions.permits.executor_permit",
    #[cfg(test)]
    actions::refresh::Exercise => "repository.actions.refresh.exercise",
    actions::refresh::Advance => "repository.actions.refresh.advance",
    actions::schedules::Refuse => "repository.actions.schedules.refuse",
    actions::refresh::Approved => "repository.actions.refresh.approved",
    actions::queue::Request => "repository.actions.queue.request",
    actions::pull::Resolve => "repository.actions.pull.resolve",
    actions::push::Resolve => "repository.actions.push.resolve",
    actions::lines::Removed => "repository.actions.lines.removed",
    actions::Prepare => "repository.actions.prepare",
    actions::Reserve => "repository.actions.reserve",
    #[cfg(test)]
    actions::tests::Exercise => "repository.actions.tests.exercise",
    #[cfg(test)]
    actions::tests::SetQueue => "repository.actions.tests.set_queue",
    #[cfg(test)]
    actions::tests::Rely => "repository.actions.tests.rely",
    #[cfg(test)]
    actions::tests::Settle => "repository.actions.tests.settle",
    #[cfg(test)]
    actions::skips::Exercise => "repository.actions.skips.exercise",
    actions::rerun::Rerun => "repository.actions.rerun.rerun",
    actions::Admit => "repository.actions.admit",
    actions::CancelRun => "repository.actions.cancel_run",
    actions::Finish => "repository.actions.finish",
    #[cfg(test)]
    dataset_jobs::RetireReceipt => "repository.dataset_jobs.retire_receipt",
    file_commands::Prepare => "repository.file_commands.prepare",
    iceberg_replay::Reserve => "repository.iceberg_replay.reserve",
    iceberg_replay::Reclaim => "repository.iceberg_replay.reclaim",
    file_commands::Reserve => "repository.file_commands.reserve",
    file_commands::Freeze => "repository.file_commands.freeze",
    file_commands::FreezeIceberg => "repository.file_commands.freeze_iceberg",
    deploy_tokens::PrepareAudit => "repository.deploy_tokens.prepare_audit",
    deploy_tokens::Acknowledge => "repository.deploy_tokens.acknowledge",
    #[cfg(test)]
    deploy_tokens::tests::Seed => "repository.deploy_tokens.tests.seed",
    deploy_tokens::Change => "repository.deploy_tokens.change",
    webhooks::QueuePublication => "repository.webhooks.queue_publication",
    webhooks::Configure => "repository.webhooks.configure",
    webhooks::Claim => "repository.webhooks.claim",
    webhooks::ClaimBatch => "repository.webhooks.claim_batch",
    webhooks::Finish => "repository.webhooks.finish",
    webhooks::Retry => "repository.webhooks.retry",
    webhooks::BulkRetry => "repository.webhooks.bulk_retry",
    webhooks::sync::Reserve => "repository.webhooks.sync.reserve",
    webhooks::sync::Advance => "repository.webhooks.sync.advance",
    integrations::pipelines::Claim => "repository.integrations.pipelines.claim",
    integrations::pipelines::Save => "repository.integrations.pipelines.save",
    integrations::pipelines::Retry => "repository.integrations.pipelines.retry",
    integrations::pipelines::Review => "repository.integrations.pipelines.review",
    integrations::pipelines::Confirm => "repository.integrations.pipelines.confirm",
    integrations::Configure => "repository.integrations.configure",
    integrations::Edit => "repository.integrations.edit",
    UpdatePull => "repository.update_pull",
    pull_base::Retarget => "repository.pull_base.retarget",
    pull_base::stacked::Apply => "repository.pull_base.stacked.apply",
    pull_head::Switch => "repository.pull_head.switch",
    pull_auto_merge::Edit => "repository.pull_auto_merge.edit",
    CreatePullComment => "repository.create_pull_comment",
    UpdatePullComment => "repository.update_pull_comment",
    CreatePullReview => "repository.create_pull_review",
    UpdatePullReview => "repository.update_pull_review",
    CreatePullReviewThread => "repository.create_pull_review_thread",
    UpdatePullReviewThread => "repository.update_pull_review_thread",
    CreatePullReviewReply => "repository.create_pull_review_reply",
    UpdatePullReviewReply => "repository.update_pull_review_reply",
    ReservePullMerge => "repository.reserve_pull_merge",
    CaptureMergeEffects => "repository.capture_merge_effects",
    pull_branch::FinishCleanup => "repository.pull_branch.finish_cleanup",
    TransitionPullMerge => "repository.transition_pull_merge",
    releases::protection::Abort => "repository.releases.protection.abort",
    releases::protection::SetPolicy => "repository.releases.protection.set_policy",
    CreateRelease => "repository.create_release",
    UpdateRelease => "repository.update_release",
    CompleteReleasePublication => "repository.complete_release_publication",
    DeleteRelease => "repository.delete_release",
    #[cfg(test)]
    releases::asset_state::Historical => "repository.releases.asset_state.historical",
    releases::asset_state::Prepare => "repository.releases.asset_state.prepare",
    ReserveReleaseAsset => "repository.reserve_release_asset",
    AttachReleaseAsset => "repository.attach_release_asset",
    DeleteReleaseAsset => "repository.delete_release_asset",
    projection::ApplyProjectionBatch => "repository.projection.apply_projection_batch",
}

crate::cells::operation::dispatch! {
    Read dispatch_read, "unknown repository operation";
    asset_retention::VerifyEmpty => "repository.asset_retention.verify_empty",
    agents::InspectAdmission => "repository.agents.inspect_admission",
    agents::GetState => "repository.agents.get_state",
    agents::Find => "repository.agents.find",
    agents::Pins => "repository.agents.pins",
    agents::List => "repository.agents.list",
    agents::Check => "repository.agents.check",
    GetPullCreation => "repository.get_pull_creation",
    #[cfg(test)]
    crate::cells::operation::Counter => "repository.test.counter",
    github_import::ReviewSources => "repository.github_import.review_sources",
    asset_retention::List => "repository.asset_retention.list",
    asset_retention::Baseline => "repository.asset_retention.baseline",
    git_publication::Admit => "repository.git_publication.admit",
    git_publication::GetPending => "repository.git_publication.get_pending",
    git_publication::Get => "repository.git_publication.get",
    git_publication::BillingPosition => "repository.git_publication.billing_position",
    git_publication::ReservedRoot => "repository.git_publication.reserved_root",
    git_log::Load => "repository.git_log.load",
    git_log::FindRequest => "repository.git_log.find_request",
    stars::Get => "repository.stars.get",
    recent_pushes::List => "repository.recent_pushes.list",
    push_attribution::Verify => "repository.push_attribution.verify",
    push_attribution::Latest => "repository.push_attribution.latest",
    pull_branch::HasPullForPush => "repository.pull_branch.has_pull_for_push",
    pull_branch::FindOpenComparison => "repository.pull_branch.find_open_comparison",
    attachments::Get => "repository.attachments.get",
    attachments::Due => "repository.attachments.due",
    mentions::Pending => "repository.mentions.pending",
    mention_settings::Get => "repository.mention_settings.get",
    watches::Get => "repository.watches.get",
    watches::GetThread => "repository.watches.get_thread",
    watches::ListDiscussions => "repository.watches.list_discussions",
    watches::ListTimedDiscussions => "repository.watches.list_timed_discussions",
    watches::InboxVisibility => "repository.watches.inbox_visibility",
    watches::PublishedReleases => "repository.watches.published_releases",
    watches::ReleaseWatchers => "repository.watches.release_watchers",
    watches::ListWatchers => "repository.watches.list_watchers",
    watches::Unmuted => "repository.watches.unmuted",
    #[cfg(test)]
    projection::tests::Inspect => "repository.projection.tests.inspect",
    #[cfg(test)]
    projection::tests::InspectHistorical => "repository.projection.tests.inspect_historical",
    projection::preparation::GetState => "repository.projection.preparation.get_state",
    projects::preparation::GetState => "repository.projects.preparation.get_state",
    projects::ListProjects => "repository.projects.list_projects",
    projects::GetProject => "repository.projects.get_project",
    projects::GetHistory => "repository.projects.get_history",
    projects::Candidates => "repository.projects.candidates",
    projects::WorkSummaries => "repository.projects.work_summaries",
    issues::issue_type::search::Match => "repository.issues.issue_type.search.match",
    projects::Items => "repository.projects.items",
    projects::Memberships => "repository.projects.memberships",
    projects::hierarchy::GetHierarchy => "repository.projects.hierarchy.get_hierarchy",
    #[cfg(test)]
    collaboration::submissions::preparation::Inspect => "repository.collaboration.submissions.preparation.inspect",
    #[cfg(test)]
    collaboration::state::Inspect => "repository.collaboration.state.inspect",
    collaboration::submissions::preparation::GetPreparation => "repository.collaboration.submissions.preparation.get_preparation",
    pulls::rollups::GetRollups => "repository.pulls.rollups.get_rollups",
    issues::views::List => "repository.issues.views.list",
    issues::pins::GetPins => "repository.issues.pins.get_pins",
    collaboration::bulk::Select => "repository.collaboration.bulk.select",
    GetPullLifecycleStatus => "repository.get_pull_lifecycle_status",
    search::heads::GetSourceState => "repository.search.heads.get_source_state",
    search::heads::ListForkRefs => "repository.search.heads.list_fork_refs",
    review_dismissals::GetReviewState => "repository.review_dismissals.get_review_state",
    review_dismissals::GetReviewDetail => "repository.review_dismissals.get_review_detail",
    review_dismissals::ListReviewDetails => "repository.review_dismissals.list_review_details",
    GetPullDetail => "repository.get_pull_detail",
    issues::lifecycle::GetIssueLifecycleStatus => "repository.issues.lifecycle.get_issue_lifecycle_status",
    #[cfg(test)]
    assignments::migration::InspectColumns => "repository.assignments.migration.inspect_columns",
    assignments::GetAssignmentBatch => "repository.assignments.get_assignment_batch",
    search::index::GetSearchIndexStatus => "repository.search.index.get_search_index_status",
    search::assignees::AssigneeOptions => "repository.search.assignees.assignee_options",
    search::labels::LabelOptions => "repository.search.labels.label_options",
    search::index::references::FindReferences => "repository.search.index.references.find_references",
    search::milestones::MilestoneOptions => "repository.search.milestones.milestone_options",
    search::completion::CompleteSearch => "repository.search.completion.complete_search",
    GetLink => "repository.get_link",
    ListLinks => "repository.list_links",
    collaboration::GetDevelopmentEndpoint => "repository.collaboration.get_development_endpoint",
    collaboration::links::branches::Get => "repository.collaboration.links.branches.get",
    collaboration::links::branches::creation::Get => "repository.collaboration.links.branches.creation.get",
    collaboration::links::branches::creation::Due => "repository.collaboration.links.branches.creation.due",
    collaboration::links::branches::creation::PendingForPull => "repository.collaboration.links.branches.creation.pending_for_pull",
    cross::Get => "repository.cross.get",
    cross::Backfill => "repository.cross.backfill",
    cross::Pending => "repository.cross.pending",
    collaboration::conversation::ListConversation => "repository.collaboration.conversation.list_conversation",
    collaboration::edit_history::List => "repository.collaboration.edit_history.list",
    collaboration::edit_history::Get => "repository.collaboration.edit_history.get",
    collaboration::dependencies::GetImpact => "repository.collaboration.dependencies.get_impact",
    collaboration::dependencies::List => "repository.collaboration.dependencies.list",
    collaboration::dependencies::Get => "repository.collaboration.dependencies.get",
    collaboration::locks::Get => "repository.collaboration.locks.get",
    collaboration::activity::ListActivity => "repository.collaboration.activity.list_activity",
    GetReactions => "repository.get_reactions",
    ListMilestoneItems => "repository.list_milestone_items",
    GetMilestone => "repository.get_milestone",
    ListMilestones => "repository.list_milestones",
    GetAssignment => "repository.get_assignment",
    GetIssue => "repository.get_issue",
    GetIssueDetail => "repository.get_issue_detail",
    issues::transfer::Capture => "repository.issues.transfer.capture",
    issues::transfer::publication::GetMove => "repository.issues.transfer.publication.get_move",
    issues::transfer::publication::GetLocation => "repository.issues.transfer.publication.get_location",
    issues::transfer::publication::GetLocations => "repository.issues.transfer.publication.get_locations",
    projects::organization_issue::GetCreatedIssue => "repository.projects.organization_issue.get_created_issue",
    issues::transfer::publication::HasReservations => "repository.issues.transfer.publication.has_reservations",
    GetComment => "repository.get_comment",
    ListDiscussions => "repository.list_discussions",
    search::index::work::ListWorkspaceWork => "repository.search.index.work.list_workspace_work",
    ListComments => "repository.list_comments",
    ListLabels => "repository.list_labels",
    ListCommitStatuses => "repository.list_commit_statuses",
    GetCommitStatusSubmission => "repository.get_commit_status_submission",
    ListCheckRuns => "repository.list_check_runs",
    GetCheckRun => "repository.get_check_run",
    check_scans::CountByCommit => "repository.check_scans.count_by_commit",
    GetCheckCreateSubmission => "repository.get_check_create_submission",
    GetCheckUpdateSubmission => "repository.get_check_update_submission",
    GetBranchProtections => "repository.get_branch_protections",
    rulesets::GetRulesets => "repository.rulesets.get_rulesets",
    rulesets::GetRefPolicy => "repository.rulesets.get_ref_policy",
    GetMergeMethods => "repository.get_merge_methods",
    GetEffectiveMergeMethods => "repository.get_effective_merge_methods",
    pull_auto_merge::Get => "repository.pull_auto_merge.get",
    pull_auto_merge::Pending => "repository.pull_auto_merge.pending",
    pull_auto_merge::list::List => "repository.pull_auto_merge.list.list",
    GetRepositoryLifecycle => "repository.get_repository_lifecycle",
    GetPull => "repository.get_pull",
    pull_reopen::ForReopen => "repository.pull_reopen.for_reopen",
    pull_branch::InUse => "repository.pull_branch.in_use",
    pull_branch::PendingCleanup => "repository.pull_branch.pending_cleanup",
    pull_branch::HasCleanup => "repository.pull_branch.has_cleanup",
    pull_base::stacked::Inspect => "repository.pull_base.stacked.inspect",
    pull_base::stacked::Resolve => "repository.pull_base.stacked.resolve",
    viewed::GetViewedFiles => "repository.viewed.get_viewed_files",
    pending_reviews::Get => "repository.pending_reviews.get",
    dataset_exports::Inspect => "repository.dataset_exports.inspect",
    lance_releases::Current => "repository.lance_releases.current",
    lance_releases::Serving => "repository.lance_releases.serving",
    lance_releases::Resolve => "repository.lance_releases.resolve",
    lance_releases::Preflight => "repository.lance_releases.preflight",
    lance::Ancestors => "repository.lance.ancestors",
    lance::Pending => "repository.lance.pending",
    lance::History => "repository.lance.history",
    lance::Unsettled => "repository.lance.unsettled",
    lance::Permissions => "repository.lance.permissions",
    lance::namespace::Load => "repository.lance.namespace.load",
    lance::Inspect => "repository.lance.inspect",
    dataset_sql::Inspect => "repository.dataset_sql.inspect",
    dataset_sql::History => "repository.dataset_sql.history",
    iceberg_controls::Overview => "repository.iceberg_controls.overview",
    iceberg_controls::Inspect => "repository.iceberg_controls.inspect",
    iceberg_controls::Monitors => "repository.iceberg_controls.monitors",
    iceberg_compute::Get => "repository.iceberg_compute.get",
    iceberg_history::Status => "repository.iceberg_history.status",
    iceberg_history::History => "repository.iceberg_history.history",
    iceberg_history::ResultBlocks => "repository.iceberg_history.result_blocks",
    iceberg_results::Fetch => "repository.iceberg_results.fetch",
    iceberg_append::Wait => "repository.iceberg_append.wait",
    iceberg_query::Admission => "repository.iceberg_query.admission",
    iceberg_query::Reader => "repository.iceberg_query.reader",
    iceberg_query::Inspect => "repository.iceberg_query.inspect",
    iceberg_maintenance::Operations => "repository.iceberg_maintenance.operations",
    iceberg_maintenance::Status => "repository.iceberg_maintenance.status",
    dataset_jobs::GetSearch => "repository.dataset_jobs.get_search",
    dataset_jobs::Get => "repository.dataset_jobs.get",
    dataset_jobs::Summaries => "repository.dataset_jobs.summaries",
    dataset_jobs::Assistance => "repository.dataset_jobs.assistance",
    dataset_jobs::Due => "repository.dataset_jobs.due",
    dataset_jobs::Checkpoints => "repository.dataset_jobs.checkpoints",
    dataset_jobs::GetJob => "repository.dataset_jobs.get_job",
    actions::publication::Tracking => "repository.actions.publication.tracking",
    actions::gate::Available => "repository.actions.gate.available",
    actions::GetState => "repository.actions.get_state",
    actions::Receipt => "repository.actions.receipt",
    actions::Submission => "repository.actions.submission",
    actions::History => "repository.actions.history",
    actions::caches::List => "repository.actions.caches.list",
    actions::push::QueueFull => "repository.actions.push.queue_full",
    actions::skips::List => "repository.actions.skips.list",
    actions::rerun::Attempt => "repository.actions.rerun.attempt",
    actions::Lookup => "repository.actions.lookup",
    actions::permits::Authority => "repository.actions.permits.authority",
    actions::permits::Active => "repository.actions.permits.active",
    file_commands::GetState => "repository.file_commands.get_state",
    file_commands::Get => "repository.file_commands.get",
    deploy_tokens::GetAuditStatus => "repository.deploy_tokens.get_audit_status",
    deploy_tokens::PendingAudit => "repository.deploy_tokens.pending_audit",
    deploy_tokens::List => "repository.deploy_tokens.list",
    deploy_tokens::Verify => "repository.deploy_tokens.verify",
    webhooks::View => "repository.webhooks.view",
    webhooks::HasSubscribers => "repository.webhooks.has_subscribers",
    webhooks::HasWork => "repository.webhooks.has_work",
    webhooks::Current => "repository.webhooks.current",
    webhooks::QueueStats => "repository.webhooks.queue_stats",
    webhooks::sync::Next => "repository.webhooks.sync.next",
    commit_closures::Next => "repository.commit_closures.next",
    commit_closures::Cross => "repository.commit_closures.cross",
    descriptions::View => "repository.descriptions.view",
    descriptions::Pending => "repository.descriptions.pending",
    commit_closures::OpenStateVersion => "repository.commit_closures.open_state_version",
    integrations::pipelines::Due => "repository.integrations.pipelines.due",
    integrations::pipelines::Get => "repository.integrations.pipelines.get",
    integrations::Configuration => "repository.integrations.configuration",
    integrations::List => "repository.integrations.list",
    integrations::RunHistory => "repository.integrations.run_history",
    required_checks::Get => "repository.required_checks.get",
    GetPullSubmission => "repository.get_pull_submission",
    review_requests::GetReviewRequest => "repository.review_requests.get_review_request",
    review_requests::routing::ReadHistory => "repository.review_requests.routing.read_history",
    reviewers::ListReviewers => "repository.reviewers.list_reviewers",

    ListPulls => "repository.list_pulls",
    ListMergedPullsForRelease => "repository.list_merged_pulls_for_release",
    GetPullComment => "repository.get_pull_comment",
    ListPullComments => "repository.list_pull_comments",
    GetPullReview => "repository.get_pull_review",
    ListPullReviews => "repository.list_pull_reviews",
    GetPullReviewSubmission => "repository.get_pull_review_submission",
    CountUnresolvedConversations => "repository.count_unresolved_conversations",
    GetPullReviewThread => "repository.get_pull_review_thread",
    suggestions::PrepareSuggestions => "repository.suggestions.prepare_suggestions",
    suggestions::VerifySuggestionVersions => "repository.suggestions.verify_suggestion_versions",
    GetReviewNavigation => "repository.get_review_navigation",
    ListPullReviewThreads => "repository.list_pull_review_threads",
    GetPullReviewThreadSubmission => "repository.get_pull_review_thread_submission",
    GetPullReviewReply => "repository.get_pull_review_reply",
    ListPullReviewReplies => "repository.list_pull_review_replies",
    GetPullReviewReplySubmission => "repository.get_pull_review_reply_submission",
    GetPullMergeSubmission => "repository.get_pull_merge_submission",
    releases::asset_state::GetState => "repository.releases.asset_state.get_state",
    releases::asset_state::GetWorkspace => "repository.releases.asset_state.get_workspace",
    releases::protection::GetPolicy => "repository.releases.protection.get_policy",
    releases::protection::CheckTags => "repository.releases.protection.check_tags",
    GetRelease => "repository.get_release",
    GetReleaseByTag => "repository.get_release_by_tag",
    GetReleaseSubmission => "repository.get_release_submission",
    ListReleases => "repository.list_releases",
    projection::GetProjectionState => "repository.projection.get_projection_state",
}
