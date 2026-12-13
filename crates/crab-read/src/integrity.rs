//! Origin-only integrity checks over a caller-pinned recipe.

use crab_metadata::capsule_protocol::FileCatalogEntry;
use crab_types::pointer::Pointer;
use crab_xet::hash::MerkleHash;
use crab_xet::shard::{MDBFileInfo, ShardReader};
use crab_xet::xorb::{format::MAX_XORB_SIZE, parser::XorbParser};
use tokio_util::sync::CancellationToken;

use crate::{ReadError, ReadStoreLayout, Result};

/// Verify a catalog-selected shard recipe and its complete file bytes at origin.
///
/// The caller must bind `entry` to this file in a pinned authoritative catalog
/// and protect its lifetime. Pointer hints never choose the shard. The returned
/// recipe is authenticated and reconstructs exactly the pointer's hash and size.
pub async fn verify_catalog_file_recipe(
    layout: &ReadStoreLayout,
    pointer: &Pointer,
    entry: &FileCatalogEntry,
    cancel: &CancellationToken,
) -> Result<MDBFileInfo> {
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    let file_hash = MerkleHash::from(pointer.file_hash);
    if entry.size() != pointer.size {
        return Err(ReadError::CorruptObject {
            path: file_hash.hex(),
            reason: "pointer length differs from catalog length".to_owned(),
        });
    }
    let shard_hash =
        MerkleHash::from_hex(entry.shard_hash()).map_err(|error| ReadError::CorruptObject {
            path: entry.shard_hash().to_owned(),
            reason: format!("catalog shard identity is invalid: {error}"),
        })?;
    let path = layout.shard_path(&shard_hash);
    let (body, _) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(ReadError::Cancelled),
        result = layout.store().get_with_etag_bounded(
            &path, crab_xet::shard_parse::MAX_SHARD_SIZE_BYTES as u64,
        ) => result?,
    };
    let recipe = tokio::task::spawn_blocking(move || {
        let actual = crab_xet::hash::compute_data_hash(&body);
        if actual != shard_hash {
            return Err(ReadError::HashMismatch {
                requested: shard_hash.hex(),
                actual: actual.hex(),
            });
        }
        ShardReader::from_bytes(body, shard_hash)
            .get_file_info(&file_hash)?
            .ok_or_else(|| ReadError::CorruptObject {
                path: path.to_string(),
                reason: format!("catalog-selected shard lacks file {}", file_hash.hex()),
            })
    })
    .await
    .map_err(|error| ReadError::Io(std::io::Error::other(error)))??;
    verify_origin_recipe(layout, pointer, &recipe, cancel).await?;
    Ok(recipe)
}

/// Verify every byte of a pinned recipe against origin and the pointer hash/size.
///
/// The caller must supply the authoritative provider store (not a cache-aware
/// adapter), verify recipe ownership and protect its snapshot lifetime.
/// Reads bypass all caches and retain at most one serialized xorb and one decoded
/// chunk; no working-tree data or remote objects are written.
pub async fn verify_origin_recipe(
    layout: &ReadStoreLayout,
    pointer: &Pointer,
    recipe: &MDBFileInfo,
    cancel: &CancellationToken,
) -> Result<u64> {
    let file_hash = MerkleHash::from(pointer.file_hash);
    let corrupt = |reason: &str| ReadError::CorruptObject {
        path: file_hash.hex(),
        reason: reason.to_owned(),
    };
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    if recipe.metadata.file_hash != file_hash {
        return Err(corrupt("recipe belongs to a different file"));
    }
    if u64::from(recipe.metadata.num_entries) != recipe.segments.len() as u64 {
        return Err(corrupt("recipe segment count differs from its header"));
    }
    let expected_bytes = recipe.segments.iter().try_fold(0u64, |total, segment| {
        total
            .checked_add(u64::from(segment.unpacked_segment_bytes))
            .ok_or_else(|| corrupt("recipe byte count overflow"))
    })?;
    if expected_bytes != pointer.size {
        return Err(corrupt("recipe length differs from pointer length"));
    }

    let mut hasher = blake3::Hasher::new();
    let mut previous: Option<XorbParser> = None;
    for segment in &recipe.segments {
        if cancel.is_cancelled() {
            return Err(ReadError::Cancelled);
        }
        let body = if previous
            .as_ref()
            .is_some_and(|xorb| xorb.hash() == segment.xorb_hash)
        {
            None
        } else {
            // Drop the previous body before allocating the next one. In particular,
            // a shared content cache must never conceal an unreadable origin here.
            previous = None;
            let path = layout.xorb_path(&segment.xorb_hash);
            let read = layout
                .store()
                .get_with_etag_bounded(&path, MAX_XORB_SIZE as u64);
            Some(tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ReadError::Cancelled),
                result = read => result?.0,
            })
        };
        let segment = segment.clone();
        let worker_cancel = cancel.clone();
        let (parser, updated) = tokio::task::spawn_blocking(move || {
            let parser = match (body, previous) {
                (Some(body), _) => {
                    let parser = XorbParser::parse(body)?;
                    if parser.hash() != segment.xorb_hash {
                        return Err(ReadError::HashMismatch {
                            requested: segment.xorb_hash.hex(),
                            actual: parser.hash().hex(),
                        });
                    }
                    parser.verify_payload_digest()?;
                    parser
                }
                (None, Some(parser)) => parser,
                (None, None) => return Err(ReadError::internal("missing origin xorb body")),
            };
            if segment.chunk_index_start > segment.chunk_index_end
                || segment.chunk_index_end > parser.num_chunks()
            {
                return Err(ReadError::CorruptObject {
                    path: segment.xorb_hash.hex(),
                    reason: "recipe chunk range is reversed or outside xorb bounds".to_owned(),
                });
            }
            let mut bytes = 0u64;
            for index in segment.chunk_index_start..segment.chunk_index_end {
                if worker_cancel.is_cancelled() {
                    return Err(ReadError::Cancelled);
                }
                let chunk = parser.get_chunk(index)?;
                bytes += chunk.data.len() as u64;
                hasher.update(&chunk.data);
            }
            if bytes != u64::from(segment.unpacked_segment_bytes) {
                return Err(ReadError::CorruptObject {
                    path: segment.xorb_hash.hex(),
                    reason: "decoded recipe segment length differs from declared length".to_owned(),
                });
            }
            Ok::<_, ReadError>((parser, hasher))
        })
        .await
        .map_err(|error| ReadError::Io(std::io::Error::other(error)))??;
        previous = Some(parser);
        hasher = updated;
    }
    if cancel.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    let actual = hasher.finalize();
    if actual.as_bytes() != &pointer.file_hash {
        return Err(ReadError::HashMismatch {
            requested: file_hash.hex(),
            actual: actual.to_hex().to_string(),
        });
    }
    Ok(expected_bytes)
}

#[cfg(test)]
#[path = "integrity_tests.rs"]
mod tests;
