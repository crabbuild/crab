use super::dto::{
    BeginRequest, ConnectionChoices, CurrentSession, FlowStatus, RevokeRequest, Revoked,
    SessionAuthorization,
};
use super::{
    candidate, capture, check_authorization, choices as own_choices, current_authorization, flow,
    revoke as revoke_own,
};
use crate::{
    auth::{AuthError, Principal},
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub(in crate::auth) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/tenants/{tenant}/sso/connections", get(choices))
        .route("/api/tenants/{tenant}/sso/session", get(current_session))
        .route("/api/tenants/{tenant}/sso/requests", post(begin))
        .route(
            "/api/tenants/{tenant}/sso/requests/{request}",
            get(status).post(resume),
        )
        .route(
            "/api/tenants/{tenant}/sso/authorizations/{authorization}/revoke",
            post(revoke),
        )
        // A 512-character audit reason can use 6 KiB as escaped surrogate pairs,
        // before its UUID/CAS envelope. Preserve that bounded reason contract.
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<Uuid>,
}

async fn choices(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(tenant): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<Json<ConnectionChoices>, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    own_choices(auth, tenant, &parent, page.after)
        .await
        .map(Json)
}

async fn current_session(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(tenant): Path<Uuid>,
) -> Result<Json<CurrentSession>, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    // Select once, then check this exact reference. A failed late check must
    // not adopt a concurrently issued successor or become a successful result.
    let authorization = match current_authorization(auth, tenant, &parent).await? {
        Some(current) => check_authorization(auth, tenant, &parent, &current.authorization)
            .await?
            .then_some(SessionAuthorization {
                request_id: current.request_id,
                revocation_revision: current.revocation_revision,
                authorization: current.authorization.authorization,
                revision: current.authorization.revision,
                expires_at: current.authorization.expires_at,
            }),
        None => None,
    };
    Ok(Json(CurrentSession { authorization }))
}

async fn begin(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(tenant): Path<Uuid>,
    Json(input): Json<BeginRequest>,
) -> Result<Response, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    let captured = candidate(auth, tenant, &parent, input.request_id, input.binding).await?;
    let (started, cookie) = flow::begin(auth, captured).await?;
    Ok(([(header::SET_COOKIE, cookie)], Json(started)).into_response())
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, request)): Path<(Uuid, Uuid)>,
) -> Result<Json<FlowStatus>, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    // Own-account history remains readable from another current Platform
    // session. It never resumes a write or certifies usable Tenant authority.
    flow::status(auth, parent.account, tenant, request)
        .await
        .map(Json)
}

async fn resume(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, request)): Path<(Uuid, Uuid)>,
) -> Result<Json<FlowStatus>, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    flow::resume(auth, &parent, tenant, request).await.map(Json)
}

async fn revoke(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((tenant, authorization)): Path<(Uuid, Uuid)>,
    Json(input): Json<RevokeRequest>,
) -> Result<Json<Revoked>, AuthError> {
    let parent = capture(&server, &principal, tenant).await?;
    let auth = server.auth.as_ref().ok_or(AuthError::Disabled)?;
    // Native removal also permits administrators. The core helper first checks
    // native15 under this exact account/request, so this public route never does.
    let revoked = revoke_own(
        auth,
        tenant,
        &parent,
        input.request_id,
        authorization,
        input.revocation_revision,
        input.reason,
    )
    .await?;
    Ok(Json(Revoked {
        authorization: revoked.authorization,
        revocation_revision: revoked.revision,
        revoked: revoked.revoked,
    }))
}

#[cfg(test)]
mod tests;
