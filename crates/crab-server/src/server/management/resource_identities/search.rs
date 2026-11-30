use super::*;
use crate::cells::repository::search::index::{
    GetSearchIndexStatus, RebuildIndex, RebuildSearchInput, RebuildSearchOutcome, SearchIndexStatus,
};
use axum::extract::Path;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/internal/identities/repositories/{repository}/discussion-index",
        get(status).post(rebuild),
    )
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
) -> app::Result<Json<SearchIndexStatus>> {
    repository(&server, id).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<GetSearchIndexStatus>(Address::Repository(id), None, ())
            .await,
    )?))
}

async fn rebuild(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<RebuildSearchInput>,
) -> app::Result<Json<SearchIndexStatus>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    repository(&server, id).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    // The ordinary native gate requires prepared actors and watches before
    // rebuilding derived identities, including for restorable deleted Cells.
    match app::command_output(
        cells
            .command::<RebuildIndex>(Address::Repository(id), app::mutation_identity()?, input)
            .await,
    )? {
        RebuildSearchOutcome::Progress { status } => Ok(Json(status)),
        RebuildSearchOutcome::Conflict { .. } => Err(Error::Conflict),
    }
}
