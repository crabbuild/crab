use std::collections::BTreeMap;

use serde::Serialize;

use crate::{
    app::{self, Result},
    auth::{ActorAuthority, Principal},
    cells::{
        Address,
        directory::{ActorSummary, LookupProfiles},
        repository::{RepositoryActor, RepositoryAuthor},
    },
    server::Server,
};

// Recorded names remain historical attribution. Public profile links require
// canonical account ownership; provenance alone never resolves a new identity.
#[derive(Serialize)]
pub(in crate::api) struct Author<'a> {
    pub name: &'a str,
    pub profile: Option<&'a ActorSummary>,
}

pub(in crate::api) struct Authors(BTreeMap<ActorAuthority, ActorSummary>);

pub(in crate::api) trait NamedActor {
    fn authority(&self) -> Option<ActorAuthority>;
    fn recorded_name(&self) -> &str;
}
impl NamedActor for RepositoryAuthor {
    fn authority(&self) -> Option<ActorAuthority> {
        None
    }
    fn recorded_name(&self) -> &str {
        &self.name
    }
}
impl NamedActor for crate::cells::repository::collaboration::activity::OwnedEvent {
    fn authority(&self) -> Option<ActorAuthority> {
        Some(self.authority)
    }
    fn recorded_name(&self) -> &str {
        &self.event.actor.name
    }
}
impl NamedActor for RepositoryActor {
    fn authority(&self) -> Option<ActorAuthority> {
        Some(self.authority)
    }
    fn recorded_name(&self) -> &str {
        &self.attribution.name
    }
}
impl NamedActor for crate::auth::Identity {
    fn authority(&self) -> Option<ActorAuthority> {
        None
    }
    fn recorded_name(&self) -> &str {
        &self.name
    }
}

impl Authors {
    pub(in crate::api) async fn load<'a, A: NamedActor + 'a>(
        server: &Server,
        principal: &Principal,
        authors: impl Iterator<Item = &'a A>,
    ) -> Result<Self> {
        // Public repository readers only resolve profiles of authors
        // already selected by an authorized repository read.
        if !(principal.is_user() || principal.is_local() || principal.permits_public_reads()) {
            return Err(app::Error::SessionRequired);
        }
        let authorities: std::collections::BTreeSet<_> = authors
            .filter_map(NamedActor::authority)
            .filter(|authority| {
                matches!(
                    authority,
                    ActorAuthority::Account { .. } | ActorAuthority::Local
                )
            })
            .collect();
        if authorities.is_empty() {
            return Ok(Self(BTreeMap::new()));
        }
        if authorities.len() > 100 {
            return Err(app::Error::Invalid(
                "Author page exceeds its identity limit",
            ));
        }
        // Local remains a separate authority. Its explicitly registered operator
        // may supply a public display profile without becoming a tenant account.
        let local = if authorities.contains(&ActorAuthority::Local) {
            crate::repository::access::authority_account(
                server,
                crate::auth::AccountAuthority::Local,
            )
            .await?
        } else {
            None
        };
        let keys = authorities
            .into_iter()
            .filter_map(|authority| match authority {
                ActorAuthority::Account { account } => Some((authority, account)),
                ActorAuthority::Local => local.map(|account| (authority, account)),
                ActorAuthority::Automation { .. } | ActorAuthority::Integration { .. } => None,
            })
            .collect::<Vec<_>>();
        if keys.is_empty() {
            return Ok(Self(BTreeMap::new()));
        }
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        let profiles = app::query_output(
            cells
                .query::<LookupProfiles>(
                    Address::Directory,
                    None,
                    keys.iter().map(|(_, account)| *account).collect(),
                )
                .await,
        )?;
        // Positions bind results to UUIDs; partial replies cannot attach another
        // account's public profile to the recorded name.
        if profiles.len() != keys.len() {
            return Err(app::Error::CellContract(
                "Author lookup returned an invalid result count",
            ));
        }
        Ok(Self(
            keys.into_iter()
                .zip(profiles)
                .filter_map(|((authority, _), profile)| profile.map(|profile| (authority, profile)))
                .collect(),
        ))
    }

    pub(in crate::api) fn view<'a, A: NamedActor>(&'a self, author: &'a A) -> Author<'a> {
        Author {
            name: author.recorded_name(),
            profile: author
                .authority()
                .and_then(|authority| self.0.get(&authority)),
        }
    }
}

#[cfg(test)]
mod tests;
