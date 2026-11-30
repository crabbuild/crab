use super::*;
use crate::{
    cells::organization::{DepartureMember, DepartureMode},
    server::organization_membership::depart,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/organizations/{id}/members/conversion",
            axum::routing::post(convert),
        )
        .route(
            "/api/organizations/{id}/members/removal",
            axum::routing::post(remove),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    members: Vec<DepartureMember>,
}

async fn convert(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(organization): Path<Uuid>,
    Json(input): Json<Selection>,
) -> Result<Json<Value>> {
    let members = depart(
        &server,
        principal,
        organization,
        input.members,
        DepartureMode::Convert,
    )
    .await?;
    Ok(Json(json!({"converted": members.len()})))
}

async fn remove(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(organization): Path<Uuid>,
    Json(input): Json<Selection>,
) -> Result<Json<Value>> {
    let members = depart(
        &server,
        principal,
        organization,
        input.members,
        DepartureMode::Remove,
    )
    .await?;
    Ok(Json(json!({"removed": members.len()})))
}
