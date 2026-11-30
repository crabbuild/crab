use super::{
    begin as begin_approval,
    dto::{ApprovalRequest, RevokeRequest, Revoked, Status},
    native, resume as resume_approval, revoke as revoke_approval, status as approval_status,
};
use crate::{
    auth::{AuthError, Principal, tenant_sso},
    cells::{Address, tenant::credentials::personal},
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub(in crate::auth) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/tenants/{tenant}/credentials/requests", post(begin))
        .route(
            "/api/tenants/{tenant}/credentials/requests/{request}",
            get(status).post(resume),
        )
        .route(
            "/api/tenants/{tenant}/credentials/authorizations",
            get(list),
        )
        .route(
            "/api/tenants/{tenant}/credentials/authorizations/{authorization}/revoke",
            post(revoke),
        )
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<Uuid>,
}
async fn begin(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(tenant): Path<Uuid>,
    Json(input): Json<ApprovalRequest>,
) -> Result<Json<Status>, AuthError> {
    let parent = tenant_sso::capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    begin_approval(auth, tenant, &parent, input).await.map(Json)
}
async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, request)): Path<(Uuid, Uuid)>,
) -> Result<Json<Status>, AuthError> {
    let parent = tenant_sso::capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    approval_status(auth, parent.account, tenant, request)
        .await
        .map(Json)
}
async fn resume(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, request)): Path<(Uuid, Uuid)>,
) -> Result<Json<Status>, AuthError> {
    let parent = tenant_sso::capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    resume_approval(auth, tenant, &parent, request)
        .await
        .map(Json)
}
async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(tenant): Path<Uuid>,
    Query(query): Query<Page>,
) -> Result<Json<personal::Page>, AuthError> {
    if query.after.is_some_and(|id| id.is_nil()) {
        return Err(AuthError::Invalid);
    }
    let parent = tenant_sso::capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let output = auth
        .state
        .cells
        .query::<personal::ListCredentialAuthorizations>(
            Address::Tenant(tenant),
            None,
            personal::ListQuery {
                actor: parent.account,
                account: parent.account,
                after: query.after,
            },
        )
        .await
        .map_err(native)?
        .output;
    Ok(Json(output))
}
async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, authorization)): Path<(Uuid, Uuid)>,
    Json(input): Json<RevokeRequest>,
) -> Result<Json<Revoked>, AuthError> {
    let parent = tenant_sso::capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    revoke_approval(auth, tenant, &parent, authorization, input)
        .await
        .map(Json)
}
