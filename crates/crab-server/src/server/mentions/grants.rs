use super::*;

pub(in crate::server) async fn current_grants(
    server: &Server,
    repo: &Repository,
) -> Result<Option<MembershipSnapshot>> {
    let Some(catalog) = server.catalog() else {
        return Ok(None);
    };
    match catalog
        .membership(&repo.config.owner, &repo.config.name)
        .await
    {
        Ok(snapshot) => Ok((snapshot.repository_id == repo.id).then_some(snapshot)),
        Err(crate::catalog::CatalogError::NotFound) => Ok(None),
        Err(error) => Err(Error::Membership(Box::new(error))),
    }
}

pub(in crate::server) async fn recipient_has_grant(
    server: &Server,
    grants: &MembershipSnapshot,
    actor: Uuid,
    identity: Option<&IdentityKey>,
) -> Result<bool> {
    if !recipient_eligible(server, grants, actor).await? {
        return Ok(false);
    }
    if grants.visibility.is_public() || grants.members.iter().any(|member| member.account == actor)
    {
        return Ok(true);
    }
    if let Some(organization) = &grants.organization {
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        let grant = access::organization_grant(
            &cells,
            organization.id,
            actor,
            !organization.teams.is_empty(),
        )
        .await?;
        if access::organization_access(&grant, &organization.teams, grants.baseline).is_some() {
            return Ok(true);
        }
    }
    if let Some(destination) = grants.fork_destination {
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        if access::organization_grant(&cells, destination, actor, false)
            .await?
            .owner
        {
            return Ok(true);
        }
    }
    let Some(identity) = identity else {
        return Ok(false);
    };
    let Some(auth) = server
        .auth
        .as_ref()
        .filter(|auth| auth.issuer() == identity.issuer)
    else {
        return Ok(false);
    };
    if let Some(creator) = &grants.fork_creator
        && creator.actor.authority.account() == Some(actor)
        && let Some(grant) = fork_creator_delivery(server, grants).await?
        && grant.actor == actor
        && (grant.access == Access::Direct
            || auth
                .mention_group(&identity.subject, &grant.groups)
                .await?
                .is_some_and(|proof| proof.account_id() == actor))
    {
        return Ok(true);
    }
    Ok(auth.is_oidc()
        && !grants.groups.is_empty()
        && auth
            .mention_group(&identity.subject, &grants.groups)
            .await?
            .is_some_and(|proof| proof.account_id() == actor))
}

pub(in crate::server) async fn recipient_eligible(
    server: &Server,
    grants: &MembershipSnapshot,
    account: Uuid,
) -> Result<bool> {
    if !access::account_exists(server, account).await? {
        return Ok(false);
    }
    let Some(auth) = server.auth.as_ref() else {
        return Ok(false);
    };
    if auth
        .account_state(account)
        .await
        .map_err(|error| Error::IdentityAuthority(Box::new(error)))?
        .suspended
    {
        return Ok(false);
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let source = grants.organization.as_ref().map(|access| access.id);
    for organization in source
        .into_iter()
        .chain(grants.fork_destination.filter(|id| Some(*id) != source))
    {
        if !crate::auth::tenant_access::account(&cells, organization, Some(account)).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) struct DeliveryScope {
    pub(super) grants: MembershipSnapshot,
    pub(super) issuer: String,
    pub(super) direct: BTreeSet<Uuid>,
    pub(super) revision: u64,
    pub(super) groups: Vec<RepositoryGroup>,
    pub(super) creator: Option<ForkCreatorDelivery>,
}

#[derive(PartialEq, Eq)]
pub(super) struct ForkCreatorDelivery {
    pub(super) identity: IdentityKey,
    pub(super) actor: Uuid,
    pub(super) access: Access,
    pub(super) groups: Vec<RepositoryGroup>,
}

pub(super) async fn fork_creator_delivery(
    server: &Server,
    snapshot: &MembershipSnapshot,
) -> Result<Option<ForkCreatorDelivery>> {
    use access::ForkCreatorGrant;

    let (Some(source), Some(creator)) = (&snapshot.organization, &snapshot.fork_creator) else {
        return Ok(None);
    };
    let Some((actor, grant)) = access::fork_creator_grant(
        server,
        creator,
        source.id,
        &source.teams,
        snapshot.fork_destination,
    )
    .await?
    else {
        return Ok(None);
    };
    let (access, groups) = match grant {
        ForkCreatorGrant::Durable => (Access::Direct, Vec::new()),
        ForkCreatorGrant::Group => (Access::Group, creator.source_groups.clone()),
    };
    Ok(Some(ForkCreatorDelivery {
        identity: IdentityKey {
            issuer: creator.actor.identity.issuer.clone(),
            subject: creator.actor.identity.subject.clone(),
        },
        actor,
        access,
        groups,
    }))
}

impl DeliveryScope {
    pub(super) fn access(&self, account: Uuid, identity: Option<&IdentityKey>) -> Option<Access> {
        // Public retention is account-addressed. Current UUID/tenant eligibility
        // is checked before delivery; historical provider claims grant nothing.
        if self.grants.visibility.is_public()
            || self.direct.contains(&account)
            || self
                .creator
                .as_ref()
                .is_some_and(|creator| creator.actor == account && creator.access == Access::Direct)
        {
            Some(Access::Direct)
        } else if identity.is_none_or(|identity| identity.issuer != self.issuer) {
            None
        } else if let Some(creator) = &self.creator
            && creator.actor == account
            && Some(&creator.identity) == identity
        {
            Some(creator.access)
        } else {
            (!self.groups.is_empty()).then_some(Access::Group)
        }
    }

    pub(super) fn group_grants(&self, identity: &IdentityKey) -> &[RepositoryGroup] {
        // An upstream group can qualify only the recorded fork creator here.
        match &self.creator {
            Some(creator) if &creator.identity == identity && creator.access == Access::Group => {
                &creator.groups
            }
            _ => &self.groups,
        }
    }

    pub(super) async fn current(&self, server: &Server, repo: &Repository) -> Result<bool> {
        let Some(fresh) = current_grants(server, repo).await? else {
            return Ok(false);
        };
        if fresh.revision != self.revision
            || fresh.visibility.is_public() != self.grants.visibility.is_public()
        {
            // A roster change can move an account between inbox retention
            // classes. Resolve the delivery again against the new grant.
            return Err(Error::PageChanged);
        }
        // Organization policy and team changes can occur without a catalog write.
        if fresh.fork_creator.is_some()
            && fork_creator_delivery(server, &fresh).await? != self.creator
        {
            return Err(Error::PageChanged);
        }
        Ok(true)
    }
}
