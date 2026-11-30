use super::*;
use crate::cells::tenant::{
    connections::{DraftKey, runtime},
    sso::{policy, source},
};
use crate::server::management::IdentityError;
use serde::Serialize;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/tenants/{id}/sso-policy",
            get(policy).put(set_policy),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/sso",
            get(lifecycle),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/approve-sso",
            post(approve),
        )
        .route(
            "/internal/tenants/{id}/connections/{connection}/disable-sso",
            post(disable),
        )
        .route("/internal/tenants/{id}/sso-source-audit", get(source_audit))
}

async fn policy(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Query(input): Query<Caller>,
) -> Result<Json<Option<policy::Policy>>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<policy::GetPolicy>(Address::Tenant(id), None, input)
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
    let result = app::command_output(
        cells
            .command::<policy::SetPolicy>(Address::Tenant(id), app::mutation_identity()?, input)
            .await,
    )?;
    Ok(Json(changed(result)?))
}

async fn lifecycle(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Query(input): Query<Caller>,
) -> Result<Json<runtime::Lifecycle>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let state = app::query_output(
        cells
            .query::<runtime::GetConnectionLifecycle>(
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
    super::connections::verify_owner(&cells, id, connection).await?;
    Ok(Json(state))
}

async fn approve(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Json(input): Json<runtime::ApproveInput>,
) -> std::result::Result<Json<runtime::Lifecycle>, IdentityError> {
    if input.connection != connection {
        return Err(Error::Invalid("Connection ID must match the request path").into());
    }
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    // Preserve the private administration error contract before provider IO.
    // The driver and native mutation independently repeat these authority checks.
    app::query_output(
        cells
            .query::<runtime::GetConnectionLifecycle>(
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
    // Approval must recheck the earned registration against mounted credentials
    // and provider metadata; invoking the native mutation directly skips that proof.
    let outcome = auth.approve_tenant_sso_connection(id, input).await?;
    applied(outcome).map(Json).map_err(IdentityError::from)
}

async fn disable(
    State(server): State<Arc<Server>>,
    Path((id, connection)): Path<(Uuid, Uuid)>,
    Json(input): Json<runtime::DisableInput>,
) -> Result<Json<runtime::Lifecycle>> {
    if input.connection != connection {
        return Err(Error::Invalid("Connection ID must match the request path"));
    }
    let _permit = super::super::admit(&server)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    // Read current administration before exposing ownership; the mutation checks
    // the captured administrator pins again, including before receipt replay.
    app::query_output(
        cells
            .query::<runtime::GetConnectionLifecycle>(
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
    super::connections::verify_owner(&cells, id, connection).await?;
    let outcome = app::command_output(
        cells
            .command::<runtime::DisableConnection>(
                Address::Tenant(id),
                app::mutation_identity()?,
                input,
            )
            .await,
    )?;
    applied(outcome).map(Json)
}

fn applied(outcome: runtime::Outcome) -> Result<runtime::Lifecycle> {
    match outcome {
        runtime::Outcome::Applied(state) => Ok(state),
        runtime::Outcome::Conflict => Err(Error::Conflict),
        runtime::Outcome::UnknownConnection => Err(Error::NotFound),
        runtime::Outcome::TestRequired => Err(Error::Invalid(
            "The current connection draft requires an earned OIDC test receipt",
        )),
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SourceTarget {
    Subject,
    Sid { subject_bound: bool },
}

#[derive(Serialize)]
struct SourceEvent {
    revision: u64,
    connection: Uuid,
    target: SourceTarget,
    issued_at: u64,
    expires_at: u64,
    created_at_ms: u64,
}

impl From<source::SourceEvent> for SourceEvent {
    fn from(event: source::SourceEvent) -> Self {
        let target = match event.target {
            source::LogoutTarget::Subject { .. } => SourceTarget::Subject,
            source::LogoutTarget::Sid { identity, .. } => SourceTarget::Sid {
                subject_bound: identity.is_some(),
            },
        };
        Self {
            revision: event.revision,
            connection: event.connection,
            target,
            issued_at: event.issued_at,
            expires_at: event.expires_at,
            created_at_ms: event.created_at_ms,
        }
    }
}

#[derive(Serialize)]
struct SourceAudit {
    items: Vec<SourceEvent>,
    next: Option<u64>,
}

async fn source_audit(
    State(server): State<Arc<Server>>,
    Path(id): Path<Uuid>,
    Query(input): Query<source::AuditQuery>,
) -> Result<Json<SourceAudit>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let page = app::query_output(
        cells
            .query::<source::ListSourceAudit>(Address::Tenant(id), None, input)
            .await,
    )?;
    // This inspection path exposes scope and audit progress, never identities,
    // signed session identifiers or keyed replay/provider commitments.
    Ok(Json(SourceAudit {
        items: page.items.into_iter().map(SourceEvent::from).collect(),
        next: page.next,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::http::management::request;
    use axum::{body::Body, extract::Request, http::StatusCode};
    use tower::ServiceExt;

    #[tokio::test(flavor = "multi_thread")]
    async fn policy_management_requires_current_administrator_and_explicit_revision_pins() {
        let server = crate::tests::server::fixture().await;
        let tenant = Uuid::now_v7();
        let (status, created) = request(&server, "POST", &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":"urn:crab:local","subject":"policy-operator"},"name":"Policy tenant"})).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let actor = created["administrator"].as_str().unwrap();
        let path = format!("/internal/tenants/{tenant}/sso-policy");
        let (status, initial) = request(
            &server,
            "GET",
            &format!("{path}?actor={actor}"),
            Value::Null,
        )
        .await;
        assert_eq!((status, initial), (StatusCode::OK, Value::Null));
        let input = json!({"actor":actor,"expected_version":0,"expected_operator_version":1,
            "expected_operator_incarnation":1,"max_auth_age_secs":600,"connections":[],"reason":"Explicitly deny SSO candidates until qualification"});
        let mut missing_pin = input.clone();
        missing_pin
            .as_object_mut()
            .unwrap()
            .remove("expected_operator_incarnation");
        // Axum's typed JSON rejection is a plain-text 422, so the management
        // JSON-response helper cannot inspect a missing mandatory field.
        let rejected = crate::server::management::router(Arc::clone(&server), Router::new())
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&path)
                    .header("content-type", "application/json")
                    .body(Body::from(missing_pin.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let (status, unchanged) = request(
            &server,
            "GET",
            &format!("{path}?actor={actor}"),
            Value::Null,
        )
        .await;
        assert_eq!((status, unchanged), (StatusCode::OK, Value::Null));
        let (status, saved) = request(&server, "PUT", &path, input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(
            saved,
            json!({"tenant":tenant,"revision":1,"max_auth_age_secs":600,"connections":[]})
        );
        let cells = server.cells().unwrap();
        let native = cells
            .query::<policy::GetPolicy>(
                Address::Tenant(tenant),
                None,
                Caller {
                    actor: actor.parse().unwrap(),
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(serde_json::to_value(native).unwrap(), saved);
        let (_, second) = request(&server, "POST", &format!("/internal/tenants/{}", Uuid::now_v7()),
            json!({"owner":{"issuer":"urn:crab:local","subject":"replacement-operator"},"name":"Second tenant"})).await;
        let replacement = second["administrator"].as_str().unwrap();
        let (status, denied) = request(
            &server,
            "GET",
            &format!("{path}?actor={replacement}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, added) = request(
            &server,
            "PUT",
            &format!("/internal/tenants/{tenant}/accounts/{replacement}"),
            json!({"actor":actor,"expected_version":0,"active":true,"administrator":true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{added}");
        let (status, removed) = request(
            &server,
            "PUT",
            &format!("/internal/tenants/{tenant}/accounts/{actor}"),
            json!({"actor":replacement,"expected_version":1,"active":false,"administrator":false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        // Old administrative intent must not be replayable after removal, even
        // when its exact policy payload previously committed successfully.
        let (status, denied) = request(&server, "PUT", &path, input).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, denied) = request(
            &server,
            "GET",
            &format!("{path}?actor={actor}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, current) = request(
            &server,
            "GET",
            &format!("{path}?actor={replacement}"),
            Value::Null,
        )
        .await;
        assert_eq!((status, current), (StatusCode::OK, saved));
        crate::tests::server::close(&server).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn disabling_unapproved_sso_records_a_new_fence_without_enabling_login() {
        let server = crate::tests::server::fixture().await;
        let tenant = Uuid::now_v7();
        let connection = Uuid::now_v7();
        let (status, created) = request(&server, "POST", &format!("/internal/tenants/{tenant}"),
            json!({"owner":{"issuer":"urn:crab:local","subject":"disable-operator"},"name":"SSO tenant"})).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let actor = created["administrator"].as_str().unwrap();
        let path = format!("/internal/tenants/{tenant}/connections/{connection}");
        let (status, draft) = request(&server, "PUT", &path,
            json!({"actor":actor,"expected_version":0,"name":"Unapproved SSO","client":{"protocol":"oidc","issuer":"https://identity.test/tenant","client_id":"crab"}})).await;
        assert_eq!(status, StatusCode::OK, "{draft}");
        let (status, initial) = request(
            &server,
            "GET",
            &format!("{path}/sso?actor={actor}"),
            Value::Null,
        )
        .await;
        assert_eq!(
            (status, initial),
            (
                StatusCode::OK,
                json!({"version":1,"generation":0,"tested":null,"active":null})
            )
        );
        let input = json!({"actor":actor,"connection":connection,"expected_version":1,
            "expected_operator_version":1,"expected_operator_incarnation":1,"reason":"Stop all captured SSO attempts"});
        let mut wrong_path = input.clone();
        wrong_path["connection"] = json!(Uuid::now_v7());
        let (status, denied) =
            request(&server, "POST", &format!("{path}/disable-sso"), wrong_path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{denied}");
        let mut stale_operator = input.clone();
        stale_operator["expected_operator_version"] = json!(2);
        let (status, denied) = request(
            &server,
            "POST",
            &format!("{path}/disable-sso"),
            stale_operator,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, disabled) = request(
            &server,
            "POST",
            &format!("{path}/disable-sso"),
            input.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{disabled}");
        assert_eq!(
            disabled,
            json!({"version":2,"generation":1,"tested":null,"active":null})
        );
        let cells = server.cells().unwrap();
        let current = cells
            .query::<runtime::GetConnectionLifecycle>(
                Address::Tenant(tenant),
                None,
                DraftKey {
                    actor: actor.parse().unwrap(),
                    connection,
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        assert_eq!(serde_json::to_value(current).unwrap(), disabled);
        assert!(
            cells
                .query::<runtime::GetRuntime>(Address::Tenant(tenant), None, connection)
                .await
                .unwrap()
                .output
                .is_none()
        );
        let (status, denied) =
            request(&server, "POST", &format!("{path}/disable-sso"), input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{denied}");
        let (status, audit) = request(
            &server,
            "GET",
            &format!("/internal/tenants/{tenant}/sso-source-audit?actor={actor}"),
            Value::Null,
        )
        .await;
        assert_eq!(
            (status, audit),
            (StatusCode::OK, json!({"items":[],"next":null}))
        );
        let (status, denied) = request(
            &server,
            "GET",
            &format!(
                "/internal/tenants/{tenant}/sso-source-audit?actor={}",
                Uuid::now_v7()
            ),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        crate::tests::server::close(&server).await;
    }

    #[test]
    fn source_audit_projection_preserves_target_scope_without_disclosing_identifiers() {
        let connection = Uuid::now_v7();
        let identity = IdentityKey {
            issuer: "https://identity.test".into(),
            subject: "private-subject".into(),
        };
        for (target, expected) in [
            (
                source::LogoutTarget::Subject {
                    identity: identity.clone(),
                },
                json!({"kind":"subject"}),
            ),
            (
                source::LogoutTarget::Sid {
                    sid: [7; 32],
                    identity: None,
                },
                json!({"kind":"sid","subject_bound":false}),
            ),
            (
                source::LogoutTarget::Sid {
                    sid: [7; 32],
                    identity: Some(identity),
                },
                json!({"kind":"sid","subject_bound":true}),
            ),
        ] {
            let view = SourceEvent::from(source::SourceEvent {
                revision: 3,
                connection,
                target,
                replay: [9; 32],
                issued_at: 10,
                expires_at: 20,
                created_at_ms: 11000,
            });
            assert_eq!(
                serde_json::to_value(view).unwrap(),
                json!({"revision":3,"connection":connection,
                "target":expected,"issued_at":10,"expires_at":20,"created_at_ms":11000})
            );
        }
    }
}
