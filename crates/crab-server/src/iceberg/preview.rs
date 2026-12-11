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
use serde_json::Value;
use tokio::sync::OwnedSemaphorePermit;

use super::{Catalog, CatalogError, dependencies, names::TableName, tree};
use crate::{app, auth::Principal, server::Server};

const MAX_DATA_BYTES: u64 = 16 * 1024 * 1024;
const MAX_VECTOR_BYTES: u64 = 1024 * 1024;
const MAX_ROWS: u32 = 100_000;
const MAX_SCHEMA_BYTES: usize = 512 * 1024;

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
            let mut payload = projection(&metadata)?;
            if let Some(current) = metadata.current_snapshot_id {
                let snapshot = metadata
                    .snapshots
                    .iter()
                    .find(|snapshot| snapshot.snapshot_id == current)
                    .ok_or_else(|| unsupported("The current snapshot is missing"))?;
                let root = tree::table_location(repository.id, metadata.table_uuid);
                let files = dependencies::preview_files(
                    repository.id,
                    &repository.layout,
                    &root,
                    &snapshot.manifest_list,
                    metadata.format_version,
                )
                .await?;
                let mut total = 0;
                let mut positions_total = 0;
                for file in files.values() {
                    let vector_size = file.vector.as_ref().map_or(0, dependencies::Vector::size);
                    if file.size == 0
                        || vector_size > MAX_VECTOR_BYTES
                        || file.size.saturating_add(vector_size) > MAX_DATA_BYTES - total
                    {
                        return Err(unsupported(
                            "The snapshot exceeds the browser scan byte limit",
                        )
                        .into());
                    }
                    total += file.size + vector_size;
                    if let Some(vector) = &file.vector {
                        if vector.cardinality > u64::from(MAX_ROWS) - positions_total {
                            return Err(unsupported(
                                "The snapshot exceeds the browser deletion vector limit",
                            )
                            .into());
                        }
                        positions_total += vector.cardinality;
                    }
                }
                // Each file carries the validated physical row positions to
                // remove before the browser exposes the snapshot to SQL.
                for (path, file) in files {
                    let deleted = if let Some(vector) = file.vector {
                        let bytes = vector
                            .read(repository.id, &repository.layout, &root)
                            .await?;
                        positions(&bytes, vector.cardinality).ok_or_else(|| {
                            unsupported("Invalid or oversized Iceberg deletion vector")
                        })?
                    } else {
                        roaring::RoaringBitmap::new()
                    };
                    let bytes = dependencies::read(
                        repository.id,
                        &repository.layout,
                        &root,
                        &path,
                        Some(file.size),
                        file.size,
                    )
                    .await?;
                    payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    payload.extend_from_slice(&(deleted.len() as u32).to_le_bytes());
                    for position in deleted {
                        payload.extend_from_slice(&position.to_le_bytes());
                    }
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

fn projection(metadata: &super::metadata::TableMetadata) -> Result<Vec<u8>, CatalogError> {
    let error = || unsupported("The Iceberg schema is unavailable for browser queries");
    let mut schema = metadata
        .schemas
        .iter()
        .find(|schema| schema["schema-id"].as_i64() == Some(i64::from(metadata.current_schema_id)))
        .cloned()
        .ok_or_else(error)?;
    let fields = schema["fields"].as_array_mut().ok_or_else(error)?;
    for field in fields {
        let field = field.as_object_mut().ok_or_else(error)?;
        // A JSON number would lose precision during browser decoding. Cast
        // the original numeric lexeme in the SQL engine instead.
        if let Some(default @ Value::Number(_)) = field.get_mut("initial-default") {
            *default = Value::String(default.to_string());
        }
    }
    let identity_ids: std::collections::BTreeSet<i64> = metadata
        .partition_specs
        .iter()
        .filter_map(|spec| spec["fields"].as_array())
        .flatten()
        .filter(|field| field["transform"].as_str() == Some("identity"))
        .filter_map(|field| field["source-id"].as_i64())
        .collect();
    schema["identity-ids"] = serde_json::json!(identity_ids);
    let schema = serde_json::to_vec(&schema).map_err(|_| error())?;
    if schema.len() > MAX_SCHEMA_BYTES {
        return Err(error());
    }
    let mut frame = (schema.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&schema);
    Ok(frame)
}

fn positions(bytes: &[u8], cardinality: u64) -> Option<roaring::RoaringBitmap> {
    let (length, rest) = bytes.split_at_checked(4)?;
    let length = u32::from_be_bytes(length.try_into().ok()?) as usize;
    let (body, checksum) = rest.split_at_checked(length)?;
    let mut crc = flate2::Crc::new();
    crc.update(body);
    if crc.sum().to_be_bytes() != checksum || cardinality > u64::from(MAX_ROWS) {
        return None;
    }
    let bitmap = body.strip_prefix(&[0xd1, 0xd3, 0x39, 0x64])?;
    let (count, bitmap) = bitmap.split_at_checked(8)?;
    match (u64::from_le_bytes(count.try_into().ok()?), cardinality) {
        (0, 0) if bitmap.is_empty() => Some(roaring::RoaringBitmap::new()),
        (1, _) => {
            // Browser previews cannot contain positions outside the first
            // 32-bit partition of the portable Roaring vector.
            let mut bitmap = bitmap.strip_prefix(&[0; 4])?;
            let decoded = roaring::RoaringBitmap::deserialize_from(&mut bitmap).ok()?;
            (bitmap.is_empty()
                && decoded.len() == cardinality
                && decoded.max().is_none_or(|position| position < MAX_ROWS))
            .then_some(decoded)
        }
        _ => None,
    }
}

pub(super) fn unsupported(reason: &str) -> CatalogError {
    CatalogError::BadRequest(format!(
        "{reason}. Use the catalog connection to query this snapshot in your Iceberg engine."
    ))
}

#[cfg(test)]
mod tests {
    use super::positions;

    #[test]
    fn validates_puffin_blob_and_reads_file_local_positions() {
        // Portable Roaring array containers with rows in two 16-bit blocks.
        let blob = [
            0x0, 0x0, 0x0, 0x2e, 0xd1, 0xd3, 0x39, 0x64, 0x1, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
            0x0, 0x0, 0x0, 0x0, 0x3a, 0x30, 0x0, 0x0, 0x2, 0x0, 0x0, 0x0, 0x0, 0x0, 0x1, 0x0, 0x1,
            0x0, 0x0, 0x0, 0x18, 0x0, 0x0, 0x0, 0x1c, 0x0, 0x0, 0x0, 0x0, 0x0, 0x1, 0x0, 0x70,
            0x11, 0xed, 0x90, 0x70, 0x45,
        ];
        assert_eq!(
            positions(&blob, 3).unwrap().into_iter().collect::<Vec<_>>(),
            [0, 1, 70_000]
        );
        assert!(positions(&blob, 2).is_none());
        let mut corrupt = blob;
        corrupt[9] ^= 1;
        assert!(positions(&corrupt, 3).is_none());
    }
}
