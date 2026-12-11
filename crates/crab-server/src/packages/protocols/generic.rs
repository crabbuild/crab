use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::{
    CommitAssetParams, ProtocolAction, ProtocolError, authorize_protocol, stage_and_commit_asset,
    stream_blob_response,
};
use crate::{
    cells::{
        Address,
        package_registry::artifacts::{
            PublishPackageOutcome, ResolvePackageAsset, ResolvePackageAssetInput,
        },
    },
    packages::{ECOSYSTEM_GENERIC, cells},
    server::Server,
};

const MAX_GENERIC_UPLOAD_BYTES: usize = 256 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct GenericUploadQuery {
    tag: Option<String>,
}

pub(super) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path((owner, registry, tail)): Path<(String, String, String)>,
    Query(query): Query<GenericUploadQuery>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ProtocolError> {
    let parts: Vec<&str> = tail.trim_matches('/').split('/').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(ProtocolError::bad_request(
            "Generic path must be /pkg/{owner}/{registry}/generic/{package}/{version}/{filename}",
        ));
    }
    let package = parts[0].to_owned();
    let version = parts[1].to_owned();
    let filename = parts[2].to_owned();

    match method {
        Method::PUT => {
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_GENERIC,
                ProtocolAction::Write,
            )
            .await?;
            let bytes = axum::body::to_bytes(body, MAX_GENERIC_UPLOAD_BYTES)
                .await
                .map_err(|_| ProtocolError::bad_request("Generic artifact exceeds size limit"))?;
            let tags = query.tag.into_iter().filter(|t| !t.is_empty()).collect();
            let (outcome, digests, size) = stage_and_commit_asset(
                &server,
                &auth,
                bytes,
                CommitAssetParams {
                    package: package.clone(),
                    display_name: package.clone(),
                    version: version.clone(),
                    summary: String::new(),
                    description: String::new(),
                    license: None,
                    author: None,
                    homepage: None,
                    metadata_json: None,
                    filename: filename.clone(),
                    media_type: "application/octet-stream".to_owned(),
                    asset_metadata_json: None,
                    tags,
                    allow_multi_asset: true,
                },
            )
            .await?;
            let publication_id = match outcome {
                PublishPackageOutcome::Published { publication_id, .. } => publication_id,
                _ => uuid::Uuid::nil(),
            };
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "ok": true,
                    "package": package,
                    "version": version,
                    "filename": filename,
                    "size": size,
                    "sha256": digests.sha256,
                    "publication_id": publication_id,
                })),
            )
                .into_response())
        }
        Method::GET | Method::HEAD => {
            let auth = authorize_protocol(
                &server,
                &headers,
                &owner,
                &registry,
                ECOSYSTEM_GENERIC,
                ProtocolAction::Read,
            )
            .await?;
            let Some(resolved) = cells(&server)
                .map_err(ProtocolError::from)?
                .query::<ResolvePackageAsset>(
                    Address::PackageRegistry(auth.registry.id),
                    None,
                    ResolvePackageAssetInput {
                        package,
                        version: Some(version),
                        filename,
                    },
                )
                .await?
                .output
            else {
                return Err(ProtocolError::not_found("generic package file not found"));
            };
            stream_blob_response(
                &server,
                &auth.registry,
                &resolved.blob,
                &resolved.asset.media_type,
                &headers,
                method == Method::HEAD,
            )
            .await
        }
        _ => Err(ProtocolError::method_not_allowed()),
    }
}
