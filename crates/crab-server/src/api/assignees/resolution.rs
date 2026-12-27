use crate::{
    api::members::roster::{Roster, members, profiles},
    app::{self, Error, Result},
    auth::Principal,
    cells::{
        Address,
        directory::{ActorSummary, LookupIdentities},
        repository::assignments::Assignee,
    },
    repository::Repository,
    server::Server,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(crate) struct Selection {
    profiles: BTreeMap<Uuid, ActorSummary>,
    names: BTreeMap<Uuid, String>,
    pub principal: Principal,
}

async fn selected_subjects(
    server: &Server,
    issuer: &str,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<String, Uuid>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let ids: Vec<_> = ids.iter().copied().collect();
    let mut subjects = BTreeMap::new();
    for chunk in ids.chunks(100) {
        let keys = app::query_output(
            cells
                .query::<LookupIdentities>(Address::Directory, None, chunk.to_vec())
                .await,
        )?;
        if keys.len() != chunk.len() {
            return Err(Error::CellContract("Assignee identity count is invalid"));
        }
        for (&id, key) in chunk.iter().zip(keys) {
            if let Some(key) = key.filter(|key| key.issuer == issuer) {
                subjects.insert(key.subject, id);
            }
        }
    }
    Ok(subjects)
}

impl Selection {
    pub(crate) async fn load<'a>(
        server: &Server,
        principal: &Principal,
        repo: &Repository,
        selected: impl Iterator<Item = &'a Assignee>,
    ) -> Result<Self> {
        let ids: BTreeSet<_> = selected.map(|a| a.id).collect();
        let initial = app::membership(server, principal, repo).await?;
        if ids.is_empty() {
            return Ok(Self {
                profiles: BTreeMap::new(),
                names: BTreeMap::new(),
                principal: initial.principal,
            });
        }
        if initial.principal.is_public_reader(repo.id) {
            let profiles = profiles(server, &ids).await?;
            let current = app::membership(server, principal, repo).await?;
            return Ok(Self {
                profiles,
                names: BTreeMap::new(),
                principal: current.principal,
            });
        }
        let issuer = app::actor(principal)?.issuer;
        let (subjects, profiles) = tokio::try_join!(
            selected_subjects(server, &issuer, &ids),
            profiles(server, &ids)
        )?;
        let current = app::membership(server, principal, repo).await?;
        // Directory identities select display names only. Recheck grants after
        // those reads, including a downgrade to public-only access.
        let mut names = BTreeMap::new();
        if !current.principal.is_public_reader(repo.id) && profiles.len() < ids.len() {
            let roster = if current.principal.is_local() {
                members(server, &current).await?
            } else if current.organization.is_none() && current.fork_destination.is_none() {
                current.members
            } else {
                current.durable_members(server, Some(&ids)).await?
            };
            for member in roster {
                if let Some(&id) = subjects.get(&member.subject) {
                    names.insert(id, member.name);
                }
            }
        }
        Ok(Self {
            profiles,
            names,
            principal: current.principal,
        })
    }

    pub(crate) fn view(&self, selected: &[Assignee]) -> Vec<serde_json::Value> {
        selected
            .iter()
            .map(|assignee| {
                let profile = self.profiles.get(&assignee.id);
                let name = profile
                    .map(|p| p.name.as_str())
                    .or_else(|| self.names.get(&assignee.id).map(String::as_str))
                    .unwrap_or(&assignee.name);
                serde_json::json!({"id":assignee.id,"name":name,"profile":profile})
            })
            .collect()
    }

    pub fn validate(roster: &Roster, mut ids: Vec<Uuid>) -> Result<Vec<Assignee>> {
        ids.sort_unstable();
        if ids.len() > 10 || ids.windows(2).any(|p| p[0] == p[1]) {
            return Err(Error::Invalid(
                "An item supports at most 10 unique assignees",
            ));
        }
        ids.into_iter()
            .map(|id| {
                let member = roster
                    .items
                    .iter()
                    .find(|m| m.id == id)
                    .ok_or(Error::Invalid(
                        "Assignee selection contains an unavailable repository member",
                    ))?;
                Ok(Assignee {
                    id,
                    name: member.name.clone(),
                })
            })
            .collect()
    }
}
