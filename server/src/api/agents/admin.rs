use super::{views::AgentProfileSelection, *};
use std::collections::BTreeMap;

impl Writer<'_> {
    pub(super) async fn require_admin(&self, principal: &Principal) -> Result<()> {
        if !principal.can_admin(self.repo.id)
            || !app::catalog_membership(self.server, principal, &self.repo)
                .await?
                .principal
                .can_admin(self.repo.id)
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    // Bind the form to the actual operator configuration. Reusing a profile
    // name after changing its tools or destination requires another review.
    fn catalog(&self) -> Result<(String, BTreeMap<&str, String>)> {
        let mut profiles = BTreeMap::new();
        for profile in profile::available(self.server, &self.repo) {
            profiles.insert(profile.id.as_str(), profile.digest()?);
        }
        if profiles.is_empty() {
            return Err(Error::NotFound);
        }
        let snapshot = (self.repo.id, self.repo.ownership_epoch, &profiles);
        let catalog = blake3::hash(&serde_json::to_vec(&snapshot)?).to_string();
        Ok((catalog, profiles))
    }
}

pub(super) async fn profiles(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<AgentProfileSelection>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    writer.require_admin(&principal).await?;
    let status = writer.admission().await?.ok_or(Error::CellUnavailable)?;
    let (catalog, options) = writer.catalog()?;
    let selected = options
        .into_iter()
        .filter(|(_, digest)| status.allows(digest))
        .map(|(id, _)| id.to_owned())
        .collect();
    let profiles = profile::available(&server, &writer.repo)
        .map(AgentProfile::capabilities)
        .collect();
    Ok(Json(AgentProfileSelection {
        revision: status.profiles.map(|p| p.revision),
        catalog,
        profiles,
        selected,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    request_id: Uuid,
    revision: Option<Uuid>,
    catalog: String,
    selected: Vec<String>,
}

pub(super) async fn select(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Json(input): Json<Selection>,
) -> Result<StatusCode> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    writer.require_admin(&principal).await?;
    let (catalog, mut options) = writer.catalog()?;
    if input.catalog != catalog {
        return Err(Error::Conflict);
    }
    if input.request_id.is_nil() || input.selected.len() > 64 {
        return Err(Error::Invalid(
            "Expected a request ID and up to 64 profiles",
        ));
    }
    let mut allowed = Vec::new();
    for id in input.selected {
        allowed.push(
            options
                .remove(id.as_str())
                .ok_or(Error::Invalid("Unknown or repeated profile"))?,
        );
    }
    allowed.sort_unstable();
    let change = queue::SelectProfiles {
        repository: writer.repo.id,
        owner_epoch: writer.repo.ownership_epoch,
        actor: writer.actor.clone(),
        previous: input.revision,
        policy: queue::ProfilePolicy {
            revision: input.request_id,
            allowed,
        },
    };
    let revoked = app::command_output(
        writer
            .cell
            .client
            .command::<queue::SelectProfiles>(writer.repo.id, app::mutation_identity()?, change)
            .await,
    )?
    .ok_or(Error::Conflict)?;
    for session in revoked {
        server.agent_events.notify(writer.key(session));
    }
    Ok(StatusCode::NO_CONTENT)
}
