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
        .map(|auth| {
            let client = auth
                .configured_client_for_import()
                .map_err(|error| Error::IdentityAuthority(Box::new(error)))?;
            Ok::<_, Error>(client)
        })
        .transpose()?;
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
    // Verification can omit mappings, so qualify already-copied companions too.
    for consent in input
        .mappings
        .iter()
        .filter_map(|mapping| mapping.consent.as_ref())
        .chain(
            page.entries
                .iter()
                .filter_map(|entry| entry.consent.as_ref()),
        )
    {
        let configured = configured.as_ref().ok_or(Error::Invalid(
            "Local email preparation cannot invent original provider consent",
        ))?;
        let expected =
            email::Consent::original(configured, consent.identity.clone()).map_err(|error| {
                match error {
                    crate::cells::Error::Invalid(message) => Error::Invalid(message),
                    error => Error::Cell(error),
                }
            })?;
        if *consent != expected {
            return Err(Error::Conflict);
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
