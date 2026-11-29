use super::*;
use crate::cells::directory::identities::preparation;
use serde::Deserialize;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/directory/identity-preparation",
            get(status).post(prepare),
        )
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
}

async fn status(
    State(server): State<Arc<Server>>,
) -> app::Result<Json<Option<preparation::Progress>>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<preparation::Status>(Address::Directory, None, ())
            .await,
    )?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    actor: Uuid,
    connection: Uuid,
    connection_version: u64,
    reason: String,
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<Input>,
) -> app::Result<Json<preparation::Progress>> {
    let _permit = super::super::admit(&server)?;
    let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
    let client = auth
        .configured_client_for_import()
        .map_err(|source| app::Error::IdentityAuthority(Box::new(source)))?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let result = app::command_output(
        cells
            .command::<preparation::Prepare>(
                Address::Directory,
                app::mutation_identity()?,
                preparation::Input {
                    actor: input.actor,
                    connection: input.connection,
                    connection_version: input.connection_version,
                    client,
                    reason: input.reason,
                },
            )
            .await,
    )?;
    match result {
        preparation::Outcome::Applied(progress) => Ok(Json(*progress)),
        preparation::Outcome::UnknownConnection => Err(app::Error::NotFound),
        preparation::Outcome::SourceMismatch => Err(app::Error::Invalid(
            "Preparation requires the exact configured source client and current draft version",
        )),
        preparation::Outcome::SourceConflict => Err(app::Error::Conflict),
        preparation::Outcome::BindingConflict => Err(app::Error::Invalid(
            "Retained identity conflicts with a prepared binding; resolve it explicitly",
        )),
    }
}
