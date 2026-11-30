use super::*;
use crate::cells::tenant::credentials::{personal, policy};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/tenants/{id}/personal-credential-policy",
            get(policy).put(set_policy),
        )
        .route(
            "/internal/tenants/{id}/accounts/{account}/credential-authorizations",
            get(list),
        )
        .route(
            "/internal/tenants/{id}/accounts/{account}/credential-authorizations/requests/{request}",
            get(result),
        )
        .route(
            "/internal/tenants/{id}/credential-authorizations/{authorization}/revoke",
            post(revoke),
        )
}

async fn policy(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Query(input): Query<Caller>,
) -> Result<Json<Option<policy::Policy>>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<policy::GetPersonalPolicy>(Address::Tenant(id), None, input)
            .await,
    )?))
}

async fn set_policy(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<policy::SetPolicyInput>,
) -> Result<Json<policy::Policy>> {
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let output = app::command_output(
        cells
            .command::<policy::SetPersonalPolicy>(
                Address::Tenant(id),
                app::mutation_identity()?,
                input,
            )
            .await,
    )?;
    changed(output).map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    actor: Uuid,
    after: Option<Uuid>,
}

async fn administrator(cells: &crate::cells::CellClient, id: Uuid, actor: Uuid) -> Result<()> {
    app::query_output(
        cells
            .query::<tenant::Get>(Address::Tenant(id), None, Caller { actor })
            .await,
    )?
    .ok_or(Error::NotFound)?;
    Ok(())
}

async fn list(
    State(server): State<Arc<Server>>,
    Path((id, account)): Path<(Uuid, Uuid)>,
    Query(input): Query<PageQuery>,
) -> Result<Json<personal::Page>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    administrator(&cells, id, input.actor).await?;
    let output = app::query_output(
        cells
            .query::<personal::ListCredentialAuthorizations>(
                Address::Tenant(id),
                None,
                personal::ListQuery {
                    actor: input.actor,
                    account,
                    after: input.after,
                },
            )
            .await,
    )?;
    // Native own-history reads intentionally permit an inactive owner. Private
    // inspection instead requires current administration at disclosure too.
    administrator(&cells, id, input.actor).await?;
    Ok(Json(output))
}

async fn result(
    State(server): State<Arc<Server>>,
    Path((id, account, request)): Path<(Uuid, Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<Option<personal::Summary>>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    administrator(&cells, id, input.actor).await?;
    let output = app::query_output(
        cells
            .query::<personal::GetCredentialAuthorizationResult>(
                Address::Tenant(id),
                None,
                personal::ResultQuery {
                    actor: input.actor,
                    account,
                    request,
                },
            )
            .await,
    )?;
    administrator(&cells, id, input.actor).await?;
    Ok(Json(output))
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Path((id, authorization)): Path<(Uuid, Uuid)>,
    Json(input): Json<personal::AdministratorRevokeInput>,
) -> Result<Json<personal::Revocation>> {
    if input.authorization != authorization {
        return Err(Error::Invalid(
            "Authorization ID must match the request path",
        ));
    }
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    // The administrator-only native operation repeats supplied operator pins
    // before replay, so the own-account removal exception cannot revive them.
    let output = app::command_output(
        cells
            .command::<personal::RevokeCredentialAuthorizationAsAdministrator>(
                Address::Tenant(id),
                app::mutation_identity()?,
                input,
            )
            .await,
    )?;
    changed(output).map(Json)
}

#[cfg(test)]
mod tests;
