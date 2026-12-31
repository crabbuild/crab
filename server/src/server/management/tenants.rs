use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{self, Error, Result},
    cells::{
        Address,
        directory::{AccountsExist, IdentityKey, RegisterAccounts},
        organization,
        tenant::{
            self, Account, AccountChange, AccountKey, AuditPage, AuditQuery, Caller, Change, Tenant,
        },
    },
    repository::settings::Authority,
    server::Server,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/tenants/{id}", post(bootstrap).get(status))
        .route(
            "/internal/tenants/{id}/accounts/{account}",
            get(account).put(set_account),
        )
        .route("/internal/tenants/{id}/approvals", put(set_approval))
        .route("/internal/tenants/{id}/sso", put(set_sso))
        .route("/internal/tenants/{id}/audit", get(audit))
        .route("/internal/tenants/{id}/availability", put(set_availability))
        .route(
            "/internal/tenants/{id}/organizations/{organization}",
            post(bind_organization).get(organization_binding),
        )
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
}

async fn set_sso(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<tenant::sso::ChangeInput>,
) -> Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    let auth = server
        .auth
        .as_ref()
        .ok_or(Error::Invalid("Sign-in is not configured"))?;
    if let tenant::sso::Operation::Provision {
        link: Some(link), ..
    } = &input.operation
    {
        let url = url::Url::parse(&link.identity.issuer)
            .map_err(|_| Error::Invalid("Invalid issuer URL"))?;
        crate::config::validate_identity_url(&url, auth.origin().starts_with("http://"))
            .map_err(|_| Error::Invalid("Invalid issuer URL"))?;
        if url.query().is_some() {
            return Err(Error::Invalid("Issuer URL must not contain a query"));
        }
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::command_output(
        cells
            .command::<tenant::sso::Update>(Address::Tenant(id), app::mutation_identity()?, input)
            .await,
    )?;
    Ok(Json(json!({"revision":settled(result).await?})))
}

async fn set_approval(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<tenant::approvals::Input>,
) -> Result<Json<tenant::approvals::Approval>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let outcome = app::command_output(
        cells
            .command::<tenant::approvals::Set>(
                Address::Tenant(id),
                app::mutation_identity()?,
                input,
            )
            .await,
    )?;
    Ok(Json(settled(outcome).await?))
}

async fn set_availability(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<tenant::availability::ChangeAvailability>,
) -> Result<Json<Tenant>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::command_output(
        cells
            .command::<tenant::availability::Set>(
                Address::Tenant(id),
                app::mutation_identity()?,
                input,
            )
            .await,
    )?;
    Ok(Json(settled(result).await?))
}

async fn organization_binding(
    State(server): State<Arc<Server>>,
    Path((id, organization)): Path<(Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<organization::tenant::Binding>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<tenant::Get>(Address::Tenant(id), None, input)
            .await,
    )?
    .ok_or(Error::NotFound)?;
    let binding = app::query_output(
        cells
            .query::<organization::tenant::GetBinding>(
                Address::Organization(organization),
                None,
                (),
            )
            .await,
    )?
    .filter(|binding| binding.tenant == id)
    .ok_or(Error::NotFound)?;
    Ok(Json(binding))
}

async fn bind_organization(
    State(server): State<Arc<Server>>,
    Path((id, organization)): Path<(Uuid, Uuid)>,
    Json(input): Json<Caller>,
) -> Result<Json<organization::tenant::Binding>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<tenant::Get>(Address::Tenant(id), None, input.clone())
            .await,
    )?
    .ok_or(Error::NotFound)?;
    let result = app::command_output(
        cells
            .command::<organization::tenant::Bind>(
                Address::Organization(organization),
                app::mutation_identity()?,
                organization::tenant::BindInput {
                    actor: input.actor,
                    tenant: id,
                },
            )
            .await,
    )?;
    match result {
        organization::ChangeOutcome::Applied(binding) => {
            // Pushes to its repositories now also need an active tenant account.
            Authority::settled().await;
            Ok(Json(binding))
        }
        organization::ChangeOutcome::Conflict => Err(Error::Conflict),
        _ => Err(Error::CellContract(
            "Organization tenant binding returned an invalid outcome",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapInput {
    owner: IdentityKey,
    name: String,
}

async fn bootstrap(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Json(input): Json<BootstrapInput>,
) -> Result<Json<Value>> {
    if id.is_nil() {
        return Err(Error::Invalid("Tenant ID is invalid"));
    }
    tenant::validate_name(&input.name).map_err(Error::Cell)?;
    input.owner.validate().map_err(Error::Cell)?;
    if server
        .auth
        .as_ref()
        .is_some_and(|auth| auth.issuer() != input.owner.issuer)
    {
        return Err(Error::Invalid(
            "First administrator must use the configured identity issuer",
        ));
    }
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    cells
        .initialize(Address::Directory)
        .await
        .map_err(Error::Cell)?;
    let registered = app::command_output(
        cells
            .command::<RegisterAccounts>(
                Address::Directory,
                app::mutation_identity()?,
                vec![input.owner],
            )
            .await,
    )?;
    let [actor] = registered.as_slice() else {
        return Err(Error::CellContract(
            "Account registration returned an invalid result count",
        ));
    };
    let target = Address::Tenant(id);
    cells.initialize(target).await.map_err(Error::Cell)?;
    let result = app::command_output(
        cells
            .command::<tenant::Bootstrap>(
                target,
                app::mutation_identity()?,
                tenant::BootstrapInput {
                    actor: *actor,
                    name: input.name,
                },
            )
            .await,
    )?;
    let tenant = changed(result)?;
    Ok(Json(json!({"tenant":tenant,"administrator":actor})))
}

async fn status(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Query(input): Query<Caller>,
) -> Result<Json<Tenant>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let tenant = app::query_output(
        cells
            .query::<tenant::Get>(Address::Tenant(id), None, input)
            .await,
    )?;
    Ok(Json(tenant.ok_or(Error::NotFound)?))
}

async fn account(
    State(server): State<Arc<Server>>,
    Path((id, account)): Path<(Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<Account>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let account = app::query_output(
        cells
            .query::<tenant::GetAccount>(
                Address::Tenant(id),
                None,
                AccountKey {
                    actor: input.actor,
                    account,
                },
            )
            .await,
    )?;
    Ok(Json(account.ok_or(Error::NotFound)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountInput {
    actor: Uuid,
    expected_version: u64,
    active: bool,
    administrator: bool,
}

async fn set_account(
    State(server): State<Arc<Server>>,
    Path((id, account)): Path<(Uuid, Uuid)>,
    Json(input): Json<AccountInput>,
) -> Result<Json<Account>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let exists = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await,
    )?;
    if exists.as_slice() != [true] {
        return Err(Error::Invalid(
            "Tenant account must be registered in the Directory",
        ));
    }
    let result = app::command_output(
        cells
            .command::<tenant::SetAccount>(
                Address::Tenant(id),
                app::mutation_identity()?,
                AccountChange {
                    actor: input.actor,
                    account,
                    expected_version: input.expected_version,
                    active: input.active,
                    administrator: input.administrator,
                },
            )
            .await,
    )?;
    Ok(Json(settled(result).await?))
}

/// Report a tenant change once no push can still commit without it.
async fn settled<T>(result: Change<T>) -> Result<T> {
    let value = changed(result)?;
    Authority::settled().await;
    Ok(value)
}

fn changed<T>(result: Change<T>) -> Result<T> {
    match result {
        Change::Applied(value) => Ok(value),
        Change::Conflict => Err(Error::Conflict),
        Change::LastAdministrator => Err(Error::Invalid(
            "The tenant must retain an active administrator",
        )),
    }
}

async fn audit(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Query(input): Query<AuditQuery>,
) -> Result<Json<AuditPage>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<tenant::ListAudit>(Address::Tenant(id), None, input)
            .await,
    )?))
}

#[cfg(test)]
#[path = "tenants_tests.rs"]
mod tests;
