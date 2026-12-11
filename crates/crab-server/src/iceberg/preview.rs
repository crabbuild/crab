//! Bounded row sources for a pinned browser snapshot.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde::Deserialize;
use tokio::sync::OwnedSemaphorePermit;

use super::{Catalog, CatalogError, dependencies, names::TableName, tree};
use crate::{app, auth::Principal, server::Server};

const MAX_DATA_BYTES: u64 = 16 * 1024 * 1024;

struct Payload {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    rev: String,
    namespace: String,
    table: String,
}

pub(super) async fn fetch(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selection): Query<Selection>,
) -> Response {
    let result = async {
        let repository =
            app::repository(&server, &principal, &address).map_err(super::app_failure)?;
        let permit = Arc::clone(&server.iceberg.previews)
            .try_acquire_owned()
            .map_err(|_| {
                CatalogError::Unavailable("Table previews are busy; retry shortly".into())
            })?;
        if server.s3.is_none() {
            return Err(CatalogError::NotFound(
                "Iceberg is unavailable for this repository".into(),
            ));
        }
        let reader_principal = super::admit(&server, &principal, &repository).await?;
        let revision = gix_hash::ObjectId::from_hex(selection.rev.as_bytes())
            .ok()
            .filter(|oid| oid.kind() == gix_hash::Kind::Sha1 && !oid.is_null())
            .ok_or_else(|| {
                CatalogError::BadRequest("Choose a full Git commit ID for the preview".into())
            })?;
        let table = TableName::new(
            super::browser::namespace(&selection.namespace)?,
            &selection.table,
        )?;
        let catalog = Catalog {
            server: Arc::clone(&server),
            repository: Arc::clone(&repository),
            principal: reader_principal,
            reference: revision.to_string(),
        };
        let reader = catalog.read().await?;
        let result = async {
            let pointer = reader.table(&table).await?;
            let metadata = catalog.metadata(&pointer).await?;
            let mut payload = Vec::new();
            if let Some(current) = metadata.current_snapshot_id {
                let snapshot = metadata
                    .snapshots
                    .iter()
                    .find(|snapshot| snapshot.snapshot_id == current)
                    .ok_or_else(|| unsupported("The current snapshot is missing"))?;
                if metadata.format_version != 2 {
                    return Err(unsupported(
                        "This Iceberg format version is unavailable for browser queries",
                    )
                    .into());
                }
                let root = tree::table_location(repository.id, metadata.table_uuid);
                let files = dependencies::preview_files(
                    repository.id,
                    &repository.layout,
                    &root,
                    &snapshot.manifest_list,
                )
                .await?;
                let mut total = 0;
                for size in files.values() {
                    if *size == 0 || *size > MAX_DATA_BYTES - total {
                        return Err(unsupported(
                            "The snapshot exceeds the 16 MiB browser scan limit",
                        )
                        .into());
                    }
                    total += size;
                }
                let capacity = usize::try_from(total + files.len() as u64 * 4)
                    .map_err(|_| unsupported("The snapshot exceeds the browser scan limit"))?;
                payload.reserve_exact(capacity);
                // Frame complete Parquet files for the browser's isolated
                // decoder. The server only interprets Iceberg's manifest graph.
                for (path, size) in files {
                    let bytes = dependencies::read(
                        repository.id,
                        &repository.layout,
                        &root,
                        &path,
                        Some(size),
                        size,
                    )
                    .await?;
                    let length = u32::try_from(bytes.len())
                        .map_err(|_| unsupported("A data file exceeds the browser scan limit"))?;
                    payload.extend_from_slice(&length.to_le_bytes());
                    payload.extend_from_slice(&bytes);
                }
            }
            Ok(payload)
        }
        .await;
        let payload = reader.finish(result).await?;
        super::admit(&server, &principal, &repository).await?;
        Ok::<_, CatalogError>(
            (
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::CONTENT_TYPE, "application/octet-stream"),
                ],
                // Keep admission until the final body buffer is released,
                // even if a client reads its response slowly.
                Bytes::from_owner(Payload {
                    bytes: payload,
                    _permit: permit,
                }),
            )
                .into_response(),
        )
    }
    .await;
    match result {
        Ok(response) => response,
        Err(error) => {
            let mut response = error.into_response();
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            response
        }
    }
}

pub(super) fn unsupported(reason: &str) -> CatalogError {
    CatalogError::BadRequest(format!(
        "{reason}. Use the catalog connection to query this snapshot in your Iceberg engine."
    ))
}
