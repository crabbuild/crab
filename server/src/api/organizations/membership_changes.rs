use super::*;
use crate::{
    cells::organization::{DepartureMember, DepartureMode},
    server::organization_membership::depart,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/organizations/{id}/members/{member}/sources",
            get(sources),
        )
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

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OrganizationMemberSources"))]
pub(in crate::api) struct Sources {
    manual: bool,
    removed_version: Option<u64>,
    sources: Vec<crate::cells::organization::membership::Source>,
    revision: u64,
    next: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceParameters {
    after: Option<String>,
}

async fn sources(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((organization, member)): Path<(Uuid, Uuid)>,
    Query(parameters): Query<SourceParameters>,
) -> Result<Json<Sources>> {
    use crate::cells::organization::membership;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let actor = actor(&server, &principal).await?;
    let after = parameters
        .after
        .map(|value| {
            if value.len() > 4096 {
                return Err(Error::Invalid("Membership source cursor is invalid"));
            }
            let bytes = URL_SAFE_NO_PAD
                .decode(value)
                .map_err(|_| Error::Invalid("Membership source cursor is invalid"))?;
            serde_json::from_slice(&bytes)
                .map_err(|_| Error::Invalid("Membership source cursor is invalid"))
        })
        .transpose()?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let page = cells
        .query::<membership::InspectSources>(
            target(organization)?,
            None,
            membership::SourceQuery {
                actor,
                member,
                after,
            },
        )
        .await
        .map_err(read_error)?
        .output;
    app::account(&principal)?;
    let membership::SourcePage::Page(page) = page else {
        return Err(Error::PageChanged);
    };
    let next = page
        .next
        .map(|cursor| serde_json::to_vec(&cursor).map(|bytes| URL_SAFE_NO_PAD.encode(bytes)))
        .transpose()?;
    Ok(Json(Sources {
        manual: page.manual,
        removed_version: page.removed_version,
        sources: page.sources,
        revision: page.revision,
        next,
    }))
}
