use super::*;
use crate::cells::repository::collaboration::watches::preparation as native;
use axum::extract::Path;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/internal/identities/repositories/{repository}/watches",
        get(status).post(inspect).put(prepare),
    )
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
) -> app::Result<Json<native::State>> {
    repository(&server, id).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::GetState>(Address::Repository(id), None, ())
            .await,
    )?))
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(query): Json<native::Query>,
) -> app::Result<Json<native::Page>> {
    let _permit = super::super::admit(&server)?;
    repository(&server, id).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::Inspect>(Address::Repository(id), None, query)
            .await,
    )?))
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<native::Input>,
) -> app::Result<Json<native::State>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    let record = repository(&server, id).await?;
    operator(&server, input.actor).await?;
    if input.source != resources::source(&server)? {
        return Err(Error::Conflict);
    }
    if input.mappings.len() > 8 {
        return Err(Error::Invalid(
            "Watch preparation frames contain at most eight mappings",
        ));
    }
    for mapping in &input.mappings {
        if mapping.accounts.len() > 100 {
            return Err(Error::Invalid(
                "Watch preparation account frame is too large",
            ));
        }
        for account in &mapping.accounts {
            authority(
                &server,
                &record,
                &account.identity,
                ActorAuthority::Account {
                    account: account.account,
                },
                false,
            )
            .await?;
        }
        if let Some(actor) = &mapping.actor {
            let identity = IdentityKey {
                issuer: actor.attribution.issuer.clone(),
                subject: actor.attribution.subject.clone(),
            };
            authority(&server, &record, &identity, actor.authority, false).await?;
        }
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    match app::command_output(
        cells
            .command::<native::Prepare>(Address::Repository(id), app::mutation_identity()?, input)
            .await,
    )? {
        native::Outcome::Applied(state) => Ok(Json(state)),
        native::Outcome::Conflict => Err(Error::Conflict),
    }
}
