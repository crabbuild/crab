use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    catalog::{audit, membership_changes::MembershipInitiator},
    cells::{
        directory::{ActorSummary, IdentityKey},
        organization,
    },
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(in crate::api) enum AuditAction {
    OrganizationCreated,
    TenantBound,
    AutomationChanged,
    OrganizationEdited,
    OrganizationMembership,
    OrganizationInvitation,
    RulesetsChanged,
    RepositoryPropertiesChanged,
    IssueTypesChanged,
    ProjectChanged,
    TeamCreated,
    TeamEdited,
    TeamGroupSync,
    TeamDeleted,
    TeamMembership,
    TeamCreationPolicy,
    RepositoryPolicyChanged,
    ProjectPolicyChanged,
    RepositoryRegistered,
    RepositoryAccessChanged,
    RepositoryTransferredIn,
    RepositoryTransferredOut,
    RepositoryDeleted,
    RepositoryRestored,
    RepositoryVisibilityChanged,
    OutsideCollaboratorsRemoved,
    CollaboratorGrantsRetained,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(in crate::api) struct AuditRepository {
    pub(super) id: Uuid,
    pub(super) name: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(in crate::api) struct AuditEvent {
    pub(super) id: String,
    pub(super) occurred_at_ms: u64,
    pub(super) action: AuditAction,
    pub(super) actor: Option<Uuid>,
    pub(super) actor_profile: Option<ActorSummary>,
    pub(super) operator: bool,
    pub(super) account: Option<Uuid>,
    pub(super) team: Option<Uuid>,
    pub(super) project: Option<Uuid>,
    pub(super) repository: Option<AuditRepository>,
    pub(super) detail: Option<String>,
}

pub(super) struct RawEvent {
    pub(super) event: AuditEvent,
    pub(super) identity: Option<IdentityKey>,
}

impl From<organization::Event> for RawEvent {
    fn from(value: organization::Event) -> Self {
        let mut event = AuditEvent {
            id: format!("organization:{}", value.revision),
            occurred_at_ms: value.created_at_ms,
            action: AuditAction::OrganizationCreated,
            actor: value.actor,
            actor_profile: None,
            operator: value.actor.is_none(),
            account: None,
            team: None,
            project: None,
            repository: None,
            detail: None,
        };
        use organization::Action;
        event.action = match value.action {
            Action::Created => AuditAction::OrganizationCreated,
            Action::TenantBound { tenant } => {
                event.detail = Some(format!("Tenant {tenant}"));
                AuditAction::TenantBound
            }
            Action::RepositoryPolicyChanged => AuditAction::RepositoryPolicyChanged,
            Action::ProjectPolicyChanged {
                before,
                after,
                affected_projects,
            } => {
                event.detail = Some(format!(
                    "{before:?} → {after:?} · {affected_projects} Projects"
                ));
                AuditAction::ProjectPolicyChanged
            }
            Action::Automation { identity, action } => {
                use organization::automation::Audit;
                let label = match action {
                    Audit::Created => "Created",
                    Audit::Edited => "Access edited",
                    Audit::Enabled => "Enabled",
                    Audit::Disabled => "Disabled",
                    Audit::Deleted => "Deleted",
                    Audit::TokenIssued => "Token issued",
                    Audit::TokenRevoked => "Token revoked",
                };
                event.detail = Some(format!("{label} · {identity}"));
                AuditAction::AutomationChanged
            }
            Action::Edited {
                name,
                description,
                handle,
                profile,
            } => {
                let mut parts = Vec::new();
                if handle {
                    parts.push("handle");
                }
                if name {
                    parts.push("name");
                }
                if description {
                    parts.push("description");
                }
                if profile {
                    parts.push("profile");
                }
                event.detail = Some(if parts.is_empty() {
                    "Organization updated".into()
                } else {
                    format!("Updated {}", parts.join(", "))
                });
                AuditAction::OrganizationEdited
            }
            Action::Membership {
                member,
                role,
                cancelled_invitations,
                ..
            } => {
                event.account = Some(member);
                event.detail = Some(membership_detail(
                    role.map_or("Removed", member_role),
                    cancelled_invitations,
                ));
                AuditAction::OrganizationMembership
            }
            Action::MemberConverted {
                member,
                cancelled_invitations,
                ..
            } => {
                event.account = Some(member);
                event.detail = Some(membership_detail(
                    "Converted to outside collaborator",
                    cancelled_invitations,
                ));
                AuditAction::OrganizationMembership
            }
            Action::Invitation {
                recipient,
                role,
                state,
                reinstates,
                ..
            } => {
                use organization::InvitationState;
                // Automatic expiry is a native system decision, not an offline
                // operator. Human invitation actions keep their recorded UUID.
                event.operator = false;
                event.account = Some(recipient);
                let state = match state {
                    InvitationState::Pending => "Pending",
                    InvitationState::Accepted => "Accepted",
                    InvitationState::Declined => "Declined",
                    InvitationState::Cancelled => "Cancelled",
                    InvitationState::Expired => "Expired",
                };
                let kind = if reinstates { " · Reinstatement" } else { "" };
                event.detail = Some(format!("{state} · {}{kind}", member_role(role)));
                AuditAction::OrganizationInvitation
            }
            Action::RulesetsChanged { version } => {
                event.detail = Some(format!("Revision {version}"));
                AuditAction::RulesetsChanged
            }
            Action::RepositoryPropertiesChanged {
                repository,
                version,
            } => {
                event.detail = Some(match repository {
                    Some(id) => format!("Repository {id} · Revision {version}"),
                    None => format!("Definitions · Revision {version}"),
                });
                AuditAction::RepositoryPropertiesChanged
            }
            Action::IssueTypesChanged { version } => {
                event.detail = Some(format!("Revision {version}"));
                AuditAction::IssueTypesChanged
            }
            Action::ProjectChanged { project } => {
                event.project = Some(project);
                AuditAction::ProjectChanged
            }
            Action::TeamCreated { team } => {
                event.team = Some(team);
                AuditAction::TeamCreated
            }
            Action::TeamEdited { team } => {
                event.team = Some(team);
                AuditAction::TeamEdited
            }
            Action::TeamGroupConsent {
                request_id,
                team,
                group,
                generation,
                enrollment,
                linked,
            } => {
                event.team = Some(team);
                event.detail = Some(format!(
                    "{} group {group} / {generation}, consent {enrollment:?}, request {request_id}",
                    if linked { "Linked" } else { "Unlinked" }
                ));
                AuditAction::TeamGroupSync
            }
            Action::ManagedProjection {
                team,
                group,
                generation,
                revision,
                joined,
                departed,
                updated,
                removed,
                complete,
                sources_changed,
            } => {
                event.operator = false;
                event.team = Some(team);
                event.detail = Some(format!(
                    "Provisioning {group} / {generation} revision {revision}: {joined} enrolled, {departed} retired, {updated} roster updates, {removed} roster removals, {sources_changed} source changes; complete={complete}"
                ));
                AuditAction::TeamGroupSync
            }
            Action::TeamGroupSync {
                team,
                group,
                group_revision,
                change,
                updated,
                removed,
            } => {
                use organization::teams::sync::AuditChange;
                let label = match change {
                    AuditChange::Linked => "Linked",
                    AuditChange::Synchronized => "Synchronized",
                    AuditChange::Unlinked => "Unlinked",
                };
                event.team = Some(team);
                event.detail = Some(format!(
                    "{label} · Group {group} · Revision {group_revision} · {updated} added or updated · {removed} removed"
                ));
                AuditAction::TeamGroupSync
            }
            Action::TeamDeleted { team } => {
                event.team = Some(team);
                AuditAction::TeamDeleted
            }
            Action::TeamMembership { team, member, role } => {
                use organization::teams::Role;
                event.team = Some(team);
                event.account = Some(member);
                event.detail = Some(
                    match role {
                        Some(Role::Member) => "Member",
                        Some(Role::Maintainer) => "Maintainer",
                        None => "Removed",
                    }
                    .into(),
                );
                AuditAction::TeamMembership
            }
            Action::TeamCreationPolicy { member_creation } => {
                event.detail = Some(
                    if member_creation {
                        "Members can create teams"
                    } else {
                        "Owners can create teams"
                    }
                    .into(),
                );
                AuditAction::TeamCreationPolicy
            }
        };
        Self {
            event,
            identity: None,
        }
    }
}

fn membership_detail(action: &str, cancelled: u64) -> String {
    match cancelled {
        0 => action.to_owned(),
        1 => format!("{action} · 1 invitation cancelled"),
        _ => format!("{action} · {cancelled} invitations cancelled"),
    }
}
fn member_role(role: organization::Role) -> &'static str {
    match role {
        organization::Role::Member => "Member",
        organization::Role::Owner => "Owner",
    }
}

impl From<audit::Entry> for RawEvent {
    fn from(entry: audit::Entry) -> Self {
        let action = match entry.action {
            audit::Action::Registered => AuditAction::RepositoryRegistered,
            audit::Action::AccessChanged => AuditAction::RepositoryAccessChanged,
            audit::Action::TransferredIn => AuditAction::RepositoryTransferredIn,
            audit::Action::TransferredOut => AuditAction::RepositoryTransferredOut,
            audit::Action::Deleted => AuditAction::RepositoryDeleted,
            audit::Action::Restored => AuditAction::RepositoryRestored,
            audit::Action::VisibilityChanged => AuditAction::RepositoryVisibilityChanged,
            audit::Action::OutsideCollaboratorsRemoved => AuditAction::OutsideCollaboratorsRemoved,
            audit::Action::CollaboratorGrantsRetained => AuditAction::CollaboratorGrantsRetained,
            audit::Action::MemberGrantsRevoked | audit::Action::MemberGrantsRestored => {
                AuditAction::OrganizationMembership
            }
        };
        let mut detail = entry.outside_grants.map(
            |audit::OutsideGrantChange {
                 collaborators,
                 grants,
                 repositories,
             }| {
                let description = match entry.action {
                    audit::Action::MemberGrantsRevoked => Some("Direct grants revoked"),
                    audit::Action::MemberGrantsRestored => Some("Direct grants restored"),
                    _ => None,
                };
                if let Some(description) = description {
                    return format!(
                        "{description} · {grants} grants · {repositories} repositories"
                    );
                }
                let people = if collaborators == 1 {
                    "collaborator"
                } else {
                    "collaborators"
                };
                let grant = if grants == 1 { "grant" } else { "grants" };
                let repo = if repositories == 1 {
                    "repository"
                } else {
                    "repositories"
                };
                format!(
                    "{collaborators} {people} · {grants} direct {grant} · {repositories} {repo}"
                )
            },
        );
        let (identity, operator) = match entry.initiator {
            MembershipInitiator::Human(actor) => {
                let operator = actor.issuer == "urn:crab:local";
                (
                    (!operator).then_some(IdentityKey {
                        issuer: actor.issuer,
                        subject: actor.subject,
                    }),
                    operator,
                )
            }
            MembershipInitiator::Provisioning(source) => {
                // Provisioning is a durable source fact, not a Directory account
                // or offline operator. Never resolve its issuer as a human actor.
                let source = format!(
                    "Provisioning group {} / {} revision {} · {} personal forks retired",
                    source.group,
                    source.generation,
                    source.projection_revision,
                    entry.retired_forks
                );
                detail = Some(match detail {
                    Some(impact) => format!("{source} · {impact}"),
                    None => source,
                });
                (None, false)
            }
        };
        Self {
            identity,
            event: AuditEvent {
                id: format!("repository:{}", entry.position.id),
                occurred_at_ms: entry.occurred_at_ms,
                action,
                actor: None,
                actor_profile: None,
                operator,
                account: None,
                team: None,
                project: None,
                repository: entry
                    .repository
                    .map(|(id, name)| AuditRepository { id, name }),
                detail,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{MembershipActor, membership_changes::ProvisioningInitiator};

    #[test]
    fn system_invitation_expiry_is_not_an_offline_operator() {
        let recipient = Uuid::now_v7();
        for actor in [None, Some(Uuid::now_v7())] {
            let raw = RawEvent::from(organization::Event {
                revision: 8,
                actor,
                created_at_ms: 42,
                action: organization::Action::Invitation {
                    recipient,
                    role: organization::Role::Member,
                    version: 2,
                    state: organization::InvitationState::Expired,
                    reinstates: false,
                },
            });
            assert_eq!(raw.event.actor, actor);
            assert!(!raw.event.operator && raw.identity.is_none());
            assert_eq!(raw.event.action, AuditAction::OrganizationInvitation);
            assert_eq!(raw.event.account, Some(recipient));
        }
    }

    #[test]
    fn provisioning_fork_only_audit_has_source_facts_without_human_or_operator_identity() {
        let source = ProvisioningInitiator {
            issuer: "https://private-issuer.fixture.invalid".into(),
            group: Uuid::now_v7(),
            generation: Uuid::now_v7(),
            projection_revision: 7,
        };
        let raw = RawEvent::from(audit::Entry {
            position: audit::Position {
                revision: 12,
                id: Uuid::now_v7(),
            },
            previous: None,
            action: audit::Action::MemberGrantsRevoked,
            repository: None,
            outside_grants: Some(audit::OutsideGrantChange {
                collaborators: 1,
                repositories: 0,
                grants: 0,
            }),
            initiator: MembershipInitiator::Provisioning(source.clone()),
            retired_forks: 1,
            occurred_at_ms: 1,
            lifecycle: Vec::new(),
        });
        let expected = format!(
            "Provisioning group {} / {} revision 7 · 1 personal forks retired · Direct grants revoked · 0 grants · 0 repositories",
            source.group, source.generation
        );
        assert!(raw.identity.is_none() && raw.event.actor.is_none() && !raw.event.operator);
        assert_eq!(raw.event.action, AuditAction::OrganizationMembership);
        assert_eq!(raw.event.detail.as_deref(), Some(expected.as_str()));
        assert!(
            !serde_json::to_string(&raw.event)
                .unwrap()
                .contains(&source.issuer)
        );
    }

    #[test]
    fn human_catalog_audit_keeps_existing_account_and_offline_operator_attribution() {
        for issuer in ["https://issuer.fixture.invalid", "urn:crab:local"] {
            let raw = RawEvent::from(audit::Entry {
                position: audit::Position {
                    revision: 1,
                    id: Uuid::now_v7(),
                },
                previous: None,
                action: audit::Action::AccessChanged,
                repository: None,
                outside_grants: None,
                initiator: MembershipInitiator::Human(MembershipActor {
                    issuer: issuer.into(),
                    subject: "owner".into(),
                }),
                retired_forks: 0,
                occurred_at_ms: 1,
                lifecycle: Vec::new(),
            });
            assert_eq!(raw.event.operator, issuer == "urn:crab:local");
            assert_eq!(
                raw.identity,
                (issuer != "urn:crab:local").then(|| IdentityKey {
                    issuer: issuer.into(),
                    subject: "owner".into()
                })
            );
        }
    }
}
