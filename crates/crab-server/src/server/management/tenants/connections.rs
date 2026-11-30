use super::*;
use crate::server::management::IdentityError;
use crate::{
    auth::connections::{ClientConfig, Draft, validate_draft},
    cells::{
        directory::connections::{
            ClaimConnection, ClaimOutcome, ConnectionClaim, GetConnectionOwner, Owner,
        },
        tenant::connections::{ChangeDraft, DraftKey, GetDraft, SetDraft, qualification},
    },
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/tenants/{id}/connections/{connection}",
            get(read).put(write),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/test",
            post(test_connection),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/qualification",
            get(qualification_status),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/tests/{test}",
            get(test_receipt),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    actor: Uuid,
    expected_version: u64,
    name: String,
    client: ClientConfig,
}

async fn write(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Json(input): Json<Input>,
) -> Result<Json<Draft>> {
    if connection.is_nil() {
        return Err(Error::Invalid("Connection ID must not be nil"));
    }
    validate_draft(&input.name, &input.client).map_err(Error::Invalid)?;
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<tenant::Get>(Address::Tenant(id), None, Caller { actor: input.actor })
            .await,
    )?
    .ok_or(Error::NotFound)?;
    let previous = app::query_output(
        cells
            .query::<GetDraft>(
                Address::Tenant(id),
                None,
                DraftKey {
                    actor: input.actor,
                    connection,
                },
            )
            .await,
    )?;
    if let Some(previous) = previous.filter(|draft| draft.version == input.expected_version) {
        // Current Tenant administration was checked before this read; native
        // draft CAS remains the final authority if another writer intervenes.
        input
            .client
            .validate_replacement(&previous.client)
            .map_err(Error::Invalid)?;
    }
    let claimed = app::command_output(
        cells
            .command::<ClaimConnection>(
                Address::Directory,
                app::mutation_identity()?,
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant { tenant: id },
                },
            )
            .await,
    )?;
    if claimed == ClaimOutcome::Conflict {
        return Err(Error::Conflict);
    }
    // Ownership reservation and draft update are restartable separate commands.
    // Tenant rechecks current administration before updating/replaying the draft.
    let result = app::command_output(
        cells
            .command::<SetDraft>(
                Address::Tenant(id),
                app::mutation_identity()?,
                ChangeDraft {
                    actor: input.actor,
                    connection,
                    expected_version: input.expected_version,
                    name: input.name,
                    client: input.client,
                },
            )
            .await,
    )?;
    Ok(Json(changed(result)?))
}

async fn read(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<Draft>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let draft = app::query_output(
        cells
            .query::<GetDraft>(
                Address::Tenant(id),
                None,
                DraftKey {
                    actor: input.actor,
                    connection,
                },
            )
            .await,
    )?
    .ok_or(Error::NotFound)?;
    verify_owner(&cells, id, connection).await?;
    Ok(Json(draft))
}

async fn test_connection(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Json(input): Json<crate::auth::connections::management::StartTest>,
) -> std::result::Result<Json<crate::auth::connections::management::StartedTest>, IdentityError> {
    let _permit = super::super::admit(&server)?;
    // Return native authorization errors before provider IO; the captured
    // operator version is rechecked again when publishing and completing flow.
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<qualification::GetTestCandidate>(
                Address::Tenant(id),
                None,
                DraftKey {
                    actor: input.actor,
                    connection,
                },
            )
            .await,
    )?
    .ok_or(Error::NotFound)?;
    let auth = server.auth.as_ref().ok_or(Error::NotFound)?;
    auth.start_tenant_connection_test(id, connection, input)
        .await
        .map(Json)
        .map_err(IdentityError::from)
}

async fn qualification_status(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<qualification::Status>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let status = app::query_output(
        cells
            .query::<qualification::GetStatus>(
                Address::Tenant(id),
                None,
                DraftKey {
                    actor: input.actor,
                    connection,
                },
            )
            .await,
    )?
    .ok_or(Error::NotFound)?;
    verify_owner(&cells, id, connection).await?;
    Ok(Json(status))
}

async fn test_receipt(
    State(server): State<Arc<Server>>,
    Path((id, connection, test)): Path<(Uuid, Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<Value>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let receipt = app::query_output(
        cells
            .query::<qualification::GetTestReceipt>(
                Address::Tenant(id),
                None,
                qualification::TestKey {
                    actor: input.actor,
                    connection,
                    test,
                },
            )
            .await,
    )?
    .ok_or(Error::NotFound)?;
    verify_owner(&cells, id, connection).await?;
    // Private evidence never needs the IdP subject, secret path or keyed
    // verification witness. Keep the operator's earned revision and audit facts.
    Ok(Json(json!({
        "id": receipt.id,
        "tenant": receipt.tenant,
        "connection": receipt.draft.id,
        "draft_version": receipt.draft.version,
        "actor": receipt.actor,
        "reason": receipt.reason,
        "created_at_ms": receipt.created_at_ms,
        "status": receipt.status,
    })))
}

pub(super) async fn verify_owner(
    cells: &crate::cells::CellClient,
    id: Uuid,
    connection: Uuid,
) -> Result<()> {
    let owner = app::query_output(
        cells
            .query::<GetConnectionOwner>(Address::Directory, None, connection)
            .await,
    )?;
    if owner != Some(Owner::Tenant { tenant: id }) {
        return Err(Error::CellContract(
            "Connection draft and Directory ownership disagree",
        ));
    }
    Ok(())
}
