use super::*;
use crate::cells::{directory::IdentityKey, organization::membership};

/// Verified provisioning source responsible for a catalog access transition.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProvisioningInitiator {
    pub issuer: String,
    pub group: Uuid,
    pub generation: Uuid,
    pub projection_revision: u64,
}

impl ProvisioningInitiator {
    pub(in crate::catalog) fn valid(&self) -> bool {
        !self.issuer.is_empty()
            && self.issuer.chars().count() <= 4096
            && !self.issuer.chars().any(char::is_control)
            && !self.group.is_nil()
            && !self.generation.is_nil()
            && (1..=MAX_VERSION).contains(&self.projection_revision)
    }
}

/// Human identity or verified provisioning source responsible for membership effects.
// The human wire stays unchanged; provisioning must never masquerade as a subject.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum MembershipInitiator {
    Human(MembershipActor),
    Provisioning(ProvisioningInitiator),
}

impl MembershipInitiator {
    pub(in crate::catalog) fn valid(&self) -> bool {
        match self {
            Self::Human(actor) => valid_actor(actor),
            Self::Provisioning(source) => source.valid(),
        }
    }
}

/// Frozen native decision and exact qualified identities needed by its departure effects.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedProjectionDecision {
    pub decision: membership::Decision,
    pub initiator: ProvisioningInitiator,
    pub identities: BTreeMap<Uuid, IdentityKey>,
}

impl ManagedProjectionDecision {
    pub(super) fn valid(&self, organization: Uuid) -> bool {
        let binding = &self.decision.input.binding;
        self.decision.organization == organization
            && self.decision.valid()
            && self.initiator.valid()
            && self.initiator.issuer == self.decision.input.origin.issuer()
            && self.initiator.group == binding.group
            && self.initiator.generation == binding.generation
            && self.initiator.projection_revision == binding.revision
            && self
                .identities
                .keys()
                .copied()
                .eq(self.decision.departing().map(|person| person.actor))
            && self
                .identities
                .values()
                .all(|identity| identity.validate().is_ok())
    }
}

impl CatalogStore {
    pub(crate) async fn membership_barrier(
        &self,
        organization: Uuid,
        revision: u64,
        cancel: &CancellationToken,
    ) -> Result<(), CatalogError> {
        let (mut document, etag) = self.load_for_mutation().await?;
        if document.version != revision
            || document
                .pending_membership_changes
                .contains_key(&organization)
        {
            return Err(CatalogError::Conflict);
        }
        document.version = document
            .version
            .checked_add(1)
            .ok_or(CatalogError::Conflict)?;
        document.validate(&self.root)?;
        if cancel.is_cancelled() || !self.write_document(&document, etag).await? {
            return Err(CatalogError::Conflict);
        }
        Ok(())
    }

    /// Prepare the exact native projection alongside any final-departure access edits.
    pub(crate) async fn prepare_managed_projection(
        &self,
        organization: Uuid,
        revision: u64,
        managed: ManagedProjectionDecision,
        cancel: &CancellationToken,
    ) -> Result<(), CatalogError> {
        if !managed.valid(organization) {
            return Err(CatalogError::Invalid(
                "Invalid managed membership projection",
            ));
        }
        let (mut document, etag) = self.load_for_mutation().await?;
        if document.version != revision
            || document
                .pending_membership_changes
                .contains_key(&organization)
        {
            return Err(CatalogError::Conflict);
        }
        let mut selected = Vec::with_capacity(managed.identities.len());
        for person in managed.decision.departing() {
            let identity = managed
                .identities
                .get(&person.actor)
                .ok_or(CatalogError::Invalid(
                    "Managed departure identity is missing",
                ))?;
            let removed_version = person
                .after
                .as_ref()
                .ok_or(CatalogError::Invalid("Managed departure member is missing"))?
                .version;
            // ACL subjects belong to the configured issuer. A qualified foreign
            // identity must not remove a different account's same-name grants.
            let identity = (identity.issuer == managed.initiator.issuer).then(|| MembershipActor {
                issuer: identity.issuer.clone(),
                subject: identity.subject.clone(),
            });
            selected.push(SelectedGrants {
                actor: person.actor,
                removed_version,
                grants: DepartureGrants {
                    identity,
                    name: String::new(),
                    teams: BTreeSet::new(),
                },
            });
        }
        let previous = document.organization_membership_digest(organization)?;
        let current = now()?;
        let impact = document.prepare_departure_grants(
            organization,
            &selected,
            DepartureMode::Remove,
            &MembershipInitiator::Provisioning(managed.initiator.clone()),
            current,
        )?;
        document.version = document
            .version
            .checked_add(1)
            .ok_or(CatalogError::Conflict)?;
        if impact.change.grants > 0 || !impact.retired_forks.is_empty() {
            let event = super::super::audit::ManagedAccessAudit {
                position: super::super::audit::Position {
                    revision: document.version,
                    id: Uuid::now_v7(),
                },
                previous: document.membership_audit_head.clone(),
                organization,
                previous_organization: None,
                initiator: managed.initiator.clone(),
                occurred_at: current,
                before: previous,
                after: document.organization_membership_digest(organization)?,
                outside_grants: impact.change,
                retired_forks: impact.retired_forks,
            };
            // Immutable readers have a smaller bound than the catalog. Reject
            // before either publication instead of creating unreadable history.
            if serde_json::to_vec(&event)?.len() > super::super::audit::MAX_AUDIT_BYTES {
                return Err(CatalogError::Invalid(
                    "managed membership audit exceeds its byte limit",
                ));
            }
            document.queue_membership_audit(event);
        }
        // Even add-only/source-only frames share this journal. A later removal
        // must not pass their frozen decision or substitute a newer provider roster.
        document
            .pending_membership_changes
            .insert(organization, Pending::ManagedProjection(Box::new(managed)));
        document.validate(&self.root)?;
        if cancel.is_cancelled() || !self.write_document(&document, etag).await? {
            return Err(CatalogError::Conflict);
        }
        Ok(())
    }
}
