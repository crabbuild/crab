use super::*;

pub(in crate::api) async fn organization_owner(
    server: &Server,
    organization: Uuid,
    actor: &AccountActor,
) -> Result<bool> {
    let Some(account) = access::authority_account(server, actor.authority).await? else {
        return Ok(false);
    };
    if access::organization_role(server, organization, account).await? != Some(Role::Owner) {
        return Ok(false);
    }
    tenant_eligible(server, organization, actor).await
}

pub(super) async fn tenant_eligible(
    server: &Server,
    organization: Uuid,
    actor: &AccountActor,
) -> Result<bool> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    crate::auth::tenant_access::account(&cells, organization, actor.authority.account()).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::api) enum SourceAccess {
    None,
    Admin,
    Allowed,
}

impl SourceAccess {
    pub(super) fn require_transfer(self) -> Result<()> {
        match self {
            Self::None => Err(Error::NotFound),
            Self::Admin => Err(Error::RepositoryTransferRestricted),
            Self::Allowed => Ok(()),
        }
    }
}

pub(super) async fn source_access(
    server: &Server,
    record: &CatalogRecord,
    actor: &AccountActor,
) -> Result<SourceAccess> {
    management_access(
        server,
        record,
        record.baseline(),
        actor,
        Management::Transfer,
    )
    .await
}

pub(in crate::api) enum Management {
    Transfer,
    Delete,
    Visibility,
}

pub(in crate::api) async fn management_access(
    server: &Server,
    record: &CatalogRecord,
    baseline: RepositoryBaseline,
    actor: &AccountActor,
    operation: Management,
) -> Result<SourceAccess> {
    let auth = server.auth.as_ref();
    if let Some(auth) = auth {
        let Some(account) = actor.authority.account() else {
            return Ok(SourceAccess::None);
        };
        // Stored offer actors retain attribution, not a credential source.
        // Current API principals are independently qualified before this check.
        if auth
            .account_state(account)
            .await
            .map_err(|error| Error::IdentityAuthority(Box::new(error)))?
            .suspended
        {
            return Ok(SourceAccess::None);
        }
    }
    let local_operator = auth.is_none() && actor.authority == AccountAuthority::Local;
    let account = if local_operator && record.organization.is_none() {
        None
    } else {
        access::authority_account(server, actor.authority).await?
    };
    if !local_operator && account.is_none() {
        return Ok(SourceAccess::None);
    }
    let (organization_admin, permitted) = if let Some(organization) = &record.organization {
        let grant = match account {
            Some(account) => access::organization_grants_for_account(
                server,
                account,
                [(organization.id, !organization.teams.is_empty())].into(),
            )
            .await?
            .remove(&organization.id)
            .unwrap_or_default(),
            None => Default::default(),
        };
        let admin = access::organization_access(&grant, &organization.teams, baseline)
            == Some(RepositoryAccess::Admin);
        let members_allowed = match operation {
            Management::Transfer => grant.member_transfer,
            Management::Delete => grant.member_deletion,
            Management::Visibility => grant.member_visibility,
        };
        (admin, grant.owner || members_allowed)
    } else {
        (false, true)
    };
    let admin_access = if permitted {
        SourceAccess::Allowed
    } else {
        SourceAccess::Admin
    };
    let mut has_admin = local_operator
        || organization_admin
        || record.members.iter().any(|member| {
            Some(member.account) == account && member.access == RepositoryAccess::Admin
        });
    let admin_groups: Vec<_> = record
        .groups
        .iter()
        .filter(|grant| grant.access == RepositoryAccess::Admin)
        .cloned()
        .collect();
    if !has_admin
        && let Some(auth) = auth
        && !admin_groups.is_empty()
        && let Some(account) = account
        && auth
            .mention_group(account, &admin_groups)
            .await
            .map_err(|error| Error::IdentityAuthority(Box::new(error)))?
            .is_some_and(|evidence| evidence.account_id() == account)
    {
        has_admin = true;
    }
    if !has_admin {
        return Ok(SourceAccess::None);
    }
    // These UUID-addressed actions do not cross repository HTTP admission.
    // Check tenant eligibility after grants, before returning mutation authority.
    if let Some(organization) = record.organization_id()
        && !tenant_eligible(server, organization, actor).await?
    {
        return Ok(SourceAccess::None);
    }
    Ok(admin_access)
}

pub(super) async fn can_receive(
    server: &Server,
    record: &CatalogRecord,
    target: &Recipient,
    actor: &AccountActor,
) -> Result<bool> {
    let permitted = match target {
        Recipient::Account { authority } => *authority == actor.authority,
        Recipient::Organization { id } => organization_owner(server, *id, actor).await?,
    };
    if !permitted {
        return Ok(false);
    }
    if let Some(source) = record.organization_id() {
        return tenant_eligible(server, source, actor).await;
    }
    Ok(true)
}
