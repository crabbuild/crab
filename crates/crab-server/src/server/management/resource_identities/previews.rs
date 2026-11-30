use super::*;
use crate::repository::publication_previews::preparation as native;
use axum::extract::Path;
use serde::Deserialize;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/internal/identities/repositories/{repository}/publication-previews",
        get(status).post(inspect).put(certify),
    )
}

async fn layout(
    server: &Server,
    id: Uuid,
) -> app::Result<crab_storage::StoreLayout<crab_storage::Store>> {
    let record = repository(server, id).await?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let root = catalog.root();
    Ok(root.repository_layout(root.repository_prefix(&record.prefix)?))
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
) -> app::Result<Json<Option<native::Certificate>>> {
    let layout = layout(&server, id).await?;
    Ok(Json(native::status(layout.store(), &layout, id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    after: Option<String>,
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(query): Json<Query>,
) -> app::Result<Json<native::Frame>> {
    let _permit = super::super::admit(&server)?;
    let layout = layout(&server, id).await?;
    Ok(Json(
        native::inspect(
            layout.store(),
            &layout,
            id,
            query.after.as_deref(),
            &server.cancellation,
        )
        .await?,
    ))
}

async fn certify(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<native::Certify>,
) -> app::Result<Json<native::Certificate>> {
    let _permit = super::super::admit(&server)?;
    let _guard = server.preparation.resource_maintenance(&server).await?;
    match input.operator.authority {
        ActorAuthority::Account { account } => operator(&server, account).await?,
        ActorAuthority::Local if server.auth.is_none() => {}
        _ => {
            return Err(Error::Invalid(
                "Publication preparation requires a registered human or explicit local operator",
            ));
        }
    }
    let layout = layout(&server, id).await?;
    Ok(Json(
        native::certify(layout.store(), &layout, id, input, &server.cancellation).await?,
    ))
}
