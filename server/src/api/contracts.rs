use std::path::PathBuf;

use ts_rs::{Config, TS};

use super::{members, organizations, profiles};
use crate::{
    auth::{SessionIdentity, SessionMode, SessionResponse},
    catalog::{AccessUpdate, OrganizationAccess, TeamGrant},
    cells::{directory, organization},
    config::{BranchProtection, RepositoryAccess, RepositoryGroup, RepositoryMember},
};

fn typescript() -> String {
    // HTTP uses Serde JSON numbers; native versions already enforce the safe
    // integer bound. Export only types present in public HTTP payloads.
    let config = Config::default().with_large_int("number");
    let declarations = [
        crate::cells::agents::Usage::decl(&config),
        crate::cells::agents::Failure::decl(&config),
        super::agents::views::AgentLimits::decl(&config),
        super::agents::views::AgentProfileView::decl(&config),
        super::agents::views::AgentProfileSelection::decl(&config),
        super::agents::views::AgentCapabilities::decl(&config),
        super::agents::views::AgentIssue::decl(&config),
        super::agents::views::AgentSource::decl(&config),
        super::agents::views::AgentSessionView::decl(&config),
        super::agents::views::AgentCitation::decl(&config),
        super::agents::views::AgentEvent::decl(&config),
        super::agents::workspace::Proposal::decl(&config),
        super::agents::workspace::AgentText::decl(&config),
        super::agents::review::AgentFile::decl(&config),
        super::agents::review::AgentChanges::decl(&config),
        crate::cells::agents::PreviewFrame::decl(&config),
        crate::auth::account_credentials::CredentialRequestState::decl(&config),
        crate::auth::account_credentials::AccountCredentialRequestStatus::decl(&config),
        crate::auth::personal_tokens::Scope::decl(&config),
        crate::auth::personal_tokens::PersonalTokenCreateRequest::decl(&config),
        crate::auth::personal_tokens::PersonalTokenSummary::decl(&config),
        crate::auth::personal_tokens::CreatedPersonalToken::decl(&config),
        crate::auth::personal_tokens::PersonalTokenCreation::decl(&config),
        crate::auth::personal_tokens::PersonalTokenInventory::decl(&config),
        crate::auth::s3_keys::Scope::decl(&config),
        crate::auth::s3_keys::S3KeyCreateRequest::decl(&config),
        crate::auth::s3_keys::S3KeySummary::decl(&config),
        crate::auth::s3_keys::CreatedS3Key::decl(&config),
        crate::auth::s3_keys::S3KeyCreation::decl(&config),
        crate::auth::s3_keys::S3KeyInventory::decl(&config),
        SessionIdentity::decl(&config),
        SessionMode::decl(&config),
        SessionResponse::decl(&config),
        crate::cells::repository::iceberg_controls::IcebergRule::decl(&config),
        crate::cells::repository::iceberg_controls::IcebergPolicy::decl(&config),
        crate::cells::repository::iceberg_controls::IcebergCheck::decl(&config),
        crate::cells::repository::iceberg_controls::IcebergPolicyEvent::decl(&config),
        crate::cells::repository::iceberg_controls::IcebergControls::decl(&config),
        crate::iceberg::maintenance::compact::IcebergOptimization::decl(&config),
        crate::cells::repository::iceberg_compute::IcebergCompute::decl(&config),
        crate::cells::repository::iceberg_history::State::decl(&config),
        crate::cells::repository::iceberg_history::IcebergRun::decl(&config),
        crate::iceberg::query::Source::decl(&config),
        crate::iceberg::query::Request::decl(&config),
        crate::iceberg::query::Metrics::decl(&config),
        crate::iceberg::query::IcebergQueryInput::decl(&config),
        crate::iceberg::browser::IcebergConnection::decl(&config),
        crate::iceberg::browser::IcebergSnapshot::decl(&config),
        crate::iceberg::browser::IcebergTableView::decl(&config),
        crate::iceberg::browser::IcebergBrowserView::decl(&config),
        crate::cells::repository::iceberg_maintenance::IcebergRetention::decl(&config),
        crate::cells::repository::iceberg_maintenance::IcebergRewrite::decl(&config),
        crate::cells::repository::iceberg_maintenance::IcebergMaintenanceResult::decl(&config),
        crate::cells::repository::iceberg_maintenance::IcebergMaintenanceView::decl(&config),
        crate::cells::repository::iceberg_maintenance::IcebergOperations::decl(&config),
        super::datasets::jobs::DatasetJobOperation::decl(&config),
        crate::cells::repository::dataset_jobs::SearchSpec::decl(&config),
        super::datasets::jobs::DatasetJobRequest::decl(&config),
        crate::cells::repository::dataset_jobs::DatasetJobState::decl(&config),
        crate::cells::repository::dataset_jobs::DatasetJobProgress::decl(&config),
        crate::cells::repository::dataset_jobs::DatasetJob::decl(&config),
        crate::cells::repository::pull_auto_merge::list::EntryState::decl(&config),
        crate::cells::repository::pull_auto_merge::list::Entry::decl(&config),
        crate::cells::repository::pull_auto_merge::list::Page::decl(&config),
        BranchProtection::decl(&config),
        super::representation::FilePreviewState::decl(&config),
        super::representation::FilePreview::decl(&config),
        RepositoryAccess::decl(&config),
        RepositoryMember::decl(&config),
        RepositoryGroup::decl(&config),
        AccessUpdate::decl(&config),
        members::MembershipState::decl(&config),
        TeamGrant::decl(&config),
        OrganizationAccess::decl(&config),
        members::team_access::TeamAccessState::decl(&config),
        members::team_access::TeamAccessUpdate::decl(&config),
        members::roster::Candidate::decl(&config),
        directory::avatar::AvatarVariant::decl(&config),
        directory::avatar::AvatarConfig::decl(&config),
        directory::ActorProfile::decl(&config),
        directory::ActorSummary::decl(&config),
        profiles::OwnProfile::decl(&config),
        profiles::AvatarResponse::decl(&config),
        directory::review_availability::ReviewAvailability::decl(&config),
        directory::review_availability::ReviewAvailabilityChoice::decl(&config),
        organization::Role::decl(&config),
        organization::Organization::decl(&config),
        organization::InvitationState::decl(&config),
        organization::Invitation::decl(&config),
        organization::Reinstatement::decl(&config),
        organization::InvitationView::decl(&config),
        organizations::OrganizationView::decl(&config),
        organizations::OrganizationPage::<String>::decl(&config),
        organizations::OrganizationMembership::decl(&config),
        organizations::OrganizationMembers::decl(&config),
        organizations::collaborators::OutsideCollaborator::decl(&config),
        organizations::collaborators::OutsideCollaboratorRepository::decl(&config),
        organization::issue_types::Color::decl(&config),
        organization::issue_types::Definition::decl(&config),
        organization::issue_types::Schema::decl(&config),
        organization::projects::AccessRole::decl(&config),
        organization::projects::WorkspaceAccess::decl(&config),
        organization::projects::DefaultAccessPreview::decl(&config),
        organizations::audit::AuditAction::decl(&config),
        organizations::audit::AuditRepository::decl(&config),
        organizations::audit::AuditEvent::decl(&config),
        organizations::audit::AuditPage::decl(&config),
        organization::automation::Access::decl(&config),
        organization::automation::TokenSummary::decl(&config),
        organizations::automation::AutomationGrant::decl(&config),
        organizations::automation::AutomationIdentity::decl(&config),
        organizations::automation::AutomationSnapshot::decl(&config),
        organizations::repository_access::MemberAccessAccount::decl(&config),
        organizations::repository_access::MemberAccessTeam::decl(&config),
        organizations::repository_access::AccessRepository::decl(&config),
        organizations::repository_access::MemberRepositoryAccess::decl(&config),
        crate::catalog::outside_removal::Impact::decl(&config),
        organizations::collaborators::RemovalPlan::decl(&config),
        organizations::collaborators::RemovalPreview::decl(&config),
        organizations::invitations::InvitationOffer::decl(&config),
        organization::teams::Visibility::decl(&config),
        organization::teams::Role::decl(&config),
        organization::teams::Team::decl(&config),
        organization::teams::View::decl(&config),
        organization::teams::Summary::decl(&config),
        organization::teams::Membership::decl(&config),
        organization::teams::Policy::decl(&config),
        organization::teams::review_routing::Algorithm::decl(&config),
        organization::teams::review_routing::Options::decl(&config),
        organization::teams::review_routing::Settings::decl(&config),
        organization::teams::hierarchy_requests::Side::decl(&config),
        organization::teams::hierarchy_requests::Decision::decl(&config),
        organization::teams::hierarchy_requests::Item::decl(&config),
        organization::teams::hierarchy_requests::Page::decl(&config),
        super::notifications::team_requests::Item::decl(&config),
        super::notifications::team_requests::Page::decl(&config),
        organization::teams::Command::decl(&config),
        organizations::teams::ChangeRequest::decl(&config),
        organizations::teams::Acknowledgement::decl(&config),
        organizations::teams::TeamListing::decl(&config),
        organizations::teams::TeamMember::decl(&config),
        organizations::teams::TeamRoster::decl(&config),
        organization::membership::Enrollment::decl(&config),
        organization::membership::OwnerChange::decl(&config),
        organization::membership::Source::decl(&config),
        organizations::membership_changes::Sources::decl(&config),
        organizations::teams::IdentityGroup::decl(&config),
        organizations::teams::IdentityGroupStatus::decl(&config),
        crate::auth::scim::groups::Failure::decl(&config),
        crate::auth::scim::groups::Diagnostic::decl(&config),
        crate::auth::scim::groups::ProvisioningTarget::decl(&config),
        crate::auth::scim::groups::ProvisioningDiagnostics::decl(&config),
        crate::auth::scim::groups::ProvisioningRetryOutcome::decl(&config),
        organizations::teams::LinkIdentityGroup::decl(&config),
        crate::auth::scim::groups::ConfigureOutcome::decl(&config),
        crate::billing::BillingStatus::decl(&config),
        crate::billing::BillingPlan::decl(&config),
        crate::billing::BillingCurrentUsage::decl(&config),
        crate::billing::BillingUsage::decl(&config),
        crate::billing::BillingInvoice::decl(&config),
        crate::billing::history::BillingCloseStatus::decl(&config),
        crate::billing::history::BillingPendingPeriod::decl(&config),
        crate::billing::BillingOverview::decl(&config),
        crate::billing::history::BillingRepositoryUsage::decl(&config),
        crate::billing::history::BillingRepositoryUsagePage::decl(&config),
        crate::billing::history::BillingInvoicePage::decl(&config),
    ];
    let mut source = String::from(
        "// Generated from server HTTP types; do not edit by hand.\n\
         // Run npm run contracts:generate to update.\n",
    );
    for declaration in declarations {
        // Keep generator output stable; formatting must not create a second
        // representation of the authoritative Rust declaration.
        source.push_str("\n// prettier-ignore\nexport ");
        source.push_str(&declaration);
        source.push('\n');
    }
    source
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../packages/ui/src/lib/contracts.ts")
}

#[test]
fn browser_contracts_match_server() {
    let actual = std::fs::read_to_string(path()).unwrap();
    // Git checkouts may use CRLF; the declaration contract is platform neutral.
    assert_eq!(
        actual.replace("\r\n", "\n"),
        typescript(),
        "run npm run contracts:generate in packages/ui"
    );
}

#[test]
#[ignore = "explicitly regenerates the checked-in browser contract"]
fn export_browser_contracts() {
    std::fs::write(path(), typescript()).unwrap();
}
