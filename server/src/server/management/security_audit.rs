use crate::{
    app,
    cells::{Address, directory::security_audit as audit},
    server::{Server, security_audit},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/internal/security-audit", get(status).post(prepare))
        .route("/internal/security-audit/export", post(export))
        .route(
            "/internal/accounts/security-audit",
            get(accounts_status).post(accounts_prepare),
        )
        .route(
            "/internal/accounts/security-audit/reconcile",
            post(reconcile),
        )
        .route(
            "/internal/accounts/credentials",
            get(credentials_status).post(credentials_prepare),
        )
        .route(
            "/internal/security-audit/repositories/{id}",
            get(deploy_status).post(deploy_prepare),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
}

async fn status(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let status = cells
        .query::<audit::GetStatus>(Address::Directory, None, ())
        .await
        .map_err(app::Error::Cell)?
        .output;
    Ok(Json(serde_json::to_value(status)?))
}

async fn prepare(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let status = app::command_output(
        cells
            .command::<audit::Prepare>(Address::Directory, app::mutation_identity()?, ())
            .await,
    )?;
    Ok(Json(serde_json::to_value(status)?))
}

async fn export(
    State(server): State<Arc<Server>>,
    Json(input): Json<audit::PageInput>,
) -> app::Result<Json<audit::Page>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let page = cells
        .query::<audit::Export>(Address::Directory, None, input)
        .await
        .map_err(app::Error::Cell)?
        .output;
    Ok(Json(page))
}

async fn accounts_status(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let auth = server
        .auth
        .as_ref()
        .ok_or(app::Error::Invalid("Sign-in is not configured"))?;
    Ok(Json(serde_json::to_value(
        auth.account_audit_preparation()
            .await
            .map_err(|error| app::Error::IdentityAuthority(Box::new(error)))?,
    )?))
}

async fn accounts_prepare(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    if !matches!(
        cells
            .query::<audit::GetStatus>(Address::Directory, None, ())
            .await
            .map_err(app::Error::Cell)?
            .output,
        audit::Status::Ready { .. }
    ) {
        return Err(app::Error::Invalid("Prepare the security audit sink first"));
    }
    let auth = server
        .auth
        .as_ref()
        .ok_or(app::Error::Invalid("Sign-in is not configured"))?;
    Ok(Json(serde_json::to_value(
        auth.prepare_account_audit()
            .await
            .map_err(|error| app::Error::IdentityAuthority(Box::new(error)))?,
    )?))
}

async fn credentials_status(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let auth = server
        .auth
        .as_ref()
        .ok_or(app::Error::Invalid("Sign-in is not configured"))?;
    Ok(Json(serde_json::to_value(
        auth.credential_preparation()
            .await
            .map_err(|error| app::Error::IdentityAuthority(Box::new(error)))?,
    )?))
}

async fn credentials_prepare(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    if !matches!(
        cells
            .query::<audit::GetStatus>(Address::Directory, None, ())
            .await
            .map_err(app::Error::Cell)?
            .output,
        audit::Status::Ready { .. }
    ) {
        return Err(app::Error::Invalid("Prepare the security audit sink first"));
    }
    let auth = server
        .auth
        .as_ref()
        .ok_or(app::Error::Invalid("Sign-in is not configured"))?;
    match auth.prepare_credentials().await {
        Ok(state) => Ok(Json(serde_json::to_value(state)?)),
        Err(crate::auth::AuthError::CredentialPreparationIssue(problem)) => Ok(Json(
            json!({"state":"blocked", "reason":problem.reason, "family":problem.family, "credential_id":problem.id}),
        )),
        Err(error) => Err(app::Error::IdentityAuthority(Box::new(error))),
    }
}

async fn reconcile(State(server): State<Arc<Server>>) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    Ok(Json(
        json!({"progress":security_audit::reconcile(&server, security_audit::Trigger::Manual).await?}),
    ))
}

async fn deploy_target(server: &Server, id: uuid::Uuid) -> app::Result<()> {
    if id.is_nil() {
        return Err(app::Error::NotFound);
    }
    let (document, _) = server
        .catalog()
        .ok_or(app::Error::NotFound)?
        .load_snapshot()
        .await
        .map_err(app::repository_access_error)?;
    if !document
        .repositories
        .iter()
        .chain(document.deleted_repositories.iter().map(|r| &r.repository))
        .any(|r| {
            r.id == id && r.application == crate::catalog::RepositoryApplicationState::CellReady
        })
    {
        return Err(app::Error::NotFound);
    }
    Ok(())
}

async fn deploy_status(
    State(server): State<Arc<Server>>,
    Path(id): Path<uuid::Uuid>,
) -> app::Result<Json<Value>> {
    deploy_target(&server, id).await?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(serde_json::to_value(app::query_output(
        cells
            .query::<crate::cells::repository::deploy_tokens::GetAuditStatus>(
                Address::Repository(id),
                None,
                (),
            )
            .await,
    )?)?))
}

async fn deploy_prepare(
    State(server): State<Arc<Server>>,
    Path(id): Path<uuid::Uuid>,
) -> app::Result<Json<Value>> {
    let _permit = super::admit(&server)?;
    deploy_target(&server, id).await?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    if !matches!(
        cells
            .query::<audit::GetStatus>(Address::Directory, None, ())
            .await
            .map_err(app::Error::Cell)?
            .output,
        audit::Status::Ready { .. }
    ) {
        return Err(app::Error::Invalid("Prepare the security audit sink first"));
    }
    Ok(Json(serde_json::to_value(app::command_output(
        cells
            .command::<crate::cells::repository::deploy_tokens::PrepareAudit>(
                Address::Repository(id),
                app::mutation_identity()?,
                (),
            )
            .await,
    )?)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test(flavor = "multi_thread")]
    async fn maximum_identity_export_continues_through_private_http_body_limit() {
        let h = crate::tests::http::Harness::new(false).await;
        h.drain_account_audit().await;
        let cells = h.server.cells().unwrap();
        let target = crate::cells::directory::IdentityKey {
            issuer: "😀".repeat(4096),
            subject: "𐀀".repeat(1024),
        };
        for i in 0..13 {
            let event = audit::Event {
                format: 1,
                source: audit::Source::Account,
                target: Some(target.clone()),
                delta: audit::Delta {
                    id: uuid::Uuid::new_v4(),
                    occurred_at_ms: 1000,
                    previous_revision: i,
                    revision: i + 1,
                    initiator: audit::Initiator::Operator {
                        certificate_sha256: [2; 32],
                    },
                    change: audit::Change::OperatorHold {
                        before: i % 2 != 0,
                        after: i % 2 == 0,
                    },
                },
            };
            cells
                .command::<audit::Append>(
                    Address::Directory,
                    app::mutation_identity().unwrap(),
                    audit::AppendInput {
                        digest: event.digest().unwrap(),
                        event,
                    },
                )
                .await
                .unwrap();
        }
        let private = super::super::router(Arc::clone(&h.server), Router::new());
        let filter = json!({"target":target});
        let first_body = json!({"filter":filter,"continuation":null}).to_string();
        let first = private
            .clone()
            .oneshot(
                Request::post("/internal/security-audit/export")
                    .header("content-type", "application/json")
                    .body(Body::from(first_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let first: Value =
            serde_json::from_slice(&to_bytes(first.into_body(), 512 * 1024).await.unwrap())
                .unwrap();
        let second_body = json!({"filter":filter,"continuation":first["next"]}).to_string();
        assert!(second_body.len() > 32 * 1024 && second_body.len() <= 64 * 1024);
        let second = private
            .oneshot(
                Request::post("/internal/security-audit/export")
                    .header("content-type", "application/json")
                    .body(Body::from(second_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = second.status();
        let second: Value =
            serde_json::from_slice(&to_bytes(second.into_body(), 512 * 1024).await.unwrap())
                .unwrap();
        h.close().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            first["entries"].as_array().unwrap().len()
                + second["entries"].as_array().unwrap().len(),
            13
        );
        assert!(second["next"].is_null());
    }
}
