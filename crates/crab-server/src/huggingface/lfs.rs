//! Hugging Face's repository-shaped Git LFS URLs and transfer negotiation.

use axum::{
    extract::{Path, Query, Request, State},
    http::Method,
    response::{IntoResponse, Response},
};

use super::{Caller, Hub, HubError};
use crate::git::lfs;
use serde::Deserialize;

pub(super) async fn model_batch(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, HubError> {
    batch(hub, principal, "models", &owner, &name, request).await
}

pub(super) async fn typed_batch(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, HubError> {
    if !matches!(kind.as_str(), "datasets" | "spaces") {
        return Err(HubError::not_found());
    }
    batch(hub, principal, &kind, &owner, &name, request).await
}

async fn batch(
    hub: Hub,
    principal: crate::auth::Principal,
    kind: &str,
    owner: &str,
    name: &str,
    request: Request,
) -> Result<Response, HubError> {
    let name = name.strip_suffix(".git").ok_or_else(HubError::not_found)?;
    let (repository, reader) = hub.admit(&principal, kind, owner, name).await?;
    let prefix = request.uri().path().trim_end_matches("/batch");
    let objects_url = format!("{}{prefix}", hub.base(request.headers()));
    let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
    let action_url = |pointer: &crab_git::LfsPointer, upload| {
        let oid = crab_git::lfs_pointer::hex_encode(&pointer.oid);
        let mut url = format!("{objects_url}/{oid}?size={}", pointer.size);
        if let Some(grant) = auth.sign_hub_lfs_action(&reader, repository.id, pointer, upload) {
            url.push_str("&grant=");
            url.push_str(&grant);
        }
        url
    };
    Ok(
        lfs::batch_for_repository(&hub.server, &reader, &repository, request, true, action_url)
            .await
            .unwrap_or_else(IntoResponse::into_response),
    )
}

#[derive(Deserialize)]
pub(super) struct ObjectQuery {
    size: u64,
    grant: Option<String>,
}

pub(super) async fn model_object(
    State(hub): State<Hub>,
    Path((owner, name, oid)): Path<(String, String, String)>,
    Query(query): Query<ObjectQuery>,
    request: Request,
) -> Result<Response, HubError> {
    object(hub, "models", (&owner, &name, &oid), query, request).await
}

pub(super) async fn typed_object(
    State(hub): State<Hub>,
    Path((kind, owner, name, oid)): Path<(String, String, String, String)>,
    Query(query): Query<ObjectQuery>,
    request: Request,
) -> Result<Response, HubError> {
    if !matches!(kind.as_str(), "datasets" | "spaces") {
        return Err(HubError::not_found());
    }
    object(hub, &kind, (&owner, &name, &oid), query, request).await
}

async fn object(
    hub: Hub,
    kind: &str,
    (owner, name, oid): (&str, &str, &str),
    query: ObjectQuery,
    request: Request,
) -> Result<Response, HubError> {
    let name = name.strip_suffix(".git").ok_or_else(HubError::not_found)?;
    let repository = hub
        .server
        .repositories
        .get(&(owner.to_owned(), name.to_owned()))
        .ok_or_else(HubError::repository_not_found)?;
    let pointer = lfs::pointer(oid, query.size, &repository.store);
    let headers = request.headers().clone();
    let method = request.method().clone();
    let auth = hub.server.auth.as_ref().ok_or_else(HubError::unavailable)?;
    let principal = match query.grant {
        Some(grant) => {
            let pointer = pointer
                .as_ref()
                .map_err(|_| HubError::repository_not_found())?;
            auth.verify_hub_lfs_action(&grant, repository.id, pointer, method == Method::PUT)
                .await
        }
        None => auth.api_principal(&headers).await,
    }
    .ok_or_else(HubError::repository_not_found)?;
    let owner_admission = request
        .extensions()
        .get::<std::sync::Arc<crate::server::http::owner::Admission>>()
        .cloned();
    let principal = principal.with_repository_owner(owner_admission);
    let (current, reader) = hub.admit(&principal, kind, owner, name).await?;
    if current.id != repository.id {
        return Err(HubError::repository_not_found());
    }
    let pointer = match pointer {
        Ok(pointer) => pointer,
        Err(error) => return Ok(error.into_response()),
    };
    let result = if method == Method::PUT {
        lfs::upload_object(&hub.server, reader, repository, pointer, headers, request).await
    } else {
        lfs::download_object(&hub.server, &repository, &pointer, method, &headers).await
    };
    Ok(result.unwrap_or_else(IntoResponse::into_response))
}
