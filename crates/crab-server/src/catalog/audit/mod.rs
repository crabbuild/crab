use super::{
    AccountActor, AccountAuthority, CatalogDocument, CatalogError, CatalogRecord, CatalogStore,
    MAX_REPOSITORIES, MEMBERSHIP_AUDIT_RELATIVE_PREFIX, MembershipActor, MembershipAuditEvent,
    valid_actor, valid_digest,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod authority;
pub(crate) mod preparation;

// Raw retained outboxes must be drained by their original build before catalog
// preparation. Normal reads accept only the authority captured with the grant CAS.

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapturedAudit {
    pub(crate) event: AccessAudit,
    pub(crate) authority: AccountAuthority,
}

impl CapturedAudit {
    pub(super) fn valid(&self) -> bool {
        self.event.valid()
            && AccountActor {
                authority: self.authority,
                identity: self.event.actor().clone(),
            }
            .valid()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Position {
    pub(crate) revision: u64,
    pub(crate) id: Uuid,
}

impl Position {
    pub(crate) fn valid(self, upper: u64) -> bool {
        self.revision > 0 && self.revision <= upper && !self.id.is_nil()
    }

    pub(super) fn path(self) -> String {
        format!(
            "{MEMBERSHIP_AUDIT_RELATIVE_PREFIX}/{}-{}.json",
            self.revision, self.id
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Registered,
    AccessChanged,
    TransferredIn,
    TransferredOut,
    Deleted,
    Restored,
    VisibilityChanged,
    OutsideCollaboratorsRemoved,
    CollaboratorGrantsRetained,
    MemberGrantsRevoked,
    MemberGrantsRestored,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct OutsideGrantChange {
    pub(crate) collaborators: usize,
    pub(crate) repositories: usize,
    pub(crate) grants: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub(super) organization: Uuid,
    action: Action,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    previous: Option<Position>,
}

impl Scope {
    pub(super) fn for_record(record: &CatalogRecord, action: Action) -> Option<Self> {
        Some(Self {
            organization: record.organization_id()?,
            action,
            name: Some(record.name.clone()),
            previous: None,
        })
    }

    pub(super) fn membership_change(organization: Uuid, action: Action) -> Self {
        Self {
            organization,
            action,
            name: None,
            previous: None,
        }
    }
}

impl MembershipAuditEvent {
    pub(super) fn position(&self) -> Position {
        Position {
            revision: self.repository_version,
            id: self.id,
        }
    }

    pub(super) fn valid(&self) -> bool {
        let target_valid = match (self.repository_id, self.outside_grants) {
            (Some(repository), None) => {
                !repository.is_nil()
                    && self.organizations.iter().all(|scope| {
                        !matches!(
                            scope.action,
                            Action::OutsideCollaboratorsRemoved
                                | Action::CollaboratorGrantsRetained
                                | Action::MemberGrantsRevoked
                                | Action::MemberGrantsRestored
                        ) && scope
                            .name
                            .as_deref()
                            .is_some_and(crate::config::valid_repository_component)
                    })
            }
            (None, Some(change)) => match self.organizations.as_slice() {
                [
                    Scope {
                        action: Action::OutsideCollaboratorsRemoved,
                        name: None,
                        ..
                    },
                ] => {
                    (1..=50).contains(&change.collaborators)
                        && change.repositories > 0
                        && change.grants >= change.collaborators.max(change.repositories)
                }
                [
                    Scope {
                        action: Action::CollaboratorGrantsRetained | Action::MemberGrantsRevoked,
                        name: None,
                        ..
                    },
                ] => {
                    (1..=crate::cells::organization::MAX_DEPARTURE_MEMBERS)
                        .contains(&change.collaborators)
                        && change.grants >= change.repositories
                }
                [
                    Scope {
                        action: Action::MemberGrantsRestored,
                        name: None,
                        ..
                    },
                ] => {
                    change.collaborators == 1
                        && change.repositories > 0
                        && change.grants == change.repositories
                }
                _ => false,
            },
            _ => false,
        };
        self.position().valid(u64::MAX)
            && target_valid
            && self.occurred_at > 0
            && self.occurred_at <= 9_007_199_254_740
            && valid_actor(&self.actor)
            && valid_digest(&self.previous_members_digest)
            && valid_digest(&self.new_members_digest)
            && self.organizations.len() <= 2
            && self.organizations.iter().enumerate().all(|(index, scope)| {
                !scope.organization.is_nil()
                    && self.organizations[..index]
                        .iter()
                        .all(|other| other.organization != scope.organization)
                    && scope
                        .previous
                        .is_none_or(|position| position.valid(self.repository_version - 1))
            })
    }

    pub(super) fn digest(&self, document: &CatalogDocument) -> Result<String, CatalogError> {
        if let Some(id) = self.repository_id {
            return document
                .repositories
                .iter()
                .find(|record| record.id == id)
                .or_else(|| {
                    document
                        .deleted_repository(id)
                        .map(|entry| &entry.repository)
                })
                .ok_or(CatalogError::Invalid("audit repository is missing"))?
                .membership_digest();
        }
        let [scope] = self.organizations.as_slice() else {
            return Err(CatalogError::Invalid("audit organization is missing"));
        };
        document.organization_membership_digest(scope.organization)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutsideRemovalAudit {
    pub(super) position: Position,
    pub(super) previous: Option<String>,
    pub(super) organization: Uuid,
    pub(super) previous_organization: Option<Position>,
    pub(super) actor: MembershipActor,
    pub(super) occurred_at: u64,
    pub(super) confirmation: String,
    pub(super) repositories: Vec<Uuid>,
    pub(super) before: String,
    pub(super) after: String,
    pub(super) collaborators: usize,
    pub(super) grants: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum AccessAudit {
    // Existing immutable repository audit objects retain their original wire shape.
    Repository(MembershipAuditEvent),
    OutsideRemoval(OutsideRemovalAudit),
}

impl From<MembershipAuditEvent> for AccessAudit {
    fn from(value: MembershipAuditEvent) -> Self {
        Self::Repository(value)
    }
}

impl AccessAudit {
    pub(super) fn actor(&self) -> &MembershipActor {
        match self {
            Self::Repository(event) => &event.actor,
            Self::OutsideRemoval(event) => &event.actor,
        }
    }

    pub(super) fn position(&self) -> Position {
        match self {
            Self::Repository(event) => event.position(),
            Self::OutsideRemoval(event) => event.position,
        }
    }

    pub(super) fn previous(&self) -> Option<&str> {
        match self {
            Self::Repository(event) => event.previous.as_deref(),
            Self::OutsideRemoval(event) => event.previous.as_deref(),
        }
    }

    pub(super) fn organizations(&self) -> impl Iterator<Item = (Uuid, Option<Position>)> + '_ {
        let (scopes, outside) = match self {
            Self::Repository(event) => (event.organizations.as_slice(), None),
            Self::OutsideRemoval(event) => (
                &[][..],
                Some((event.organization, event.previous_organization)),
            ),
        };
        scopes
            .iter()
            .map(|scope| (scope.organization, scope.previous))
            .chain(outside)
    }

    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Repository(event) => event.valid(),
            Self::OutsideRemoval(event) => {
                event.position.valid(u64::MAX)
                    && !event.organization.is_nil()
                    && event.occurred_at > 0
                    && event.occurred_at <= 9_007_199_254_740
                    && valid_actor(&event.actor)
                    && valid_digest(&event.confirmation)
                    && valid_digest(&event.before)
                    && valid_digest(&event.after)
                    && event.before != event.after
                    && (1..=super::outside_removal::MAX_COLLABORATORS)
                        .contains(&event.collaborators)
                    && (1..=MAX_REPOSITORIES).contains(&event.repositories.len())
                    && event.grants >= event.repositories.len().max(event.collaborators)
                    && event.repositories.iter().all(|id| !id.is_nil())
                    && event.repositories.windows(2).all(|pair| pair[0] < pair[1])
                    && event.previous_organization.is_none_or(|previous| {
                        previous.valid(event.position.revision.saturating_sub(1))
                    })
            }
        }
    }

    pub(super) fn validate_catalog(&self, document: &CatalogDocument) -> Result<(), CatalogError> {
        let matches = match self {
            Self::Repository(event) => event.digest(document)? == event.new_members_digest,
            Self::OutsideRemoval(event) => {
                super::outside_removal::audit_digest(
                    document,
                    event.organization,
                    &event.repositories,
                )? == event.after
            }
        };
        if !matches {
            return Err(CatalogError::Invalid(
                "membership audit digest does not match",
            ));
        }
        Ok(())
    }
}

impl CatalogDocument {
    pub(super) fn queue_membership_audit(
        &mut self,
        event: impl Into<AccessAudit>,
        authority: AccountAuthority,
    ) {
        // The catalog CAS commits the event with the grant change. Each scoped
        // link uses its own head so a transfer cannot disclose another org's history.
        let mut event = event.into();
        match &mut event {
            AccessAudit::Repository(event) => {
                for scope in &mut event.organizations {
                    scope.previous = self
                        .organization_audit_heads
                        .get(&scope.organization)
                        .copied();
                }
            }
            AccessAudit::OutsideRemoval(event) => {
                event.previous_organization = self
                    .organization_audit_heads
                    .get(&event.organization)
                    .copied();
            }
        }
        self.pending_membership_audit = Some(CapturedAudit { event, authority });
    }

    pub(super) fn valid_pending_scopes(&self, event: &AccessAudit) -> bool {
        event.organizations().all(|(organization, previous)| {
            previous == self.organization_audit_heads.get(&organization).copied()
        })
    }

    pub(crate) fn organization_audit_start(&self, organization: Uuid) -> Option<Position> {
        self.pending_membership_audit
            .as_ref()
            .filter(|captured| {
                captured
                    .event
                    .organizations()
                    .any(|(owner, _)| owner == organization)
            })
            .map(|captured| captured.event.position())
            .or_else(|| self.organization_audit_heads.get(&organization).copied())
    }
}

pub(crate) struct Entry {
    pub(crate) position: Position,
    pub(crate) previous: Option<Position>,
    pub(crate) action: Action,
    pub(crate) repository: Option<(Uuid, String)>,
    pub(crate) outside_grants: Option<OutsideGrantChange>,
    pub(crate) actor: AccountActor,
    pub(crate) occurred_at_ms: u64,
}

impl CatalogStore {
    pub(super) async fn audit_record(
        &self,
        snapshot: &CatalogDocument,
        position: Position,
    ) -> Result<CapturedAudit, CatalogError> {
        if !position.valid(snapshot.version) {
            return Err(CatalogError::Invalid(
                "organization audit position is invalid",
            ));
        }
        let captured = if let Some(pending) = snapshot
            .pending_membership_audit
            .as_ref()
            .filter(|captured| captured.event.position() == position)
        {
            pending.clone()
        } else {
            let (body, _) = self
                .root
                .store
                .get_with_etag_bounded(&self.root.path(&position.path()), 512 * 1024)
                .await?;
            let event = serde_json::from_slice::<AccessAudit>(&body)?;
            let authority = self.audit_authority(&event, &body).await?;
            CapturedAudit { event, authority }
        };
        if captured.event.position() != position || !captured.valid() {
            return Err(CatalogError::Invalid(
                "organization audit record is invalid",
            ));
        }
        Ok(captured)
    }

    pub(crate) async fn organization_audit_entry(
        &self,
        snapshot: &CatalogDocument,
        organization: Uuid,
        position: Position,
    ) -> Result<Entry, CatalogError> {
        let captured = self.audit_record(snapshot, position).await?;
        let authority = captured.authority;
        match captured.event {
            AccessAudit::Repository(event) => {
                let scope = event
                    .organizations
                    .into_iter()
                    .find(|scope| scope.organization == organization)
                    .ok_or(CatalogError::Invalid("organization audit scope is invalid"))?;
                Ok(Entry {
                    position,
                    previous: scope.previous,
                    action: scope.action,
                    repository: event.repository_id.zip(scope.name),
                    outside_grants: event.outside_grants,
                    actor: AccountActor {
                        authority,
                        identity: event.actor,
                    },
                    occurred_at_ms: event.occurred_at * 1000,
                })
            }
            AccessAudit::OutsideRemoval(event) if event.organization == organization => Ok(Entry {
                position,
                previous: event.previous_organization,
                action: Action::OutsideCollaboratorsRemoved,
                repository: None,
                outside_grants: Some(OutsideGrantChange {
                    collaborators: event.collaborators,
                    grants: event.grants,
                    repositories: event.repositories.len(),
                }),
                actor: AccountActor {
                    authority,
                    identity: event.actor,
                },
                occurred_at_ms: event.occurred_at * 1000,
            }),
            _ => Err(CatalogError::Invalid("organization audit scope is invalid")),
        }
    }
}

#[cfg(test)]
mod tests;
