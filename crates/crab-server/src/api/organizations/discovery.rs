use super::*;
use crate::cells::{
    directory::organizations::{Candidate, Candidates, Query as CandidateQuery, RecordCandidate},
    organization::discovery::{GetLanding, Landing},
};
use futures_util::{StreamExt, TryStreamExt, stream};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameters {
    after: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Entry {
    Member {
        organization: organization::Organization,
        actor: Uuid,
        role: Role,
        can_create: bool,
        can_create_private: bool,
        can_create_public: bool,
    },
    Invitation {
        organization: organization::Organization,
        invitation: organization::Invitation,
    },
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<Parameters>,
) -> Result<Json<Value>> {
    app::account(&principal)?;
    let Some(actor) = crate::repository::access::credential_account(&server, &principal).await?
    else {
        return Ok(Json(json!({"items": [], "next": null})));
    };
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let candidates = app::query_output(
        cells
            .query::<Candidates>(
                Address::Directory,
                None,
                CandidateQuery {
                    actor: Some(actor),
                    after: params.after,
                },
            )
            .await,
    )?;
    let entries: Vec<_> = stream::iter(candidates.items)
        .map(|candidate: Candidate| {
            let cells = &cells;
            let server = &server;
            let principal = &principal;
            async move {
                if candidate.actor != actor {
                    return Err(Error::CellContract(
                        "Organization candidate has the wrong account",
                    ));
                }
                if !crate::auth::tenant_access::organization(
                    server,
                    principal,
                    candidate.organization,
                )
                .await?
                {
                    return Ok(None);
                }
                let landing = match cells
                    .query::<GetLanding>(
                        Address::Organization(candidate.organization),
                        None,
                        Caller { actor },
                    )
                    .await
                {
                    Ok(result) => result.output,
                    Err(crate::cells::Error::NotInitialized) => None,
                    Err(error) => return Err(read_error(error)),
                };
                Ok(landing.map(|entry| match entry {
                    Landing::Member {
                        view,
                        can_create,
                        can_create_private,
                        can_create_public,
                    } => Entry::Member {
                        organization: view.organization,
                        actor,
                        role: view.role,
                        can_create,
                        can_create_private,
                        can_create_public,
                    },
                    Landing::Invitation {
                        organization,
                        invitation,
                    } => Entry::Invitation {
                        organization,
                        invitation,
                    },
                }))
            }
        })
        .buffered(8)
        .try_filter_map(|entry| async { Ok(entry) })
        .try_collect()
        .await?;
    // Routing hints and native landing facts are not disclosure authority.
    // Recheck every returned owner after all parallel enrichment has finished.
    let mut visible = Vec::with_capacity(entries.len());
    for entry in entries {
        let organization = match &entry {
            Entry::Member { organization, .. } | Entry::Invitation { organization, .. } => {
                organization.id
            }
        };
        if crate::auth::tenant_access::organization(&server, &principal, organization).await? {
            visible.push(entry);
        }
    }
    app::account(&principal)?;
    Ok(Json(json!({"items": visible, "next": candidates.next})))
}

pub(super) async fn record_candidate(
    cells: &CellClient,
    organization: Uuid,
    actor: Uuid,
) -> Result<()> {
    app::command_output(
        cells
            .command::<RecordCandidate>(
                Address::Directory,
                app::mutation_identity()?,
                Candidate {
                    actor,
                    organization,
                },
            )
            .await,
    )
}
