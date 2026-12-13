use super::membership_changes::{MembershipInitiator, ProvisioningInitiator};
use super::{
    CatalogDocument, CatalogError, CatalogRecord, CatalogStore, MAX_REPOSITORIES,
    MEMBERSHIP_AUDIT_RELATIVE_PREFIX, MembershipActor, MembershipAuditEvent, valid_actor,
    valid_digest,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) const MAX_AUDIT_BYTES: usize = 512 * 1024;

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
pub(crate) struct RepositoryEpoch(pub(crate) Uuid, pub(crate) u32);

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

    fn billing_transfer_epochs(&self) -> bool {
        matches!(
            (self.organizations.as_slice(), self.lifecycle.as_slice()),
            ([Scope { action: Action::TransferredOut, .. }, Scope { action: Action::TransferredIn, .. }],
             [RepositoryEpoch(before,before_epoch), RepositoryEpoch(after,after_epoch)])
                if before == after && Some(*before) == self.repository_id && before_epoch < after_epoch
        )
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
            && (self.lifecycle.is_empty()
                || self.billing_transfer_epochs()
                || (self.organizations.len() == 1
                    && matches!(
                        self.organizations[0].action,
                        Action::Deleted | Action::Restored
                    )
                    && self.lifecycle.len() <= MAX_REPOSITORIES
                    && self.lifecycle.iter().all(|entry| !entry.0.is_nil())
                    && self.lifecycle.windows(2).all(|pair| pair[0].0 < pair[1].0)
                    && self
                        .lifecycle
                        .iter()
                        .any(|entry| Some(entry.0) == self.repository_id)
                    && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= MAX_AUDIT_BYTES)))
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
#[serde(deny_unknown_fields)]
/// Catalog-coupled access effects attributed to one frozen provisioning frame.
pub(crate) struct ManagedAccessAudit {
    pub(super) position: Position,
    pub(super) previous: Option<String>,
    pub(super) organization: Uuid,
    pub(super) previous_organization: Option<Position>,
    pub(super) initiator: ProvisioningInitiator,
    pub(super) occurred_at: u64,
    pub(super) before: String,
    pub(super) after: String,
    pub(super) outside_grants: OutsideGrantChange,
    pub(super) retired_forks: Vec<Uuid>,
}

impl ManagedAccessAudit {
    fn valid(&self) -> bool {
        self.position.valid(u64::MAX)
            && !self.organization.is_nil()
            && self.initiator.valid()
            && self.occurred_at > 0
            && self.occurred_at <= 9_007_199_254_740
            && valid_digest(&self.before)
            && valid_digest(&self.after)
            && (self.before != self.after || !self.retired_forks.is_empty())
            && (1..=crate::cells::organization::MAX_DEPARTURE_MEMBERS)
                .contains(&self.outside_grants.collaborators)
            && self.outside_grants.repositories <= MAX_REPOSITORIES
            && self.outside_grants.grants >= self.outside_grants.repositories
            && self.retired_forks.len() <= MAX_REPOSITORIES
            && self.retired_forks.iter().all(|id| !id.is_nil())
            && self.retired_forks.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .previous_organization
                .is_none_or(|previous| previous.valid(self.position.revision.saturating_sub(1)))
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= MAX_AUDIT_BYTES)
    }

    fn validate_catalog(&self, document: &CatalogDocument) -> Result<bool, CatalogError> {
        let initiator = MembershipInitiator::Provisioning(self.initiator.clone());
        Ok(
            document.organization_membership_digest(self.organization)? == self.after
                && self.retired_forks.iter().all(|id| {
                    document
                        .deleted_repository(*id)
                        .is_some_and(|entry| entry.retired_by(self.organization, &initiator))
                }),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum AccessAudit {
    // Existing immutable repository audit objects retain their original wire shape.
    Repository(MembershipAuditEvent),
    OutsideRemoval(OutsideRemovalAudit),
    ManagedProjection(ManagedAccessAudit),
}

impl From<MembershipAuditEvent> for AccessAudit {
    fn from(value: MembershipAuditEvent) -> Self {
        Self::Repository(value)
    }
}

impl From<ManagedAccessAudit> for AccessAudit {
    fn from(value: ManagedAccessAudit) -> Self {
        Self::ManagedProjection(value)
    }
}

impl AccessAudit {
    pub(super) fn position(&self) -> Position {
        match self {
            Self::Repository(event) => event.position(),
            Self::OutsideRemoval(event) => event.position,
            Self::ManagedProjection(event) => event.position,
        }
    }

    pub(super) fn previous(&self) -> Option<&str> {
        match self {
            Self::Repository(event) => event.previous.as_deref(),
            Self::OutsideRemoval(event) => event.previous.as_deref(),
            Self::ManagedProjection(event) => event.previous.as_deref(),
        }
    }

    pub(super) fn organizations(&self) -> impl Iterator<Item = (Uuid, Option<Position>)> + '_ {
        let (scopes, outside) = match self {
            Self::Repository(event) => (event.organizations.as_slice(), None),
            Self::ManagedProjection(event) => (
                &[][..],
                Some((event.organization, event.previous_organization)),
            ),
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
            Self::ManagedProjection(event) => event.valid(),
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
            Self::Repository(event) => {
                let transfer_matches = !event.billing_transfer_epochs()
                    || event
                        .repository_id
                        .and_then(|id| document.repository_by_id(id))
                        .is_some_and(|record| {
                            record.billing_transfer.is_some_and(|transfer| {
                                transfer.event == event.id
                                    && Some(transfer.epoch)
                                        == event.lifecycle.last().map(|epoch| epoch.1)
                            })
                        });
                transfer_matches && event.digest(document)? == event.new_members_digest
            }
            Self::ManagedProjection(event) => event.validate_catalog(document)?,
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
    pub(super) fn queue_membership_audit(&mut self, event: impl Into<AccessAudit>) {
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
            AccessAudit::ManagedProjection(event) => {
                event.previous_organization = self
                    .organization_audit_heads
                    .get(&event.organization)
                    .copied();
            }
            AccessAudit::OutsideRemoval(event) => {
                event.previous_organization = self
                    .organization_audit_heads
                    .get(&event.organization)
                    .copied();
            }
        }
        self.pending_membership_audit = Some(event);
    }

    pub(super) fn valid_pending_scopes(&self, event: &AccessAudit) -> bool {
        event.organizations().all(|(organization, previous)| {
            previous == self.organization_audit_heads.get(&organization).copied()
        })
    }

    pub(crate) fn organization_audit_start(&self, organization: Uuid) -> Option<Position> {
        self.pending_membership_audit
            .as_ref()
            .filter(|event| {
                event
                    .organizations()
                    .any(|(owner, _)| owner == organization)
            })
            .map(AccessAudit::position)
            .or_else(|| self.organization_audit_heads.get(&organization).copied())
    }
}

pub(crate) struct Entry {
    pub(crate) position: Position,
    pub(crate) previous: Option<Position>,
    pub(crate) action: Action,
    pub(crate) repository: Option<(Uuid, String)>,
    pub(crate) outside_grants: Option<OutsideGrantChange>,
    pub(crate) initiator: MembershipInitiator,
    pub(crate) retired_forks: usize,
    pub(crate) occurred_at_ms: u64,
    pub(crate) lifecycle: Vec<RepositoryEpoch>,
}

impl CatalogStore {
    pub(super) async fn audit_record(
        &self,
        snapshot: &CatalogDocument,
        position: Position,
    ) -> Result<AccessAudit, CatalogError> {
        if !position.valid(snapshot.version) {
            return Err(CatalogError::Invalid(
                "organization audit position is invalid",
            ));
        }
        let event = if let Some(pending) = snapshot
            .pending_membership_audit
            .as_ref()
            .filter(|event| event.position() == position)
        {
            pending.clone()
        } else {
            match &self.backend {
                super::CatalogBackend::Cellar(client) => {
                    super::cellar::load_audit(client, position).await?
                }
                #[cfg(test)]
                super::CatalogBackend::Fixture => {
                    let (body, _) = self
                        .root
                        .store
                        .get_with_etag_bounded(
                            &self.root.path(&position.path()),
                            MAX_AUDIT_BYTES as u64,
                        )
                        .await?;
                    serde_json::from_slice::<AccessAudit>(&body)?
                }
            }
        };
        if event.position() != position || !event.valid() {
            return Err(CatalogError::Invalid(
                "organization audit record is invalid",
            ));
        }
        Ok(event)
    }

    pub(crate) async fn organization_audit_entry(
        &self,
        snapshot: &CatalogDocument,
        organization: Uuid,
        position: Position,
    ) -> Result<Entry, CatalogError> {
        match self.audit_record(snapshot, position).await? {
            AccessAudit::Repository(event) => {
                let billing_transfer = event.billing_transfer_epochs();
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
                    initiator: MembershipInitiator::Human(event.actor),
                    retired_forks: 0,
                    occurred_at_ms: event.occurred_at * 1000,
                    lifecycle: if billing_transfer {
                        let side = usize::from(scope.action == Action::TransferredIn);
                        event.lifecycle.into_iter().skip(side).take(1).collect()
                    } else {
                        event.lifecycle
                    },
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
                initiator: MembershipInitiator::Human(event.actor),
                retired_forks: 0,
                occurred_at_ms: event.occurred_at * 1000,
                lifecycle: Vec::new(),
            }),
            AccessAudit::ManagedProjection(event) if event.organization == organization => {
                Ok(Entry {
                    position,
                    previous: event.previous_organization,
                    action: Action::MemberGrantsRevoked,
                    repository: None,
                    outside_grants: Some(event.outside_grants),
                    initiator: MembershipInitiator::Provisioning(event.initiator),
                    retired_forks: event.retired_forks.len(),
                    occurred_at_ms: event.occurred_at * 1000,
                    lifecycle: Vec::new(),
                })
            }
            _ => Err(CatalogError::Invalid("organization audit scope is invalid")),
        }
    }
}
