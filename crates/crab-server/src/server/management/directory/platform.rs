use super::*;
use crate::{
    auth::connections::{ClientConfig, Draft, validate_draft},
    cells::directory::connections::platform,
};
use axum::extract::{Path, Query};
use serde::Deserialize;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/directory/platform-connections/{connection}",
            get(read).put(write),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/import",
            post(import),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/audit",
            get(audit),
        )
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    actor: Uuid,
    expected_version: u64,
    name: String,
    client: ClientConfig,
    reason: String,
}

async fn write(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Json(input): Json<Input>,
) -> app::Result<Json<Draft>> {
    let change = platform::Change {
        actor: input.actor,
        connection,
        expected_version: input.expected_version,
        name: input.name,
        client: input.client,
        reason: input.reason,
    };
    save(&server, change).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    actor: Uuid,
    expected_version: u64,
    name: String,
    reason: String,
}

async fn import(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Json(input): Json<Import>,
) -> app::Result<Json<Draft>> {
    let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
    let client = auth
        .configured_client_for_import()
        .map_err(|source| app::Error::IdentityAuthority(Box::new(source)))?;
    let change = platform::Change {
        actor: input.actor,
        connection,
        expected_version: input.expected_version,
        name: input.name,
        client,
        reason: input.reason,
    };
    save(&server, change).await
}

async fn save(server: &Server, change: platform::Change) -> app::Result<Json<Draft>> {
    validate_draft(&change.name, &change.client).map_err(app::Error::Invalid)?;
    let _permit = super::super::admit(server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let outcome = app::command_output(
        cells
            .command::<platform::SetDraft>(Address::Directory, app::mutation_identity()?, change)
            .await,
    )?;
    match outcome {
        platform::Outcome::Applied(draft) => Ok(Json(draft)),
        platform::Outcome::Conflict => Err(app::Error::Conflict),
    }
}

async fn read(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
) -> app::Result<Json<Draft>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(
        app::query_output(
            cells
                .query::<platform::GetDraft>(Address::Directory, None, connection)
                .await,
        )?
        .ok_or(app::Error::NotFound)?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<u64>,
}

async fn audit(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Query(page): Query<Page>,
) -> app::Result<Json<platform::AuditPage>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<platform::GetDraft>(Address::Directory, None, connection)
            .await,
    )?
    .ok_or(app::Error::NotFound)?;
    Ok(Json(app::query_output(
        cells
            .query::<platform::ReadAudit>(
                Address::Directory,
                None,
                platform::AuditQuery {
                    connection,
                    after: page.after,
                },
            )
            .await,
    )?))
}
