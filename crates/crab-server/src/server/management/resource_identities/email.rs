use super::*;
use crate::cells::directory::notifications::email::{self, preparation as native};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/internal/identities/email-consent",
        get(status).post(inspect).put(prepare),
    )
}

async fn status(State(server): State<Arc<Server>>) -> app::Result<Json<native::State>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::GetState>(Address::Directory, None, ())
            .await,
    )?))
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Json(query): Json<native::Query>,
) -> app::Result<Json<native::Page>> {
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::Inspect>(Address::Directory, None, query)
            .await,
    )?))
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<native::Input>,
) -> app::Result<Json<native::State>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    operator(&server, input.actor).await?;
    let configured = server
        .auth
        .as_ref()
        .map(|auth| auth.original_client().clone());
    let client = configured
        .as_ref()
        .map(email::client_fingerprint)
        .transpose()
        .map_err(Error::Cell)?;
    if input.source != resources::source(&server)? || input.client != client {
        return Err(Error::Conflict);
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let page = app::query_output(
        cells
            .query::<native::Inspect>(Address::Directory, None, input.query.clone())
            .await,
    )?;
    // Existing canonical independent records keep their own owner. Only new
    // retained mappings can claim original consent, with physical source proof.
    let auth = server.auth.as_ref();
    for (account, consent, new_mapping) in input
        .mappings
        .iter()
        .filter_map(|mapping| {
            mapping.consent.as_ref().map(|consent| {
                (
                    mapping.account,
                    consent,
                    page.entries
                        .iter()
                        .find(|entry| entry.account == mapping.account)
                        .is_none_or(|entry| entry.consent.is_none()),
                )
            })
        })
        .chain(page.entries.iter().filter_map(|entry| {
            entry
                .consent
                .as_ref()
                .map(|consent| (entry.account, consent, false))
        }))
    {
        let email::ConsentSource::Original { .. } = &consent.source else {
            if new_mapping {
                return Err(Error::Invalid(
                    "New connection consent requires a verified browser login",
                ));
            }
            continue;
        };
        let auth = auth.ok_or(Error::Invalid(
            "Local email preparation cannot invent provider consent",
        ))?;
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        let progress = app::query_output(
            cells
                .query::<crate::cells::directory::identities::preparation::Status>(
                    Address::Directory,
                    None,
                    (),
                )
                .await,
        )?
        .ok_or(Error::Invalid("Original identity preparation is required"))?;
        let expected = email::Consent::original(
            &progress,
            consent.binding.clone(),
            consent.account_revision,
            consent.provisioning_revision,
        )
        .map_err(|error| match error {
            crate::cells::Error::Invalid(message) => Error::Invalid(message),
            error => Error::Cell(error),
        })?;
        if expected != *consent || consent.binding.account != account {
            return Err(Error::Conflict);
        }
        // This qualified API proves the immutable physical lifecycle namespace;
        // equal issuer/subject claims from another connection cannot cite it.
        let provisioning = auth
            .provisioning_state(&consent.binding.identity)
            .await
            .map_err(|source| Error::IdentityAuthority(Box::new(source)))?;
        if new_mapping {
            let current = auth
                .account_state(account)
                .await
                .map_err(|source| Error::IdentityAuthority(Box::new(source)))?;
            if current.revision != consent.account_revision
                || provisioning.revision() != consent.provisioning_revision
            {
                return Err(Error::Conflict);
            }
        }
    }
    match app::command_output(
        cells
            .command::<native::Prepare>(Address::Directory, app::mutation_identity()?, input)
            .await,
    )? {
        native::Outcome::Applied(state) => Ok(Json(state)),
        native::Outcome::Conflict => Err(Error::Conflict),
    }
}
