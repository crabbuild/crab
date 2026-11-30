use super::*;
use crate::cells::tenant::credentials::personal::Reference;
use std::{
    collections::BTreeMap,
    sync::{PoisonError, RwLock},
};

#[derive(Default)]
pub(super) struct Approvals(RwLock<BTreeMap<Uuid, Option<Reference>>>);

impl Principal {
    pub(in crate::auth) fn is_personal(&self) -> bool {
        matches!(self.credential, Credential::Token(_) | Credential::S3(_))
    }

    pub(in crate::auth) fn tenant_approval(&self, tenant: Uuid) -> Option<Option<Reference>> {
        self.tenant_approvals
            .as_ref()?
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&tenant)
            .cloned()
    }

    pub(in crate::auth) fn pin_tenant_approval(
        &self,
        tenant: Uuid,
        approval: Option<Reference>,
    ) -> Option<Reference> {
        let pins = self.tenant_approvals.as_ref()?;
        // Locks cover only immutable entry selection, never native/store IO.
        // Definite denial is a selection too; a request cannot adopt a later grant.
        pins.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(tenant)
            .or_insert(approval)
            .clone()
    }

    pub(crate) fn with_repository_ceiling(
        mut self,
        repository: Uuid,
        ceiling: RepositoryAccess,
    ) -> Self {
        if let Some(grant) = &mut self.grant
            && grant.repository == repository
        {
            grant.access = grant.access.min(ceiling);
            // Ruleset role bypass must obey the Tenant restriction too, even
            // when the native account retains a stronger underlying ACL role.
            grant.role = grant.role.min(ceiling);
        }
        self
    }
}
