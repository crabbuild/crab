use crate::{
    app::{self, Error, Result},
    auth::{ActorAuthority, Principal},
    cells::{
        Address,
        directory::{AccountsExist, ActorSummary, IdentityKey, LookupIdentities, LookupProfiles},
        repository::{RepositoryActor, RepositoryAuthor},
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
pub(in crate::api) async fn origins(
    server: &Server,
    ids: &[Uuid],
) -> Result<Vec<Option<IdentityKey>>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let mut result = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(100) {
        let origins = app::query_output(
            cells
                .query::<LookupIdentities>(Address::Directory, None, chunk.to_vec())
                .await,
        )?;
        if origins.len() != chunk.len() {
            return Err(Error::CellContract(
                "Origin lookup returned an invalid result count",
            ));
        }
        result.extend(origins);
    }
    Ok(result)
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
        let (origins, profiles) =
            tokio::try_join!(origins(server, &ids), profiles(server, &selected),)?;
        let current = app::membership(server, principal, repo).await?;
        let mut items = Vec::new();
        let mut identities = BTreeMap::new();
        for member in members(server, &current).await? {
            let position = initial_members
                .iter()
                .position(|m| m.account == member.account)
                .ok_or(Error::Conflict)?;
            let id = member.account;
            let profile = profiles.get(&id).cloned();
            // The current UUID grant supplies authority. Original identity
            // fields remain attribution only and cannot address another owner.
            if let Some(origin) = &origins[position] {
                identities.insert(
                    id,
                    RepositoryActor {
                        authority: if current.principal.is_local() {
                            ActorAuthority::Local
                        } else {
                            ActorAuthority::Account { account: id }
                        },
                        attribution: RepositoryAuthor {
                            issuer: origin.issuer.clone(),
                            subject: origin.subject.clone(),
                            name: member.name.clone(),
                        },
                    },
                );
            }
            let name = profile.as_ref().map_or(member.name, |p| p.name.clone());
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
