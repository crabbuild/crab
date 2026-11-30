use super::*;
use crate::server::management::IdentityError;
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
) -> std::result::Result<Json<crate::auth::connections::management::StartedTest>, IdentityError> {
    let _permit = super::super::admit(&server)?;
    let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
    // Private control-plane conflicts retain canonical authentication statuses;
    // resource admission keeps its separate dependency-outage mapping.
    auth.start_connection_test(connection, input)
        .await
        .map(Json)
        .map_err(IdentityError::from)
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
) -> std::result::Result<Json<platform::lifecycle::State>, IdentityError> {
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
    .map_err(IdentityError::from)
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

    #[tokio::test(flavor = "multi_thread")]
    async fn private_connection_conflicts_keep_auth_status_without_provider_exchange_or_native_changes()
     {
        use crate::cells::{Address, directory::GetDirectoryRevision, tenant};
        use std::sync::atomic::Ordering;

        let h = Harness::new(false).await;
        let actor = h.account_id("alice-id").await;
        let bob = h.account_id("bob-id").await;
        let initial = h.initial_connection().await;
        let tenant = Uuid::now_v7();
        let (status, created) = request(&h.server, "POST", &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"name":"Conflict diagnostics"})).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let connection = Uuid::now_v7();
        let tenant_path = format!("/internal/tenants/{tenant}/connections/{connection}");
        let platform_path = format!(
            "/internal/directory/platform-connections/{}",
            initial.connection
        );
        let (status, draft) = request(&h.server, "PUT", &tenant_path,
            json!({"actor":actor,"expected_version":0,"name":"Tenant test","client":crate::tests::http::distinct_application(initial.evidence.client)})).await;
        assert_eq!(status, StatusCode::OK, "{draft}");
        let cells = h.server.cells().unwrap();
        let directory_before = cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output;
        let tenant_before = cells
            .query::<tenant::Get>(Address::Tenant(tenant), None, tenant::Caller { actor })
            .await
            .unwrap()
            .output;
        let provider_before = (
            h.provider.exchanges.load(Ordering::SeqCst),
            h.provider.metadata_requests.load(Ordering::SeqCst),
            h.provider.jwks_requests.load(Ordering::SeqCst),
        );
        for (path, view, draft_version) in [
            (
                &platform_path,
                format!("{platform_path}/lifecycle"),
                initial.draft_version,
            ),
            (
                &tenant_path,
                format!("{tenant_path}/qualification?actor={actor}"),
                1,
            ),
        ] {
            let (status, before) = request(&h.server, "GET", &view, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{before}");
            let version = before["version"].as_u64().unwrap();
            for (expected_version, expected_draft_version) in
                [(version + 1, draft_version), (version, draft_version + 1)]
            {
                let (status, rejected) = request(&h.server, "POST", &format!("{path}/test"),
                    json!({"actor":actor,"expected_version":expected_version,"expected_draft_version":expected_draft_version,
                        "reason":"Refuse a stale captured provider configuration"})).await;
                assert_eq!(status, StatusCode::CONFLICT, "{path}: {rejected}");
                assert_eq!(rejected["error"]["code"], "account_changed");
            }
            if path == &platform_path {
                let (status, rejected) = request(&h.server, "POST", &format!("{path}/activate"),
                    json!({"actor":actor,"expected_version":version + 1,"test":initial.test,"reason":"Do not activate a stale receipt"})).await;
                assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
                assert_eq!(rejected["error"]["code"], "account_changed");
            }
            let (status, after) = request(&h.server, "GET", &view, Value::Null).await;
            assert_eq!((status, after), (StatusCode::OK, before));
        }
        let (status, rejected) = request(&h.server, "POST", &format!("{tenant_path}/test"),
            json!({"actor":bob,"expected_version":1,"expected_draft_version":1,"reason":"Current administrator is mandatory"})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{rejected}");
        assert_eq!(rejected["error"]["code"], "permission_required");
        let (status, unavailable) = request(&h.server, "POST", &format!("/internal/directory/platform-connections/{}/test", Uuid::now_v7()),
            json!({"actor":actor,"expected_version":0,"expected_draft_version":1,"reason":"Unknown connection must not appear as an outage"})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{unavailable}");
        assert_eq!(unavailable["error"]["code"], "not_enabled");
        assert_eq!(
            (
                h.provider.exchanges.load(Ordering::SeqCst),
                h.provider.metadata_requests.load(Ordering::SeqCst),
                h.provider.jwks_requests.load(Ordering::SeqCst)
            ),
            provider_before
        );
        assert_eq!(
            cells
                .query::<GetDirectoryRevision>(Address::Directory, None, ())
                .await
                .unwrap()
                .output,
            directory_before
        );
        assert_eq!(
            cells
                .query::<tenant::Get>(Address::Tenant(tenant), None, tenant::Caller { actor })
                .await
                .unwrap()
                .output,
            tenant_before
        );
        h.close().await;
    }
}
