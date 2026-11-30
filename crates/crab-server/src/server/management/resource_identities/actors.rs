use super::*;
use crate::cells::repository::actors::preparation as native;
use axum::extract::Path;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/identities/repositories/{repository}/actors",
            get(status).post(inspect).put(prepare),
        )
        .route(
            "/internal/identities/repositories/{repository}/actors/certificate",
            post(certify),
        )
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
) -> app::Result<Json<native::PreparationStatus>> {
    repository(&server, id).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::GetStatus>(Address::Repository(id), None, ())
            .await,
    )?))
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(query): Json<native::Query>,
) -> app::Result<Json<native::Frame>> {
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
) -> app::Result<Json<native::Prepared>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    let record = repository(&server, id).await?;
    operator(&server, input.actor).await?;
    if input.source != resources::source(&server)? {
        return Err(Error::Conflict);
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let frame = app::query_output(
        cells
            .query::<native::Inspect>(Address::Repository(id), None, input.query.clone())
            .await,
    )?;
    if frame.repository != id || frame.digest != input.expected_digest {
        return Err(Error::Conflict);
    }
    if input.mappings.len() > 8 {
        return Err(Error::Invalid(
            "Actor preparation frames contain at most eight mappings",
        ));
    }
    for mapping in &input.mappings {
        if let native::Mapping::Bind {
            address,
            identity,
            authority: owner,
        } = mapping
        {
            let entry = frame
                .entries
                .iter()
                .find(|entry| &entry.address == address)
                .ok_or(Error::Conflict)?;
            if entry.authority.is_some_and(|authority| authority != *owner) {
                return Err(Error::Conflict);
            }
            authority(
                &server,
                &record,
                identity,
                *owner,
                entry.authority.is_some(),
            )
            .await?;
        }
    }
    let result = app::command_output(
        cells
            .command::<native::Prepare>(Address::Repository(id), app::mutation_identity()?, input)
            .await,
    )?;
    match result {
        native::Prepared::Applied(_) => Ok(Json(result)),
        native::Prepared::Conflict | native::Prepared::SourceConflict => Err(Error::Conflict),
    }
}

async fn certify(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<native::Certification>,
) -> app::Result<Json<native::Certified>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    repository(&server, id).await?;
    operator(&server, input.actor).await?;
    if input.source != resources::source(&server)? {
        return Err(Error::Conflict);
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::command_output(
        cells
            .command::<native::Certify>(Address::Repository(id), app::mutation_identity()?, input)
            .await,
    )?;
    match result {
        native::Certified::Ready => Ok(Json(result)),
        native::Certified::Incomplete | native::Certified::Conflict => Err(Error::Conflict),
    }
}
