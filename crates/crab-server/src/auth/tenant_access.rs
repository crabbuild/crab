use crate::{
    app::{self, Error},
    catalog::MembershipSnapshot,
    cells::directory::IdentityKey,
    cells::{Address, CellClient, organization, tenant},
    server::Server,
};
use uuid::Uuid;

async fn binding(
    cells: &CellClient,
    organization: Uuid,
) -> app::Result<Option<organization::tenant::Binding>> {
    cells
        .query::<organization::tenant::GetBinding>(Address::Organization(organization), None, ())
        .await
        .map(|read| read.output)
        .map_err(crate::server::organization_membership::read_error)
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

pub(crate) async fn organization(
    server: &Server,
    principal: &super::Principal,
    organization: Uuid,
) -> app::Result<bool> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let Some(binding) = binding(&cells, organization).await? else {
        return Ok(true);
    };
    if principal.is_service() {
        return app::query_output(
            cells
                .query::<tenant::availability::Get>(Address::Tenant(binding.tenant), None, ())
                .await,
        );
    }
    let Some(identity) = principal.identity() else {
        return Ok(false);
    };
    let actor = crate::repository::access::actor_id(
        server,
        IdentityKey {
            issuer: identity.issuer,
            subject: identity.subject,
        },
    )
    .await?;
    use tenant::approvals::{Check, CheckInput, Credential};
    let credential = if let Some(pat) = principal.personal_token() {
        Some(Credential::Pat {
            id: pat.grant_identity().0,
        })
    } else {
        principal.account_s3_key().map(|key| Credential::S3 {
            access_key_id: key.access_key_id().to_owned(),
        })
    };
    if let Some(credential) = credential {
        let Some(actor) = actor else {
            return Ok(false);
        };
        return app::query_output(
            cells
                .query::<Check>(
                    Address::Tenant(binding.tenant),
                    None,
                    CheckInput { actor, credential },
                )
                .await,
        );
    }
    eligible(&cells, binding.tenant, actor).await
}

pub(crate) async fn repository(
    server: &Server,
    principal: &super::Principal,
    snapshot: &MembershipSnapshot,
) -> app::Result<bool> {
    if principal.is_anonymous() {
        return Ok(true);
    }
    // Both owners constrain private forks. Eligibility never grants an ACL.
    let source = snapshot.organization.as_ref().map(|access| access.id);
    let destination = snapshot.fork_destination.filter(|id| Some(*id) != source);
    for id in source.into_iter().chain(destination) {
        if !organization(server, principal, id).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

// Background decisions recheck the account captured at submission. A user
// request must use organization() so its own credential is checked as well.
pub(crate) async fn enrolled(
    server: &Server,
    organization: Uuid,
    actor: Uuid,
) -> app::Result<bool> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let Some(binding) = binding(&cells, organization).await? else {
        return Ok(true);
    };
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
