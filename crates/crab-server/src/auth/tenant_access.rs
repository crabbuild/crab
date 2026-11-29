use crate::{
    app::{self, Error},
    catalog::MembershipSnapshot,
    cells::{Address, CellClient, organization, tenant},
    server::Server,
};
use uuid::Uuid;

pub(crate) async fn account(
    cells: &CellClient,
    organization: Uuid,
    account: Option<Uuid>,
) -> app::Result<bool> {
    tenant(cells, organization, account, false).await
}

async fn tenant(
    cells: &CellClient,
    organization: Uuid,
    account: Option<Uuid>,
    service: bool,
) -> app::Result<bool> {
    let binding = app::query_output(
        cells
            .query::<organization::tenant::GetBinding>(
                Address::Organization(organization),
                None,
                (),
            )
            .await,
    )?;
    let Some(binding) = binding else {
        return Ok(true);
    };
    if service {
        return app::query_output(
            cells
                .query::<tenant::availability::Get>(Address::Tenant(binding.tenant), None, ())
                .await,
        );
    }
    let Some(actor) = account else {
        return Ok(false);
    };
    // Callers pin an existing credential account first. Eligibility restricts
    // that authority; it never supplies a repository role or a new identity.
    app::query_output(
        cells
            .query::<tenant::GetEligibility>(
                Address::Tenant(binding.tenant),
                None,
                tenant::Caller { actor },
            )
            .await,
    )
}

pub(crate) async fn repository(
    server: &Server,
    principal: &super::Principal,
    snapshot: &MembershipSnapshot,
) -> app::Result<bool> {
    // Public reads remain independent of tenant eligibility. Machine grants
    // retain their own scope but cannot run while their tenant is stopped.
    if principal.is_anonymous() {
        return Ok(true);
    }
    let service = principal.is_deploy()
        || principal.automation_credential().is_some()
        || principal.import_grant().is_some();
    let source = snapshot.organization.as_ref().map(|access| access.id);
    let destination = snapshot.fork_destination.filter(|id| Some(*id) != source);
    for organization in source.into_iter().chain(destination) {
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        if !tenant(&cells, organization, principal.account_id(), service).await? {
            return Ok(false);
        }
    }
    Ok(true)
}
