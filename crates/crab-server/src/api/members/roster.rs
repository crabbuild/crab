use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        Address,
        directory::{AccountsExist, ActorSummary, LookupProfiles},
        repository::RepositoryActor,
    },
    repository::Repository,
    server::Server,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "RepositoryAssignee"))]
pub(crate) struct Candidate {
    pub id: Uuid,
    pub name: String,
    pub profile: Option<ActorSummary>,
}
pub(in crate::api) async fn members(
    server: &Server,
    membership: &app::Membership,
) -> Result<Vec<crate::RepositoryMember>> {
    if membership.principal.is_local() {
        let Some(account) =
            crate::repository::access::credential_account(server, &membership.principal).await?
        else {
            return Ok(Vec::new());
        };
        return Ok(vec![crate::RepositoryMember {
            account,
            name: "Local operator".into(),
            access: crate::RepositoryAccess::Admin,
        }]);
    }
    membership.durable_members(server).await
}
pub(in crate::api) async fn profiles(
    server: &Server,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, ActorSummary>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let ids: Vec<_> = ids.iter().copied().collect();
    let mut result = BTreeMap::new();
    for chunk in ids.chunks(100) {
        let profiles = app::query_output(
            cells
                .query::<LookupProfiles>(Address::Directory, None, chunk.to_vec())
                .await,
        )?;
        if profiles.len() != chunk.len() {
            return Err(Error::CellContract(
                "Profile lookup returned an invalid result count",
            ));
        }
        for (id, profile) in chunk.iter().zip(profiles) {
            if let Some(profile) = profile {
                if profile.id != *id {
                    return Err(Error::CellContract("Profile lookup returned another actor"));
                }
                result.insert(*id, profile);
            }
        }
    }
    Ok(result)
}
pub(crate) struct Roster {
    identities: BTreeMap<Uuid, RepositoryActor>,
    pub items: Vec<Candidate>,
    pub membership: app::Membership,
}
impl Roster {
    pub async fn load(server: &Server, principal: &Principal, repo: &Repository) -> Result<Self> {
        let initial = app::membership(server, principal, repo).await?;
        let initial_members = members(server, &initial).await?;
        let ids: Vec<_> = initial_members
            .iter()
            .map(|member| member.account)
            .collect();
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        for chunk in ids.chunks(100) {
            let exists = app::query_output(
                cells
                    .query::<AccountsExist>(Address::Directory, None, chunk.to_vec())
                    .await,
            )?;
            if exists.len() != chunk.len() || exists.iter().any(|exists| !exists) {
                return Err(Error::CellContract(
                    "Repository member is missing a Directory account",
                ));
            }
        }
        let selected = ids.iter().copied().collect();
        let profiles = profiles(server, &selected).await?;
        let current = app::membership(server, principal, repo).await?;
        let mut items = Vec::new();
        let mut identities = BTreeMap::new();
        for member in members(server, &current).await? {
            if !initial_members
                .iter()
                .any(|initial| initial.account == member.account)
            {
                return Err(Error::Conflict);
            }
            let id = member.account;
            let profile = profiles.get(&id).cloned();
            let name = profile.as_ref().map_or(member.name, |p| p.name.clone());
            // A selected recipient is an account reference, not proof that a
            // particular provider authenticated them. Local keeps its own authority.
            let actor = if current.principal.is_local() {
                app::repository_actor(&current.principal)?
            } else {
                RepositoryActor::account_recipient(id, name.clone()).map_err(Error::Cell)?
            };
            identities.insert(id, actor);
            items.push(Candidate { id, name, profile });
        }
        Ok(Self {
            identities,
            items,
            membership: current,
        })
    }
    pub fn author(&self, id: Uuid) -> Option<&RepositoryActor> {
        self.identities.get(&id)
    }
    pub fn candidate(&self, author: &RepositoryActor) -> Option<&Candidate> {
        let id = self
            .identities
            .iter()
            .find_map(|(id, bound)| (bound.authority == author.authority).then_some(id))?;
        self.items.iter().find(|candidate| candidate.id == *id)
    }
}
