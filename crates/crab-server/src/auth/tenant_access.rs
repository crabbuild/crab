use crate::{
    RepositoryAccess,
    app::{self, Error},
    catalog::MembershipSnapshot,
    cells::{Address, CellClient, organization, tenant},
    server::Server,
};
use uuid::Uuid;

async fn binding(
    cells: &CellClient,
    organization: Uuid,
) -> app::Result<Option<organization::tenant::Binding>> {
    app::query_output(
        cells
            .query::<organization::tenant::GetBinding>(
                Address::Organization(organization),
                None,
                (),
            )
            .await,
    )
}

// Recipient and historical eligibility is deliberately account-only. It does
// not synthesize the current request proof required by the acting gates below.
pub(crate) async fn account(
    cells: &CellClient,
    organization: Uuid,
    account: Option<Uuid>,
) -> app::Result<bool> {
    let Some(binding) = binding(cells, organization).await? else {
        return Ok(true);
    };
    eligible(cells, binding.tenant, account).await
}

async fn eligible(cells: &CellClient, tenant: Uuid, account: Option<Uuid>) -> app::Result<bool> {
    let Some(actor) = account else {
        return Ok(false);
    };
    app::query_output(
        cells
            .query::<tenant::GetEligibility>(
                Address::Tenant(tenant),
                None,
                tenant::Caller { actor },
            )
            .await,
    )
}

struct Access {
    repository: Option<RepositoryAccess>,
    organization_read: bool,
}

async fn acting(
    server: &Server,
    principal: &super::Principal,
    organization: Uuid,
) -> app::Result<Option<Access>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let Some(binding) = binding(&cells, organization).await? else {
        return Ok(Some(Access {
            repository: Some(RepositoryAccess::Admin),
            organization_read: true,
        }));
    };
    let service = principal.is_deploy()
        || principal.automation_credential().is_some()
        || principal.import_grant().is_some();
    let eligible = if service {
        app::query_output(
            cells
                .query::<tenant::availability::Get>(Address::Tenant(binding.tenant), None, ())
                .await,
        )?
    } else {
        eligible(&cells, binding.tenant, principal.account_id()).await?
    };
    if !eligible {
        if principal.is_personal() {
            principal.pin_tenant_approval(binding.tenant, None);
        }
        return Ok(None);
    }
    if !principal.is_personal() {
        return Ok(Some(Access {
            repository: Some(RepositoryAccess::Admin),
            organization_read: true,
        }));
    }
    let auth = server.auth.as_ref().ok_or(Error::NotFound)?;
    let selected = match principal.tenant_approval(binding.tenant) {
        Some(selected) => selected,
        None => {
            let selected =
                super::tenant_credentials::admission::current(auth, binding.tenant, principal)
                    .await
                    .map_err(|source| Error::IdentityAuthority(Box::new(source)))?;
            principal.pin_tenant_approval(binding.tenant, selected)
        }
    };
    let Some(approval) = selected else {
        return Ok(None);
    };
    // Validate the immutable winner even on first selection: concurrent callers
    // may have selected before this lookup completed. Never refresh that proof.
    if !super::tenant_credentials::admission::check(auth, binding.tenant, principal, &approval)
        .await
        .map_err(|source| Error::IdentityAuthority(Box::new(source)))?
    {
        return Ok(None);
    }
    Ok(Some(Access {
        repository: approval.repository_ceiling,
        organization_read: approval.organization_read,
    }))
}

pub(crate) async fn organization(
    server: &Server,
    principal: &super::Principal,
    organization: Uuid,
) -> app::Result<bool> {
    Ok(acting(server, principal, organization)
        .await?
        .is_some_and(|access| access.organization_read))
}

pub(crate) async fn creation(
    server: &Server,
    principal: &super::Principal,
    organization: Uuid,
) -> app::Result<bool> {
    Ok(acting(server, principal, organization)
        .await?
        .and_then(|access| access.repository)
        .is_some_and(|role| role >= RepositoryAccess::Write))
}

pub(crate) async fn repository(
    server: &Server,
    principal: &super::Principal,
    snapshot: &MembershipSnapshot,
) -> app::Result<Option<RepositoryAccess>> {
    // Public reads retain their existing boundary. Family approval restricts
    // authenticated participation; it never supplies an ACL or repository role.
    if principal.is_anonymous() {
        return Ok(Some(RepositoryAccess::Admin));
    }
    let source = snapshot.organization.as_ref().map(|access| access.id);
    let destination = snapshot.fork_destination.filter(|id| Some(*id) != source);
    let mut ceiling = RepositoryAccess::Admin;
    for organization in source.into_iter().chain(destination) {
        let Some(access) = acting(server, principal, organization).await? else {
            return Ok(None);
        };
        let Some(role) = access.repository else {
            return Ok(None);
        };
        ceiling = ceiling.min(role);
    }
    Ok(Some(ceiling))
}

#[cfg(test)]
mod tests;
