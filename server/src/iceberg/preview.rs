//! Bounded row sources for a pinned browser snapshot.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{Catalog, CatalogError, names::TableName};
use crate::{app, auth::Principal, server::Server};

pub(super) const MAX_DATA_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_VECTOR_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_ROWS: u32 = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    rev: String,
    namespace: String,
    table: String,
    snapshot: Option<i64>,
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
        let reader = super::snapshot::Pinned::open(&catalog).await?;
        let result = reader.rows(&table, selection.snapshot).await;
        let table_id = result.as_ref().ok().map(|rows| rows.table);
        let result = async {
            let payload = reader.finish(result).await?.payload;
            super::admit(&server, &principal, &repository).await?;
            Ok::<_, CatalogError>(payload)
        }
        .await;
        catalog.audit("preview", table_id, result.is_ok());
        let payload = result?;
        Ok::<_, CatalogError>(
            (
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::CONTENT_TYPE, "application/octet-stream"),
                ],
                super::snapshot::body(payload, permit),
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

// Each 32-bit bitmap is independent. Validate one at a time so a sparse
// vector on a large file never expands into a list of row numbers.
pub(super) fn decode_vector(
    bytes: &[u8],
    cardinality: u64,
    rows: u64,
    mut visit: impl FnMut(u32, roaring::RoaringBitmap),
) -> Option<()> {
    let (length, rest) = bytes.split_at_checked(4)?;
    let length = u32::from_be_bytes(length.try_into().ok()?) as usize;
    let (body, checksum) = rest.split_at_checked(length)?;
    let mut crc = flate2::Crc::new();
    crc.update(body);
    if crc.sum().to_be_bytes() != checksum || cardinality > rows {
        return None;
    }
    let bitmap = body.strip_prefix(&[0xd1, 0xd3, 0x39, 0x64])?;
    let (count, mut bitmap) = bitmap.split_at_checked(8)?;
    let mut previous = None;
    let mut total = 0_u64;
    for _ in 0..u64::from_le_bytes(count.try_into().ok()?) {
        let (key, rest) = bitmap.split_at_checked(4)?;
        bitmap = rest;
        let high = u32::from_le_bytes(key.try_into().ok()?);
        if previous.is_some_and(|last| last >= high) {
            return None;
        }
        previous = Some(high);
        let decoded = roaring::RoaringBitmap::deserialize_from(&mut bitmap).ok()?;
        let last = (u64::from(high) << 32) | u64::from(decoded.max()?);
        total = total.checked_add(decoded.len())?;
        if last >= rows || total > cardinality {
            return None;
        }
        visit(high, decoded);
    }
    (bitmap.is_empty() && total == cardinality).then_some(())
}

pub(super) fn unsupported(reason: &str) -> CatalogError {
    CatalogError::BadRequest(format!(
        "{reason}. Use the catalog connection to query this snapshot in your Iceberg engine."
    ))
}

#[cfg(test)]
mod tests {
    fn positions(bytes: &[u8], cardinality: u64) -> Option<roaring::RoaringBitmap> {
        let mut positions = roaring::RoaringBitmap::new();
        super::decode_vector(
            bytes,
            cardinality,
            u64::from(super::MAX_ROWS),
            |_, bitmap| positions = bitmap,
        )?;
        Some(positions)
    }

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
        assert!(super::decode_vector(&blob, 3, 70_000, |_, _| {}).is_none());
        assert!(super::decode_vector(&blob, 3, 70_001, |_, _| {}).is_some());
        let mut corrupt = blob;
        corrupt[9] ^= 1;
        assert!(positions(&corrupt, 3).is_none());
    }
}
