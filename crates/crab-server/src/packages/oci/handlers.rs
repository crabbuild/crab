use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::TryStreamExt;
use serde::Serialize;
use uuid::Uuid;

use super::{
    auth::{OciAction, authorize_repo, check_base_v2_auth},
    error::{OciError, OciErrorCode},
    manifest::{OCI_IMAGE_INDEX_MEDIA_TYPE, parse_manifest},
    path::{OciRepoName, OciRoute, parse_v2_tail},
};
use crate::{
    api::read_admission,
    cells::{
        Address,
        package_registry::{
            blobs::{
                CommitDirectBlob, CommitDirectBlobInput, GetRepoBlob, GetRepoBlobInput, MountBlob,
                MountBlobInput, MountBlobOutcome,
            },
            manifests::{
                DeleteManifestOrTag, DeleteManifestOrTagInput, DeleteOutcome, ListReferrers,
                ListReferrersInput, ListTags, ListTagsInput, PutManifest, PutManifestInput,
                PutManifestOutcome, ResolveManifest, ResolveManifestInput,
            },
            uploads::{
                AppendPartOutcome, AppendUploadPart, AppendUploadPartInput, CancelUpload,
                CancelUploadInput, CancelUploadOutcome, CompleteUpload, CompleteUploadInput,
                CompleteUploadOutcome, GetUpload, GetUploadInput, StartUpload, StartUploadInput,
                UploadState,
            },
        },
    },
    packages::{
        cell_identity, cells, package_storage,
        storage::{MAX_MANIFEST_BYTES, RangeParseError, parse_single_byte_range},
        valid_sha256_digest, valid_tag,
    },
    server::Server,
};

const API_VERSION_HEADER: &str = "docker-distribution-api-version";

pub(crate) async fn base_v2(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
) -> Result<Response, OciError> {
    check_base_v2_auth(&server, &headers).await?;
    Ok(with_v2_header(
        (StatusCode::OK, Json(serde_json::json!({}))).into_response(),
    ))
}

pub(crate) async fn dispatch(
    State(server): State<Arc<Server>>,
    Path(tail): Path<String>,
    request: Request,
) -> Result<Response, OciError> {
    let route = parse_v2_tail(&tail)?;
    let (parts, body) = request.into_parts();
    let method = parts.method;
    let headers = parts.headers;
    let query = parts.uri.query().unwrap_or("");

    match route {
        OciRoute::UploadInitiate { repo } => {
            if method != axum::http::Method::POST {
                return Err(OciError::new(
                    OciErrorCode::Unsupported,
                    "method not allowed",
                ));
            }
            handle_upload_initiate(&server, &headers, &repo, query, body).await
        }
        OciRoute::UploadSession { repo, upload_id } => match method {
            axum::http::Method::GET => {
                handle_upload_status(&server, &headers, &repo, upload_id).await
            }
            axum::http::Method::PATCH => {
                handle_upload_patch(&server, &headers, &repo, upload_id, body).await
            }
            axum::http::Method::PUT => {
                handle_upload_put(&server, &headers, &repo, upload_id, query, body).await
            }
            axum::http::Method::DELETE => {
                handle_upload_delete(&server, &headers, &repo, upload_id).await
            }
            _ => Err(OciError::new(
                OciErrorCode::Unsupported,
                "method not allowed",
            )),
        },
        OciRoute::Blob { repo, digest } => match method {
            axum::http::Method::HEAD => {
                handle_blob_get_or_head(&server, &headers, &repo, &digest, true).await
            }
            axum::http::Method::GET => {
                handle_blob_get_or_head(&server, &headers, &repo, &digest, false).await
            }
            _ => Err(OciError::new(
                OciErrorCode::Unsupported,
                "method not allowed",
            )),
        },
        OciRoute::Manifest { reference, .. }
            if !(valid_sha256_digest(&reference) || valid_tag(&reference)) =>
        {
            // OCI treats an unresolvable lookup as missing. Mutations still
            // reject malformed tags before accepting bytes or touching a Cell.
            if matches!(method, axum::http::Method::GET | axum::http::Method::HEAD) {
                return Err(OciError::new(
                    OciErrorCode::ManifestUnknown,
                    "manifest unknown",
                ));
            }
            Err(OciError::new(
                OciErrorCode::TagInvalid,
                "invalid manifest reference",
            ))
        }
        OciRoute::Manifest { repo, reference } => match method {
            axum::http::Method::PUT => {
                handle_manifest_put(&server, &headers, &repo, &reference, body).await
            }
            axum::http::Method::HEAD => {
                handle_manifest_get_or_head(&server, &headers, &repo, &reference, true).await
            }
            axum::http::Method::GET => {
                handle_manifest_get_or_head(&server, &headers, &repo, &reference, false).await
            }
            axum::http::Method::DELETE => {
                handle_manifest_delete(&server, &headers, &repo, &reference).await
            }
            _ => Err(OciError::new(
                OciErrorCode::Unsupported,
                "method not allowed",
            )),
        },
        OciRoute::TagsList { repo } => {
            if method != axum::http::Method::GET {
                return Err(OciError::new(
                    OciErrorCode::Unsupported,
                    "method not allowed",
                ));
            }
            handle_tags_list(&server, &headers, &repo, query).await
        }
        OciRoute::Referrers { repo, digest } => {
            if method != axum::http::Method::GET {
                return Err(OciError::new(
                    OciErrorCode::Unsupported,
                    "method not allowed",
                ));
            }
            handle_referrers(&server, &headers, &repo, &digest, query).await
        }
    }
}

async fn handle_upload_initiate(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    query: &str,
    body: Body,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let params = query_map(query);

    if let (Some(mount_digest), Some(from_repo)) = (params.get("mount"), params.get("from")) {
        if !valid_sha256_digest(mount_digest) {
            return Err(OciError::new(
                OciErrorCode::DigestInvalid,
                "invalid mount digest",
            ));
        }
        if let Ok(source_repo) = OciRepoName::parse_repository_scope(from_repo)
            && source_repo.owner == repo.owner
            && source_repo.registry == repo.registry
            && authorize_repo(server, headers, &source_repo, OciAction::Pull)
                .await
                .is_ok()
        {
            auth.grant.recheck(server, &auth.registry).await?;
            let cells = cells(server)?;
            let outcome = cells
                .command::<MountBlob>(
                    Address::PackageRegistry(auth.registry.id),
                    cell_identity()?,
                    MountBlobInput {
                        source_image: source_repo.image,
                        target_image: repo.image.clone(),
                        digest: mount_digest.clone(),
                        actor: auth.actor.clone(),
                    },
                )
                .await?
                .output;
            if let MountBlobOutcome::Mounted(blob) = outcome {
                let mut response = StatusCode::CREATED.into_response();
                set_blob_created_headers(&mut response, repo, &blob.digest)?;
                return Ok(with_v2_header(response));
            }
        }
    }

    if let Some(digest) = params.get("digest") {
        if !valid_sha256_digest(digest) {
            return Err(OciError::new(
                OciErrorCode::DigestInvalid,
                "invalid digest query parameter",
            ));
        }
        let storage = package_storage(server)?;
        let staged = storage
            .stage_body_to_blob(
                &server.local_staging,
                &server.cancellation,
                auth.registry.id,
                auth.registry.storage_generation,
                body,
                Some(digest),
            )
            .await?;
        let cells = cells(server)?;
        let output = auth
            .grant
            .commit(
                server,
                &auth.registry,
                cells.command::<CommitDirectBlob>(
                    Address::PackageRegistry(auth.registry.id),
                    cell_identity()?,
                    CommitDirectBlobInput {
                        image: repo.image.clone(),
                        digest: staged.digest.clone(),
                        size: staged.size,
                        locator_id: staged.locator_id,
                        storage_kind: staged.storage_kind,
                        actor: auth.actor,
                    },
                ),
                storage.delete_blob_best_effort(
                    auth.registry.id,
                    auth.registry.storage_generation,
                    staged.locator_id,
                    staged.storage_kind,
                ),
            )
            .await?
            .output;
        if output.reused_existing_blob && output.blob.locator_id != staged.locator_id {
            storage
                .delete_blob_best_effort(
                    auth.registry.id,
                    auth.registry.storage_generation,
                    staged.locator_id,
                    staged.storage_kind,
                )
                .await;
        }
        let mut response = StatusCode::CREATED.into_response();
        set_blob_created_headers(&mut response, repo, &output.blob.digest)?;
        return Ok(with_v2_header(response));
    }

    let upload_id = Uuid::now_v7();
    let cells = cells(server)?;
    let started = cells
        .command::<StartUpload>(
            Address::PackageRegistry(auth.registry.id),
            cell_identity()?,
            StartUploadInput {
                upload_id,
                image: repo.image.clone(),
                actor: auth.actor,
            },
        )
        .await?
        .output;
    crate::packages::retention::discard_parts(server, auth.registry.id, &started.expired_part_keys)
        .await;
    let mut response = StatusCode::ACCEPTED.into_response();
    set_upload_progress_headers(&mut response, repo, started.upload.upload_id, 0)?;
    Ok(with_v2_header(response))
}

async fn handle_upload_status(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    upload_id: Uuid,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let cells = cells(server)?;
    let Some(upload) = cells
        .query::<GetUpload>(
            Address::PackageRegistry(auth.registry.id),
            None,
            GetUploadInput {
                upload_id,
                image: repo.image.clone(),
            },
        )
        .await?
        .output
    else {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session not found",
        ));
    };
    if upload.actor != auth.actor {
        return Err(OciError::denied("upload belongs to another publisher"));
    }
    if upload.state != UploadState::Active {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session is no longer active",
        ));
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_upload_progress_headers(
        &mut response,
        repo,
        upload.upload_id,
        upload.committed_offset,
    )?;
    Ok(with_v2_header(response))
}

async fn handle_upload_patch(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    upload_id: Uuid,
    body: Body,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let cells = cells(server)?;
    let Some(upload) = cells
        .query::<GetUpload>(
            Address::PackageRegistry(auth.registry.id),
            None,
            GetUploadInput {
                upload_id,
                image: repo.image.clone(),
            },
        )
        .await?
        .output
    else {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session not found",
        ));
    };
    if upload.actor != auth.actor {
        return Err(OciError::denied("upload belongs to another publisher"));
    }
    if upload.state != UploadState::Active {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session is no longer active",
        ));
    }
    let expected_offset = if let Some(range_hdr) = headers
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    {
        let (start, _end) = parse_upload_content_range(range_hdr)?;
        if start != upload.committed_offset {
            return Err(OciError::range_not_satisfiable(upload.committed_offset));
        }
        start
    } else {
        upload.committed_offset
    };

    let storage = package_storage(server)?;
    let staged_part = storage
        .stage_upload_part(
            &server.local_staging,
            &server.cancellation,
            auth.registry.id,
            upload.storage_generation,
            upload_id,
            upload.part_count,
            body,
        )
        .await?;

    let outcome = auth
        .grant
        .commit(
            server,
            &auth.registry,
            cells.command::<AppendUploadPart>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                AppendUploadPartInput {
                    upload_id,
                    image: repo.image.clone(),
                    expected_offset,
                    length: staged_part.length,
                    object_key: staged_part.object_key.clone(),
                    sha256: staged_part.sha256_hex,
                },
            ),
            storage.delete_keys_best_effort(std::slice::from_ref(&staged_part.object_key)),
        )
        .await?
        .output;
    let updated = match outcome {
        AppendPartOutcome::Appended(record) => record,
        AppendPartOutcome::NotFound | AppendPartOutcome::Closed => {
            storage
                .delete_keys_best_effort(std::slice::from_ref(&staged_part.object_key))
                .await;
            return Err(OciError::new(
                OciErrorCode::BlobUploadUnknown,
                "upload session not active",
            ));
        }
        AppendPartOutcome::OffsetMismatch { committed_offset } => {
            storage
                .delete_keys_best_effort(std::slice::from_ref(&staged_part.object_key))
                .await;
            return Err(OciError::range_not_satisfiable(committed_offset));
        }
    };
    let mut response = StatusCode::ACCEPTED.into_response();
    set_upload_progress_headers(
        &mut response,
        repo,
        updated.upload_id,
        updated.committed_offset,
    )?;
    Ok(with_v2_header(response))
}

async fn handle_upload_put(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    upload_id: Uuid,
    query: &str,
    body: Body,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let params = query_map(query);
    let Some(digest) = params.get("digest") else {
        return Err(OciError::new(
            OciErrorCode::DigestInvalid,
            "PUT upload requires a digest query parameter",
        ));
    };
    if !valid_sha256_digest(digest) {
        return Err(OciError::new(OciErrorCode::DigestInvalid, "invalid digest"));
    }

    let cells = cells(server)?;
    let Some(upload) = cells
        .query::<GetUpload>(
            Address::PackageRegistry(auth.registry.id),
            None,
            GetUploadInput {
                upload_id,
                image: repo.image.clone(),
            },
        )
        .await?
        .output
    else {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session not found",
        ));
    };
    if upload.actor != auth.actor {
        return Err(OciError::denied("upload belongs to another publisher"));
    }
    if upload.state == UploadState::Completed
        && upload.final_digest.as_deref() == Some(digest.as_str())
    {
        let mut response = StatusCode::CREATED.into_response();
        set_blob_created_headers(&mut response, repo, digest)?;
        return Ok(with_v2_header(response));
    }
    if upload.state != UploadState::Active {
        return Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session is no longer active",
        ));
    }

    let part_keys: Vec<String> = upload
        .parts
        .iter()
        .map(|part| part.object_key.clone())
        .collect();
    let storage = package_storage(server)?;
    let staged = storage
        .assemble_upload_parts(
            &server.local_staging,
            &server.cancellation,
            auth.registry.id,
            upload.storage_generation,
            &part_keys,
            body,
            digest,
        )
        .await?;

    let outcome = auth
        .grant
        .commit(
            server,
            &auth.registry,
            cells.command::<CompleteUpload>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                CompleteUploadInput {
                    expected_revision: upload.revision,
                    upload_id,
                    image: repo.image.clone(),
                    digest: staged.digest.clone(),
                    size: staged.size,
                    locator_id: staged.locator_id,
                    storage_kind: staged.storage_kind,
                    actor: auth.actor,
                },
            ),
            storage.delete_blob_best_effort(
                auth.registry.id,
                upload.storage_generation,
                staged.locator_id,
                staged.storage_kind,
            ),
        )
        .await?
        .output;
    match outcome {
        CompleteUploadOutcome::Completed {
            blob,
            part_object_keys,
            reused_existing_blob,
        } => {
            if reused_existing_blob && blob.locator_id != staged.locator_id {
                storage
                    .delete_blob_best_effort(
                        auth.registry.id,
                        upload.storage_generation,
                        staged.locator_id,
                        staged.storage_kind,
                    )
                    .await;
            }
            crate::packages::retention::discard_parts(server, auth.registry.id, &part_object_keys)
                .await;
            let mut response = StatusCode::CREATED.into_response();
            set_blob_created_headers(&mut response, repo, &blob.digest)?;
            Ok(with_v2_header(response))
        }
        rejected => {
            storage
                .delete_blob_best_effort(
                    auth.registry.id,
                    upload.storage_generation,
                    staged.locator_id,
                    staged.storage_kind,
                )
                .await;
            if let CompleteUploadOutcome::Changed { committed_offset } = rejected {
                return Err(OciError::range_not_satisfiable(committed_offset));
            }
            Err(OciError::new(
                OciErrorCode::BlobUploadUnknown,
                "upload session closed before completion",
            ))
        }
    }
}

async fn handle_upload_delete(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    upload_id: Uuid,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let cells = cells(server)?;
    let outcome = cells
        .command::<CancelUpload>(
            Address::PackageRegistry(auth.registry.id),
            cell_identity()?,
            CancelUploadInput {
                actor: auth.actor,
                upload_id,
                image: repo.image.clone(),
            },
        )
        .await?
        .output;
    match outcome {
        CancelUploadOutcome::Cancelled { part_object_keys } => {
            crate::packages::retention::discard_parts(server, auth.registry.id, &part_object_keys)
                .await;
            Ok(with_v2_header(StatusCode::NO_CONTENT.into_response()))
        }
        CancelUploadOutcome::NotFound => Err(OciError::new(
            OciErrorCode::BlobUploadUnknown,
            "upload session not found",
        )),
    }
}

async fn handle_blob_get_or_head(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    digest: &str,
    head_only: bool,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Pull).await?;
    let cells = cells(server)?;
    let Some(blob) = cells
        .query::<GetRepoBlob>(
            Address::PackageRegistry(auth.registry.id),
            None,
            GetRepoBlobInput {
                image: repo.image.clone(),
                digest: digest.to_owned(),
            },
        )
        .await?
        .output
    else {
        return Err(OciError::new(OciErrorCode::BlobUnknown, "blob unknown"));
    };

    let range = if let Some(range_header) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
    {
        match parse_single_byte_range(range_header, blob.size) {
            Ok(parsed) => parsed,
            Err(RangeParseError::Unsatisfiable { total }) => {
                return Err(OciError::range_not_satisfiable(total));
            }
        }
    } else {
        None
    };

    if head_only {
        let mut response = StatusCode::OK.into_response();
        set_blob_read_headers(&mut response, &blob.digest, blob.size, None)?;
        return Ok(with_v2_header(response));
    }

    let transfer = read_admission::acquire_registry(server)
        .await
        .map_err(|_| OciError::new(OciErrorCode::Unavailable, "package downloads are busy"))?;
    let storage = package_storage(server)?;
    let (total, actual_range, stream) = storage
        .read_blob(
            auth.registry.id,
            blob.storage_generation,
            blob.locator_id,
            blob.storage_kind,
            range.clone(),
        )
        .await?;
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let body = Body::from_stream(stream.map_err(std::io::Error::other));
    let mut response = (status, body).into_response();
    set_blob_read_headers(
        &mut response,
        &blob.digest,
        total,
        range.map(|_| actual_range),
    )?;
    Ok(read_admission::retain(with_v2_header(response), transfer))
}

async fn handle_manifest_put(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    reference: &str,
    body: Body,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Push).await?;
    let raw = axum::body::to_bytes(body, MAX_MANIFEST_BYTES)
        .await
        .map_err(|_| OciError::new(OciErrorCode::TooLarge, "manifest exceeds 4 MiB limit"))?;
    let header_media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let parsed = parse_manifest(&raw, header_media)?;
    let storage = package_storage(server)?;
    let staged = storage
        .write_manifest(auth.registry.id, auth.registry.storage_generation, raw)
        .await?;

    let is_digest_ref = reference.starts_with("sha256:");
    if is_digest_ref && reference != staged.digest {
        storage
            .delete_manifest_best_effort(
                auth.registry.id,
                auth.registry.storage_generation,
                staged.locator_id,
            )
            .await;
        return Err(OciError::new(
            OciErrorCode::DigestInvalid,
            "manifest digest does not match reference",
        ));
    }
    let tag = (!is_digest_ref).then(|| reference.to_owned());
    let cells = cells(server)?;
    let outcome = auth
        .grant
        .commit(
            server,
            &auth.registry,
            cells.command::<PutManifest>(
                Address::PackageRegistry(auth.registry.id),
                cell_identity()?,
                PutManifestInput {
                    image: repo.image.clone(),
                    digest: staged.digest.clone(),
                    tag,
                    publication_id: Uuid::now_v7(),
                    media_type: parsed.media_type,
                    artifact_type: parsed.artifact_type,
                    subject_digest: parsed.subject_digest.clone(),
                    size: staged.size,
                    locator_id: staged.locator_id,
                    config_digest: parsed.config_digest,
                    annotations_json: parsed.annotations_json,
                    edges: parsed.edges,
                    actor: auth.actor,
                },
            ),
            storage.delete_manifest_best_effort(
                auth.registry.id,
                auth.registry.storage_generation,
                staged.locator_id,
            ),
        )
        .await?
        .output;

    let manifest = match outcome {
        PutManifestOutcome::Committed {
            manifest,
            reused_existing_manifest,
        } => {
            if reused_existing_manifest && manifest.locator_id != staged.locator_id {
                storage
                    .delete_manifest_best_effort(
                        auth.registry.id,
                        auth.registry.storage_generation,
                        staged.locator_id,
                    )
                    .await;
            }
            manifest
        }
        PutManifestOutcome::MissingDependency {
            child_kind,
            child_digest,
        } => {
            storage
                .delete_manifest_best_effort(
                    auth.registry.id,
                    auth.registry.storage_generation,
                    staged.locator_id,
                )
                .await;
            return Err(OciError::new(
                OciErrorCode::ManifestBlobUnknown,
                format!("referenced {child_kind:?} {child_digest} is missing"),
            ));
        }
    };

    let mut response = StatusCode::CREATED.into_response();
    let location = format!("/v2/{}/manifests/{}", repo.full_name(), manifest.digest);
    set_header(&mut response, header::LOCATION, &location)?;
    set_header(&mut response, "docker-content-digest", &manifest.digest)?;
    if let Some(subject) = &manifest.subject_digest {
        set_header(&mut response, "oci-subject", subject)?;
    }
    Ok(with_v2_header(response))
}

async fn handle_manifest_get_or_head(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    reference: &str,
    head_only: bool,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Pull).await?;
    let cells = cells(server)?;
    let Some(manifest) = cells
        .query::<ResolveManifest>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ResolveManifestInput {
                image: repo.image.clone(),
                reference: reference.to_owned(),
            },
        )
        .await?
        .output
    else {
        return Err(OciError::new(
            OciErrorCode::ManifestUnknown,
            "manifest unknown",
        ));
    };

    let mut response = if head_only {
        StatusCode::OK.into_response()
    } else {
        let bytes = package_storage(server)?
            .read_manifest(
                auth.registry.id,
                manifest.storage_generation,
                manifest.locator_id,
            )
            .await?;
        (StatusCode::OK, bytes).into_response()
    };
    set_header(&mut response, header::CONTENT_TYPE, &manifest.media_type)?;
    set_header(
        &mut response,
        header::CONTENT_LENGTH,
        &manifest.size.to_string(),
    )?;
    set_header(&mut response, "docker-content-digest", &manifest.digest)?;
    Ok(with_v2_header(response))
}

async fn handle_manifest_delete(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    reference: &str,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Delete).await?;
    let cells = cells(server)?;
    let outcome = cells
        .command::<DeleteManifestOrTag>(
            Address::PackageRegistry(auth.registry.id),
            cell_identity()?,
            DeleteManifestOrTagInput {
                image: repo.image.clone(),
                reference: reference.to_owned(),
                actor: auth.actor,
            },
        )
        .await?
        .output;
    match outcome {
        DeleteOutcome::Deleted => Ok(with_v2_header(StatusCode::ACCEPTED.into_response())),
        DeleteOutcome::NotFound => Err(OciError::new(
            OciErrorCode::ManifestUnknown,
            "manifest or tag not found",
        )),
    }
}

#[derive(Serialize)]
struct TagsListResponse {
    name: String,
    tags: Vec<String>,
}

async fn handle_tags_list(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    query: &str,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Pull).await?;
    let params = query_map(query);
    let n = params
        .get("n")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    let last = params.get("last").cloned();
    let cells = cells(server)?;
    let listed = cells
        .query::<ListTags>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ListTagsInput {
                image: repo.image.clone(),
                last,
                limit: n,
            },
        )
        .await?
        .output;
    let next_last = if listed.has_more {
        listed.tags.last().cloned()
    } else {
        None
    };
    let mut response = (
        StatusCode::OK,
        Json(TagsListResponse {
            name: repo.full_name(),
            tags: listed.tags,
        }),
    )
        .into_response();
    if let Some(last_tag) = next_last {
        let link = format!(
            "</v2/{}/tags/list?n={n}&last={}>; rel=\"next\"",
            repo.full_name(),
            urlencoding::encode(&last_tag)
        );
        set_header(&mut response, header::LINK, &link)?;
    }
    Ok(with_v2_header(response))
}

#[derive(Serialize)]
struct ReferrersIndex {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    #[serde(rename = "mediaType")]
    media_type: &'static str,
    manifests: Vec<ReferrerDescriptor>,
}

#[derive(Serialize)]
struct ReferrerDescriptor {
    #[serde(rename = "mediaType")]
    media_type: String,
    digest: String,
    size: u64,
    #[serde(rename = "artifactType", skip_serializing_if = "Option::is_none")]
    artifact_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    annotations: Option<serde_json::Value>,
}

async fn handle_referrers(
    server: &Server,
    headers: &HeaderMap,
    repo: &OciRepoName,
    digest: &str,
    query: &str,
) -> Result<Response, OciError> {
    let auth = authorize_repo(server, headers, repo, OciAction::Pull).await?;
    let params = query_map(query);
    let artifact_type = params.get("artifactType").cloned();
    let filtered = artifact_type.is_some();
    let cells = cells(server)?;
    let records = cells
        .query::<ListReferrers>(
            Address::PackageRegistry(auth.registry.id),
            None,
            ListReferrersInput {
                image: repo.image.clone(),
                subject_digest: digest.to_owned(),
                artifact_type,
            },
        )
        .await?
        .output;

    let manifests = records
        .into_iter()
        .map(|record| {
            let annotations = record
                .annotations_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            ReferrerDescriptor {
                media_type: record.media_type,
                digest: record.digest,
                size: record.size,
                artifact_type: record.artifact_type,
                annotations,
            }
        })
        .collect();
    let index = ReferrersIndex {
        schema_version: 2,
        media_type: OCI_IMAGE_INDEX_MEDIA_TYPE,
        manifests,
    };
    let mut response = (StatusCode::OK, Json(index)).into_response();
    set_header(
        &mut response,
        header::CONTENT_TYPE,
        OCI_IMAGE_INDEX_MEDIA_TYPE,
    )?;
    if filtered {
        set_header(&mut response, "oci-filters-applied", "artifactType")?;
    }
    Ok(with_v2_header(response))
}

fn parse_upload_content_range(header_val: &str) -> Result<(u64, u64), OciError> {
    let trimmed = header_val.trim();
    let normalized = trimmed
        .strip_prefix("bytes ")
        .or_else(|| trimmed.strip_prefix("BYTES "))
        .unwrap_or(trimmed);
    let Some((start, end)) = normalized.split_once('-') else {
        return Err(OciError::new(
            OciErrorCode::BlobUploadInvalid,
            "invalid Content-Range header",
        ));
    };
    let (Ok(start), Ok(end)) = (start.parse::<u64>(), end.parse::<u64>()) else {
        return Err(OciError::new(
            OciErrorCode::BlobUploadInvalid,
            "invalid Content-Range bounds",
        ));
    };
    if end < start {
        return Err(OciError::new(
            OciErrorCode::BlobUploadInvalid,
            "Content-Range end precedes start",
        ));
    }
    Ok((start, end))
}

fn set_upload_progress_headers(
    response: &mut Response,
    repo: &OciRepoName,
    upload_id: Uuid,
    committed_offset: u64,
) -> Result<(), OciError> {
    let location = format!("/v2/{}/blobs/uploads/{upload_id}", repo.full_name());
    let range = if committed_offset == 0 {
        "0-0".to_owned()
    } else {
        format!("0-{}", committed_offset - 1)
    };
    set_header(response, header::LOCATION, &location)?;
    set_header(response, "docker-upload-uuid", &upload_id.to_string())?;
    set_header(response, header::RANGE, &range)?;
    Ok(())
}

fn set_blob_created_headers(
    response: &mut Response,
    repo: &OciRepoName,
    digest: &str,
) -> Result<(), OciError> {
    let location = format!("/v2/{}/blobs/{digest}", repo.full_name());
    set_header(response, header::LOCATION, &location)?;
    set_header(response, "docker-content-digest", digest)?;
    Ok(())
}

fn set_blob_read_headers(
    response: &mut Response,
    digest: &str,
    total_size: u64,
    actual_range: Option<std::ops::Range<u64>>,
) -> Result<(), OciError> {
    set_header(response, header::ACCEPT_RANGES, "bytes")?;
    set_header(response, header::CONTENT_TYPE, "application/octet-stream")?;
    set_header(response, "docker-content-digest", digest)?;
    if let Some(range) = actual_range {
        let len = range.end.saturating_sub(range.start);
        set_header(response, header::CONTENT_LENGTH, &len.to_string())?;
        if range.end > range.start {
            set_header(
                response,
                header::CONTENT_RANGE,
                &format!("bytes {}-{}/{}", range.start, range.end - 1, total_size),
            )?;
        }
    } else {
        set_header(response, header::CONTENT_LENGTH, &total_size.to_string())?;
    }
    Ok(())
}

fn set_header(
    response: &mut Response,
    name: impl axum::http::header::IntoHeaderName,
    value: &str,
) -> Result<(), OciError> {
    let header_value = HeaderValue::from_str(value)
        .map_err(|_| OciError::new(OciErrorCode::Unavailable, "invalid response header value"))?;
    response.headers_mut().insert(name, header_value);
    Ok(())
}

fn with_v2_header(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(API_VERSION_HEADER, HeaderValue::from_static("registry/2.0"));
    response
}

fn query_map(query: &str) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
