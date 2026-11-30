use super::*;
use crate::cells::{
    directory::{
        connections::{GetConnectionOwner, Owner, platform},
        identities::{self, OperatorChange, OperatorSetBinding, Outcome},
    },
    tenant::connections::{DraftKey, GetDraft},
};
use axum::extract::{Path, Query};
use serde::Deserialize;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/directory/identity-bindings", post(write))
        .route("/internal/directory/identity-bindings/lookup", post(lookup))
        .route("/internal/directory/identity-bindings/{binding}", get(read))
        .route(
            "/internal/directory/identity-bindings/{binding}/audit",
            get(audit),
        )
        .route(
            "/internal/directory/accounts/{account}/identity-bindings",
            get(list),
        )
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
}

async fn lookup(
    State(server): State<Arc<Server>>,
    Json(identity): Json<identities::Identity>,
) -> app::Result<Json<Option<identities::Binding>>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<identities::LookupIdentity>(Address::Directory, None, identity)
            .await,
    )?))
}

async fn write(
    State(server): State<Arc<Server>>,
    Json(input): Json<OperatorChange>,
) -> app::Result<Json<identities::Binding>> {
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let owner = app::query_output(
        cells
            .query::<GetConnectionOwner>(Address::Directory, None, input.identity.connection)
            .await,
    )?
    .ok_or(app::Error::NotFound)?;
    let connection = input.identity.connection;
    let draft = match owner {
        Owner::Platform => app::query_output(
            cells
                .query::<platform::GetDraft>(Address::Directory, None, connection)
                .await,
        )?,
        Owner::Tenant { tenant } => app::query_output(
            cells
                .query::<GetDraft>(
                    Address::Tenant(tenant),
                    None,
                    DraftKey {
                        actor: input.actor,
                        connection,
                    },
                )
                .await,
        )?,
    }
    .ok_or(app::Error::NotFound)?;
    if draft.version != input.connection_version {
        return Err(app::Error::Conflict);
    }
    if draft.client.issuer() != input.identity.identity.issuer {
        return Err(app::Error::Invalid(
            "Identity issuer must match the connection configuration exactly",
        ));
    }
    // This is an explicit private operator mapping, not evidence of a browser
    // login or permission for a tenant IdP to claim a platform account.
    let result = app::command_output(
        cells
            .command::<OperatorSetBinding>(Address::Directory, app::mutation_identity()?, input)
            .await,
    )?;
    match result {
        Outcome::Applied(binding) => Ok(Json(binding)),
        Outcome::Conflict => Err(app::Error::Conflict),
        Outcome::UnknownAccount => Err(app::Error::Invalid(
            "Register the target account before binding its identity",
        )),
        Outcome::UnknownConnection => Err(app::Error::NotFound),
    }
}

async fn read(
    State(server): State<Arc<Server>>,
    Path(binding): Path<Uuid>,
) -> app::Result<Json<identities::Binding>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(
        app::query_output(
            cells
                .query::<identities::GetBinding>(Address::Directory, None, binding)
                .await,
        )?
        .ok_or(app::Error::NotFound)?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<Uuid>,
}

async fn list(
    State(server): State<Arc<Server>>,
    Path(account): Path<Uuid>,
    Query(page): Query<Page>,
) -> app::Result<Json<identities::AccountPage>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<identities::ListAccountBindings>(
                Address::Directory,
                None,
                identities::AccountQuery {
                    account,
                    after: page.after,
                },
            )
            .await,
    )?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditPage {
    after: Option<u64>,
}

async fn audit(
    State(server): State<Arc<Server>>,
    Path(binding): Path<Uuid>,
    Query(page): Query<AuditPage>,
) -> app::Result<Json<identities::AuditPage>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<identities::GetBinding>(Address::Directory, None, binding)
            .await,
    )?
    .ok_or(app::Error::NotFound)?;
    Ok(Json(app::query_output(
        cells
            .query::<identities::ReadAudit>(
                Address::Directory,
                None,
                identities::AuditQuery {
                    binding,
                    after: page.after,
                },
            )
            .await,
    )?))
}
