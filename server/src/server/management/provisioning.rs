use super::*;
use crate::{app, auth::scim};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route("/internal/provisioning", get(status).post(prepare))
}

async fn status(
    State(server): State<Arc<Server>>,
) -> app::Result<Json<scim::IssuerPreparationStatus>> {
    let _permit = super::admit(&server)?;
    Ok(Json(scim::issuer_preparation_status(&server).await?))
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Json(input): Json<scim::PrepareIssuer>,
) -> app::Result<Json<scim::IssuerPreparationStatus>> {
    let _permit = super::admit(&server)?;
    Ok(Json(scim::prepare_issuer(&server, input).await?))
}
