use super::*;
use crate::cells::organization::{Decision, MemberChange, teams};

/// Exact native authority request admitted by the catalog revision fence.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeAuthorityEdit {
    pub organization: Uuid,
    pub command: NativeAuthorityCommand,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "request",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum NativeAuthorityCommand {
    Member(MemberChange),
    Team(Box<teams::Request>),
    Invitation {
        decision: Decision,
        member_version: u64,
        reinstates: bool,
    },
}

impl NativeAuthorityEdit {
    pub(super) fn valid(&self, organization: Uuid) -> bool {
        !organization.is_nil()
            && self.organization == organization
            && match &self.command {
                NativeAuthorityCommand::Member(request) => {
                    request.role.is_some() && request.valid()
                }
                NativeAuthorityCommand::Team(request) => request.valid(),
                NativeAuthorityCommand::Invitation {
                    decision,
                    member_version,
                    reinstates,
                } => {
                    decision.accept
                        && !decision.actor.is_nil()
                        && (1..MAX_VERSION).contains(&decision.version)
                        && *member_version < MAX_VERSION
                        && (!*reinstates || *member_version > 0)
                }
            }
    }
}

impl CatalogStore {
    /// Admit one frozen native request before it can invalidate captured owner consent.
    pub(crate) async fn prepare_native_authority(
        &self,
        organization: Uuid,
        revision: u64,
        edit: NativeAuthorityEdit,
        cancel: &CancellationToken,
    ) -> Result<(), CatalogError> {
        if !edit.valid(organization) {
            return Err(CatalogError::Invalid("Invalid native authority request"));
        }
        let (mut document, etag) = self.load_for_mutation().await?;
        if document.version != revision
            || document
                .pending_membership_changes
                .contains_key(&organization)
        {
            return Err(CatalogError::Conflict);
        }
        // A lease-lost catalog CAS can arrive after the native edit. Persist the
        // same request first so its old revision fails both before and after Finish.
        document.version = document
            .version
            .checked_add(1)
            .ok_or(CatalogError::Conflict)?;
        document
            .pending_membership_changes
            .insert(organization, Pending::NativeAuthority(Box::new(edit)));
        document.validate(&self.root)?;
        if cancel.is_cancelled() || !self.write_document(&document, etag).await? {
            return Err(CatalogError::Conflict);
        }
        Ok(())
    }
}
