use super::*;
use crate::{
    auth::connections::management::StartTest,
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
        .route(
            "/internal/directory/platform-connections/{connection}/test",
            post(test_connection),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/activate",
            post(activate),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/disable",
            post(disable),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/lifecycle",
            get(lifecycle),
        )
        .route(
            "/internal/directory/platform-connections/{connection}/lifecycle/audit",
            get(lifecycle_audit),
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
    let client = auth.original_client().clone();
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
    let previous = app::query_output(
        cells
            .query::<platform::GetDraft>(Address::Directory, None, change.connection)
            .await,
    )?;
    if let Some(previous) = previous.filter(|draft| draft.version == change.expected_version) {
        // Private metadata reads are already installation-authorized. The native
        // revision-bound update repeats this check after any concurrent change.
        change
            .client
            .validate_replacement(&previous.client)
            .map_err(app::Error::Invalid)?;
    }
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

async fn test_connection(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Json(input): Json<StartTest>,
) -> app::Result<Json<crate::auth::connections::management::StartedTest>> {
    let _permit = super::super::admit(&server)?;
    let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
    auth.start_connection_test(connection, input)
        .await
        .map(Json)
        .map_err(|source| app::Error::IdentityAuthority(Box::new(source)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivateInput {
    actor: Uuid,
    expected_version: u64,
    test: Uuid,
    reason: String,
}
async fn activate(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Json(input): Json<ActivateInput>,
) -> app::Result<Json<platform::lifecycle::State>> {
    let _permit = super::super::admit(&server)?;
    let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
    auth.activate_connection(platform::lifecycle::ActivateInput {
        actor: input.actor,
        connection,
        expected_version: input.expected_version,
        test: input.test,
        reason: input.reason,
    })
    .await
    .map(Json)
    .map_err(|source| app::Error::IdentityAuthority(Box::new(source)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisableInput {
    actor: Uuid,
    expected_version: u64,
    reason: String,
}
async fn disable(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Json(input): Json<DisableInput>,
) -> app::Result<Json<platform::lifecycle::State>> {
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let outcome = app::command_output(
        cells
            .command::<platform::lifecycle::Disable>(
                Address::Directory,
                app::mutation_identity()?,
                platform::lifecycle::DisableInput {
                    actor: input.actor,
                    connection,
                    expected_version: input.expected_version,
                    reason: input.reason,
                },
            )
            .await,
    )?;
    match outcome {
        platform::lifecycle::Outcome::Applied(state) => Ok(Json(state)),
        _ => Err(app::Error::Conflict),
    }
}

async fn lifecycle(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
) -> app::Result<Json<platform::lifecycle::State>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<platform::GetDraft>(Address::Directory, None, connection)
            .await,
    )?
    .ok_or(app::Error::NotFound)?;
    let state = app::query_output(
        cells
            .query::<platform::lifecycle::GetLifecycle>(Address::Directory, None, connection)
            .await,
    )?;
    Ok(Json(state.unwrap_or_default()))
}

async fn lifecycle_audit(
    State(server): State<Arc<Server>>,
    Path(connection): Path<Uuid>,
    Query(page): Query<Page>,
) -> app::Result<Json<platform::lifecycle::AuditPage>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<platform::lifecycle::ReadLifecycleAudit>(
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

#[cfg(test)]
mod protocol_tests {
    use crate::tests::http::{Harness, management::request};
    use axum::http::StatusCode;
    use serde_json::{Value, json};
    use uuid::Uuid;

    #[tokio::test(flavor = "multi_thread")]
    async fn private_protocol_replacement_returns_a_new_connection_diagnostic_without_changing_either_owner()
     {
        let h = Harness::new(false).await;
        let actor = h.account_id("alice-id").await;
        let tenant = Uuid::now_v7();
        let (status, _) = request(&h.server, "POST", &format!("/internal/tenants/{tenant}"), json!({"owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Draft administration"})).await;
        assert_eq!(status, StatusCode::OK);
        for tenant_owned in [false, true] {
            let connection = Uuid::now_v7();
            let path = if tenant_owned {
                format!("/internal/tenants/{tenant}/connections/{connection}")
            } else {
                format!("/internal/directory/platform-connections/{connection}")
            };
            let mut input = json!({"actor":actor,"expected_version":0,"name":"Fixed protocol","client":{"protocol":"oidc","issuer":"https://identity.test","client_id":"browser","client_secret_file":null}});
            if !tenant_owned {
                input["reason"] = json!("Review the exact provider registration");
            }
            let (status, created) = request(&h.server, "PUT", &path, input.clone()).await;
            assert_eq!(status, StatusCode::OK, "{created}");
            input["expected_version"] = json!(1);
            input["client"] = json!({"protocol":"github","issuer":"https://identity.test","client_id":"browser","client_secret_file":"/run/secrets/provider"});
            if tenant_owned {
                let mut foreign = input.clone();
                foreign["actor"] = json!(h.account_id("bob-id").await);
                assert_eq!(
                    request(&h.server, "PUT", &path, foreign).await.0,
                    StatusCode::FORBIDDEN
                );
            }
            let (status, refused) = request(&h.server, "PUT", &path, input).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert_eq!(
                refused["error"]["message"],
                "Connection protocol is immutable; create a new connection UUID to change it"
            );
            let read = if tenant_owned {
                format!("{path}?actor={actor}")
            } else {
                path
            };
            let (status, current) = request(&h.server, "GET", &read, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{current}");
            assert_eq!(current, created);
        }
        h.close().await;
    }
}
